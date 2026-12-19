use crate::{body::BodyError, Http, HttpConnect};
use alloy_json_rpc::{RequestPacket, ResponsePacket};
use alloy_transport::{
    utils::guess_local_url, Authorization, BoxTransport, TransportConnect, TransportError,
    TransportErrorKind, TransportFut, TransportResult,
};
use http_body_util::{BodyExt, Full};
use hyper::{
    body::{Body, Buf, Bytes, Incoming},
    header, Request, Response,
};
use hyper_util::client::legacy::Error;
use itertools::Itertools;
use std::{future::Future, marker::PhantomData, pin::Pin, task};
use tower::{Layer, Service};
use tracing::{debug, debug_span, instrument, Instrument};

type Hyper = hyper_util::client::legacy::Client<
    hyper_tls::HttpsConnector<hyper_util::client::legacy::connect::HttpConnector>,
    http_body_util::Full<::hyper::body::Bytes>,
>;

/// A [`hyper`] based transport client.
pub type HyperTransport = Http<HyperClient>;

impl HyperTransport {
    /// Create a new [`HyperTransport`] with the given URL and default hyper client.
    pub fn new_hyper(url: url::Url) -> Self {
        let client = HyperClient::new();
        Self::with_client(client, url)
    }
}

/// A [hyper] based client that can be used with tower layers.
#[derive(Clone, Debug)]
pub struct HyperClient<B = Full<Bytes>, S = Hyper> {
    service: S,
    _pd: PhantomData<B>,
}

/// Alias for [`Response<Incoming>`]
pub type HyperResponse = Response<Incoming>;

/// Alias for pinned box future that results in [`HyperResponse`]
pub type HyperResponseFut<T = HyperResponse, E = Error> =
    Pin<Box<dyn Future<Output = Result<T, E>> + Send + 'static>>;

impl HyperClient {
    /// Create a new [HyperClient] with the default hyper client.
    pub fn new() -> Self {
        let executor = hyper_util::rt::TokioExecutor::new();
        let service = hyper_util::client::legacy::Client::builder(executor)
            .build(hyper_tls::HttpsConnector::new());
        Self { service, _pd: PhantomData }
    }
}

impl Default for HyperClient {
    fn default() -> Self {
        Self::new()
    }
}

impl<B, S> HyperClient<B, S> {
    /// Create a new [HyperClient] with the given service.
    pub const fn with_service(service: S) -> Self {
        Self { service, _pd: PhantomData }
    }

    /// Apply a tower [`Layer`] to this client's service.
    ///
    /// This allows you to compose middleware layers following the tower pattern.
    ///
    /// # Example
    ///
    /// ```ignore
    /// #use alloy_transport_http::HyperClient;
    /// #use alloy_transport_http::AuthLayer;
    /// #use alloy_rpc_types_engine::JwtSecret;
    ///
    /// let secret = JwtSecret::random();
    /// let client = HyperClient::new()
    ///     .layer(AuthLayer::new(secret));
    /// ```
    pub fn layer<L>(self, layer: L) -> HyperClient<B, L::Service>
    where
        L: Layer<S>,
    {
        HyperClient::with_service(layer.layer(self.service))
    }
}

/// Tracing may format a field more than once.
struct MethodNames<'a>(&'a RequestPacket);

impl std::fmt::Display for MethodNames<'_> {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let names = self.0.method_names().take(3).format(", ");
        if f.width().is_none() && f.precision().is_none() {
            write!(f, "{names}")
        } else {
            f.pad(&names.to_string())
        }
    }
}

fn packet_into_bytes(packet: RequestPacket) -> Vec<u8> {
    match packet {
        RequestPacket::Single(req) => {
            Box::<str>::from(req.take_request()).into_string().into_bytes()
        }
        RequestPacket::Batch(batch) => {
            // Each entry is already serialized JSON, including any raw parameter values.
            let size = batch.iter().map(|req| req.serialized().get().len()).sum::<usize>()
                + 2
                + batch.len().saturating_sub(1);
            let mut body = Vec::with_capacity(size);
            body.push(b'[');
            for (index, req) in batch.iter().enumerate() {
                if index != 0 {
                    body.push(b',');
                }
                body.extend_from_slice(req.serialized().get().as_bytes());
            }
            body.push(b']');
            body
        }
    }
}

