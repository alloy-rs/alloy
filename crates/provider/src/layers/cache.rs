#[cfg(feature = "pubsub")]
use crate::GetSubscription;
use crate::{
    utils, EthCall, EthCallMany, EthGetBlock, FilterPollerBuilder, PendingTransaction,
    PendingTransactionBuilder, PendingTransactionConfig, PendingTransactionError, Provider,
    ProviderCall, ProviderLayer, RootProvider, RpcWithBlock, SendableTx,
};
use alloy_eips::{eip7928::BlockAccessList, BlockId};
use alloy_json_rpc::{RpcError, RpcRecv, RpcSend};
use alloy_network::Network;
use alloy_network_primitives::TransactionResponse;
use alloy_primitives::{
    keccak256, Address, BlockHash, BlockNumber, Bytes, StorageKey, StorageValue, TxHash, B256,
    U128, U256, U64,
};
use alloy_rpc_client::NoParams;
#[cfg(feature = "pubsub")]
use alloy_rpc_types_eth::pubsub::{Params, SubscriptionKind};
use alloy_rpc_types_eth::{
    erc4337::TransactionConditional,
    simulate::{SimulatePayload, SimulatedBlock},
    AccessListResult, BlockNumberOrTag, Bundle, EIP1186AccountProofResponse, EthCallResponse,
    FeeHistory, FillTransaction, Filter, FilterChanges, Index, Log, StorageValuesRequest,
    StorageValuesResponse, SyncStatus,
};
use alloy_transport::{TransportErrorKind, TransportResult};
use lru::LruCache;
use parking_lot::RwLock;
use serde::{Deserialize, Serialize};
use serde_json::value::RawValue;
use std::{
    borrow::Cow, future::IntoFuture, io::BufReader, marker::PhantomData, num::NonZero,
    path::PathBuf, sync::Arc,
};
/// A provider layer that caches RPC responses and serves them on subsequent requests.
///
/// The cache is an in-memory LRU with a fixed maximum item count. Block-sensitive methods are
/// cached only for explicit block numbers or hashes; dynamic tags such as `latest` and `pending`
/// bypass the cache. Log queries are cached only when pinned to a block hash or a fixed numeric
/// range. It also caches block receipts, included transactions, raw transactions, and transaction
/// receipts; other [`Provider`] methods pass through to the inner provider.
///
/// Persistence is opt-in. Obtain a [`SharedCache`] with [`CacheLayer::cache`] before applying the
/// layer, retain that handle, and use [`SharedCache::load_cache`] or [`SharedCache::save_cache`].
/// There is no automatic persistence or invalidation.
///
/// Entries are keyed by the request (method, params and block) only, not by chain or endpoint.
/// Clones of a [`CacheLayer`] and its [`SharedCache`] share the same storage, so use one cache
/// per chain: layering the same cache onto providers for different chains, or loading a cache
/// file saved on another chain, serves responses from the wrong chain.
///
/// After a reorg, cached responses for block numbers and numeric log ranges can still refer to
/// the old chain. Use finalized heights for number-based queries. Cached transactions and receipts
/// can likewise point to an orphaned block. Use an uncached provider to recheck inclusion.
///
/// A block hash identifies a specific block even if it leaves the canonical chain. For state
/// queries that require the block to be canonical, use [`BlockId::hash_canonical`]. The layer
/// forwards each such query to the node so it can check canonicality.
#[derive(Debug, Clone)]
pub struct CacheLayer {
    /// In-memory LRU cache, mapping requests to responses.
    cache: SharedCache,
}

impl CacheLayer {
    /// Instantiate a new cache layer with the maximum number of
    /// items to store.
    pub fn new(max_items: u32) -> Self {
        Self { cache: SharedCache::new(max_items) }
    }

    /// Returns the maximum number of items that can be stored in the cache, set at initialization.
    pub const fn max_items(&self) -> u32 {
        self.cache.max_items()
    }

    /// Returns the shared cache.
    pub fn cache(&self) -> SharedCache {
        self.cache.clone()
    }
}

impl<P, N> ProviderLayer<P, N> for CacheLayer
where
    P: Provider<N>,
    N: Network,
{
    type Provider = CacheProvider<P, N>;

    fn layer(&self, inner: P) -> Self::Provider {
        CacheProvider::new(inner, self.cache())
    }
}

/// The [`CacheProvider`] holds the underlying in-memory LRU cache and overrides methods
/// from the [`Provider`] trait. It attempts to fetch from the cache and fallbacks to
/// the RPC in case of a cache miss.
///
/// Access to persistence remains on the shared [`SharedCache`] handle obtained from
/// [`CacheLayer::cache`].
#[derive(Debug, Clone)]
pub struct CacheProvider<P, N> {
    /// Inner provider.
    inner: P,
    /// In-memory LRU cache, mapping requests to responses.
    cache: SharedCache,
    /// Phantom data
    _pd: PhantomData<N>,
}

impl<P, N> CacheProvider<P, N>
where
    P: Provider<N>,
    N: Network,
{
    /// Instantiate a new cache provider.
    pub const fn new(inner: P, cache: SharedCache) -> Self {
        Self { inner, cache, _pd: PhantomData }
    }
}

/// Attempts to fetch the response from the cache by using the hash of the request params.
///
/// Uses the inner provider's call on a cache miss, preserving its overrides.
///
/// This helps overriding [`Provider`] methods that return `RpcWithBlock`.
macro_rules! cache_rpc_call_with_block {
    ($cache:expr, $call:expr, $req:expr) => {{
        if !$req.should_cache() {
            return $call.into_future();
        }

        let hash = $req.params_hash().ok();

        if let Some(hash) = hash {
            if let Ok(Some(cached)) = $cache.get_deserialized(&hash) {
                return ProviderCall::ready(Ok(cached));
            }
        }

        let cache = $cache;
        ProviderCall::BoxedFuture(Box::pin(async move {
            let result = $call.await?;
            let json_str = serde_json::to_string(&result).map_err(TransportErrorKind::custom)?;
            let hash = $req.params_hash()?;
            let _ = cache.put(hash, json_str);
            Ok(result)
        }))
    }};
}

