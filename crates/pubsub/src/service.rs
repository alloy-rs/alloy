use crate::{
    handle::ConnectionHandle,
    ix::PubSubInstruction,
    managers::{InFlight, RequestManager, SubResponse, SubscriptionManager},
    PubSubConnect, PubSubFrontend, RawSubscription,
};
use alloy_json_rpc::{PubSubItem, Request, Response, ResponsePayload, RpcError, SubId};
use alloy_primitives::B256;
use alloy_transport::{
    utils::{to_json_raw_value, Spawnable},
    SharedTransportError, TransportError, TransportErrorKind, TransportResult,
};
use serde_json::value::RawValue;
use std::time::Duration;
use tokio::sync::{mpsc, oneshot};

#[cfg(all(target_family = "wasm", target_os = "unknown"))]
use alloy_transport::time::sleep;

#[cfg(not(all(target_family = "wasm", target_os = "unknown")))]
use tokio::time::sleep;

const MAX_RECONNECT_RETRY_INTERVAL: Duration = Duration::from_secs(30);

/// The service contains the backend handle, a subscription manager, and the
/// configuration details required to reconnect.
#[derive(Debug)]
pub(crate) struct PubSubService<T> {
    /// The backend handle.
    pub(crate) handle: ConnectionHandle,

    /// The configuration details required to reconnect.
    pub(crate) connector: T,

    /// The inbound requests.
    pub(crate) reqs: mpsc::UnboundedReceiver<PubSubInstruction>,

    /// The subscription manager.
    pub(crate) subs: SubscriptionManager,

    /// The request manager.
    pub(crate) in_flights: RequestManager,
}

impl<T: PubSubConnect> PubSubService<T> {
    /// Create a new service from a connector.
    pub(crate) async fn connect(connector: T) -> TransportResult<PubSubFrontend> {
        let handle = connector.connect().await?;

        let (tx, reqs) = mpsc::unbounded_channel();
        let this = Self {
            handle,
            connector,
            reqs,
            subs: SubscriptionManager::default(),
            in_flights: Default::default(),
        };
        this.spawn();
        Ok(PubSubFrontend::new(tx))
    }

    /// Reconnect the backend, re-issue pending requests, and re-start active
    /// subscriptions.
    async fn reconnect(&mut self) -> TransportResult<()> {
        debug!("Reconnecting pubsub service backend");

        let handle = self.connector.try_reconnect().await?;

        debug!("Draining old backend to_handle");

        // Drain the old backend while it is still the current one, so that an unsubscribe for a
        // server ID it issued does not reach the new backend.
        self.drain_backend()?;

        std::mem::replace(&mut self.handle, handle).shutdown();

        // Re-issue pending requests.
        self.in_flights.remove_cancelled(|local_id| self.subs.contains(local_id));
        debug!(count = self.in_flights.len(), "Reissuing pending requests");
        // Requests that exceeded their reissue limit are dropped instead.
        let to_socket = &self.handle.to_socket;
        self.in_flights.reissue_or_drain(|msg| {
            to_socket.send(msg).map(drop).map_err(|_| TransportErrorKind::backend_gone())
        })?;

        // Re-subscribe to all active subscriptions
        debug!(count = self.subs.len(), "Re-starting active subscriptions");

        // Drop all server IDs. We'll re-insert them as we get responses.
        self.subs.drop_server_ids();

        // Dispatch all subscription requests.
        for (_, sub) in self.subs.iter() {
            let req = sub.request().to_owned();
            let (in_flight, _) = InFlight::new(req.clone(), sub.tx.receiver_count());
            self.in_flights.insert(in_flight);

            let msg = req.into_serialized();
            self.dispatch_request(msg)?;
        }

        Ok(())
    }

    /// Handle the items that the current backend already sent.
    fn drain_backend(&mut self) -> TransportResult<()> {
        while let Ok(item) = self.handle.from_socket.try_recv() {
            self.handle_item(item)?;
        }
        Ok(())
    }

    /// Dispatch a request to the socket.
    fn dispatch_request(&self, brv: Box<RawValue>) -> TransportResult<()> {
        self.handle.to_socket.send(brv).map(drop).map_err(|_| TransportErrorKind::backend_gone())
    }

    /// Service a request.
    fn service_request(&mut self, in_flight: InFlight) -> TransportResult<()> {
        // A caller may have stopped waiting while reconnect blocked this queue.
        if !in_flight.is_subscription() && in_flight.tx.is_closed() {
            return Ok(());
        }
        let brv = in_flight.request().serialized().to_owned();
        // Retain the waiter before dispatch: a backend failure must either replay the request
        // after reconnecting or deliver the terminal connection error to its caller.
        self.in_flights.insert(in_flight);
        self.dispatch_request(brv)?;

        Ok(())
    }

    /// Service a GetSub instruction.
    ///
    /// If the subscription exists, the waiter is sent `Some` broadcast receiver. If
    /// the subscription does not exist, the waiter is sent `None`.
    fn service_get_sub(&self, local_id: B256, tx: oneshot::Sender<Option<RawSubscription>>) {
        let _ = tx.send(self.subs.get_subscription(local_id));
    }

    /// Service an unsubscribe instruction.
    fn service_unsubscribe(&mut self, local_id: B256) -> TransportResult<()> {
        // Other holders of the same subscription still use it.
        if !self.subs.release(local_id) {
            return Ok(());
        }
        let server_id = self.subs.server_id_for(&local_id).cloned();
        // Remove it even if the backend is gone, or the next reconnect re-creates it.
        self.subs.remove_sub(local_id);
        if let Some(server_id) = server_id {
            return self.dispatch_unsubscribe(&server_id);
        }
        Ok(())
    }

