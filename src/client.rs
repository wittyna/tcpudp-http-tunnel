use std::{
    future::Future,
    io,
    path::PathBuf,
    pin::Pin,
    sync::{
        Arc,
        atomic::{AtomicBool, AtomicUsize, Ordering},
    },
    task::{Context as TaskContext, Poll},
    time::{Duration, Instant},
};

use anyhow::{Context, Result, bail, ensure};
use hyper::{
    Method, Request, Version,
    client::conn::{http1, http2},
    header,
};
use hyper_util::rt::{TokioExecutor, TokioIo, TokioTimer};
use rustls::pki_types::ServerName;
use tokio::{
    io::{AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt, ReadBuf},
    sync::{Mutex, oneshot},
    time::timeout,
};
use tokio_rustls::TlsConnector;
use tokio_util::sync::{CancellationToken, DropGuard};
use tracing::{debug, info};
use url::{Host, Url};

use crate::stream::{self, BodyReader, BodyWriter, WireBody};
use crate::tuning::Tuning;
use crate::{
    BoxTransport, Protocol, TransportMode, TunnelTransport, auth_header, websocket, webtransport,
};

type H2Sender = http2::SendRequest<WireBody>;
const H1_CACHE_DURATION: Duration = Duration::from_secs(60);

#[derive(Clone)]
pub struct ClientConfig {
    pub server: String,
    pub protocol: Protocol,
    pub ca_cert: Option<PathBuf>,
    pub token: Option<String>,
    pub connect_timeout: Duration,
    pub tuning: Tuning,
    /// Independent HTTP/2 sessions, opened lazily and selected round-robin.
    pub h2_connections: usize,
    pub transport: TransportMode,
    /// Framed transport selection; HTTP CONNECT library callers use Http.
    pub tunnel_transport: TunnelTransport,
    /// Stable, non-secret routing identifier for control/data backend affinity.
    pub routing_key: Option<String>,
    pub max_connections: usize,
    pub heartbeat: Duration,
    pub peer_timeout: Duration,
    pub udp_queue_capacity: usize,
}

impl ClientConfig {
    pub fn new(server: impl Into<String>) -> Self {
        Self {
            server: server.into(),
            protocol: Protocol::Auto,
            ca_cert: None,
            token: None,
            connect_timeout: Duration::from_secs(10),
            tuning: Tuning::default(),
            h2_connections: 1,
            transport: TransportMode::Auto,
            tunnel_transport: TunnelTransport::Http,
            routing_key: None,
            max_connections: 1024,
            heartbeat: Duration::from_secs(15),
            peer_timeout: Duration::from_secs(90),
            udp_queue_capacity: 32,
        }
    }
}

#[derive(Clone)]
struct Endpoint {
    host: String,
    port: u16,
    authority: String,
    tls: bool,
    uri: hyper::Uri,
    streaming: bool,
    websocket_url: bool,
}

impl Endpoint {
    fn parse(value: &str) -> Result<Self> {
        let mut url = Url::parse(value).context("invalid server URL")?;
        ensure!(
            matches!(url.scheme(), "http" | "https" | "ws" | "wss"),
            "server URL must use HTTP(S) or WS(S)"
        );
        ensure!(
            url.username().is_empty() && url.password().is_none(),
            "credentials in server URL are unsupported; use --token"
        );
        ensure!(
            url.fragment().is_none(),
            "server URL must not contain a fragment"
        );
        let host = url.host().context("server URL has no host")?;
        let (host, authority_host) = match host {
            Host::Domain(host) => (host.to_owned(), host.to_owned()),
            Host::Ipv4(ip) => (ip.to_string(), ip.to_string()),
            Host::Ipv6(ip) => (ip.to_string(), format!("[{ip}]")),
        };
        let port = url
            .port_or_known_default()
            .context("server URL has no port")?;
        let websocket_url = matches!(url.scheme(), "ws" | "wss");
        let tls = matches!(url.scheme(), "https" | "wss");
        url.set_scheme(if tls { "https" } else { "http" })
            .map_err(|_| anyhow::anyhow!("invalid URL scheme"))?;
        Ok(Self {
            websocket_url,
            host,
            port,
            authority: format!("{authority_host}:{port}"),
            tls,
            uri: url.as_str().parse().context("invalid HTTP server URI")?,
            streaming: url.path() != "/" || url.query().is_some(),
        })
    }
}

enum Pool {
    Empty,
    H2(H2Sender),
    H1 { until: Instant },
}

#[derive(Clone, Copy)]
enum WsSupport {
    Unknown,
    Available,
    HttpUntil(Instant),
}

struct Inner {
    config: ClientConfig,
    endpoint: Endpoint,
    authorization: Option<header::HeaderValue>,
    tls: Arc<rustls::ClientConfig>,
    tls_h1: Arc<rustls::ClientConfig>,
    pools: Vec<Mutex<Pool>>,
    upload_pools: Vec<Mutex<Pool>>,
    next_upload_pool: AtomicUsize,
    next_pool: AtomicUsize,
    shutdown: CancellationToken,
    ws_support: std::sync::Mutex<WsSupport>,
    ws_probe: Mutex<()>,
    ws_logged: AtomicBool,
    quic_config: Option<wtransport::quinn::ClientConfig>,
    webtransport: Option<webtransport::Pool>,
}

impl Drop for Inner {
    fn drop(&mut self) {
        self.shutdown.cancel();
        if let Some(pool) = &self.webtransport {
            pool.close();
        }
    }
}

/// Clone this client to share HTTP/2 connection pools across independent tunnels.
/// Tunnels retain the shared client. Call `close` to cancel all of its tunnels.
#[derive(Clone)]
pub struct Client {
    inner: Arc<Inner>,
}

pub struct Tunnel {
    pub io: TunnelIo,
    pub protocol: Version,
    pub websocket: bool,
}

/// A duplex TCP-like stream. Cancellation wakes pending reads and writes in both
/// HTTP versions, including HTTP/1.1 sockets whose CONNECT driver has exited.
pub struct TunnelIo {
    inner: BoxTransport,
    read_cancelled: Pin<Box<dyn Future<Output = ()> + Send>>,
    write_cancelled: Pin<Box<dyn Future<Output = ()> + Send>>,
    closed: bool,
    _owner: Arc<Inner>,
}

impl TunnelIo {
    pub(crate) fn datagrams(&mut self) -> Option<webtransport::Datagrams> {
        webtransport::take_datagrams(&mut self.inner)
    }

    fn check_cancelled(&mut self, cx: &mut TaskContext<'_>, writing: bool) -> io::Result<()> {
        // Read and write halves can be polled by separate tasks. Each direction
        // needs its own cancellation waiter so neither overwrites the other's waker.
        let waiter = if writing {
            &mut self.write_cancelled
        } else {
            &mut self.read_cancelled
        };
        if self.closed || waiter.as_mut().poll(cx).is_ready() {
            self.closed = true;
            Err(io::Error::new(
                io::ErrorKind::ConnectionAborted,
                "tunnel client is closed",
            ))
        } else {
            Ok(())
        }
    }
}

impl AsyncRead for TunnelIo {
    fn poll_read(
        mut self: Pin<&mut Self>,
        cx: &mut TaskContext<'_>,
        buf: &mut ReadBuf<'_>,
    ) -> Poll<io::Result<()>> {
        self.check_cancelled(cx, false)?;
        Pin::new(&mut self.inner).poll_read(cx, buf)
    }
}

impl AsyncWrite for TunnelIo {
    fn poll_write(
        mut self: Pin<&mut Self>,
        cx: &mut TaskContext<'_>,
        buf: &[u8],
    ) -> Poll<io::Result<usize>> {
        self.check_cancelled(cx, true)?;
        Pin::new(&mut self.inner).poll_write(cx, buf)
    }

    fn poll_flush(mut self: Pin<&mut Self>, cx: &mut TaskContext<'_>) -> Poll<io::Result<()>> {
        self.check_cancelled(cx, true)?;
        Pin::new(&mut self.inner).poll_flush(cx)
    }