#[cfg_attr(target_family = "wasm", async_trait::async_trait(?Send))]
#[cfg_attr(not(target_family = "wasm"), async_trait::async_trait)]
impl<P, N> Provider<N> for CacheProvider<P, N>
where
    P: Provider<N>,
    N: Network,
{
    #[inline(always)]
    fn root(&self) -> &RootProvider<N> {
        self.inner.root()
    }

    fn get_block_receipts(
        &self,
        block: BlockId,
    ) -> ProviderCall<(BlockId,), Option<Vec<N::ReceiptResponse>>> {
        let req = RequestType::new("eth_getBlockReceipts", (block,)).with_block_id(block);

        let should_cache = req.should_cache();

        if should_cache {
            let params_hash = req.params_hash().ok();

            if let Some(hash) = params_hash {
                if let Ok(Some(cached)) = self.cache.get_deserialized(&hash) {
                    return ProviderCall::BoxedFuture(Box::pin(async move { Ok(cached) }));
                }
            }
        }

        let call = self.inner.get_block_receipts(block);
        let cache = self.cache.clone();

        ProviderCall::BoxedFuture(Box::pin(async move {
            let result = call.await?;

            if should_cache {
                if let Some(ref receipts) = result {
                    let json_str =
                        serde_json::to_string(receipts).map_err(TransportErrorKind::custom)?;
                    let hash = req.params_hash()?;
                    let _ = cache.put(hash, json_str);
                }
            }

            Ok(result)
        }))
    }

    fn get_balance(&self, address: Address) -> RpcWithBlock<Address, U256> {
        let cache = self.cache.clone();
        self.inner.get_balance(address).map_call(move |block_id, call| {
            let req = RequestType::new("eth_getBalance", address).with_block_id(block_id);
            cache_rpc_call_with_block!(cache, call, req)
        })
    }

    fn get_code_at(&self, address: Address) -> RpcWithBlock<Address, Bytes> {
        let cache = self.cache.clone();
        self.inner.get_code_at(address).map_call(move |block_id, call| {
            let req = RequestType::new("eth_getCode", address).with_block_id(block_id);
            cache_rpc_call_with_block!(cache, call, req)
        })
    }

    async fn get_logs(&self, filter: &Filter) -> TransportResult<Vec<Log>> {
        if filter.block_option.as_block_hash().is_none() {
            // if block options have dynamic range we can't cache them
            let from_is_number = filter
                .block_option
                .get_from_block()
                .as_ref()
                .is_some_and(|block| block.is_number());
            let to_is_number =
                filter.block_option.get_to_block().as_ref().is_some_and(|block| block.is_number());

            if !from_is_number || !to_is_number {
                return self.inner.get_logs(filter).await;
            }
        }

        let req = RequestType::new("eth_getLogs", (filter,));

        let params_hash = req.params_hash().ok();

        if let Some(hash) = params_hash {
            if let Ok(Some(cached)) = self.cache.get_deserialized(&hash) {
                return Ok(cached);
            }
        }

        let result = self.inner.get_logs(filter).await?;

        let json_str = serde_json::to_string(&result).map_err(TransportErrorKind::custom)?;

        let hash = req.params_hash()?;
        let _ = self.cache.put(hash, json_str);

        Ok(result)
    }

    fn get_proof(
        &self,
        address: Address,
        keys: Vec<StorageKey>,
    ) -> RpcWithBlock<(Address, Vec<StorageKey>), EIP1186AccountProofResponse> {
        let cache = self.cache.clone();
        self.inner.get_proof(address, keys.clone()).map_call(move |block_id, call| {
            let req = RequestType::new("eth_getProof", (address, keys)).with_block_id(block_id);
            cache_rpc_call_with_block!(cache, call, req)
        })
    }

    fn get_storage_at(
        &self,
        address: Address,
        key: U256,
    ) -> RpcWithBlock<(Address, U256), StorageValue> {
        let cache = self.cache.clone();
        self.inner.get_storage_at(address, key).map_call(move |block_id, call| {
            let req = RequestType::new("eth_getStorageAt", (address, key)).with_block_id(block_id);
            cache_rpc_call_with_block!(cache, call, req)
        })
    }

    fn get_storage_values(
        &self,
        requests: StorageValuesRequest,
    ) -> RpcWithBlock<(StorageValuesRequest,), StorageValuesResponse> {
        let cache = self.cache.clone();
        self.inner.get_storage_values(requests.clone()).map_call(move |block_id, call| {
            let req = RequestType::new("eth_getStorageValues", (requests,)).with_block_id(block_id);
            cache_rpc_call_with_block!(cache, call, req)
        })
    }

    fn get_transaction_by_hash(
        &self,
        hash: TxHash,
    ) -> ProviderCall<(TxHash,), Option<N::TransactionResponse>> {
        let req = RequestType::new("eth_getTransactionByHash", (hash,));

        let params_hash = req.params_hash().ok();

        if let Some(hash) = params_hash {
            if let Ok(Some(cached)) = self.cache.get_deserialized(&hash) {
                return ProviderCall::BoxedFuture(Box::pin(async move { Ok(cached) }));
            }
        }
        let call = self.inner.get_transaction_by_hash(hash);
        let cache = self.cache.clone();
        ProviderCall::BoxedFuture(Box::pin(async move {
            let result = call.await?;

            if let Some(ref tx) = result {
                // Pending transactions can transition to an included state with additional fields
                // (e.g., block hash/number). Caching pending snapshots can hide these updates.
                if tx.block_hash_num().is_some() {
                    let json_str = serde_json::to_string(tx).map_err(TransportErrorKind::custom)?;
                    let hash = req.params_hash()?;
                    let _ = cache.put(hash, json_str);
                }
            }

            Ok(result)
        }))
    }

    fn get_raw_transaction_by_hash(&self, hash: TxHash) -> ProviderCall<(TxHash,), Option<Bytes>> {
        let req = RequestType::new("eth_getRawTransactionByHash", (hash,));

        let params_hash = req.params_hash().ok();

        if let Some(hash) = params_hash {
            if let Ok(Some(cached)) = self.cache.get_deserialized(&hash) {
                return ProviderCall::BoxedFuture(Box::pin(async move { Ok(cached) }));
            }
        }

        let call = self.inner.get_raw_transaction_by_hash(hash);
        let cache = self.cache.clone();
        ProviderCall::BoxedFuture(Box::pin(async move {
            let result = call.await?;

            if let Some(ref tx) = result {
                let json_str = serde_json::to_string(tx).map_err(TransportErrorKind::custom)?;
                let hash = req.params_hash()?;
                let _ = cache.put(hash, json_str);
            }

            Ok(result)
        }))
    }

    fn get_transaction_receipt(
        &self,
        hash: TxHash,
    ) -> ProviderCall<(TxHash,), Option<N::ReceiptResponse>> {
        let req = RequestType::new("eth_getTransactionReceipt", (hash,));

        let params_hash = req.params_hash().ok();

        if let Some(hash) = params_hash {
            if let Ok(Some(cached)) = self.cache.get_deserialized(&hash) {
                return ProviderCall::BoxedFuture(Box::pin(async move { Ok(cached) }));
            }
        }

        let call = self.inner.get_transaction_receipt(hash);
        let cache = self.cache.clone();
        ProviderCall::BoxedFuture(Box::pin(async move {
            let result = call.await?;

            if let Some(ref receipt) = result {
                let json_str =
                    serde_json::to_string(receipt).map_err(TransportErrorKind::custom)?;
                let hash = req.params_hash()?;
                let _ = cache.put(hash, json_str);
            }

            Ok(result)
        }))
    }

    fn get_transaction_count(
        &self,
        address: Address,
    ) -> RpcWithBlock<Address, U64, u64, fn(U64) -> u64> {
        let cache = self.cache.clone();
        self.inner.get_transaction_count(address).map_call(move |block_id, call| {
            let req = RequestType::new("eth_getTransactionCount", address).with_block_id(block_id);

            if !req.should_cache() {
                return call.into_future();
            }

            let params_hash = req.params_hash().ok();

            if let Some(hash) = params_hash {
                if let Ok(Some(cached)) = cache.get_deserialized::<U64>(&hash) {
                    return ProviderCall::ready(Ok(utils::convert_u64(cached)));
                }
            }

            ProviderCall::BoxedFuture(Box::pin(async move {
                let result = call.await?;

                let json_str = serde_json::to_string(&U64::from(result))
                    .map_err(TransportErrorKind::custom)?;
                let hash = req.params_hash()?;
                let _ = cache.put(hash, json_str);

                Ok(result)
            }))
        })
    }

    fn get_accounts(&self) -> ProviderCall<NoParams, Vec<Address>> {
        self.inner.get_accounts()
    }

    fn get_blob_base_fee(&self) -> ProviderCall<NoParams, U128, u128> {
        self.inner.get_blob_base_fee()
    }

    fn get_block_number(&self) -> ProviderCall<NoParams, U64, BlockNumber> {
        self.inner.get_block_number()
    }

    fn call<'req>(&self, tx: N::TransactionRequest) -> EthCall<N, Bytes> {
        self.inner.call(tx)
    }

    fn call_many<'req>(
        &self,
        bundles: &'req [Bundle],
    ) -> EthCallMany<'req, N, Vec<Vec<EthCallResponse>>> {
        self.inner.call_many(bundles)
    }

    fn simulate<'req>(
        &self,
        payload: &'req SimulatePayload,
    ) -> RpcWithBlock<&'req SimulatePayload, Vec<SimulatedBlock<N::BlockResponse>>> {
        self.inner.simulate(payload)
    }

    fn get_chain_id(&self) -> ProviderCall<NoParams, U64, u64> {
        self.inner.get_chain_id()
    }

    fn create_access_list<'a>(
        &self,
        request: &'a N::TransactionRequest,
    ) -> RpcWithBlock<&'a N::TransactionRequest, AccessListResult> {
        self.inner.create_access_list(request)
    }

    fn estimate_gas<'req>(&self, tx: N::TransactionRequest) -> EthCall<N, U64, u64> {
        self.inner.estimate_gas(tx)
    }

    async fn get_fee_history(
        &self,
        block_count: u64,
        last_block: BlockNumberOrTag,
        reward_percentiles: &[f64],
    ) -> TransportResult<FeeHistory> {
        self.inner.get_fee_history(block_count, last_block, reward_percentiles).await
    }

    fn get_gas_price(&self) -> ProviderCall<NoParams, U128, u128> {
        self.inner.get_gas_price()
    }

    fn get_account_info(
        &self,
        address: Address,
    ) -> RpcWithBlock<Address, alloy_rpc_types_eth::AccountInfo> {
        self.inner.get_account_info(address)
    }

    fn get_account(&self, address: Address) -> RpcWithBlock<Address, alloy_consensus::TrieAccount> {
        self.inner.get_account(address)
    }

    fn get_block(&self, block: BlockId) -> EthGetBlock<N::BlockResponse> {
        self.inner.get_block(block)
    }

    fn get_block_by_hash(&self, hash: BlockHash) -> EthGetBlock<N::BlockResponse> {
        self.inner.get_block_by_hash(hash)
    }

    fn get_block_by_number(&self, number: BlockNumberOrTag) -> EthGetBlock<N::BlockResponse> {
        self.inner.get_block_by_number(number)
    }

    async fn get_block_transaction_count_by_hash(
        &self,
        hash: BlockHash,
    ) -> TransportResult<Option<u64>> {
        self.inner.get_block_transaction_count_by_hash(hash).await
    }

    async fn get_block_transaction_count_by_number(
        &self,
        block_number: BlockNumberOrTag,
    ) -> TransportResult<Option<u64>> {
        self.inner.get_block_transaction_count_by_number(block_number).await
    }

    async fn get_block_access_list(
        &self,
        block: BlockId,
    ) -> TransportResult<Option<BlockAccessList>> {
        self.inner.get_block_access_list(block).await
    }

    async fn get_block_access_list_by_hash(
        &self,
        hash: BlockHash,
    ) -> TransportResult<Option<BlockAccessList>> {
        self.inner.get_block_access_list_by_hash(hash).await
    }

    async fn get_block_access_list_by_number(
        &self,
        number: BlockNumberOrTag,
    ) -> TransportResult<Option<BlockAccessList>> {
        self.inner.get_block_access_list_by_number(number).await
    }

    async fn get_block_access_list_raw(&self, block: BlockId) -> TransportResult<Option<Bytes>> {
        self.inner.get_block_access_list_raw(block).await
    }

    async fn get_header(&self, block: BlockId) -> TransportResult<Option<N::HeaderResponse>> {
        self.inner.get_header(block).await
    }

    async fn get_header_by_hash(
        &self,
        hash: BlockHash,
    ) -> TransportResult<Option<N::HeaderResponse>> {
        self.inner.get_header_by_hash(hash).await
    }

    async fn get_header_by_number(
        &self,
        number: BlockNumberOrTag,
    ) -> TransportResult<Option<N::HeaderResponse>> {
        self.inner.get_header_by_number(number).await
    }

    async fn watch_blocks(&self) -> TransportResult<FilterPollerBuilder<B256>> {
        self.inner.watch_blocks().await
    }

    async fn watch_pending_transactions(&self) -> TransportResult<FilterPollerBuilder<B256>> {
        self.inner.watch_pending_transactions().await
    }

    async fn watch_logs(&self, filter: &Filter) -> TransportResult<FilterPollerBuilder<Log>> {
        self.inner.watch_logs(filter).await
    }

    async fn watch_full_pending_transactions(
        &self,
    ) -> TransportResult<FilterPollerBuilder<N::TransactionResponse>> {
        self.inner.watch_full_pending_transactions().await
    }

    async fn get_filter_changes_dyn(&self, id: U256) -> TransportResult<FilterChanges> {
        self.inner.get_filter_changes_dyn(id).await
    }

    async fn get_filter_logs(&self, id: U256) -> TransportResult<Vec<Log>> {
        self.inner.get_filter_logs(id).await
    }

    async fn uninstall_filter(&self, id: U256) -> TransportResult<bool> {
        self.inner.uninstall_filter(id).await
    }

    async fn watch_pending_transaction(
        &self,
        config: PendingTransactionConfig,
    ) -> Result<PendingTransaction, PendingTransactionError> {
        self.inner.watch_pending_transaction(config).await
    }

    fn get_transaction_by_sender_nonce(
        &self,
        sender: Address,
        nonce: u64,
    ) -> ProviderCall<(Address, U64), Option<N::TransactionResponse>> {
        self.inner.get_transaction_by_sender_nonce(sender, nonce)
    }

    fn get_transaction_by_block_hash_and_index(
        &self,
        block_hash: B256,
        index: usize,
    ) -> ProviderCall<(B256, Index), Option<N::TransactionResponse>> {
        self.inner.get_transaction_by_block_hash_and_index(block_hash, index)
    }

    fn get_raw_transaction_by_block_hash_and_index(
        &self,
        block_hash: B256,
        index: usize,
    ) -> ProviderCall<(B256, Index), Option<Bytes>> {
        self.inner.get_raw_transaction_by_block_hash_and_index(block_hash, index)
    }

    fn get_transaction_by_block_number_and_index(
        &self,
        block_number: BlockNumberOrTag,
        index: usize,
    ) -> ProviderCall<(BlockNumberOrTag, Index), Option<N::TransactionResponse>> {
        self.inner.get_transaction_by_block_number_and_index(block_number, index)
    }

    fn get_raw_transaction_by_block_number_and_index(
        &self,
        block_number: BlockNumberOrTag,
        index: usize,
    ) -> ProviderCall<(BlockNumberOrTag, Index), Option<Bytes>> {
        self.inner.get_raw_transaction_by_block_number_and_index(block_number, index)
    }

    async fn get_uncle(&self, tag: BlockId, idx: u64) -> TransportResult<Option<N::BlockResponse>> {
        self.inner.get_uncle(tag, idx).await
    }

    async fn get_uncle_count(&self, tag: BlockId) -> TransportResult<u64> {
        self.inner.get_uncle_count(tag).await
    }

    fn get_max_priority_fee_per_gas(&self) -> ProviderCall<NoParams, U128, u128> {
        self.inner.get_max_priority_fee_per_gas()
    }

    async fn new_block_filter(&self) -> TransportResult<U256> {
        self.inner.new_block_filter().await
    }

    async fn new_filter(&self, filter: &Filter) -> TransportResult<U256> {
        self.inner.new_filter(filter).await
    }

    async fn new_pending_transactions_filter(&self, full: bool) -> TransportResult<U256> {
        self.inner.new_pending_transactions_filter(full).await
    }

    async fn send_raw_transaction(
        &self,
        encoded_tx: &[u8],
    ) -> TransportResult<PendingTransactionBuilder<N>> {
        self.inner.send_raw_transaction(encoded_tx).await
    }

    async fn send_raw_transaction_sync(
        &self,
        encoded_tx: &[u8],
    ) -> TransportResult<N::ReceiptResponse> {
        self.inner.send_raw_transaction_sync(encoded_tx).await
    }

    async fn send_raw_transaction_conditional(
        &self,
        encoded_tx: &[u8],
        conditional: TransactionConditional,
    ) -> TransportResult<PendingTransactionBuilder<N>> {
        self.inner.send_raw_transaction_conditional(encoded_tx, conditional).await
    }

    async fn send_transaction_internal(
        &self,
        tx: SendableTx<N>,
    ) -> TransportResult<PendingTransactionBuilder<N>> {
        self.inner.send_transaction_internal(tx).await
    }

    async fn send_transaction_sync_internal(
        &self,
        tx: SendableTx<N>,
    ) -> TransportResult<N::ReceiptResponse> {
        self.inner.send_transaction_sync_internal(tx).await
    }

    async fn sign_transaction(&self, tx: N::TransactionRequest) -> TransportResult<Bytes> {
        self.inner.sign_transaction(tx).await
    }

    async fn fill_transaction(
        &self,
        tx: N::TransactionRequest,
    ) -> TransportResult<FillTransaction<N::TxEnvelope>>
    where
        N::TxEnvelope: RpcRecv,
    {
        self.inner.fill_transaction(tx).await
    }

    async fn fill_and_sign_transaction(
        &self,
        tx: N::TransactionRequest,
    ) -> TransportResult<N::TxEnvelope> {
        self.inner.fill_and_sign_transaction(tx).await
    }

    #[cfg(feature = "pubsub")]
    fn subscribe_blocks(&self) -> GetSubscription<(SubscriptionKind,), N::HeaderResponse> {
        self.inner.subscribe_blocks()
    }

    #[cfg(feature = "pubsub")]
    fn subscribe_pending_transactions(&self) -> GetSubscription<(SubscriptionKind,), B256> {
        self.inner.subscribe_pending_transactions()
    }

    #[cfg(feature = "pubsub")]
    fn subscribe_full_pending_transactions(
        &self,
    ) -> GetSubscription<(SubscriptionKind, Params), N::TransactionResponse> {
        self.inner.subscribe_full_pending_transactions()
    }

    #[cfg(feature = "pubsub")]
    fn subscribe_logs(&self, filter: &Filter) -> GetSubscription<(SubscriptionKind, Params), Log> {
        self.inner.subscribe_logs(filter)
    }

    #[cfg(feature = "pubsub")]
    async fn unsubscribe(&self, id: B256) -> TransportResult<()> {
        self.inner.unsubscribe(id).await
    }

    fn syncing(&self) -> ProviderCall<NoParams, SyncStatus> {
        self.inner.syncing()
    }

    fn get_client_version(&self) -> ProviderCall<NoParams, String> {
        self.inner.get_client_version()
    }

    fn get_sha3(&self, data: &[u8]) -> ProviderCall<(String,), B256> {
        self.inner.get_sha3(data)
    }

    fn get_net_version(&self) -> ProviderCall<NoParams, U64, u64> {
        self.inner.get_net_version()
    }

    async fn raw_request_dyn(
        &self,
        method: Cow<'static, str>,
        params: &RawValue,
    ) -> TransportResult<Box<RawValue>> {
        self.inner.raw_request_dyn(method, params).await
    }

    fn transaction_request(&self) -> N::TransactionRequest {
        self.inner.transaction_request()
    }
}