impl<B, S, ResBody> Http<HyperClient<B, S>>
where
    S: Service<Request<B>, Response = Response<ResBody>> + Clone + Send + Sync + 'static,
    S::Future: Send,
    S::Error: std::error::Error + Send + Sync + 'static,
    B: From<Vec<u8>> + Send + 'static + Clone,
    ResBody: BodyExt + Send + 'static,
    ResBody::Error: std::error::Error + Send + Sync + 'static,
    ResBody::Data: Send,
{
    #[instrument(name = "request", skip_all, fields(method_names = %MethodNames(&req)))]
    async fn do_hyper(self, req: RequestPacket) -> TransportResult<ResponsePacket> {
        debug!(count = req.len(), "sending request packet to server");

        let mut builder = hyper::Request::builder()
            .method(hyper::Method::POST)
            .uri(self.url.as_str())
            .header(header::CONTENT_TYPE, header::HeaderValue::from_static("application/json"));

        // Avoid creating an intermediate header map for a single request. Batches
        // still use the packet's merge order for repeated headers.
        if let RequestPacket::Single(single) = &req {
            if let Some(headers) = single.headers() {
                for (name, value) in headers {
                    builder = builder.header(name, value);
                }
            }
        } else {
            for (name, value) in req.headers().iter() {
                builder = builder.header(name, value);
            }
        }

        // Hyper does not send the URL userinfo, so send it as basic auth unless the request
        // already carries credentials.
        if let Some(headers) = builder.headers_mut() {
            if (!self.url.username().is_empty() || self.url.password().is_some())
                && !headers.contains_key(header::AUTHORIZATION)
            {
                if let Some(auth) = Authorization::extract_from_url(&self.url) {
                    let mut value = header::HeaderValue::try_from(auth.to_string())
                        .map_err(TransportErrorKind::custom)?;
                    value.set_sensitive(true);
                    headers.insert(header::AUTHORIZATION, value);
                }
            }
        }

        let body = packet_into_bytes(req).into();

        let req = builder.body(body).map_err(TransportErrorKind::custom)?;

        let mut service = self.client.service;
        let resp = service.call(req).await.map_err(TransportErrorKind::custom)?;

        let status = resp.status();
        let retry_after = crate::parse_retry_after(
            resp.headers().get(header::RETRY_AFTER).and_then(|value| value.to_str().ok()),
        );

        debug!(%status, "received response from server");

        let body = collect_body(resp.into_body(), self.settings.max_response_size()).await;
        crate::handle_response(status.as_u16(), retry_after, body)
    }
}

/// Collects the response body, failing as soon as it exceeds `max` bytes, if set.
async fn collect_body<B: Body>(body: B, max: Option<usize>) -> Result<Bytes, BodyError<B::Error>> {
    let Some(max) = max else {
        return body.collect().await.map(|body| body.to_bytes()).map_err(BodyError::Read);
    };
    if body.size_hint().lower() > max as u64 {
        return Err(BodyError::TooLarge(max));
    }

    let mut body = std::pin::pin!(body);
    let mut buf = Vec::new();
    while let Some(frame) = body.frame().await {
        let Ok(mut data) = frame.map_err(BodyError::Read)?.into_data() else { continue };
        if buf.len() + data.remaining() > max {
            return Err(BodyError::TooLarge(max));
        }
        while data.has_remaining() {
            let chunk = data.chunk();
            let len = chunk.len();
            buf.extend_from_slice(chunk);
            data.advance(len);
        }
    }
    Ok(buf.into())
}

impl TransportConnect for HttpConnect<HyperTransport> {
    fn is_local(&self) -> bool {
        guess_local_url(self.url.as_str())
    }

    async fn get_transport(&self) -> Result<BoxTransport, TransportError> {
        Ok(BoxTransport::new(Http::with_client(HyperClient::new(), self.url.clone())))
    }
}

