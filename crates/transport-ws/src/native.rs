use crate::{WsBackend, DEFAULT_KEEPALIVE};
use alloy_pubsub::PubSubConnect;
use alloy_transport::{
    utils::{redact_url, Spawnable},
    Authorization, TransportErrorKind, TransportResult,
};
use futures::{task::AtomicWaker, FutureExt, SinkExt, StreamExt};
use serde_json::value::RawValue;
use std::{
    future::{poll_fn, Future},
    io,
    sync::{
        atomic::{AtomicBool, Ordering},
        Arc,
    },
    task::{ready, Context, Poll, Wake, Waker},
    time::Duration,
};
use tokio::{
    net::TcpStream,
    time::{sleep, timeout},
};
use tokio_tungstenite::{
    tungstenite::{self, client::IntoClientRequest, Message},
    MaybeTlsStream, WebSocketStream,
};

#[cfg(any(feature = "native-tls", feature = "rustls-tls"))]
use tokio::net::lookup_host;
#[cfg(any(feature = "native-tls", feature = "rustls-tls"))]
use tokio_tungstenite::tungstenite::error::UrlError;

type TungsteniteStream = WebSocketStream<MaybeTlsStream<TcpStream>>;

pub use tokio_tungstenite::tungstenite::protocol::WebSocketConfig;

/// The default connect timeout in seconds.
const DEFAULT_CONNECT_TIMEOUT: u64 = 10;

/// The shortest time after which a write that makes no progress fails.
///
/// The socket reports that it takes more data only after a good part of the send buffer has
/// drained. A slow server that is still reading can need longer for that than two short keepalive
/// intervals.
const MIN_WRITE_TIMEOUT: Duration = Duration::from_secs(20);

/// Simple connection details for a websocket connection.
#[derive(Clone)]
pub struct WsConnect {
    /// The URL to connect to.
    url: String,
    /// The authorization header to use.
    auth: Option<Authorization>,
    /// The websocket config.
    config: Option<WebSocketConfig>,
    /// Max number of retries before failing and exiting the connection.
    /// Default is 10.
    max_retries: u32,
    /// The base interval between retries.
    ///
    /// Reconnect retries use capped exponential backoff from this base interval.
    /// Default is 3 seconds.
    retry_interval: Duration,
    /// The interval between keepalive pings.
    /// Default is 10 seconds.
    keepalive_interval: Duration,
    /// The connect timeout, see [`Self::with_connect_timeout`].
    /// Default is 10 seconds.
    connect_timeout: Duration,
}

impl std::fmt::Debug for WsConnect {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let mut d = f.debug_struct("WsConnect");
        match url::Url::parse(&self.url) {
            Ok(url) => d.field("url", &redact_url(&url).as_str()),
            Err(_) => d.field("url", &format_args!("<redacted>")),
        };
        d.field("auth", &self.auth)
            .field("config", &self.config)
            .field("max_retries", &self.max_retries)
            .field("retry_interval", &self.retry_interval)
            .field("keepalive_interval", &self.keepalive_interval)
            .field("connect_timeout", &self.connect_timeout)
            .finish()
    }
}

impl WsConnect {
    /// Creates a new websocket connection configuration.
    ///
    /// If the URL contains credentials (e.g. `wss://user:pass@host`), they are
    /// automatically extracted and set as the [`Authorization`] header.
    pub fn new<S: Into<String>>(url: S) -> Self {
        let url = url.into();
        let auth =
            url::Url::parse(&url).ok().and_then(|parsed| Authorization::extract_from_url(&parsed));
        Self {
            url,
            auth,
            config: None,
            max_retries: 10,
            retry_interval: Duration::from_secs(3),
            keepalive_interval: Duration::from_secs(DEFAULT_KEEPALIVE),
            connect_timeout: Duration::from_secs(DEFAULT_CONNECT_TIMEOUT),
        }
    }

    /// Sets the authorization header.
    pub fn with_auth(mut self, auth: Authorization) -> Self {
        self.auth = Some(auth);
        self
    }

    /// Sets the optional authorization header.
    ///
    /// This replaces the current [`Authorization`].
    pub fn with_auth_opt(mut self, auth: Option<Authorization>) -> Self {
        self.auth = auth;
        self
    }