/// Internal type to handle different types of requests and generating their param hashes.
struct RequestType<Params: RpcSend> {
    method: &'static str,
    params: Params,
    block_id: Option<BlockId>,
}

impl<Params: RpcSend> RequestType<Params> {
    const fn new(method: &'static str, params: Params) -> Self {
        Self { method, params, block_id: None }
    }

    const fn with_block_id(mut self, block_id: BlockId) -> Self {
        self.block_id = Some(block_id);
        self
    }

    fn params_hash(&self) -> TransportResult<B256> {
        // Merge the block_id + method + params and hash them.
        // Ignoring all other BlockIds than BlockId::Hash and
        // BlockId::Number(BlockNumberOrTag::Number(_)).
        let hash = serde_json::to_string(&self.params())
            .map(|p| {
                keccak256(
                    match self.block_id {
                        Some(BlockId::Hash(rpc_block_hash)) => {
                            format!("{}{}{}", rpc_block_hash, self.method(), p)
                        }
                        Some(BlockId::Number(BlockNumberOrTag::Number(number))) => {
                            format!("{}{}{}", number, self.method(), p)
                        }
                        _ => format!("{}{}", self.method(), p),
                    }
                    .as_bytes(),
                )
            })
            .map_err(RpcError::ser_err)?;

        Ok(hash)
    }

