use crate::Error;
use alloy_network::Ethereum;
use alloy_primitives::{Address, B256};
use alloy_provider::{FilterPollerBuilder, Network, Provider};
use alloy_rpc_types_eth::{BlockNumberOrTag, Filter, FilterBlockOption, Log, Topic, ValueOrArray};
use alloy_sol_types::SolEvent;
use alloy_transport::{BoxFuture, RpcError, TransportResult};
use futures::Stream;
use futures_util::{StreamExt, TryStreamExt};
use std::{fmt, marker::PhantomData};

/// Helper for managing the event filter before querying or streaming its logs
#[must_use = "event filters do nothing unless you `query`, `watch`, or `stream` them"]
pub struct Event<P, E, N = Ethereum> {
    /// The provider to use for querying or streaming logs.
    pub provider: P,
    /// The filter to use for querying or streaming logs.
    pub filter: Filter,
    _phantom: PhantomData<(E, N)>,
}

impl<P: fmt::Debug, E, N> fmt::Debug for Event<P, E, N> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Event")
            .field("provider", &self.provider)
            .field("filter", &self.filter)
            .field("event_type", &format_args!("{}", std::any::type_name::<E>()))
            .finish()
    }
}

#[doc(hidden)]
impl<'a, P: Provider<N>, E: SolEvent, N: Network> Event<&'a P, E, N> {
    // `sol!` macro constructor, see `#[sol(rpc)]`. Not public API.
    // NOTE: please avoid changing this function due to its use in the `sol!` macro.
    pub fn new_sol(provider: &'a P, address: &Address) -> Self {
        // keccak256 hash of the event signature needed for the filter to actually filter by event
        // check that the event is not anonymous to include the event signature in the filter
        if E::ANONYMOUS {
            Self::new(provider, Filter::new().address(*address))
        } else {
            Self::new(provider, Filter::new().address(*address).event_signature(E::SIGNATURE_HASH))
        }
    }
}

impl<P: Provider<N>, E: SolEvent, N: Network> Event<P, E, N> {
    /// Creates a new event with the provided provider and filter.
    pub const fn new(provider: P, filter: Filter) -> Self {
        Self { provider, filter, _phantom: PhantomData }
    }

    /// Queries the blockchain for the selected filter and returns a vector of matching event logs.
    pub async fn query(&self) -> Result<Vec<(E, Log)>, Error> {
        let logs = self.query_raw().await?;
        logs.into_iter().map(|log| Ok((decode_log(&log)?, log))).collect()
    }

    /// Queries the blockchain for the selected filter and returns a vector of matching event logs,
    /// without decoding them.
    pub async fn query_raw(&self) -> TransportResult<Vec<Log>> {
        self.provider.get_logs(&self.filter).await
    }

    /// Watches for events that match the filter.
    ///
    /// Returns a stream of decoded events and raw logs.
    #[doc(alias = "stream")]
    #[doc(alias = "stream_with_meta")]
    pub async fn watch(&self) -> TransportResult<EventPoller<E>> {
        let poller = self.provider.watch_logs(&self.filter).await?;
        Ok(poller.into())
    }

    /// Subscribes to the stream of events that match the filter.
    ///
    /// Returns a stream of decoded events and raw logs.
    #[cfg(feature = "pubsub")]
    pub async fn subscribe(&self) -> TransportResult<subscription::EventSubscription<E>> {
        let sub = self.provider.subscribe_logs(&self.filter).await?;
        Ok(sub.into())
    }

    /// Sets the inner filter object
    ///
    /// See [`Filter::select`].
    pub fn select(mut self, filter: impl Into<FilterBlockOption>) -> Self {
        self.filter.block_option = filter.into();
        self
    }

    /// Sets the from block number
    pub fn from_block<B: Into<BlockNumberOrTag>>(mut self, block: B) -> Self {
        self.filter.block_option = self.filter.block_option.with_from_block(block.into());
        self
    }

    /// Sets the to block number
    pub fn to_block<B: Into<BlockNumberOrTag>>(mut self, block: B) -> Self {
        self.filter.block_option = self.filter.block_option.with_to_block(block.into());
        self
    }

    /// Return `true` if filter configured to match pending block.
    ///
    /// This means that both `from_block` and `to_block` are set to the pending
    /// tag.
    pub fn is_pending_block_filter(&self) -> bool {
        self.filter.block_option.get_from_block().is_some_and(BlockNumberOrTag::is_pending)
            && self.filter.block_option.get_to_block().is_some_and(BlockNumberOrTag::is_pending)
    }

    /// Pins the block hash for the filter
    pub fn at_block_hash<A: Into<B256>>(mut self, hash: A) -> Self {
        self.filter.block_option = self.filter.block_option.with_block_hash(hash.into());
        self
    }

    /// Sets the address to query with this filter.
    ///
    /// See [`Filter::address`].
    pub fn address<A: Into<ValueOrArray<Address>>>(mut self, address: A) -> Self {
        self.filter.address = address.into().into();
        self
    }

    /// Given the event signature in string form, it hashes it and adds it to the topics to monitor
    pub fn event(mut self, event_name: &str) -> Self {
        self.filter = self.filter.event(event_name);
        self
    }

    /// Hashes all event signatures and sets them as array to event_signature(topic0)
    pub fn events(mut self, events: impl IntoIterator<Item = impl AsRef<[u8]>>) -> Self {
        self.filter = self.filter.events(events);
        self
    }

