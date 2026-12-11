#[allow(dead_code)]
mod support {
    pub mod nginx;
}
use std::{
    collections::HashSet,
    net::SocketAddr,
    path::PathBuf,
    sync::{
        Arc, Mutex, OnceLock,
        atomic::{AtomicUsize, Ordering},
    },
    time::Duration,
};
use tcpudp_http_tunnel::{
    Protocol,
    config::{Config, TunnelProtocol},
    runtime,
};
use tokio::{
    io::{AsyncReadExt, AsyncWriteExt},
    net::{TcpListener, TcpStream},
    sync::mpsc,
    task::JoinSet,
    time::{sleep, timeout},
};
use tokio_util::sync::CancellationToken;

const KEY: &str = "8ac763d1aa42dc700089b21fea439755";
trait ProxyIo: tokio::io::AsyncRead + tokio::io::AsyncWrite + Unpin + Send {}
impl<T: tokio::io::AsyncRead + tokio::io::AsyncWrite + Unpin + Send> ProxyIo for T {}
fn reserve_listener() -> std::net::TcpListener {
    // Never reuse a fixture's address within this test process. Even after its
    // reservation is handed off, another fixture's :0 echo/proxy listener must
    // not take that address before runtime::run finishes preparing its sockets.
    static USED: OnceLock<Mutex<HashSet<SocketAddr>>> = OnceLock::new();
    let mut used = USED.get_or_init(Mutex::default).lock().unwrap();
    loop {
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        if used.insert(listener.local_addr().unwrap()) {
            return listener;
        }
    }
}
fn test_listener() -> TcpListener {
    let listener = reserve_listener();
    listener.set_nonblocking(true).unwrap();
    TcpListener::from_std(listener).unwrap()
}
struct Fixture {
    server: Config,
    client: Config,
    forwards: Vec<std::net::SocketAddr>,
    reverses: Vec<std::net::SocketAddr>,
    tasks: JoinSet<anyhow::Result<()>>,
    cancel: CancellationToken,
    accepted: Arc<AtomicUsize>,
    files: tempfile::TempDir,
    reservations: Vec<std::net::TcpListener>,
    tunnel_udp_reservation: Option<std::net::UdpSocket>,
    runtime_failures: Arc<Mutex<Vec<String>>>,
}
impl Drop for Fixture {
    fn drop(&mut self) {
        self.cancel.cancel();
    }
}
impl Fixture {
    async fn new(protocol: Protocol, tls: bool) -> Self {
        let files = tempfile::tempdir().unwrap();
        // TLS auto mode can also bind UDP for HTTP/3. Reserve both protocols
        // before creating any target or concurrently running another fixture.
        let (tunnel, tunnel_udp_reservation) = loop {
            let tcp = reserve_listener();
            if let Ok(udp) = std::net::UdpSocket::bind(tcp.local_addr().unwrap()) {
                break (tcp, Some(udp));
            }
        };
        let mut reservations = vec![tunnel];
        reservations.extend((0..4).map(|_| reserve_listener()));
        let addresses: Vec<_> = reservations
            .iter()
            .map(|listener| listener.local_addr().unwrap())
            .collect();
        let http = addresses[0];
        let forwards = addresses[1..3].to_vec();
        let reverses = addresses[3..5].to_vec();
        let server = Config::parse(&format!("mode: 'server'\nauth_key: '{KEY}'\nlisten: '{http}'\nheartbeat_interval: 1s\npeer_timeout: 6s\nconnect_timeout: 2s\n")).unwrap();
        let client = Config::parse(&format!("mode: 'client'\nauth_key: '{KEY}'\nserver: 'http://{http}/tunnel?test=yes'\nheartbeat_interval: 1s\npeer_timeout: 6s\nconnect_timeout: 2s\nreconnect:\n  min_interval: 100ms\n  max_interval: 300ms\n")).unwrap();
        let mut fixture = Self {
            server,
            client,
            forwards,
            reverses,
            tasks: JoinSet::new(),
            cancel: CancellationToken::new(),
            accepted: Arc::new(AtomicUsize::new(0)),
            files,
            reservations,
            tunnel_udp_reservation,
            runtime_failures: Arc::new(Mutex::new(Vec::new())),
        };
        for (i, prefix) in [(0, b'A'), (1, b'B')] {
            let server_target = fixture.target(prefix).await;
            let client_target = fixture.target(prefix + 2).await;
            fixture
                .server
                .targets
                .push(tcpudp_http_tunnel::config::Target {
                    protocol: tcpudp_http_tunnel::config::Network::Tcp,
                    name: format!("forward{i}"),
                    address: server_target.to_string(),
                });
            fixture
                .client
                .listeners
                .push(tcpudp_http_tunnel::config::Listener {
                    protocol: tcpudp_http_tunnel::config::Network::Tcp,
                    listen: fixture.forwards[i],
                    route: format!("forward{i}"),
                });
            fixture
                .client
                .targets
                .push(tcpudp_http_tunnel::config::Target {
                    protocol: tcpudp_http_tunnel::config::Network::Tcp,
                    name: format!("reverse{i}"),
                    address: client_target.to_string(),
                });
            fixture
                .server
                .listeners
                .push(tcpudp_http_tunnel::config::Listener {
                    protocol: tcpudp_http_tunnel::config::Network::Tcp,
                    listen: fixture.reverses[i],
                    route: format!("reverse{i}"),
                });
        }
        fixture.server.tunnel_protocol = match protocol {
            Protocol::Auto => TunnelProtocol::Auto,
            Protocol::Http1 => TunnelProtocol::Http1,
            Protocol::Http2 => TunnelProtocol::Http2,
        };
        fixture.client.tunnel_protocol = TunnelProtocol::Auto;
        if tls {
            let cert = fixture.files.path().join("cert.pem");
            let key = fixture.files.path().join("key.pem");
            let generated = rcgen::generate_simple_self_signed(vec!["localhost".into()]).unwrap();
            std::fs::write(&cert, generated.cert.pem()).unwrap();
            std::fs::write(&key, generated.signing_key.serialize_pem()).unwrap();
            fixture.server.tls_cert = Some(cert.clone());
            fixture.server.tls_key = Some(key);
            fixture.client.ca_cert = Some(cert);
            fixture.client.server =
                Some(format!("https://localhost:{}/tunnel?test=yes", http.port()));
        }
        fixture
    }
    async fn target(&mut self, prefix: u8) -> std::net::SocketAddr {
        let listener = test_listener();
        let address = listener.local_addr().unwrap();
        let cancel = self.cancel.clone();
        let accepted = self.accepted.clone();
        self.tasks.spawn(async move {
            let mut connections = JoinSet::new();
            loop {
                tokio::select! {
                    _ = cancel.cancelled() => return Ok(()),
                    Some(result) = connections.join_next(), if !connections.is_empty() => { result?; },
                    result = listener.accept() => {
                        let (mut stream, _) = result?;
                        accepted.fetch_add(1, Ordering::SeqCst);
                        connections.spawn(async move {
                            // A/C echo immediately; B/D send greeting, wait for EOF,
                            // then reply. Exercises both TCP half-close directions.
                            let _ = async {
                                stream.set_nodelay(true)?;
                                stream.write_all(&[prefix]).await?;
                                if prefix == b'B' || prefix == b'D' || prefix == b'P' {
                                    let mut bytes = Vec::new();
                                    stream.read_to_end(&mut bytes).await?;
                                    if prefix == b'P' { sleep(Duration::from_secs(7)).await; }
                                    stream.write_all(&bytes).await?;
                                } else {
                                    let (mut read, mut write) = stream.split();
                                    tokio::io::copy(&mut read, &mut write).await?;
                                }
                                stream.shutdown().await
                            }.await;
                        });
                    }
                }
            }
        });
        address
    }
    fn reserve_port(&mut self) -> SocketAddr {
        let listener = reserve_listener();
        let address = listener.local_addr().unwrap();
        self.reservations.push(listener);
        address
    }
    fn release_ports(&mut self, server: bool) {
        if server {
            self.tunnel_udp_reservation.take();
        }
        let config = if server { &self.server } else { &self.client };
        let addresses: HashSet<_> = config
            .listen
            .into_iter()
            .chain(config.listeners.iter().map(|listener| listener.listen))
            .collect();
        self.reservations
            .retain(|listener| !addresses.contains(&listener.local_addr().unwrap()));
    }
    fn runtime(
        &self,
        config: Config,
        cancel: CancellationToken,
    ) -> impl std::future::Future<Output = anyhow::Result<()>> + Send + 'static {
        let failures = self.runtime_failures.clone();
        async move {
            let mode = match config.mode {
                tcpudp_http_tunnel::config::Mode::Server => "server",
                tcpudp_http_tunnel::config::Mode::Client => "client",
            };
            let result = runtime::run(config, cancel).await;
            if let Err(error) = &result {
                let message = format!("{mode} runtime failed: {error:#}");
                eprintln!("{message}");
                failures.lock().unwrap().push(message);
            }
            result
        }
    }
    fn start_server(&mut self, cancel: CancellationToken) {
        self.release_ports(true);
        let running = self.runtime(self.server.clone(), cancel);
        self.tasks.spawn(running);
    }
    fn start_client(&mut self) {
        self.release_ports(false);
        let running = self.runtime(self.client.clone(), self.cancel.clone());
        self.tasks.spawn(running);
    }
    fn start(&mut self) {
        self.start_server(self.cancel.clone());
        self.start_client();
    }
    // Accept TLS normally, but swallow WS Upgrade requests. HTTP POST/H2
    // traffic still reaches the backend, like an intermediary that stalls WS.
    async fn stall_ws_proxy(&mut self, protocol: Protocol) -> Arc<AtomicUsize> {
        let listener = test_listener();
        let address = listener.local_addr().unwrap();
        let upstream = self.server.listen.unwrap();
        let acceptor = self.server.tls_cert.take().map(|cert| {
            tokio_rustls::TlsAcceptor::from(
                tcpudp_http_tunnel::tls::server_config(
                    &cert,
                    &self.server.tls_key.take().unwrap(),
                    if protocol == Protocol::Http1 {
                        Protocol::Http1
                    } else {
                        Protocol::Auto
                    },
                )
                .unwrap(),
            )
        });
        self.client.server = Some(format!(
            "{}://localhost:{}/tunnel",
            if acceptor.is_some() { "https" } else { "http" },
            address.port()
        ));
        let count = Arc::new(AtomicUsize::new(0));
        let attempts = count.clone();
        let cancel = self.cancel.clone();
        self.tasks.spawn(async move {
            let mut tasks = JoinSet::new();
            loop {
                tokio::select! {
                    _ = cancel.cancelled() => return Ok(()),
                    Some(result) = tasks.join_next(), if !tasks.is_empty() => { result?; },
                    result = listener.accept() => {
                        let (tcp, _) = result?;
                        let acceptor = acceptor.clone();
                        let attempts = attempts.clone();
                        tasks.spawn(async move {
                            let _ = async {
                                tcp.set_nodelay(true)?;
                                let mut socket: Box<dyn ProxyIo> = if let Some(acceptor) = acceptor {
                                    Box::new(acceptor.accept(tcp).await?)
                                } else { Box::new(tcp) };
                                let mut prefix = [0; 4];
                                socket.read_exact(&mut prefix).await?;
                                if &prefix == b"GET " {
                                    attempts.fetch_add(1, Ordering::SeqCst);
                                    tokio::io::copy(&mut socket, &mut tokio::io::sink()).await?;
                                } else {
                                    let mut remote = TcpStream::connect(upstream).await?;
                                    remote.set_nodelay(true)?;
                                    remote.write_all(&prefix).await?;
                                    tokio::io::copy_bidirectional(&mut socket, &mut remote).await?;
                                }
                                Ok::<_, anyhow::Error>(())
                            }.await;
                        });
                    }
                }
            }
        });
        count
    }
    // Observe actual negotiation attempts against an HTTP/1-only peer. None
    // records a rejected TLS handshake; Some records the decrypted HTTP prefix.
    async fn observe_h1_proxy(&mut self) -> mpsc::UnboundedReceiver<Option<[u8; 4]>> {
        let listener = test_listener();
        let address = listener.local_addr().unwrap();
        let upstream = self.server.listen.unwrap();
        let acceptor = self.server.tls_cert.take().map(|cert| {
            tokio_rustls::TlsAcceptor::from(
                tcpudp_http_tunnel::tls::server_config(
                    &cert,
                    &self.server.tls_key.take().unwrap(),
                    Protocol::Http1,
                )
                .unwrap(),
            )
        });
        self.client.server = Some(format!(
            "{}://localhost:{}/tunnel",
            if acceptor.is_some() { "https" } else { "http" },
            address.port()
        ));
        let (attempts, observed) = mpsc::unbounded_channel();
        let cancel = self.cancel.clone();
        self.tasks.spawn(async move {
            let mut tasks = JoinSet::new();
            loop {
                tokio::select! {
                    _ = cancel.cancelled() => return Ok(()),
                    Some(result) = tasks.join_next(), if !tasks.is_empty() => { result?; },
                    result = listener.accept() => {
                        let (tcp, _) = result?;
                        let acceptor = acceptor.clone();
                        let attempts = attempts.clone();
                        tasks.spawn(async move {
                            let _ = async {
                                tcp.set_nodelay(true)?;
                                let mut socket: Box<dyn ProxyIo> = if let Some(acceptor) = acceptor {
                                    match acceptor.accept(tcp).await {
                                        Ok(tls) => Box::new(tls),
                                        Err(_) => {
                                            let _ = attempts.send(None);
                                            return Ok::<_, anyhow::Error>(());
                                        }
                                    }
                                } else { Box::new(tcp) };
                                let mut prefix = [0; 4];
                                socket.read_exact(&mut prefix).await?;
                                let _ = attempts.send(Some(prefix));
                                let mut remote = TcpStream::connect(upstream).await?;
                                remote.set_nodelay(true)?;
                                remote.write_all(&prefix).await?;
                                tokio::io::copy_bidirectional(&mut socket, &mut remote).await?;
                                Ok::<_, anyhow::Error>(())
                            }.await;
                        });
                    }
                }
            }
        });
        observed
    }
    async fn connected(&self, address: std::net::SocketAddr, prefix: u8) -> TcpStream {
        timeout(Duration::from_secs(12), async {
            loop {
                let failures = self.runtime_failures.lock().unwrap().clone();
                assert!(failures.is_empty(), "{}", failures.join("\n"));
                if let Ok(mut tcp) = TcpStream::connect(address).await
                    && let Ok(Ok(byte)) = timeout(Duration::from_millis(500), tcp.read_u8()).await
                {
                    assert_eq!(byte, prefix, "wrong target at {address}");
                    return tcp;
                }
                sleep(Duration::from_millis(30)).await;
            }
        })
        .await
        .expect("authenticated route should become ready")
    }
    async fn stop(mut self) {
        self.cancel.cancel();
        timeout(Duration::from_secs(3), async {
            while let Some(result) = self.tasks.join_next().await {
                result.unwrap().unwrap();
            }
        })
        .await
        .unwrap();
    }
}
#[tokio::test]
async fn fixture_reserves_listener_ports_until_the_corresponding_runtime_starts() {
    let mut fixture = Fixture::new(Protocol::Auto, false).await;
    for address in fixture
        .server
        .listen
        .iter()
        .chain(&fixture.forwards)
        .chain(&fixture.reverses)
    {
        assert!(
            std::net::TcpListener::bind(address).is_err(),
            "fixture did not retain its reservation for {address}"
        );
    }
    fixture.start_server(fixture.cancel.clone());
    for address in &fixture.forwards {
        assert!(
            std::net::TcpListener::bind(address).is_err(),
            "server startup released the client's reservation for {address}"
        );
    }
    fixture.start_client();
    check_payload(fixture.connected(fixture.forwards[0], b'A').await).await;
    check_payload(fixture.connected(fixture.reverses[0], b'C').await).await;
    fixture.stop().await;
}
async fn check_payload(mut stream: TcpStream) {
    let payload: Vec<u8> = (0..512 * 1024).map(|v| v as u8).collect();
    let (mut reader, mut writer) = stream.split();
    let send = async {
        writer.write_all(&payload).await.unwrap();
        writer.shutdown().await.unwrap();
    };
    let receive = async {
        let mut received = Vec::new();
        reader.read_to_end(&mut received).await.unwrap();
        assert_eq!(received, payload);
    };
    timeout(Duration::from_secs(10), async {
        tokio::join!(send, receive);
    })
    .await
    .unwrap();
}

