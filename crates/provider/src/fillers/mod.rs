//! Transaction fillers.
//!
//! Fillers decorate a [`Provider`], filling transaction details before they
//! are sent to the network, like nonces, gas limits, and gas prices.
//!
//! Fillers are called before any other layer in the provider.
//!
//! # Implementing a filler
//!
//! Fillers implement the [`TxFiller`] trait. Before a filler is called, [`TxFiller::status`] is
//! called to determine whether the filler has any work to do. If this function returns
//! [`FillerControlFlow::Ready`], the filler will be called.
//!
//! # Composing fillers
//!
//! To layer fillers, a utility filler is provided called [`JoinFill`], which is a composition of
//! two fillers, left and right. Ready fillers prepare concurrently, then apply their prepared
//! values from left to right. Synchronous filling also runs from left to right.
//!
//! [`Provider`]: crate::Provider

mod chain_id;
use alloy_eips::{eip7928::BlockAccessList, BlockId, BlockNumberOrTag, Encodable2718};
use alloy_primitives::{
    Address, BlockHash, BlockNumber, StorageKey, StorageValue, TxHash, B256, U128, U256,
};
use alloy_rpc_client::NoParams;
#[cfg(feature = "pubsub")]
use alloy_rpc_types_eth::pubsub::{Params, SubscriptionKind};
use alloy_rpc_types_eth::{Bundle, Index, SyncStatus};
pub use chain_id::ChainIdFiller;
use std::borrow::Cow;

mod wallet;
pub use wallet::WalletFiller;

mod nonce;
pub use nonce::{CachedNonceManager, NonceFiller, NonceManager, SimpleNonceManager};

mod gas;
pub use gas::{
    BlobGasEstimator, BlobGasEstimatorFn, BlobGasEstimatorFunction, BlobGasFiller, GasFillable,
    GasFiller,
};

mod join_fill;
pub use join_fill::JoinFill;
use tracing::error;

#[cfg(feature = "pubsub")]
use crate::GetSubscription;
use crate::{
    provider::SendableTx, EthCall, EthCallMany, EthGetBlock, FilterPollerBuilder, Identity,
    PendingTransaction, PendingTransactionBuilder, PendingTransactionConfig,
    PendingTransactionError, Provider, ProviderCall, ProviderLayer, RootProvider, RpcWithBlock,
    SendableTxErr,
};
use alloy_json_rpc::{RpcError, RpcRecv};
use alloy_network::{AnyNetwork, Ethereum, Network, TransactionBuilder};
use alloy_primitives::{Bytes, U64};
use alloy_rpc_types_eth::{
    erc4337::TransactionConditional,
    simulate::{SimulatePayload, SimulatedBlock},
    AccessListResult, EIP1186AccountProofResponse, EthCallResponse, FeeHistory, FillTransaction,
    Filter, FilterChanges, Log, StorageValuesRequest, StorageValuesResponse,
};
use alloy_transport::{TransportError, TransportResult};
use async_trait::async_trait;
use futures_utils_wasm::impl_future;
use serde_json::value::RawValue;
use std::marker::PhantomData;

/// The recommended filler, a preconfigured set of layers handling gas estimation, nonce
/// management, and chain-id fetching.
pub type RecommendedFiller =
    JoinFill<JoinFill<JoinFill<Identity, GasFiller>, NonceFiller>, ChainIdFiller>;

/// Error type for failures in the `fill_envelope` function.
#[derive(Debug, thiserror::Error)]
pub enum FillEnvelopeError<T> {
    /// A transport error occurred during the filling process.
    #[error("transport error during filling: {0}")]
    Transport(TransportError),

    /// The transaction is not ready to be converted to an envelope.
    #[error("transaction not ready: {0}")]
    NotReady(SendableTxErr<T>),
}

/// The control flow for a filler.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum FillerControlFlow {
    /// The filler is missing a required property.
    ///
    /// To allow joining fillers while preserving their associated missing
    /// lists, this variant contains a list of `(name, missing)` tuples. When
    /// absorbing another control flow, if both are missing, the missing lists
    /// are combined.
    Missing(Vec<(&'static str, Vec<&'static str>)>),
    /// The filler is ready to fill in the transaction request.
    Ready,
    /// The filler has filled in all properties that it can fill.
    Finished,
}

impl FillerControlFlow {
    /// Absorb the control flow of another filler.
    ///
    /// # Behavior:
    /// - If either is finished, return the unfinished one
    /// - If either is ready, return ready.
    /// - If both are missing, return missing.
    pub fn absorb(self, other: Self) -> Self {
        if other.is_finished() {
            return self;
        }

        if self.is_finished() {
            return other;
        }

        if other.is_ready() || self.is_ready() {
            return Self::Ready;
        }

        if let (Self::Missing(mut a), Self::Missing(b)) = (self, other) {
            a.extend(b);
            return Self::Missing(a);
        }

        unreachable!()
    }

    /// Creates a new `Missing` control flow.
    pub fn missing(name: &'static str, missing: Vec<&'static str>) -> Self {
        Self::Missing(vec![(name, missing)])
    }