    /// Sets event_signature(topic0) (the event name for non-anonymous events)
    pub fn event_signature<TO: Into<Topic>>(mut self, topic: TO) -> Self {
        self.filter.topics[0] = topic.into();
        self
    }

    /// Sets the 1st indexed topic
    pub fn topic1<TO: Into<Topic>>(mut self, topic: TO) -> Self {
        self.filter.topics[1] = topic.into();
        self
    }

    /// Sets the 2nd indexed topic
    pub fn topic2<TO: Into<Topic>>(mut self, topic: TO) -> Self {
        self.filter.topics[2] = topic.into();
        self
    }

    /// Sets the 3rd indexed topic
    pub fn topic3<TO: Into<Topic>>(mut self, topic: TO) -> Self {
        self.filter.topics[3] = topic.into();
        self
    }

    /// Returns a [`ChunkedEvent`] builder for querying large block ranges.
    ///
    /// The builder attempts the full block range optimistically first. If that fails, it splits
    /// the range into `chunk_size`-block windows and queries them concurrently. If an individual
    /// chunk still fails, it falls back to block-by-block queries for that chunk.
    ///
    /// # Example
    ///
    /// ```ignore
    /// let logs = event
    ///     .chunked()
    ///     .chunk_size(1_000)
    ///     .concurrent(10)
    ///     .query()
    ///     .await?;
    /// ```
    pub fn chunked(self) -> ChunkedEvent<P, E, N> {
        ChunkedEvent {
            provider: self.provider,
            filter: self.filter,
            chunk_size: 1_000,
            max_concurrent: 5,
            _phantom: PhantomData,
        }
    }
}

impl<P: Clone, E, N> Event<&P, E, N> {
    /// Clones the provider and returns a new event with the cloned provider.
    pub fn with_cloned_provider(self) -> Event<P, E, N> {
        Event { provider: self.provider.clone(), filter: self.filter, _phantom: PhantomData }
    }
}

/// A chunked event query builder.
///
/// Omitted `fromBlock` and `toBlock` bounds each default to `latest`, as in `eth_getLogs`.
/// To query from genesis, call `.from_block(BlockNumberOrTag::Earliest)` before `.chunked()`.
///
/// Created via [`Event::chunked`]. Configure chunk size and concurrency, then call
/// [`query`](ChunkedEvent::query) or [`query_raw`](ChunkedEvent::query_raw).
///
/// Attempts the full block range optimistically first. If that fails, the range is split into
/// `chunk_size`-block windows queried concurrently (bounded by `max_concurrent`). If an
/// individual chunk still fails, each block in that chunk is queried individually.
#[must_use = "ChunkedEvent does nothing unless you call a query or stream method"]
#[derive(Clone)]
pub struct ChunkedEvent<P, E, N = Ethereum> {
    provider: P,
    filter: Filter,
    chunk_size: u64,
    max_concurrent: usize,
    _phantom: PhantomData<(E, N)>,
}

impl<P: fmt::Debug, E, N> fmt::Debug for ChunkedEvent<P, E, N> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("ChunkedEvent")
            .field("provider", &self.provider)
            .field("filter", &self.filter)
            .field("chunk_size", &self.chunk_size)
            .field("max_concurrent", &self.max_concurrent)
            .field("event_type", &format_args!("{}", std::any::type_name::<E>()))
            .finish()
    }
}

impl<P, E, N> ChunkedEvent<P, E, N> {
    /// Sets the chunk size in blocks (default: 1 000).
    ///
    /// # Panics
    ///
    /// Panics if `chunk_size` is 0.
    pub fn chunk_size(mut self, chunk_size: u64) -> Self {
        assert!(chunk_size > 0, "chunk_size must be greater than 0");
        self.chunk_size = chunk_size;
        self
    }

    /// Sets the maximum number of concurrent chunk requests (default: 5).
    ///
    /// # Panics
    ///
    /// Panics if `max_concurrent` is 0.
    pub fn concurrent(mut self, max_concurrent: usize) -> Self {
        assert!(max_concurrent > 0, "max_concurrent must be greater than 0");
        self.max_concurrent = max_concurrent;
        self
    }
}

impl<P: Provider<N> + Clone + 'static, E: SolEvent + Send + Sync + 'static, N: Network>
    std::future::IntoFuture for ChunkedEvent<P, E, N>
{
    type Output = Result<Vec<(E, Log)>, Error>;
    type IntoFuture = BoxFuture<'static, Self::Output>;

    fn into_future(self) -> Self::IntoFuture {
        Box::pin(async move { self.query().await })
    }
}

impl<P: Provider<N> + Clone, E: SolEvent, N: Network> ChunkedEvent<P, E, N> {
    /// Queries the blockchain for matching event logs, decoding them.
    ///
    /// See [`query_raw`](Self::query_raw) for the full description of the chunked strategy.
    pub async fn query(&self) -> Result<Vec<(E, Log)>, Error> {
        let logs = self.query_raw().await?;
        logs.into_iter().map(|log| Ok((decode_log(&log)?, log))).collect()
    }