#[tokio::test]
async fn bidirectional_multiport_http_https_h1_h2_and_half_close() {
    timeout(Duration::from_secs(60), async {
        for protocol in [Protocol::Http1, Protocol::Http2] {
            for tls in [false, true] {
                let mut f = Fixture::new(protocol, tls).await;
                f.start();
                let mut tasks = JoinSet::new();
                for i in 0..8 {
                    let index = i % 2;
                    let forward = f.connected(f.forwards[index], b'A' + index as u8).await;
                    let reverse = f.connected(f.reverses[index], b'C' + index as u8).await;
                    tasks.spawn(check_payload(forward));
                    tasks.spawn(check_payload(reverse));
                }
                while let Some(result) = tasks.join_next().await {
                    result.unwrap();
                }
                f.stop().await;
            }
        }
    })
    .await
    .unwrap();
}
#[tokio::test]
async fn websocket_multiport_and_explicit_ws_wss_urls() {
    timeout(Duration::from_secs(45), async {
        for tls in [false, true] {
            for explicit_url in [false, true] {
                let mut f = Fixture::new(Protocol::Auto, tls).await;
                f.server.tunnel_protocol = TunnelProtocol::Websocket;
                f.client.tunnel_protocol = if explicit_url {
                    TunnelProtocol::Auto
                } else {
                    TunnelProtocol::Websocket
                };
                if explicit_url {
                    f.client.server = f
                        .client
                        .server
                        .as_ref()
                        .map(|url| url.replacen("http", "ws", 1));
                }
                f.start();
                let mut transfers = JoinSet::new();
                for i in 0..2 {
                    transfers.spawn(check_payload(
                        f.connected(f.forwards[i], b'A' + i as u8).await,
                    ));
                    transfers.spawn(check_payload(
                        f.connected(f.reverses[i], b'C' + i as u8).await,
                    ));
                }
                while let Some(result) = transfers.join_next().await {
                    result.unwrap();
                }
                f.stop().await;
            }
        }
    })
    .await
    .unwrap();
}

