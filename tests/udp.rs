#[allow(dead_code)]
mod support {
    pub mod nginx;
}
use std::{
    collections::HashSet,
    net::SocketAddr,
    sync::{
        Arc, Mutex,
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
fn port() -> SocketAddr {
    std::net::UdpSocket::bind("127.0.0.1:0")
        .unwrap()
        .local_addr()
        .unwrap()
}
fn http_port() -> SocketAddr {
    std::net::TcpListener::bind("127.0.0.1:0")
        .unwrap()
        .local_addr()
        .unwrap()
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
}
impl Drop for Fixture {
    fn drop(&mut self) {
        self.cancel.cancel();
    }
}
impl Fixture {
    async fn new(mode: &str) -> Self {
        let http = http_port();
        let forward = port();
        let reverse = port();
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
        let tls = mode.starts_with("wss") || mode.starts_with("https");
        f.server.tunnel_protocol = if mode.ends_with('2') {
            TunnelProtocol::Http2
        } else if mode.starts_with("http") {
            TunnelProtocol::Http1
        } else {
            TunnelProtocol::Auto
        };
        // Exercise automatic fallback when the server rejects WebSocket.
        f.client.tunnel_protocol = TunnelProtocol::Auto;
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
        let socket = UdpSocket::bind("127.0.0.1:0").await.unwrap();
        let addr = socket.local_addr().unwrap();
        let cancel = self.cancel.clone();
        let peers = self.peers.clone();
        let packets = self.packets.clone();
        self.tasks.spawn(async move {
            let mut buffer = vec![0; 65_536];
            loop { tokio::select! {
                _ = cancel.cancelled() => return Ok(()),
                result = socket.recv_from(&mut buffer) => {
                    let (len, peer) = result?;
                    peers.lock().unwrap().insert(peer); packets.fetch_add(1, Ordering::SeqCst);
                    socket.send_to(&buffer[..len], peer).await?;
                    if multiple { socket.send_to(b"second", peer).await?; socket.send_to(&[], peer).await?; }
                }
            } }
        });
        addr
    }
    fn start(&mut self) {
        self.start_server(self.cancel.clone());
        self.tasks
            .spawn(runtime::run(self.client.clone(), self.cancel.clone()));
    }
    fn start_server(&mut self, cancel: CancellationToken) {
        self.tasks.spawn(runtime::run(self.server.clone(), cancel));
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
    let socket = UdpSocket::bind(if address.is_ipv4() {
        "127.0.0.1:0"
    } else {
        "[::1]:0"
    })
    .await
    .unwrap();
    socket.connect(address).await.unwrap();
    timeout(Duration::from_secs(12), async {
        let mut buf = [0; 64];
        loop {
            socket.send(b"ready").await.unwrap();
            if let Ok(Ok(5)) = timeout(Duration::from_millis(150), socket.recv(&mut buf)).await {
                assert_eq!(&buf[..5], b"ready");
                break;
            }
        }
    })
    .await
    .expect("UDP authenticated route should become ready");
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
    for mode in ["ws", "wss", "http1", "http2", "https1", "https2"] {
        let mut f = Fixture::new(mode).await;
        f.start();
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
async fn udp_tcp_same_port_and_multiple_target_replies() {
    let mut f = Fixture::new("wss").await;
    let echo = f.echo(true).await;
    f.server.targets[0].address = echo.to_string();
    let tcp = TcpListener::bind("127.0.0.1:0").await.unwrap();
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
    let mut f = Fixture::new("ws").await;
    f.server.max_connections = 1;
    f.client.max_connections = 1;
    f.server.udp_idle_timeout_secs = 2;
    f.client.udp_idle_timeout_secs = 2;
    f.start();
    let first = connected(f.forward).await;
    let second = UdpSocket::bind("127.0.0.1:0").await.unwrap();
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
    let mut f = Fixture::new("wss").await;
    let first_server = f.cancel.child_token();
    f.start_server(first_server.clone());
    f.tasks
        .spawn(runtime::run(f.client.clone(), f.cancel.clone()));
    let socket = connected(f.forward).await;
    exchange(&socket, b"before restart").await;
    first_server.cancel();
    sleep(Duration::from_millis(400)).await;
    socket.send(b"must not replay").await.unwrap();
    sleep(Duration::from_millis(300)).await;
    let before = f.packets.load(Ordering::SeqCst);
    f.start_server(f.cancel.clone());
    sleep(Duration::from_millis(500)).await;
    assert_eq!(f.packets.load(Ordering::SeqCst), before);
    exchange(&socket, b"after restart").await;
    assert!(f.peers.lock().unwrap().len() >= 2);
    f.stop().await;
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
        let socket = UdpSocket::bind("127.0.0.1:0").await.unwrap();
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
    let mut f = Fixture::new("ws").await;
    f.forward = std::net::UdpSocket::bind("[::1]:0")
        .unwrap()
        .local_addr()
        .unwrap();
    f.client.listeners[0].listen = f.forward;
    let target = UdpSocket::bind("[::1]:0").await.unwrap();
    f.server.targets[0].address = target.local_addr().unwrap().to_string();
    let cancel = f.cancel.clone();
    f.tasks.spawn(async move { let mut data = vec![0; 65536]; loop { tokio::select! {
        _ = cancel.cancelled() => return Ok(()),
        r = target.recv_from(&mut data) => { let (len, peer) = r?; target.send_to(&data[..len],peer).await?; }
    } } });
    f.start();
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
            TunnelProtocol::Auto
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
    let target = UdpSocket::bind("127.0.0.1:0").await.unwrap();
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