    /// Queries the blockchain for matching event logs, without decoding.
    ///
    /// Attempts the full block range optimistically first. If that fails, splits the range into
    /// `chunk_size`-block windows queried concurrently (up to `max_concurrent` at a time). If an
    /// individual chunk still fails, falls back to querying each block individually.
    ///
    /// # Errors
    ///
    /// If the initial request fails, this method returns a local usage error for block hash
    /// filters or reversed block ranges, and [`RpcError::NullResp`] if the range uses a `safe` or
    /// `finalized` tag that the node cannot resolve.
    pub async fn query_raw(&self) -> TransportResult<Vec<Log>> {
        if let Ok(logs) = self.provider.get_logs(&self.filter).await {
            return Ok(logs);
        }
        self.get_logs_chunked().await
    }

    /// Streams matching event logs, fetching them in ordered chunks and decoding each log.
    ///
    /// Unlike [`query`](Self::query), this method does not attempt to query the full block range
    /// first. It queries up to [`chunk_size`](Self::chunk_size) blocks per stream item, with at
    /// most [`max_concurrent`](Self::concurrent) requests in flight. If an individual chunk
    /// request fails, it falls back to querying each block in that chunk individually.
    ///
    /// # Errors
    ///
    /// Returns a local usage error for block hash filters or reversed block ranges, and
    /// [`RpcError::NullResp`] if the range uses a `safe` or `finalized` tag that the node cannot
    /// resolve. RPC and decoding errors that occur while querying chunks are yielded by the
    /// returned stream.
    pub async fn query_stream(
        &self,
    ) -> Result<impl Stream<Item = Result<(E, Log), Error>> + use<P, E, N>, Error> {
        let stream = self.query_raw_stream().await?;
        Ok(stream
            .map(|result| result.map_err(Error::from).and_then(|log| Ok((decode_log(&log)?, log)))))
    }

    /// Streams matching raw event logs, fetching them in ordered chunks.
    ///
    /// Unlike [`query_raw`](Self::query_raw), this method does not attempt to query the full block
    /// range first. It queries up to [`chunk_size`](Self::chunk_size) blocks per stream item, with
    /// at most [`max_concurrent`](Self::concurrent) requests in flight. If an individual chunk
    /// request fails, it falls back to querying each block in that chunk individually.
    ///
    /// # Errors
    ///
    /// Returns a local usage error for block hash filters or reversed block ranges, and
    /// [`RpcError::NullResp`] if the range uses a `safe` or `finalized` tag that the node cannot
    /// resolve. RPC errors that occur while querying chunks are yielded by the returned stream.
    pub async fn query_raw_stream(
        &self,
    ) -> TransportResult<impl Stream<Item = TransportResult<Log>> + use<P, E, N>> {
        let (from, to) = self.resolved_block_range().await?;
        Ok(self
            .chunk_stream(from, to)
            .map_ok(|(_, logs)| futures::stream::iter(logs.into_iter().map(Ok)))
            .try_flatten())
    }

    /// Divides the block range into chunks and queries them concurrently, falling back to
    /// single-block queries for any chunk that fails.
    async fn get_logs_chunked(&self) -> TransportResult<Vec<Log>> {
        let (from, to) = self.resolved_block_range().await?;

        self.chunk_stream(from, to).map_ok(|(_, logs)| logs).try_concat().await
    }

    async fn resolved_block_range(&self) -> TransportResult<(u64, u64)> {
        let FilterBlockOption::Range { from_block, to_block } = self.filter.block_option else {
            return Err(RpcError::local_usage_str(
                "chunked queries require a block range filter, not a block hash filter",
            ));
        };

        let from_tag = from_block.unwrap_or(BlockNumberOrTag::Latest);
        let to_tag = to_block.unwrap_or(BlockNumberOrTag::Latest);
        let from = resolve_block_tag(&self.provider, from_tag).await?;
        // A moving block tag can resolve differently between RPC calls.
        let to = if from_tag == to_tag {
            from
        } else {
            resolve_block_tag(&self.provider, to_tag).await?
        };

        if from > to {
            return Err(RpcError::local_usage_str(&format!(
                "invalid block range: from block {from} is greater than to block {to}"
            )));
        }

        Ok((from, to))
    }

    /// Returns a stream of per-chunk results over `[from, to]`.
    ///
    /// Each item is the result of querying one `chunk_size`-block window, falling back to
    /// single-block queries if the chunk request fails. Results are yielded in block-range order.
    fn chunk_stream(
        &self,
        from: u64,
        to: u64,
    ) -> impl Stream<Item = TransportResult<(u64, Vec<Log>)>> {
        let filter = self.filter.clone();
        let provider = self.provider.clone();
        let max_concurrent = self.max_concurrent;

        futures::stream::iter(chunk_ranges(from, to, self.chunk_size))
            .map(move |(start_block, end_block)| {
                let chunk_filter = filter.clone().from_block(start_block).to_block(end_block);
                let provider = provider.clone();
                async move { query_chunk(&provider, &chunk_filter, start_block, end_block).await }
            })
            .buffered(max_concurrent)
    }
}

/// Lazily generates `(start, end)` block pairs for each chunk to avoid OOM on huge ranges.
fn chunk_ranges(from: u64, to: u64, chunk_size: u64) -> impl Iterator<Item = (u64, u64)> {
    std::iter::successors((from <= to).then_some(from), move |&prev| {
        let end = prev.saturating_add(chunk_size - 1).min(to);
        if end >= to {
            None
        } else {
            end.checked_add(1)
        }
    })
    .map(move |start| (start, start.saturating_add(chunk_size - 1).min(to)))
}