    /// Sets the websocket config.
    pub const fn with_config(mut self, config: WebSocketConfig) -> Self {
        self.config = Some(config);
        self
    }

    /// Get the URL string of the connection.
    pub fn url(&self) -> &str {
        &self.url
    }

    /// Get the authorization header.
    pub const fn auth(&self) -> Option<&Authorization> {
        self.auth.as_ref()
    }

    /// Get the websocket config.
    pub const fn config(&self) -> Option<&WebSocketConfig> {
        self.config.as_ref()
    }

    /// Sets the max number of retries before failing and exiting the connection.
    /// Default is 10.
    pub const fn with_max_retries(mut self, max_retries: u32) -> Self {
        self.max_retries = max_retries;
        self
    }

    /// Sets the base interval between retries.
    ///
    /// Reconnect retries use capped exponential backoff from this base interval.
    /// Default is 3 seconds.
    pub const fn with_retry_interval(mut self, retry_interval: Duration) -> Self {
        self.retry_interval = retry_interval;
        self
    }

    /// Sets the keepalive ping interval.
    ///
    /// A ping is sent if no message has been received from the server within this
    /// interval. If no data arrives before the next ping is due, the connection
    /// is considered dead and will be closed. So is one on which a write makes no
    /// progress for two intervals, or for 20 seconds if that is longer.
    ///
    /// Default is 10 seconds.
    pub const fn with_keepalive_interval(mut self, keepalive_interval: Duration) -> Self {
        self.keepalive_interval = keepalive_interval;
        self
    }

    /// Sets the connect timeout.
    ///
    /// With the `native-tls` or `rustls-tls` feature, it bounds each TCP connect attempt, one per
    /// address the host resolves to, and separately the TLS handshake and websocket upgrade that
    /// follow. Without them, it bounds the whole connect. It applies to the initial connect as
    /// well as to every reconnect attempt. A connect that times out fails with a retryable
    /// transport error, so reconnects count it against the max number of retries.
    ///
    /// Default is 10 seconds.
    pub const fn with_connect_timeout(mut self, connect_timeout: Duration) -> Self {
        self.connect_timeout = connect_timeout;
        self
    }
}

impl IntoClientRequest for WsConnect {
    fn into_client_request(self) -> tungstenite::Result<tungstenite::handshake::client::Request> {
        let mut request: http::Request<()> = self.url.into_client_request()?;
        if let Some(auth) = self.auth {
            let mut auth_value = http::HeaderValue::from_str(&auth.to_string())?;
            auth_value.set_sensitive(true);

            request.headers_mut().insert(http::header::AUTHORIZATION, auth_value);
        }

        request.into_client_request()
    }
}

impl PubSubConnect for WsConnect {
    fn is_local(&self) -> bool {
        alloy_transport::utils::guess_local_url(&self.url)
    }

    async fn connect(&self) -> TransportResult<alloy_pubsub::ConnectionHandle> {
        #[cfg(any(feature = "aws-lc-rs", feature = "ring"))]
        install_default_crypto_provider();

        let request = self.clone().into_client_request();
        let req = request.map_err(TransportErrorKind::custom)?;
        #[cfg(any(feature = "native-tls", feature = "rustls-tls"))]
        let handshake = {
            let stream = connect_tcp(req.uri(), self.connect_timeout).await?;
            tokio_tungstenite::client_async_tls_with_config(req, stream, self.config, None)
        };
        // TLS can also be enabled on tokio-tungstenite directly, and only its own connect uses it
        // then. That connect tries the resolved addresses in turn under the single timeout.
        #[cfg(not(any(feature = "native-tls", feature = "rustls-tls")))]
        let handshake = tokio_tungstenite::connect_async_with_config(req, self.config, false);
        let (socket, _) = timeout(self.connect_timeout, handshake)
            .await
            .map_err(|_| {
                TransportErrorKind::custom_str(&format!(
                    "connecting timed out after {:?}",
                    self.connect_timeout
                ))
            })?
            .map_err(TransportErrorKind::custom)?;

        let (handle, interface) = alloy_pubsub::ConnectionHandle::new();
        let backend = WsBackend { socket, interface, keepalive_interval: self.keepalive_interval };

        backend.spawn();

        Ok(handle.with_max_retries(self.max_retries).with_retry_interval(self.retry_interval))
    }
}