    fn poll_shutdown(mut self: Pin<&mut Self>, cx: &mut TaskContext<'_>) -> Poll<io::Result<()>> {
        self.check_cancelled(cx, true)?;
        Pin::new(&mut self.inner).poll_shutdown(cx)
    }
}

enum Connection {
    H2(H2Sender),
    H1(BoxTransport),
}

impl Client {
    pub fn new(config: ClientConfig) -> Result<Self> {
        Self::new_with_tls_loader(config, |config| {
            crate::tls::client_config(config.ca_cert.as_deref(), config.protocol)
        })
    }

    /// Use the already accepted TLS snapshot without reading the CA path again.
    pub(crate) fn new_with_tls(
        config: ClientConfig,
        tls: Arc<rustls::ClientConfig>,
    ) -> Result<Self> {
        Self::new_with_tls_loader(config, |_| Ok(tls))
    }

    fn new_with_tls_loader(
        mut config: ClientConfig,
        load_tls: impl FnOnce(&ClientConfig) -> Result<Arc<rustls::ClientConfig>>,
    ) -> Result<Self> {
        config.tuning.validate()?;
        ensure!(
            (1..=64).contains(&config.h2_connections),
            "h2-connections must be between 1 and 64"
        );
        ensure!(
            !config.connect_timeout.is_zero(),
            "connect timeout must be positive"
        );
        let mut endpoint = Endpoint::parse(&config.server)?;
        if endpoint.websocket_url {
            ensure!(
                matches!(
                    config.tunnel_transport,
                    TunnelTransport::Auto | TunnelTransport::Ws
                ),
                "WS(S) URL requires auto or WebSocket transport"
            );
            config.tunnel_transport = TunnelTransport::Ws;
        }
        ensure!(
            config.tunnel_transport == TunnelTransport::Http
                || config.transport == TransportMode::Stream,
            "WebSocket/WebTransport selection requires the unified framed protocol"
        );
        match config.transport {
            TransportMode::Connect => {
                ensure!(
                    !endpoint.streaming,
                    "CONNECT cannot route by path/query; use --transport stream"
                );
            }
            TransportMode::Stream => endpoint.streaming = true,
            TransportMode::Auto => {}
        }
        ensure!(
            endpoint.tls || config.ca_cert.is_none(),
            "--ca-cert requires an https:// server"
        );
        ensure!(
            config.tunnel_transport != TunnelTransport::Webtransport || endpoint.tls,
            "WebTransport requires HTTPS"
        );
        ensure!(
            (1..=100_000).contains(&config.max_connections),
            "max_connections must be 1..100000"
        );
        ensure!(
            (1..=1024).contains(&config.udp_queue_capacity),
            "udp_queue_capacity must be 1..1024"
        );
        let authorization = auth_header(config.token.as_deref())?;
        let tls = load_tls(&config)?;
        let mut tls_h1 = (*tls).clone();
        tls_h1.alpn_protocols = Protocol::Http1.alpn();
        let quic = if endpoint.tls
            && matches!(
                config.tunnel_transport,
                TunnelTransport::Auto | TunnelTransport::Webtransport
            ) {
            Some(webtransport::client_config(&tls, &config)?)
        } else {
            None
        };
        Ok(Self::from_validated(
            config,
            endpoint,
            authorization,
            tls,
            Arc::new(tls_h1),
            quic,
        ))
    }

    /// Fresh connection pools using the last accepted immutable TLS/config state.
    /// A supervisor restart must not read uncommitted certificate files from disk.
    pub(crate) fn fresh(&self) -> Self {
        Self::from_validated(
            self.inner.config.clone(),
            self.inner.endpoint.clone(),
            self.inner.authorization.clone(),
            self.inner.tls.clone(),
            self.inner.tls_h1.clone(),
            self.inner.quic_config.clone(),
        )
    }
    fn from_validated(
        config: ClientConfig,
        endpoint: Endpoint,
        authorization: Option<header::HeaderValue>,
        tls: Arc<rustls::ClientConfig>,
        tls_h1: Arc<rustls::ClientConfig>,
        quic_config: Option<wtransport::quinn::ClientConfig>,
    ) -> Self {
        let pools = (0..config.h2_connections)
            .map(|_| Mutex::new(Pool::Empty))
            .collect();
        Self {
            inner: Arc::new(Inner {
                upload_pools: (0..config.h2_connections)
                    .map(|_| Mutex::new(Pool::Empty))
                    .collect(),
                next_upload_pool: AtomicUsize::new(0),
                webtransport: quic_config
                    .clone()
                    .map(|q| webtransport::Pool::new(q, config.udp_queue_capacity)),
                quic_config,
                config,
                endpoint,
                authorization,
                tls,
                tls_h1,
                pools,
                next_pool: AtomicUsize::new(0),
                shutdown: CancellationToken::new(),
                ws_support: std::sync::Mutex::new(WsSupport::Unknown),
                ws_probe: Mutex::new(()),
                ws_logged: AtomicBool::new(false),
            }),
        }
    }

    pub fn close(&self) {
        self.inner.shutdown.cancel();
        if let Some(pool) = &self.inner.webtransport {
            pool.close();
        }
    }

    pub(crate) fn reset_webtransport(&self) {
        if let Some(pool) = &self.inner.webtransport {
            pool.reset();
        }
    }

    /// Open a tunnel without sending application bytes before its handshake succeeds.
    pub async fn connect(&self) -> Result<Tunnel> {
        tokio::select! {
            biased;
            _ = self.inner.shutdown.cancelled() => bail!("client is closed"),
            result = self.connect_inner() => result,
        }
    }

    async fn connect_inner(&self) -> Result<Tunnel> {
        if let Some(tunnel) = self.select_websocket().await? {
            return Ok(tunnel);
        }
        if let Some(pool) = &self.inner.webtransport {
            let required = self.inner.config.tunnel_transport == TunnelTransport::Webtransport;
            let budget = if required {
                self.inner.config.connect_timeout
            } else {
                (self.inner.config.connect_timeout / 4).min(Duration::from_millis(750))
            };
            if let Some(io) = pool
                .open(
                    &self.inner.endpoint.uri.to_string(),
                    self.inner.config.token.as_deref(),
                    budget,
                    required,
                )
                .await?
            {
                return Ok(Tunnel {
                    protocol: Version::HTTP_3,
                    websocket: false,
                    io: TunnelIo {
                        inner: io,
                        read_cancelled: Box::pin(self.inner.shutdown.clone().cancelled_owned()),
                        write_cancelled: Box::pin(self.inner.shutdown.clone().cancelled_owned()),
                        closed: false,
                        _owner: self.inner.clone(),
                    },
                });
            }
        }
        self.connect_http().await
    }

