use alloy_consensus::BlockHeader;
use alloy_network::{BlockResponse, Ethereum, Network};
use alloy_network_primitives::HeaderResponse;
use alloy_primitives::{BlockNumber, B256, U64};
use alloy_rpc_client::{NoParams, PollerBuilder, WeakClient};
use alloy_transport::RpcError;
use async_stream::stream;
use futures::{Stream, StreamExt};
use lru::LruCache;
use std::{
    collections::VecDeque,
    marker::PhantomData,
    num::NonZeroUsize,
    sync::{
        atomic::{AtomicBool, Ordering},
        Arc,
    },
};

#[cfg(feature = "pubsub")]
use futures::{future::Either, FutureExt};

/// The size of the block cache.
const BLOCK_CACHE_SIZE: NonZeroUsize = NonZeroUsize::new(10).unwrap();

/// Number of yielded block hashes kept to find where a reorg forked off.
const MAX_REORG_DEPTH: usize = 64;

/// Maximum number of retries for fetching a block.
const MAX_RETRIES: usize = 3;

/// Default block number for when we don't have a block yet.
const NO_BLOCK_NUMBER: BlockNumber = BlockNumber::MAX;

#[derive(Default)]
pub(crate) struct Paused {
    is_paused: AtomicBool,
    notify: tokio::sync::Notify,
}

impl Paused {
    pub(crate) fn is_paused(&self) -> bool {
        self.is_paused.load(Ordering::Acquire)
    }

    pub(crate) fn set_paused(&self, paused: bool) {
        self.is_paused.store(paused, Ordering::Release);
        if !paused {
            self.notify.notify_waiters();
        }
    }

    /// Waits until the paused state is changed to `false`.
    ///
    /// Returns `true` if the method observed a paused state, or `false` if it was already
    /// unpaused on the first check.
    async fn wait(&self) -> bool {
        let mut waited = false;
        loop {
            // Create the future before checking the state so an unpause cannot be missed.
            // `notify_waiters` also notifies futures that have not been polled yet.
            let notified = self.notify.notified();
            if !self.is_paused() {
                return waited;
            }

            waited = true;
            notified.await;
            // The state may have been paused again before this task resumed.
        }
    }
}

/// Streams new blocks from the client.
pub(crate) struct NewBlocks<N: Network = Ethereum> {
    client: WeakClient,
    /// The next block to yield.
    /// [`NO_BLOCK_NUMBER`] indicates that it will be updated on the first poll.
    /// Only used by the polling task.
    next_yield: BlockNumber,
    /// LRU cache of known blocks. Only used by the polling task.
    known_blocks: LruCache<BlockNumber, N::BlockResponse>,
    /// Numbers and hashes of the most recently yielded blocks, used to detect reorgs.
    /// Only used by the polling task.
    yielded: VecDeque<(BlockNumber, B256)>,
    pub(crate) paused: Arc<Paused>,
    _phantom: PhantomData<N>,
}

impl<N: Network> NewBlocks<N> {
    pub(crate) fn new(client: WeakClient) -> Self {
        Self {
            client,
            next_yield: NO_BLOCK_NUMBER,
            known_blocks: LruCache::new(BLOCK_CACHE_SIZE),
            yielded: VecDeque::new(),
            paused: Arc::default(),
            _phantom: PhantomData,
        }
    }

    #[cfg(test)]
    const fn with_next_yield(mut self, next_yield: u64) -> Self {
        self.next_yield = next_yield;
        self
    }

    pub(crate) fn into_stream(self) -> impl Stream<Item = N::BlockResponse> + 'static {
        // Return a stream that lazily subscribes to `newHeads` on the first poll.
        #[cfg(feature = "pubsub")]
        if let Some(client) = self.client.upgrade() {
            if let Some(pubsub) = client.pubsub_frontend() {
                // If the subscription fails or ends while the service runs, poll instead, so the
                // stream does not end. Polling retries failed requests, so it ends once the
                // pubsub service stops, as a subscription does.
                let closed = pubsub.closed();
                let subscriber = self.into_subscription_stream().map(|stream| match stream {
                    Ok(stream) => Either::Left(stream),
                    Err(this) => Either::Right(this.into_poll_stream().take_until(closed)),
                });
                return Either::Left(futures::stream::once(subscriber).flatten());
            }
        }