/// Opens a TCP connection to the host of `uri`, trying the addresses it resolves to in turn.
///
/// Each address gets its own `connect_timeout`, so that an address that silently drops the
/// connection attempt does not use up the time of the addresses after it.
#[cfg(any(feature = "native-tls", feature = "rustls-tls"))]
async fn connect_tcp(uri: &http::Uri, connect_timeout: Duration) -> TransportResult<TcpStream> {
    let url_err = |err| TransportErrorKind::custom(tungstenite::Error::Url(err));
    let io_err = |err| TransportErrorKind::custom(tungstenite::Error::Io(err));
    let default_port = match uri.scheme_str() {
        Some("ws") => 80,
        Some("wss") => 443,
        _ => return Err(url_err(UrlError::UnsupportedUrlScheme)),
    };
    let host = uri.host().ok_or_else(|| url_err(UrlError::NoHostName))?;
    // IPv6 literals are bracketed in URLs, but not when resolved.
    let host = host.strip_prefix('[').and_then(|host| host.strip_suffix(']')).unwrap_or(host);
    let addrs =
        lookup_host((host, uri.port_u16().unwrap_or(default_port))).await.map_err(io_err)?;

    let mut last_err = None;
    for addr in addrs {
        match timeout(connect_timeout, TcpStream::connect(addr)).await {
            Ok(Ok(stream)) => return Ok(stream),
            Ok(Err(err)) => last_err = Some(io_err(err)),
            Err(_) => {
                last_err = Some(TransportErrorKind::custom_str(&format!(
                    "connecting to {addr} timed out after {connect_timeout:?}"
                )))
            }
        }
    }
    Err(last_err.unwrap_or_else(|| TransportErrorKind::custom_str("host resolved to no address")))
}

/// Install a default rustls crypto provider if none is set.
///
/// Required since rustls 0.23+ no longer auto-installs one.
#[cfg(any(feature = "aws-lc-rs", feature = "ring"))]
fn install_default_crypto_provider() {
    if rustls::crypto::CryptoProvider::get_default().is_some() {
        return;
    }
    #[cfg(feature = "aws-lc-rs")]
    let provider = rustls::crypto::aws_lc_rs::default_provider();
    #[cfg(all(feature = "ring", not(feature = "aws-lc-rs")))]
    let provider = rustls::crypto::ring::default_provider();
    // install_default returns Err if a concurrent caller raced us past the get_default check;
    // either provider is valid.
    let _ = rustls::crypto::CryptoProvider::install_default(provider);
}

impl WsBackend<TungsteniteStream> {
    /// Handle a message from the server.
    #[expect(clippy::result_unit_err)]
    pub fn handle(&mut self, msg: Message) -> Result<(), ()> {
        match msg {
            Message::Text(text) => self.handle_text(&text),
            Message::Close(frame) => {
                if frame.is_some() {
                    error!(?frame, "Received close frame with data");
                } else {
                    error!("WS server has gone away");
                }
                Err(())
            }
            Message::Binary(_) => {
                error!("Received binary message, expected text");
                Err(())
            }
            Message::Ping(_) | Message::Pong(_) | Message::Frame(_) => Ok(()),
        }
    }

    /// Send a message to the server.
    ///
    /// Fails with [`io::ErrorKind::TimedOut`] if writing the message makes no progress for two
    /// keepalive intervals, or for 20 seconds if that is longer.
    pub async fn send(&mut self, msg: Box<RawValue>) -> Result<(), tungstenite::Error> {
        self.write(Message::Text(String::from(Box::<str>::from(msg)).into())).await
    }