#[tokio::test]
async fn stalled_ws_leaves_time_for_authenticated_http_fallback() {
    for connect_secs in [1, 2] {
        for protocol in [Protocol::Http1, Protocol::Http2] {
            for tls in [false, true] {
                let mut f = Fixture::new(protocol, tls).await;
                f.client.connect_timeout_secs = connect_secs;
                let attempts = f.stall_ws_proxy(protocol).await;
                f.start();
                let started = tokio::time::Instant::now();
                // Initialization, control authentication and business setup are
                // separate operations. A runtime unit test checks one cold open
                // against its strict 1s/2s deadline with listeners already bound.
                let forward = f.connected(f.forwards[0], b'A').await;
                eprintln!(
                    "timeout={connect_secs}s protocol={protocol:?} tls={tls}: ready in {:?}",
                    started.elapsed()
                );
                check_payload(forward).await;
                let mut transfers = JoinSet::new();
                for i in 0..2 {
                    transfers.spawn(check_payload(
                        f.connected(f.forwards[i], b'A' + i as u8).await,
                    ));
                    transfers.spawn(check_payload(
                        f.connected(f.reverses[i], b'C' + i as u8).await,
                    ));
                }
                while let Some(result) = transfers.join_next().await {
                    result.unwrap();
                }
                assert_eq!(attempts.load(Ordering::SeqCst), 1);
                f.stop().await;
            }
        }
    }
}

