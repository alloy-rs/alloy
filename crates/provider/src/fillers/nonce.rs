use crate::{
    fillers::{FillerControlFlow, TxFiller},
    provider::SendableTx,
    Provider,
};
use alloy_network::{Network, TransactionBuilder};
use alloy_primitives::Address;
use alloy_transport::TransportResult;
use async_trait::async_trait;
use dashmap::DashMap;
use futures::lock::Mutex;
use std::{collections::BTreeSet, sync::Arc};

/// A trait that determines the behavior of filling nonces.
#[cfg_attr(target_family = "wasm", async_trait(?Send))]
#[cfg_attr(not(target_family = "wasm"), async_trait)]
pub trait NonceManager: Clone + Send + Sync + std::fmt::Debug {
    /// Get the next nonce for the given account.
    async fn get_next_nonce<P, N>(&self, provider: &P, address: Address) -> TransportResult<u64>
    where
        P: Provider<N>,
        N: Network;

    /// Releases a nonce this manager handed out for a transaction that won't be sent, because
    /// filling it failed or it failed the checks before sending.
    ///
    /// This is a no-op by default.
    async fn release(&self, address: Address, nonce: u64) {
        let _ = (address, nonce);
    }
}

/// This [`NonceManager`] fetches the pending transaction count on every request and does not
/// reserve nonces locally. It makes more RPC calls than [`CachedNonceManager`] and is more
/// resilient to chain reorganizations, but concurrent transactions from the same address can
/// receive the same nonce.
#[derive(Clone, Debug, Default)]
#[non_exhaustive]
pub struct SimpleNonceManager;

#[cfg_attr(target_family = "wasm", async_trait(?Send))]
#[cfg_attr(not(target_family = "wasm"), async_trait)]
impl NonceManager for SimpleNonceManager {
    async fn get_next_nonce<P, N>(&self, provider: &P, address: Address) -> TransportResult<u64>
    where
        P: Provider<N>,
        N: Network,
    {
        provider.get_transaction_count(address).pending().await
    }
}

/// Cached nonce manager
///
/// This [`NonceManager`] fetches the pending transaction count the first time it sees an account,
/// then reserves subsequent nonces locally as transactions are filled. Clones share the same
/// per-address state, so they can allocate distinct nonces to concurrent requests.
///
/// The local nonce advances before broadcast. If filling a transaction fails, or it fails the
/// checks before sending, its nonce is released ([`NonceManager::release`]) and handed out again,
/// lowest first, unless the node's pending nonce, fetched before a released nonce is reused, shows
/// it was used in the meantime. A transaction the node rejects, a send that is dropped before it
/// completes, a chain reorganization, or a transaction sent through another manager can still leave
/// it out of sync with the node; it does not resynchronize automatically.
///
/// There is also an alternative implementation [`SimpleNonceManager`] that does not store the
/// transaction count locally.
#[derive(Clone, Debug, Default)]
pub struct CachedNonceManager {
    nonces: Arc<DashMap<Address, Arc<Mutex<AccountNonce>>>>,
}

/// The nonces a [`CachedNonceManager`] tracks for an account.
#[derive(Debug, Default)]
struct AccountNonce {
    /// The next nonce to hand out, or `None` if it has to be fetched first.
    next: Option<u64>,
    /// Nonces below `next` that were released because their transaction was never sent.
    released: BTreeSet<u64>,
}

#[cfg_attr(target_family = "wasm", async_trait(?Send))]
#[cfg_attr(not(target_family = "wasm"), async_trait)]
impl NonceManager for CachedNonceManager {
    async fn get_next_nonce<P, N>(&self, provider: &P, address: Address) -> TransportResult<u64>
    where
        P: Provider<N>,
        N: Network,
    {
        // Locks dashmap internally for a short duration to clone the `Arc`.
        // We also don't want to hold the dashmap lock through the await point below.
        let account = {
            let rm = self.nonces.entry(address).or_default();
            Arc::clone(rm.value())
        };

        let mut state = account.lock().await;
        if !state.released.is_empty() {
            // A released nonce may have been used since, e.g. by a transaction the caller sent with
            // an explicit nonce, so released nonces below the node's pending nonce are dropped.
            // The lock isn't held while fetching, so that releasing a nonce never waits on the
            // node. Nonces the node had when it answered are still used, so dropping them after
            // other tasks took or released nonces in the meantime is safe.
            drop(state);
            let pending = provider.get_transaction_count(address).pending().await?;
            state = account.lock().await;
            state.released = state.released.split_off(&pending);
            // Every nonce handed out is below `next`, so none is outstanding above `pending`.
            state.next = state.next.map(|next| next.max(pending));
            if let Some(nonce) = state.released.pop_first() {
                trace!(%address, nonce, "reusing released nonce");
                return Ok(nonce);
            }
        }

        let nonce = match state.next {
            Some(nonce) => nonce,
            None => {
                // Initialize the nonce if we haven't seen this account before.
                trace!(%address, "fetching nonce");
                provider.get_transaction_count(address).pending().await?
            }
        };
        trace!(%address, nonce, "incrementing nonce");
        // No nonce follows `u64::MAX`, so it's fetched again instead.
        state.next = nonce.checked_add(1);
        Ok(nonce)
    }

