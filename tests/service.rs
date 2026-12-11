//! Process-level coverage of YAML multi-instance startup and transactional reload.
//! These tests use loopback peers only and never contact deployment endpoints.
use std::{
    cell::RefCell,
    fs::{self, File},
    net::SocketAddr,
    path::{Path, PathBuf},
    process::{Child, Command, Stdio},
    time::Duration,
};
use tokio::{
    io::{AsyncReadExt, AsyncWriteExt},
    net::{TcpListener, TcpStream, UdpSocket},
    task::JoinSet,
    time::{sleep, timeout},
};

const KEY: &str = "service-test-0123456789abcdef0123456789";
const MESSAGE: &[u8; 8] = b"reload!!";
const LIMIT: Duration = Duration::from_secs(15);
const APPLIED: &str = "service configuration applied";
#[cfg(unix)]
const REJECTED: &str = "configuration reload rejected; active instances retained";
#[cfg(unix)]
const READ_FAILED: &str = "configuration read failed; active instances retained";

// Child processes cannot inherit the application's prepared listener pool.
// Serialize this process-level suite so another fixture (including a --check
// fixture) cannot bind :0 between releasing a reservation and the child's bind.
// Actual protocol/concurrency behavior is exercised inside each service process.
static TEST_PORTS: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());

fn binary() -> PathBuf {
    std::env::var_os("TCPUDP_HTTP_TUNNEL_TEST_BINARY")
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from(env!("CARGO_BIN_EXE_tcpudp-http-tunnel")))
}

#[derive(Default)]
struct ReservedPorts {
    tcp: RefCell<Vec<std::net::TcpListener>>,
    udp: RefCell<Vec<std::net::UdpSocket>>,
}
impl ReservedPorts {
    fn tcp(&self) -> SocketAddr {
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let address = listener.local_addr().unwrap();
        self.tcp.borrow_mut().push(listener);
        address
    }
    fn udp(&self) -> SocketAddr {
        let socket = std::net::UdpSocket::bind("127.0.0.1:0").unwrap();
        let address = socket.local_addr().unwrap();
        self.udp.borrow_mut().push(socket);
        address
    }
    fn tunnel(&self) -> SocketAddr {
        // TLS auto and WebTransport can use UDP at the same numeric port. Hold
        // both protocols even when the first configuration happens to use WS.
        loop {
            let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
            let address = listener.local_addr().unwrap();
            match std::net::UdpSocket::bind(address) {
                Ok(socket) => {
                    self.tcp.borrow_mut().push(listener);
                    self.udp.borrow_mut().push(socket);
                    return address;
                }
                Err(error) if error.kind() == std::io::ErrorKind::AddrInUse => continue,
                Err(error) => panic!("cannot reserve UDP tunnel address {address}: {error}"),
            }
        }
    }
    fn handoff(&self) {
        self.tcp.borrow_mut().clear();
        self.udp.borrow_mut().clear();
    }
}