#[tokio::test]
async fn forced_tunnel_protocols_reject_http1_without_fallback_but_auto_connects() {
    for forced_protocol in [TunnelProtocol::Http2, TunnelProtocol::Websocket] {
        for tls in [false, true] {
            let mut f = Fixture::new(Protocol::Http1, tls).await;
            f.client.tunnel_protocol = forced_protocol;
            let mut attempts = f.observe_h1_proxy().await;
            f.start_server(f.cancel.clone());
            let forced_cancel = f.cancel.child_token();
            let _forced_guard = forced_cancel.clone().drop_guard();
            f.release_ports(false);
            let forced = tokio::spawn(f.runtime(f.client.clone(), forced_cancel.clone()));
            let expected = match (forced_protocol, tls) {
                (TunnelProtocol::Http2, true) => None,
                (TunnelProtocol::Http2, false) => Some(*b"PRI "),
                (TunnelProtocol::Websocket, _) => Some(*b"GET "),
                _ => unreachable!(),
            };
            // Observe multiple real attempts. An accidental fallback would send
            // POST (or a different protocol) instead of retrying the forced mode.
            for _ in 0..3 {
                let attempt = timeout(Duration::from_secs(5), attempts.recv())
                    .await
                    .expect("forced client never attempted negotiation")
                    .expect("observer stopped unexpectedly");
                assert_eq!(attempt, expected, "{forced_protocol:?}, tls={tls}");
            }
            assert!(!forced.is_finished(), "forced client runtime stopped");
            let mut forward = TcpStream::connect(f.forwards[0]).await.unwrap();
            assert!(
                timeout(Duration::from_secs(1), forward.read_u8())
                    .await
                    .expect("unauthenticated local connection was not closed")
                    .is_err(),
                "forced mode unexpectedly forwarded through HTTP/1.1"
            );
            assert_eq!(f.accepted.load(Ordering::SeqCst), 0);
            forced_cancel.cancel();
            timeout(Duration::from_secs(3), forced)
                .await
                .expect("forced client did not stop")
                .unwrap()
                .unwrap();
            while let Ok(attempt) = attempts.try_recv() {
                assert_eq!(attempt, expected, "forced mode attempted fallback");
            }

            // Reuse the same server, proxy, CA, key, routes and listening ports.
            // Auto must succeed, proving rejection was due to the forced mode.
            f.client.tunnel_protocol = TunnelProtocol::Auto;
            f.start_client();
            check_payload(f.connected(f.forwards[0], b'A').await).await;
            check_payload(f.connected(f.reverses[0], b'C').await).await;
            assert!(f.accepted.load(Ordering::SeqCst) >= 2);
            let mut used_http1 = false;
            while let Ok(attempt) = attempts.try_recv() {
                used_http1 |= attempt == Some(*b"POST");
            }
            assert!(used_http1, "Auto did not use the HTTP/1.1 fallback");
            f.stop().await;
        }
    }
}