    /// Spawn a new backend task.
    pub fn spawn(mut self) {
        let fut = async move {
            let mut errored = false;
            let mut expecting_pong = false;
            // Whether data arrived since the last ping, even if its message is still incomplete.
            let mut received = false;
            let keepalive = sleep(self.keepalive_interval);
            tokio::pin!(keepalive);
            loop {
                // We bias the loop as follows
                // 1. New dispatch to server.
                // 2. Response or notification from server.
                // 3. Keepalive.
                // This prioritizes new dispatches over responses from the
                // server. Nothing else runs while the client saturates the task
                // with dispatches, but that's probably not a big deal. A ping
                // is sent only if nothing has been received from the server in
                // the keepalive interval. Outbound traffic must not postpone
                // it: writes keep succeeding on a half-open connection that
                // will never answer. Whatever was already received, such as a
                // pong held back by a burst of dispatches, is handled before
                // the keepalive checks for a missed pong. A pong can also be
                // queued behind a large message that is still arriving, so data
                // received since the ping counts as well. Writes are bounded,
                // since nothing else runs while one is pending.
                tokio::select! {
                    biased;
                    // we've received a new dispatch, so we send it via
                    // websocket. We handle new work before processing any
                    // responses from the server.
                    inst = self.interface.recv_from_frontend() => {
                        match inst {
                            Some(msg) => {
                                if let Err(err) = self.send(msg).await {
                                    error!(%err, "WS connection error");
                                    errored = true;
                                    break
                                }
                            },
                            // dispatcher has gone away, or shutdown was received
                            None => {
                                break
                            },
                        }
                    },
                    resp = poll_fn(|cx| {
                        // Being woken doesn't show that data arrived, since a
                        // write that can go on wakes the read as well.
                        let tcp = self.socket.get_ref().get_ref();
                        received |= tcp.readable().now_or_never().is_some();
                        self.socket.poll_next_unpin(cx)
                    }) => {
                        match resp {
                            Some(Ok(item)) => {
                                // Any message from the server shows the connection is alive.
                                expecting_pong = false;
                                keepalive.set(sleep(self.keepalive_interval));
                                errored = self.handle(item).is_err();
                                if errored { break }
                            },
                            Some(Err(err)) => {
                                error!(%err, "WS connection error");
                                errored = true;
                                break
                            }
                            None => {
                                error!("WS server has gone away");
                                errored = true;
                                break
                            },
                        }
                    }
                    // Send a ping to the server, if no messages have been
                    // received within the keepalive interval.
                    _ = &mut keepalive => {
                        // Still expecting a pong from the previous ping and
                        // no data arrived since, meaning connection is errored.
                        if expecting_pong && !received {
                            error!("WS server missed a pong");
                            errored = true;
                            break
                        }
                        // Reset the keepalive timer.
                        keepalive.set(sleep(self.keepalive_interval));
                        // Only data that arrives from now on shows that the
                        // server is still alive when the timer resolves again.
                        received = false;
                        // Data is still arriving, such as a large message the
                        // pong is queued behind, so keep waiting for it.
                        if expecting_pong {
                            continue
                        }
                        if let Err(err) = self.write(Message::Ping(Default::default())).await {
                            error!(%err, "WS connection error");
                            errored = true;
                            break
                        }
                        // Expecting to receive a pong before the next
                        // keepalive timer resolves.
                        expecting_pong = true;
                    }
                }
            }
            if errored {
                self.interface.close_with_error();
            }
        };
        fut.spawn_task()
    }

    /// Writes a message to the socket, giving up once it makes no progress for two keepalive
    /// intervals, or for [`MIN_WRITE_TIMEOUT`] if that is longer.
    ///
    /// Nothing is read and the keepalive doesn't run while a write is pending. Once a peer that
    /// stopped reading has filled the socket buffers, the write would otherwise only fail when the
    /// OS gives up on the connection. Bounding the whole write instead would fail a large message
    /// to a slow peer on every reconnect, since pending requests are replayed.
    async fn write(&mut self, msg: Message) -> Result<(), tungstenite::Error> {
        let limit = self.keepalive_interval.saturating_mul(2).max(MIN_WRITE_TIMEOUT);
        let progress = Arc::new(SocketWake::default());
        let waker = Waker::from(progress.clone());
        let mut send = self.socket.send(msg);
        let deadline = sleep(limit);
        tokio::pin!(deadline);
        poll_fn(|cx| {
            progress.task.register(cx.waker());
            if let Poll::Ready(res) = send.poll_unpin(&mut Context::from_waker(&waker)) {
                return Poll::Ready(res);
            }
            // The socket wakes the write when it can take more data again.
            if progress.woken.swap(false, Ordering::Relaxed) {
                deadline.set(sleep(limit));
            }
            ready!(deadline.as_mut().poll(cx));
            Poll::Ready(Err(io::Error::new(io::ErrorKind::TimedOut, "write timed out").into()))
        })
        .await
    }
}

