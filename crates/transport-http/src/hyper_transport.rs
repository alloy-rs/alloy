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
    #[instrument(name = "request", skip_all, fields(method_names = %req.method_names().take(3).format(", ").to_string()))]
    async fn do_hyper(self, req: RequestPacket) -> TransportResult<ResponsePacket> {
        debug!(count = req.len(), "sending request packet to server");

        let mut builder =
            hyper::Request::builder().method(hyper::Method::POST).uri(self.url.as_str());

        if let Some(headers) = builder.headers_mut() {
            // Headers from the request packet take precedence over the default content type.
            headers.extend(req.headers());
            headers
                .entry(header::CONTENT_TYPE)
                .or_insert(header::HeaderValue::from_static("application/json"));

            // Hyper does not send the URL userinfo, so send it as basic auth unless the request
            // already carries credentials.
            if !headers.contains_key(header::AUTHORIZATION) {
                if let Some(auth) = Authorization::extract_from_url(&self.url) {
                    let mut value = header::HeaderValue::try_from(auth.to_string())
                        .map_err(TransportErrorKind::custom)?;
                    value.set_sensitive(true);
                    headers.insert(header::AUTHORIZATION, value);
                }
            }
        }

        let ser = req.serialize().map_err(TransportError::ser_err)?;
        // convert the Box<RawValue> into a hyper request<B>
        let body = ser.get().as_bytes().to_owned().into();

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
    fn poll_ready(&mut self, cx: &mut task::Context<'_>) -> task::Poll<Result<(), Self::Error>> {
        // `hyper` is always ready, but the layers applied to the client may not be.
        self.client.service.poll_ready(cx).map_err(TransportErrorKind::custom)
    }

    #[inline]
    fn call(&mut self, req: RequestPacket) -> Self::Future {
        // Readiness belongs to the instance that was polled, a clone starts out unready.
        let this = self.clone();
        let this = std::mem::replace(self, this);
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
    use alloy_json_rpc::Id;
    use std::{io, time::Duration};
    use tower::{limit::ConcurrencyLimit, ServiceExt};

    #[tokio::test]
    async fn calls_the_polled_inner_service() {
        let inner = tower::service_fn(|_: Request<Full<Bytes>>| async {
            Err::<HyperResponse, _>(io::Error::other("unreachable"))
        });
        // Panics when it is called without the permit that `poll_ready` acquires.
        let client = HyperClient::with_service(ConcurrencyLimit::new(inner, 1));
        let mut transport = Http::with_client(client, "http://localhost".parse().unwrap());
        let request = RequestPacket::Single(
            alloy_json_rpc::Request::new("test", Id::Number(1), ()).serialize().unwrap(),
        );

        // The transport outlives each request, so a permit it kept would block the next one.
        for _ in 0..2 {
            let response = async { transport.ready().await?.call(request.clone()).await };
            let response = tokio::time::timeout(Duration::from_secs(5), response).await.unwrap();
            let err = response.unwrap_err();
            assert_eq!(err.to_string(), "unreachable");
        }
    }

    #[tokio::test]
    async fn request_content_type_replaces_default() {
        let custom = "application/json; charset=utf-8";
        for (content_type, expected) in [(None, "application/json"), (Some(custom), custom)] {
            let client =
                HyperClient::with_service(tower::service_fn(move |req: Request<Full<Bytes>>| {
                    let values = req.headers().get_all(header::CONTENT_TYPE);
                    assert_eq!(values.iter().collect::<Vec<_>>(), [expected]);
                    std::future::ready(Err::<HyperResponse, _>(io::Error::other("unreachable")))
                }));
            let mut transport = Http::with_client(client, "http://localhost".parse().unwrap());

            let mut request =
                alloy_json_rpc::Request::new("test", Id::Number(1), ()).serialize().unwrap();
            if let Some(content_type) = content_type {
                let value = header::HeaderValue::from_static(content_type);
                request.headers_mut().insert(header::CONTENT_TYPE, value);
            }
            let err = transport.call(RequestPacket::Single(request)).await.unwrap_err();
            assert_eq!(err.to_string(), "unreachable");
        }
    }
}