#[tokio::test]
async fn wrong_key_never_reaches_any_target() {
    let mut f = Fixture::new(Protocol::Auto, false).await;
    f.client.auth_key = "different-key-0123456789abcdef0123456789".into();
    f.start();
    sleep(Duration::from_millis(500)).await;
    for address in f.forwards.iter().chain(&f.reverses) {
        let mut stream = TcpStream::connect(address).await.unwrap();
        assert!(
            timeout(Duration::from_secs(1), stream.read_u8())
                .await
                .unwrap()
                .is_err()
        );
    }
    assert_eq!(f.accepted.load(Ordering::SeqCst), 0);
    f.stop().await;
}
#[tokio::test]
async fn route_mismatch_rejects_registration() {
    let mut f = Fixture::new(Protocol::Auto, false).await;
    f.client.listeners[0].route = "unconfigured".into();
    f.start();
    sleep(Duration::from_millis(500)).await;
    assert_eq!(f.accepted.load(Ordering::SeqCst), 0);
    let mut tcp = TcpStream::connect(f.reverses[0]).await.unwrap();
    assert!(
        timeout(Duration::from_secs(1), tcp.read_u8())
            .await
            .unwrap()
            .is_err()
    );
    f.stop().await;
}
#[tokio::test]
async fn server_restart_closes_old_connections_and_restores_both_directions() {
    for transport in [TunnelProtocol::Websocket, TunnelProtocol::Webtransport] {
        let mut f = Fixture::new(Protocol::Auto, transport == TunnelProtocol::Webtransport).await;
        f.server.tunnel_protocol = transport;
        f.client.tunnel_protocol = transport;
        let mut server_cancel = f.cancel.child_token();
        f.start_server(server_cancel.clone());
        f.start_client();
        for _ in 0..3 {
            let mut old_forward = f.connected(f.forwards[0], b'A').await;
            let mut old_reverse = f.connected(f.reverses[0], b'C').await;
            server_cancel.cancel();
            // Only the server is cancelled: collect its completion before reusing
            // its port. Echo targets and the reconnecting client remain running.
            timeout(Duration::from_secs(3), f.tasks.join_next())
                .await
                .unwrap()
                .unwrap()
                .unwrap()
                .unwrap();
            for old in [&mut old_forward, &mut old_reverse] {
                assert!(
                    timeout(Duration::from_secs(2), old.read_u8())
                        .await
                        .unwrap()
                        .is_err()
                );
            }
            server_cancel = f.cancel.child_token();
            f.start_server(server_cancel.clone());
            check_payload(f.connected(f.forwards[1], b'B').await).await;
            check_payload(f.connected(f.reverses[1], b'D').await).await;
        }
        f.stop().await;
    }
}
#[tokio::test]
async fn second_client_cannot_replace_an_authenticated_client() {
    let mut f = Fixture::new(Protocol::Auto, false).await;
    f.start();
    let mut existing = f.connected(f.forwards[0], b'A').await;
    let mut other = f.client.clone();
    other.listeners.clear();
    let other_cancel = f.cancel.child_token();
    let running = f.runtime(other, other_cancel.clone());
    f.tasks.spawn(running);
    sleep(Duration::from_millis(500)).await;
    existing.write_all(b"still here").await.unwrap();
    let mut data = [0; 10];
    timeout(Duration::from_secs(2), existing.read_exact(&mut data))
        .await
        .unwrap()
        .unwrap();
    assert_eq!(&data, b"still here");
    other_cancel.cancel();
    drop(existing);
    f.stop().await;
}

