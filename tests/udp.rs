#[allow(dead_code)]
mod support {
    pub mod nginx;
}
use std::{
    collections::HashSet,
    net::SocketAddr,
    sync::{
        Arc, Mutex, OnceLock,
        atomic::{AtomicUsize, Ordering},
    },
    time::Duration,
};
use tcpudp_http_tunnel::{
    config::{Config, Network, TunnelProtocol},
    runtime,
};
use tokio::{
    io::{AsyncReadExt, AsyncWriteExt},
    net::{TcpListener, TcpStream, UdpSocket},
    task::JoinSet,
    time::{sleep, timeout},
};
use tokio_util::sync::CancellationToken;
const KEY: &str = "udp-test-0123456789abcdef0123456789";
static USED_ADDRESSES: OnceLock<Mutex<HashSet<SocketAddr>>> = OnceLock::new();
fn reserve_tcp() -> std::net::TcpListener {
    let mut used = USED_ADDRESSES.get_or_init(Mutex::default).lock().unwrap();
    loop {
        let socket = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        if used.insert(socket.local_addr().unwrap()) {
            return socket;
        }
    }
}
fn reserve_udp(ipv6: bool) -> std::net::UdpSocket {
    let mut used = USED_ADDRESSES.get_or_init(Mutex::default).lock().unwrap();
    loop {
        let socket =
            std::net::UdpSocket::bind(if ipv6 { "[::1]:0" } else { "127.0.0.1:0" }).unwrap();
        if used.insert(socket.local_addr().unwrap()) {
            return socket;
        }
    }
}
fn reserve_tcp_udp() -> (std::net::TcpListener, std::net::UdpSocket) {
    let mut used = USED_ADDRESSES.get_or_init(Mutex::default).lock().unwrap();
    loop {
        let udp = std::net::UdpSocket::bind("127.0.0.1:0").unwrap();
        let address = udp.local_addr().unwrap();
        if used.contains(&address) {
            continue;
        }
        if let Ok(tcp) = std::net::TcpListener::bind(address) {
            used.insert(address);
            return (tcp, udp);
        }
    }
}
fn udp_socket(ipv6: bool) -> UdpSocket {
    let socket = reserve_udp(ipv6);
    socket.set_nonblocking(true).unwrap();
    UdpSocket::from_std(socket).unwrap()
}
fn tcp_listener() -> TcpListener {
    let socket = reserve_tcp();
    socket.set_nonblocking(true).unwrap();
    TcpListener::from_std(socket).unwrap()
}