        // Returns a stream that lazily initializes an `eth_blockNumber` polling task on the first
        // poll, mapped with `eth_getBlockByNumber`.
        #[cfg(feature = "pubsub")]
        let right = Either::Right;
        #[cfg(not(feature = "pubsub"))]
        let right = std::convert::identity;
        right(self.into_poll_stream())
    }

    #[cfg(feature = "pubsub")]
    /// Returns `self` back if the subscription fails.
    async fn into_subscription_stream(
        self,
    ) -> Result<impl Stream<Item = N::BlockResponse> + 'static, Self> {
        let Some(client) = self.client.upgrade() else {
            debug!("client dropped");
            return Err(self);
        };
        let Some(pubsub) = client.pubsub_frontend() else {
            error!("pubsub_frontend returned None after being Some");
            return Err(self);
        };
        let id = match client.request("eth_subscribe", ("newHeads",)).await {
            Ok(id) => id,
            Err(err) => {
                error!(%err, "failed to subscribe to newHeads, polling instead");
                return Err(self);
            }
        };
        let sub = match pubsub.get_subscription(id).await {
            Ok(sub) => sub,
            Err(err) => {
                error!(%err, "failed to get subscription, polling instead");
                return Err(self);
            }
        };
        // The pubsub service closes a subscription that it cannot keep, e.g. when the server
        // rejects its resubscription after a reconnect. Poll from there on: a stream that ends
        // while the service runs stops the heartbeat for good. If the service stopped, the
        // polling stream ends right away.
        let stream = sub
            .into_typed::<N::HeaderResponse>()
            .into_stream()
            .map(|header| header.number())
            .chain(Box::pin(Self::poll_numbers(self.client.clone()).take_until(pubsub.closed())));
        Ok(self.into_block_stream(stream))
    }

    fn into_poll_stream(self) -> impl Stream<Item = N::BlockResponse> + 'static {
        let stream = Self::poll_numbers(self.client.clone());

        self.into_block_stream(stream)
    }

    /// Returns a stream of the latest block number, polled with `eth_blockNumber`.
    fn poll_numbers(client: WeakClient) -> impl Stream<Item = u64> + Unpin + 'static {
        // Spawned lazily on the first `poll`.
        PollerBuilder::<NoParams, U64>::new(client, "eth_blockNumber", [])
            .into_stream()
            .map(|n| n.to())
    }

    fn into_block_stream(
        mut self,
        mut numbers_stream: impl Stream<Item = u64> + Unpin + 'static,
    ) -> impl Stream<Item = N::BlockResponse> + 'static {
        stream! {
        'task: loop {
            // Clear any buffered blocks.
            while let Some(known_block) = self.known_blocks.pop(&self.next_yield) {
                // A block that doesn't build on the last yielded one means the chain reorged,
                // possibly at the same height, which block numbers alone don't reveal. Step back
                // and yield the new canonical blocks instead, so consumers see the reorg.
                if let Some(&(number, hash)) = self.yielded.back() {
                    if number + 1 == self.next_yield && hash != known_block.header().parent_hash() {
                        debug!(number, "reorg detected, refetching block");
                        self.yielded.pop_back();
                        self.next_yield = number;
                        // If this fails, the next tip refills from `number`.
                        if let Some(client) = self.client.upgrade() {
                            let block: Result<Option<N::BlockResponse>, _> = client
                                .request("eth_getBlockByNumber", (U64::from(number), false))
                                .await;
                            if let Ok(Some(block)) = block {
                                // Keep the child only if it builds on the refetched block,
                                // otherwise it's from a fork the node has left and the next
                                // tip refetches it.
                                if block.header().hash() == known_block.header().parent_hash() {
                                    self.known_blocks.put(number + 1, known_block);
                                }
                                self.known_blocks.put(number, block);
                            }
                        }
                        continue;
                    }
                }

                debug!(number=self.next_yield, "yielding block");
                if self.yielded.len() == MAX_REORG_DEPTH {
                    self.yielded.pop_front();
                }
                self.yielded.push_back((self.next_yield, known_block.header().hash()));
                self.next_yield += 1;
                yield known_block;
            }

            // If we're paused, wait until we're unpaused.
            // Once unpaused, reset `self.next_yield` to ignore the blocks that were included while we were paused.
            if self.paused.wait().await {
                self.next_yield = NO_BLOCK_NUMBER;
                self.yielded.clear();
            }

            // Get the tip.
            let Some(block_number) = numbers_stream.next().await else {
                debug!("polling stream ended");
                break 'task;
            };
            trace!(%block_number, "got block number");
            if block_number == NO_BLOCK_NUMBER {
                warn!("ignoring invalid block number");
                continue 'task;
            }
            if self.next_yield == NO_BLOCK_NUMBER {
                // this stream can be initialized after the first tx was sent,
                // to avoid the edge case where the tx is mined immediately, we should apply an
                // offset to the initial fetch so that we fetch tip - 1
                self.next_yield = block_number.saturating_sub(1);
            } else if block_number < self.next_yield {
                debug!(block_number, self.next_yield, "not advanced yet");
                continue 'task;
            }

            // Upgrade the provider.
            let Some(client) = self.client.upgrade() else {
                debug!("client dropped");
                break 'task;
            };

            // Then try to fill as many blocks as possible.
            // TODO: Maybe use `join_all`
            for number in self.next_yield..=block_number {
                debug!(number, "fetching block");
                let mut retries = MAX_RETRIES;
                let block = loop {
                    match client.request("eth_getBlockByNumber", (U64::from(number), false)).await {
                        Ok(Some(block)) => break Some(block),
                        Err(RpcError::Transport(err)) if retries > 0 && err.recoverable() => {
                            debug!(number, %err, "failed to fetch block, retrying");
                            retries -= 1;
                        }
                        Ok(None) if retries > 0 => {
                            debug!(number, "failed to fetch block (doesn't exist), retrying");
                            retries -= 1;
                        }
                        Err(err) => {
                            error!(number, %err, "failed to fetch block");
                            break None;
                        }
                        Ok(None) => {
                            error!(number, "failed to fetch block (doesn't exist)");
                            break None;
                        }
                    }
                };
                let Some(block) = block else {
                    break;
                };
                self.known_blocks.put(number, block);
                if self.known_blocks.len() == BLOCK_CACHE_SIZE.get() {
                    // Cache is full, should be consumed before filling more blocks.
                    debug!(number, "cache full");
                    break;
                }
            }
        }
        }
    }
}