#[tokio::test]
#[ignore = "requires NGINX_BIN; tests real 2-second proxy timeouts and restart"]
async fn nginx_idle_heartbeats_halfclose_and_restart() {
    timeout(Duration::from_secs(120), async {
        let binary = PathBuf::from(std::env::var_os("NGINX_BIN").expect("set NGINX_BIN"));
        for h2 in [false, true] {
            for tls in [false, true] {
                eprintln!("idle/restart: h2={h2}, tls={tls}");
                let mut f = Fixture::new(Protocol::Auto, false).await;
                f.server.tunnel_protocol = TunnelProtocol::Websocket;
                f.client.tunnel_protocol = TunnelProtocol::Websocket;
                let cert = f.files.path().join("edge.pem");
                let key = f.files.path().join("edge.key");
                let generated =
                    rcgen::generate_simple_self_signed(vec!["localhost".into()]).unwrap();
                std::fs::write(&cert, generated.cert.pem()).unwrap();
                std::fs::write(&key, generated.signing_key.serialize_pem()).unwrap();
                let delayed_target = f.target(b'P').await;
                let delayed_port = f.reserve_port();
                f.server.targets.push(tcpudp_http_tunnel::config::Target {
                    protocol: tcpudp_http_tunnel::config::Network::Tcp,
                    name: "delayed".into(),
                    address: delayed_target.to_string(),
                });
                f.client
                    .listeners
                    .push(tcpudp_http_tunnel::config::Listener {
                        protocol: tcpudp_http_tunnel::config::Network::Tcp,
                        listen: delayed_port,
                        route: "delayed".into(),
                    });
                let delayed_reverse_target = f.target(b'P').await;
                let delayed_reverse_port = f.reserve_port();
                f.client.targets.push(tcpudp_http_tunnel::config::Target {
                    protocol: tcpudp_http_tunnel::config::Network::Tcp,
                    name: "delayed-reverse".into(),
                    address: delayed_reverse_target.to_string(),
                });
                f.server
                    .listeners
                    .push(tcpudp_http_tunnel::config::Listener {
                        protocol: tcpudp_http_tunnel::config::Network::Tcp,
                        listen: delayed_reverse_port,
                        route: "delayed-reverse".into(),
                    });
                f.start_server(f.cancel.clone());
                let inner_hop = support::nginx::Hop {
                    binary: &binary,
                    directory: f.files.path(),
                    name: "idle-inner",
                    upstream: f.server.listen.unwrap(),
                    route: "/relay",
                    upstream_route: "/tunnel",
                    tls: None,
                    http2: false,
                };
                let (inner, inner_address) = inner_hop.start_at(2, None).await.unwrap();
                let outer_hop = support::nginx::Hop {
                    binary: &binary,
                    directory: f.files.path(),
                    name: "idle-outer",
                    upstream: inner_address,
                    route: "/edge/tcp",
                    upstream_route: "/relay",
                    tls: tls.then_some((cert.as_path(), key.as_path())),
                    http2: h2,
                };
                let (outer, outer_address) = outer_hop.start_at(2, None).await.unwrap();
                f.client.server = Some(format!(
                    "{}://localhost:{}/edge/tcp?route=test",
                    if tls { "https" } else { "http" },
                    outer_address.port()
                ));
                if tls {
                    f.client.ca_cert = Some(cert);
                }
                f.start_client();
                let mut forward = f.connected(f.forwards[0], b'A').await;
                let mut reverse = f.connected(f.reverses[0], b'C').await;
                let mut delayed = f.connected(delayed_port, b'P').await;
                let mut delayed_reverse = f.connected(delayed_reverse_port, b'P').await;
                for tcp in [&mut delayed, &mut delayed_reverse] {
                    tcp.write_all(b"reply after FIN and long idle")
                        .await
                        .unwrap();
                    tcp.shutdown().await.unwrap();
                }
                // Both directions and control must survive > 3 * Nginx timeout.
                sleep(Duration::from_secs(7)).await;
                for name in ["idle-inner.log", "idle-outer.log"] {
                    let log = std::fs::read_to_string(f.files.path().join(name)).unwrap();
                    assert!(!log.contains("timed out"), "unexpected idle timeout: {log}");
                }
                for tcp in [&mut forward, &mut reverse] {
                    tcp.write_all(b"no injected heartbeat bytes").await.unwrap();
                    let mut bytes = [0; 27];
                    timeout(Duration::from_secs(2), tcp.read_exact(&mut bytes))
                        .await
                        .unwrap()
                        .unwrap();
                    assert_eq!(&bytes, b"no injected heartbeat bytes");
                }
                for tcp in [&mut delayed, &mut delayed_reverse] {
                    let mut bytes = Vec::new();
                    timeout(Duration::from_secs(3), tcp.read_to_end(&mut bytes))
                        .await
                        .unwrap()
                        .unwrap();
                    assert_eq!(bytes, b"reply after FIN and long idle");
                }
                // A TCP write-half close still permits delayed downstream bytes.
                check_payload(f.connected(f.forwards[1], b'B').await).await;
                check_payload(f.connected(f.reverses[1], b'D').await).await;
                drop(outer);
                assert!(
                    timeout(Duration::from_secs(8), forward.read_u8())
                        .await
                        .unwrap()
                        .is_err()
                );
                assert!(
                    timeout(Duration::from_secs(8), reverse.read_u8())
                        .await
                        .unwrap()
                        .is_err()
                );
                let outer_hop = support::nginx::Hop {
                    binary: &binary,
                    directory: f.files.path(),
                    name: "idle-outer-restart",
                    upstream: inner_address,
                    route: "/edge/tcp",
                    upstream_route: "/relay",
                    tls: if tls {
                        Some((f.client.ca_cert.as_deref().unwrap(), key.as_path()))
                    } else {
                        None
                    },
                    http2: h2,
                };
                let (new_outer, _) = outer_hop.start_at(2, Some(outer_address)).await.unwrap();
                check_payload(f.connected(f.forwards[0], b'A').await).await;
                check_payload(f.connected(f.reverses[0], b'C').await).await;
                // Completed streams expose the same stable client affinity key,
                // while individual data/control tunnel pairs use distinct IDs.
                let access =
                    std::fs::read_to_string(f.files.path().join("idle-inner-access.log")).unwrap();
                let keys: std::collections::HashSet<_> = access
                    .lines()
                    .filter(|line| line.starts_with("POST ") || line.starts_with("GET "))
                    .filter_map(|line| line.split(" | ").nth(1))
                    .collect();
                assert_eq!(
                    keys.len(),
                    1,
                    "all control/data pairs must share backend affinity: {access}"
                );
                assert_eq!(keys.iter().next().unwrap().len(), 64);
                drop(new_outer);
                drop(inner);
                f.stop().await;
            }
        }
    })
    .await
    .unwrap();
}