struct Process {
    child: Child,
    path: PathBuf,
    log: PathBuf,
    _files: tempfile::TempDir,
}
impl Process {
    async fn start(source: &str, extension: &str, reservations: &[&ReservedPorts]) -> Self {
        Self::start_with_files(source, extension, &[], reservations).await
    }
    async fn start_with_files(
        source: &str,
        extension: &str,
        additional: &[(&str, String)],
        reservations: &[&ReservedPorts],
    ) -> Self {
        let mut process = Self::spawn_with_files(source, extension, additional, reservations);
        // All sockets are prepared before APPLIED is logged. Do not create
        // readiness-probe source sockets while the child is still binding.
        process.wait_log_since(0, APPLIED).await;
        process
    }
    fn spawn_with_files(
        source: &str,
        extension: &str,
        additional: &[(&str, String)],
        reservations: &[&ReservedPorts],
    ) -> Self {
        let files = tempfile::tempdir().unwrap();
        for (name, contents) in additional {
            let path = files.path().join(name);
            fs::create_dir_all(path.parent().unwrap()).unwrap();
            fs::write(path, contents).unwrap();
        }
        let path = files.path().join(format!("service.{extension}"));
        fs::write(&path, source).unwrap();
        let log = files.path().join("service.log");
        let output = File::create(&log).unwrap();
        for reservation in reservations {
            reservation.handoff();
        }
        let child = Command::new(binary())
            .arg("--config")
            .arg(&path)
            .env("RUST_LOG", "tcpudp_http_tunnel=info")
            .env("TOKIO_WORKER_THREADS", "2")
            .stdout(Stdio::from(output.try_clone().unwrap()))
            .stderr(Stdio::from(output))
            .spawn()
            .unwrap();
        Self {
            child,
            path,
            log,
            _files: files,
        }
    }
    #[cfg(unix)]
    fn replace(&self, source: &str) {
        // Match editors that save by replacing the inode, not an in-place write.
        let pending = self.path.with_extension("pending");
        fs::write(&pending, source).unwrap();
        fs::rename(pending, &self.path).unwrap();
    }
    fn logs(&self) -> String {
        fs::read_to_string(&self.log).unwrap_or_default()
    }
    fn assert_alive(&mut self) {
        assert!(
            self.child.try_wait().unwrap().is_none(),
            "service exited unexpectedly: {}",
            self.logs()
        );
    }
    #[cfg(unix)]
    fn signal(&self, signal: &str) {
        assert!(
            Command::new("kill")
                .arg(signal)
                .arg(self.child.id().to_string())
                .status()
                .unwrap()
                .success()
        );
    }
    async fn wait_log_since(&mut self, offset: usize, expected: &str) {
        timeout(LIMIT, async {
            loop {
                self.assert_alive();
                if self
                    .logs()
                    .get(offset..)
                    .unwrap_or_default()
                    .contains(expected)
                {
                    return;
                }
                sleep(Duration::from_millis(25)).await;
            }
        })
        .await
        .unwrap_or_else(|_| panic!("did not observe {expected:?}: {}", self.logs()));
    }
    #[cfg(unix)]
    async fn reload(&mut self, expected: &str) {
        self.reload_with_ports(expected, &[]).await;
    }
    #[cfg(unix)]
    async fn reload_with_ports(&mut self, expected: &str, reservations: &[&ReservedPorts]) {
        // Do not mistake the startup message for the result of this signal.
        self.wait_log_since(0, APPLIED).await;
        let offset = self.logs().len();
        for reservation in reservations {
            reservation.handoff();
        }
        self.signal("-HUP");
        self.wait_log_since(offset, expected).await;
    }
    #[cfg(unix)]
    async fn stop(&mut self) {
        self.signal("-TERM");
        let status = timeout(LIMIT, async {
            loop {
                if let Some(status) = self.child.try_wait().unwrap() {
                    return status;
                }
                sleep(Duration::from_millis(30)).await;
            }
        })
        .await
        .expect("SIGTERM did not stop the service");
        assert!(status.success(), "SIGTERM failed: {}", self.logs());
    }
}
impl Drop for Process {
    fn drop(&mut self) {
        if std::thread::panicking() {
            eprintln!("service process log:\n{}", self.logs());
        }
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

struct Echoes {
    tasks: JoinSet<()>,
}
impl Echoes {
    fn new() -> Self {
        Self {
            tasks: JoinSet::new(),
        }
    }
    async fn tcp(&mut self, marker: u8) -> SocketAddr {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let address = listener.local_addr().unwrap();
        self.tasks.spawn(async move {
            let mut connections = JoinSet::new();
            loop {
                tokio::select! {
                    Some(_) = connections.join_next(), if !connections.is_empty() => {},
                    accepted = listener.accept() => {
                        let (mut stream, _) = accepted.unwrap();
                        connections.spawn(async move {
                            let _ = stream.set_nodelay(true);
                            let mut request = [0; 8];
                            while stream.read_exact(&mut request).await.is_ok() {
                                let mut response = [marker; 9];
                                response[1..].copy_from_slice(&request);
                                if stream.write_all(&response).await.is_err() {
                                    break;
                                }
                            }
                        });
                    }
                }
            }
        });
        address
    }
    async fn udp(&mut self, marker: u8) -> SocketAddr {
        let socket = UdpSocket::bind("127.0.0.1:0").await.unwrap();
        let address = socket.local_addr().unwrap();
        self.tasks.spawn(async move {
            let mut buffer = [0; 1024];
            loop {
                let (size, peer) = socket.recv_from(&mut buffer[1..]).await.unwrap();
                buffer[0] = marker;
                socket.send_to(&buffer[..size + 1], peer).await.unwrap();
            }
        });
        address
    }
}

struct Pair {
    reservations: ReservedPorts,
    name: &'static str,
    http: SocketAddr,
    forward: SocketAddr,
    reverse: SocketAddr,
    udp_forward: SocketAddr,
    udp_reverse: SocketAddr,
    target: SocketAddr,
    reverse_target: SocketAddr,
    udp_target: SocketAddr,
    udp_reverse_target: SocketAddr,
    marker: u8,
}
impl Pair {
    async fn new(name: &'static str, marker: u8, echoes: &mut Echoes) -> Self {
        let reservations = ReservedPorts::default();
        Self {
            name,
            http: reservations.tunnel(),
            forward: reservations.tcp(),
            reverse: reservations.tcp(),
            udp_forward: reservations.udp(),
            udp_reverse: reservations.udp(),
            target: echoes.tcp(marker).await,
            reverse_target: echoes.tcp(marker + 1).await,
            udp_target: echoes.udp(marker + 2).await,
            udp_reverse_target: echoes.udp(marker + 3).await,
            marker,
            reservations,
        }
    }
    fn yaml(&self, tunnel_protocol: &str) -> String {
        let Self {
            name,
            http,
            forward,
            reverse,
            udp_forward,
            udp_reverse,
            target,
            reverse_target,
            udp_target,
            udp_reverse_target,
            ..
        } = self;
        // Each pair has its own authentication key as well as independent routes.
        let common = format!(
            "    auth_key: '{KEY}-{name}'\n    tunnel_protocol: {tunnel_protocol}\n    heartbeat_interval: 1s\n    peer_timeout: 6s\n    connect_timeout: 2s\n"
        );
        format!(
            "  {name}-server:\n    mode: server\n    listen: '{http}'\n    path: /nested/tunnel\n{common}    targets:\n      tcp-forward:\n        address: '{target}'\n      udp-forward:\n        protocol: udp\n        address: '{udp_target}'\n    forwards:\n      - target: tcp-reverse\n        listen: '{reverse}'\n      - target: udp-reverse\n        protocol: udp\n        listen: '{udp_reverse}'\n  {name}-client:\n    mode: client\n    server: 'http://{http}/nested/tunnel'\n{common}    reconnect:\n      min_interval: 100ms\n      max_interval: 200ms\n    targets:\n      tcp-reverse:\n        address: '{reverse_target}'\n      udp-reverse:\n        protocol: udp\n        address: '{udp_reverse_target}'\n    forwards:\n      - target: tcp-forward\n        listen: '{forward}'\n      - target: udp-forward\n        protocol: udp\n        listen: '{udp_forward}'\n"
        )
    }
    async fn check(&self) {
        drop(tcp_ready(self.forward, self.marker).await);
        drop(tcp_ready(self.reverse, self.marker + 1).await);
        udp_ready(self.udp_forward, self.marker + 2).await;
        udp_ready(self.udp_reverse, self.marker + 3).await;
    }
}
fn document(pairs: &[&Pair], tunnel_protocol: &str) -> String {
    if pairs.is_empty() {
        return "instances: {}\n".into();
    }
    format!(
        "instances:\n{}",
        pairs
            .iter()
            .map(|pair| pair.yaml(tunnel_protocol))
            .collect::<String>()
    )
}
async fn exchange(stream: &mut TcpStream, marker: u8) -> std::io::Result<()> {
    stream.write_all(MESSAGE).await?;
    let mut response = [0; 9];
    stream.read_exact(&mut response).await?;
    if response[0] != marker || &response[1..] != MESSAGE {
        return Err(std::io::Error::other(
            "incorrect echo destination or payload",
        ));
    }
    Ok(())
}
#[cfg(unix)]
async fn persistent_ok(stream: &mut TcpStream, marker: u8) {
    timeout(Duration::from_secs(3), exchange(stream, marker))
        .await
        .expect("existing TCP connection stopped responding")
        .expect("existing TCP connection was interrupted");
}
async fn tcp_ready(address: SocketAddr, marker: u8) -> TcpStream {
    timeout(LIMIT, async {
        loop {
            if let Ok(Ok(stream)) = timeout(Duration::from_millis(400), async {
                let mut stream = TcpStream::connect(address).await?;
                stream.set_nodelay(true)?;
                exchange(&mut stream, marker).await?;
                Ok::<_, std::io::Error>(stream)
            })
            .await
            {
                return stream;
            }
            sleep(Duration::from_millis(50)).await;
        }
    })
    .await
    .unwrap_or_else(|_| panic!("TCP forwarding never became ready at {address}, marker {marker}"))
}
async fn udp_ready(address: SocketAddr, marker: u8) {
    let socket = UdpSocket::bind("127.0.0.1:0").await.unwrap();
    socket.connect(address).await.unwrap();
    timeout(LIMIT, async {
        let mut response = [0; 100];
        loop {
            socket.send(MESSAGE).await.unwrap();
            if let Ok(Ok(size)) =
                timeout(Duration::from_millis(250), socket.recv(&mut response)).await
                && size == 9
                && response[0] == marker
                && &response[1..size] == MESSAGE
            {
                return;
            }
            sleep(Duration::from_millis(50)).await;
        }
    })
    .await
    .unwrap_or_else(|_| panic!("UDP forwarding never became ready at {address}"));
}
#[cfg(unix)]
async fn closed(address: SocketAddr) {
    timeout(LIMIT, async {
        loop {
            if TcpStream::connect(address).await.is_err() {
                return;
            }
            sleep(Duration::from_millis(50)).await;
        }
    })
    .await
    .unwrap_or_else(|_| panic!("removed TCP listener still accepts at {address}"));
}
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn fixture_holds_business_and_tunnel_ports_until_handoff() {
    let _ports = TEST_PORTS.lock().await;
    let mut echoes = Echoes::new();
    let pair = Pair::new("reserved", b'A', &mut echoes).await;
    for address in [pair.http, pair.forward, pair.reverse] {
        let error = std::net::TcpListener::bind(address).unwrap_err();
        assert_eq!(error.kind(), std::io::ErrorKind::AddrInUse);
    }
    for address in [pair.http, pair.udp_forward, pair.udp_reverse] {
        let error = std::net::UdpSocket::bind(address).unwrap_err();
        assert_eq!(error.kind(), std::io::ErrorKind::AddrInUse);
    }
    pair.reservations.handoff();
    let tcp: Vec<_> = [pair.http, pair.forward, pair.reverse]
        .into_iter()
        .map(|address| std::net::TcpListener::bind(address).unwrap())
        .collect();
    let udp: Vec<_> = [pair.http, pair.udp_forward, pair.udp_reverse]
        .into_iter()
        .map(|address| std::net::UdpSocket::bind(address).unwrap())
        .collect();
    assert_eq!(tcp.len(), 3);
    assert_eq!(udp.len(), 3);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn one_process_runs_multiple_tcp_udp_pairs_over_ws_h1_h2() {
    let _ports = TEST_PORTS.lock().await;
    for tunnel_protocol in ["websocket", "http1", "http2", "auto"] {
        let mut echoes = Echoes::new();
        let a = Pair::new("alpha", b'A', &mut echoes).await;
        let b = Pair::new("bravo", b'K', &mut echoes).await;
        let mut process = Process::start(
            &document(&[&a, &b], tunnel_protocol),
            "yml",
            &[&a.reservations, &b.reservations],
        )
        .await;
        a.check().await;
        b.check().await;
        process.assert_alive();
        #[cfg(unix)]
        process.stop().await;
    }
}

#[cfg(unix)]
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn reload_reuses_ports_and_keeps_unchanged_instance_connections() {
    let _ports = TEST_PORTS.lock().await;
    let mut echoes = Echoes::new();
    let mut a = Pair::new("alpha", b'A', &mut echoes).await;
    let b = Pair::new("bravo", b'K', &mut echoes).await;
    let mut process = Process::start(
        &document(&[&a, &b], "websocket"),
        "yaml",
        &[&a.reservations, &b.reservations],
    )
    .await;
    a.check().await;
    let mut unchanged = tcp_ready(b.forward, b.marker).await;
    a.target = echoes.tcp(b'X').await;
    process.replace(&document(&[&a, &b], "websocket"));
    process.reload(APPLIED).await;
    let mut updated = tcp_ready(a.forward, b'X').await;
    persistent_ok(&mut unchanged, b.marker).await;
    // Reordering instances and comments must be a semantic no-op.
    process.replace(&format!(
        "# reordered without changing effective configuration\n{}",
        document(&[&b, &a], "websocket")
    ));
    process.reload(APPLIED).await;
    persistent_ok(&mut updated, b'X').await;
    persistent_ok(&mut unchanged, b.marker).await;
    udp_ready(a.udp_forward, a.marker + 2).await;
    // Moving an existing port to a renamed instance also needs socket handoff.
    process.replace(&document(&[&a, &b], "websocket").replace("alpha", "renamed"));
    process.reload(APPLIED).await;
    drop(tcp_ready(a.forward, b'X').await);
    persistent_ok(&mut unchanged, b.marker).await;
    process.assert_alive();
}

#[cfg(unix)]
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn reload_changes_tunnel_protocol_on_same_ports_without_interrupting_other_instances() {
    let _ports = TEST_PORTS.lock().await;
    let mut echoes = Echoes::new();
    let a = Pair::new("alpha", b'A', &mut echoes).await;
    let b = Pair::new("bravo", b'K', &mut echoes).await;
    let mut process = Process::start(
        &document(&[&a, &b], "websocket"),
        "yml",
        &[&a.reservations, &b.reservations],
    )
    .await;
    a.check().await;
    b.check().await;
    let mut unchanged = tcp_ready(b.forward, b.marker).await;

    for tunnel_protocol in ["http1", "http2", "auto"] {
        let mut previous = tcp_ready(a.forward, a.marker).await;
        process.replace(&format!(
            "instances:\n{}{}",
            a.yaml(tunnel_protocol),
            b.yaml("websocket")
        ));
        process.reload(APPLIED).await;
        // A successful echo alone could still come from the previous runtime.
        // Observe its shutdown before testing the new protocol on the same ports.
        let mut byte = [0];
        let ended = timeout(LIMIT, previous.read(&mut byte))
            .await
            .unwrap_or_else(|_| {
                panic!("old runtime did not stop after switching to {tunnel_protocol}")
            });
        assert!(
            matches!(ended, Ok(0) | Err(_)),
            "unexpected unsolicited data from the previous runtime"
        );
        a.check().await;
        persistent_ok(&mut unchanged, b.marker).await;
        process.assert_alive();
    }
    #[cfg(unix)]
    process.stop().await;
}

#[cfg(unix)]
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn add_remove_empty_and_missing_configuration_preserve_expected_instances() {
    let _ports = TEST_PORTS.lock().await;
    let mut echoes = Echoes::new();
    let a = Pair::new("alpha", b'A', &mut echoes).await;
    let b = Pair::new("bravo", b'K', &mut echoes).await;
    let mut process =
        Process::start(&document(&[&a], "websocket"), "yml", &[&a.reservations]).await;
    let mut unchanged = tcp_ready(a.forward, a.marker).await;
    process.replace(&document(&[&a, &b], "websocket"));
    process.reload_with_ports(APPLIED, &[&b.reservations]).await;
    b.check().await;
    persistent_ok(&mut unchanged, a.marker).await;
    process.replace(&document(&[&a], "websocket"));
    process.reload(APPLIED).await;
    closed(b.http).await;
    closed(b.forward).await;
    persistent_ok(&mut unchanged, a.marker).await;
    fs::remove_file(&process.path).unwrap();
    process.reload(READ_FAILED).await;
    persistent_ok(&mut unchanged, a.marker).await;
    process.replace(&document(&[], "websocket"));
    process.reload(APPLIED).await;
    closed(a.http).await;
    closed(a.forward).await;
    // UDP sockets must also be released when their instance is removed.
    timeout(LIMIT, async {
        loop {
            if UdpSocket::bind(a.udp_forward).await.is_ok() {
                break;
            }
            sleep(Duration::from_millis(50)).await;
        }
    })
    .await
    .expect("removed UDP listener was not released");
    process.assert_alive();
    process.replace(&document(&[&a], "websocket"));
    process.reload(APPLIED).await;
    a.check().await;
}

#[cfg(unix)]
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn rejected_reload_keeps_old_instances_and_retries_after_resource_repair() {
    let _ports = TEST_PORTS.lock().await;
    let mut echoes = Echoes::new();
    let a = Pair::new("alpha", b'A', &mut echoes).await;
    let b = Pair::new("bravo", b'K', &mut echoes).await;
    let original = document(&[&a, &b], "websocket");
    let mut process = Process::start(&original, "yml", &[&a.reservations, &b.reservations]).await;
    let mut first = tcp_ready(a.forward, a.marker).await;
    let mut second = tcp_ready(b.forward, b.marker).await;
    let occupied = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let conflicting_address = occupied.local_addr().unwrap();
    let changed_target = echoes.tcp(b'X').await;
    let changed = original.replace(&a.target.to_string(), &changed_target.to_string());
    let conflicting = format!(
        "{changed}  zzz-conflicting-server:\n    mode: server\n    auth_key: '{KEY}'\n    listen: '{}'\n",
        conflicting_address
    );
    let missing_tls_ports = ReservedPorts::default();
    let failed_tls = format!(
        "{changed}  zzz-bad-cert:\n    mode: server\n    auth_key: '{KEY}'\n    listen: '{}'\n    tls:\n      cert: missing.pem\n      key: missing.key\n",
        missing_tls_ports.tcp()
    );
    let duplicate = format!("{changed}  alpha-server: {{ mode: invalid }}\n");
    let malformed = format!("instances:\n  broken:\n    auth_key: ['{KEY}'\n");
    let old_transport =
        changed.replacen("    tunnel_protocol: websocket", "    transport: auto", 1);
    let old_protocol = changed.replacen("    tunnel_protocol: websocket", "    protocol: auto", 1);
    let old_reload_interval = format!("reload_interval_ms: 100\n{changed}");
    for invalid in [
        &conflicting,
        &failed_tls,
        &duplicate,
        &malformed,
        &old_transport,
        &old_protocol,
        &old_reload_interval,
    ] {
        process.replace(invalid);
        process.reload(REJECTED).await;
        persistent_ok(&mut first, a.marker).await;
        persistent_ok(&mut second, b.marker).await;
        drop(tcp_ready(a.forward, a.marker).await);
        process.assert_alive();
    }
    assert!(
        !process.logs().contains(KEY),
        "configuration diagnostics leaked the authentication key"
    );
    // The rejected candidate has identical contents on retry. Fix only the
    // external resource, and require a new HUP to retry preparation successfully.
    process.replace(&conflicting);
    process.reload(REJECTED).await;
    drop(occupied);
    process.reload(APPLIED).await;
    listener_ready(conflicting_address, &mut process).await;
    drop(tcp_ready(a.forward, b'X').await);
    persistent_ok(&mut second, b.marker).await;
}

#[cfg(unix)]
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn saving_configuration_does_not_reload_until_sighup() {
    let _ports = TEST_PORTS.lock().await;
    let mut echoes = Echoes::new();
    let mut a = Pair::new("alpha", b'A', &mut echoes).await;
    let source = document(&[&a], "websocket");
    let mut process = Process::start(&source, "yml", &[&a.reservations]).await;
    let mut previous = tcp_ready(a.forward, a.marker).await;
    process.wait_log_since(0, APPLIED).await;
    let initial_applications = process.logs().matches(APPLIED).count();
    a.target = echoes.tcp(b'X').await;
    let updated = document(&[&a], "websocket");
    process.replace(&updated);
    // This is an observation window, not reload synchronization: exceed the
    // previous 1–2 second polling window while the saved change stays unapplied.
    sleep(Duration::from_secs(3)).await;
    persistent_ok(&mut previous, a.marker).await;
    drop(tcp_ready(a.forward, a.marker).await);
    assert_eq!(
        process.logs().matches(APPLIED).count(),
        initial_applications
    );
    process.reload(APPLIED).await;
    drop(tcp_ready(a.forward, b'X').await);
    process.stop().await;
}

#[cfg(unix)]
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn auth_key_files_rotate_only_on_hup_and_invalid_files_keep_accepted_instances() {
    let _ports = TEST_PORTS.lock().await;
    let mut echoes = Echoes::new();
    let a = Pair::new("alpha", b'A', &mut echoes).await;
    let b = Pair::new("bravo", b'K', &mut echoes).await;
    let source = document(&[&a, &b], "websocket").replace(
        &format!("    auth_key: '{KEY}-alpha'\n"),
        "    auth_key_file: secrets/alpha.key\n",
    );
    let old_key = "old-file-key-0123456789abcdef0123456789abcdef";
    let new_key = "new-file-key-fedcba9876543210fedcba9876543210";
    let mut process = Process::start_with_files(
        &source,
        "yml",
        &[("secrets/alpha.key", old_key.into())],
        &[&a.reservations, &b.reservations],
    )
    .await;
    let key_path = process.path.parent().unwrap().join("secrets/alpha.key");
    // The relative file lives next to YAML, not under the process working directory.
    assert!(check(&process.path).status.success());
    a.check().await;
    let mut previous = tcp_ready(a.forward, a.marker).await;
    let mut unchanged = tcp_ready(b.forward, b.marker).await;
    process.wait_log_since(0, APPLIED).await;
    let applications = process.logs().matches(APPLIED).count();

    fs::write(&key_path, new_key).unwrap();
    sleep(Duration::from_secs(3)).await;
    persistent_ok(&mut previous, a.marker).await;
    persistent_ok(&mut unchanged, b.marker).await;
    drop(tcp_ready(a.forward, a.marker).await);
    assert_eq!(process.logs().matches(APPLIED).count(), applications);

    // No YAML change: resource contents alone must restart the changed pair.
    process.reload(APPLIED).await;
    let mut byte = [0];
    assert!(matches!(
        timeout(LIMIT, previous.read(&mut byte)).await.unwrap(),
        Ok(0) | Err(_)
    ));
    a.check().await;
    let mut accepted = tcp_ready(a.forward, a.marker).await;
    persistent_ok(&mut unchanged, b.marker).await;

    let short_secret = "private-short-key";
    for invalid in [
        Vec::new(),
        short_secret.as_bytes().to_vec(),
        vec![b'x'; 1025],
        [new_key.as_bytes(), &[0xff]].concat(),
    ] {
        fs::write(&key_path, invalid).unwrap();
        process.reload(REJECTED).await;
        persistent_ok(&mut accepted, a.marker).await;
        persistent_ok(&mut unchanged, b.marker).await;
        let output = check(&process.path);
        assert!(!output.status.success());
        let diagnostics = format!(
            "{}{}{}",
            process.logs(),
            String::from_utf8_lossy(&output.stdout),
            String::from_utf8_lossy(&output.stderr)
        );
        for secret in [KEY, old_key, new_key, short_secret] {
            assert!(
                !diagnostics.contains(secret),
                "secret leaked in diagnostics"
            );
        }
    }
    fs::remove_file(&key_path).unwrap();
    process.reload(REJECTED).await;
    persistent_ok(&mut accepted, a.marker).await;
    persistent_ok(&mut unchanged, b.marker).await;

    // Retry the exact same YAML after repairing only the external key file.
    // Restoring the accepted key is a semantic no-op, so connections stay open.
    fs::write(&key_path, new_key).unwrap();
    process.reload(APPLIED).await;
    persistent_ok(&mut accepted, a.marker).await;
    persistent_ok(&mut unchanged, b.marker).await;
    a.check().await;
    process.stop().await;
}

#[cfg(unix)]
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn sighup_rotates_wss_certificates_at_unchanged_paths_and_rejects_invalid_pem() {
    let _ports = TEST_PORTS.lock().await;
    let mut echoes = Echoes::new();
    let a = Pair::new("alpha", b'A', &mut echoes).await;
    let b = Pair::new("bravo", b'K', &mut echoes).await;
    let first = rcgen::generate_simple_self_signed(vec!["localhost".into()]).unwrap();
    let second = rcgen::generate_simple_self_signed(vec!["localhost".into()]).unwrap();
    let tls_pair = a
        .yaml("websocket")
        .replace(
            "    mode: server\n",
            "    mode: server\n    tls:\n      cert: cert.pem\n      key: key.pem\n",
        )
        .replace(
            "    mode: client\n",
            "    mode: client\n    tls:\n      ca_cert: ca.pem\n",
        )
        .replace(
            &format!("http://{}", a.http),
            &format!("https://localhost:{}", a.http.port()),
        );
    let source = format!("instances:\n{tls_pair}{}", b.yaml("websocket"));
    let mut process = Process::start_with_files(
        &source,
        "yml",
        &[
            ("cert.pem", first.cert.pem()),
            ("key.pem", first.signing_key.serialize_pem()),
            ("ca.pem", first.cert.pem()),
            ("first-ca.pem", first.cert.pem()),
        ],
        &[&a.reservations, &b.reservations],
    )
    .await;
    let mut tls_connection = tcp_ready(a.forward, a.marker).await;
    let mut unchanged = tcp_ready(b.forward, b.marker).await;
    let directory = process.path.parent().unwrap().to_path_buf();
    let ca = directory.join("ca.pem");
    tls_certificate_ready(a.http, &ca, first.cert.der().as_ref()).await;

    // Changing only PEM contents must not stop the last valid TLS runtime on error.
    fs::write(directory.join("cert.pem"), "not a PEM certificate").unwrap();
    process.reload(REJECTED).await;
    persistent_ok(&mut tls_connection, a.marker).await;
    persistent_ok(&mut unchanged, b.marker).await;
    tls_certificate_ready(a.http, &ca, first.cert.der().as_ref()).await;

    fs::write(directory.join("cert.pem"), second.cert.pem()).unwrap();
    fs::write(
        directory.join("key.pem"),
        second.signing_key.serialize_pem(),
    )
    .unwrap();
    fs::write(&ca, second.cert.pem()).unwrap();
    // Certificate contents, like YAML contents, change only on manual reload.
    sleep(Duration::from_secs(3)).await;
    persistent_ok(&mut tls_connection, a.marker).await;
    persistent_ok(&mut unchanged, b.marker).await;
    tls_certificate_ready(
        a.http,
        &directory.join("first-ca.pem"),
        first.cert.der().as_ref(),
    )
    .await;
    process.reload(APPLIED).await;
    tls_certificate_ready(a.http, &ca, second.cert.der().as_ref()).await;
    a.check().await;
    persistent_ok(&mut unchanged, b.marker).await;
    process.stop().await;
}

#[cfg(unix)]
async fn tls_certificate_ready(address: SocketAddr, ca: &Path, certificate: &[u8]) {
    let config =
        tcpudp_http_tunnel::tls::client_config(Some(ca), tcpudp_http_tunnel::Protocol::Http1)
            .unwrap();
    let connector = tokio_rustls::TlsConnector::from(config);
    timeout(LIMIT, async {
        loop {
            if let Ok(Ok(actual)) = timeout(Duration::from_millis(500), async {
                let tcp = TcpStream::connect(address).await?;
                let name = rustls::pki_types::ServerName::try_from("localhost").unwrap();
                let tls = connector.connect(name, tcp).await?;
                Ok::<_, std::io::Error>(tls.get_ref().1.peer_certificates().unwrap()[0].to_vec())
            })
            .await
                && actual == certificate
            {
                return;
            }
            sleep(Duration::from_millis(50)).await;
        }
    })
    .await
    .expect("TLS listener did not serve the expected certificate");
}

async fn listener_ready(address: SocketAddr, process: &mut Process) {
    timeout(LIMIT, async {
        loop {
            process.assert_alive();
            if TcpStream::connect(address).await.is_ok() {
                return;
            }
            sleep(Duration::from_millis(50)).await;
        }
    })
    .await
    .expect("server listener was not started");
}
fn check(path: &Path) -> std::process::Output {
    Command::new(binary())
        .arg("--config")
        .arg(path)
        .arg("--check")
        .output()
        .unwrap()
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn single_instance_yaml_starts_and_validates() {
    let _ports = TEST_PORTS.lock().await;
    for extension in ["yml", "yaml"] {
        let reservations = ReservedPorts::default();
        let address = reservations.tcp();
        let source = format!("mode: server\nauth_key: '{KEY}'\nlisten: '{address}'\n");
        let mut process = Process::start(&source, extension, &[&reservations]).await;
        listener_ready(address, &mut process).await;
        assert!(check(&process.path).status.success());
        #[cfg(unix)]
        process.stop().await;
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn startup_failure_releases_prepared_listeners_and_exits_unsuccessfully() {
    let _ports = TEST_PORTS.lock().await;
    let reservations = ReservedPorts::default();
    let first = reservations.tcp();
    let occupied = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let source = format!(
        "instances:\n  aaa-valid:\n    mode: server\n    auth_key: '{KEY}'\n    listen: '{first}'\n  zzz-occupied:\n    mode: server\n    auth_key: '{KEY}'\n    listen: '{}'\n",
        occupied.local_addr().unwrap()
    );
    let mut process = Process::spawn_with_files(&source, "yml", &[], &[&reservations]);
    let status = timeout(LIMIT, async {
        loop {
            if let Some(status) = process.child.try_wait().unwrap() {
                return status;
            }
            sleep(Duration::from_millis(50)).await;
        }
    })
    .await
    .expect("startup failure did not terminate the service");
    assert!(!status.success());
    assert!(!process.logs().contains(KEY));
    TcpListener::bind(first).await.unwrap();
}

#[test]
fn yaml_check_loads_relative_auth_and_tls_files_without_binding_ports() {
    let _ports = TEST_PORTS.blocking_lock();
    let files = tempfile::tempdir().unwrap();
    let secrets = files.path().join("secrets");
    fs::create_dir(&secrets).unwrap();
    let key_path = secrets.join("auth.key");
    fs::write(&key_path, KEY).unwrap();
    let cert = rcgen::generate_simple_self_signed(vec!["localhost".into()]).unwrap();
    fs::write(secrets.join("cert.pem"), cert.cert.pem()).unwrap();
    fs::write(secrets.join("key.pem"), cert.signing_key.serialize_pem()).unwrap();
    let occupied = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let path = files.path().join("service.yml");
    let source = format!(
        "mode: server\nauth_key_file: secrets/auth.key\nlisten: '{}'\ntls:\n  cert: secrets/cert.pem\n  key: secrets/key.pem\n",
        occupied.local_addr().unwrap()
    );
    fs::write(&path, &source).unwrap();
    let valid = check(&path);
    assert!(
        valid.status.success(),
        "--check tried to bind or failed to load relative files: {}",
        String::from_utf8_lossy(&valid.stderr)
    );

    let secret = "private-invalid-key";
    fs::write(&key_path, secret).unwrap();
    let invalid_key = check(&path);
    assert!(!invalid_key.status.success());
    assert!(!String::from_utf8_lossy(&invalid_key.stderr).contains(secret));
    fs::write(&key_path, KEY).unwrap();
    fs::write(secrets.join("cert.pem"), "invalid private certificate").unwrap();
    assert!(!check(&path).status.success());
    fs::write(secrets.join("cert.pem"), cert.cert.pem()).unwrap();
    fs::write(&path, format!("{source}auth_key: '{KEY}'\n")).unwrap();
    let conflicting = check(&path);
    assert!(!conflicting.status.success());
    assert!(!String::from_utf8_lossy(&conflicting.stderr).contains(KEY));
    fs::write(&path, source).unwrap();
    assert!(check(&path).status.success());
}

#[test]
fn yaml_check_rejects_duplicates_unknown_fields_and_redacts_error_context() {
    let _ports = TEST_PORTS.blocking_lock();
    let files = tempfile::tempdir().unwrap();
    let path = files.path().join("check.yml");
    for invalid in [
        format!("mode: server\nauth_key: '{KEY}'\nlisten: '127.0.0.1:8080'\nunknown: '{KEY}'\n"),
        format!("mode: server\nauth_key: '{KEY}'\nauth_key: '{KEY}'\nlisten: '127.0.0.1:8080'\n"),
        format!(
            "instances:\n  duplicate: {{ mode: server, auth_key: '{KEY}', listen: '127.0.0.1:8080' }}\n  duplicate: {{ mode: server, auth_key: '{KEY}', listen: '127.0.0.1:8081' }}\n"
        ),
        format!("instances:\n  broken:\n    auth_key: ['{KEY}'\n"),
        format!("mode='server'\nauth_key='{KEY}'\nlisten='127.0.0.1:8080'\n"),
        format!("mode: server\nauth_key: '{KEY}'\nlisten: '127.0.0.1:8080'\ntransport: auto\n"),
        format!("mode: server\nauth_key: '{KEY}'\nlisten: '127.0.0.1:8080'\nprotocol: auto\n"),
        format!(
            "mode: server\nauth_key: '{KEY}'\nlisten: '127.0.0.1:8080'\nreload_interval_ms: 100\n"
        ),
        format!(
            "reload_interval_ms: 100\ninstances:\n  server: {{ mode: server, auth_key: '{KEY}', listen: '127.0.0.1:8080' }}\n"
        ),
        format!("mode: server\nauth_key: '{KEY}'\nlisten: '127.0.0.1:8080'\nlisteners: []\n"),
        format!(
            "mode: server\nauth_key: '{KEY}'\nlisten: '127.0.0.1:8080'\ntargets:\n  - name: old\n    address: '127.0.0.1:22'\n"
        ),
        format!(
            "mode: server\nauth_key: '{KEY}'\nlisten: '127.0.0.1:8080'\ntargets:\n  duplicate: {{ address: '127.0.0.1:22' }}\n  duplicate: {{ address: '127.0.0.1:23' }}\n"
        ),
        format!("mode: server\nauth_key: '{KEY}'\nlisten: '127.0.0.1:8080'\nheartbeat_secs: 1\n"),
        format!(
            "mode: server\nauth_key: '{KEY}'\nlisten: '127.0.0.1:8080'\ntls_cert: cert.pem\ntls_key: key.pem\n"
        ),
        format!(
            "mode: server\nauth_key: '{KEY}'\nlisten: '127.0.0.1:8080'\nreconnect: {{ min_interval: 100ms }}\n"
        ),
        format!("mode: server\nauth_key: '{KEY}'\nlisten: '127.0.0.1:8080'\nh2_connections: 1\n"),
        format!(
            "mode: client\nauth_key: '{KEY}'\nserver: 'http://127.0.0.1:8080/tunnel'\npath: /tunnel\n"
        ),
        format!(
            "mode: client\nauth_key: '{KEY}'\nserver: 'http://127.0.0.1:8080/tunnel'\nmax_http_connections: 4096\n"
        ),
    ] {
        fs::write(&path, invalid).unwrap();
        let output = check(&path);
        assert!(!output.status.success());
        assert!(!String::from_utf8_lossy(&output.stderr).contains(KEY));
        assert!(!String::from_utf8_lossy(&output.stdout).contains(KEY));
    }
}

#[cfg(unix)]
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn webtransport_manual_reload_rotation_and_udp_bind_rollback() {
    let _ports = TEST_PORTS.lock().await;
    let mut echoes = Echoes::new();
    let a = Pair::new("wt", b'A', &mut echoes).await;
    let b = Pair::new("ws", b'K', &mut echoes).await;
    let first = rcgen::generate_simple_self_signed(vec!["localhost".into()]).unwrap();
    let second = rcgen::generate_simple_self_signed(vec!["localhost".into()]).unwrap();
    let pair = a
        .yaml("webtransport")
        .replace(
            "    mode: server\n",
            "    mode: server\n    tls:\n      cert: cert.pem\n      key: key.pem\n",
        )
        .replace(
            "    mode: client\n",
            "    mode: client\n    tls:\n      ca_cert: ca.pem\n",
        )
        .replace(
            &format!("http://{}", a.http),
            &format!("https://localhost:{}", a.http.port()),
        );
    let source = format!("instances:\n{pair}{}", b.yaml("websocket"));
    let mut process = Process::start_with_files(
        &source,
        "yml",
        &[
            ("cert.pem", first.cert.pem()),
            ("key.pem", first.signing_key.serialize_pem()),
            ("ca.pem", first.cert.pem()),
        ],
        &[&a.reservations, &b.reservations],
    )
    .await;
    a.check().await;
    assert!(process.logs().contains("using WebTransport HTTP/3"));
    let mut current = tcp_ready(a.forward, a.marker).await;
    let mut unchanged = tcp_ready(b.forward, b.marker).await;
    // A failed UDP bind, invalid config or damaged TLS file must retain the old session.
    let occupied = std::net::UdpSocket::bind("127.0.0.1:0").unwrap();
    process.replace(&source.replace(
        &a.http.to_string(),
        &occupied.local_addr().unwrap().to_string(),
    ));
    process.reload(REJECTED).await;
    persistent_ok(&mut current, a.marker).await;
    process.replace(&source);
    let directory = process.path.parent().unwrap().to_path_buf();
    fs::write(directory.join("cert.pem"), "invalid certificate").unwrap();
    process.reload(REJECTED).await;
    persistent_ok(&mut current, a.marker).await;
    fs::write(directory.join("cert.pem"), second.cert.pem()).unwrap();
    fs::write(
        directory.join("key.pem"),
        second.signing_key.serialize_pem(),
    )
    .unwrap();
    fs::write(directory.join("ca.pem"), second.cert.pem()).unwrap();
    sleep(Duration::from_secs(2)).await;
    persistent_ok(&mut current, a.marker).await;
    // File changes take effect only with HUP, including on the same UDP port.
    process.reload(APPLIED).await;
    a.check().await;
    persistent_ok(&mut unchanged, b.marker).await;
    assert!(timeout(LIMIT, current.read_u8()).await.unwrap().is_err());
    // Repeated rotations exercise the old QUIC endpoint's shutdown before a
    // replacement starts reading the retained UDP socket on the very same port.
    for _ in 0..3 {
        let mut old_forward = tcp_ready(a.forward, a.marker).await;
        let mut old_reverse = tcp_ready(a.reverse, a.marker + 1).await;
        let rotated = rcgen::generate_simple_self_signed(vec!["localhost".into()]).unwrap();
        fs::write(directory.join("cert.pem"), rotated.cert.pem()).unwrap();
        fs::write(
            directory.join("key.pem"),
            rotated.signing_key.serialize_pem(),
        )
        .unwrap();
        fs::write(directory.join("ca.pem"), rotated.cert.pem()).unwrap();
        process.reload(APPLIED).await;
        a.check().await;
        persistent_ok(&mut unchanged, b.marker).await;
        for stream in [&mut old_forward, &mut old_reverse] {
            assert!(timeout(LIMIT, stream.read_u8()).await.unwrap().is_err());
        }
    }
    process.replace(&source.replace(
        &format!("auth_key: '{KEY}-wt'"),
        "auth_key: 'rotated-secret-0123456789abcdef0123456789'",
    ));
    process.reload(APPLIED).await;
    a.check().await;
    persistent_ok(&mut unchanged, b.marker).await;
    process.stop().await;
}