impl<B, S> Service<RequestPacket> for Http<HyperClient<B, S>>
where
    S: Service<Request<B>, Response = HyperResponse> + Clone + Send + Sync + 'static,
    S::Future: Send,
    S::Error: std::error::Error + Send + Sync + 'static,
    B: From<Vec<u8>> + Send + 'static + Clone + Sync,
{
    type Response = ResponsePacket;
    type Error = TransportError;
    type Future = TransportFut<'static>;

    #[inline]
    fn poll_ready(&mut self, _cx: &mut task::Context<'_>) -> task::Poll<Result<(), Self::Error>> {
        // `hyper` always returns `Ok(())`.
        task::Poll::Ready(Ok(()))
    }

    #[inline]
    fn call(&mut self, req: RequestPacket) -> Self::Future {
        let this = self.clone();
        let span = debug_span!(
            "HyperTransport",
            scheme = this.url.scheme(),
            host = this.url.host_str().unwrap_or_default(),
            port = this.url.port_or_known_default(),
        );
        Box::pin(this.do_hyper(req).instrument(span.or_current()))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use alloy_json_rpc::{Request, SerializedRequest};
    use serde_json::value::RawValue;

    fn make_req(id: u64, method: &'static str, raw_params: &str) -> SerializedRequest {
        let params = RawValue::from_string(raw_params.to_owned()).unwrap();
        Request::new(method, id.into(), params).serialize().unwrap()
    }

    #[test]
    fn method_names_preserves_width_precision_and_repeat_formatting() {
        let packet = RequestPacket::Batch(vec![
            make_req(1, "eth_call", "[]"),
            make_req(2, "eth_blockNumber", "[]"),
            make_req(3, "eth_chainId", "[]"),
            make_req(4, "net_version", "[]"),
        ]);
        let display = MethodNames(&packet);
        let expected = "eth_call, eth_blockNumber, eth_chainId";
        assert_eq!(format!("{display}"), expected);
        assert_eq!(format!("{display}"), expected);
        assert_eq!(format!("{display:>12.3}"), "         eth");
        assert_eq!(format!("{display:<6.3}"), "eth   ");
    }

    #[test]
    fn packet_into_bytes_matches_packet_serialize() {
        let single =
            RequestPacket::Single(make_req(1, "eth_call", r#"  [ "β€🚀", { "k":1, "k":2 } ]  "#));
        let empty = RequestPacket::Batch(vec![]);
        let singleton = RequestPacket::Batch(vec![make_req(1, "eth_chainId", "[]")]);
        let multi = RequestPacket::Batch(vec![
            make_req(1, "eth_call", r#"["α"]"#),
            make_req(2, "eth_getLogs", r#"[{"a":1,"a":2}]"#),
        ]);

        for packet in [single, empty, singleton, multi] {
            let expected = packet.clone().serialize().unwrap().get().as_bytes().to_vec();
            assert_eq!(packet_into_bytes(packet), expected);
        }
    }

    #[tokio::test]
    async fn do_hyper_preserves_repeated_headers_and_auth_precedence() {
        use std::sync::{Arc, Mutex};

        #[derive(Clone, Default)]
        struct CaptureService {
            captured: Arc<Mutex<Vec<hyper::HeaderMap>>>,
        }

        impl Service<hyper::Request<Vec<u8>>> for CaptureService {
            type Response = hyper::Response<http_body_util::Full<Bytes>>;
            type Error = std::io::Error;
            type Future = std::pin::Pin<
                Box<dyn std::future::Future<Output = Result<Self::Response, Self::Error>> + Send>,
            >;

            fn poll_ready(
                &mut self,
                _cx: &mut task::Context<'_>,
            ) -> task::Poll<Result<(), Self::Error>> {
                task::Poll::Ready(Ok(()))
            }

            fn call(&mut self, req: hyper::Request<Vec<u8>>) -> Self::Future {
                self.captured.lock().unwrap().push(req.headers().clone());
                let body = br#"{"jsonrpc":"2.0","id":1,"result":"0x1"}"#.to_vec();
                let resp = hyper::Response::new(http_body_util::Full::new(Bytes::from(body)));
                Box::pin(async move { Ok(resp) })
            }
        }

        let svc = CaptureService::default();
        let url: url::Url = "http://user:pass@localhost:8545".parse().unwrap();
        let client = HyperClient::with_service(svc.clone());

        // Single request: repeated custom headers preserved, URL userinfo supplies basic auth.
        let mut req1 = make_req(1, "eth_blockNumber", "[]");
        req1.headers_mut().append("x-custom", header::HeaderValue::from_static("a"));
        req1.headers_mut().append("x-custom", header::HeaderValue::from_static("b"));
        Http::with_client(client.clone(), url.clone())
            .do_hyper(RequestPacket::Single(req1))
            .await
            .unwrap();

        // Single request with explicit Authorization: must take precedence over URL userinfo.
        let mut req2 = make_req(2, "eth_blockNumber", "[]");
        req2.headers_mut()
            .insert(header::AUTHORIZATION, header::HeaderValue::from_static("Bearer explicit"));
        Http::with_client(client.clone(), url.clone())
            .do_hyper(RequestPacket::Single(req2))
            .await
            .unwrap();

        // Batch request: repeated headers across entries preserved in packet merge order.
        let mut b1 = make_req(1, "eth_blockNumber", "[]");
        b1.headers_mut().append("x-custom", header::HeaderValue::from_static("first"));
        let mut b2 = make_req(2, "eth_chainId", "[]");
        b2.headers_mut().append("x-custom", header::HeaderValue::from_static("second"));
        Http::with_client(client, url).do_hyper(RequestPacket::Batch(vec![b1, b2])).await.unwrap();

        let captured = svc.captured.lock().unwrap();
        assert_eq!(captured.len(), 3);

        let custom1: Vec<&str> =
            captured[0].get_all("x-custom").iter().map(|v| v.to_str().unwrap()).collect();
        assert_eq!(custom1, vec!["a", "b"]);
        let auth1 = captured[0].get(header::AUTHORIZATION).unwrap();
        assert_eq!(auth1, "Basic dXNlcjpwYXNz");
        assert!(auth1.is_sensitive());

        assert_eq!(captured[1].get(header::AUTHORIZATION).unwrap(), "Bearer explicit");
        assert_eq!(captured[1].get_all(header::AUTHORIZATION).iter().count(), 1);

        let custom_batch: Vec<&str> =
            captured[2].get_all("x-custom").iter().map(|v| v.to_str().unwrap()).collect();
        assert_eq!(custom_batch, vec!["first", "second"]);
        assert_eq!(captured[2].get(header::AUTHORIZATION).unwrap(), "Basic dXNlcjpwYXNz");
    }
}