    async fn release(&self, address: Address, nonce: u64) {
        let Some(account) = self.nonces.get(&address).map(|rm| Arc::clone(rm.value())) else {
            return;
        };
        let mut account = account.lock().await;
        // Only nonces below `next` have been handed out.
        if account.next.is_some_and(|next| nonce < next) {
            trace!(%address, nonce, "releasing nonce");
            account.released.insert(nonce);
        }
    }
}

/// A [`TxFiller`] that fills nonces on transactions. The behavior of filling nonces is determined
/// by the [`NonceManager`].
///
/// # Note
///
/// - If the transaction request does not have a sender set, this layer will not fill nonces.
/// - An explicit nonce is preserved and does not consult the manager.
/// - If the transaction won't be sent because filling it failed (e.g. gas estimation or signing) or
///   it failed the checks before sending, the nonce this layer reserved is passed to
///   [`NonceManager::release`], so that [`CachedNonceManager`] hands it out again. Nonces of
///   transactions that are sent, or that [`FillProvider::fill`](crate::fillers::FillProvider::fill)
///   returns, are not released.
/// - For concurrent sends from one address, reuse a provider or cloned [`CachedNonceManager`]. Two
///   independent cached managers can allocate conflicting nonces, while [`SimpleNonceManager`] does
///   not reserve nonces between concurrent requests.
///
/// # Example
///
/// ```
/// # use alloy_network::{Ethereum};
/// # use alloy_rpc_types_eth::TransactionRequest;
/// # use alloy_provider::{ProviderBuilder, RootProvider, Provider};
/// # use alloy_signer_local::PrivateKeySigner;
/// # async fn test(url: url::Url) -> Result<(), Box<dyn std::error::Error>> {
/// let pk: PrivateKeySigner = "0x...".parse()?;
/// let provider = ProviderBuilder::<_, _, Ethereum>::default()
///     .with_simple_nonce_management()
///     .wallet(pk)
///     .connect_http(url);
///
/// provider.send_transaction(TransactionRequest::default()).await;
/// # Ok(())
/// # }
/// ```
#[derive(Clone, Debug, Default)]
pub struct NonceFiller<M: NonceManager = CachedNonceManager> {
    nonce_manager: M,
}

impl<M: NonceManager> NonceFiller<M> {
    /// Creates a new [`NonceFiller`] with the specified [`NonceManager`].
    ///
    /// To instantiate with the [`SimpleNonceManager`], use [`NonceFiller::simple()`].
    ///
    /// To instantiate with the [`CachedNonceManager`], use [`NonceFiller::cached()`].
    pub const fn new(nonce_manager: M) -> Self {
        Self { nonce_manager }
    }

    /// Creates a new [`NonceFiller`] with the [`SimpleNonceManager`].
    ///
    /// [`SimpleNonceManager`] fetches the pending transaction count for every request, resulting in
    /// frequent RPC calls and no local nonce reservation.
    pub const fn simple() -> NonceFiller<SimpleNonceManager> {
        NonceFiller { nonce_manager: SimpleNonceManager }
    }

    /// Creates a new [`NonceFiller`] with the [`CachedNonceManager`].
    ///
    /// [`CachedNonceManager`] will fetch the transaction count for any new account it sees,
    /// store it locally, and increment the locally stored nonce as transactions are filled,
    /// reducing the number of RPC calls. Reservation happens before broadcast and also applies to
    /// direct [`FillProvider::fill`](crate::fillers::FillProvider::fill) calls.
    pub fn cached() -> NonceFiller<CachedNonceManager> {
        NonceFiller { nonce_manager: CachedNonceManager::default() }
    }

    /// Get a reference to the nonce manager.
    pub const fn nonce_manager(&self) -> &M {
        &self.nonce_manager
    }