#[cfg(test)]
mod regression_tests {
    use super::*;
    use crate::{
        heart::{Heartbeat, PendingTransactionConfig},
        Provider, ProviderBuilder,
    };
    use alloy_rpc_types_eth::{Block, BlockTransactions};
    use alloy_transport::mock::Asserter;
    use futures::{poll, FutureExt};
    use std::{pin::pin, task::Poll, time::Duration};

    #[cfg(feature = "pubsub")]
    use alloy_json_rpc::{Id, Request};
    #[cfg(feature = "pubsub")]
    use alloy_pubsub::{ConnectionHandle, PubSubConnect};
    #[cfg(feature = "pubsub")]
    use alloy_rpc_client::RpcClient;
    #[cfg(feature = "pubsub")]
    use alloy_transport::{TransportErrorKind, TransportResult};
    #[cfg(feature = "pubsub")]
    use std::sync::Mutex;

    /// Gives one connection, which the test drives by hand.
    #[cfg(feature = "pubsub")]
    #[derive(Clone, Debug, Default)]
    struct OneConnection(Arc<Mutex<Option<ConnectionHandle>>>);

    #[cfg(feature = "pubsub")]
    impl PubSubConnect for OneConnection {
        fn is_local(&self) -> bool {
            true
        }

        async fn connect(&self) -> TransportResult<ConnectionHandle> {
            self.0
                .lock()
                .unwrap()
                .take()
                .ok_or_else(|| TransportErrorKind::non_retryable_str("used"))
        }
    }

    #[tokio::test]
    async fn paused_wait_returns_immediately_when_unpaused() {
        let paused = Paused::default();
        let mut wait = pin!(paused.wait());
        assert_eq!(poll!(&mut wait), Poll::Ready(false));
    }