#[tokio::test]
async fn target_half_close_does_not_end_client_upload() {
    let mut f = Fixture::new(Protocol::Auto, false).await;
    let listener = test_listener();
    f.server.targets[0].address = listener.local_addr().unwrap().to_string();
    let (done, completed) = tokio::sync::oneshot::channel();
    f.tasks.spawn(async move {
        let (mut socket, _) = listener.accept().await?;
        socket.write_all(b"A").await?;
        socket.shutdown().await?;
        let mut received = Vec::new();
        socket.read_to_end(&mut received).await?;
        assert_eq!(received, b"request after peer EOF");
        let _ = done.send(());
        Ok(())
    });
    f.start();
    let mut tcp = f.connected(f.forwards[0], b'A').await;
    assert!(
        timeout(Duration::from_secs(2), tcp.read_u8())
            .await
            .unwrap()
            .is_err()
    );
    sleep(Duration::from_millis(1100)).await;
    tcp.write_all(b"request after peer EOF").await.unwrap();
    tcp.shutdown().await.unwrap();
    timeout(Duration::from_secs(2), completed)
        .await
        .unwrap()
        .unwrap();
    f.stop().await;
}

#[tokio::test]
async fn connection_limit_is_shared_by_both_directions_and_released() {
    let mut f = Fixture::new(Protocol::Auto, false).await;
    f.server.max_connections = 1;
    f.client.max_connections = 1;
    f.start();
    let forward = f.connected(f.forwards[0], b'A').await;
    let mut rejected = TcpStream::connect(f.reverses[0]).await.unwrap();
    assert!(
        timeout(Duration::from_secs(2), rejected.read_u8())
            .await
            .unwrap()
            .is_err()
    );
    drop(forward);
    check_payload(f.connected(f.reverses[0], b'C').await).await;
    check_payload(f.connected(f.forwards[0], b'A').await).await;
    f.stop().await;
}