    /// Get a mutable reference to the nonce manager.
    pub const fn nonce_manager_mut(&mut self) -> &mut M {
        &mut self.nonce_manager
    }
}

impl<M: NonceManager, N: Network> TxFiller<N> for NonceFiller<M> {
    type Fillable = u64;

    fn status(&self, tx: &<N as Network>::TransactionRequest) -> FillerControlFlow {
        if tx.nonce().is_some() {
            return FillerControlFlow::Finished;
        }
        if tx.from().is_none() {
            return FillerControlFlow::missing("NonceManager", vec!["from"]);
        }
        FillerControlFlow::Ready
    }

    fn fill_sync(&self, _tx: &mut SendableTx<N>) {}

    async fn prepare<P>(
        &self,
        provider: &P,
        tx: &N::TransactionRequest,
    ) -> TransportResult<Self::Fillable>
    where
        P: Provider<N>,
    {
        let from = tx.from().expect("checked by 'ready()'");
        self.nonce_manager.get_next_nonce(provider, from).await
    }

    async fn fill(
        &self,
        nonce: Self::Fillable,
        mut tx: SendableTx<N>,
    ) -> TransportResult<SendableTx<N>> {
        if let Some(builder) = tx.as_mut_builder() {
            builder.set_nonce(nonce);
        }
        Ok(tx)
    }

    async fn release(&self, nonce: Self::Fillable, tx: &N::TransactionRequest) {
        if let Some(from) = tx.from() {
            self.nonce_manager.release(from, nonce).await;
        }
    }