    #[tokio::test]
    async fn paused_wait_wakes_all_waiters() {
        let paused = Paused::default();
        paused.set_paused(true);
        let mut first = pin!(paused.wait());
        let mut second = pin!(paused.wait());
        assert!(poll!(&mut first).is_pending());
        assert!(poll!(&mut second).is_pending());

        paused.set_paused(false);
        assert_eq!(poll!(&mut first), Poll::Ready(true));
        assert_eq!(poll!(&mut second), Poll::Ready(true));
    }

    #[tokio::test]
    async fn paused_wait_rechecks_state_after_notification() {
        let paused = Paused::default();
        paused.set_paused(true);
        let mut wait = pin!(paused.wait());
        assert!(poll!(&mut wait).is_pending());

        for _ in 0..3 {
            // Pause again before the notified waiter gets a chance to resume.
            paused.set_paused(false);
            paused.set_paused(true);
            assert!(poll!(&mut wait).is_pending());
        }

        paused.set_paused(false);
        assert_eq!(poll!(&mut wait), Poll::Ready(true));
    }

    #[tokio::test]
    async fn heartbeat_continues_after_invalid_block_number() {
        let asserter = Asserter::new();
        let provider = ProviderBuilder::new().connect_mocked_client(asserter.clone());
        for number in 0..=2 {
            let mut block: Block = Block::default();
            block.header.inner.number = number;
            asserter.push_success(&Some(block));
        }

        let new_blocks = NewBlocks::<Ethereum>::new(provider.weak_client());
        let paused = new_blocks.paused.clone();
        let numbers = futures::stream::iter([NO_BLOCK_NUMBER, 1, NO_BLOCK_NUMBER, 2]);
        let stream = Box::pin(new_blocks.into_block_stream(numbers));
        let heartbeat = Heartbeat::<Ethereum, _>::new(stream, paused).spawn();

        let tx_hash = B256::with_last_byte(1);
        let config = PendingTransactionConfig::new(tx_hash).with_required_confirmations(2);
        let pending = heartbeat.watch_tx(config, Some(1)).await.unwrap();
        assert_eq!(
            tokio::time::timeout(Duration::from_secs(2), pending).await.unwrap().unwrap(),
            tx_hash
        );
    }

    #[tokio::test]
    async fn heartbeat_handles_same_height_reorg() {
        let asserter = Asserter::new();
        let provider = ProviderBuilder::new().connect_mocked_client(asserter.clone());
        let block = |number, hash, parent_hash, txs| {
            let mut block: Block = Block::default();
            block.header.hash = B256::with_last_byte(hash);
            block.header.inner.number = number;
            block.header.inner.parent_hash = B256::with_last_byte(parent_hash);
            block.transactions = BlockTransactions::Hashes(txs);
            block
        };
        let orphaned_tx = B256::with_last_byte(1);
        let canonical_tx = B256::with_last_byte(2);

        // Block 1 is replaced at the same height, which only shows in the parent of block 2.
        asserter.push_success(&Some(block(0, 10, 0, vec![])));
        asserter.push_success(&Some(block(1, 11, 10, vec![orphaned_tx])));
        asserter.push_success(&Some(block(2, 22, 21, vec![])));
        asserter.push_success(&Some(block(1, 21, 10, vec![canonical_tx])));

        let new_blocks = NewBlocks::<Ethereum>::new(provider.weak_client());
        let paused = new_blocks.paused.clone();
        let numbers = futures::stream::iter([1, 2]);
        let stream = Box::pin(new_blocks.into_block_stream(numbers));
        let heartbeat = Heartbeat::<Ethereum, _>::new(stream, paused).spawn();

        let watch = |tx_hash| {
            let config = PendingTransactionConfig::new(tx_hash).with_required_confirmations(2);
            heartbeat.watch_tx(config, None)
        };
        let orphaned = watch(orphaned_tx).await.unwrap();
        let canonical = watch(canonical_tx).await.unwrap();

        assert_eq!(
            tokio::time::timeout(Duration::from_secs(2), canonical).await.unwrap().unwrap(),
            canonical_tx
        );
        // The block stream has ended, so the watcher fails instead of resolving.
        assert!(
            !matches!(orphaned.now_or_never(), Some(Ok(_))),
            "orphaned transaction was confirmed"
        );
    }