    /// Returns the filler names and their missing properties if this is [`Self::Missing`],
    /// or `None` if this is [`Self::Ready`] or [`Self::Finished`].
    pub fn as_missing(&self) -> Option<&[(&'static str, Vec<&'static str>)]> {
        match self {
            Self::Missing(missing) => Some(missing),
            _ => None,
        }
    }

    /// Returns `true` if the filler is missing information required to fill in
    /// the transaction request.
    pub const fn is_missing(&self) -> bool {
        matches!(self, Self::Missing(_))
    }

    /// Returns `true` if the filler is ready to fill in the transaction
    /// request.
    pub const fn is_ready(&self) -> bool {
        matches!(self, Self::Ready)
    }

    /// Returns `true` if the filler is finished filling in the transaction
    /// request.
    pub const fn is_finished(&self) -> bool {
        matches!(self, Self::Finished)
    }
}

/// A layer that can fill in a `TransactionRequest` with additional information.
///
/// ## Lifecycle Notes
///
/// The [`FillerControlFlow`] determines the lifecycle of a filler. Fillers
/// may be in one of three states:
/// - **Missing**: The filler is missing a required property to fill in the transaction request.
///   [`TxFiller::status`] should return [`FillerControlFlow::Missing`]. with a list of the missing
///   properties.
/// - **Ready**: The filler is ready to fill in the transaction request. [`TxFiller::status`] should
///   return [`FillerControlFlow::Ready`].
/// - **Finished**: The filler has filled in all properties that it can fill. [`TxFiller::status`]
///   should return [`FillerControlFlow::Finished`].
#[doc(alias = "TransactionFiller")]
pub trait TxFiller<N: Network = Ethereum>: Clone + Send + Sync + std::fmt::Debug {
    /// The properties that this filler retrieves from the RPC. to fill in the
    /// TransactionRequest.
    type Fillable: Send + Sync + 'static;

    /// Joins this filler with another filler to compose multiple fillers.
    fn join_with<T>(self, other: T) -> JoinFill<Self, T>
    where
        T: TxFiller<N>,
    {
        JoinFill::new(self, other)
    }

    /// Return a control-flow enum indicating whether the filler is ready to
    /// fill in the transaction request, or if it is missing required
    /// properties.
    fn status(&self, tx: &N::TransactionRequest) -> FillerControlFlow;

    /// Returns `true` if the filler should continue filling.
    fn continue_filling(&self, tx: &SendableTx<N>) -> bool {
        tx.as_builder().is_some_and(|tx| self.status(tx).is_ready())
    }

    /// Returns `true` if the filler is ready to fill in the transaction request.
    fn ready(&self, tx: &N::TransactionRequest) -> bool {
        self.status(tx).is_ready()
    }

    /// Returns `true` if the filler is finished filling in the transaction request.
    fn finished(&self, tx: &N::TransactionRequest) -> bool {
        self.status(tx).is_finished()
    }

    /// Performs any synchronous filling. This should be called before
    /// [`TxFiller::prepare`] and [`TxFiller::fill`] to fill in any properties
    /// that can be filled synchronously.
    fn fill_sync(&self, tx: &mut SendableTx<N>);

    /// Applies values cached by [`Self::prepare`] before any joined filler can sign the request.
    /// Fillers that do all their work in [`Self::fill`] can use the default implementation.
    fn fill_sync_after_prepare(&self, _tx: &mut SendableTx<N>) {}

    /// Prepares fillable properties, potentially by making an RPC request.
    fn prepare<P: Provider<N>>(
        &self,
        provider: &P,
        tx: &N::TransactionRequest,
    ) -> impl_future!(<Output = TransportResult<Self::Fillable>>);

    /// Fills in the transaction request with the fillable properties.
    fn fill(
        &self,
        fillable: Self::Fillable,
        tx: SendableTx<N>,
    ) -> impl_future!(<Output = TransportResult<SendableTx<N>>>);

    /// Called with a value prepared for `tx` that won't be filled in, because preparing another
    /// filler in the same round failed, so that fillers that reserved state in
    /// [`TxFiller::prepare`] can release it.
    fn release(
        &self,
        fillable: Self::Fillable,
        tx: &N::TransactionRequest,
    ) -> impl_future!(<Output = ()>) {
        let _ = (fillable, tx);
        // This is a no-op by default
        futures::future::ready(())
    }

    /// Fills in the transaction request and try to convert it to an envelope.
    fn fill_envelope(
        &self,
        fillable: Self::Fillable,
        tx: SendableTx<N>,
    ) -> impl_future!(<Output = Result<N::TxEnvelope, FillEnvelopeError<N::TransactionRequest>>>)
    {
        async move {
            let tx = self.fill(fillable, tx).await.map_err(FillEnvelopeError::Transport)?;
            let envelope = tx.try_into_envelope().map_err(FillEnvelopeError::NotReady)?;
            Ok(envelope)
        }
    }