    async fn release_nonce(&self, from: Address, nonce: u64) {
        self.nonce_manager.release(from, nonce).await;
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{ProviderBuilder, RootProvider, WalletProvider};
    use alloy_consensus::Transaction;
    use alloy_node_bindings::Anvil;
    use alloy_primitives::{address, bytes, U256, U64};
    use alloy_rpc_client::RpcClient;
    use alloy_rpc_types_eth::TransactionRequest;
    use alloy_transport::mock::Asserter;

    async fn check_nonces<P, N, M>(
        filler: &NonceFiller<M>,
        provider: &P,
        address: Address,
        start: u64,
    ) where
        P: Provider<N>,
        N: Network,
        M: NonceManager,
    {
        for i in start..start + 5 {
            let nonce = filler.nonce_manager.get_next_nonce(&provider, address).await.unwrap();
            assert_eq!(nonce, i);
        }
    }

    #[tokio::test]
    async fn smoke_test() {
        let filler = NonceFiller::<CachedNonceManager>::default();
        let provider = ProviderBuilder::new().connect_anvil();
        let address = Address::ZERO;
        check_nonces(&filler, &provider, address, 0).await;

        #[cfg(feature = "anvil-api")]
        {
            use crate::ext::AnvilApi;
            filler.nonce_manager.nonces.clear();
            provider.anvil_set_nonce(address, 69).await.unwrap();
            check_nonces(&filler, &provider, address, 69).await;
        }
    }

    #[tokio::test]
    async fn concurrency() {
        let filler = Arc::new(NonceFiller::<CachedNonceManager>::default());
        let provider = Arc::new(ProviderBuilder::new().connect_anvil());
        let address = Address::ZERO;
        let concurrent_nonces = || async {
            let tasks = (0..5)
                .map(|_| {
                    let filler = Arc::clone(&filler);
                    let provider = Arc::clone(&provider);
                    tokio::spawn(async move {
                        filler.nonce_manager.get_next_nonce(&provider, address).await
                    })
                })
                .collect::<Vec<_>>();

            let mut ns = Vec::new();
            for task in tasks {
                ns.push(task.await.unwrap().unwrap());
            }
            ns.sort_unstable();
            ns
        };

        assert_eq!(concurrent_nonces().await, (0..5).collect::<Vec<_>>());
        assert_eq!(filler.nonce_manager.nonces.len(), 1);
        assert_eq!(
            filler.nonce_manager.nonces.get(&address).unwrap().value().lock().await.next,
            Some(5)
        );

        // Released nonces are handed out alongside new ones without duplicates.
        for nonce in [3, 1] {
            filler.nonce_manager.release(address, nonce).await;
        }
        assert_eq!(concurrent_nonces().await, [1, 3, 5, 6, 7]);
    }

    #[tokio::test]
    async fn increments_nonce() {
        let provider = ProviderBuilder::new()
            .disable_recommended_fillers()
            .with_cached_nonce_management()
            .connect_anvil_with_wallet();

        let from = provider.default_signer_address();
        let tx = TransactionRequest {
            from: Some(from),
            value: Some(U256::from(100)),
            to: Some(address!("d8dA6BF26964aF9D7eEd9e03E53415D37aA96045").into()),
            gas_price: Some(20e9 as u128),
            gas: Some(21000),
            ..Default::default()
        };

        let pending = provider.send_transaction(tx.clone()).await.unwrap();
        let tx_hash = pending.watch().await.unwrap();
        let mined_tx = provider
            .get_transaction_by_hash(tx_hash)
            .await
            .expect("failed to fetch tx")
            .expect("tx not included");
        assert_eq!(mined_tx.nonce(), 0);

        let pending = provider.send_transaction(tx).await.unwrap();
        let tx_hash = pending.watch().await.unwrap();
        let mined_tx = provider
            .get_transaction_by_hash(tx_hash)
            .await
            .expect("fail to fetch tx")
            .expect("tx didn't finalize");
        assert_eq!(mined_tx.nonce(), 1);
    }

    #[tokio::test]
    async fn cloned_managers() {
        let cnm1 = CachedNonceManager::default();
        let cnm2 = cnm1.clone();

        let provider = ProviderBuilder::new().connect_anvil();
        let address = Address::ZERO;

        assert_eq!(cnm1.get_next_nonce(&provider, address).await.unwrap(), 0);
        assert_eq!(cnm2.get_next_nonce(&provider, address).await.unwrap(), 1);
        assert_eq!(cnm1.get_next_nonce(&provider, address).await.unwrap(), 2);
        assert_eq!(cnm2.get_next_nonce(&provider, address).await.unwrap(), 3);
    }

    /// Returns a provider whose responses, e.g. to `eth_getTransactionCount`, are queued on the
    /// returned asserter.
    fn mocked_provider() -> (RootProvider, Asserter) {
        let asserter = Asserter::new();
        (RootProvider::new(RpcClient::mocked(asserter.clone())), asserter)
    }

    /// Gets the next nonce for the zero address.
    async fn next_nonce(manager: &CachedNonceManager, provider: &RootProvider) -> u64 {
        manager.get_next_nonce(provider, Address::ZERO).await.unwrap()
    }

    #[tokio::test]
    async fn reuses_released_nonces_lowest_first() {
        let (provider, asserter) = mocked_provider();
        let manager = CachedNonceManager::default();
        asserter.push_success(&U64::from(0));

        for nonce in 0..5 {
            assert_eq!(next_nonce(&manager, &provider).await, nonce);
        }
        for nonce in [3, 1, 2] {
            manager.release(Address::ZERO, nonce).await;
        }

        // The pending nonce is fetched before each reuse, and the node hasn't seen 1 to 4 yet.
        for nonce in [1, 2, 3] {
            asserter.push_success(&U64::from(1));
            assert_eq!(next_nonce(&manager, &provider).await, nonce);
        }
        assert_eq!(next_nonce(&manager, &provider).await, 5);
        assert_eq!(asserter.requests().len(), 4);
    }

    #[tokio::test]
    async fn drops_released_nonce_the_node_has() {
        let (provider, asserter) = mocked_provider();
        let manager = CachedNonceManager::default();
        asserter.push_success(&U64::from(0));
        for nonce in 0..3 {
            assert_eq!(next_nonce(&manager, &provider).await, nonce);
        }
        manager.release(Address::ZERO, 1).await;

        // Another sender filled the gap with an explicit nonce and sent more, so 1 isn't handed
        // out again and the local nonce catches up.
        asserter.push_success(&U64::from(5));
        assert_eq!(next_nonce(&manager, &provider).await, 5);
        assert_eq!(next_nonce(&manager, &provider).await, 6);
        assert_eq!(asserter.requests().len(), 2);
    }

    #[tokio::test(start_paused = true)]
    async fn release_does_not_wait_on_pending_nonce_fetch() {
        let (provider, asserter) = mocked_provider();
        let manager = CachedNonceManager::default();
        asserter.push_success(&U64::from(0));
        for nonce in 0..3 {
            assert_eq!(next_nonce(&manager, &provider).await, nonce);
        }
        manager.release(Address::ZERO, 0).await;

        // Reusing the released nonce fetches the pending nonce from a node that never answers.
        let stalled = RootProvider::<alloy_network::Ethereum>::new(RpcClient::new(
            tower::service_fn(|_| -> alloy_transport::TransportFut<'static> {
                Box::pin(std::future::pending())
            }),
            true,
        ));
        let fetch = tokio::spawn({
            let manager = manager.clone();
            async move { manager.get_next_nonce(&stalled, Address::ZERO).await }
        });
        tokio::task::yield_now().await;

        let release = manager.release(Address::ZERO, 1);
        tokio::time::timeout(std::time::Duration::from_secs(1), release).await.unwrap();
        fetch.abort();

        asserter.push_success(&U64::from(0));
        assert_eq!(next_nonce(&manager, &provider).await, 0);
        asserter.push_success(&U64::from(0));
        assert_eq!(next_nonce(&manager, &provider).await, 1);
    }