/// Waker for a pending write that records whether the socket woke it.
#[derive(Default)]
struct SocketWake {
    task: AtomicWaker,
    woken: AtomicBool,
}

impl Wake for SocketWake {
    fn wake(self: Arc<Self>) {
        self.wake_by_ref();
    }

    fn wake_by_ref(self: &Arc<Self>) {
        self.woken.store(true, Ordering::Relaxed);
        self.task.wake();
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use alloy_json_rpc::{Id, Request};
    use alloy_pubsub::ConnectionHandle;
    use std::{net::SocketAddr, pin::Pin};
    use tokio::{
        io::{copy, sink, AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt, ReadBuf},
        net::{TcpListener, TcpSocket},
        sync::{mpsc, oneshot},
        time::{Instant, Sleep},
    };
    use tokio_tungstenite::MaybeTlsStream;

    #[test]
    fn auth_from_url() {
        for (url, auth) in [
            ("wss://user:pass@example.com/path", Some(Authorization::basic("user", "pass"))),
            ("ws://user@example.com", Some(Authorization::basic("user", ""))),
            ("wss://example.com/rpc", None),
            ("ws://localhost:8545", None),
        ] {
            let ws = WsConnect::new(url);
            assert_eq!(ws.url(), url);
            assert_eq!(ws.auth(), auth.as_ref(), "{url}");
        }
    }

    /// A server that completes the handshake and then stops reading looks alive to a client that
    /// keeps sending: writes land in socket buffers and no pong ever comes back. The keepalive
    /// must still notice the missing pong and reconnect.
    #[tokio::test]
    async fn missed_pong_detected_under_steady_outbound_traffic() {
        let (addr, mut accepted) = silent_server(false).await;
        let frontend = WsConnect::new(format!("ws://{addr}"))
            .with_keepalive_interval(Duration::from_millis(100))
            .into_service()
            .await
            .unwrap();
        accepted.recv().await.unwrap();

        // Dispatch requests more often than the keepalive interval.
        let sender = tokio::spawn(async move {
            let mut id = 0;
            loop {
                id += 1;
                let req = Request::new("eth_blockNumber", Id::Number(id), ()).serialize().unwrap();
                tokio::spawn(frontend.send(req));
                sleep(Duration::from_millis(20)).await;
            }
        });

        let reconnected = timeout(Duration::from_secs(2), accepted.recv()).await;
        sender.abort();
        assert!(
            matches!(reconnected, Ok(Some(()))),
            "a server that never answers pings must be detected as dead"
        );
    }

    /// A send waits if the socket is full, or if a burst used up the budget that tokio gives a
    /// task. The read is woken as well once the send can go on. That must not count as data from
    /// the server, or regular traffic keeps a dead connection alive.
    #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
    async fn missed_pong_detected_while_sends_wait() {
        // Single requests that exceed the send buffer, and bursts of small ones. The keepalive only
        // runs if they don't queue up. Larger requests take far longer on Linux, where the small
        // send buffer makes them wait for delayed ACKs.
        for (burst, len, every) in [(1, 64 * 1024, 100), (100, 1, 20)] {
            let (addr, mut accepted) = silent_server(true).await;
            let frontend = SmallSendBuffer { addr, keepalive_interval: Duration::from_millis(200) }
                .into_service()
                .await
                .unwrap();
            accepted.recv().await.unwrap();

            let sender = tokio::spawn(async move {
                let payload = "0".repeat(len);
                let mut ids = 0..;
                loop {
                    for id in ids.by_ref().take(burst) {
                        let req = Request::new("eth_call", Id::Number(id), [&payload]);
                        tokio::spawn(frontend.send(req.serialize().unwrap()));
                    }
                    sleep(Duration::from_millis(every)).await;
                }
            });

            let reconnected = timeout(Duration::from_secs(3), accepted.recv()).await;
            sender.abort();
            assert!(
                matches!(reconnected, Ok(Some(()))),
                "a server that never answers pings must be detected as dead"
            );
        }
    }

    /// A burst of dispatches that outlasts the keepalive interval delays reading the pong to the
    /// ping sent before it. That pong must be handled before the keepalive checks for a missed
    /// one, or a healthy connection is dropped.
    #[tokio::test]
    async fn pong_received_during_outbound_burst_keeps_connection() {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let (accepted_tx, mut accepted) = mpsc::unbounded_channel();
        let (start_reading, start_rx) = oneshot::channel::<()>();
        tokio::spawn(async move {
            let (stream, _) = listener.accept().await.unwrap();
            let mut ws = tokio_tungstenite::accept_async(stream).await.unwrap();
            let _ = accepted_tx.send(());
            tokio::spawn(async move {
                let _ = start_rx.await;
                // Reading lets tungstenite answer pings with pongs.
                while let Some(Ok(_)) = ws.next().await {}
            });
            // A reconnect means the connection was declared dead.
            let _ = listener.accept().await;
            let _ = accepted_tx.send(());
        });

        let keepalive = Duration::from_millis(500);
        let frontend = WsConnect::new(format!("ws://{addr}"))
            .with_keepalive_interval(keepalive)
            .into_service()
            .await
            .unwrap();
        accepted.recv().await.unwrap();

        // After the first ping, queue more than the socket buffers hold while the server isn't
        // reading, so dispatching stalls past the keepalive deadline.
        sleep(keepalive * 3 / 2).await;
        let payload = "0".repeat(32 * 1024);
        for id in 0..1024 {
            let req = Request::new("eth_call", Id::Number(id), [&payload]).serialize().unwrap();
            tokio::spawn(frontend.send(req));
        }
        sleep(keepalive).await;
        start_reading.send(()).unwrap();

        assert!(
            timeout(keepalive * 3, accepted.recv()).await.is_err(),
            "a connection whose pong arrived during a burst must not be dropped"
        );
    }

    #[test]
    fn explicit_auth_overrides_url_auth() {
        let ws =
            WsConnect::new("wss://user:pass@example.com").with_auth(Authorization::bearer("tok"));
        assert_eq!(ws.auth(), Some(&Authorization::bearer("tok")));
    }

    #[tokio::test]
    async fn connect_times_out_on_stalled_handshake() {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        // Accept the TCP connection but never answer the upgrade request.
        let server = tokio::spawn(async move {
            let (socket, _) = listener.accept().await.unwrap();
            std::future::pending::<()>().await;
            drop(socket);
        });

        let connect = WsConnect::new(format!("ws://{addr}"))
            .with_connect_timeout(Duration::from_millis(200))
            .into_service();
        let err = timeout(Duration::from_secs(30), connect)
            .await
            .expect("connect should time out instead of hanging")
            .unwrap_err();
        assert!(!err.as_transport_err().unwrap().is_non_retryable());
        assert_eq!(err.to_string(), "connecting timed out after 200ms");

        server.abort();
    }

    /// Once the socket buffers are full, a write to a server that stopped reading never completes,
    /// and the keepalive can't run while it is pending. The write must time out instead.
    #[tokio::test]
    async fn blocked_write_to_silent_server_times_out() {
        let (addr, _accepted) = silent_server(false).await;
        let mut backend = connect_backend(addr, Duration::from_millis(100)).await;

        // The paused clock skips ahead to the next timer once a write blocks.
        tokio::time::pause();
        let start = Instant::now();
        let err = timeout(MIN_WRITE_TIMEOUT * 10, async {
            loop {
                if let Err(err) = backend.send(payload(1024 * 1024)).await {
                    break err;
                }
            }
        })
        .await
        .expect("a write that never completes must time out");
        assert!(
            matches!(&err, tungstenite::Error::Io(err) if err.kind() == io::ErrorKind::TimedOut),
            "{err}"
        );
        assert!(start.elapsed() >= MIN_WRITE_TIMEOUT);
    }

    /// The socket can stay full for longer than two short keepalive intervals while a slow server
    /// reads. Failing the write would reconnect and replay it, timing out again on every
    /// connection.
    #[tokio::test]
    async fn slow_write_to_reading_server_is_not_timed_out() {
        // Several times what the socket buffers hold.
        const LEN: usize = 8 * 1024 * 1024;

        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let server = tokio::spawn(async move {
            let (stream, _) = listener.accept().await.unwrap();
            let mut stream = tokio_tungstenite::accept_async(stream).await.unwrap().into_inner();
            let mut buf = vec![0; 32 * 1024];
            let mut received = 0;
            while received < LEN {
                received += stream.read(&mut buf).await.unwrap();
                sleep(Duration::from_millis(5)).await;
            }
        });

        let mut backend = connect_backend(addr, Duration::from_millis(1)).await;
        backend.send(payload(LEN)).await.unwrap();
        server.await.unwrap();
    }

    /// A message that takes longer than two keepalive intervals to arrive holds back the pong
    /// queued behind it. The bytes still coming in show that the server is alive, so the
    /// connection must not be dropped.
    #[tokio::test]
    async fn slow_inbound_message_keeps_connection() {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let (sent_tx, sent) = oneshot::channel();
        tokio::spawn(async move {
            let (stream, _) = listener.accept().await.unwrap();
            let stream = SlowStream { inner: stream, next: Box::pin(sleep(Duration::ZERO)) };
            let ws = tokio_tungstenite::accept_async(stream).await.unwrap();
            let (mut sink, mut stream) = ws.split();
            // Reading lets tungstenite answer pings, with pongs that queue behind the message.
            tokio::spawn(async move { while let Some(Ok(_)) = stream.next().await {} });
            // Several times what the server writes in two intervals.
            let result = "0".repeat(8 * 1024 * 1024);
            let notification = format!(
                r#"{{"jsonrpc":"2.0","method":"eth_subscription","params":{{"subscription":"0x1","result":"{result}"}}}}"#
            );
            // Fails if the client drops the connection before it has the whole message.
            let _ = sent_tx.send(sink.send(Message::Text(notification.into())).await.is_ok());
        });

        let _frontend = WsConnect::new(format!("ws://{addr}"))
            .with_keepalive_interval(Duration::from_millis(100))
            .into_service()
            .await
            .unwrap();

        assert_eq!(
            timeout(Duration::from_secs(10), sent).await,
            Ok(Ok(true)),
            "a connection that keeps receiving must not be dropped"
        );
    }

    /// Data that arrives while a request is being sent shows that the server is alive as well. It
    /// must still count when the request is through and the keepalive checks for a missed pong.
    #[tokio::test]
    async fn data_received_during_send_keeps_connection() {
        // More than the socket buffers hold.
        const LEN: usize = 2 * 1024 * 1024;

        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let keepalive = Duration::from_millis(400);
        let connect = SmallSendBuffer { addr, keepalive_interval: keepalive };
        let accept = async {
            let (stream, _) = listener.accept().await.unwrap();
            tokio_tungstenite::accept_async(stream).await.unwrap().into_inner()
        };
        let (frontend, mut server) = tokio::join!(connect.into_service(), accept);
        let frontend = frontend.unwrap();
        let req = Request::new("eth_call", Id::Number(1), ["0".repeat(LEN)]).serialize().unwrap();

        // After the first ping, send a request that the server only reads once the pong is overdue.
        sleep(keepalive * 5 / 4).await;
        tokio::spawn(frontend.send(req));
        sleep(keepalive / 4).await;
        // The first byte of a text message.
        server.write_all(&[0x81]).await.unwrap();
        sleep(keepalive * 3 / 4).await;
        server.read_exact(&mut vec![0; LEN]).await.unwrap();

        // Nothing else arrives, so only watch until well before the next check. Windows takes the
        // whole request at once, which leaves less time until then.
        assert!(
            timeout(keepalive / 4, listener.accept()).await.is_err(),
            "a connection that received data during a send must not be dropped"
        );
    }

    /// Writes at most 32 KiB every 5ms, a slow server that is still alive.
    struct SlowStream {
        inner: TcpStream,
        next: Pin<Box<Sleep>>,
    }

    impl AsyncRead for SlowStream {
        fn poll_read(
            mut self: Pin<&mut Self>,
            cx: &mut Context<'_>,
            buf: &mut ReadBuf<'_>,
        ) -> Poll<io::Result<()>> {
            Pin::new(&mut self.inner).poll_read(cx, buf)
        }
    }

    impl AsyncWrite for SlowStream {
        fn poll_write(
            mut self: Pin<&mut Self>,
            cx: &mut Context<'_>,
            buf: &[u8],
        ) -> Poll<io::Result<usize>> {
            ready!(self.next.as_mut().poll(cx));
            let len = buf.len().min(32 * 1024);
            let written = ready!(Pin::new(&mut self.inner).poll_write(cx, &buf[..len]))?;
            self.next.set(sleep(Duration::from_millis(5)));
            Poll::Ready(Ok(written))
        }

        fn poll_flush(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<io::Result<()>> {
            Pin::new(&mut self.inner).poll_flush(cx)
        }

        fn poll_shutdown(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<io::Result<()>> {
            Pin::new(&mut self.inner).poll_shutdown(cx)
        }
    }

    /// Connects a backend without spawning its task, for tests that write to it directly.
    async fn connect_backend(
        addr: SocketAddr,
        keepalive_interval: Duration,
    ) -> WsBackend<TungsteniteStream> {
        let (socket, _) = tokio_tungstenite::connect_async(format!("ws://{addr}")).await.unwrap();
        let (_, interface) = alloy_pubsub::ConnectionHandle::new();
        WsBackend::from_socket(socket, interface, keepalive_interval)
    }

    /// Connects with a small send buffer, so that large requests wait for the server to read.
    struct SmallSendBuffer {
        addr: SocketAddr,
        keepalive_interval: Duration,
    }

    impl PubSubConnect for SmallSendBuffer {
        fn is_local(&self) -> bool {
            true
        }

        async fn connect(&self) -> TransportResult<ConnectionHandle> {
            let tcp = TcpSocket::new_v4().unwrap();
            tcp.set_send_buffer_size(16 * 1024).unwrap();
            let stream = MaybeTlsStream::Plain(tcp.connect(self.addr).await.unwrap());
            let url = format!("ws://{}", self.addr);
            let (socket, _) = tokio_tungstenite::client_async(url, stream).await.unwrap();
            let (handle, interface) = ConnectionHandle::new();
            WsBackend::from_socket(socket, interface, self.keepalive_interval).spawn();
            Ok(handle)
        }
    }

    /// Returns a message of at least `len` bytes.
    fn payload(len: usize) -> Box<RawValue> {
        serde_json::value::to_raw_value(&"0".repeat(len)).unwrap()
    }

    /// Spawns a server that completes the handshake and then never answers. It keeps reading from
    /// the socket only if `reads` is set.
    ///
    /// Returns its address and a receiver notified on every accepted connection.
    async fn silent_server(reads: bool) -> (SocketAddr, mpsc::UnboundedReceiver<()>) {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let (accepted_tx, accepted) = mpsc::unbounded_channel();
        tokio::spawn(async move {
            let mut silent = Vec::new();
            loop {
                let (stream, _) = listener.accept().await.unwrap();
                let ws = tokio_tungstenite::accept_async(stream).await.unwrap();
                let mut stream = ws.into_inner();
                if reads {
                    tokio::spawn(async move { copy(&mut stream, &mut sink()).await });
                } else {
                    // Hold the socket open without ever reading from it.
                    silent.push(stream);
                }
                let _ = accepted_tx.send(());
            }
        });
        (addr, accepted)
    }

    #[test]
    fn debug_redacts_url_credentials() {
        let debug = format!("{:?}", WsConnect::new("wss://user:pass@example.com/rpc"));
        assert!(debug.starts_with(
            r#"WsConnect { url: "wss://redacted:redacted@example.com/rpc", auth: Some(Basic(<redacted>))"#
        ), "{debug}");
        let debug = format!("{:?}", WsConnect::new("wss://user:pass@[bad"));
        assert!(debug.starts_with("WsConnect { url: <redacted>, auth: None"), "{debug}");
    }
}