/// Queries a single chunk of blocks, falling back to block-by-block queries if the chunk fails.
async fn query_chunk<P: Provider<N>, N: Network>(
    provider: &P,
    filter: &Filter,
    start_block: u64,
    end_block: u64,
) -> TransportResult<(u64, Vec<Log>)> {
    match provider.get_logs(filter).await {
        Ok(logs) => Ok((start_block, logs)),
        Err(err) => {
            tracing::debug!(
                %err,
                start_block,
                end_block,
                "chunk query failed, falling back to single-block queries"
            );
            let mut fallback_logs = Vec::new();
            for block in start_block..=end_block {
                let single_filter = filter.clone().from_block(block).to_block(block);
                fallback_logs.extend(provider.get_logs(&single_filter).await?);
            }
            Ok((start_block, fallback_logs))
        }
    }
}

/// An event poller.
///
/// Polling configuration is available through the [`poller`](Self::poller) field.
pub struct EventPoller<E> {
    /// The inner poller.
    pub poller: FilterPollerBuilder<Log>,
    _phantom: PhantomData<E>,
}

impl<E> AsRef<FilterPollerBuilder<Log>> for EventPoller<E> {
    #[inline]
    fn as_ref(&self) -> &FilterPollerBuilder<Log> {
        &self.poller
    }
}

impl<E> AsMut<FilterPollerBuilder<Log>> for EventPoller<E> {
    #[inline]
    fn as_mut(&mut self) -> &mut FilterPollerBuilder<Log> {
        &mut self.poller
    }
}

impl<E> fmt::Debug for EventPoller<E> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("EventPoller")
            .field("poller", &self.poller)
            .field("event_type", &format_args!("{}", std::any::type_name::<E>()))
            .finish()
    }
}

impl<E> From<FilterPollerBuilder<Log>> for EventPoller<E> {
    fn from(poller: FilterPollerBuilder<Log>) -> Self {
        Self { poller, _phantom: PhantomData }
    }
}

impl<E: SolEvent> EventPoller<E> {
    /// Starts the poller and returns a stream that yields the decoded event and the raw log.
    ///
    /// Note that this stream will not return `None` until the provider is dropped.
    pub fn into_stream(self) -> impl Stream<Item = alloy_sol_types::Result<(E, Log)>> + Unpin {
        self.poller
            .into_stream()
            .flat_map(futures_util::stream::iter)
            .map(|log| decode_log(&log).map(|e| (e, log)))
    }
}

/// Resolves a [`BlockNumberOrTag`] to a concrete block number.
///
/// Returns `0` for [`BlockNumberOrTag::Earliest`] and uses [`Provider::get_block_number_by_id`]
/// to resolve `Latest`, `Safe`, and `Finalized`. `Pending` is resolved to `Latest`.
///
/// Returns [`RpcError::NullResp`] if the node has no block for the requested `Safe` or `Finalized`
/// tag.
async fn resolve_block_tag<P: Provider<N>, N: Network>(
    provider: &P,
    tag: BlockNumberOrTag,
) -> TransportResult<u64> {
    match tag {
        BlockNumberOrTag::Number(number) => Ok(number),
        BlockNumberOrTag::Earliest => Ok(0),
        // The pending block has no stable number to chunk on, and nodes disagree on what it
        // resolves to: some return `latest + 1`, others return null. Pin it to `latest`.
        BlockNumberOrTag::Pending => provider.get_block_number().await,
        // Latest, Safe, Finalized
        _ => provider.get_block_number_by_id(tag.into()).await?.ok_or(RpcError::NullResp),
    }
}

fn decode_log<E: SolEvent>(log: &Log) -> alloy_sol_types::Result<E> {
    E::decode_log_data(log.as_ref())
}

#[cfg(feature = "pubsub")]
pub(crate) mod subscription {
    use super::*;
    use alloy_pubsub::Subscription;

    /// An event subscription.
    ///
    /// Underlying subscription is available through the [`sub`](Self::sub) field.
    pub struct EventSubscription<E> {
        /// The inner poller.
        pub sub: Subscription<Log>,
        _phantom: PhantomData<E>,
    }

    impl<E> AsRef<Subscription<Log>> for EventSubscription<E> {
        #[inline]
        fn as_ref(&self) -> &Subscription<Log> {
            &self.sub
        }
    }

    impl<E> AsMut<Subscription<Log>> for EventSubscription<E> {
        #[inline]
        fn as_mut(&mut self) -> &mut Subscription<Log> {
            &mut self.sub
        }
    }