struct Fixture {
    server: Config,
    client: Config,
    forward: SocketAddr,
    reverse: SocketAddr,
    tasks: JoinSet<anyhow::Result<()>>,
    cancel: CancellationToken,
    files: tempfile::TempDir,
    peers: Arc<Mutex<HashSet<SocketAddr>>>,
    packets: Arc<AtomicUsize>,
    forbidden_packets: Arc<AtomicUsize>,
    ready: SocketAddr,
    tcp_reservations: Vec<std::net::TcpListener>,
    udp_reservations: Vec<std::net::UdpSocket>,
}
impl Drop for Fixture {
    fn drop(&mut self) {
        self.cancel.cancel();
    }
}
impl Fixture {
    async fn new(mode: &str) -> Self {
        // Hold runtime addresses while target sockets are created, and never
        // recycle a test address during this process's remaining fixtures.
        let (tunnel_tcp, tunnel_udp) = reserve_tcp_udp();
        let tcp_reservations = vec![tunnel_tcp, reserve_tcp()];
        let udp_reservations = vec![reserve_udp(false), reserve_udp(false), tunnel_udp];
        let http = tcp_reservations[0].local_addr().unwrap();
        let ready = tcp_reservations[1].local_addr().unwrap();
        let forward = udp_reservations[0].local_addr().unwrap();
        let reverse = udp_reservations[1].local_addr().unwrap();
        let common = format!(
            "auth_key: '{KEY}'\nheartbeat_interval: 1s\npeer_timeout: 6s\nconnect_timeout: 2s\nudp_idle_timeout: 30s\n"
        );
        let server = Config::parse(&format!("mode: 'server'\nlisten: '{http}'\n{common}")).unwrap();
        let client = Config::parse(&format!("mode: 'client'\nserver: 'http://{http}/tunnel'\nreconnect:\n  min_interval: 100ms\n  max_interval: 200ms\n{common}")).unwrap();
        let mut f = Self {
            server,
            client,
            forward,
            reverse,
            tasks: JoinSet::new(),
            cancel: CancellationToken::new(),
            files: tempfile::tempdir().unwrap(),
            peers: Arc::new(Mutex::new(HashSet::new())),
            packets: Arc::new(AtomicUsize::new(0)),
            forbidden_packets: Arc::new(AtomicUsize::new(0)),
            ready,
            tcp_reservations,
            udp_reservations,
        };
        let target = f.echo(false).await;
        let reverse_target = f.echo(false).await;
        f.server.targets.push(tcpudp_http_tunnel::config::Target {
            name: "udp-forward".into(),
            address: target.to_string(),
            protocol: Network::Udp,
        });
        f.client
            .listeners
            .push(tcpudp_http_tunnel::config::Listener {
                listen: forward,
                route: "udp-forward".into(),
                protocol: Network::Udp,
            });
        f.client.targets.push(tcpudp_http_tunnel::config::Target {
            name: "udp-reverse".into(),
            address: reverse_target.to_string(),
            protocol: Network::Udp,
        });
        f.server
            .listeners
            .push(tcpudp_http_tunnel::config::Listener {
                listen: reverse,
                route: "udp-reverse".into(),
                protocol: Network::Udp,
            });
        // A TCP probe observes the same authenticated control session without
        // adding UDP retries, source sockets, or packets to the UDP assertions.
        let readiness = tcp_listener();
        let readiness_target = readiness.local_addr().unwrap();
        let cancel = f.cancel.clone();
        f.tasks.spawn(async move {
            loop {
                let (mut socket, _) = tokio::select! {
                    _ = cancel.cancelled() => return Ok(()),
                    accepted = readiness.accept() => accepted?,
                };
                let echo = async {
                    let mut bytes = Vec::new();
                    socket.read_to_end(&mut bytes).await?;
                    socket.write_all(&bytes).await?;
                    socket.shutdown().await
                };
                tokio::select! {
                    _ = cancel.cancelled() => return Ok(()),
                    _ = echo => {},
                }
            }
        });
        f.server.targets.push(tcpudp_http_tunnel::config::Target {
            name: "fixture-ready".into(),
            address: readiness_target.to_string(),
            protocol: Network::Tcp,
        });
        f.client
            .listeners
            .push(tcpudp_http_tunnel::config::Listener {
                listen: ready,
                route: "fixture-ready".into(),
                protocol: Network::Tcp,
            });
        let tls = mode.starts_with("wss") || mode.starts_with("https") || mode == "webtransport";
        f.server.tunnel_protocol = if mode == "webtransport" {
            TunnelProtocol::Webtransport
        } else if mode.ends_with('2') {
            TunnelProtocol::Http2
        } else if mode.starts_with("http") {
            TunnelProtocol::Http1
        } else {
            TunnelProtocol::Websocket
        };
        // Exercise automatic fallback when the server rejects WebSocket.
        f.client.tunnel_protocol = if mode == "webtransport" {
            TunnelProtocol::Webtransport
        } else if mode.starts_with("ws") {
            TunnelProtocol::Websocket
        } else {
            TunnelProtocol::Auto
        };
        if tls {
            let cert = f.files.path().join("cert.pem");
            let key = f.files.path().join("key.pem");
            let generated = rcgen::generate_simple_self_signed(vec!["localhost".into()]).unwrap();
            std::fs::write(&cert, generated.cert.pem()).unwrap();
            std::fs::write(&key, generated.signing_key.serialize_pem()).unwrap();
            f.server.tls_cert = Some(cert.clone());
            f.server.tls_key = Some(key);
            f.client.ca_cert = Some(cert);
            f.client.server = Some(format!("https://localhost:{}/tunnel", http.port()));
        }
        f
    }
    async fn echo(&mut self, multiple: bool) -> SocketAddr {
        let socket = udp_socket(false);
        let addr = socket.local_addr().unwrap();
        let cancel = self.cancel.clone();
        let peers = self.peers.clone();
        let packets = self.packets.clone();
        let forbidden = self.forbidden_packets.clone();
        self.tasks.spawn(async move {
            let mut buffer = vec![0; 65_536];
            loop { tokio::select! {
                _ = cancel.cancelled() => return Ok(()),
                result = socket.recv_from(&mut buffer) => {
                    let (len, peer) = result?;
                    peers.lock().unwrap().insert(peer); packets.fetch_add(1, Ordering::SeqCst);
                    if &buffer[..len] == b"must not replay" { forbidden.fetch_add(1, Ordering::SeqCst); }
                    socket.send_to(&buffer[..len], peer).await?;
                    if multiple { socket.send_to(b"second", peer).await?; socket.send_to(&[], peer).await?; }
                }
            } }
        });
        addr
    }
    fn release_ports(&mut self, server: bool) {
        let config = if server { &self.server } else { &self.client };
        let tcp_addresses: HashSet<_> = config
            .listen
            .into_iter()
            .chain(
                config
                    .listeners
                    .iter()
                    .filter(|rule| rule.protocol == Network::Tcp)
                    .map(|rule| rule.listen),
            )
            .collect();
        let udp_addresses: HashSet<_> = config
            .listeners
            .iter()
            .filter(|rule| rule.protocol == Network::Udp)
            .map(|rule| rule.listen)
            .chain(config.listen)
            .collect();
        self.tcp_reservations
            .retain(|socket| !tcp_addresses.contains(&socket.local_addr().unwrap()));
        self.udp_reservations
            .retain(|socket| !udp_addresses.contains(&socket.local_addr().unwrap()));
    }
    fn start(&mut self) {
        self.start_server(self.cancel.clone());
        self.start_client();
    }
    fn start_server(&mut self, cancel: CancellationToken) {
        self.release_ports(true);
        self.tasks.spawn(runtime::run(self.server.clone(), cancel));
    }
    fn start_client(&mut self) {
        self.release_ports(false);
        self.tasks
            .spawn(runtime::run(self.client.clone(), self.cancel.clone()));
    }
    async fn ready(&self) {
        timeout(Duration::from_secs(12), async {
            loop {
                let probe = async {
                    let mut socket = TcpStream::connect(self.ready).await?;
                    socket.write_all(b"UDP fixture ready").await?;
                    socket.shutdown().await?;
                    let mut response = Vec::new();
                    socket.read_to_end(&mut response).await?;
                    Ok::<_, std::io::Error>(response == b"UDP fixture ready")
                };
                if let Ok(Ok(true)) = timeout(Duration::from_secs(3), probe).await {
                    return;
                }
                sleep(Duration::from_millis(25)).await;
            }
        })
        .await
        .expect("authenticated TCP readiness route did not become ready");
    }
    async fn stop(mut self) {
        self.cancel.cancel();
        timeout(Duration::from_secs(4), async {
            while let Some(r) = self.tasks.join_next().await {
                r.unwrap().unwrap();
            }
        })
        .await
        .unwrap();
    }
}
async fn connected(address: SocketAddr) -> UdpSocket {
    let socket = udp_socket(address.is_ipv6());
    socket.connect(address).await.unwrap();
    // Fixture::ready has already observed control-session authentication. Send
    // exactly one datagram while this source's data tunnel is established: a
    // retry here could leave extra echoed probes ahead of real test payloads.
    socket.send(b"ready").await.unwrap();
    let mut buf = [0; 64];
    let length = timeout(Duration::from_secs(12), socket.recv(&mut buf))
        .await
        .expect("UDP authenticated route should become ready")
        .unwrap();
    assert_eq!(&buf[..length], b"ready");
    socket
}
async fn exchange(socket: &UdpSocket, data: &[u8]) {
    socket.send(data).await.unwrap();
    let mut reply = vec![0; 65_536];
    let len = timeout(Duration::from_secs(3), socket.recv(&mut reply))
        .await
        .expect("UDP reply timed out")
        .unwrap();
    assert_eq!(&reply[..len], data);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn udp_all_transports_boundaries_sources_and_reverse() {
    for mode in [
        "ws",
        "wss",
        "http1",
        "http2",
        "https1",
        "https2",
        "webtransport",
    ] {
        let mut f = Fixture::new(mode).await;
        f.start();
        f.ready().await;
        let forward = connected(f.forward).await;
        let reverse = connected(f.reverse).await;
        let observed = f.peers.lock().unwrap().len();
        for size in [0, 1, 64, 1200, 8192, 0, 17] {
            let bytes = (0..size).map(|i| (i * 31) as u8).collect::<Vec<_>>();
            exchange(&forward, &bytes).await;
            exchange(&reverse, &bytes).await;
        }
        assert_eq!(
            f.peers.lock().unwrap().len(),
            observed,
            "one target socket reused per source"
        );
        let mut clients = JoinSet::new();
        for id in 0u8..16 {
            let address = if id % 2 == 0 { f.forward } else { f.reverse };
            clients.spawn(async move {
                let socket = connected(address).await;
                for _ in 0..8 {
                    exchange(&socket, &[id; 123]).await;
                }
            });
        }
        while let Some(r) = clients.join_next().await {
            r.unwrap();
        }
        assert_eq!(
            f.peers.lock().unwrap().len(),
            observed + 16,
            "each source has an isolated target socket"
        );
        f.stop().await;
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn webtransport_mixed_tcp_udp_preserves_streams_and_recovers_from_packet_loss() {
    // UDP and QUIC Datagram do not guarantee delivery. Under mixed load,
    // especially with small OS socket buffers, assert bounded progress and
    // exact received contents rather than requiring every first send to arrive.
    // The dedicated boundary test still exercises empty and one-byte datagrams.
    async fn exchange_with_retries(socket: &UdpSocket, id: u8, packets: &[Vec<u8>], seq: usize) {
        let size = packets[seq].len();
        timeout(Duration::from_secs(3), async {
            let mut sends = 0;
            let mut ticks = tokio::time::interval(Duration::from_millis(250));
            ticks.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
            let mut reply = vec![0; 65_536];
            loop {
                tokio::select! {
                    _ = ticks.tick(), if sends < 6 => {
                        let sent = socket.send(&packets[seq]).await.unwrap_or_else(|error|
                            panic!("UDP source={id} seq={seq} size={size} send failed: {error}"));
                        assert_eq!(sent, size);
                        sends += 1;
                    }
                    received = socket.recv(&mut reply) => {
                        let len = received.unwrap_or_else(|error|
                            panic!("UDP source={id} seq={seq} size={size} receive failed: {error}"));
                        assert!(len >= 8, "UDP source={id} seq={seq}: truncated header ({len} bytes)");
                        assert_eq!(&reply[..4], b"MUDP", "UDP source={id} seq={seq}: invalid header");
                        assert_eq!(reply[4], id, "UDP source={id} seq={seq}: crossed source");
                        let received_seq = usize::from(reply[5]);
                        assert!(received_seq <= seq, "UDP source={id}: unsent sequence {received_seq}, current={seq}");
                        assert_eq!(&reply[..len], packets[received_seq],
                            "UDP source={id} seq={received_seq}: changed length or contents");
                        if received_seq == seq {
                            return;
                        }
                        // A retried old request may arrive late or out of order.
                        // Validate it before discarding it; it cannot satisfy
                        // the current request's progress assertion.
                    }
                }
            }
        })
        .await
        .unwrap_or_else(|_| panic!("UDP source={id} seq={seq} size={size}: no reply within 3s / at most 6 sends"));
    }

    let mut f = Fixture::new("webtransport").await;
    let dropped = Arc::new(AtomicUsize::new(0));
    for reverse in [false, true] {
        let target = udp_socket(false);
        let address = target.local_addr().unwrap().to_string();
        if reverse {
            f.client.targets[0].address = address;
        } else {
            f.server.targets[0].address = address;
        }
        let cancel = f.cancel.clone();
        let peers = f.peers.clone();
        let dropped = dropped.clone();
        f.tasks.spawn(async move {
            let mut seen = HashSet::new();
            let mut data = vec![0; 65_536];
            loop {
                let (len, peer) = tokio::select! {
                    _ = cancel.cancelled() => return Ok(()),
                    result = target.recv_from(&mut data) => result?,
                };
                peers.lock().unwrap().insert(peer);
                // Deliberately lose the first request from every source to
                // exercise application retry on the same UDP association.
                if seen.insert(peer) {
                    dropped.fetch_add(1, Ordering::Relaxed);
                    continue;
                }
                target.send_to(&data[..len], peer).await?;
            }
        });
    }
    let mut tcp_addresses = Vec::new();
    for reverse in [false, true] {
        let target = tcp_listener();
        let address = target.local_addr().unwrap();
        let reservation = reserve_tcp();
        let listen = reservation.local_addr().unwrap();
        f.tcp_reservations.push(reservation);
        tcp_addresses.push(listen);
        let route = if reverse {
            "mixed-reverse"
        } else {
            "mixed-forward"
        };
        let rule = tcpudp_http_tunnel::config::Listener {
            protocol: Network::Tcp,
            listen,
            route: route.into(),
        };
        let target_rule = tcpudp_http_tunnel::config::Target {
            protocol: Network::Tcp,
            name: route.into(),
            address: address.to_string(),
        };
        if reverse {
            f.server.listeners.push(rule);
            f.client.targets.push(target_rule);
        } else {
            f.client.listeners.push(rule);
            f.server.targets.push(target_rule);
        }
        let cancel = f.cancel.clone();
        f.tasks.spawn(async move {
            let mut tasks = JoinSet::new();
            loop {
                tokio::select! {
                    _ = cancel.cancelled() => return Ok(()),
                    Some(result) = tasks.join_next(), if !tasks.is_empty() => { result??; },
                    accepted = target.accept() => {
                        let (mut stream, _) = accepted?;
                        tasks.spawn(async move {
                            // Reply only after the peer's FIN to verify half-close
                            // while native UDP datagrams share the same session.
                            let mut bytes = Vec::new();
                            stream.read_to_end(&mut bytes).await?;
                            stream.write_all(&bytes).await?;
                            stream.shutdown().await
                        });
                    }
                }
            }
        });
    }
    f.start();
    f.ready().await;
    let mut jobs = JoinSet::new();
    for id in 0u8..16 {
        let tcp_address = tcp_addresses[id as usize % 2];
        let udp_address = if id % 2 == 0 { f.forward } else { f.reverse };
        jobs.spawn(async move {
            let mut stream = TcpStream::connect(tcp_address).await.unwrap();
            let payload = vec![id; 256 * 1024];
            stream.write_all(&payload).await.unwrap();
            stream.shutdown().await.unwrap();
            let mut received = Vec::new();
            stream.read_to_end(&mut received).await.unwrap();
            assert_eq!(received, payload);
        });
        jobs.spawn(async move {
            let socket = udp_socket(false);
            socket.connect(udp_address).await.unwrap();
            let packets: Vec<_> = [16, 64, 8192, 32, 1200, 8192, 17, 48]
                .into_iter()
                .enumerate()
                .map(|(seq, size)| {
                    let mut bytes = (0..size)
                        .map(|index| id.wrapping_mul(31) ^ index as u8 ^ seq as u8)
                        .collect::<Vec<_>>();
                    bytes[..4].copy_from_slice(b"MUDP");
                    bytes[4] = id;
                    bytes[5] = seq as u8;
                    bytes[6..8].copy_from_slice(&(size as u16).to_be_bytes());
                    bytes
                })
                .collect();
            for seq in 0..packets.len() {
                exchange_with_retries(&socket, id, &packets, seq).await;
            }
        });
    }
    timeout(Duration::from_secs(15), async {
        while let Some(result) = jobs.join_next().await {
            result.unwrap();
        }
    })
    .await
    .expect("concurrent TCP streams and UDP associations must all make progress");
    assert_eq!(f.peers.lock().unwrap().len(), 16);
    assert_eq!(dropped.load(Ordering::Relaxed), 16);
    f.stop().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn udp_tcp_same_port_and_multiple_target_replies() {
    let mut f = Fixture::new("wss").await;
    let (tcp_reservation, udp_reservation) = reserve_tcp_udp();
    f.forward = udp_reservation.local_addr().unwrap();
    f.client.listeners[0].listen = f.forward;
    f.tcp_reservations.push(tcp_reservation);
    f.udp_reservations.push(udp_reservation);
    let echo = f.echo(true).await;
    f.server.targets[0].address = echo.to_string();
    let tcp = tcp_listener();
    let target = tcp.local_addr().unwrap();
    let cancel = f.cancel.clone();
    f.tasks.spawn(async move { tokio::select! { _ = cancel.cancelled() => Ok(()), result = async {
        let (mut socket, _) = tcp.accept().await?; let mut bytes = Vec::new(); socket.read_to_end(&mut bytes).await?;
        socket.write_all(&bytes).await?; socket.shutdown().await?; Ok(())
    } => result } });
    f.client
        .listeners
        .push(tcpudp_http_tunnel::config::Listener {
            protocol: Network::Tcp,
            listen: f.forward,
            route: "tcp".into(),
        });
    f.server.targets.push(tcpudp_http_tunnel::config::Target {
        protocol: Network::Tcp,
        name: "tcp".into(),
        address: target.to_string(),
    });
    f.start();
    f.ready().await;
    let udp = connected(f.forward).await;
    let mut data = [0; 64];
    assert_eq!(
        timeout(Duration::from_secs(2), udp.recv(&mut data))
            .await
            .unwrap()
            .unwrap(),
        6
    );
    assert_eq!(&data[..6], b"second");
    assert_eq!(
        timeout(Duration::from_secs(2), udp.recv(&mut data))
            .await
            .unwrap()
            .unwrap(),
        0
    );
    let mut tcp = TcpStream::connect(f.forward).await.unwrap();
    tcp.write_all(b"tcp still works").await.unwrap();
    tcp.shutdown().await.unwrap();
    let mut data = Vec::new();
    timeout(Duration::from_secs(2), tcp.read_to_end(&mut data))
        .await
        .unwrap()
        .unwrap();
    assert_eq!(data, b"tcp still works");
    f.stop().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn udp_idle_releases_shared_limit_despite_heartbeats() {
    for mode in ["ws", "webtransport"] {
        check_udp_idle_releases_shared_limit(mode).await;
    }
}

async fn check_udp_idle_releases_shared_limit(mode: &str) {
    let mut f = Fixture::new(mode).await;
    f.server.max_connections = 1;
    f.client.max_connections = 1;
    f.server.udp_idle_timeout_secs = 2;
    f.client.udp_idle_timeout_secs = 2;
    // A TCP readiness probe would temporarily consume the only permit, even
    // after its application EOF while transport shutdown is still finishing.
    // Acquire that permit with the actual first UDP source instead. This test
    // target acknowledges its readiness probe only once, so queued retries can
    // never leave additional replies ahead of the real payload assertions.
    const PROBE: &[u8] = b"fixture acquire sole UDP permit";
    const ACK: &[u8] = b"fixture sole UDP permit acquired";
    let target = udp_socket(false);
    f.server.targets[0].address = target.local_addr().unwrap().to_string();
    let cancel = f.cancel.clone();
    f.tasks.spawn(async move {
        let mut acknowledged = false;
        let mut data = [0; 1024];
        loop {
            let (length, peer) = tokio::select! {
                _ = cancel.cancelled() => return Ok(()),
                received = target.recv_from(&mut data) => received?,
            };
            if &data[..length] == PROBE {
                if !acknowledged {
                    target.send_to(ACK, peer).await?;
                    acknowledged = true;
                }
            } else {
                target.send_to(&data[..length], peer).await?;
            }
        }
    });
    f.start();
    let first = udp_socket(false);
    first.connect(f.forward).await.unwrap();
    timeout(Duration::from_secs(12), async {
        let mut data = [0; 64];
        loop {
            // Windows may report a queued startup ICMP refusal before the
            // runtime has bound its listener. Only this readiness phase retries.
            match first.send(PROBE).await {
                Ok(_) => {}
                Err(error)
                    if matches!(
                        error.kind(),
                        std::io::ErrorKind::ConnectionRefused | std::io::ErrorKind::ConnectionReset
                    ) => {}
                Err(error) => panic!("UDP readiness send failed: {error}"),
            }
            match timeout(Duration::from_millis(150), first.recv(&mut data)).await {
                Ok(Ok(length)) => {
                    assert_eq!(&data[..length], ACK);
                    return;
                }
                Ok(Err(error))
                    if matches!(
                        error.kind(),
                        std::io::ErrorKind::ConnectionRefused | std::io::ErrorKind::ConnectionReset
                    ) => {}
                Ok(Err(error)) => panic!("UDP readiness receive failed: {error}"),
                Err(_) => {}
            }
        }
    })
    .await
    .expect("first UDP source should acquire the shared permit");
    let second = udp_socket(false);
    second.connect(f.forward).await.unwrap();
    second.send(b"blocked").await.unwrap();
    let mut data = [0; 64];
    assert!(
        timeout(Duration::from_millis(300), second.recv(&mut data))
            .await
            .is_err()
    );
    // Keep the first association alive across its initial deadline.
    sleep(Duration::from_millis(1100)).await;
    exchange(&first, b"refresh").await;
    sleep(Duration::from_millis(1100)).await;
    exchange(&first, b"still alive").await;
    sleep(Duration::from_millis(2400)).await;
    exchange(&second, b"slot reclaimed").await;
    f.stop().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn udp_reconnect_new_association_no_replay() {
    for mode in ["wss", "webtransport"] {
        let mut f = Fixture::new(mode).await;
        let first_server = f.cancel.child_token();
        f.start_server(first_server.clone());
        f.start_client();
        f.ready().await;
        let forward = connected(f.forward).await;
        let reverse = connected(f.reverse).await;
        exchange(&forward, b"before restart").await;
        exchange(&reverse, b"before reverse restart").await;
        first_server.cancel();
        timeout(Duration::from_secs(4), f.tasks.join_next())
            .await
            .unwrap()
            .unwrap()
            .unwrap()
            .unwrap();
        // Allow the still-running client's control task to observe disconnect.
        sleep(Duration::from_millis(400)).await;
        forward.send(b"must not replay").await.unwrap();
        sleep(Duration::from_millis(300)).await;
        let before = f.packets.load(Ordering::SeqCst);
        f.start_server(f.cancel.clone());
        f.ready().await;
        assert_eq!(f.packets.load(Ordering::SeqCst), before);
        assert_eq!(f.forbidden_packets.load(Ordering::SeqCst), 0);
        exchange(&forward, b"after restart").await;
        exchange(&reverse, b"after reverse restart").await;
        assert_eq!(f.packets.load(Ordering::SeqCst), before + 2);
        assert_eq!(f.forbidden_packets.load(Ordering::SeqCst), 0);
        assert!(f.peers.lock().unwrap().len() >= 4);
        f.stop().await;
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn udp_wrong_key_unknown_route_and_protocol_mismatch_rejected() {
    for fault in ["key", "route", "protocol"] {
        let mut f = Fixture::new("ws").await;
        match fault {
            "key" => f.client.auth_key = "wrong-key-0123456789abcdef0123456789".into(),
            "route" => f.client.listeners[0].route = "not-allowed".into(),
            _ => f.server.targets[0].protocol = Network::Tcp,
        }
        f.start();
        let socket = udp_socket(false);
        socket.connect(f.forward).await.unwrap();
        sleep(Duration::from_millis(300)).await;
        for _ in 0..3 {
            socket.send(b"unauthorized").await.unwrap();
            sleep(Duration::from_millis(150)).await;
        }
        let mut data = [0; 32];
        assert!(
            timeout(Duration::from_millis(200), socket.recv(&mut data))
                .await
                .is_err()
        );
        assert_eq!(f.packets.load(Ordering::SeqCst), 0);
        f.stop().await;
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn udp_ipv6_target_and_maximum_datagram() {
    for mode in ["ws", "webtransport"] {
        check_udp_ipv6_target_and_maximum_datagram(mode).await;
    }
}

async fn check_udp_ipv6_target_and_maximum_datagram(mode: &str) {
    let mut f = Fixture::new(mode).await;
    let reservation = reserve_udp(true);
    f.forward = reservation.local_addr().unwrap();
    f.udp_reservations.push(reservation);
    f.client.listeners[0].listen = f.forward;
    let target = udp_socket(true);
    f.server.targets[0].address = target.local_addr().unwrap().to_string();
    let cancel = f.cancel.clone();
    f.tasks.spawn(async move { let mut data = vec![0; 65536]; loop { tokio::select! {
        _ = cancel.cancelled() => return Ok(()),
        r = target.recv_from(&mut data) => { let (len, peer) = r?; target.send_to(&data[..len],peer).await?; }
    } } });
    f.start();
    f.ready().await;
    let socket = connected(f.forward).await;
    // macOS limits UDP datagrams to net.inet.udp.maxdgram (normally 9216);
    // the Linux verification exercises the full protocol maximum over real sockets.
    let size = if cfg!(target_os = "linux") {
        65507
    } else {
        8192
    };
    exchange(&socket, &vec![0xa5; size]).await;
    if cfg!(target_os = "linux") {
        socket.send(&vec![0xcc; 65508]).await.unwrap();
        let mut buffer = vec![0; 65536];
        assert!(
            timeout(Duration::from_millis(200), socket.recv(&mut buffer))
                .await
                .is_err()
        );
    }
    exchange(&socket, &[]).await;
    f.stop().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
#[ignore = "requires NGINX_BIN; two real proxies with TLS and path rewriting"]
async fn udp_nginx_two_hops_idle_and_http_fallback() {
    let nginx = std::path::PathBuf::from(std::env::var_os("NGINX_BIN").expect("NGINX_BIN"));
    for mode in ["wss", "https1", "https2"] {
        let mut f = Fixture::new(mode).await;
        let cert = f.server.tls_cert.take().unwrap();
        let key = f.server.tls_key.take().unwrap();
        // HTTP/2 client terminates at Nginx; the backend hop is always HTTP/1.1.
        f.server.tunnel_protocol = if mode == "wss" {
            TunnelProtocol::Websocket
        } else {
            TunnelProtocol::Http1
        };
        if mode != "wss" {
            f.client.tunnel_protocol = if mode.ends_with('2') {
                TunnelProtocol::Http2
            } else {
                TunnelProtocol::Http1
            };
        }
        let (inner, address) = support::nginx::Hop {
            binary: &nginx,
            directory: f.files.path(),
            name: "inner",
            upstream: f.server.listen.unwrap(),
            route: "/internal",
            upstream_route: "/tunnel",
            tls: None,
            http2: false,
        }
        .start_at(2, None)
        .await
        .unwrap();
        let (outer, address) = support::nginx::Hop {
            binary: &nginx,
            directory: f.files.path(),
            name: "outer",
            upstream: address,
            route: "/helloworld",
            upstream_route: "/internal",
            tls: Some((&cert, &key)),
            http2: true,
        }
        .start_at(2, None)
        .await
        .unwrap();
        f.client.server = Some(format!("https://localhost:{}/helloworld", address.port()));
        f.start();
        f.ready().await;
        let socket = connected(f.forward).await;
        let reverse = connected(f.reverse).await;
        sleep(Duration::from_secs(5)).await;
        exchange(&socket, b"heartbeat kept nginx alive").await;
        exchange(&reverse, b"reverse UDP").await;
        f.stop().await;
        drop(outer);
        drop(inner);
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn udp_lost_application_packet_does_not_block_following_packets() {
    let mut f = Fixture::new("wss").await;
    let target = udp_socket(false);
    f.server.targets[0].address = target.local_addr().unwrap().to_string();
    let cancel = f.cancel.clone();
    f.tasks.spawn(async move {
        let mut data = [0; 4096];
        loop { tokio::select! {
            _ = cancel.cancelled() => return Ok(()),
            r = target.recv_from(&mut data) => {
                let (n, peer) = r?;
                if &data[..n] != b"intentionally dropped" { target.send_to(&data[..n], peer).await?; }
            }
        } }
    });
    f.start();
    f.ready().await;
    let socket = connected(f.forward).await;
    socket.send(b"intentionally dropped").await.unwrap();
    exchange(&socket, b"next datagram").await;
    let mut data = [0; 64];
    assert!(
        timeout(Duration::from_millis(200), socket.recv(&mut data))
            .await
            .is_err()
    );
    f.stop().await;
}