    /// Prepares and fills the transaction request with the fillable properties.
    fn prepare_and_fill<P>(
        &self,
        provider: &P,
        mut tx: SendableTx<N>,
    ) -> impl_future!(<Output = TransportResult<SendableTx<N>>>)
    where
        P: Provider<N>,
    {
        async move {
            if tx.is_envelope() {
                return Ok(tx);
            }

            let fillable =
                self.prepare(provider, tx.as_builder().expect("checked by is_envelope")).await?;

            self.fill_sync_after_prepare(&mut tx);

            self.fill(fillable, tx).await
        }
    }

    /// Prepares transaction request with necessary fillers required for eth_call operations
    /// asynchronously
    fn prepare_call(
        &self,
        tx: &mut N::TransactionRequest,
    ) -> impl_future!(<Output = TransportResult<()>>) {
        let _ = tx;
        // This is a no-op by default
        futures::future::ready(Ok(()))
    }

    /// Prepares transaction request with necessary fillers required for eth_call operations
    /// synchronously.
    ///
    /// Errors stop preparation and are returned when the call or gas estimate is awaited.
    fn prepare_call_sync(&self, tx: &mut N::TransactionRequest) -> TransportResult<()> {
        let _ = tx;
        // No-op default
        Ok(())
    }

    /// Called with the sender and the nonce the fillers filled in when the transaction won't be
    /// sent, because filling it failed after the nonce was filled in (e.g. when signing fails), or
    /// it failed the checks before sending, so that fillers that reserved the nonce can release
    /// it.
    ///
    /// This is not called for a nonce the caller set, or for a transaction that
    /// [`FillProvider::fill`] returns. The nonce is read at the end of the round that filled it
    /// in, so fillers must not overwrite it in that same round.
    fn release_nonce(&self, from: Address, nonce: u64) -> impl_future!(<Output = ()>) {
        let _ = (from, nonce);
        // This is a no-op by default
        futures::future::ready(())
    }
}

/// A [`Provider`] that applies one or more [`TxFiller`]s.
///
/// Fills arbitrary properties in a transaction request by composing multiple
/// fill layers. This struct should always be the outermost layer in a provider
/// stack, and this is enforced when using [`ProviderBuilder::filler`] to
/// construct this layer.
///
/// Users should NOT use this struct directly. Instead, use
/// [`ProviderBuilder::filler`] to construct and apply it to a stack.
///
/// [`ProviderBuilder::filler`]: crate::ProviderBuilder::filler
#[derive(Clone, Debug)]
pub struct FillProvider<F, P, N = Ethereum>
where
    F: TxFiller<N>,
    P: Provider<N>,
    N: Network,
{
    pub(crate) inner: P,
    pub(crate) filler: F,
    _pd: PhantomData<fn() -> N>,
}