    const fn method(&self) -> &'static str {
        self.method
    }

    fn params(&self) -> Params {
        self.params.clone()
    }

    /// Returns true for an explicit block number or a block hash without a canonicality
    /// requirement.
    const fn should_cache(&self) -> bool {
        if let Some(block_id) = self.block_id {
            return match block_id {
                BlockId::Hash(hash) => !matches!(hash.require_canonical, Some(true)),
                BlockId::Number(BlockNumberOrTag::Number(_)) => true,
                _ => false,
            };
        }

        // Treat absence of BlockId as tag-based (e.g., 'latest'), which is non-deterministic
        // and should not be cached.
        false
    }
}

#[derive(Debug, Serialize, Deserialize)]
struct FsCacheEntry {
    /// Hash of the request params
    key: B256,
    /// Serialized response to the request from which the hash was computed.
    value: String,
}

/// Shareable cache.
#[derive(Debug, Clone)]
pub struct SharedCache {
    inner: Arc<RwLock<LruCache<B256, String, alloy_primitives::map::FbBuildHasher<32>>>>,
    max_items: NonZero<usize>,
}

impl SharedCache {
    /// Instantiate a new shared cache.
    pub fn new(max_items: u32) -> Self {
        let max_items = NonZero::new(max_items as usize).unwrap_or(NonZero::<usize>::MIN);
        let inner = Arc::new(RwLock::new(LruCache::with_hasher(max_items, Default::default())));
        Self { inner, max_items }
    }

    /// Maximum number of items that can be stored in the cache.
    pub const fn max_items(&self) -> u32 {
        self.max_items.get() as u32
    }

    /// Puts a value into the cache and returns whether an existing value was replaced.
    pub fn put(&self, key: B256, value: String) -> TransportResult<bool> {
        Ok(self.inner.write().put(key, value).is_some())
    }

    /// Gets a value from the cache, if it exists.
    pub fn get(&self, key: &B256) -> Option<String> {
        // Need to acquire a write guard to change the order of keys in LRU cache.
        self.inner.write().get(key).cloned()
    }

    /// Get deserialized value from the cache.
    pub fn get_deserialized<T>(&self, key: &B256) -> TransportResult<Option<T>>
    where
        T: for<'de> Deserialize<'de>,
    {
        let Some(cached) = self.get(key) else { return Ok(None) };
        let result = serde_json::from_str(&cached).map_err(TransportErrorKind::custom)?;
        Ok(Some(result))
    }

    /// Saves the cache to a file specified by the path.
    /// If the files does not exist, it creates one.
    /// If the file exists, it overwrites it.
    pub fn save_cache(&self, path: PathBuf) -> TransportResult<()> {
        let entries: Vec<FsCacheEntry> = {
            self.inner
                .read()
                .iter()
                .map(|(key, value)| FsCacheEntry { key: *key, value: value.clone() })
                .collect()
        };
        let file = std::fs::File::create(path).map_err(TransportErrorKind::custom)?;
        serde_json::to_writer(file, &entries).map_err(TransportErrorKind::custom)?;
        Ok(())
    }