    #[tokio::test]
    async fn new_blocks_drops_stale_child_on_reorg() {
        let asserter = Asserter::new();
        let provider = ProviderBuilder::new().connect_mocked_client(asserter.clone());
        let block = |number, hash, parent_hash| {
            let mut block: Block = Block::default();
            block.header.hash = B256::with_last_byte(hash);
            block.header.inner.number = number;
            block.header.inner.parent_hash = B256::with_last_byte(parent_hash);
            block
        };

        // Block 2 is from a fork the node has left, so refetching block 1 returns the block that
        // was already yielded. This used to put block 2 back and loop on block 1 forever.
        asserter.push_success(&Some(block(0, 10, 0)));
        asserter.push_success(&Some(block(1, 11, 10)));
        asserter.push_success(&Some(block(2, 22, 21)));
        for _ in 0..3 {
            asserter.push_success(&Some(block(1, 11, 10)));
        }

        let new_blocks = NewBlocks::<Ethereum>::new(provider.weak_client());
        let numbers = futures::stream::iter([1, 2]);
        let yielded: Vec<_> = new_blocks
            .into_block_stream(numbers)
            .map(|block| (block.header.number, block.header.hash))
            .collect()
            .await;
        let hash = B256::with_last_byte;
        assert_eq!(yielded, [(0, hash(10)), (1, hash(11)), (1, hash(11))]);
    }

    #[cfg(feature = "pubsub")]
    #[tokio::test]
    async fn new_blocks_polls_when_subscription_fails() {
        let (handle, mut backend) = ConnectionHandle::new();
        let connection = OneConnection(Arc::new(Mutex::new(Some(handle))));
        let client = RpcClient::connect_pubsub(connection).await.unwrap();
        let mut blocks = pin!(NewBlocks::<Ethereum>::new(client.get_weak()).into_stream());

        let respond = async {
            let request = backend.recv_from_frontend().await.unwrap();
            let request: serde_json::Value = serde_json::from_str(request.get()).unwrap();
            assert_eq!(request["method"], "eth_subscribe");
            let error = serde_json::json!({
                "jsonrpc": "2.0",
                "id": request["id"],
                "error": { "code": -32601, "message": "method not found" },
            });
            backend.send_to_frontend(serde_json::from_value(error).unwrap()).unwrap();
            let request = backend.recv_from_frontend().await.unwrap();
            serde_json::from_str::<serde_json::Value>(request.get()).unwrap()["method"].clone()
        };

        // A failed subscription used to end the stream, and with it the heartbeat.
        tokio::select! {
            _ = blocks.next() => panic!("the block stream ended after a failed subscription"),
            method = tokio::time::timeout(Duration::from_secs(5), respond) => {
                assert_eq!(method.unwrap(), "eth_blockNumber");
            }
        }

        // The service cannot reconnect, so it stops, and polling must end with it.
        drop(backend);
        let end = tokio::time::timeout(Duration::from_secs(5), blocks.next()).await;
        assert!(end.unwrap().is_none(), "the block stream polled on after the service stopped");
    }