    async fn select_websocket(&self) -> Result<Option<Tunnel>> {
        let mode = self.inner.config.tunnel_transport;
        if !matches!(mode, TunnelTransport::Auto | TunnelTransport::Ws) {
            return Ok(None);
        }
        let budget = if mode == TunnelTransport::Ws {
            self.inner.config.connect_timeout
        } else {
            // Discovery must leave room inside the runtime's total setup
            // deadline for HTTP fallback, mutual authentication and routing.
            (self.inner.config.connect_timeout / 2).min(Duration::from_secs(2))
        };
        // Only capability discovery is serialized. Once WS is known to work,
        // each tunnel handshakes independently. Dropping a cancelled probe also
        // drops this guard, allowing another caller to discover the capability.
        let mut probe = None;
        if mode == TunnelTransport::Auto {
            let support = *self.inner.ws_support.lock().unwrap();
            match support {
                WsSupport::HttpUntil(until) if until > Instant::now() => return Ok(None),
                WsSupport::Available => {}
                WsSupport::HttpUntil(_) => {
                    // HTTP was already selected. One caller retries WS after
                    // expiry; concurrent callers keep using HTTP immediately.
                    // No detached probe or unused application stream is opened.
                    let Ok(guard) = self.inner.ws_probe.try_lock() else {
                        return Ok(None);
                    };
                    probe = Some(guard);
                }
                WsSupport::Unknown => {
                    probe = Some(
                        timeout(
                            // Allow the active probe's full budget before a
                            // waiter's own connection budget. Equal deadlines
                            // would race when connect_timeout is <= two seconds.
                            self.inner.config.connect_timeout.saturating_add(budget),
                            self.inner.ws_probe.lock(),
                        )
                        .await
                        .context("timed out waiting for WebSocket capability probe")?,
                    );
                }
            }
            if probe.is_some() {
                let support = *self.inner.ws_support.lock().unwrap();
                match support {
                    WsSupport::HttpUntil(until) if until > Instant::now() => return Ok(None),
                    WsSupport::Available => drop(probe.take()),
                    _ => {}
                }
            }
        }
        {
            match timeout(budget, self.connect_websocket()).await {
                Ok(Ok(Some(tunnel))) => {
                    if probe.is_some() {
                        *self.inner.ws_support.lock().unwrap() = WsSupport::Available;
                    }
                    return Ok(Some(tunnel));
                }
                Ok(Err(error)) => return Err(error),
                Ok(Ok(None)) if mode == TunnelTransport::Ws => {
                    bail!("server/proxy does not support the required WebSocket tunnel")
                }
                Err(_) if mode == TunnelTransport::Ws => bail!("WebSocket handshake timed out"),
                _ => {
                    let mut support = self.inner.ws_support.lock().unwrap();
                    // A late failure from an already running WS attempt must
                    // not keep extending the retry deadline or duplicate logs.
                    if !matches!(*support, WsSupport::HttpUntil(until) if until > Instant::now()) {
                        *support = WsSupport::HttpUntil(Instant::now() + H1_CACHE_DURATION);
                        info!(
                            "WebSocket unavailable; trying remaining transports (WS retry in 60s)"
                        );
                    }
                }
            }
        }
        Ok(None)
    }

    async fn connect_http(&self) -> Result<Tunnel> {
        let connection = self.connection(false).await?;
        if self.inner.endpoint.streaming {
            return timeout(
                self.inner.config.connect_timeout,
                self.connect_stream(connection),
            )
            .await
            .context("path tunnel setup timed out")?;
        }
        timeout(self.inner.config.connect_timeout, async {
            let mut request = Request::builder()
                .method(Method::CONNECT)
                .uri(&self.inner.endpoint.authority)
                .header(header::HOST, &self.inner.endpoint.authority)
                .body(WireBody::empty())?;
            if let Some(authorization) = &self.inner.authorization {
                request
                    .headers_mut()
                    .insert(header::AUTHORIZATION, authorization.clone());
            }
            let mut h1_guard = None;
            let mut response = match connection {
                Connection::H2(mut sender) => {
                    *request.version_mut() = Version::HTTP_2;
                    // The URI supplies :authority; a duplicate Host is rejected by Nginx.
                    request.headers_mut().remove(header::HOST);
                    sender
                        .ready()
                        .await
                        .context("HTTP/2 connection closed before CONNECT")?;
                    sender
                        .send_request(request)
                        .await
                        .context("HTTP/2 CONNECT failed")?
                }
                Connection::H1(transport) => {
                    let (mut sender, connection) =
                        http1::handshake(TokioIo::new(transport)).await?;
                    let shutdown = self.inner.shutdown.child_token();
                    h1_guard = Some(shutdown.clone().drop_guard());
                    tokio::spawn(async move {
                        tokio::select! {
                            biased;
                            _ = shutdown.cancelled() => {},
                            result = connection.with_upgrades() => {
                                if let Err(error) = result {
                                    debug!(%error, "HTTP/1.1 connection ended");
                                }
                            }
                        }
                    });
                    sender
                        .send_request(request)
                        .await
                        .context("HTTP/1.1 CONNECT failed")?
                }
            };
            let status = response.status();
            ensure!(status.is_success(), "CONNECT rejected with {status}");
            let protocol = response.version();
            let upgraded = hyper::upgrade::on(&mut response)
                .await
                .context("CONNECT upgrade failed")?;
            if let Some(guard) = h1_guard {
                guard.disarm();
            }
            debug!(?protocol, "tunnel established");
            Ok(Tunnel {
                websocket: false,
                io: TunnelIo {
                    inner: Box::new(TokioIo::new(upgraded)),
                    read_cancelled: Box::pin(self.inner.shutdown.clone().cancelled_owned()),
                    write_cancelled: Box::pin(self.inner.shutdown.clone().cancelled_owned()),
                    closed: false,
                    _owner: self.inner.clone(),
                },
                protocol,
            })
        })
        .await
        .context("CONNECT timed out")?
    }

    async fn connect_websocket(&self) -> Result<Option<Tunnel>> {
        use tokio_tungstenite::tungstenite::{Error, client::IntoClientRequest};
        // TLS stays verified, and never falls back from WSS to plaintext.
        let (transport, _) = match self.transport(Protocol::Http1).await {
            Ok(value) => value,
            Err(error) => {
                // An HTTP/2-only TLS peer can reject the WS HTTP/1.1 ALPN offer.
                let no_alpn = error
                    .chain()
                    .any(|cause| cause.to_string().contains("NoApplicationProtocol"));
                if no_alpn {
                    return Ok(None);
                }
                // A WebTransport-only endpoint has no TCP listener. Failure to
                // establish TCP is a capability miss in auto mode; certificate
                // verification and authenticated HTTP errors remain fatal.
                if self.inner.config.tunnel_transport == TunnelTransport::Auto
                    && error.chain().any(|cause| {
                        cause.downcast_ref::<io::Error>().is_some_and(|error| {
                            matches!(
                                error.kind(),
                                io::ErrorKind::ConnectionRefused
                                    | io::ErrorKind::ConnectionReset
                                    | io::ErrorKind::TimedOut
                                    | io::ErrorKind::NetworkUnreachable
                                    | io::ErrorKind::HostUnreachable
                            )
                        })
                    })
                {
                    return Ok(None);
                }
                return Err(error);
            }
        };
        let mut url = Url::parse(&self.inner.endpoint.uri.to_string())?;
        url.set_scheme(if self.inner.endpoint.tls { "wss" } else { "ws" })
            .map_err(|_| anyhow::anyhow!("invalid WS URL"))?;
        let mut request = url.as_str().into_client_request()?;
        request
            .headers_mut()
            .insert("sec-websocket-protocol", websocket::SUBPROTOCOL.parse()?);
        if let Some(value) = &self.inner.authorization {
            request
                .headers_mut()
                .insert(header::AUTHORIZATION, value.clone());
        }
        if let Some(value) = &self.inner.config.routing_key {
            request
                .headers_mut()
                .insert("x-tunnel-client", value.parse()?);
        }
        let (socket, response) = match tokio_tungstenite::client_async_with_config(
            request,
            transport,
            Some(websocket::config()),
        )
        .await
        {
            Ok(value) => value,
            Err(Error::Http(response))
                if matches!(
                    response.status().as_u16(),
                    200 | 400 | 404 | 405 | 426 | 501 | 505
                ) =>
            {
                return Ok(None);
            }
            Err(Error::Io(error))
                if matches!(
                    error.kind(),
                    io::ErrorKind::UnexpectedEof
                        | io::ErrorKind::ConnectionReset
                        | io::ErrorKind::BrokenPipe
                ) =>
            {
                return Ok(None);
            }
            Err(Error::Protocol(
                tokio_tungstenite::tungstenite::error::ProtocolError::HandshakeIncomplete
                | tokio_tungstenite::tungstenite::error::ProtocolError::HttparseError(_),
            )) => return Ok(None),
            // Do not hide auth failures, overload, invalid 101 proofs or invalid subprotocols.
            Err(error) => return Err(error).context("WebSocket handshake rejected"),
        };
        ensure!(
            response
                .headers()
                .get("sec-websocket-protocol")
                .is_some_and(|value| value == websocket::SUBPROTOCOL),
            "server did not select the tunnel WebSocket subprotocol"
        );
        if !self.inner.ws_logged.swap(true, Ordering::Relaxed) {
            info!(
                secure = self.inner.endpoint.tls,
                "using WebSocket; each tunnel has one duplex connection"
            );
        }
        Ok(Some(Tunnel {
            protocol: Version::HTTP_11,
            websocket: true,
            io: TunnelIo {
                inner: Box::new(websocket::WebSocketIo::new(socket)),
                read_cancelled: Box::pin(self.inner.shutdown.clone().cancelled_owned()),
                write_cancelled: Box::pin(self.inner.shutdown.clone().cancelled_owned()),
                closed: false,
                _owner: self.inner.clone(),
            },
        }))
    }