    /// Loads entries from a file and merges them into the existing cache.
    /// The loaded entries retain their relative order from most to least recently used.
    ///
    /// Existing keys may be replaced, and entries beyond the configured capacity are evicted
    /// according to the LRU policy. If the file does not exist, this returns without error.
    ///
    /// Entries are not tagged with a chain, so only load a file saved from a cache for the same
    /// chain.
    pub fn load_cache(&self, path: PathBuf) -> TransportResult<()> {
        if !path.exists() {
            return Ok(());
        };
        let file = std::fs::File::open(path).map_err(TransportErrorKind::custom)?;
        let file = BufReader::new(file);
        let entries: Vec<FsCacheEntry> =
            serde_json::from_reader(file).map_err(TransportErrorKind::custom)?;
        let mut cache = self.inner.write();
        // `save_cache` writes the most recently used entries first, and `put` promotes each entry.
        for entry in entries.into_iter().rev() {
            cache.put(entry.key, entry.value);
        }

        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ProviderBuilder;
    use alloy_network::TransactionBuilder;
    use alloy_node_bindings::{
        utils::{run_with_tempdir, run_with_tempdir_sync},
        Anvil,
    };
    use alloy_primitives::{b256, bytes, hex, utils::Unit, Bytes, FixedBytes};
    use alloy_rpc_types_eth::{BlockId, Transaction, TransactionReceipt, TransactionRequest};
    use alloy_transport::mock::Asserter;

    #[test]
    fn load_cache_preserves_recency() {
        run_with_tempdir_sync("cache-recency", |dir| {
            let path = dir.join("cache.json");
            let [a, b, c] = [1, 2, 3].map(B256::repeat_byte);
            let cache = SharedCache::new(2);
            cache.put(a, "a".into()).unwrap();
            cache.put(b, "b".into()).unwrap();
            assert_eq!(cache.get(&a).as_deref(), Some("a"));
            cache.save_cache(path.clone()).unwrap();

            let restored = SharedCache::new(2);
            restored.load_cache(path.clone()).unwrap();
            restored.put(c, "c".into()).unwrap();
            assert_eq!(restored.get(&a).as_deref(), Some("a"));
            assert_eq!(restored.get(&b), None);

            let smaller = SharedCache::new(1);
            smaller.load_cache(path).unwrap();
            assert_eq!(smaller.get(&a).as_deref(), Some("a"));
            assert_eq!(smaller.get(&b), None);
        });
    }

    #[tokio::test]
    async fn preserves_inner_balance_override() {
        struct BalanceProvider(RootProvider, Arc<std::sync::atomic::AtomicUsize>);

        impl Provider for BalanceProvider {
            fn root(&self) -> &RootProvider {
                &self.0
            }

            fn get_balance(&self, _address: Address) -> RpcWithBlock<Address, U256> {
                let calls = self.1.clone();
                RpcWithBlock::new_provider(move |_| {
                    calls.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
                    ProviderCall::ready(Ok(U256::from(42)))
                })
            }
        }

        let asserter = Asserter::new();
        asserter.push_success(&U256::from(7));
        let root = ProviderBuilder::new()
            .disable_recommended_fillers()
            .connect_mocked_client(asserter.clone());
        let calls = Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let provider =
            CacheProvider::new(BalanceProvider(root, calls.clone()), SharedCache::new(10));

        assert_eq!(provider.get_balance(Address::ZERO).await.unwrap(), U256::from(42));
        for _ in 0..2 {
            assert_eq!(
                provider.get_balance(Address::ZERO).number(42).await.unwrap(),
                U256::from(42)
            );
        }
        assert_eq!(calls.load(std::sync::atomic::Ordering::Relaxed), 2);
        assert_eq!(asserter.read_q().len(), 1);
    }

    #[tokio::test]
    async fn forwards_uncached_methods_to_inner() {
        struct ChainIdProvider(RootProvider);

        impl Provider for ChainIdProvider {
            fn root(&self) -> &RootProvider {
                &self.0
            }

            fn get_chain_id(&self) -> ProviderCall<NoParams, U64, u64> {
                ProviderCall::ready(Ok(42))
            }
        }

        let asserter = Asserter::new();
        let root = ProviderBuilder::new()
            .disable_recommended_fillers()
            .connect_mocked_client(asserter.clone());
        let provider = CacheProvider::new(ChainIdProvider(root), SharedCache::new(10));

        assert_eq!(provider.get_chain_id().await.unwrap(), 42);
        assert!(asserter.read_q().is_empty());
    }

    #[tokio::test]
    async fn forwards_uncached_block_methods_with_inner_default_block() {
        let asserter = Asserter::new();
        let blocks = Arc::new(RwLock::new(Vec::new()));
        let transport = tower::ServiceBuilder::new()
            .map_request({
                let blocks = blocks.clone();
                move |request: alloy_json_rpc::RequestPacket| {
                    let params = request.as_single().unwrap().params().unwrap();
                    let (_, block): (serde_json::Value, BlockId) =
                        serde_json::from_str(params.get()).unwrap();
                    blocks.write().push(block);
                    request
                }
            })
            .service(alloy_transport::mock::MockTransport::new(asserter.clone()));
        let root = ProviderBuilder::new()
            .disable_recommended_fillers()
            .connect_client(alloy_rpc_client::RpcClient::new(transport, true));
        let inner = crate::layers::BlockIdProvider::new(root, BlockId::number(42));
        let provider = CacheLayer::new(10).layer(inner);

        asserter.push_success(&U64::from(21_000));
        assert_eq!(provider.estimate_gas(TransactionRequest::default()).await.unwrap(), 21_000);
        assert_eq!(*blocks.read(), [BlockId::number(42)]);
    }

    #[tokio::test]
    async fn preserves_inner_default_block_and_explicit_overrides() {
        let cache_layer = CacheLayer::new(10);
        let cache = cache_layer.cache();
        let asserter = Asserter::new();
        let blocks = Arc::new(RwLock::new(Vec::new()));
        let transport = tower::ServiceBuilder::new()
            .map_request({
                let blocks = blocks.clone();
                move |request: alloy_json_rpc::RequestPacket| {
                    let params = request.as_single().unwrap().params().unwrap();
                    let (_, block): (Address, BlockId) =
                        serde_json::from_str(params.get()).unwrap();
                    blocks.write().push(block);
                    request
                }
            })
            .service(alloy_transport::mock::MockTransport::new(asserter.clone()));
        let root = ProviderBuilder::new()
            .disable_recommended_fillers()
            .connect_client(alloy_rpc_client::RpcClient::new(transport, true));
        let inner = crate::layers::BlockIdProvider::new(root, BlockId::number(42));
        let provider = cache_layer.layer(inner);
        let address = Address::ZERO;
        let default_key = RequestType::new("eth_getBalance", address)
            .with_block_id(BlockId::number(42))
            .params_hash()
            .unwrap();

        asserter.push_success(&U256::from(3));
        assert_eq!(provider.get_balance(address).await.unwrap(), U256::from(3));
        assert_eq!(cache.get_deserialized::<U256>(&default_key).unwrap(), Some(U256::from(3)));
        assert_eq!(provider.get_balance(address).await.unwrap(), U256::from(3));

        asserter.push_success(&U256::from(4));
        assert_eq!(provider.get_balance(address).number(43).await.unwrap(), U256::from(4));
        assert_eq!(provider.get_balance(address).number(43).await.unwrap(), U256::from(4));

        for balance in [5, 6] {
            asserter.push_success(&U256::from(balance));
            assert_eq!(provider.get_balance(address).latest().await.unwrap(), U256::from(balance));
        }
        assert!(asserter.read_q().is_empty());
        assert_eq!(
            *blocks.read(),
            [BlockId::number(42), BlockId::number(43), BlockId::latest(), BlockId::latest()]
        );
    }

    #[tokio::test]
    async fn preserves_inner_nonce_default_block_and_cached_quantity() {
        let cache_layer = CacheLayer::new(10);
        let cache = cache_layer.cache();
        let asserter = Asserter::new();
        let root = ProviderBuilder::new()
            .disable_recommended_fillers()
            .connect_mocked_client(asserter.clone());
        let inner = crate::layers::BlockIdProvider::new(root, BlockId::number(42));
        let provider = cache_layer.layer(inner);
        let address = Address::ZERO;
        let key = RequestType::new("eth_getTransactionCount", address)
            .with_block_id(BlockId::number(42))
            .params_hash()
            .unwrap();

        asserter.push_success(&U64::from(7));
        assert_eq!(provider.get_transaction_count(address).await.unwrap(), 7);
        assert_eq!(cache.get(&key).as_deref(), Some("\"0x7\""));
        assert_eq!(provider.get_transaction_count(address).await.unwrap(), 7);

        asserter.push_success(&U64::from(8));
        assert_eq!(provider.get_transaction_count(address).number(43).await.unwrap(), 8);
        assert_eq!(provider.get_transaction_count(address).number(43).await.unwrap(), 8);

        for nonce in [9, 10] {
            asserter.push_success(&U64::from(nonce));
            assert_eq!(provider.get_transaction_count(address).latest().await.unwrap(), nonce);
        }
        assert!(asserter.read_q().is_empty());
    }

    #[tokio::test]
    async fn preserves_inner_raw_transaction_override_and_caching() {
        struct RawTransactionProvider(RootProvider, Arc<std::sync::atomic::AtomicUsize>);

        impl Provider for RawTransactionProvider {
            fn root(&self) -> &RootProvider {
                &self.0
            }

            fn get_raw_transaction_by_hash(
                &self,
                hash: TxHash,
            ) -> ProviderCall<(TxHash,), Option<Bytes>> {
                let calls = self.1.clone();
                ProviderCall::BoxedFuture(Box::pin(async move {
                    calls.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
                    Ok((hash != B256::ZERO).then_some(bytes!("42")))
                }))
            }
        }

        let asserter = Asserter::new();
        let root =
            ProviderBuilder::new().disable_recommended_fillers().connect_mocked_client(asserter);
        let calls = Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let provider =
            CacheProvider::new(RawTransactionProvider(root, calls.clone()), SharedCache::new(10));
        let hash = B256::with_last_byte(1);

        for _ in 0..2 {
            assert_eq!(
                provider.get_raw_transaction_by_hash(hash).await.unwrap(),
                Some(bytes!("42"))
            );
        }
        assert_eq!(calls.load(std::sync::atomic::Ordering::Relaxed), 1);
        for _ in 0..2 {
            assert_eq!(provider.get_raw_transaction_by_hash(B256::ZERO).await.unwrap(), None);
        }
        assert_eq!(calls.load(std::sync::atomic::Ordering::Relaxed), 3);
    }

    #[tokio::test]
    async fn test_get_proof() {
        run_with_tempdir("get-proof", |dir| async move {
            let cache_layer = CacheLayer::new(100);
            let shared_cache = cache_layer.cache();
            let anvil = Anvil::new().block_time_f64(0.3).spawn();
            let provider = ProviderBuilder::new().layer(cache_layer).connect_http(anvil.endpoint_url());

            let from = anvil.addresses()[0];
            let path = dir.join("rpc-cache-proof.txt");

            shared_cache.load_cache(path.clone()).unwrap();

            let calldata: Bytes = "0x6080604052348015600f57600080fd5b506101f28061001f6000396000f3fe608060405234801561001057600080fd5b50600436106100415760003560e01c80633fb5c1cb146100465780638381f58a14610062578063d09de08a14610080575b600080fd5b610060600480360381019061005b91906100ee565b61008a565b005b61006a610094565b604051610077919061012a565b60405180910390f35b61008861009a565b005b8060008190555050565b60005481565b6000808154809291906100ac90610174565b9190505550565b600080fd5b6000819050919050565b6100cb816100b8565b81146100d657600080fd5b50565b6000813590506100e8816100c2565b92915050565b600060208284031215610104576101036100b3565b5b6000610112848285016100d9565b91505092915050565b610124816100b8565b82525050565b600060208201905061013f600083018461011b565b92915050565b7f4e487b7100000000000000000000000000000000000000000000000000000000600052601160045260246000fd5b600061017f826100b8565b91507fffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffff82036101b1576101b0610145565b5b60018201905091905056fea264697066735822122067ac0f21f648b0cacd1b7260772852ad4a0f63e2cc174168c51a6887fd5197a964736f6c634300081a0033".parse().unwrap();

            let tx = TransactionRequest::default()
                .with_from(from)
                .with_input(calldata)
                .with_max_fee_per_gas(1_000_000_000)
                .with_max_priority_fee_per_gas(1_000_000)
                .with_gas_limit(1_000_000)
                .with_nonce(0);

            let tx_receipt = provider.send_transaction(tx).await.unwrap().get_receipt().await.unwrap();

            let counter_addr = tx_receipt.contract_address.unwrap();

            let keys = vec![
                FixedBytes::with_last_byte(0),
                FixedBytes::with_last_byte(0x1),
                FixedBytes::with_last_byte(0x2),
                FixedBytes::with_last_byte(0x3),
                FixedBytes::with_last_byte(0x4),
            ];

            let proof =
                provider.get_proof(counter_addr, keys.clone()).block_id(1.into()).await.unwrap();
            let proof2 = provider.get_proof(counter_addr, keys).block_id(1.into()).await.unwrap();

            assert_eq!(proof, proof2);

            shared_cache.save_cache(path).unwrap();
        }).await;
    }

    #[tokio::test]
    async fn test_get_tx_by_hash_and_receipt() {
        run_with_tempdir("get-tx-by-hash", |dir| async move {
            let cache_layer = CacheLayer::new(100);
            let shared_cache = cache_layer.cache();
            let anvil = Anvil::new().block_time_f64(0.3).spawn();
            let provider = ProviderBuilder::new()
                .disable_recommended_fillers()
                .layer(cache_layer)
                .connect_http(anvil.endpoint_url());

            let path = dir.join("rpc-cache-tx.txt");
            shared_cache.load_cache(path.clone()).unwrap();

            let req = TransactionRequest::default()
                .from(anvil.addresses()[0])
                .to(Address::repeat_byte(5))
                .value(U256::ZERO)
                .input(bytes!("deadbeef").into());

            let tx_hash = provider
                .send_transaction(req)
                .await
                .expect("failed to send tx")
                .get_receipt()
                .await
                .expect("failed to mine tx")
                .transaction_hash;

            let tx = provider.get_transaction_by_hash(tx_hash).await.unwrap(); // Received from RPC.
            let tx2 = provider.get_transaction_by_hash(tx_hash).await.unwrap(); // Received from
                                                                                // cache.
            assert_eq!(tx, tx2);

            let receipt = provider.get_transaction_receipt(tx_hash).await.unwrap(); // Received from
                                                                                    // RPC.
            let receipt2 = provider.get_transaction_receipt(tx_hash).await.unwrap(); // Received from cache.

            assert_eq!(receipt, receipt2);

            shared_cache.save_cache(path).unwrap();
        })
        .await;
    }

    #[tokio::test]
    async fn test_get_transaction_by_hash_retries_after_none() {
        let cache_layer = CacheLayer::new(100);
        let shared_cache = cache_layer.cache();
        let asserter = Asserter::new();
        let provider = ProviderBuilder::new()
            .disable_recommended_fillers()
            .layer(cache_layer)
            .connect_mocked_client(asserter.clone());

        let tx_hash = b256!("018b2331d461a4aeedf6a1f9cc37463377578244e6a35216057a8370714e798f");
        let req = RequestType::new("eth_getTransactionByHash", (tx_hash,));
        let cache_key = req.params_hash().unwrap();

        let tx: Transaction = serde_json::from_str(
            r#"{"hash":"0x018b2331d461a4aeedf6a1f9cc37463377578244e6a35216057a8370714e798f","nonce":"0x1","blockHash":"0x6e4e53d1de650d5a5ebed19b38321db369ef1dc357904284ecf4d89b8834969c","blockNumber":"0x2","transactionIndex":"0x0","from":"0xf39fd6e51aad88f6f4ce6ab8827279cfffb92266","to":"0x5fbdb2315678afecb367f032d93f642f64180aa3","value":"0x0","gasPrice":"0x3a29f0f8","gas":"0x1c9c380","maxFeePerGas":"0xba43b7400","maxPriorityFeePerGas":"0x5f5e100","input":"0xd09de08a","r":"0xd309309a59a49021281cb6bb41d164c96eab4e50f0c1bd24c03ca336e7bc2bb7","s":"0x28a7f089143d0a1355ebeb2a1b9f0e5ad9eca4303021c1400d61bc23c9ac5319","v":"0x0","yParity":"0x0","chainId":"0x7a69","accessList":[],"type":"0x2"}"#,
        )
        .unwrap();

        asserter.push_success(&Option::<Transaction>::None);
        asserter.push_success(&Some(tx.clone()));

        let first = provider.get_transaction_by_hash(tx_hash).await.unwrap();
        assert_eq!(first, None);
        assert!(shared_cache.get(&cache_key).is_none());

        let second = provider.get_transaction_by_hash(tx_hash).await.unwrap();
        assert_eq!(second, Some(tx));
        assert!(shared_cache.get(&cache_key).is_some());
    }

    #[tokio::test]
    async fn test_hash_canonical_block_ids_do_not_use_cache() {
        let cache_layer = CacheLayer::new(100);
        let shared_cache = cache_layer.cache();
        let asserter = Asserter::new();
        let provider = ProviderBuilder::new()
            .disable_recommended_fillers()
            .layer(cache_layer)
            .connect_mocked_client(asserter.clone());

        let address = Address::repeat_byte(5);
        let block_hash = B256::repeat_byte(0x11);
        let block_id = BlockId::hash_canonical(block_hash);
        let req = RequestType::new("eth_getBalance", address).with_block_id(block_id);
        let cache_key = req.params_hash().unwrap();

        asserter.push_success(&U256::from(456));
        asserter.push_failure_msg("block is not canonical");

        let first = provider.get_balance(address).block_id(block_id).await.unwrap();
        assert_eq!(first, U256::from(456));
        assert!(shared_cache.get(&cache_key).is_none());

        let second = provider.get_balance(address).block_id(block_id).await;
        assert!(second.is_err());
    }

    #[tokio::test]
    async fn test_get_transaction_by_hash_does_not_cache_pending() {
        let cache_layer = CacheLayer::new(100);
        let shared_cache = cache_layer.cache();
        let asserter = Asserter::new();
        let provider = ProviderBuilder::new()
            .disable_recommended_fillers()
            .layer(cache_layer)
            .connect_mocked_client(asserter.clone());

        let tx_hash = b256!("018b2331d461a4aeedf6a1f9cc37463377578244e6a35216057a8370714e798f");
        let req = RequestType::new("eth_getTransactionByHash", (tx_hash,));
        let cache_key = req.params_hash().unwrap();

        let pending_tx: Transaction = serde_json::from_str(
            r#"{"hash":"0x018b2331d461a4aeedf6a1f9cc37463377578244e6a35216057a8370714e798f","nonce":"0x1","blockHash":null,"blockNumber":null,"transactionIndex":null,"from":"0xf39fd6e51aad88f6f4ce6ab8827279cfffb92266","to":"0x5fbdb2315678afecb367f032d93f642f64180aa3","value":"0x0","gasPrice":"0x3a29f0f8","gas":"0x1c9c380","maxFeePerGas":"0xba43b7400","maxPriorityFeePerGas":"0x5f5e100","input":"0xd09de08a","r":"0xd309309a59a49021281cb6bb41d164c96eab4e50f0c1bd24c03ca336e7bc2bb7","s":"0x28a7f089143d0a1355ebeb2a1b9f0e5ad9eca4303021c1400d61bc23c9ac5319","v":"0x0","yParity":"0x0","chainId":"0x7a69","accessList":[],"type":"0x2"}"#,
        )
        .unwrap();

        let mined_tx: Transaction = serde_json::from_str(
            r#"{"hash":"0x018b2331d461a4aeedf6a1f9cc37463377578244e6a35216057a8370714e798f","nonce":"0x1","blockHash":"0x6e4e53d1de650d5a5ebed19b38321db369ef1dc357904284ecf4d89b8834969c","blockNumber":"0x2","transactionIndex":"0x0","from":"0xf39fd6e51aad88f6f4ce6ab8827279cfffb92266","to":"0x5fbdb2315678afecb367f032d93f642f64180aa3","value":"0x0","gasPrice":"0x3a29f0f8","gas":"0x1c9c380","maxFeePerGas":"0xba43b7400","maxPriorityFeePerGas":"0x5f5e100","input":"0xd09de08a","r":"0xd309309a59a49021281cb6bb41d164c96eab4e50f0c1bd24c03ca336e7bc2bb7","s":"0x28a7f089143d0a1355ebeb2a1b9f0e5ad9eca4303021c1400d61bc23c9ac5319","v":"0x0","yParity":"0x0","chainId":"0x7a69","accessList":[],"type":"0x2"}"#,
        )
        .unwrap();

        asserter.push_success(&Some(pending_tx.clone()));
        asserter.push_success(&Some(mined_tx.clone()));

        let first = provider.get_transaction_by_hash(tx_hash).await.unwrap();
        assert_eq!(first, Some(pending_tx));
        assert!(shared_cache.get(&cache_key).is_none());

        let second = provider.get_transaction_by_hash(tx_hash).await.unwrap();
        assert_eq!(second, Some(mined_tx.clone()));
        assert!(shared_cache.get(&cache_key).is_some());

        // Third call should be served from cache.
        let third = provider.get_transaction_by_hash(tx_hash).await.unwrap();
        assert_eq!(third, Some(mined_tx));
    }

    #[tokio::test]
    async fn test_get_raw_transaction_by_hash_retries_after_none() {
        let cache_layer = CacheLayer::new(100);
        let shared_cache = cache_layer.cache();
        let asserter = Asserter::new();
        let provider = ProviderBuilder::new()
            .disable_recommended_fillers()
            .layer(cache_layer)
            .connect_mocked_client(asserter.clone());

        let tx_hash = TxHash::with_last_byte(1);
        let req = RequestType::new("eth_getRawTransactionByHash", (tx_hash,));
        let cache_key = req.params_hash().unwrap();
        let raw_tx = bytes!("deadbeef");

        asserter.push_success(&Option::<Bytes>::None);
        asserter.push_success(&Some(raw_tx.clone()));

        let first = provider.get_raw_transaction_by_hash(tx_hash).await.unwrap();
        assert_eq!(first, None);
        assert!(shared_cache.get(&cache_key).is_none());

        let second = provider.get_raw_transaction_by_hash(tx_hash).await.unwrap();
        assert_eq!(second, Some(raw_tx));
        assert!(shared_cache.get(&cache_key).is_some());
    }

    #[tokio::test]
    async fn test_get_transaction_receipt_retries_after_none() {
        let cache_layer = CacheLayer::new(100);
        let shared_cache = cache_layer.cache();
        let asserter = Asserter::new();
        let provider = ProviderBuilder::new()
            .disable_recommended_fillers()
            .layer(cache_layer)
            .connect_mocked_client(asserter.clone());

        let tx_hash = b256!("ea1093d492a1dcb1bef708f771a99a96ff05dcab81ca76c31940300177fcf49f");
        let req = RequestType::new("eth_getTransactionReceipt", (tx_hash,));
        let cache_key = req.params_hash().unwrap();

        let receipt: TransactionReceipt = serde_json::from_str(
            r#"{
                "transactionHash": "0xea1093d492a1dcb1bef708f771a99a96ff05dcab81ca76c31940300177fcf49f",
                "blockHash": "0x8e38b4dbf6b11fcc3b9dee84fb7986e29ca0a02cecd8977c161ff7333329681e",
                "blockNumber": "0xf4240",
                "logsBloom": "0x00000000000000000000000000000000000800000000000000000000000800000000000000000400000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000008000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000001000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000400000000000000000",
                "gasUsed": "0x723c",
                "root": "0x284d35bf53b82ef480ab4208527325477439c64fb90ef518450f05ee151c8e10",
                "contractAddress": null,
                "cumulativeGasUsed": "0x723c",
                "transactionIndex": "0x0",
                "from": "0x39fa8c5f2793459d6622857e7d9fbb4bd91766d3",
                "to": "0xc083e9947cf02b8ffc7d3090ae9aea72df98fd47",
                "type": "0x0",
                "effectiveGasPrice": "0x12bfb19e60",
                "logs": [
                    {
                        "blockHash": "0x8e38b4dbf6b11fcc3b9dee84fb7986e29ca0a02cecd8977c161ff7333329681e",
                        "address": "0xc083e9947cf02b8ffc7d3090ae9aea72df98fd47",
                        "logIndex": "0x0",
                        "data": "0x00000000000000000000000039fa8c5f2793459d6622857e7d9fbb4bd91766d30000000000000000000000000000000000000000000000056bc75e2d63100000",
                        "removed": false,
                        "topics": [
                            "0xe1fffcc4923d04b559f4d29a8bfc6cda04eb5b0d3c460751c2402c5c5cc9109c"
                        ],
                        "blockNumber": "0xf4240",
                        "transactionIndex": "0x0",
                        "transactionHash": "0xea1093d492a1dcb1bef708f771a99a96ff05dcab81ca76c31940300177fcf49f"
                    }
                ]
            }"#,
        )
        .unwrap();

        asserter.push_success(&Option::<TransactionReceipt>::None);
        asserter.push_success(&Some(receipt.clone()));

        let first = provider.get_transaction_receipt(tx_hash).await.unwrap();
        assert_eq!(first, None);
        assert!(shared_cache.get(&cache_key).is_none());

        let second = provider.get_transaction_receipt(tx_hash).await.unwrap();
        assert_eq!(second, Some(receipt));
        assert!(shared_cache.get(&cache_key).is_some());
    }