    #[cfg(feature = "pubsub")]
    #[tokio::test]
    async fn new_blocks_polls_when_subscription_ends() {
        let (handle, mut backend) = ConnectionHandle::new();
        let connection = OneConnection(Arc::new(Mutex::new(Some(handle))));
        let client = RpcClient::connect_pubsub(connection).await.unwrap();
        let pubsub = client.pubsub_frontend().unwrap().clone();
        let mut blocks = pin!(NewBlocks::<Ethereum>::new(client.get_weak()).into_stream());

        // The stream yields the first block that the subscription announces, so that it holds
        // the subscription before the subscription ends.
        let respond = async {
            let request = backend.recv_from_frontend().await.unwrap();
            let request: serde_json::Value = serde_json::from_str(request.get()).unwrap();
            assert_eq!(request["method"], "eth_subscribe");
            let response = serde_json::json!({
                "jsonrpc": "2.0",
                "id": request["id"],
                "result": "0x1",
            });
            backend.send_to_frontend(serde_json::from_value(response).unwrap()).unwrap();
            let block: Block = Block::default();
            let block = serde_json::to_value(block).unwrap();
            let notification = serde_json::json!({
                "jsonrpc": "2.0",
                "method": "eth_subscription",
                "params": { "subscription": "0x1", "result": block },
            });
            backend.send_to_frontend(serde_json::from_value(notification).unwrap()).unwrap();

            let request = backend.recv_from_frontend().await.unwrap();
            let request: serde_json::Value = serde_json::from_str(request.get()).unwrap();
            assert_eq!(request["method"], "eth_getBlockByNumber");
            let response = serde_json::json!({
                "jsonrpc": "2.0",
                "id": request["id"],
                "result": block,
            });
            backend.send_to_frontend(serde_json::from_value(response).unwrap()).unwrap();
        };
        let timeout = Duration::from_secs(5);
        let (block, responded) = tokio::join!(
            tokio::time::timeout(timeout, blocks.next()),
            tokio::time::timeout(timeout, respond)
        );
        responded.unwrap();
        assert_eq!(block.unwrap().unwrap().header.number, 0);

        // The service closes the subscription of its only holder. Its local ID is the hash of the
        // params of the subscribe request.
        let local_id = Request::new("eth_subscribe", Id::Number(1), ("newHeads",))
            .serialize()
            .unwrap()
            .params_hash();
        pubsub.unsubscribe(local_id).unwrap();

        // The backend receives `eth_unsubscribe`, then the first poll.
        let respond = async {
            loop {
                let request = backend.recv_from_frontend().await.unwrap();
                let request: serde_json::Value = serde_json::from_str(request.get()).unwrap();
                if request["method"] != "eth_unsubscribe" {
                    break request["method"].clone();
                }
            }
        };

        // An ended subscription used to end the stream, and with it the heartbeat.
        tokio::select! {
            _ = blocks.next() => panic!("the block stream ended after the subscription ended"),
            method = tokio::time::timeout(Duration::from_secs(5), respond) => {
                assert_eq!(method.unwrap(), "eth_blockNumber");
            }
        }

        // The service cannot reconnect, so it stops, and polling must end with it.
        drop(backend);
        let end = tokio::time::timeout(Duration::from_secs(5), blocks.next()).await;
        assert!(end.unwrap().is_none(), "the block stream polled on after the service stopped");
    }
}

#[cfg(all(test, feature = "anvil-api"))] // Tests rely heavily on ability to mine blocks on demand.
mod tests {
    use super::*;
    use crate::{ext::AnvilApi, Provider, ProviderBuilder};
    use alloy_node_bindings::Anvil;
    use std::{future::Future, time::Duration};

    async fn timeout<T: Future>(future: T) -> T::Output {
        try_timeout(future).await.expect("Timeout")
    }

    async fn try_timeout<T: Future>(future: T) -> Option<T::Output> {
        tokio::time::timeout(Duration::from_secs(2), future).await.ok()
    }

    #[tokio::test]
    async fn yield_many_blocks_http() {
        yield_many_blocks(false).await;
    }
    #[tokio::test]
    #[cfg(feature = "ws-base")]
    async fn yield_many_blocks_ws() {
        yield_many_blocks(true).await;
    }
    async fn yield_many_blocks(ws: bool) {
        // Make sure that we can process more blocks than fits in the cache.
        const BLOCKS_TO_MINE: usize = BLOCK_CACHE_SIZE.get() + 1;

        let anvil = Anvil::new().spawn();

        let url = if ws { anvil.ws_endpoint() } else { anvil.endpoint() };
        let provider = ProviderBuilder::new().connect(&url).await.unwrap();

        let new_blocks = NewBlocks::<Ethereum>::new(provider.weak_client()).with_next_yield(1);
        let mut stream = Box::pin(new_blocks.into_stream());
        if ws {
            let _ = try_timeout(stream.next()).await; // Subscribe to newHeads.
        }

        // We will also use provider to manipulate anvil instance via RPC.
        provider.anvil_mine(Some(BLOCKS_TO_MINE as u64), None).await.unwrap();

        let blocks = timeout(stream.take(BLOCKS_TO_MINE).collect::<Vec<_>>()).await;
        assert_eq!(blocks.len(), BLOCKS_TO_MINE);
        let first = blocks[0].header.number;
        assert_eq!(first, 1);
        for (i, block) in blocks.iter().enumerate() {
            assert_eq!(block.header.number, first + i as u64);
        }
    }
}