    async fn connection(&self, upload: bool) -> Result<Connection> {
        if self.inner.config.protocol == Protocol::Http1 {
            return Ok(Connection::H1(self.transport(Protocol::Http1).await?.0));
        }
        // Serialize only session creation, never CONNECT requests or data transfer.
        let (pools, next) = if upload {
            (&self.inner.upload_pools, &self.inner.next_upload_pool)
        } else {
            (&self.inner.pools, &self.inner.next_pool)
        };
        let index = next.fetch_add(1, Ordering::Relaxed) % pools.len();
        let mut pool = timeout(self.inner.config.connect_timeout, pools[index].lock())
            .await
            .context("timed out waiting for HTTP session negotiation")?;
        match &*pool {
            Pool::H2(sender) if !sender.is_closed() => return Ok(Connection::H2(sender.clone())),
            Pool::H1 { until } if *until > Instant::now() => {
                drop(pool);
                return Ok(Connection::H1(self.transport(Protocol::Http1).await?.0));
            }
            _ => {}
        }
        *pool = Pool::Empty;
        let selected = if self.inner.endpoint.tls {
            let (transport, protocol) = self.transport(self.inner.config.protocol).await?;
            match protocol {
                Protocol::Http2 => Connection::H2(self.http2(transport).await?),
                Protocol::Http1 => Connection::H1(transport),
                Protocol::Auto => unreachable!(),
            }
        } else {
            let h2 = async {
                let (transport, _) = self.transport(Protocol::Http2).await?;
                self.http2(transport).await
            }
            .await;
            match h2 {
                Ok(sender) => Connection::H2(sender),
                Err(error) if self.inner.config.protocol == Protocol::Auto => {
                    info!(error = %format!("{error:#}"), "h2c negotiation failed; trying HTTP/1.1");
                    Connection::H1(self.transport(Protocol::Http1).await?.0)
                }
                Err(error) => return Err(error).context("HTTP/2 is required; fallback disabled"),
            }
        };
        match &selected {
            Connection::H2(sender) => {
                info!("using HTTP/2; tunnels share this connection");
                *pool = Pool::H2(sender.clone());
            }
            Connection::H1(_) => {
                info!("using HTTP/1.1; each tunnel uses its own connection");
                *pool = Pool::H1 {
                    until: Instant::now() + H1_CACHE_DURATION,
                };
            }
        }
        Ok(selected)
    }

    async fn transport(&self, protocol: Protocol) -> Result<(BoxTransport, Protocol)> {
        timeout(self.inner.config.connect_timeout, async {
            let stream =
                crate::connect::tcp((self.inner.endpoint.host.as_str(), self.inner.endpoint.port))
                    .await
                    .context("connect to tunnel server")?;
            stream.set_nodelay(true)?;
            if !self.inner.endpoint.tls {
                return Ok((Box::new(stream) as BoxTransport, protocol));
            }
            let tls = if protocol == Protocol::Http1 {
                self.inner.tls_h1.clone()
            } else {
                self.inner.tls.clone()
            };
            let server_name = ServerName::try_from(self.inner.endpoint.host.clone())
                .context("invalid TLS server name")?;
            let tls = TlsConnector::from(tls)
                .connect(server_name, stream)
                .await
                .context("TLS handshake/certificate validation failed")?;
            let selected = match tls.get_ref().1.alpn_protocol() {
                Some(b"h2") if protocol != Protocol::Http1 => Protocol::Http2,
                Some(b"http/1.1") if protocol != Protocol::Http2 => Protocol::Http1,
                None if protocol != Protocol::Http2 => Protocol::Http1,
                negotiated => {
                    bail!("server did not negotiate the required ALPN protocol: {negotiated:?}")
                }
            };
            Ok((Box::new(tls) as BoxTransport, selected))
        })
        .await
        .context("server connection/TLS negotiation timed out")?
    }

    async fn http2(&self, transport: BoxTransport) -> Result<H2Sender> {
        timeout(self.inner.config.connect_timeout, async {
            let mut builder = http2::Builder::new(TokioExecutor::new());
            let tuning = &self.inner.config.tuning;
            builder
                .initial_stream_window_size(tuning.h2_stream_window)
                .initial_connection_window_size(tuning.h2_connection_window)
                .max_frame_size(tuning.h2_max_frame_size)
                .adaptive_window(tuning.h2_adaptive_window)
                .timer(TokioTimer::new())
                .keep_alive_interval(Duration::from_secs(30))
                .keep_alive_timeout(Duration::from_secs(10))
                .keep_alive_while_idle(true);
            let (mut sender, connection) = builder.handshake(TokioIo::new(transport)).await?;
            // On probe failure/timeout, cancel the driver even if it still holds sender state.
            let connection_shutdown = self.inner.shutdown.child_token();
            let probe_guard = connection_shutdown.clone().drop_guard();
            tokio::spawn(async move {
                tokio::select! {
                    biased;
                    _ = connection_shutdown.cancelled() => {},
                    result = connection => {
                        if let Err(error) = result {
                            debug!(%error, "HTTP/2 connection ended");
                        }
                    }
                }
            });
            // TLS ALPN already proves HTTP/2 support. A forced HTTP/2 client has
            // no fallback to decide. Neither needs an extra GET round trip.
            if self.inner.endpoint.tls || self.inner.config.protocol == Protocol::Http2 {
                probe_guard.disarm();
                return Ok(sender);
            }
            // Cleartext auto mode still needs a harmless probe before caching
            // an h2 sender: handshake() itself does not wait for a peer response.
            let scheme = if self.inner.endpoint.tls {
                "https"
            } else {
                "http"
            };
            let probe = Request::builder()
                .method(Method::GET)
                .uri(if self.inner.endpoint.streaming {
                    self.inner.endpoint.uri.clone()
                } else {
                    format!("{scheme}://{}/healthz", self.inner.endpoint.authority).parse()?
                })
                .version(Version::HTTP_2)
                .body(WireBody::empty())?;
            let _response = sender
                .send_request(probe)
                .await
                .context("HTTP/2 negotiation probe failed")?;
            probe_guard.disarm();
            Ok(sender)
        })
        .await
        .context("HTTP/2 negotiation timed out")?
    }
}

impl Client {
    fn stream_request(&self, action: &str, body: WireBody) -> Result<Request<WireBody>> {
        let mut request = Request::builder()
            .method(Method::POST)
            .uri(self.inner.endpoint.uri.clone())
            .header(header::HOST, &self.inner.endpoint.authority)
            .header(stream::ACTION, action)
            .header(header::CONTENT_TYPE, stream::CONTENT_TYPE)
            .body(body)?;
        if let Some(key) = &self.inner.config.routing_key {
            request.headers_mut().insert(
                "x-tunnel-client",
                key.parse().context("invalid routing key")?,
            );
        }
        if let Some(auth) = &self.inner.authorization {
            request
                .headers_mut()
                .insert(header::AUTHORIZATION, auth.clone());
        }
        Ok(request)
    }