    #[tokio::test]
    async fn pending_nonce_of_u64_max_does_not_overflow() {
        let (provider, asserter) = mocked_provider();
        let manager = CachedNonceManager::default();
        asserter.push_success(&U64::MAX);
        assert_eq!(next_nonce(&manager, &provider).await, u64::MAX);

        // No nonce follows it, so the next request fetches the pending nonce again.
        asserter.push_success(&U64::MAX);
        assert_eq!(next_nonce(&manager, &provider).await, u64::MAX);
        assert_eq!(asserter.requests().len(), 2);
    }

    #[tokio::test]
    async fn ignores_release_of_nonce_not_handed_out() {
        let (provider, asserter) = mocked_provider();
        let manager = CachedNonceManager::default();

        manager.release(Address::ZERO, 0).await;
        assert!(manager.nonces.is_empty());

        asserter.push_success(&U64::from(3));
        assert_eq!(next_nonce(&manager, &provider).await, 3);
        manager.release(Address::ZERO, 4).await;
        assert_eq!(next_nonce(&manager, &provider).await, 4);
        assert_eq!(asserter.requests().len(), 1);
    }

    /// A transfer with its gas and fees set, so that gas estimation doesn't run.
    fn transfer(value: U256) -> TransactionRequest {
        TransactionRequest {
            value: Some(value),
            to: Some(address!("d8dA6BF26964aF9D7eEd9e03E53415D37aA96045").into()),
            gas_price: Some(20e9 as u128),
            gas: Some(21000),
            ..Default::default()
        }
    }

    /// Sends a transfer, checks its nonce, then waits for it to be mined.
    ///
    /// The nonce is checked first, since a transaction after a nonce gap is never mined.
    async fn send_with_nonce<P: Provider>(provider: &P, nonce: u64) {
        let pending = provider.send_transaction(transfer(U256::from(100))).await.unwrap();
        let tx = provider.get_transaction_by_hash(*pending.tx_hash()).await.unwrap().unwrap();
        assert_eq!(tx.nonce(), nonce);
        assert!(pending.get_receipt().await.unwrap().status());
    }

    /// A signer that fails while `fail` is set, like a rejection on a hardware wallet.
    #[derive(Clone, Debug)]
    struct FlakySigner {
        inner: alloy_signer_local::PrivateKeySigner,
        fail: Arc<std::sync::atomic::AtomicBool>,
    }

    #[cfg_attr(target_family = "wasm", async_trait(?Send))]
    #[cfg_attr(not(target_family = "wasm"), async_trait)]
    impl alloy_network::TxSigner<alloy_primitives::Signature> for FlakySigner {
        fn address(&self) -> Address {
            self.inner.address()
        }

        async fn sign_transaction(
            &self,
            tx: &mut dyn alloy_consensus::SignableTransaction<alloy_primitives::Signature>,
        ) -> alloy_signer::Result<alloy_primitives::Signature> {
            if self.fail.load(std::sync::atomic::Ordering::SeqCst) {
                return Err(alloy_signer::Error::other("rejected on device"));
            }
            alloy_network::TxSigner::sign_transaction(&self.inner, tx).await
        }
    }

    #[tokio::test]
    async fn failed_signing_releases_nonce() {
        let anvil = Anvil::new().spawn();
        let fail = Arc::new(std::sync::atomic::AtomicBool::new(false));
        let signer = FlakySigner { inner: anvil.keys()[0].clone().into(), fail: fail.clone() };
        let provider = ProviderBuilder::new()
            .wallet(alloy_network::EthereumWallet::new(signer))
            .connect_http(anvil.endpoint_url());
        send_with_nonce(&provider, 0).await;

        // Signing runs in a later round than nonce filling, on every entry point.
        fail.store(true, std::sync::atomic::Ordering::SeqCst);
        let err = provider.send_transaction(transfer(U256::from(100))).await.unwrap_err();
        assert!(err.to_string().contains("rejected on device"), "{err}");
        let err = provider.send_transaction_sync(transfer(U256::from(100))).await.unwrap_err();
        assert!(err.to_string().contains("rejected on device"), "{err}");
        let err = provider.sign_transaction(transfer(U256::from(100))).await.unwrap_err();
        assert!(err.to_string().contains("rejected on device"), "{err}");
        let err = provider.fill_and_sign_transaction(transfer(U256::from(100))).await.unwrap_err();
        assert!(err.to_string().contains("rejected on device"), "{err}");
        fail.store(false, std::sync::atomic::Ordering::SeqCst);
        send_with_nonce(&provider, 1).await;
    }