#[tokio::test]
async fn http1_minimum_physical_limit_supports_both_business_directions() {
    for tls in [false, true] {
        let mut f = Fixture::new(Protocol::Http1, tls).await;
        f.client.tunnel_protocol = TunnelProtocol::Http1;
        // Paired POSTs use two physical connections for control and two for data.
        f.server.max_http_connections = 4;
        f.start();
        let active = f.connected(f.forwards[0], b'A').await;
        let mut extra = TcpStream::connect(f.server.listen.unwrap()).await.unwrap();
        let _ = extra
            .write_all(b"GET /healthz HTTP/1.1\r\nHost: localhost\r\nConnection: close\r\n\r\n")
            .await;
        let mut response = Vec::new();
        let _ = timeout(Duration::from_secs(2), extra.read_to_end(&mut response))
            .await
            .expect("physical connection beyond the limit was not closed");
        assert!(response.is_empty());
        check_payload(active).await;
        check_payload(f.connected(f.reverses[0], b'C').await).await;
        check_payload(f.connected(f.forwards[0], b'A').await).await;
        f.stop().await;
    }
}

#[test]
fn insufficient_http1_physical_limits_and_reserved_health_path_are_rejected() {
    let base = format!("mode: server\nauth_key: '{KEY}'\nlisten: '127.0.0.1:8080'\n");
    for protocol in ["http1", "auto"] {
        for limit in [2, 3] {
            assert!(
                Config::parse(&format!(
                    "{base}tunnel_protocol: {protocol}\nmax_http_connections: {limit}\n"
                ))
                .is_err()
            );
        }
        assert!(
            Config::parse(&format!(
                "{base}tunnel_protocol: {protocol}\nmax_http_connections: 4\n"
            ))
            .is_ok()
        );
    }
    for protocol in ["websocket", "auto"] {
        assert!(
            Config::parse(&format!(
                "{base}tunnel_protocol: {protocol}\npath: /healthz\n"
            ))
            .is_err()
        );
    }
}

#[test]
fn example_configurations_match_and_require_replacing_the_key() {
    for source in [
        include_str!("../config/server.yml"),
        include_str!("../config/client.yml"),
    ] {
        assert!(tcpudp_http_tunnel::config::ServiceConfig::parse(source).is_err());
        assert!(
            tcpudp_http_tunnel::config::ServiceConfig::parse(
                &source.replace("REPLACE_WITH_SAME_RANDOM_SECRET_ON_BOTH_SIDES", KEY)
            )
            .is_ok()
        );
    }
}

#[tokio::test]
async fn websocket_physical_limit_covers_forward_and_handed_off_reverse_streams() {
    for reverse in [false, true] {
        let mut f = Fixture::new(Protocol::Auto, false).await;
        f.server.tunnel_protocol = TunnelProtocol::Websocket;
        f.client.tunnel_protocol = TunnelProtocol::Websocket;
        // Exactly one control connection and one active data connection.
        f.server.max_http_connections = 2;
        f.start();
        let active = if reverse {
            f.connected(f.reverses[0], b'C').await
        } else {
            f.connected(f.forwards[0], b'A').await
        };
        let mut probe = TcpStream::connect(f.server.listen.unwrap()).await.unwrap();
        let _ = probe
            .write_all(b"GET /healthz HTTP/1.1\r\nHost: localhost\r\nConnection: close\r\n\r\n")
            .await;
        let mut response = Vec::new();
        let _ = timeout(Duration::from_secs(2), probe.read_to_end(&mut response))
            .await
            .unwrap();
        assert!(
            response.is_empty(),
            "active WS released its physical permit early"
        );
        drop(active);
        // A new stream must be accepted after the old one is dropped.
        check_payload(f.connected(f.forwards[0], b'A').await).await;
        f.stop().await;
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn webtransport_bidirectional_concurrent_half_close() {
    for auto in [false, true] {
        let mut f = Fixture::new(Protocol::Auto, true).await;
        f.server.tunnel_protocol = TunnelProtocol::Webtransport;
        f.client.tunnel_protocol = if auto {
            TunnelProtocol::Auto
        } else {
            TunnelProtocol::Webtransport
        };
        f.start();
        let mut tasks = JoinSet::new();
        for i in 0..32 {
            let index = i % 2;
            let forward = f.connected(f.forwards[index], b'A' + index as u8).await;
            let reverse = f.connected(f.reverses[index], b'C' + index as u8).await;
            tasks.spawn(check_payload(forward));
            tasks.spawn(check_payload(reverse));
        }
        while let Some(result) = tasks.join_next().await {
            result.unwrap();
        }
        f.stop().await;
    }
}
