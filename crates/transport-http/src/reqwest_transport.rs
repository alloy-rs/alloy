use crate::{body::BodyError, Http, HttpConnect};
use alloy_json_rpc::{RequestPacket, ResponsePacket};
use alloy_transport::{
    utils::guess_local_url, BoxTransport, TransportConnect, TransportError, TransportErrorKind,
    TransportFut, TransportResult,
};
use itertools::Itertools;
use std::task;
use tower::Service;
use tracing::{debug, debug_span, instrument, Instrument};
use url::Url;

/// Rexported from [`reqwest`].
pub use reqwest::Client;

/// An [`Http`] transport using [`reqwest`].
pub type ReqwestTransport = Http<Client>;

/// Connection details for a [`ReqwestTransport`].
pub type ReqwestConnect = HttpConnect<ReqwestTransport>;

impl TransportConnect for ReqwestConnect {
    fn is_local(&self) -> bool {
        guess_local_url(self.url.as_str())
    }

    async fn get_transport(&self) -> Result<BoxTransport, TransportError> {
        Ok(BoxTransport::new(Http::new(self.url.clone())))
    }
}

impl Http<Client> {
    /// Create a new [`Http`] transport with a default client.
    ///
    /// The client is built from [`Http::default_client_builder`], so it has a
    /// [`DEFAULT_CONNECT_TIMEOUT`](crate::DEFAULT_CONNECT_TIMEOUT) and a
    /// [`DEFAULT_READ_TIMEOUT`](crate::DEFAULT_READ_TIMEOUT). Use [`Http::with_client`] to provide
    /// a client with other timeouts, or none.
    ///
    /// # Panics
    ///
    /// Panics if the client cannot be built, like [`Client::new`].
    pub fn new(url: Url) -> Self {
        let client =
            Self::default_client_builder().build().expect("failed to build reqwest client");
        Self::with_client(client, url)
    }

    /// Returns a [`reqwest::ClientBuilder`] for the client used by [`Http::new`].
    ///
    /// On native targets, this sets a [`DEFAULT_CONNECT_TIMEOUT`](crate::DEFAULT_CONNECT_TIMEOUT)
    /// and a [`DEFAULT_READ_TIMEOUT`](crate::DEFAULT_READ_TIMEOUT). The WASM client does not
    /// support these, so it is returned as is.
    #[allow(clippy::let_and_return)]
    pub fn default_client_builder() -> reqwest::ClientBuilder {
        let builder = Client::builder();
        #[cfg(not(target_family = "wasm"))]
        let builder = builder
            .connect_timeout(crate::DEFAULT_CONNECT_TIMEOUT)
            .read_timeout(crate::DEFAULT_READ_TIMEOUT);
        builder
    }

    #[instrument(name = "request", skip_all, fields(method_names = %req.method_names().take(3).format(", ").to_string()))]
    async fn do_reqwest(self, req: RequestPacket) -> TransportResult<ResponsePacket> {
        let mut builder = self.client.post(self.url).json(&req).headers(req.headers());
        if let Some(timeout) = req.timeout(self.settings.request_timeout()) {
            // The WASM client panics on timeouts that do not fit `setTimeout`'s `i32` milliseconds.
            #[cfg(target_family = "wasm")]
            let timeout = timeout.min(std::time::Duration::from_millis(i32::MAX as u64));
            builder = builder.timeout(timeout);
        }
        let resp =
            builder.send().await.map_err(|err| TransportErrorKind::custom(err.without_url()))?;
        let status = resp.status();
        let retry_after = crate::parse_retry_after(
            resp.headers().get(reqwest::header::RETRY_AFTER).and_then(|value| value.to_str().ok()),
        );

        debug!(%status, "received response from server");

        let body = match self.settings.max_response_size() {
            None => resp.bytes().await.map_err(|err| BodyError::Read(err.without_url())),
            Some(max) => read_body_limited(resp, max).await.map(Into::into),
        };
        crate::handle_response(status.as_u16(), retry_after, body)
    }
}

/// Reads the response body, failing as soon as it exceeds `max` bytes.
async fn read_body_limited(
    resp: reqwest::Response,
    max: usize,
) -> Result<Vec<u8>, BodyError<reqwest::Error>> {
    if resp.content_length().is_some_and(|len| len > max as u64) {
        return Err(BodyError::TooLarge(max));
    }

    // wasm responses can't be read incrementally, so the size is only checked after reading.
    #[cfg(target_family = "wasm")]
    {
        let body = resp.bytes().await.map_err(BodyError::Read)?;
        if body.len() > max {
            return Err(BodyError::TooLarge(max));
        }
        Ok(body.into())
    }

    #[cfg(not(target_family = "wasm"))]
    {
        let mut resp = resp;
        let mut body = Vec::new();
        while let Some(chunk) = resp.chunk().await.map_err(BodyError::Read)? {
            if body.len() + chunk.len() > max {
                return Err(BodyError::TooLarge(max));
            }
            body.extend_from_slice(&chunk);
        }
        Ok(body)
    }
}

impl Service<RequestPacket> for Http<reqwest::Client> {
    type Response = ResponsePacket;
    type Error = TransportError;
    type Future = TransportFut<'static>;

    #[inline]
    fn poll_ready(&mut self, _cx: &mut task::Context<'_>) -> task::Poll<Result<(), Self::Error>> {
        // `reqwest` always returns `Ok(())`.
        task::Poll::Ready(Ok(()))
    }

    #[inline]
    fn call(&mut self, req: RequestPacket) -> Self::Future {
        let this = self.clone();
        let span = debug_span!(
            "ReqwestTransport",
            scheme = this.url.scheme(),
            host = this.url.host_str().unwrap_or_default(),
            port = this.url.port_or_known_default(),
        );
        Box::pin(this.do_reqwest(req).instrument(span.or_current()))
    }
}

#[cfg(all(test, not(target_family = "wasm")))]
mod tests {
    use super::*;
    use alloy_json_rpc::{Id, Request};
    use tokio::io::{AsyncReadExt, AsyncWriteExt};

    async fn call(url: Url) -> TransportError {
        let req = Request::new("eth_blockNumber", Id::Number(0), ()).serialize().unwrap();
        // Bypass any proxy from the environment so the requests reach the local sockets.
        let client = Client::builder().no_proxy().build().unwrap();
        Http::with_client(client, url).call(RequestPacket::Single(req)).await.unwrap_err()
    }

    #[tokio::test]
    async fn errors_omit_url() {
        const PATH: &str = "/v2/secret-key?token=secret-token";

        // Nothing listens on the port, so sending fails.
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        drop(listener);
        let send_err = call(format!("http://{addr}{PATH}").parse().unwrap()).await;

        // The server closes the connection before sending the full body, so reading fails.
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        tokio::spawn(async move {
            let (mut stream, _) = listener.accept().await.unwrap();
            let _ = stream.read(&mut [0; 4096]).await;
            let _ = stream.write_all(b"HTTP/1.1 200 OK\r\ncontent-length: 100\r\n\r\n{").await;
        });
        let read_err = call(format!("http://{addr}{PATH}").parse().unwrap()).await;

        for err in [send_err, read_err] {
            let msg = format!("{err} {err:?}");
            assert!(!msg.contains("secret"), "{msg}");
        }
    }
}