    async fn send_stream_request(
        &self,
        mut request: Request<WireBody>,
        connection: Connection,
        cancel: CancellationToken,
    ) -> Result<(hyper::Response<hyper::body::Incoming>, Option<DropGuard>)> {
        match connection {
            Connection::H2(mut sender) => {
                *request.version_mut() = Version::HTTP_2;
                // The URI supplies :authority; a duplicate Host is rejected by Nginx.
                request.headers_mut().remove(header::HOST);
                sender.ready().await?;
                Ok((sender.send_request(request).await?, None))
            }
            Connection::H1(transport) => {
                *request.uri_mut() = request.uri().path_and_query().unwrap().as_str().parse()?;
                let (mut sender, connection) = http1::handshake(TokioIo::new(transport)).await?;
                let shutdown = cancel.child_token();
                let guard = shutdown.clone().drop_guard();
                tokio::spawn(async move {
                    tokio::select! {
                        biased;
                        _ = shutdown.cancelled() => {},
                        result = connection => if let Err(error) = result { debug!(%error, "HTTP/1.1 path stream ended"); },
                    }
                });
                Ok((sender.send_request(request).await?, Some(guard)))
            }
        }
    }

    async fn connect_stream(&self, connection: Connection) -> Result<Tunnel> {
        let cancel = self.inner.shutdown.child_token();
        let guard = cancel.clone().drop_guard();
        let mut random = [0u8; 32];
        self.inner
            .tls
            .crypto_provider()
            .secure_random
            .fill(&mut random)
            .map_err(|_| anyhow::anyhow!("session generation failed"))?;
        let session: String = random.iter().map(|b| format!("{b:02x}")).collect();
        let mut request = self.stream_request("download", WireBody::empty())?;
        request.headers_mut().insert(
            header::CONTENT_LENGTH,
            header::HeaderValue::from_static("0"),
        );
        request
            .headers_mut()
            .insert(stream::SESSION, session.parse()?);
        let (response, download_guard) = self
            .send_stream_request(request, connection, cancel.clone())
            .await?;
        ensure!(
            response.status().is_success(),
            "path download rejected with {}",
            response.status()
        );
        ensure!(
            response
                .headers()
                .get(header::CONTENT_TYPE)
                .is_some_and(|v| v == stream::CONTENT_TYPE),
            "server did not return a tunnel stream"
        );
        let id = response
            .headers()
            .get(stream::SESSION)
            .context("missing tunnel session header")?
            .clone();
        ensure!(id == session, "invalid tunnel session header");
        let protocol = response.version();
        let mut reader = BodyReader::new(response.into_body());
        ensure!(reader.read_u8().await? == 0, "invalid download handshake");
        let (mut writer, body) =
            WireBody::channel(self.inner.config.tuning.buffer_size, cancel.clone());
        // A real first chunk makes streaming proxies forward upload headers now.
        writer.write_all(&[0]).await?;
        let mut request = self.stream_request("upload", body)?;
        request.headers_mut().insert(stream::SESSION, id);
        // Separate H2 upload sessions avoid a stream-quota deadlock when many
        // downloads open before their matching uploads can obtain stream slots.
        let connection = self.connection(true).await?;
        let client = self.clone();
        let upload_cancel = cancel.clone();
        let (done, completed) = oneshot::channel();
        tokio::spawn(async move {
            let result = tokio::select! {
                biased;
                _ = upload_cancel.cancelled() => Err(anyhow::anyhow!("path tunnel canceled")),
                result = async {
                    let (response, _connection_guard) = client.send_stream_request(request, connection, upload_cancel.clone()).await?;
                    ensure!(response.status().is_success(), "path upload rejected with {}", response.status());
                    Ok::<_, anyhow::Error>(())
                } => result,
            };
            if result.is_err() {
                upload_cancel.cancel();
            }
            let _ = done.send(result.map_err(|e| io::Error::other(format!("{e:#}"))));
        });
        tokio::select! {
            _ = cancel.cancelled() => bail!("path upload failed before ready"),
            result = reader.read_u8() => ensure!(result? == 1, "invalid upload handshake"),
        }
        Ok(Tunnel {
            websocket: false,
            protocol,
            io: TunnelIo {
                inner: Box::new(PathIo {
                    reader,
                    writer,
                    completed,
                    upload_finished: false,
                    _guard: guard,
                    _download_guard: download_guard,
                }),
                read_cancelled: Box::pin(cancel.clone().cancelled_owned()),
                write_cancelled: Box::pin(cancel.cancelled_owned()),
                closed: false,
                _owner: self.inner.clone(),
            },
        })
    }
}