    /// Ask the server to cancel its subscription `server_id`.
    fn dispatch_unsubscribe(&mut self, server_id: &SubId) -> TransportResult<()> {
        // The request is not tracked in `in_flights`, so the reply is dropped on arrival.
        let id = self.in_flights.next_service_id();
        let req = Request::new("eth_unsubscribe", id, [server_id]);
        let brv = req.serialize().expect("no ser error").take_request();

        self.dispatch_request(brv)
    }

    /// Service an instruction
    fn service_ix(&mut self, ix: PubSubInstruction) -> TransportResult<()> {
        trace!(?ix, "servicing instruction");
        match ix {
            PubSubInstruction::Request(in_flight) => self.service_request(in_flight),
            PubSubInstruction::GetSub(alias, tx) => {
                self.service_get_sub(alias, tx);
                Ok(())
            }
            PubSubInstruction::Unsubscribe(alias) => self.service_unsubscribe(alias),
        }
    }

    /// Handle an item from the backend.
    fn handle_item(&mut self, item: PubSubItem) -> TransportResult<()> {
        match item {
            PubSubItem::Response(resp) => match self.in_flights.handle_response(resp) {
                Some(SubResponse::Created(server_id, in_flight)) => {
                    self.handle_sub_response(in_flight, server_id)
                }
                Some(SubResponse::Failed { id, local_id, error }) => {
                    // Only the failed resubscription itself leaves a subscription with nothing
                    // upstream, so its stream would neither yield nor end. Close it, so that its
                    // consumers can resubscribe. A subscription that got a server ID from another
                    // subscribe stays open.
                    if self.subs.server_id_for(&local_id).is_none()
                        && self.subs.request_id_for(&local_id) == Some(&id)
                    {
                        warn!(
                            %local_id,
                            ?error,
                            "Closing subscription after failed resubscription"
                        );
                        self.subs.close_sub(local_id);
                    }
                    Ok(())
                }
                None => Ok(()),
            },
            PubSubItem::Notification(notification) => {
                self.subs.notify(notification);
                Ok(())
            }
        }
    }

    /// Rewrite the subscription id and insert into the subscriptions manager
    fn handle_sub_response(
        &mut self,
        in_flight: InFlight,
        server_id: SubId,
    ) -> TransportResult<()> {
        let request = in_flight.request;
        let id = request.id().clone();
        let local_id = request.params_hash();

        // Nobody waits for the response and the subscription is gone, e.g. it was unsubscribed
        // while being re-issued after a reconnect. Don't re-create it without a consumer, and
        // cancel it on the server, which otherwise keeps sending its notifications. A server
        // that merges subscriptions can repeat a server ID that another subscription routes:
        // that one is live, so it is not cancelled.
        if in_flight.tx.is_closed() && !self.subs.contains(&local_id) {
            if self.subs.local_id_for(&server_id).is_none() {
                // A failed dispatch means that the backend is gone, and the subscription with it.
                let _ = self.dispatch_unsubscribe(&server_id);
            }
            return Ok(());
        }

        // A request with the params of an active subscription takes over its routing. Cancel
        // the server ID that it replaces, as its notifications are no longer routed.
        if let Some(replaced) =
            self.subs.server_id_for(&local_id).filter(|id| **id != server_id).cloned()
        {
            let _ = self.dispatch_unsubscribe(&replaced);
        }
        self.subs.upsert(request, server_id, in_flight.channel_size);

        // Serialized B256 is always a valid serialized U256 too.
        let ser_alias = to_json_raw_value(&local_id)?;

        // We send back a success response with the new subscription ID. Only a delivered
        // response counts as a holder; re-subscriptions after a reconnect have no waiter.
        if in_flight
            .tx
            .send(Ok(Response { id, payload: ResponsePayload::Success(ser_alias) }))
            .is_ok()
        {
            self.subs.acquire(local_id);
        }

        Ok(())
    }

    /// Attempt to reconnect with retries.
    ///
    /// Aborts immediately when a reconnect attempt returns a
    /// [`TransportErrorKind::NonRetryable`] error so deterministic backend
    /// failures (auth/protocol violations, malformed handshake, etc.) do not
    /// burn the full retry budget. Also stops once every frontend is dropped, as
    /// nobody can use the new connection.
    ///
    /// Backends that connect but keep dying without answering a request are
    /// bounded by `max_retries` too, and back off from the second one on.
    async fn reconnect_with_retries(&mut self) -> TransportResult<()> {
        let mut retry_count = 0;
        let max_retries = self.handle.max_retries;
        let interval = self.handle.retry_interval;

        // Its last answers may still be buffered.
        self.drain_backend()?;
        let unhealthy = self.in_flights.count_backend_death();
        if unhealthy > max_retries {
            return Err(TransportErrorKind::custom_str(&format!(
                "{unhealthy} consecutive backend connections closed without answering a request"
            )));
        }
        if unhealthy > 1 {
            sleep(reconnect_retry_interval(interval, unhealthy - 1)).await;
        }

        loop {
            if self.reqs.is_closed() {
                break Err(TransportErrorKind::backend_gone());
            }
            match self.reconnect().await {
                Ok(()) => break Ok(()),
                Err(e) => {
                    if matches!(&e, RpcError::Transport(k) if k.is_non_retryable()) {
                        error!("Reconnect aborted (non-retryable), shutting down: {e}");
                        break Err(e);
                    }
                    retry_count += 1;
                    if retry_count >= max_retries {
                        error!("Reconnect failed after {max_retries} attempts, shutting down: {e}");
                        break Err(e);
                    }
                    let retry_interval = reconnect_retry_interval(interval, retry_count);
                    warn!(
                        "Reconnection attempt {retry_count}/{max_retries} failed: {e}. \
                         Retrying in {retry_interval:?}...",
                    );
                    sleep(retry_interval).await;
                }
            }
        }
    }

