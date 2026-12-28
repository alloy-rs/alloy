use crate::{
    body::{request_body, BodyError},
    Http, HttpConnect,
};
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
        Ok(BoxTransport::new(Http::with_client(Client::new(), self.url.clone())))
    }
}

impl Http<Client> {
    /// Create a new [`Http`] transport.
    pub fn new(url: Url) -> Self {
        Self::with_client(Default::default(), url)
    }

    #[instrument(name = "request", skip_all, fields(method_names = %req.method_names().take(3).format(", ").to_string()))]
    async fn do_reqwest(self, req: RequestPacket) -> TransportResult<ResponsePacket> {
        let headers = req.headers();
        let body = request_body(req)?;
        let resp = self
            .client
            .post(self.url)
            .header(reqwest::header::CONTENT_TYPE, "application/json")
            .headers(headers)
            .body(body)
            .send()
            .await
            .map_err(|err| TransportErrorKind::custom(err.without_url()))?;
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
    use alloy_json_rpc::{Id, Request, SerializedRequest};
    use tokio::io::{AsyncReadExt, AsyncWriteExt};

    fn request(id: u64) -> SerializedRequest {
        Request::new("eth_blockNumber", Id::Number(id), ()).serialize().unwrap()
    }

    async fn call(url: Url, req: RequestPacket) -> TransportError {
        // Bypass any proxy from the environment so the requests reach the local sockets.
        let client = Client::builder().no_proxy().build().unwrap();
        Http::with_client(client, url).call(req).await.unwrap_err()
    }

    #[tokio::test]
    async fn sends_serialized_request_as_json() {
        const FIRST: &str = r#"{"method":"eth_blockNumber","id":0,"jsonrpc":"2.0"}"#;
        const SECOND: &str = r#"{"method":"eth_blockNumber","id":1,"jsonrpc":"2.0"}"#;

        for (packet, expected) in [
            (RequestPacket::Single(request(0)), FIRST.to_owned()),
            (RequestPacket::Batch(vec![request(0), request(1)]), format!("[{FIRST},{SECOND}]")),
        ] {
            let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
            let url = format!("http://{}", listener.local_addr().unwrap()).parse().unwrap();
            let end = expected.clone();
            let server = tokio::spawn(async move {
                let (mut stream, _) = listener.accept().await.unwrap();
                let mut received = Vec::new();
                while !received.ends_with(end.as_bytes()) {
                    let n = stream.read_buf(&mut received).await.unwrap();
                    assert_ne!(n, 0, "incomplete request");
                }
                String::from_utf8(received).unwrap()
            });

            // The server closes the connection without a response.
            call(url, packet).await;

            let received = server.await.unwrap();
            let (head, body) = received.split_once("\r\n\r\n").unwrap();
            assert!(head.lines().any(|line| line == "content-type: application/json"), "{head}");
            assert_eq!(body, expected);
        }
    }

    #[tokio::test]
    async fn errors_omit_url() {
        const PATH: &str = "/v2/secret-key?token=secret-token";

        // Nothing listens on the port, so sending fails.
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        drop(listener);
        let send_err =
            call(format!("http://{addr}{PATH}").parse().unwrap(), request(0).into()).await;

        // The server closes the connection before sending the full body, so reading fails.
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        tokio::spawn(async move {
            let (mut stream, _) = listener.accept().await.unwrap();
            let _ = stream.read(&mut [0; 4096]).await;
            let _ = stream.write_all(b"HTTP/1.1 200 OK\r\ncontent-length: 100\r\n\r\n{").await;
        });
        let read_err =
            call(format!("http://{addr}{PATH}").parse().unwrap(), request(0).into()).await;

        for err in [send_err, read_err] {
            let msg = format!("{err} {err:?}");
            assert!(!msg.contains("secret"), "{msg}");
        }
    }
}