    #[tokio::test]
    async fn failed_sign_request_releases_nonce() {
        // Without a wallet the fillers return a request, and the node can't sign for this sender.
        let provider = ProviderBuilder::new().connect_anvil();
        let tx = transfer(U256::from(100)).with_from(Address::with_last_byte(1));

        let err = provider.fill_and_sign_transaction(tx.clone()).await.unwrap_err();
        assert!(err.to_string().contains("no wallet configured"), "{err}");
        let err = provider.sign_transaction(tx.clone()).await.unwrap_err();
        assert!(err.as_error_resp().is_some(), "{err}");

        let tx = provider.fill(tx).await.unwrap();
        assert_eq!(tx.as_builder().unwrap().nonce, Some(0));
    }

    #[tokio::test]
    async fn failed_gas_estimation_releases_nonce() {
        let provider = ProviderBuilder::new().connect_anvil_with_wallet();
        // Caches the nonce, so the next one is reserved before gas estimation fails.
        send_with_nonce(&provider, 0).await;

        // Init code that reverts makes `eth_estimateGas` fail.
        let tx = TransactionRequest::default().with_deploy_code(bytes!("60006000fd"));
        let err = provider.send_transaction(tx).await.unwrap_err();
        assert!(err.to_string().contains("revert"), "{err}");
        send_with_nonce(&provider, 1).await;
    }

    #[tokio::test]
    async fn sent_transaction_keeps_nonce() {
        let provider = ProviderBuilder::new().connect_anvil_with_wallet();
        let balance = provider.get_balance(provider.default_signer_address()).await.unwrap();

        // The node rejects the transaction after it was sent, so the nonce isn't reused.
        let err = provider.send_transaction(transfer(balance + U256::from(1))).await.unwrap_err();
        assert!(err.as_error_resp().is_some(), "{err}");
        let pending = provider.send_transaction(transfer(U256::from(100))).await.unwrap();
        let tx = provider.get_transaction_by_hash(*pending.tx_hash()).await.unwrap().unwrap();
        assert_eq!(tx.nonce(), 1);
    }

    /// A [`CachedNonceManager`] that records the nonces released to it.
    #[derive(Clone, Debug, Default)]
    struct RecordingNonceManager {
        inner: CachedNonceManager,
        released: Arc<std::sync::Mutex<Vec<(Address, u64)>>>,
    }

    #[async_trait]
    impl NonceManager for RecordingNonceManager {
        async fn get_next_nonce<P, N>(&self, provider: &P, address: Address) -> TransportResult<u64>
        where
            P: Provider<N>,
            N: Network,
        {
            self.inner.get_next_nonce(provider, address).await
        }

        async fn release(&self, address: Address, nonce: u64) {
            self.released.lock().unwrap().push((address, nonce));
            self.inner.release(address, nonce).await;
        }
    }

    #[tokio::test]
    async fn explicit_nonce_is_not_released() {
        let manager = RecordingNonceManager::default();
        let provider = ProviderBuilder::new()
            .disable_recommended_fillers()
            .with_gas_estimation()
            .with_nonce_management(manager.clone())
            .fetch_chain_id()
            .connect_anvil_with_wallet();
        let from = provider.default_signer_address();

        // Init code that reverts makes gas estimation fail after the nonce was set.
        let deploy = TransactionRequest::default().with_deploy_code(bytes!("60006000fd"));
        let err = provider.send_transaction(deploy.clone().nonce(0)).await.unwrap_err();
        assert!(err.to_string().contains("revert"), "{err}");
        assert!(manager.released.lock().unwrap().is_empty());

        // A nonce chosen by the fillers is released.
        let err = provider.send_transaction(deploy).await.unwrap_err();
        assert!(err.to_string().contains("revert"), "{err}");
        assert_eq!(*manager.released.lock().unwrap(), [(from, 0)]);
    }
}