impl<F, P, N> FillProvider<F, P, N>
where
    F: TxFiller<N>,
    P: Provider<N>,
    N: Network,
{
    /// Creates a new `FillProvider` with the given filler and inner provider.
    pub fn new(inner: P, filler: F) -> Self {
        Self { inner, filler, _pd: PhantomData }
    }

    /// Returns a reference to the filler.
    pub const fn filler(&self) -> &F {
        &self.filler
    }

    /// Returns a mutable reference to the filler.
    pub const fn filler_mut(&mut self) -> &mut F {
        &mut self.filler
    }

    /// Returns a reference to the inner provider.
    pub const fn inner(&self) -> &P {
        &self.inner
    }

    /// Returns a mutable reference to the inner provider.
    pub const fn inner_mut(&mut self) -> &mut P {
        &mut self.inner
    }

    /// Joins a filler to this provider
    pub fn join_with<Other: TxFiller<N>>(
        self,
        other: Other,
    ) -> FillProvider<JoinFill<F, Other>, P, N> {
        self.filler.join_with(other).layer(self.inner)
    }

    /// Runs the fillers on the transaction until they are finished.
    ///
    /// Also returns the sender and the nonce if the fillers, rather than the caller, filled in the
    /// nonce. They are read in the round that filled in the nonce, so they are the ones the nonce
    /// filler reserved even if a later round changes them, and the sender is known even after the
    /// transaction is signed.
    async fn fill_inner(
        &self,
        mut tx: SendableTx<N>,
    ) -> TransportResult<(SendableTx<N>, Option<(Address, u64)>)> {
        let mut filled = None;
        let mut count = 0;

        while self.filler.continue_filling(&tx) {
            self.filler.fill_sync(&mut tx);
            let unfilled_from = tx
                .as_builder()
                .filter(|tx| filled.is_none() && tx.nonce().is_none())
                .and_then(|tx| tx.from());
            tx = match self.filler.prepare_and_fill(&self.inner, tx).await {
                Ok(tx) => tx,
                Err(err) => {
                    // The nonce filled in an earlier round, e.g. before signing failed, is unused.
                    self.release_filled_nonce(filled).await;
                    return Err(err);
                }
            };
            if let Some(from) = unfilled_from {
                filled = match &tx {
                    SendableTx::Builder(tx) => tx.nonce().map(|nonce| (from, nonce)),
                    SendableTx::Envelope(tx) => {
                        Some((from, alloy_consensus::Transaction::nonce(tx)))
                    }
                };
            }

            count += 1;
            if count >= 20 {
                const ERROR: &str = "Tx filler loop detected. This indicates a bug in some filler implementation. Please file an issue containing this message.";
                error!(
                    ?tx, ?self.filler, loop_iterations = count,
                    ERROR
                );
                self.release_filled_nonce(filled).await;
                return Err(TransportError::local_usage_str(ERROR));
            }
        }
        Ok((tx, filled))
    }

    /// Passes the sender and nonce the fillers filled in, if any, to [`TxFiller::release_nonce`],
    /// since the transaction won't be sent.
    async fn release_filled_nonce(&self, filled: Option<(Address, u64)>) {
        if let Some((from, nonce)) = filled {
            self.filler.release_nonce(from, nonce).await;
        }
    }

    /// Fills the transaction request, using the configured fillers
    ///
    /// # Example
    ///
    /// ```rust
    /// # use alloy_consensus::{TypedTransaction, SignableTransaction};
    /// # use alloy_primitives::{Address, U256};
    /// # use alloy_provider::{Provider, ProviderBuilder};
    /// # use alloy_rpc_types_eth::TransactionRequest;
    /// # use alloy_network::{NetworkTransactionBuilder, TransactionBuilder};
    ///
    /// # #[cfg(feature = "anvil-node")]
    /// async fn example() -> Result<(), Box<dyn std::error::Error>> {
    ///     // Do not add a wallet: this example needs the filled request, not a signed envelope.
    ///     let provider = ProviderBuilder::new().connect_anvil();
    ///     let from = provider
    ///         .get_accounts()
    ///         .await?
    ///         .into_iter()
    ///         .next()
    ///         .expect("Anvil provides funded accounts");
    ///
    ///     let tx_request = TransactionRequest::default()
    ///         .with_from(from)
    ///         .with_to(Address::ZERO)
    ///         .with_value(U256::from(1000));
    ///
    ///     // Fill transaction with provider data
    ///     let filled_tx = provider.fill(tx_request).await?;
    ///
    ///     // Build unsigned transaction
    ///     let typed_tx =
    ///         filled_tx.as_builder().expect("filled tx is a builder").clone().build_unsigned()?;
    ///
    ///     // Encode, e.g. for offline signing
    ///     let mut encoded = Vec::new();
    ///     typed_tx.encode_for_signing(&mut encoded);
    ///
    ///     // Decode unsigned transaction
    ///     let decoded = TypedTransaction::decode_unsigned(&mut encoded.as_slice())?;
    ///
    ///     Ok(())
    /// }
    /// # #[cfg(not(feature = "anvil-node"))]
    /// # fn example() {}
    /// ```
    pub async fn fill(&self, tx: N::TransactionRequest) -> TransportResult<SendableTx<N>> {
        self.fill_inner(SendableTx::Builder(tx)).await.map(|(tx, _)| tx)
    }

    /// Prepares a transaction request for eth_call operations using the configured fillers
    pub fn prepare_call(
        &self,
        mut tx: N::TransactionRequest,
    ) -> TransportResult<N::TransactionRequest> {
        self.filler.prepare_call_sync(&mut tx)?;
        Ok(tx)
    }
}

