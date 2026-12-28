use crate::{TransportError, TransportErrorKind, TransportFut};
use alloy_json_rpc::{RequestPacket, ResponsePacket};
use std::{
    task::{Context, Poll},
    time::Duration,
};
use tower::{Layer, Service};

#[cfg(all(target_family = "wasm", target_os = "unknown"))]
use crate::time::timeout;
#[cfg(not(all(target_family = "wasm", target_os = "unknown")))]
use tokio::time::timeout;

/// A layer that fails each request with [`TransportErrorKind::Timeout`] if it gets no response
/// within a timeout.
///
/// The timeout covers the whole wait for the response, including time a pubsub transport spends
/// reconnecting, but not time spent waiting for the inner service to become ready. A batch counts
/// as one request. A pubsub connection stays open when a request times out.
#[derive(Clone, Copy, Debug)]
pub struct TimeoutLayer {
    timeout: Duration,
}

impl TimeoutLayer {
    /// Creates a layer that fails requests that get no response within `timeout`.
    pub const fn new(timeout: Duration) -> Self {
        Self { timeout }
    }
}

impl<S> Layer<S> for TimeoutLayer {
    type Service = TimeoutService<S>;

    fn layer(&self, inner: S) -> Self::Service {
        TimeoutService { inner, timeout: self.timeout }
    }
}

/// A service that fails requests that get no response within a timeout. See [`TimeoutLayer`].
#[derive(Clone, Debug)]
pub struct TimeoutService<S> {
    inner: S,
    timeout: Duration,
}

impl<S> Service<RequestPacket> for TimeoutService<S>
where
    S: Service<RequestPacket, Future = TransportFut<'static>, Error = TransportError>,
{
    type Response = ResponsePacket;
    type Error = TransportError;
    type Future = TransportFut<'static>;

    fn poll_ready(&mut self, cx: &mut Context<'_>) -> Poll<Result<(), Self::Error>> {
        self.inner.poll_ready(cx)
    }

    fn call(&mut self, req: RequestPacket) -> Self::Future {
        let (response, limit) = (self.inner.call(req), self.timeout);
        Box::pin(async move {
            timeout(limit, response)
                .await
                .unwrap_or_else(|_| Err(TransportErrorKind::timeout(limit)))
        })
    }
}