struct PathIo {
    reader: BodyReader,
    writer: BodyWriter,
    completed: oneshot::Receiver<io::Result<()>>,
    upload_finished: bool,
    _guard: DropGuard,
    _download_guard: Option<DropGuard>,
}
impl AsyncRead for PathIo {
    fn poll_read(
        mut self: Pin<&mut Self>,
        cx: &mut TaskContext<'_>,
        buf: &mut ReadBuf<'_>,
    ) -> Poll<io::Result<()>> {
        Pin::new(&mut self.reader).poll_read(cx, buf)
    }
}
impl AsyncWrite for PathIo {
    fn poll_write(
        mut self: Pin<&mut Self>,
        cx: &mut TaskContext<'_>,
        buf: &[u8],
    ) -> Poll<io::Result<usize>> {
        Pin::new(&mut self.writer).poll_write(cx, buf)
    }
    fn poll_flush(mut self: Pin<&mut Self>, cx: &mut TaskContext<'_>) -> Poll<io::Result<()>> {
        Pin::new(&mut self.writer).poll_flush(cx)
    }
    fn poll_shutdown(mut self: Pin<&mut Self>, cx: &mut TaskContext<'_>) -> Poll<io::Result<()>> {
        std::task::ready!(Pin::new(&mut self.writer).poll_shutdown(cx))?;
        if self.upload_finished {
            return Poll::Ready(Ok(()));
        }
        let result = std::task::ready!(Pin::new(&mut self.completed).poll(cx));
        self.upload_finished = true;
        Poll::Ready(result.unwrap_or_else(|_| {
            Err(io::Error::new(
                io::ErrorKind::ConnectionAborted,
                "upload task ended",
            ))
        }))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use tokio::{net::TcpListener, sync::Semaphore, task::JoinSet};

    struct WsPeer {
        client: Client,
        attempts: tokio::sync::mpsc::UnboundedReceiver<()>,
        gate: Arc<Semaphore>,
        status: Arc<AtomicUsize>,
        task: tokio::task::JoinHandle<()>,
    }

    impl Drop for WsPeer {
        fn drop(&mut self) {
            self.client.close();
            self.task.abort();
        }
    }

    impl WsPeer {
        async fn new(status: usize) -> Self {
            Self::with_timeout(status, Duration::from_secs(10)).await
        }

        async fn with_timeout(status: usize, connect_timeout: Duration) -> Self {
            let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
            let mut config =
                ClientConfig::new(format!("http://{}/tunnel", listener.local_addr().unwrap()));
            config.transport = TransportMode::Stream;
            config.tunnel_transport = TunnelTransport::Auto;
            config.connect_timeout = connect_timeout;
            let client = Client::new(config).unwrap();
            let (accepted, attempts) = tokio::sync::mpsc::unbounded_channel();
            let gate = Arc::new(Semaphore::new(0));
            let status = Arc::new(AtomicUsize::new(status));
            let task = tokio::spawn({
                let gate = gate.clone();
                let status = status.clone();
                async move {
                    let mut tasks = JoinSet::new();
                    loop {
                        tokio::select! {
                            Some(result) = tasks.join_next(), if !tasks.is_empty() => { result.unwrap(); },
                            result = listener.accept() => {
                                let (tcp, _) = result.unwrap();
                                accepted.send(()).unwrap();
                                let gate = gate.clone();
                                let status = status.clone();
                                tasks.spawn(async move {
                                    gate.acquire().await.unwrap().forget();
                                    let _ = tokio_tungstenite::accept_hdr_async_with_config(
                                        tcp,
                                        |_: &tokio_tungstenite::tungstenite::handshake::server::Request,
                                         mut response: tokio_tungstenite::tungstenite::handshake::server::Response| {
                                            let status = status.load(Ordering::Relaxed) as u16;
                                            if status != 101 {
                                                return Err(hyper::Response::builder().status(status).body(None).unwrap());
                                            }
                                            response.headers_mut().insert("sec-websocket-protocol", websocket::SUBPROTOCOL.parse().unwrap());
                                            Ok(response)
                                        },
                                        Some(websocket::config()),
                                    ).await;
                                });
                            }
                        }
                    }
                }
            });
            Self {
                client,
                attempts,
                gate,
                status,
                task,
            }
        }

        fn burst(&self, count: usize) -> JoinSet<Result<Option<Tunnel>>> {
            let mut tasks = JoinSet::new();
            for _ in 0..count {
                let client = self.client.clone();
                tasks.spawn(async move { client.select_websocket().await });
            }
            tasks
        }
    }

    #[tokio::test]
    async fn ws_discovery_coalesces_bursts_and_retries_after_cache_expiry() {
        timeout(Duration::from_secs(5), async {
            let mut peer = WsPeer::new(400).await;
            for round in 0..2 {
                if round == 1 {
                    *peer.client.inner.ws_support.lock().unwrap() =
                        WsSupport::HttpUntil(Instant::now());
                }
                let mut tasks = peer.burst(32);
                peer.attempts.recv().await.unwrap();
                assert!(
                    timeout(Duration::from_millis(50), peer.attempts.recv())
                        .await
                        .is_err()
                );
                peer.gate.add_permits(1);
                while let Some(result) = tasks.join_next().await {
                    assert!(result.unwrap().unwrap().is_none());
                }
                // Even another burst uses the cached HTTP result, with no probes.
                let mut tasks = peer.burst(32);
                while let Some(result) = tasks.join_next().await {
                    assert!(result.unwrap().unwrap().is_none());
                }
                assert!(peer.attempts.try_recv().is_err());
            }
        })
        .await
        .unwrap();
    }

    #[tokio::test]
    async fn ws_recovery_and_known_support_keep_handshakes_concurrent() {
        timeout(Duration::from_secs(5), async {
            for refreshing in [false, true] {
                let mut peer = WsPeer::new(101).await;
                if refreshing {
                    *peer.client.inner.ws_support.lock().unwrap() =
                        WsSupport::HttpUntil(Instant::now());
                }
                let mut tasks = peer.burst(if refreshing { 1 } else { 16 });
                peer.attempts.recv().await.unwrap();
                peer.gate.add_permits(1);
                assert!(tasks.join_next().await.unwrap().unwrap().unwrap().is_some());
                if refreshing {
                    tasks = peer.burst(15);
                }
                // Cold waiters and post-recovery handshakes must run concurrently.
                for _ in 0..15 {
                    peer.attempts.recv().await.unwrap();
                }
                peer.gate.add_permits(15);
                while let Some(result) = tasks.join_next().await {
                    assert!(result.unwrap().unwrap().is_some());
                }
                assert!(matches!(
                    *peer.client.inner.ws_support.lock().unwrap(),
                    WsSupport::Available
                ));
            }
        })
        .await
        .unwrap();
    }

    #[tokio::test]
    async fn forced_ws_keeps_full_timeout_while_auto_reserves_fallback_time() {
        timeout(Duration::from_secs(3), async {
            for mode in [TunnelTransport::Auto, TunnelTransport::Ws] {
                let mut peer = WsPeer::with_timeout(101, Duration::from_millis(800)).await;
                Arc::get_mut(&mut peer.client.inner)
                    .unwrap()
                    .config
                    .tunnel_transport = mode;
                let mut tasks = peer.burst(1);
                peer.attempts.recv().await.unwrap();
                tokio::time::sleep(Duration::from_millis(600)).await;
                peer.gate.add_permits(1);
                let selected = tasks.join_next().await.unwrap().unwrap().unwrap();
                assert_eq!(selected.is_some(), mode == TunnelTransport::Ws);
            }
        })
        .await
        .unwrap();
    }

    #[tokio::test]
    async fn cancelled_refresh_releases_probe_and_preserves_cached_http() {
        timeout(Duration::from_secs(3), async {
            let mut peer = WsPeer::new(101).await;
            *peer.client.inner.ws_support.lock().unwrap() = WsSupport::HttpUntil(Instant::now());
            let mut first = peer.burst(1);
            peer.attempts.recv().await.unwrap();
            first.abort_all();
            while first.join_next().await.is_some() {}
            let mut next = peer.burst(1);
            peer.attempts.recv().await.unwrap();
            // A cancelled refresh must neither lock out retries nor block HTTP.
            assert!(peer.client.select_websocket().await.unwrap().is_none());
            peer.gate.add_permits(2);
            assert!(next.join_next().await.unwrap().unwrap().unwrap().is_some());
        })
        .await
        .unwrap();
    }

    #[tokio::test]
    async fn cached_http_remains_available_while_one_ws_refresh_is_pending() {
        timeout(Duration::from_secs(3), async {
            let mut peer = WsPeer::new(400).await;
            *peer.client.inner.ws_support.lock().unwrap() = WsSupport::HttpUntil(Instant::now());
            let mut probe = peer.burst(1);
            peer.attempts.recv().await.unwrap();
            let mut callers = peer.burst(32);
            timeout(Duration::from_millis(250), async {
                while let Some(result) = callers.join_next().await {
                    assert!(result.unwrap().unwrap().is_none());
                }
            })
            .await
            .expect("existing HTTP fallback must not wait for WS refresh");
            assert!(peer.attempts.try_recv().is_err());
            peer.gate.add_permits(1);
            assert!(probe.join_next().await.unwrap().unwrap().unwrap().is_none());
        })
        .await
        .unwrap();
    }

    #[tokio::test]
    async fn ws_probe_cancellation_releases_waiters_and_close_wakes_them() {
        timeout(Duration::from_secs(5), async {
            let mut peer = WsPeer::new(400).await;
            let mut first = peer.burst(1);
            peer.attempts.recv().await.unwrap();
            let mut next = peer.burst(1);
            first.abort_all();
            peer.attempts.recv().await.unwrap();
            peer.gate.add_permits(2);
            assert!(next.join_next().await.unwrap().unwrap().unwrap().is_none());

            *peer.client.inner.ws_support.lock().unwrap() = WsSupport::Unknown;
            let mut tasks = JoinSet::new();
            for _ in 0..16 {
                let client = peer.client.clone();
                tasks.spawn(async move { client.connect().await });
            }
            peer.attempts.recv().await.unwrap();
            peer.client.close();
            while let Some(result) = tasks.join_next().await {
                assert!(
                    result
                        .unwrap()
                        .err()
                        .unwrap()
                        .to_string()
                        .contains("client is closed")
                );
            }
        })
        .await
        .unwrap();
    }

    #[tokio::test]
    async fn ws_probe_timeout_is_shared_but_auth_errors_are_never_cached_as_http() {
        timeout(Duration::from_secs(6), async {
            let mut peer = WsPeer::new(401).await;
            let mut tasks = peer.burst(16);
            peer.attempts.recv().await.unwrap();
            // Withhold the handshake; the one probe exhausts its two-second budget.
            while let Some(result) = tasks.join_next().await {
                assert!(result.unwrap().unwrap().is_none());
            }
            assert!(peer.attempts.try_recv().is_err());
            *peer.client.inner.ws_support.lock().unwrap() = WsSupport::Unknown;
            peer.status.store(401, Ordering::Relaxed);
            peer.gate.add_permits(3);
            for _ in 0..2 {
                let error = peer.client.select_websocket().await.err().unwrap();
                assert!(format!("{error:#}").contains("401"));
                assert!(matches!(
                    *peer.client.inner.ws_support.lock().unwrap(),
                    WsSupport::Unknown
                ));
            }
        })
        .await
        .unwrap();
    }

    #[tokio::test]
    async fn short_connect_timeout_leaves_waiters_time_to_use_http_fallback() {
        timeout(Duration::from_secs(3), async {
            let mut peer = WsPeer::with_timeout(400, Duration::from_millis(200)).await;
            let mut tasks = peer.burst(32);
            peer.attempts.recv().await.unwrap();
            while let Some(result) = tasks.join_next().await {
                assert!(result.unwrap().unwrap().is_none());
            }
            assert!(peer.attempts.try_recv().is_err());
        })
        .await
        .unwrap();
    }

    /// A real TLS server with an optional WebTransport endpoint. The UDP relay
    /// counts distinct client sockets, so retransmissions from one failed probe
    /// cannot be mistaken for a second capability probe.
    struct AutoTlsPeer {
        config: ClientConfig,
        tls: Arc<rustls::ClientConfig>,
        udp_sources: Arc<std::sync::Mutex<std::collections::HashSet<std::net::SocketAddr>>>,
        applications: Arc<AtomicUsize>,
        shutdown: CancellationToken,
        tasks: JoinSet<Result<()>>,
    }

    impl Drop for AutoTlsPeer {
        fn drop(&mut self) {
            self.shutdown.cancel();
        }
    }

    impl AutoTlsPeer {
        async fn new(
            tunnel_transport: TunnelTransport,
            protocol: Protocol,
            webtransport: bool,
        ) -> Self {
            const KEY: &str = "auto-tls-test-key-0123456789abcdef";
            let certificate = rcgen::generate_simple_self_signed(vec!["localhost".into()]).unwrap();
            let pem = certificate.cert.pem();
            let server_tls = crate::tls::server_config_from_pem(
                pem.as_bytes(),
                certificate.signing_key.serialize_pem().as_bytes(),
                protocol,
            )
            .unwrap();
            // Reserve the shared TCP/UDP endpoint in the same order used by
            // the runtime. Windows can reject a UDP bind that follows an
            // exclusive TCP bind with WSAEACCES.
            let udp = Arc::new(tokio::net::UdpSocket::bind("127.0.0.1:0").await.unwrap());
            let address = udp.local_addr().unwrap();
            let listener = TcpListener::bind(address).await.unwrap();
            let applications = Arc::new(AtomicUsize::new(0));
            let mut server = crate::server::ServerConfig::new("");
            server.tunnel_transport = tunnel_transport;
            server.protocol = protocol;
            server.tls = Some(server_tls.clone());
            server.token = Some(KEY.into());
            server.application = Some(Arc::new({
                let applications = applications.clone();
                move |io| {
                    applications.fetch_add(1, Ordering::Relaxed);
                    Box::pin(async move {
                        let (mut read, mut write) = tokio::io::split(io);
                        tokio::io::copy(&mut read, &mut write).await?;
                        write.shutdown().await?;
                        Ok(())
                    })
                }
            }));
            let shutdown = CancellationToken::new();
            let mut tasks = JoinSet::new();
            let upstream = if webtransport {
                let socket = std::net::UdpSocket::bind("127.0.0.1:0").unwrap();
                socket.set_nonblocking(true).unwrap();
                let settings = crate::config::Config::parse(&format!(
                    "mode: server\nlisten: '{address}'\nauth_key: '{KEY}'\n"
                ))
                .unwrap();
                server.quic =
                    Some(crate::webtransport::server_config(&server_tls, &settings).unwrap());
                let upstream = socket.local_addr().unwrap();
                tasks.spawn(crate::webtransport::serve(
                    socket,
                    server.clone(),
                    shutdown.clone(),
                ));
                Some(upstream)
            } else {
                None
            };
            tasks.spawn(crate::server::serve(listener, server, shutdown.clone()));
            let udp_sources = Arc::new(std::sync::Mutex::new(std::collections::HashSet::new()));
            tasks.spawn({
                let shutdown = shutdown.clone();
                let udp_sources = udp_sources.clone();
                async move {
                    let mut incoming = vec![0; 65536];
                    let mut sockets = std::collections::HashMap::new();
                    let mut replies = JoinSet::new();
                    loop {
                        tokio::select! {
                            _ = shutdown.cancelled() => break,
                            Some(reply) = replies.join_next(), if !replies.is_empty() => {
                                reply??;
                            }
                            packet = udp.recv_from(&mut incoming) => {
                                let (length, peer) = packet?;
                                udp_sources.lock().unwrap().insert(peer);
                                if let Some(upstream) = upstream {
                                    if let std::collections::hash_map::Entry::Vacant(entry) = sockets.entry(peer) {
                                        let socket = Arc::new(tokio::net::UdpSocket::bind("127.0.0.1:0").await?);
                                        socket.connect(upstream).await?;
                                        entry.insert(socket.clone());
                                        let udp = udp.clone();
                                        let shutdown = shutdown.clone();
                                        replies.spawn(async move {
                                            let mut outgoing = vec![0; 65536];
                                            loop {
                                                tokio::select! {
                                                    _ = shutdown.cancelled() => break,
                                                    packet = socket.recv(&mut outgoing) => {
                                                        let length = packet?;
                                                        udp.send_to(&outgoing[..length], peer).await?;
                                                    }
                                                }
                                            }
                                            Ok::<_, anyhow::Error>(())
                                        });
                                    }
                                    sockets.get(&peer).unwrap().send(&incoming[..length]).await?;
                                }
                            }
                        }
                    }
                    replies.abort_all();
                    while replies.join_next().await.is_some() {}
                    Ok(())
                }
            });
            let mut config =
                ClientConfig::new(format!("https://localhost:{}/tunnel", address.port()));
            config.tunnel_transport = TunnelTransport::Auto;
            config.transport = TransportMode::Stream;
            config.token = Some(KEY.into());
            config.connect_timeout = Duration::from_millis(800);
            let tls =
                crate::tls::client_config_from_pem(Some(pem.as_bytes()), Protocol::Auto).unwrap();
            Self {
                config,
                tls,
                udp_sources,
                applications,
                shutdown,
                tasks,
            }
        }

        fn client(&self) -> Client {
            Client::new_with_tls(self.config.clone(), self.tls.clone()).unwrap()
        }

        async fn stop(mut self) {
            self.shutdown.cancel();
            while let Some(task) = self.tasks.join_next().await {
                task.unwrap().unwrap();
            }
        }
    }

    async fn echo_selected_tunnel(mut tunnel: Tunnel, version: Version, websocket: bool) {
        assert_eq!(tunnel.protocol, version);
        assert_eq!(tunnel.websocket, websocket);
        tunnel.io.write_all(b"selected transport").await.unwrap();
        let mut reply = [0; 18];
        tunnel.io.read_exact(&mut reply).await.unwrap();
        assert_eq!(&reply, b"selected transport");
        tunnel.io.shutdown().await.unwrap();
    }

    #[tokio::test]
    async fn tls_auto_prefers_ws_without_probing_an_available_webtransport_endpoint() {
        timeout(Duration::from_secs(10), async {
            let peer = AutoTlsPeer::new(TunnelTransport::Auto, Protocol::Auto, true).await;
            let client = peer.client();
            for _ in 0..8 {
                echo_selected_tunnel(client.connect().await.unwrap(), Version::HTTP_11, true).await;
            }
            assert!(peer.udp_sources.lock().unwrap().is_empty());
            assert!(matches!(
                *client.inner.ws_support.lock().unwrap(),
                WsSupport::Available
            ));
            client.close();

            // Prove the unprobed QUIC endpoint really works with the same TLS,
            // path and shared key, rather than testing against a dummy UDP port.
            let mut config = peer.config.clone();
            config.tunnel_transport = TunnelTransport::Webtransport;
            let explicit = Client::new_with_tls(config, peer.tls.clone()).unwrap();
            echo_selected_tunnel(explicit.connect().await.unwrap(), Version::HTTP_3, false).await;
            assert_eq!(peer.udp_sources.lock().unwrap().len(), 1);
            explicit.close();
            peer.stop().await;
        })
        .await
        .unwrap();
    }

    #[tokio::test]
    async fn tls_auto_udp_timeout_falls_back_to_http_and_reuses_capability_cache() {
        timeout(Duration::from_secs(10), async {
            for (protocol, expected) in [
                (Protocol::Auto, Version::HTTP_2),
                (Protocol::Http1, Version::HTTP_11),
            ] {
                let peer = AutoTlsPeer::new(TunnelTransport::Http, protocol, false).await;
                let client = peer.client();
                echo_selected_tunnel(client.connect().await.unwrap(), expected, false).await;
                assert_eq!(peer.udp_sources.lock().unwrap().len(), 1);
                assert!(matches!(
                    *client.inner.ws_support.lock().unwrap(),
                    WsSupport::HttpUntil(_)
                ));
                let mut callers = JoinSet::new();
                for _ in 0..16 {
                    let client = client.clone();
                    callers.spawn(async move {
                        echo_selected_tunnel(client.connect().await.unwrap(), expected, false)
                            .await;
                    });
                }
                while let Some(caller) = callers.join_next().await {
                    caller.unwrap();
                }
                assert_eq!(
                    peer.udp_sources.lock().unwrap().len(),
                    1,
                    "cached UDP failure must not create another probe socket"
                );
                client.close();
                peer.stop().await;
            }
        })
        .await
        .unwrap();
    }

    #[tokio::test]
    async fn tls_auto_ws_auth_and_certificate_errors_do_not_probe_alternatives() {
        timeout(Duration::from_secs(10), async {
            let peer = AutoTlsPeer::new(TunnelTransport::Auto, Protocol::Auto, true).await;
            for trust_certificate in [true, false] {
                let client = if trust_certificate {
                    let mut config = peer.config.clone();
                    config.token = Some("wrong-authentication-key".into());
                    Client::new_with_tls(config, peer.tls.clone()).unwrap()
                } else {
                    Client::new(peer.config.clone()).unwrap()
                };
                for _ in 0..2 {
                    let error = client
                        .connect()
                        .await
                        .err()
                        .expect("reject invalid peer credentials");
                    let error = format!("{error:#}");
                    assert!(
                        error.contains(if trust_certificate { "401" } else { "TLS" }),
                        "{error}"
                    );
                    assert!(matches!(
                        *client.inner.ws_support.lock().unwrap(),
                        WsSupport::Unknown
                    ));
                }
                client.close();
            }
            assert!(peer.udp_sources.lock().unwrap().is_empty());
            assert_eq!(peer.applications.load(Ordering::Relaxed), 0);
            peer.stop().await;
        })
        .await
        .unwrap();
    }

    #[tokio::test]
    async fn tls_auto_webtransport_rejections_do_not_reach_available_http_fallback() {
        timeout(Duration::from_secs(10), async {
            let peer = AutoTlsPeer::new(TunnelTransport::Auto, Protocol::Auto, true).await;
            for failure in 0..3 {
                let mut config = peer.config.clone();
                if failure == 0 {
                    config.token = Some("wrong-authentication-key".into());
                }
                if failure == 1 {
                    config.server = config.server.replace("/tunnel", "/wrong");
                }
                let client = if failure == 2 {
                    Client::new(config).unwrap()
                } else {
                    Client::new_with_tls(config, peer.tls.clone()).unwrap()
                };
                // Simulate a previously established WS capability miss. A
                // rejection on the next transport must not continue to HTTP.
                *client.inner.ws_support.lock().unwrap() =
                    WsSupport::HttpUntil(Instant::now() + H1_CACHE_DURATION);
                for _ in 0..2 {
                    let error = client
                        .connect()
                        .await
                        .err()
                        .expect("reject invalid WebTransport credentials or path");
                    assert!(format!("{error:#}").contains("WebTransport"), "{error:#}");
                }
                client.close();
            }
            assert!(!peer.udp_sources.lock().unwrap().is_empty());
            assert_eq!(peer.applications.load(Ordering::Relaxed), 0);
            let mut config = peer.config.clone();
            config.tunnel_transport = TunnelTransport::Http;
            let http = Client::new_with_tls(config, peer.tls.clone()).unwrap();
            echo_selected_tunnel(http.connect().await.unwrap(), Version::HTTP_2, false).await;
            http.close();
            peer.stop().await;
        })
        .await
        .unwrap();
    }

    #[test]
    fn supplied_tls_snapshot_does_not_reopen_the_ca_path() {
        let files = tempfile::tempdir().unwrap();
        let mut config = ClientConfig::new("https://localhost/tunnel");
        config.ca_cert = Some(files.path().join("deleted-after-snapshot.pem"));
        config.protocol = Protocol::Http2;
        let tls = crate::tls::client_config_from_pem(None, Protocol::Http2).unwrap();
        assert!(Client::new(config.clone()).is_err());
        let client = Client::new_with_tls(config, tls.clone()).unwrap();
        assert!(Arc::ptr_eq(&client.inner.tls, &tls));
        assert_eq!(client.inner.tls.alpn_protocols, Protocol::Http2.alpn());
        assert_eq!(client.inner.tls_h1.alpn_protocols, Protocol::Http1.alpn());
        assert!(Arc::ptr_eq(&client.fresh().inner.tls, &tls));
    }

    #[test]
    fn supplied_tls_snapshot_keeps_the_public_constructor_validation() {
        let tls = crate::tls::client_config_from_pem(None, Protocol::Auto).unwrap();
        let files = tempfile::tempdir().unwrap();
        let mut base = ClientConfig::new("https://localhost/tunnel");
        base.ca_cert = Some(files.path().join("unreadable.pem"));
        let mut invalid = Vec::new();
        let mut config = base.clone();
        config.h2_connections = 0;
        invalid.push(config);
        let mut config = base.clone();
        config.connect_timeout = Duration::ZERO;
        invalid.push(config);
        let mut config = base.clone();
        config.server = "http://localhost/tunnel".into();
        invalid.push(config);
        let mut config = base.clone();
        config.server = "wss://localhost/tunnel".into();
        invalid.push(config);
        let mut config = base.clone();
        config.transport = TransportMode::Connect;
        invalid.push(config);
        let mut config = base;
        config.server = "not a URL".into();
        invalid.push(config);
        for config in invalid {
            let expected = Client::new(config.clone()).err().unwrap().to_string();
            let actual = Client::new_with_tls(config.clone(), tls.clone())
                .err()
                .unwrap()
                .to_string();
            assert_eq!(actual, expected);
            // Invalid parameters must be rejected before either TLS loader runs.
            assert!(
                Client::new_with_tls_loader(config, |_| panic!("TLS loaded before validation"))
                    .is_err()
            );
        }
    }

    #[test]
    fn endpoint_validation_and_ipv6() {
        let endpoint = Endpoint::parse("https://[::1]:8443").unwrap();
        assert_eq!(endpoint.host, "::1");
        assert_eq!(endpoint.authority, "[::1]:8443");
        assert!(endpoint.tls);
        let routed = Endpoint::parse("https://localhost/a%20b/c?route=one%2Ftwo").unwrap();
        assert!(routed.streaming);
        assert_eq!(
            routed.uri.path_and_query().unwrap().as_str(),
            "/a%20b/c?route=one%2Ftwo"
        );
        assert_eq!(Endpoint::parse("http://localhost").unwrap().port, 80);
        for invalid in [
            "ftp://localhost",
            "http://user:pass@localhost",
            "http://localhost/#x",
        ] {
            assert!(Endpoint::parse(invalid).is_err(), "{invalid}");
        }
    }
}