    impl<E> fmt::Debug for EventSubscription<E> {
        fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
            f.debug_struct("EventSubscription")
                .field("sub", &self.sub)
                .field("event_type", &format_args!("{}", std::any::type_name::<E>()))
                .finish()
        }
    }

    impl<E> From<Subscription<Log>> for EventSubscription<E> {
        fn from(sub: Subscription<Log>) -> Self {
            Self { sub, _phantom: PhantomData }
        }
    }

    impl<E: SolEvent> EventSubscription<E> {
        /// Converts the subscription into a stream.
        pub fn into_stream(self) -> impl Stream<Item = alloy_sol_types::Result<(E, Log)>> + Unpin {
            self.sub.into_stream().map(|log| decode_log(&log).map(|e| (e, log)))
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use alloy_network::EthereumWallet;
    use alloy_primitives::U256;
    use alloy_provider::ext::AnvilApi;
    use alloy_rpc_types_eth::Header;
    use alloy_signer_local::PrivateKeySigner;
    use alloy_sol_types::sol;
    use alloy_transport::mock::Asserter;

    sol! {
        // solc v0.8.24; solc a.sol --via-ir --optimize --bin
        #[sol(rpc, bytecode = "60808060405234601557610147908161001a8239f35b5f80fdfe6080806040526004361015610012575f80fd5b5f3560e01c908163299d8665146100a7575063ffdf4f1b14610032575f80fd5b346100a3575f3660031901126100a357602a7f6d10b8446ff0ac11bb95d154e7b10a73042fb9fc3bca0c92de5397b2fe78496c6040518061009e819060608252600560608301526468656c6c6f60d81b608083015263deadbeef604060a0840193600160208201520152565b0390a2005b5f80fd5b346100a3575f3660031901126100a3577f4e4cd44610926680098f1b54e2bdd1fb952659144c471173bbb9cf966af3a988818061009e602a949060608252600560608301526468656c6c6f60d81b608083015263deadbeef604060a084019360016020820152015256fea26469706673582212202e640cd14a7310d4165f902d2721ef5b4640a08f5ae38e9ae5c315a9f9f4435864736f6c63430008190033")]
        #[allow(dead_code)]
        contract MyContract {
            #[derive(Debug, PartialEq, Eq)]
            event MyEvent(uint64 indexed, string, bool, bytes32);

            #[derive(Debug, PartialEq, Eq)]
            event WrongEvent(uint64 indexed, string, bool, bytes32);

            function doEmit() external {
                emit MyEvent(42, "hello", true, bytes32(uint256(0xdeadbeef)));
            }

            function doEmitWrongEvent() external {
                emit WrongEvent(42, "hello", true, bytes32(uint256(0xdeadbeef)));
            }
        }
    }

    #[tokio::test]
    async fn event_filters() {
        let _ = tracing_subscriber::fmt::try_init();

        let anvil = alloy_node_bindings::Anvil::new().spawn();

        let pk: PrivateKeySigner =
            "0xac0974bec39a17e36ba4a6b4d238ff944bacb478cbed5efcae784d7bf4f2ff80".parse().unwrap();
        let wallet = EthereumWallet::from(pk);
        let provider = alloy_provider::ProviderBuilder::new()
            .wallet(wallet.clone())
            .connect_http(anvil.endpoint_url());

        // let from = address!("f39Fd6e51aad88F6F4ce6aB8827279cffFb92266");
        let contract = MyContract::deploy(&provider).await.unwrap();

        let event: Event<_, MyContract::MyEvent, _> = Event::new(&provider, Filter::new());
        let all = event.query().await.unwrap();
        assert_eq!(all.len(), 0);

        // Same as above, but generated by `sol!`.
        let event = contract.MyEvent_filter();

        let poller = event.watch().await.unwrap();

        let _receipt =
            contract.doEmit().send().await.unwrap().get_receipt().await.expect("no receipt");

        let expected_event = MyContract::MyEvent {
            _0: 42,
            _1: "hello".to_string(),
            _2: true,
            _3: U256::from(0xdeadbeefu64).into(),
        };

        let mut stream = poller.into_stream();
        let (stream_event, stream_log) = stream.next().await.unwrap().unwrap();
        assert_eq!(MyContract::MyEvent::SIGNATURE_HASH.0, stream_log.topics().first().unwrap().0); // add check that the received event signature is the same as the one we expect
        assert_eq!(stream_event, expected_event);
        assert_eq!(stream_log.inner.address, *contract.address());
        assert_eq!(stream_log.block_number, Some(2));

        // This is not going to return `None`
        // assert!(stream.next().await.is_none());

        let all = event.query().await.unwrap();
        assert_eq!(all.len(), 1);
        assert_eq!(all[0].0, expected_event);
        assert_eq!(all[0].1, stream_log);

        // send the wrong event and make sure it is NOT picked up by the event filter
        let _wrong_receipt = contract
            .doEmitWrongEvent()
            .send()
            .await
            .unwrap()
            .get_receipt()
            .await
            .expect("no receipt");

        // we sent the wrong event
        // so no events should be returned when querying event.query() (MyEvent)
        let all = event.query().await.unwrap();
        assert_eq!(all.len(), 0);

        #[cfg(feature = "pubsub")]
        {
            let provider = alloy_provider::ProviderBuilder::new()
                .wallet(wallet)
                .connect(&anvil.ws_endpoint())
                .await
                .unwrap();

            let contract = MyContract::new(*contract.address(), provider);
            let event = contract.MyEvent_filter();

            let sub = event.subscribe().await.unwrap();

            contract.doEmit().send().await.unwrap().get_receipt().await.expect("no receipt");

            let mut stream = sub.into_stream();

            let (stream_event, stream_log) = stream.next().await.unwrap().unwrap();
            assert_eq!(
                MyContract::MyEvent::SIGNATURE_HASH.0,
                stream_log.topics().first().unwrap().0
            );
            assert_eq!(stream_event, expected_event);
            assert_eq!(stream_log.address(), *contract.address());
            assert_eq!(stream_log.block_number, Some(4));

            // send the request to emit the wrong event
            contract
                .doEmitWrongEvent()
                .send()
                .await
                .unwrap()
                .get_receipt()
                .await
                .expect("no receipt");

            // we sent the wrong event
            // so no events should be returned when querying event.query() (MyEvent)
            let all = event.query().await.unwrap();
            assert_eq!(all.len(), 0);
        }
    }

    /// Same test as above, but using builder methods.
    #[tokio::test]
    async fn event_builder_filters() {
        let _ = tracing_subscriber::fmt::try_init();

        let anvil = alloy_node_bindings::Anvil::new().spawn();
        let pk: PrivateKeySigner =
            "0xac0974bec39a17e36ba4a6b4d238ff944bacb478cbed5efcae784d7bf4f2ff80".parse().unwrap();
        let wallet = EthereumWallet::from(pk);
        let provider = alloy_provider::ProviderBuilder::new()
            .wallet(wallet.clone())
            .connect_http(anvil.endpoint_url());

        let contract = MyContract::deploy(&provider).await.unwrap();

        let event: Event<_, MyContract::MyEvent, _> = Event::new(&provider, Filter::new())
            .address(*contract.address())
            .event_signature(MyContract::MyEvent::SIGNATURE_HASH);
        let all = event.query().await.unwrap();
        assert_eq!(all.len(), 0);

        let poller = event.watch().await.unwrap();

        let _receipt =
            contract.doEmit().send().await.unwrap().get_receipt().await.expect("no receipt");

        let expected_event = MyContract::MyEvent {
            _0: 42,
            _1: "hello".to_string(),
            _2: true,
            _3: U256::from(0xdeadbeefu64).into(),
        };

        let mut stream = poller.into_stream();
        let (stream_event, stream_log) = stream.next().await.unwrap().unwrap();
        assert_eq!(MyContract::MyEvent::SIGNATURE_HASH.0, stream_log.topics().first().unwrap().0); // add check that the received event signature is the same as the one we expect
        assert_eq!(stream_event, expected_event);
        assert_eq!(stream_log.inner.address, *contract.address());
        assert_eq!(stream_log.block_number, Some(2));

        // This is not going to return `None`
        // assert!(stream.next().await.is_none());

        let all = event.query().await.unwrap();
        assert_eq!(all.len(), 1);
        assert_eq!(all[0].0, expected_event);
        assert_eq!(all[0].1, stream_log);

        // send the wrong event and make sure it is NOT picked up by the event filter
        let _wrong_receipt = contract
            .doEmitWrongEvent()
            .send()
            .await
            .unwrap()
            .get_receipt()
            .await
            .expect("no receipt");

        // we sent the wrong event
        // so no events should be returned when querying event.query() (MyEvent)
        let all = event.query().await.unwrap();
        assert_eq!(all.len(), 0);

        #[cfg(feature = "pubsub")]
        {
            let provider = alloy_provider::ProviderBuilder::new()
                .wallet(wallet)
                .connect(&anvil.ws_endpoint())
                .await
                .unwrap();

            let contract = MyContract::new(*contract.address(), &provider);
            let event: Event<_, MyContract::MyEvent, _> = Event::new(&provider, Filter::new())
                .address(*contract.address())
                .event_signature(MyContract::MyEvent::SIGNATURE_HASH);

            let sub = event.subscribe().await.unwrap();

            contract.doEmit().send().await.unwrap().get_receipt().await.expect("no receipt");

            let mut stream = sub.into_stream();

            let (stream_event, stream_log) = stream.next().await.unwrap().unwrap();
            assert_eq!(
                MyContract::MyEvent::SIGNATURE_HASH.0,
                stream_log.topics().first().unwrap().0
            );
            assert_eq!(stream_event, expected_event);
            assert_eq!(stream_log.address(), *contract.address());
            assert_eq!(stream_log.block_number, Some(4));

            // send the request to emit the wrong event
            contract
                .doEmitWrongEvent()
                .send()
                .await
                .unwrap()
                .get_receipt()
                .await
                .expect("no receipt");

            // we sent the wrong event
            // so no events should be returned when querying event.query() (MyEvent)
            let all = event.query().await.unwrap();
            assert_eq!(all.len(), 0);
        }
    }

    /// Verifies that the chunked query APIs collect and stream the correct logs in block order
    /// when events are spread across a range requiring multiple chunks.
    #[tokio::test]
    async fn chunked_query_collects_and_orders_logs() {
        let _ = tracing_subscriber::fmt::try_init();

        let anvil = alloy_node_bindings::Anvil::new().spawn();
        let pk: PrivateKeySigner =
            "0xac0974bec39a17e36ba4a6b4d238ff944bacb478cbed5efcae784d7bf4f2ff80".parse().unwrap();
        let provider = alloy_provider::ProviderBuilder::new()
            .wallet(EthereumWallet::from(pk))
            .connect_http(anvil.endpoint_url());

        let contract = MyContract::deploy(&provider).await.unwrap();

        // Emit three events spread across a 100-block range: start, middle, and end.
        // This exercises chunk boundary handling and result ordering after the merge.
        contract.doEmit().send().await.unwrap().get_receipt().await.unwrap();
        provider.anvil_mine(Some(48), None).await.unwrap();
        contract.doEmit().send().await.unwrap().get_receipt().await.unwrap();
        provider.anvil_mine(Some(48), None).await.unwrap();
        contract.doEmit().send().await.unwrap().get_receipt().await.unwrap();

        // Use chunk_size=7 to force ~15 chunks, exercising the concurrent dispatch and merge.
        // get_logs_chunked() bypasses the optimistic full-range attempt so the chunking code
        // is always exercised. query_raw() serves as the reference via the optimistic path.
        let event =
            contract.MyEvent_filter().from_block(0u64).to_block(100u64).chunked().chunk_size(7);

        let streamed = event
            .query_raw_stream()
            .await
            .unwrap()
            .collect::<Vec<_>>()
            .await
            .into_iter()
            .collect::<TransportResult<Vec<_>>>()
            .unwrap();

        let decoded = event
            .query_stream()
            .await
            .unwrap()
            .collect::<Vec<_>>()
            .await
            .into_iter()
            .collect::<Result<Vec<_>, Error>>()
            .unwrap();

        let chunked = event.get_logs_chunked().await.unwrap();
        let reference = event.query_raw().await.unwrap();

        assert_eq!(streamed, reference, "streamed results should match full-range query");
        assert_eq!(
            decoded.into_iter().map(|(_, log)| log).collect::<Vec<_>>(),
            reference,
            "decoded stream should preserve raw logs"
        );
        assert_eq!(chunked.len(), 3, "expected exactly 3 events across all chunks");
        assert_eq!(chunked, reference, "chunked result must match full-range query");
    }

    #[tokio::test]
    async fn chunked_query_stream_defaults_to_latest_block() {
        let provider = alloy_provider::ProviderBuilder::new().connect_anvil_with_wallet();
        let contract = MyContract::deploy(&provider).await.unwrap();
        contract.doEmit().send().await.unwrap().get_receipt().await.unwrap();
        let latest = contract.doEmit().send().await.unwrap().get_receipt().await.unwrap();

        let event = contract.MyEvent_filter();
        let expected = event.query_raw().await.unwrap();
        assert_eq!(expected.len(), 1);
        assert_eq!(expected[0].block_number, latest.block_number);

        let stream = event.chunked().query_raw_stream().await.unwrap();
        assert_eq!(stream.try_collect::<Vec<_>>().await.unwrap(), expected);

        let history = contract.MyEvent_filter().from_block(BlockNumberOrTag::Earliest).chunked();
        assert_eq!(history.get_logs_chunked().await.unwrap().len(), 2);
    }

    #[tokio::test]
    async fn chunked_query_fallback_defaults_to_latest_block() {
        let asserter = Asserter::new();
        asserter.push_failure_msg("upstream unavailable");
        asserter.push_success(&10_u64);
        asserter.push_success(&Vec::<Log>::new());
        let provider =
            alloy_provider::ProviderBuilder::new().connect_mocked_client(asserter.clone());
        let event: Event<_, MyContract::MyEvent, _> = Event::new(&provider, Filter::new());

        event.chunked().query_raw().await.unwrap();

        let requests = asserter.take_requests();
        assert_eq!(requests.len(), 3);
        assert_eq!(requests[0].method(), "eth_getLogs");
        assert_eq!(requests[1].method(), "eth_blockNumber");
        assert_eq!(requests[2].method(), "eth_getLogs");
        let (filter,): (Filter,) =
            serde_json::from_str(requests[2].params().unwrap().get()).unwrap();
        assert_eq!(filter.block_option, Filter::new().from_block(10).to_block(10).block_option);
    }

    #[tokio::test]
    async fn chunked_query_rejects_reversed_range() {
        let asserter = Asserter::new();
        asserter.push_failure_msg("upstream unavailable");
        let provider =
            alloy_provider::ProviderBuilder::new().connect_mocked_client(asserter.clone());
        let event: Event<_, MyContract::MyEvent, _> = Event::new(&provider, Filter::new());
        let chunked = event.from_block(10u64).to_block(5u64).chunked();

        let err = chunked.query_raw().await.unwrap_err();
        assert!(err.is_local_usage_error(), "expected a local usage error, got: {err}");
        assert!(asserter.read_q().is_empty(), "expected the initial request to reach the RPC");
    }

    #[tokio::test]
    async fn chunked_query_stream_resolves_identical_block_tags_once() {
        let asserter = Asserter::new();
        asserter.push_success(&10_u64);
        let log = Log { block_number: Some(10), ..Default::default() };
        asserter.push_success(&[&log]);
        let provider =
            alloy_provider::ProviderBuilder::new().connect_mocked_client(asserter.clone());
        let event: Event<_, MyContract::MyEvent, _> = Event::new(&provider, Filter::new());
        let chunked =
            event.from_block(BlockNumberOrTag::Latest).to_block(BlockNumberOrTag::Latest).chunked();

        let logs = chunked.query_raw_stream().await.unwrap().try_collect::<Vec<_>>().await.unwrap();
        assert_eq!(logs, [log]);

        let requests = asserter.take_requests();
        assert_eq!(requests.len(), 2);
        assert_eq!(requests[0].method(), "eth_blockNumber");
        assert_eq!(requests[1].method(), "eth_getLogs");
        let (filter,): (Filter,) =
            serde_json::from_str(requests[1].params().unwrap().get()).unwrap();
        assert_eq!(filter.block_option, Filter::new().from_block(10).to_block(10).block_option);
    }

    #[tokio::test]
    async fn chunked_query_stream_rejects_reversed_range() {
        let asserter = Asserter::new();
        asserter.push_success(&5_u64);
        let provider = alloy_provider::ProviderBuilder::new().connect_mocked_client(asserter);
        let event: Event<_, MyContract::MyEvent, _> = Event::new(&provider, Filter::new());
        let chunked = event.from_block(10u64).to_block(BlockNumberOrTag::Latest).chunked();

        let Err(err) = chunked.query_raw_stream().await else {
            panic!("expected an error for a reversed block range");
        };
        assert!(err.is_local_usage_error(), "expected a local usage error, got: {err}");
    }

    /// Verifies that a chunked query stops sending requests once a chunk's fallback fails
    #[tokio::test]
    async fn chunked_query_stops_querying_after_first_error() {
        let asserter = Asserter::new();
        let provider =
            alloy_provider::ProviderBuilder::new().connect_mocked_client(asserter.clone());

        let queued = 250;
        for _ in 0..queued {
            asserter.push_failure_msg("rate limit exceeded");
        }

        let event: Event<_, MyContract::MyEvent, _> = Event::new(&provider, Filter::new());
        let chunked =
            event.from_block(0u64).to_block(999u64).chunked().chunk_size(10).concurrent(5);

        let err = chunked.get_logs_chunked().await.unwrap_err();
        assert!(err.is_error_resp(), "expected the queued RPC error, got: {err}");

        let requests = queued - asserter.read_q().len();
        // A failing chunk costs two requests: the chunk query, then the first block of its fallback
        assert_eq!(requests, 2, "only the first failing chunk should've been queried");
    }

    /// Verifies that `safe` and `finalized` fail with `NullResp` when the node has no such block
    #[tokio::test]
    async fn resolve_block_tag_errors_when_finality_block_is_unavailable() {
        for tag in [BlockNumberOrTag::Safe, BlockNumberOrTag::Finalized] {
            let asserter = Asserter::new();
            let provider =
                alloy_provider::ProviderBuilder::new().connect_mocked_client(asserter.clone());

            // The requested finality block is not available
            asserter.push_success(&Option::<Header>::None);

            let err = resolve_block_tag(&provider, tag).await.unwrap_err();

            assert!(err.is_null_resp(), "{tag}: expected NullResp, got: {err}");
        }
    }

    /// Verifies that `pending` is resolved with `eth_blockNumber` rather than by fetching the
    /// pending header, which nodes variously report as `latest + 1` or as null
    #[tokio::test]
    async fn resolve_block_tag_pins_pending_to_latest() {
        let asserter = Asserter::new();
        let provider =
            alloy_provider::ProviderBuilder::new().connect_mocked_client(asserter.clone());

        // The only queued response is an `eth_blockNumber` result, so a header fetch would fail
        asserter.push_success(&7_u64);

        let resolved = resolve_block_tag(&provider, BlockNumberOrTag::Pending).await.unwrap();

        assert_eq!(resolved, 7);
    }

    /// Verifies that a chunked query resolves `finalized`, `safe`, and `latest` separately
    #[tokio::test]
    async fn chunked_query_resolves_block_tags() {
        let anvil = alloy_node_bindings::Anvil::new().spawn();

        let pk: PrivateKeySigner =
            "0xac0974bec39a17e36ba4a6b4d238ff944bacb478cbed5efcae784d7bf4f2ff80".parse().unwrap();
        let provider = alloy_provider::ProviderBuilder::new()
            .wallet(EthereumWallet::from(pk))
            .connect_http(anvil.endpoint_url());

        let contract = MyContract::deploy(&provider).await.unwrap();

        // Emit three events far enough apart for finalized, safe, and latest queries
        let mut emitted = Vec::new();
        for i in 0..3 {
            if i > 0 {
                provider.anvil_mine(Some(40), None).await.unwrap();
            }
            let receipt = contract.doEmit().send().await.unwrap().get_receipt().await.unwrap();
            emitted.push(receipt.block_number.unwrap());
        }

        let mut cutoffs = Vec::new();
        for tag in [BlockNumberOrTag::Finalized, BlockNumberOrTag::Safe, BlockNumberOrTag::Latest] {
            let tag_block_number =
                provider.get_block_by_number(tag).await.unwrap().unwrap().header.number;
            let expected = emitted
                .iter()
                .copied()
                .filter(|block| *block <= tag_block_number)
                .collect::<Vec<_>>();

            // Anvil answers the full range in one call, so call get_logs_chunked() directly
            // to make sure the tag is resolved by the chunking path
            let logs = contract
                .MyEvent_filter()
                .from_block(0u64)
                .to_block(tag)
                .chunked()
                .chunk_size(10)
                .get_logs_chunked()
                .await
                .unwrap();

            let actual = logs.iter().map(|log| log.block_number.unwrap()).collect::<Vec<_>>();
            assert_eq!(
                actual, expected,
                "{tag} (block {tag_block_number}) cut the range at the wrong block"
            );
            cutoffs.push(actual.len());
        }

        // Guards the setup above: if the three tags resolved to the same block the assertions
        // would pass without ever exercising the per-tag resolution
        assert_eq!(cutoffs, [1, 2, 3], "tags did not land on distinct blocks");
    }
}