    #[tokio::test]
    async fn test_block_receipts() {
        run_with_tempdir("get-block-receipts", |dir| async move {
            let cache_layer = CacheLayer::new(100);
            let shared_cache = cache_layer.cache();
            let anvil = Anvil::new().spawn();
            let provider = ProviderBuilder::new().layer(cache_layer).connect_http(anvil.endpoint_url());

            let path = dir.join("rpc-cache-block-receipts.txt");
            shared_cache.load_cache(path.clone()).unwrap();

            // Send txs

            let receipt = provider
                    .send_raw_transaction(
                        // Transfer 1 ETH from default EOA address to the Genesis address.
                        bytes!("f865808477359400825208940000000000000000000000000000000000000000018082f4f5a00505e227c1c636c76fac55795db1a40a4d24840d81b40d2fe0cc85767f6bd202a01e91b437099a8a90234ac5af3cb7ca4fb1432e133f75f9a91678eaf5f487c74b").as_ref()
                    )
                    .await.unwrap().get_receipt().await.unwrap();

            let block_number = receipt.block_number.unwrap();

            let receipts =
                provider.get_block_receipts(block_number.into()).await.unwrap(); // Received from RPC.
            let receipts2 =
                provider.get_block_receipts(block_number.into()).await.unwrap(); // Received from cache.
            assert_eq!(receipts, receipts2);

            assert!(receipts.is_some_and(|r| r[0] == receipt));

            shared_cache.save_cache(path).unwrap();
        })
        .await
    }