    /// Handle the loss of the backend, given the error it reported, if any.
    ///
    /// Non-retryable errors are returned, otherwise the backend is reconnected with retries.
    async fn handle_backend_error(&mut self, err: Option<TransportError>) -> TransportResult<()> {
        if let Some(err) = err {
            if matches!(&err, RpcError::Transport(k) if k.is_non_retryable()) {
                error!(%err, "Pubsub service backend reported a non-retryable error, shutting down.");
                return Err(err);
            }
            error!(%err, "Pubsub service backend error.");
        }
        self.reconnect_with_retries().await
    }

    /// Spawn the service.
    pub(crate) fn spawn(mut self) {
        let fut = async move {
            let result: TransportResult<()> = loop {
                // We bias the loop so that we always handle new messages before
                // reconnecting, and always reconnect before dispatching new
                // requests.
                tokio::select! {
                    biased;

                    item_opt = self.handle.from_socket.recv() => {
                        if let Some(item) = item_opt {
                            if let Err(e) = self.handle_item(item) {
                                break Err(e)
                            }
                        } else {
                            // The backend dropped its `to_frontend` sender.
                            // It may have also signaled a typed error via the
                            // `error` oneshot; drain it before reconnecting
                            // so a non-retryable error short-circuits the loop.
                            let err = self.handle.error.try_recv().ok();
                            if let Err(e) = self.handle_backend_error(err).await {
                                break Err(e)
                            }
                        }
                    }

                    res = &mut self.handle.error => {
                        // The backend signaled a terminal error. The carried
                        // `TransportError` indicates whether it is recoverable.
                        // If the sender was dropped without a value, fall back
                        // to a generic backend-gone error.
                        let err = res.unwrap_or_else(|_| TransportErrorKind::backend_gone());
                        if let Err(e) = self.handle_backend_error(Some(err)).await {
                            break Err(e)
                        }
                    }

                    req_opt = self.reqs.recv() => {
                        if let Some(req) = req_opt {
                            if let Err(err) = self.service_ix(req) {
                                if err
                                    .as_transport_err()
                                    .is_some_and(TransportErrorKind::is_backend_gone)
                                {
                                    if let Err(e) = self.reconnect_with_retries().await {
                                        break Err(e)
                                    }
                                } else {
                                    break Err(err)
                                }
                            }
                        } else {
                            info!("Pubsub service request channel closed. Shutting down.");
                           break Ok(())
                        }
                    }
                }
            };

            if let Err(err) = result {
                if self.reqs.is_closed() {
                    debug!(
                        "Pubsub service request channel closed while reconnecting. Shutting down."
                    );
                    return;
                }
                error!(%err, "pubsub service reconnection error");
                self.fail_pending_requests(err).await;
            }
        };
        fut.spawn_task();
    }

    /// Resolve outstanding requests with the terminal error that stopped the service.
    async fn fail_pending_requests(&mut self, error: TransportError) {
        let error = SharedTransportError::new(error);
        for request in self.in_flights.drain() {
            let _ = request.tx.send(Err(error.to_error()));
        }
        // Requests queued while reconnecting have not entered `in_flights` yet.
        self.reqs.close();
        while let Some(instruction) = self.reqs.recv().await {
            if let PubSubInstruction::Request(request) = instruction {
                let _ = request.tx.send(Err(error.to_error()));
            }
        }
    }
}

