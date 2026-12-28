use crate::{ix::PubSubInstruction, managers::InFlight, RawSubscription};
use alloy_json_rpc::{Id, RequestPacket, Response, ResponsePacket, SerializedRequest};
use alloy_primitives::B256;
use alloy_transport::{TransportError, TransportErrorKind, TransportFut, TransportResult};
use futures::{future::try_join_all, FutureExt, TryFutureExt};
use std::{
    future::Future,
    sync::{
        atomic::{AtomicUsize, Ordering},
        Arc,
    },
    task::{Context, Poll},
};
use tokio::sync::{mpsc, oneshot};
use tracing::{debug, debug_span, Instrument};

/// A `PubSubFrontend` is [`Transport`] composed of a channel to a running
/// PubSub service.
///
/// [`Transport`]: alloy_transport::Transport
#[derive(Debug, Clone)]
pub struct PubSubFrontend {
    tx: mpsc::UnboundedSender<PubSubInstruction>,
    /// The number of items to buffer in new subscription channels. Defaults to
    /// 16. See [`tokio::sync::broadcast::channel`] for a description.
    channel_size: Arc<AtomicUsize>,
    /// Reports requests whose caller stopped waiting to the service.
    cancelled: mpsc::UnboundedSender<Id>,
}

/// Waits for the response to a request, and reports the request as cancelled if dropped first.
struct ResponseWaiter {
    rx: oneshot::Receiver<TransportResult<Response>>,
    cancelled: mpsc::UnboundedSender<Id>,
    /// `None` once resolved, and for subscribe requests: the service keeps those to cancel the
    /// server subscription if the response is only late.
    id: Option<Id>,
}

impl Drop for ResponseWaiter {
    fn drop(&mut self) {
        if let Some(id) = self.id.take() {
            self.rx.close();
            let _ = self.cancelled.send(id);
        }
    }
}

impl PubSubFrontend {
    /// Create a new frontend.
    pub fn new(tx: mpsc::UnboundedSender<PubSubInstruction>) -> Self {
        let (cancelled, _) = mpsc::unbounded_channel();
        Self { tx, channel_size: Arc::new(AtomicUsize::new(16)), cancelled }
    }

    /// Set the channel that reports requests whose caller stopped waiting.
    pub(crate) fn with_cancelled(mut self, cancelled: mpsc::UnboundedSender<Id>) -> Self {
        self.cancelled = cancelled;
        self
    }

    /// Get the subscription ID for a local ID.
    pub fn get_subscription(
        &self,
        id: B256,
    ) -> impl Future<Output = TransportResult<RawSubscription>> + Send + 'static {
        let backend_tx = self.tx.clone();
        async move {
            let (tx, rx) = oneshot::channel();
            backend_tx
                .send(PubSubInstruction::GetSub(id, tx))
                .map_err(|_| TransportErrorKind::backend_gone())?;
            rx.await
                .map_err(|_| TransportErrorKind::backend_gone())?
                .map_or_else(|| Err(TransportErrorKind::custom_str("subscription not found")), Ok)
        }
    }

    /// Queue an unsubscribe instruction for a local subscription ID.
    ///
    /// A successful return means the instruction was sent to the pubsub
    /// service. It does not wait for the server's `eth_unsubscribe` response.
    /// Dropping a [`RawSubscription`] does not call this automatically. This is
    /// best effort: during reconnection it can race with a replacement
    /// subscription response, so success does not confirm server-side teardown.
    ///
    /// Identical subscribe requests share one local ID. Each call releases one
    /// of them, and the subscription is only closed once every subscribe
    /// response for that ID has been released.
    ///
    /// [`RawSubscription`]: crate::RawSubscription
    pub fn unsubscribe(&self, id: B256) -> TransportResult<()> {
        self.tx
            .send(PubSubInstruction::Unsubscribe(id))
            .map_err(|_| TransportErrorKind::backend_gone())
    }

    /// Send a request.
    ///
    /// Pending requests receive the terminal connection error if the service cannot reconnect.
    pub fn send(
        &self,
        req: SerializedRequest,
    ) -> impl Future<Output = TransportResult<Response>> + Send + 'static {
        let tx = self.tx.clone();
        let channel_size = self.channel_size.load(Ordering::Relaxed);
        let method_name = req.method_clone();
        let cancelled = self.cancelled.clone();
        let id = (!req.is_subscription()).then(|| req.id().clone());

        async move {
            debug!("sending request to backend");
            let (in_flight, rx) = InFlight::new(req, channel_size);
            tx.send(PubSubInstruction::Request(in_flight))
                .map_err(|_| TransportErrorKind::backend_gone())?;
            let mut waiter = ResponseWaiter { rx, cancelled, id };
            let resp = (&mut waiter.rx).await;
            waiter.id = None;
            let resp = resp.map_err(|_| TransportErrorKind::backend_gone())?;
            if tracing::enabled!(tracing::Level::TRACE) {
                trace!(?resp, "retrieved response");
            } else {
                debug!(resp=?resp.as_ref().map(|_| ()), "retrieved response");
            };
            resp
        }
        .instrument(debug_span!("request", %method_name))
    }

    /// Send a packet of requests, by breaking it up into individual requests.
    ///
    /// Once all responses are received, we return a single response packet.
    pub fn send_packet(&self, req: RequestPacket) -> TransportFut<'static> {
        match req {
            RequestPacket::Single(req) => self.send(req).map_ok(ResponsePacket::Single).boxed(),
            RequestPacket::Batch(reqs) => try_join_all(reqs.into_iter().map(|req| self.send(req)))
                .map_ok(ResponsePacket::Batch)
                .boxed(),
        }
    }

    /// Get the currently configured channel size. This is the number of items
    /// to buffer in new subscription channels. Defaults to 16. See
    /// [`tokio::sync::broadcast`] for a description of relevant
    /// behavior.
    pub fn channel_size(&self) -> usize {
        self.channel_size.load(Ordering::Relaxed)
    }

    /// Set the channel size. This is the number of items to buffer in new
    /// subscription channels. Defaults to 16. See
    /// [`tokio::sync::broadcast`] for a description of relevant
    /// behavior.
    pub fn set_channel_size(&self, channel_size: usize) {
        debug_assert_ne!(channel_size, 0, "channel size must be non-zero");
        self.channel_size.store(channel_size, Ordering::Relaxed);
    }

    /// Returns a future that resolves once the pubsub service has stopped, for example because
    /// it failed to reconnect.
    ///
    /// The future holds a handle to the service, so the service keeps running while all other
    /// handles are dropped, until the future is dropped too.
    pub fn closed(&self) -> impl Future<Output = ()> + Send + 'static {
        let tx = self.tx.clone();
        async move { tx.closed().await }
    }
}

impl tower::Service<RequestPacket> for PubSubFrontend {
    type Response = ResponsePacket;
    type Error = TransportError;
    type Future = TransportFut<'static>;

    #[inline]
    fn poll_ready(&mut self, _cx: &mut Context<'_>) -> Poll<Result<(), Self::Error>> {
        let result =
            if self.tx.is_closed() { Err(TransportErrorKind::backend_gone()) } else { Ok(()) };
        Poll::Ready(result)
    }

    #[inline]
    fn call(&mut self, req: RequestPacket) -> Self::Future {
        self.send_packet(req)
    }
}