    #[tokio::test]
    async fn test_get_balance() {
        run_with_tempdir("get-balance", |dir| async move {
            let cache_layer = CacheLayer::new(100);
            let cache_layer2 = cache_layer.clone();
            let shared_cache = cache_layer.cache();
            let anvil = Anvil::new().spawn();
            let provider = ProviderBuilder::new()
                .disable_recommended_fillers()
                .layer(cache_layer)
                .connect_http(anvil.endpoint_url());

            let path = dir.join("rpc-cache-balance.txt");
            shared_cache.load_cache(path.clone()).unwrap();

            let to = Address::repeat_byte(5);

            // Send a transaction to change balance
            let req = TransactionRequest::default()
                .from(anvil.addresses()[0])
                .to(to)
                .value(Unit::ETHER.wei());

            let receipt = provider
                .send_transaction(req)
                .await
                .expect("failed to send tx")
                .get_receipt()
                .await
                .unwrap();
            let block_number = receipt.block_number.unwrap();

            // Get balance from RPC (populates cache)
            let balance = provider.get_balance(to).block_id(block_number.into()).await.unwrap();
            assert_eq!(balance, Unit::ETHER.wei());

            // Drop anvil to ensure second call can't hit RPC
            drop(anvil);

            // Create new provider with same cache but dead endpoint
            let provider2 = ProviderBuilder::new()
                .disable_recommended_fillers()
                .layer(cache_layer2)
                .connect_http("http://localhost:1".parse().unwrap());

            // This only succeeds if cache is hit
            let balance2 = provider2.get_balance(to).block_id(block_number.into()).await.unwrap();
            assert_eq!(balance, balance2);

            shared_cache.save_cache(path).unwrap();
        })
        .await;
    }