#[cfg_attr(target_family = "wasm", async_trait(?Send))]
#[cfg_attr(not(target_family = "wasm"), async_trait)]
impl<F, P, N> Provider<N> for FillProvider<F, P, N>
where
    F: TxFiller<N>,
    P: Provider<N>,
    N: Network,
{
    fn root(&self) -> &RootProvider<N> {
        self.inner.root()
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
        let mut tx = tx;
        if let Err(error) = self.filler.prepare_call_sync(&mut tx) {
            return EthCall::error(error);
        }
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
        let mut tx = tx;
        if let Err(error) = self.filler.prepare_call_sync(&mut tx) {
            return EthCall::error(error).map_resp(crate::utils::convert_u64);
        }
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

    fn get_balance(&self, address: Address) -> RpcWithBlock<Address, U256, U256> {
        self.inner.get_balance(address)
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

    fn get_block_receipts(
        &self,
        block: BlockId,
    ) -> ProviderCall<(BlockId,), Option<Vec<N::ReceiptResponse>>> {
        self.inner.get_block_receipts(block)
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

    fn get_code_at(&self, address: Address) -> RpcWithBlock<Address, Bytes> {
        self.inner.get_code_at(address)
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

    async fn get_logs(&self, filter: &Filter) -> TransportResult<Vec<Log>> {
        self.inner.get_logs(filter).await
    }

    fn get_proof(
        &self,
        address: Address,
        keys: Vec<StorageKey>,
    ) -> RpcWithBlock<(Address, Vec<StorageKey>), EIP1186AccountProofResponse> {
        self.inner.get_proof(address, keys)
    }

    fn get_storage_at(
        &self,
        address: Address,
        key: U256,
    ) -> RpcWithBlock<(Address, U256), StorageValue> {
        self.inner.get_storage_at(address, key)
    }

    fn get_storage_values(
        &self,
        requests: StorageValuesRequest,
    ) -> RpcWithBlock<(StorageValuesRequest,), StorageValuesResponse> {
        self.inner.get_storage_values(requests)
    }

    fn get_transaction_by_hash(
        &self,
        hash: TxHash,
    ) -> ProviderCall<(TxHash,), Option<N::TransactionResponse>> {
        self.inner.get_transaction_by_hash(hash)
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

    fn get_raw_transaction_by_hash(&self, hash: TxHash) -> ProviderCall<(TxHash,), Option<Bytes>> {
        self.inner.get_raw_transaction_by_hash(hash)
    }

    fn get_transaction_count(
        &self,
        address: Address,
    ) -> RpcWithBlock<Address, U64, u64, fn(U64) -> u64> {
        self.inner.get_transaction_count(address)
    }

    fn get_transaction_receipt(
        &self,
        hash: TxHash,
    ) -> ProviderCall<(TxHash,), Option<N::ReceiptResponse>> {
        self.inner.get_transaction_receipt(hash)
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
        let (tx, filled) = self.fill_inner(tx).await?;

        if let Some(builder) = tx.as_builder() {
            if let FillerControlFlow::Missing(missing) = self.filler.status(builder) {
                // TODO: improve this.
                // blocked by #431
                let message = format!("missing properties: {missing:?}");
                self.release_filled_nonce(filled).await;
                return Err(RpcError::local_usage_str(&message));
            }
        }

        // Errors in tx building happen further down the stack.
        self.inner.send_transaction_internal(tx).await
    }

    async fn send_transaction_sync_internal(
        &self,
        tx: SendableTx<N>,
    ) -> TransportResult<N::ReceiptResponse> {
        let (tx, filled) = self.fill_inner(tx).await?;

        if let Some(builder) = tx.as_builder() {
            if let FillerControlFlow::Missing(missing) = self.filler.status(builder) {
                let message = format!("missing properties: {missing:?}");
                self.release_filled_nonce(filled).await;
                return Err(RpcError::local_usage_str(&message));
            }
        }

        // Errors in tx building happen further down the stack.
        self.inner.send_transaction_sync_internal(tx).await
    }

    async fn sign_transaction(&self, tx: N::TransactionRequest) -> TransportResult<Bytes> {
        let (tx, filled) = self.fill_inner(SendableTx::Builder(tx)).await?;
        let result = match tx {
            // A local signer (e.g. `WalletFiller`) already produced the signed envelope.
            SendableTx::Envelope(envelope) => Ok(envelope.encoded_2718().into()),
            SendableTx::Builder(tx) => {
                if let FillerControlFlow::Missing(missing) = self.filler.status(&tx) {
                    let message = format!("missing properties: {missing:?}");
                    Err(RpcError::local_usage_str(&message))
                } else {
                    self.inner.sign_transaction(tx).await
                }
            }
        };
        if result.is_err() {
            self.release_filled_nonce(filled).await;
        }
        result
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
        let (tx, filled) = self.fill_inner(SendableTx::Builder(tx)).await?;
        let result = match tx {
            SendableTx::Envelope(envelope) => Ok(envelope),
            SendableTx::Builder(tx) => {
                if let FillerControlFlow::Missing(missing) = self.filler.status(&tx) {
                    let message = format!("missing properties: {missing:?}");
                    Err(RpcError::local_usage_str(&message))
                } else {
                    Err(RpcError::local_usage_str(
                        "no wallet configured, fillers did not produce a signed transaction",
                    ))
                }
            }
        };
        if result.is_err() {
            self.release_filled_nonce(filled).await;
        }
        result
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

/// A trait which may be used to configure default fillers for [Network] implementations.
pub trait RecommendedFillers: Network {
    /// Recommended fillers for this network.
    type RecommendedFillers: TxFiller<Self>;

    /// Returns the recommended filler for this provider.
    fn recommended_fillers() -> Self::RecommendedFillers;
}

impl RecommendedFillers for Ethereum {
    type RecommendedFillers =
        JoinFill<GasFiller, JoinFill<BlobGasFiller, JoinFill<NonceFiller, ChainIdFiller>>>;

    fn recommended_fillers() -> Self::RecommendedFillers {
        Default::default()
    }
}

impl RecommendedFillers for AnyNetwork {
    type RecommendedFillers =
        JoinFill<GasFiller, JoinFill<BlobGasFiller, JoinFill<NonceFiller, ChainIdFiller>>>;

    fn recommended_fillers() -> Self::RecommendedFillers {
        Default::default()
    }
}

#[cfg(test)]
mod forwarding_tests {
    use super::*;
    use crate::ProviderBuilder;
    use alloy_consensus::TxEnvelope;
    use alloy_rpc_client::RpcClient;
    use alloy_rpc_types_eth::{TransactionReceipt, TransactionRequest};
    use alloy_transport::mock::Asserter;
    use std::sync::{Arc, Mutex};

    /// An inner layer that records which of its methods are reached.
    #[derive(Clone, Debug)]
    struct Recorder<P> {
        inner: P,
        calls: Arc<Mutex<Vec<&'static str>>>,
    }

    impl<P> Recorder<P> {
        fn record(&self, method: &'static str) {
            self.calls.lock().unwrap().push(method);
        }
    }

    #[async_trait]
    impl<P: Provider> Provider for Recorder<P> {
        fn root(&self) -> &RootProvider {
            self.inner.root()
        }

        async fn send_raw_transaction_sync(
            &self,
            encoded_tx: &[u8],
        ) -> TransportResult<TransactionReceipt> {
            self.record("send_raw_transaction_sync");
            self.inner.send_raw_transaction_sync(encoded_tx).await
        }

        async fn get_block_access_list(
            &self,
            block: BlockId,
        ) -> TransportResult<Option<BlockAccessList>> {
            self.record("get_block_access_list");
            self.inner.get_block_access_list(block).await
        }

        async fn get_block_access_list_by_hash(
            &self,
            hash: BlockHash,
        ) -> TransportResult<Option<BlockAccessList>> {
            self.record("get_block_access_list_by_hash");
            self.inner.get_block_access_list_by_hash(hash).await
        }

        async fn get_block_access_list_by_number(
            &self,
            number: BlockNumberOrTag,
        ) -> TransportResult<Option<BlockAccessList>> {
            self.record("get_block_access_list_by_number");
            self.inner.get_block_access_list_by_number(number).await
        }

        async fn get_block_access_list_raw(
            &self,
            block: BlockId,
        ) -> TransportResult<Option<Bytes>> {
            self.record("get_block_access_list_raw");
            self.inner.get_block_access_list_raw(block).await
        }

        async fn fill_transaction(
            &self,
            tx: TransactionRequest,
        ) -> TransportResult<FillTransaction<TxEnvelope>> {
            self.record("fill_transaction");
            self.inner.fill_transaction(tx).await
        }
    }

    #[tokio::test]
    async fn forwards_to_inner_layers() {
        let calls = Arc::new(Mutex::new(Vec::new()));
        let inner = Recorder {
            inner: RootProvider::new(RpcClient::mocked(Asserter::new())),
            calls: calls.clone(),
        };
        let provider = ProviderBuilder::new().connect_provider(inner);

        // The empty mock fails every request, only the calls reaching the inner layer matter.
        let _ = provider.send_raw_transaction_sync(&[]).await;
        let _ = provider.get_block_access_list(BlockId::latest()).await;
        let _ = provider.get_block_access_list_by_hash(B256::ZERO).await;
        let _ = provider.get_block_access_list_by_number(BlockNumberOrTag::Latest).await;
        let _ = provider.get_block_access_list_raw(BlockId::latest()).await;
        let _ = provider.fill_transaction(TransactionRequest::default()).await;

        assert_eq!(
            *calls.lock().unwrap(),
            [
                "send_raw_transaction_sync",
                "get_block_access_list",
                "get_block_access_list_by_hash",
                "get_block_access_list_by_number",
                "get_block_access_list_raw",
                "fill_transaction",
            ]
        );
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use alloy_rpc_types_eth::TransactionRequest;
    use std::sync::{
        atomic::{AtomicUsize, Ordering},
        Arc,
    };

    #[derive(Clone, Debug, Default)]
    struct LoopingFiller {
        sync_calls: Arc<AtomicUsize>,
        fill_calls: Arc<AtomicUsize>,
    }

    impl TxFiller for LoopingFiller {
        type Fillable = ();

        fn status(&self, _tx: &TransactionRequest) -> FillerControlFlow {
            FillerControlFlow::Ready
        }

        fn fill_sync(&self, _tx: &mut SendableTx<Ethereum>) {
            self.sync_calls.fetch_add(1, Ordering::Relaxed);
        }

        async fn prepare<P: Provider>(
            &self,
            _provider: &P,
            _tx: &TransactionRequest,
        ) -> TransportResult<()> {
            Ok(())
        }

        async fn fill(
            &self,
            (): (),
            tx: SendableTx<Ethereum>,
        ) -> TransportResult<SendableTx<Ethereum>> {
            self.fill_calls.fetch_add(1, Ordering::Relaxed);
            Ok(tx)
        }
    }

    #[derive(Clone, Debug)]
    struct RejectingCallFiller;

    impl TxFiller for RejectingCallFiller {
        type Fillable = ();

        fn status(&self, _tx: &TransactionRequest) -> FillerControlFlow {
            FillerControlFlow::Finished
        }

        fn fill_sync(&self, _tx: &mut SendableTx<Ethereum>) {}

        async fn prepare<P: Provider>(
            &self,
            _provider: &P,
            _tx: &TransactionRequest,
        ) -> TransportResult<()> {
            Ok(())
        }

        async fn fill(
            &self,
            (): (),
            tx: SendableTx<Ethereum>,
        ) -> TransportResult<SendableTx<Ethereum>> {
            Ok(tx)
        }

        fn prepare_call_sync(&self, tx: &mut TransactionRequest) -> TransportResult<()> {
            tx.gas = Some(123);
            Err(RpcError::ErrorResp(alloy_json_rpc::ErrorPayload::invalid_request()))
        }
    }

    /// A filler that is always missing a property.
    #[derive(Clone, Debug)]
    struct MissingFiller;

    impl TxFiller for MissingFiller {
        type Fillable = ();

        fn status(&self, _tx: &TransactionRequest) -> FillerControlFlow {
            FillerControlFlow::missing("MissingFiller", vec!["property"])
        }

        fn fill_sync(&self, _tx: &mut SendableTx<Ethereum>) {}

        async fn prepare<P: Provider>(
            &self,
            _provider: &P,
            _tx: &TransactionRequest,
        ) -> TransportResult<()> {
            Ok(())
        }

        async fn fill(
            &self,
            (): (),
            tx: SendableTx<Ethereum>,
        ) -> TransportResult<SendableTx<Ethereum>> {
            Ok(tx)
        }
    }

    #[tokio::test]
    async fn missing_properties_release_filled_nonce() {
        let asserter = alloy_transport::mock::Asserter::new();
        let inner =
            RootProvider::<Ethereum>::new(alloy_rpc_client::RpcClient::mocked(asserter.clone()));
        let filler = JoinFill::new(NonceFiller::<CachedNonceManager>::default(), MissingFiller);
        let provider = FillProvider::new(inner, filler);
        let from = Address::with_last_byte(1);
        asserter.push_success(&U64::from(5));

        let err = provider.send_transaction(TransactionRequest::default().with_from(from)).await;
        let err = err.unwrap_err();
        assert!(err.to_string().contains("missing properties"), "{err}");

        // The nonce was never sent, so it's handed out again while the node doesn't have it.
        asserter.push_success(&U64::from(5));
        let manager = provider.filler().left().nonce_manager();
        assert_eq!(manager.get_next_nonce(provider.inner(), from).await.unwrap(), 5);
        assert_eq!(asserter.requests().len(), 2);
    }

    /// A filler that, once the nonce is set, moves it by `delta` and sets the gas limit.
    #[derive(Clone, Debug)]
    struct NonceRewriter(i64);

    impl TxFiller for NonceRewriter {
        type Fillable = ();

        fn status(&self, tx: &TransactionRequest) -> FillerControlFlow {
            if tx.nonce.is_some() && tx.gas.is_none() {
                FillerControlFlow::Ready
            } else {
                FillerControlFlow::Finished
            }
        }

        fn fill_sync(&self, _tx: &mut SendableTx<Ethereum>) {}

        async fn prepare<P: Provider>(
            &self,
            _provider: &P,
            _tx: &TransactionRequest,
        ) -> TransportResult<()> {
            Ok(())
        }

        async fn fill(
            &self,
            (): (),
            mut tx: SendableTx<Ethereum>,
        ) -> TransportResult<SendableTx<Ethereum>> {
            let builder = tx.as_mut_builder().unwrap();
            builder.nonce = builder.nonce.map(|nonce| nonce.checked_add_signed(self.0).unwrap());
            builder.gas = Some(21_000);
            Ok(tx)
        }
    }

    #[tokio::test]
    async fn releases_reserved_nonce_after_later_rewrite() {
        for delta in [100, -1] {
            let asserter = alloy_transport::mock::Asserter::new();
            let inner = RootProvider::<Ethereum>::new(alloy_rpc_client::RpcClient::mocked(
                asserter.clone(),
            ));
            let manager = CachedNonceManager::default();
            let filler = JoinFill::new(
                NonceFiller::new(manager.clone()),
                JoinFill::new(NonceRewriter(delta), MissingFiller),
            );
            let provider = FillProvider::new(inner, filler);
            let from = Address::with_last_byte(1);
            asserter.push_success(&U64::from(5));
            // Another transaction holds 5, so this one reserves 6.
            assert_eq!(manager.get_next_nonce(provider.inner(), from).await.unwrap(), 5);

            let err = provider.send_transaction(TransactionRequest::default().with_from(from));
            let err = err.await.unwrap_err();
            assert!(err.to_string().contains("missing properties"), "{err}");

            // 6 is released, not the nonce the transaction ended up with.
            asserter.push_success(&U64::from(5));
            let next = manager.get_next_nonce(provider.inner(), from).await.unwrap();
            assert_eq!(next, 6, "delta {delta}");
            assert_eq!(manager.get_next_nonce(provider.inner(), from).await.unwrap(), 7);
            assert_eq!(asserter.requests().len(), 2);
        }
    }

    #[tokio::test]
    async fn filler_loop_releases_filled_nonce() {
        let asserter = alloy_transport::mock::Asserter::new();
        let inner =
            RootProvider::<Ethereum>::new(alloy_rpc_client::RpcClient::mocked(asserter.clone()));
        let filler =
            JoinFill::new(NonceFiller::<CachedNonceManager>::default(), LoopingFiller::default());
        let provider = FillProvider::new(inner, filler);
        let from = Address::with_last_byte(1);
        asserter.push_success(&U64::from(5));

        let err = provider.send_transaction(TransactionRequest::default().with_from(from)).await;
        let err = err.unwrap_err();
        assert!(err.to_string().contains("Tx filler loop detected"), "{err}");

        asserter.push_success(&U64::from(5));
        let manager = provider.filler().left().nonce_manager();
        assert_eq!(manager.get_next_nonce(provider.inner(), from).await.unwrap(), 5);
        assert_eq!(asserter.requests().len(), 2);
    }

    #[tokio::test]
    async fn call_preparation_errors_prevent_dispatch() {
        let asserter = alloy_transport::mock::Asserter::new();
        let inner =
            RootProvider::<Ethereum>::new(alloy_rpc_client::RpcClient::mocked(asserter.clone()));
        let provider = FillProvider::new(inner, RejectingCallFiller);

        let call = provider.call(TransactionRequest::default()).latest();
        for error in [
            call.clone().await.unwrap_err(),
            call.await.unwrap_err(),
            provider.estimate_gas(TransactionRequest::default()).await.unwrap_err(),
        ] {
            assert_eq!(error.as_error_resp().unwrap().code, -32600);
        }
        assert!(asserter.requests().is_empty());
    }

    #[tokio::test]
    async fn looping_filler_returns_local_usage_error() {
        let filler = LoopingFiller::default();
        let calls = filler.fill_calls.clone();
        let sync_calls = filler.sync_calls.clone();
        let inner = RootProvider::<Ethereum>::new(alloy_rpc_client::RpcClient::mocked(
            alloy_transport::mock::Asserter::new(),
        ));
        let provider = FillProvider::new(inner, filler);
        let err = provider.fill(TransactionRequest::default()).await.unwrap_err();

        assert!(matches!(err, RpcError::LocalUsageError(_)));
        assert!(err.to_string().contains("Tx filler loop detected"));
        assert_eq!(calls.load(Ordering::Relaxed), 20);
        assert_eq!(sync_calls.load(Ordering::Relaxed), 20);
    }

    #[tokio::test]
    async fn sign_transaction_with_wallet_returns_local_envelope() {
        use alloy_eips::Decodable2718;

        let asserter = alloy_transport::mock::Asserter::new();
        let signer = alloy_signer_local::PrivateKeySigner::random();
        let from = signer.address();
        let provider =
            crate::ProviderBuilder::new().wallet(signer).connect_mocked_client(asserter.clone());

        let tx = TransactionRequest {
            from: Some(from),
            to: Some(Address::ZERO.into()),
            nonce: Some(7),
            chain_id: Some(1),
            gas: Some(21_000),
            max_fee_per_gas: Some(2),
            max_priority_fee_per_gas: Some(1),
            ..Default::default()
        };
        let raw = provider.sign_transaction(tx).await.unwrap();

        assert!(asserter.requests().is_empty());
        let envelope = <Ethereum as Network>::TxEnvelope::decode_2718(&mut raw.as_ref()).unwrap();
        assert_eq!(alloy_consensus::Transaction::nonce(&envelope), 7);
        assert_eq!(
            alloy_consensus::transaction::SignerRecoverable::recover_signer(&envelope).unwrap(),
            from
        );
    }

    #[tokio::test]
    async fn fetched_chain_id_is_applied_before_wallet_signs() {
        let legacy = TransactionRequest {
            to: Some(Address::ZERO.into()),
            nonce: Some(0),
            gas: Some(21_000),
            gas_price: Some(1),
            ..Default::default()
        };
        let eip1559 = TransactionRequest {
            gas_price: None,
            max_fee_per_gas: Some(2),
            max_priority_fee_per_gas: Some(1),
            ..legacy.clone()
        };

        for tx in [legacy, eip1559] {
            let asserter = alloy_transport::mock::Asserter::new();
            asserter.push_success(&U64::from(1337));
            // The wallet is joined before a chain ID filler whose cache is still empty.
            let provider = crate::ProviderBuilder::new()
                .disable_recommended_fillers()
                .wallet(alloy_signer_local::PrivateKeySigner::random())
                .fetch_chain_id()
                .connect_mocked_client(asserter);

            let envelope = provider.fill_and_sign_transaction(tx).await.unwrap();
            assert_eq!(alloy_consensus::Transaction::chain_id(&envelope), Some(1337));
        }
    }

    #[tokio::test]
    async fn sign_transaction_rejects_incomplete_request() {
        let asserter = alloy_transport::mock::Asserter::new();
        let provider = crate::ProviderBuilder::new()
            .disable_recommended_fillers()
            .wallet(alloy_signer_local::PrivateKeySigner::random())
            .connect_mocked_client(asserter.clone());

        let tx = TransactionRequest { to: Some(Address::ZERO.into()), ..Default::default() };
        let err = provider.sign_transaction(tx).await.unwrap_err();

        assert!(asserter.requests().is_empty());
        assert_eq!(
            err.to_string(),
            r#"local usage error: missing properties: [("Wallet", ["nonce", "gas_limit", "max_fee_per_gas", "max_priority_fee_per_gas"])]"#
        );
    }
}