/// Returns the capped exponential backoff interval for a reconnect retry.
///
/// The configured retry interval is used as the base delay. Retry counts are 1-based, so the first
/// failed attempt waits for the base interval, the second waits for twice the base interval, and so
/// on. The delay is capped at [`MAX_RECONNECT_RETRY_INTERVAL`], unless the configured base interval
/// is already higher, in which case the configured base interval is preserved.
fn reconnect_retry_interval(base_interval: Duration, retry_count: u32) -> Duration {
    let backoff_multiplier = 1u32.checked_shl(retry_count.saturating_sub(1)).unwrap_or(u32::MAX);
    let max_interval = base_interval.max(MAX_RECONNECT_RETRY_INTERVAL);

    base_interval.saturating_mul(backoff_multiplier).min(max_interval)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ConnectionInterface;
    use alloy_json_rpc::{Id, Request};
    use std::{
        sync::{
            atomic::{AtomicUsize, Ordering},
            Arc, Mutex,
        },
        time::Duration,
    };
    use tokio::time::timeout;

    #[derive(Clone, Debug, Default)]
    struct MockConnect(Arc<Mutex<Option<ConnectionHandle>>>);

    impl PubSubConnect for MockConnect {
        fn is_local(&self) -> bool {
            true
        }

        async fn connect(&self) -> TransportResult<ConnectionHandle> {
            Err(TransportErrorKind::custom_str("connect is not used in this test"))
        }

        async fn try_reconnect(&self) -> TransportResult<ConnectionHandle> {
            self.0
                .lock()
                .expect("poisoned mutex")
                .take()
                .ok_or_else(|| TransportErrorKind::custom_str("missing mock connection handle"))
        }
    }

    /// Mock connector that counts every `try_reconnect` invocation and
    /// optionally returns a queued [`ConnectionHandle`].
    #[derive(Clone, Debug, Default)]
    struct CountingConnect {
        handle: Arc<Mutex<Option<ConnectionHandle>>>,
        calls: Arc<AtomicUsize>,
    }

    impl CountingConnect {
        fn with_handle(handle: ConnectionHandle) -> Self {
            Self {
                handle: Arc::new(Mutex::new(Some(handle))),
                calls: Arc::new(AtomicUsize::new(0)),
            }
        }
    }

    impl PubSubConnect for CountingConnect {
        fn is_local(&self) -> bool {
            true
        }

        async fn connect(&self) -> TransportResult<ConnectionHandle> {
            Err(TransportErrorKind::custom_str("connect is not used in this test"))
        }

        async fn try_reconnect(&self) -> TransportResult<ConnectionHandle> {
            self.calls.fetch_add(1, Ordering::SeqCst);
            self.handle
                .lock()
                .expect("poisoned mutex")
                .take()
                .ok_or_else(|| TransportErrorKind::custom_str("no more handles"))
        }
    }

    /// Returns a non-retryable error and counts `try_reconnect` calls.
    #[derive(Clone, Debug, Default)]
    struct NonRetryableConnect(Arc<AtomicUsize>);

    impl PubSubConnect for NonRetryableConnect {
        fn is_local(&self) -> bool {
            true
        }

        async fn connect(&self) -> TransportResult<ConnectionHandle> {
            Err(TransportErrorKind::non_retryable_str("non-retryable test failure"))
        }

        async fn try_reconnect(&self) -> TransportResult<ConnectionHandle> {
            self.0.fetch_add(1, Ordering::SeqCst);
            Err(TransportErrorKind::non_retryable_str("non-retryable test failure"))
        }
    }

    #[test]
    fn reconnect_retry_interval_uses_capped_exponential_backoff() {
        let base = Duration::from_secs(1);

        assert_eq!(reconnect_retry_interval(base, 1), Duration::from_secs(1));
        assert_eq!(reconnect_retry_interval(base, 2), Duration::from_secs(2));
        assert_eq!(reconnect_retry_interval(base, 3), Duration::from_secs(4));
        assert_eq!(reconnect_retry_interval(base, 6), Duration::from_secs(30));
    }

    #[test]
    fn reconnect_retry_interval_uses_configured_base_interval() {
        let base = Duration::from_millis(1);

        assert_eq!(reconnect_retry_interval(base, 1), Duration::from_millis(1));
        assert_eq!(reconnect_retry_interval(base, 2), Duration::from_millis(2));
    }

    #[test]
    fn reconnect_retry_interval_does_not_shorten_base_above_cap() {
        let base = Duration::from_secs(60);

        assert_eq!(reconnect_retry_interval(base, 1), Duration::from_secs(60));
        assert_eq!(reconnect_retry_interval(base, 2), Duration::from_secs(60));
    }

    #[tokio::test]
    async fn reconnect_does_not_replay_dropped_request_futures() {
        let (handle, mut interface) = ConnectionHandle::new();
        let (replacement, mut replacement_interface) = ConnectionHandle::new();
        let (tx, reqs) = mpsc::unbounded_channel();
        let frontend = PubSubFrontend::new(tx);
        let mut service = PubSubService {
            handle,
            connector: MockConnect(Arc::new(Mutex::new(Some(replacement)))),
            reqs,
            subs: SubscriptionManager::default(),
            in_flights: RequestManager::default(),
        };

        let cancelled = Request::new("eth_blockNumber", Id::Number(1), ()).serialize().unwrap();
        let mut cancelled = Box::pin(frontend.send(cancelled));
        assert!(futures::poll!(&mut cancelled).is_pending());
        let instruction = service.reqs.try_recv().unwrap();
        service.service_ix(instruction).unwrap();
        interface.from_frontend.try_recv().unwrap();

        let live = Request::new("eth_chainId", Id::Number(2), ()).serialize().unwrap();
        let expected = live.serialized().get().to_owned();
        let mut live = Box::pin(frontend.send(live));
        assert!(futures::poll!(&mut live).is_pending());
        let instruction = service.reqs.try_recv().unwrap();
        service.service_ix(instruction).unwrap();
        assert_eq!(interface.from_frontend.try_recv().unwrap().get(), expected);

        drop(cancelled);
        service.reconnect().await.unwrap();

        assert_eq!(replacement_interface.from_frontend.try_recv().unwrap().get(), expected);
        assert!(matches!(
            replacement_interface.from_frontend.try_recv(),
            Err(mpsc::error::TryRecvError::Empty)
        ));
        assert_eq!(service.in_flights.len(), 1);

        service
            .handle_item(
                serde_json::from_str(r#"{"jsonrpc":"2.0","id":2,"result":"0x1"}"#).unwrap(),
            )
            .unwrap();
        let response = live.await.unwrap();
        assert_eq!(response.id, Id::Number(2));
        assert_eq!(response.payload.as_success().unwrap().get(), r#""0x1""#);
        assert_eq!(service.in_flights.len(), 0);
    }

    #[tokio::test]
    async fn cancelled_queued_request_is_not_dispatched_after_reconnect() {
        let (handle, _interface) = ConnectionHandle::new();
        let (replacement, mut replacement_interface) = ConnectionHandle::new();
        let (tx, reqs) = mpsc::unbounded_channel();
        let frontend = PubSubFrontend::new(tx);
        let mut service = PubSubService {
            handle,
            connector: MockConnect(Arc::new(Mutex::new(Some(replacement)))),
            reqs,
            subs: SubscriptionManager::default(),
            in_flights: RequestManager::default(),
        };
        let request = Request::new("eth_blockNumber", Id::Number(1), ()).serialize().unwrap();
        let mut request = Box::pin(frontend.send(request));
        assert!(futures::poll!(&mut request).is_pending());
        // While reconnecting, the service leaves new instructions in its queue.
        // The caller can stop waiting before the service resumes that queue.
        drop(request);
        service.reconnect().await.unwrap();
        let instruction = service.reqs.try_recv().unwrap();
        service.service_ix(instruction).unwrap();
        assert!(matches!(
            replacement_interface.from_frontend.try_recv(),
            Err(mpsc::error::TryRecvError::Empty)
        ));
        assert_eq!(service.in_flights.len(), 0);
    }

    #[tokio::test]
    async fn reconnect_preserves_pending_subscription_without_response_receiver() {
        let (handle, _interface) = ConnectionHandle::new();
        let (replacement, mut replacement_interface) = ConnectionHandle::new();
        let (_tx, reqs) = mpsc::unbounded_channel();
        let mut service = PubSubService {
            handle,
            connector: MockConnect(Arc::new(Mutex::new(Some(replacement)))),
            reqs,
            subs: SubscriptionManager::default(),
            in_flights: RequestManager::default(),
        };
        let request =
            Request::new("eth_subscribe", Id::Number(3), ["newHeads"]).serialize().unwrap();
        let expected = request.serialized().get().to_owned();
        // A pending caller subscription keeps its wire ID until it is acknowledged.
        let (pending, response) = InFlight::new(request.clone(), 16);
        drop(response);
        service.in_flights.insert(pending);

        service.reconnect().await.unwrap();

        assert_eq!(replacement_interface.from_frontend.try_recv().unwrap().get(), expected);
        assert!(matches!(
            replacement_interface.from_frontend.try_recv(),
            Err(mpsc::error::TryRecvError::Empty)
        ));
        assert_eq!(service.in_flights.len(), 1);

        // The backend acknowledges the subscription, then it is replaced before the service
        // reads the acknowledgement. Nobody waits for the subscription, so the service cancels
        // it on the backend that issued the server ID, not on the next one.
        let (next, mut next_interface) = ConnectionHandle::new();
        *service.connector.0.lock().unwrap() = Some(next);
        let ack = r#"{"jsonrpc":"2.0","id":3,"result":"0x1"}"#;
        replacement_interface.send_to_frontend(serde_json::from_str(ack).unwrap()).unwrap();

        service.reconnect().await.unwrap();

        let unsub = replacement_interface.from_frontend.try_recv().unwrap();
        assert!(unsub.get().contains(r#""method":"eth_unsubscribe","params":["0x1"]"#));
        assert!(matches!(
            next_interface.from_frontend.try_recv(),
            Err(mpsc::error::TryRecvError::Empty)
        ));
        assert_eq!(service.in_flights.len(), 0);
        assert_eq!(service.subs.len(), 0);

        // A backend that is gone takes its subscriptions with it, so a failed cancel is not an
        // error, neither for an abandoned response nor for a replaced server ID.
        drop(next_interface);
        let (pending, response) = InFlight::new(request.clone(), 16);
        drop(response);
        service.in_flights.insert(pending);
        service.handle_item(serde_json::from_str(ack).unwrap()).unwrap();
        assert_eq!(service.subs.len(), 0);

        let (live, _response) = InFlight::new(request.clone(), 16);
        service.in_flights.insert(live);
        service.handle_item(serde_json::from_str(ack).unwrap()).unwrap();
        let (live, _response) = InFlight::new(request, 16);
        service.in_flights.insert(live);
        let ack = r#"{"jsonrpc":"2.0","id":3,"result":"0x2"}"#;
        service.handle_item(serde_json::from_str(ack).unwrap()).unwrap();
        assert_eq!(service.subs.len(), 1);
    }

    #[tokio::test]
    async fn reconnects_after_request_dispatch_hits_backend_gone() {
        let (dead_handle, dead_interface) = ConnectionHandle::new();
        let ConnectionInterface { from_frontend, to_frontend, error, shutdown } = dead_interface;
        drop(from_frontend);
        let _keep_dead_backend_alive = (to_frontend, error, shutdown);

        let (reconnected_handle, mut reconnected_interface) = ConnectionHandle::new();
        let connector = MockConnect(Arc::new(Mutex::new(Some(reconnected_handle))));
        let (tx, reqs) = mpsc::unbounded_channel();
        let service = PubSubService {
            handle: dead_handle,
            connector,
            reqs,
            subs: SubscriptionManager::default(),
            in_flights: RequestManager::default(),
        };
        service.spawn();

        let first = Request::new("eth_blockNumber", Id::Number(1), ()).serialize().unwrap();
        let expected_first = first.serialized().get().to_owned();
        let (in_flight, _rx) = InFlight::new(first, 16);
        tx.send(PubSubInstruction::Request(in_flight)).unwrap();

        let replayed = timeout(Duration::from_secs(1), reconnected_interface.recv_from_frontend())
            .await
            .expect("raced request should be replayed after reconnect")
            .expect("new backend should receive the raced request");
        assert_eq!(replayed.get(), expected_first);

        let second = Request::new("eth_chainId", Id::Number(2), ()).serialize().unwrap();
        let expected = second.serialized().get().to_owned();
        let (in_flight, _rx) = InFlight::new(second, 16);
        tx.send(PubSubInstruction::Request(in_flight)).unwrap();

        let dispatched =
            timeout(Duration::from_secs(1), reconnected_interface.recv_from_frontend())
                .await
                .expect("request should be dispatched after reconnect")
                .expect("new backend should receive the request");
        assert_eq!(dispatched.get(), expected);
    }

    #[tokio::test]
    async fn non_retryable_reconnect_error_short_circuits_retry_loop() {
        let (dead_handle, dead_interface) = ConnectionHandle::new();
        let ConnectionInterface { from_frontend, to_frontend, error, shutdown } = dead_interface;
        drop(from_frontend);
        let _keep_dead_backend_alive = (to_frontend, error, shutdown);

        let connector = NonRetryableConnect::default();
        let counter = connector.0.clone();
        let (tx, reqs) = mpsc::unbounded_channel();
        let service = PubSubService {
            handle: dead_handle,
            connector,
            reqs,
            subs: SubscriptionManager::default(),
            in_flights: RequestManager::default(),
        };
        service.spawn();

        let req = Request::new("eth_blockNumber", Id::Number(1), ()).serialize().unwrap();
        let (in_flight, rx) = InFlight::new(req, 16);
        tx.send(PubSubInstruction::Request(in_flight)).unwrap();

        let error = timeout(Duration::from_secs(1), rx)
            .await
            .expect("non-retryable reconnect should resolve promptly")
            .expect("raced request must receive the terminal error")
            .unwrap_err();
        assert!(error.as_transport_err().unwrap().is_non_retryable());
        assert_eq!(error.to_string(), "non-retryable test failure");

        // Exactly one attempt, not `max_retries`.
        assert_eq!(counter.load(Ordering::SeqCst), 1);
    }

    #[tokio::test]
    async fn non_retryable_close_skips_reconnect_loop() {
        // Backend is alive but emits a non-retryable error via the typed
        // `close_with_transport_error` channel. The service must NOT call
        // `try_reconnect` at all.
        let (live_handle, live_interface) = ConnectionHandle::new();

        // Provide a fresh handle that the connector *could* return, so that
        // accidentally triggering `try_reconnect` would succeed and complete
        // the reconnect path. We assert the call count to prove it didn't.
        let (spare_handle, _spare_interface) = ConnectionHandle::new();
        let connector = CountingConnect::with_handle(spare_handle);
        let calls = connector.calls.clone();

        let (_tx, reqs) = mpsc::unbounded_channel();
        let service = PubSubService {
            handle: live_handle,
            connector,
            reqs,
            subs: SubscriptionManager::default(),
            in_flights: RequestManager::default(),
        };
        service.spawn();

        // Backend signals a deterministic, non-retryable failure.
        live_interface.close_with_transport_error(TransportErrorKind::non_retryable_str(
            "deterministic protocol failure",
        ));

        // Give the service a chance to act on the error.
        tokio::time::sleep(Duration::from_millis(50)).await;

        assert_eq!(
            calls.load(Ordering::SeqCst),
            0,
            "non-retryable backend error must not trigger reconnect attempts"
        );
    }

    #[tokio::test]
    async fn terminal_error_reaches_outstanding_requests() {
        let (handle, mut interface) = ConnectionHandle::new();
        let (tx, reqs) = mpsc::unbounded_channel();
        let frontend = PubSubFrontend::new(tx);
        let service = PubSubService {
            handle,
            connector: NonRetryableConnect::default(),
            reqs,
            subs: SubscriptionManager::default(),
            in_flights: RequestManager::default(),
        };
        service.spawn();

        let request = Request::new("eth_blockNumber", Id::Number(1), ()).serialize().unwrap();
        let mut response = Box::pin(frontend.send(request));
        assert!(futures::poll!(&mut response).is_pending());
        timeout(Duration::from_secs(1), interface.recv_from_frontend()).await.unwrap().unwrap();
        interface.close_with_transport_error(TransportErrorKind::non_retryable_str(
            "authentication failed",
        ));

        let error = timeout(Duration::from_secs(1), response).await.unwrap().unwrap_err();
        assert!(error.as_transport_err().unwrap().is_non_retryable());
        assert_eq!(error.to_string(), "authentication failed");
    }

    #[tokio::test]
    async fn shutdown_error_reaches_tracked_and_queued_requests() {
        let (handle, _interface) = ConnectionHandle::new();
        let (tx, reqs) = mpsc::unbounded_channel();
        let mut service = PubSubService {
            handle,
            connector: NonRetryableConnect::default(),
            reqs,
            subs: SubscriptionManager::default(),
            in_flights: RequestManager::default(),
        };
        let request = Request::new("eth_blockNumber", Id::Number(1), ()).serialize().unwrap();
        let (tracked, tracked_response) = InFlight::new(request, 16);
        service.in_flights.insert(tracked);
        let request = Request::new("eth_chainId", Id::Number(2), ()).serialize().unwrap();
        let (queued, queued_response) = InFlight::new(request, 16);
        tx.send(PubSubInstruction::Request(queued)).unwrap();

        service
            .fail_pending_requests(TransportError::ErrorResp(
                alloy_json_rpc::ErrorPayload::invalid_request(),
            ))
            .await;
        for response in [tracked_response, queued_response] {
            let error = response.await.unwrap().unwrap_err();
            assert_eq!(error.as_error_resp().unwrap().code, -32600);
        }
        assert!(tx.is_closed());
        assert_eq!(service.in_flights.len(), 0);
    }

    #[tokio::test]
    async fn default_close_with_error_still_reconnects() {
        // Sanity check: the legacy `close_with_error()` path (which sends
        // `BackendGone`) continues to trigger the reconnect loop.
        let (live_handle, live_interface) = ConnectionHandle::new();

        let (reconnected_handle, mut reconnected_interface) = ConnectionHandle::new();
        let connector = CountingConnect::with_handle(reconnected_handle);
        let calls = connector.calls.clone();

        let (tx, reqs) = mpsc::unbounded_channel();
        let service = PubSubService {
            handle: live_handle,
            connector,
            reqs,
            subs: SubscriptionManager::default(),
            in_flights: RequestManager::default(),
        };
        service.spawn();

        // Trigger the legacy close path.
        live_interface.close_with_error();

        // After reconnect, a freshly dispatched request must reach the new
        // backend.
        let req = Request::new("eth_chainId", Id::Number(1), ()).serialize().unwrap();
        let expected = req.serialized().get().to_owned();
        let (in_flight, _rx) = InFlight::new(req, 16);
        tx.send(PubSubInstruction::Request(in_flight)).unwrap();

        let dispatched =
            timeout(Duration::from_secs(1), reconnected_interface.recv_from_frontend())
                .await
                .expect("request should be dispatched after reconnect")
                .expect("new backend should receive the request");
        assert_eq!(dispatched.get(), expected);

        assert_eq!(
            calls.load(Ordering::SeqCst),
            1,
            "default close_with_error should trigger exactly one reconnect"
        );
    }

    #[tokio::test]
    async fn answers_from_dying_backend_count_before_its_death() {
        let (handle, interface) = ConnectionHandle::new();
        let (replacement, _replacement_interface) = ConnectionHandle::new();
        let (_tx, reqs) = mpsc::unbounded_channel();
        let mut service = PubSubService {
            handle,
            connector: MockConnect(Arc::new(Mutex::new(Some(replacement)))),
            reqs,
            subs: SubscriptionManager::default(),
            in_flights: Default::default(),
        };
        let request = Request::new("eth_blockNumber", Id::Number(1), ()).serialize().unwrap();
        let (in_flight, response) = InFlight::new(request, 16);
        service.in_flights.insert(in_flight);
        let request = Request::new("eth_getLogs", Id::Number(2), ()).serialize().unwrap();
        let (in_flight, _unanswered) = InFlight::new(request, 16);
        service.in_flights.insert(in_flight);

        // The backend answers one request and dies before the service reads the answer.
        let answer = r#"{"jsonrpc":"2.0","id":1,"result":"0x1"}"#;
        interface.send_to_frontend(serde_json::from_str(answer).unwrap()).unwrap();
        drop(interface);
        service.reconnect_with_retries().await.unwrap();

        let response = response.await.unwrap().unwrap();
        assert_eq!(response.payload.as_success().unwrap().get(), r#""0x1""#);
        // That backend was healthy, so only the replacement counts once it dies as well.
        assert_eq!(service.in_flights.count_backend_death(), 1);
    }

    #[tokio::test]
    async fn unsubscribe_keeps_shared_subscription_until_last_holder() {
        let (handle, mut interface) = ConnectionHandle::new();
        let (replacement, mut replacement_interface) = ConnectionHandle::new();
        let (_tx, reqs) = mpsc::unbounded_channel();
        let mut service = PubSubService {
            handle,
            connector: MockConnect(Arc::new(Mutex::new(Some(replacement)))),
            reqs,
            subs: SubscriptionManager::default(),
            in_flights: RequestManager::default(),
        };

        // Two holders subscribe with identical params and share one local id.
        for (id, server_id) in [(1, "0x1"), (2, "0x2")] {
            let request =
                Request::new("eth_subscribe", Id::Number(id), ["newHeads"]).serialize().unwrap();
            let (in_flight, response) = InFlight::new(request, 16);
            service.service_request(in_flight).unwrap();
            interface.from_frontend.try_recv().unwrap();
            let resp = format!(r#"{{"jsonrpc":"2.0","id":{id},"result":"{server_id}"}}"#);
            service.handle_item(serde_json::from_str(&resp).unwrap()).unwrap();
            response.await.unwrap().unwrap();
        }
        let local_id = *service.subs.iter().next().unwrap().0;
        let mut sub = service.subs.get_subscription(local_id).unwrap();

        // Re-subscribing after a reconnect does not add a holder.
        service.reconnect().await.unwrap();
        replacement_interface.from_frontend.try_recv().unwrap();
        let resp = r#"{"jsonrpc":"2.0","id":1,"result":"0x3"}"#;
        service.handle_item(serde_json::from_str(resp).unwrap()).unwrap();

        // The first release leaves the subscription open for the other holder.
        service.service_unsubscribe(local_id).unwrap();
        assert!(replacement_interface.from_frontend.try_recv().is_err());
        let notification = r#"{"jsonrpc":"2.0","method":"eth_subscription","params":{"subscription":"0x3","result":"0x5"}}"#;
        service.handle_item(serde_json::from_str(notification).unwrap()).unwrap();
        assert_eq!(sub.recv().await.unwrap().get(), r#""0x5""#);

        // The last release unsubscribes on the server and closes the channel.
        service.service_unsubscribe(local_id).unwrap();
        let unsub = replacement_interface.from_frontend.try_recv().unwrap();
        assert!(unsub.get().contains(r#""method":"eth_unsubscribe","params":["0x3"]"#));
        assert!(sub.recv().await.is_err());
        assert!(!service.subs.contains(&local_id));
    }

    #[tokio::test]
    async fn last_release_resets_holders() {
        let (handle, mut interface) = ConnectionHandle::new();
        let (_tx, reqs) = mpsc::unbounded_channel();
        let mut service = PubSubService {
            handle,
            connector: MockConnect::default(),
            reqs,
            subs: SubscriptionManager::default(),
            in_flights: RequestManager::default(),
        };

        // Subscribing again after a full teardown starts from a single holder.
        for (id, server_id) in [(1, "0x1"), (2, "0x2")] {
            let request =
                Request::new("eth_subscribe", Id::Number(id), ["newHeads"]).serialize().unwrap();
            let (in_flight, response) = InFlight::new(request, 16);
            service.service_request(in_flight).unwrap();
            interface.from_frontend.try_recv().unwrap();
            let resp = format!(r#"{{"jsonrpc":"2.0","id":{id},"result":"{server_id}"}}"#);
            service.handle_item(serde_json::from_str(&resp).unwrap()).unwrap();
            response.await.unwrap().unwrap();
            let local_id = *service.subs.iter().next().unwrap().0;

            service.service_unsubscribe(local_id).unwrap();
            let unsub = interface.from_frontend.try_recv().unwrap();
            assert!(unsub.get().contains(&format!(r#""params":["{server_id}"]"#)));
        }
    }

    /// Mock connector: every reconnect succeeds with a fresh backend, whose
    /// interface is handed to the test.
    #[derive(Clone, Debug)]
    struct ReconnectToNewBackend(mpsc::UnboundedSender<ConnectionInterface>);

    impl PubSubConnect for ReconnectToNewBackend {
        fn is_local(&self) -> bool {
            true
        }

        async fn connect(&self) -> TransportResult<ConnectionHandle> {
            Err(TransportErrorKind::custom_str("connect is not used in this test"))
        }

        async fn try_reconnect(&self) -> TransportResult<ConnectionHandle> {
            let (handle, interface) = ConnectionHandle::new();
            self.0.send(interface).expect("test should still be running");
            Ok(handle.with_retry_interval(Duration::ZERO))
        }
    }

    #[tokio::test]
    async fn poisoned_request_is_drained_after_repeated_reconnects() {
        let (interfaces_tx, mut interfaces) = mpsc::unbounded_channel();
        let (handle, interface) = ConnectionHandle::new();
        interfaces_tx.send(interface).unwrap();

        let (tx, reqs) = mpsc::unbounded_channel();
        let service = PubSubService {
            handle,
            connector: ReconnectToNewBackend(interfaces_tx),
            reqs,
            subs: SubscriptionManager::default(),
            in_flights: RequestManager::default(),
        };
        service.spawn();

        let req = Request::new("eth_getLogs", Id::Number(1), ()).serialize().unwrap();
        let expected = req.serialized().get().to_owned();
        let (in_flight, rx) = InFlight::new(req, 16);
        tx.send(PubSubInstruction::Request(in_flight)).unwrap();

        // The initial send plus 3 re-issues each reach a backend, which then dies.
        for _ in 0..4 {
            let mut interface = timeout(Duration::from_secs(1), interfaces.recv())
                .await
                .expect("service should reconnect")
                .expect("connector is alive");
            let dispatched = timeout(Duration::from_secs(1), interface.recv_from_frontend())
                .await
                .expect("request should be dispatched")
                .expect("backend should receive the request");
            assert_eq!(dispatched.get(), expected);
            interface.close_with_error();
        }

        let err = timeout(Duration::from_secs(1), rx)
            .await
            .expect("request should resolve within timeout")
            .expect("oneshot should receive a value, not be dropped")
            .expect_err("drained request should receive an error");
        assert!(err.as_transport_err().is_some_and(TransportErrorKind::is_backend_gone));
    }

    #[tokio::test]
    async fn unsubscribe_on_gone_backend_is_not_resubscribed() {
        let (handle, interface) = ConnectionHandle::new();
        let (replacement, mut replacement_interface) = ConnectionHandle::new();
        let (_tx, reqs) = mpsc::unbounded_channel();
        let mut service = PubSubService {
            handle,
            connector: MockConnect(Arc::new(Mutex::new(Some(replacement)))),
            reqs,
            subs: SubscriptionManager::default(),
            in_flights: RequestManager::default(),
        };
        let request =
            Request::new("eth_subscribe", Id::Number(1), ["newHeads"]).serialize().unwrap();
        let local_id = request.params_hash();
        let (in_flight, _response) = InFlight::new(request, 16);
        service.in_flights.insert(in_flight);
        let ack = r#"{"jsonrpc":"2.0","id":1,"result":"0x1"}"#;
        service.handle_item(serde_json::from_str(ack).unwrap()).unwrap();

        drop(interface);
        let err = service.service_unsubscribe(local_id).unwrap_err();
        assert!(err.as_transport_err().is_some_and(TransportErrorKind::is_backend_gone));
        service.reconnect().await.unwrap();

        assert!(matches!(
            replacement_interface.from_frontend.try_recv(),
            Err(mpsc::error::TryRecvError::Empty)
        ));
    }
}