    #[tokio::test]
    async fn test_get_code() {
        run_with_tempdir("get-code", |dir| async move {
            let cache_layer = CacheLayer::new(100);
            let shared_cache = cache_layer.cache();
            let provider = ProviderBuilder::new().disable_recommended_fillers().with_gas_estimation().layer(cache_layer).connect_anvil_with_wallet();

            let path = dir.join("rpc-cache-code.txt");
            shared_cache.load_cache(path.clone()).unwrap();

            let bytecode = hex::decode(
                // solc v0.8.26; solc Counter.sol --via-ir --optimize --bin
                "6080806040523460135760df908160198239f35b600080fdfe6080806040526004361015601257600080fd5b60003560e01c9081633fb5c1cb1460925781638381f58a146079575063d09de08a14603c57600080fd5b3460745760003660031901126074576000546000198114605e57600101600055005b634e487b7160e01b600052601160045260246000fd5b600080fd5b3460745760003660031901126074576020906000548152f35b34607457602036600319011260745760043560005500fea2646970667358221220e978270883b7baed10810c4079c941512e93a7ba1cd1108c781d4bc738d9090564736f6c634300081a0033"
            ).unwrap();
            let tx = TransactionRequest::default().with_nonce(0).with_deploy_code(bytecode).with_chain_id(31337);

            let receipt = provider.send_transaction(tx).await.unwrap().get_receipt().await.unwrap();

            let counter_addr = receipt.contract_address.unwrap();

            let block_id = BlockId::number(receipt.block_number.unwrap());

            let code = provider.get_code_at(counter_addr).block_id(block_id).await.unwrap(); // Received from RPC.
            let code2 = provider.get_code_at(counter_addr).block_id(block_id).await.unwrap(); // Received from cache.
            assert_eq!(code, code2);

            shared_cache.save_cache(path).unwrap();
        })
        .await;
    }

    #[cfg(all(test, feature = "anvil-api"))]
    #[tokio::test]
    async fn test_get_storage_at_different_block_ids() {
        use crate::ext::AnvilApi;

        run_with_tempdir("get-code-different-block-id", |dir| async move {
            let cache_layer = CacheLayer::new(100);
            let shared_cache = cache_layer.cache();
            let provider = ProviderBuilder::new().disable_recommended_fillers().with_gas_estimation().layer(cache_layer).connect_anvil_with_wallet();

            let path = dir.join("rpc-cache-code.txt");
            shared_cache.load_cache(path.clone()).unwrap();

            let bytecode = hex::decode(
                // solc v0.8.26; solc Counter.sol --via-ir --optimize --bin
                "6080806040523460135760df908160198239f35b600080fdfe6080806040526004361015601257600080fd5b60003560e01c9081633fb5c1cb1460925781638381f58a146079575063d09de08a14603c57600080fd5b3460745760003660031901126074576000546000198114605e57600101600055005b634e487b7160e01b600052601160045260246000fd5b600080fd5b3460745760003660031901126074576020906000548152f35b34607457602036600319011260745760043560005500fea2646970667358221220e978270883b7baed10810c4079c941512e93a7ba1cd1108c781d4bc738d9090564736f6c634300081a0033"
            ).unwrap();

            let tx = TransactionRequest::default().with_nonce(0).with_deploy_code(bytecode).with_chain_id(31337);
            let receipt = provider.send_transaction(tx).await.unwrap().get_receipt().await.unwrap();
            let counter_addr = receipt.contract_address.unwrap();
            let block_id = BlockId::number(receipt.block_number.unwrap());

            let counter = provider.get_storage_at(counter_addr, U256::ZERO).block_id(block_id).await.unwrap(); // Received from RPC.
            assert_eq!(counter, U256::ZERO);
            let counter_cached = provider.get_storage_at(counter_addr, U256::ZERO).block_id(block_id).await.unwrap(); // Received from cache.
            assert_eq!(counter, counter_cached);

            provider.anvil_mine(Some(1), None).await.unwrap();

            // Send a tx incrementing the counter
            let tx2 = TransactionRequest::default().with_nonce(1).to(counter_addr).input(hex::decode("d09de08a").unwrap().into()).with_chain_id(31337);
            let receipt2 = provider.send_transaction(tx2).await.unwrap().get_receipt().await.unwrap();
            let block_id2 = BlockId::number(receipt2.block_number.unwrap());

            let counter2 = provider.get_storage_at(counter_addr, U256::ZERO).block_id(block_id2).await.unwrap(); // Received from RPC
            assert_eq!(counter2, U256::from(1));
            let counter2_cached = provider.get_storage_at(counter_addr, U256::ZERO).block_id(block_id2).await.unwrap(); // Received from cache.
            assert_eq!(counter2, counter2_cached);

            shared_cache.save_cache(path).unwrap();
        })
        .await;
    }

    #[tokio::test]
    async fn test_get_transaction_count() {
        run_with_tempdir("get-tx-count", |dir| async move {
            let cache_layer = CacheLayer::new(100);
            // CacheLayer uses Arc internally, so cloning shares the same cache.
            let cache_layer2 = cache_layer.clone();
            let shared_cache = cache_layer.cache();
            let anvil = Anvil::new().spawn();
            let provider = ProviderBuilder::new()
                .disable_recommended_fillers()
                .layer(cache_layer)
                .connect_http(anvil.endpoint_url());

            let path = dir.join("rpc-cache-tx-count.txt");
            shared_cache.load_cache(path.clone()).unwrap();

            let address = anvil.addresses()[0];

            // Send a transaction to increase the nonce
            let req = TransactionRequest::default()
                .from(address)
                .to(Address::repeat_byte(5))
                .value(U256::ZERO)
                .input(bytes!("deadbeef").into());

            let receipt = provider
                .send_transaction(req)
                .await
                .expect("failed to send tx")
                .get_receipt()
                .await
                .unwrap();
            let block_number = receipt.block_number.unwrap();

            // Get transaction count from RPC (populates cache)
            let count = provider
                .get_transaction_count(address)
                .block_id(block_number.into())
                .await
                .unwrap();
            assert_eq!(count, 1);

            // Drop anvil to ensure second call can't hit RPC
            drop(anvil);

            // Create new provider with same cache but dead endpoint
            let provider2 = ProviderBuilder::new()
                .disable_recommended_fillers()
                .layer(cache_layer2)
                .connect_http("http://localhost:1".parse().unwrap());

            // This only succeeds if cache is hit
            let count2 = provider2
                .get_transaction_count(address)
                .block_id(block_number.into())
                .await
                .unwrap();
            assert_eq!(count, count2);

            shared_cache.save_cache(path).unwrap();
        })
        .await;
    }
}
