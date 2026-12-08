use std::{
    net::SocketAddr,
    sync::{
        Arc, Mutex,
        atomic::{AtomicUsize, Ordering},
    },
    time::Duration,
};

use hyper::Version;
use tcpudp_http_tunnel::{
    Protocol,
    client::{Client, ClientConfig},
    server::{self, ServerConfig},
    tls,
};
use tempfile::TempDir;
use tokio::{
    io::{AsyncReadExt, AsyncWriteExt, copy_bidirectional},
    net::{TcpListener, TcpStream},
    task::{AbortHandle, JoinSet},
    time::{sleep, timeout},
};
use tokio_util::sync::CancellationToken;

const TEST_TIMEOUT: Duration = Duration::from_secs(15);

#[derive(Clone, Copy)]
enum Target {
    Echo,
    ReplyAfterEof,
    ServerFirst,
    Refused,
}

struct Fixture {
    address: SocketAddr,
    ca_cert: std::path::PathBuf,
    is_tls: bool,
    accepted_http: Arc<AtomicUsize>,
    accepted_target: Arc<AtomicUsize>,
    completed_target: Arc<AtomicUsize>,
    proxy_connections: Arc<Mutex<Vec<AbortHandle>>>,
    shutdown: CancellationToken,
    tasks: JoinSet<()>,
    _certificates: TempDir,
}

impl Drop for Fixture {
    fn drop(&mut self) {
        self.shutdown.cancel();
    }
}

impl Fixture {
    async fn new(
        protocol: Protocol,
        is_tls: bool,
        target_mode: Target,
        token: Option<&str>,
        limit: usize,
        no_alpn: bool,
    ) -> Self {
        Self::with_connection_limit(protocol, is_tls, target_mode, token, limit, no_alpn, 1024)
            .await
    }

    async fn with_connection_limit(
        protocol: Protocol,
        is_tls: bool,
        target_mode: Target,
        token: Option<&str>,
        limit: usize,
        no_alpn: bool,
        connection_limit: usize,
    ) -> Self {
        let certificates = TempDir::new().unwrap();
        let ca_cert = certificates.path().join("server.pem");
        let key = certificates.path().join("server.key");
        let generated = rcgen::generate_simple_self_signed(vec!["localhost".to_owned()]).unwrap();
        std::fs::write(&ca_cert, generated.cert.pem()).unwrap();
        std::fs::write(&key, generated.signing_key.serialize_pem()).unwrap();

        let shutdown = CancellationToken::new();
        let mut tasks = JoinSet::new();
        let target_listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let target_address = target_listener.local_addr().unwrap();
        let accepted_target = Arc::new(AtomicUsize::new(0));
        let target_count = accepted_target.clone();
        let completed_target = Arc::new(AtomicUsize::new(0));
        let target_completed = completed_target.clone();
        let target_shutdown = shutdown.clone();
        if matches!(target_mode, Target::Refused) {
            drop(target_listener);
        } else {
            tasks.spawn(async move {
                let mut tasks = JoinSet::new();
                loop {
                    tokio::select! {
                        biased;
                        _ = target_shutdown.cancelled() => break,
                        Some(result) = tasks.join_next(), if !tasks.is_empty() => { result.unwrap(); },
                        accepted = target_listener.accept() => {
                            let (mut socket, _) = accepted.unwrap();
                            target_count.fetch_add(1, Ordering::SeqCst);
                            let completed = target_completed.clone();
                            tasks.spawn(async move {
                                match target_mode {
                                    Target::Echo => {
                                        let (mut reader, mut writer) = socket.split();
                                        let _ = tokio::io::copy(&mut reader, &mut writer).await;
                                        let _ = writer.shutdown().await;
                                    }
                                    Target::ReplyAfterEof => {
                                        let mut data = Vec::new();
                                        socket.read_to_end(&mut data).await.unwrap();
                                        socket.write_all(b"after-eof:").await.unwrap();
                                        socket.write_all(&data).await.unwrap();
                                        socket.shutdown().await.unwrap();
                                    }
                                    Target::ServerFirst => {
                                        socket.write_all(b"server greeting\0\xff").await.unwrap();
                                        // Half-close the target's write side before reading its request.
                                        socket.shutdown().await.unwrap();
                                        let mut data = Vec::new();
                                        socket.read_to_end(&mut data).await.unwrap();
                                        assert_eq!(data, b"client follows greeting");
                                    }
                                    Target::Refused => unreachable!(),
                                }
                                completed.fetch_add(1, Ordering::SeqCst);
                            });
                        }
                    }
                }
            });
        }

        let server_listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let server_address = server_listener.local_addr().unwrap();
        let mut config = ServerConfig::new(target_address.to_string());
        config.protocol = protocol;
        config.token = token.map(str::to_owned);
        config.max_tunnels = limit;
        config.max_connections = connection_limit;
        config.connect_timeout = Duration::from_secs(3);
        if is_tls {
            let mut tls_config = (*tls::server_config(&ca_cert, &key, protocol).unwrap()).clone();
            if no_alpn {
                tls_config.alpn_protocols.clear();
            }
            config.tls = Some(Arc::new(tls_config));
        }
        let server_shutdown = shutdown.clone();
        tasks.spawn(async move {
            server::serve(server_listener, config, server_shutdown)
                .await
                .unwrap();
        });

        // A transparent TCP bridge counts physical HTTP connections, allowing the
        // multiplexing tests to distinguish one HTTP/2 session from N sessions.
        let proxy_listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let address = proxy_listener.local_addr().unwrap();
        let accepted_http = Arc::new(AtomicUsize::new(0));
        let http_count = accepted_http.clone();
        let proxy_shutdown = shutdown.clone();
        let proxy_connections = Arc::new(Mutex::new(Vec::new()));
        let handles = proxy_connections.clone();
        tasks.spawn(async move {
            let mut tasks = JoinSet::new();
            loop {
                tokio::select! {
                    biased;
                    _ = proxy_shutdown.cancelled() => break,
                    Some(_) = tasks.join_next(), if !tasks.is_empty() => {},
                    accepted = proxy_listener.accept() => {
                        let (mut incoming, _) = accepted.unwrap();
                        http_count.fetch_add(1, Ordering::SeqCst);
                        let handle = tasks.spawn(async move {
                            let mut outgoing = TcpStream::connect(server_address).await.unwrap();
                            let _ = copy_bidirectional(&mut incoming, &mut outgoing).await;
                        });
                        handles.lock().unwrap().push(handle);
                    }
                }
            }
        });
        Self {
            address,
            ca_cert,
            is_tls,
            accepted_http,
            accepted_target,
            completed_target,
            proxy_connections,
            shutdown,
            tasks,
            _certificates: certificates,
        }
    }

    fn client_config(&self, protocol: Protocol, token: Option<&str>) -> ClientConfig {
        let scheme = if self.is_tls { "https" } else { "http" };
        let mut config = ClientConfig::new(format!("{scheme}://localhost:{}", self.address.port()));
        config.protocol = protocol;
        config.token = token.map(str::to_owned);
        config.connect_timeout = Duration::from_secs(3);
        if self.is_tls {
            config.ca_cert = Some(self.ca_cert.clone());
        }
        config
    }

    fn client(&self, protocol: Protocol, token: Option<&str>) -> Client {
        Client::new(self.client_config(protocol, token)).unwrap()
    }

    async fn stop(mut self) {
        self.shutdown.cancel();
        timeout(TEST_TIMEOUT, async {
            while let Some(result) = self.tasks.join_next().await {
                result.unwrap();
            }
        })
        .await
        .expect("server shutdown should finish with active connections");
    }
}

async fn roundtrip(client: &Client, expected: Version, seed: u8) {
    let tunnel = client.connect().await.unwrap();
    assert_eq!(tunnel.protocol, expected);
    let payload: Vec<u8> = (0..512 * 1024)
        .map(|n| (n as u8).wrapping_add(seed))
        .collect();
    let (mut reader, mut writer) = tokio::io::split(tunnel.io);
    let send = async {
        writer.write_all(&payload).await.unwrap();
        writer.shutdown().await.unwrap();
    };
    let receive = async {
        let mut result = Vec::new();
        reader.read_to_end(&mut result).await.unwrap();
        assert_eq!(result, payload);
    };
    tokio::join!(send, receive);
}

#[tokio::test]
async fn protocol_matrix_and_bidirectional_binary_data() {
    timeout(TEST_TIMEOUT, async {
        for tls in [false, true] {
            for protocol in [Protocol::Http1, Protocol::Http2] {
                let fixture =
                    Fixture::new(Protocol::Auto, tls, Target::Echo, None, 64, false).await;
                let client = fixture.client(protocol, None);
                let expected = if protocol == Protocol::Http2 {
                    Version::HTTP_2
                } else {
                    Version::HTTP_11
                };
                roundtrip(&client, expected, 123).await;
                fixture.stop().await;
            }
        }
    })
    .await
    .unwrap();
}

#[tokio::test]
async fn auto_prefers_h2_and_multiplexes_24_tunnels() {
    timeout(TEST_TIMEOUT, async {
        for tls in [false, true] {
            let fixture =
                Fixture::new(Protocol::Auto, tls, Target::Echo, Some("secret"), 64, false).await;
            let client = fixture.client(Protocol::Auto, Some("secret"));
            let mut tasks = JoinSet::new();
            for seed in 0..24 {
                let client = client.clone();
                tasks.spawn(async move {
                    roundtrip(&client, Version::HTTP_2, seed).await;
                });
            }
            while let Some(result) = tasks.join_next().await {
                result.unwrap();
            }
            assert_eq!(fixture.accepted_http.load(Ordering::SeqCst), 1);
            assert_eq!(fixture.accepted_target.load(Ordering::SeqCst), 24);
            fixture.stop().await;
        }
    })
    .await
    .unwrap();
}

#[tokio::test]
async fn auto_falls_back_to_h1_and_caches_selection() {
    timeout(TEST_TIMEOUT, async {
        for tls in [false, true] {
            let fixture = Fixture::new(Protocol::Http1, tls, Target::Echo, None, 64, false).await;
            let client = fixture.client(Protocol::Auto, None);
            for seed in 0..3 {
                roundtrip(&client, Version::HTTP_11, seed).await;
            }
            // Plain HTTP needs one failed h2c probe; TLS selects h1 directly via ALPN.
            assert_eq!(
                fixture.accepted_http.load(Ordering::SeqCst),
                if tls { 3 } else { 4 }
            );
            fixture.stop().await;
        }
    })
    .await
    .unwrap();
}

#[tokio::test]
async fn tls_without_alpn_uses_h1() {
    timeout(TEST_TIMEOUT, async {
        let fixture = Fixture::new(Protocol::Auto, true, Target::Echo, None, 64, true).await;
        roundtrip(&fixture.client(Protocol::Auto, None), Version::HTTP_11, 0).await;
        fixture.stop().await;
    })
    .await
    .unwrap();
}

#[tokio::test]
async fn tcp_half_close_still_receives_target_reply() {
    timeout(TEST_TIMEOUT, async {
        for protocol in [Protocol::Http1, Protocol::Http2] {
            let fixture = Fixture::new(
                Protocol::Auto,
                false,
                Target::ReplyAfterEof,
                None,
                64,
                false,
            )
            .await;
            let client = fixture.client(protocol, None);
            let mut tunnel = client.connect().await.unwrap();
            tunnel.io.write_all(b"request\0\xff").await.unwrap();
            tunnel.io.shutdown().await.unwrap();
            let mut response = Vec::new();
            tunnel.io.read_to_end(&mut response).await.unwrap();
            assert_eq!(response, b"after-eof:request\0\xff");
            fixture.stop().await;
        }
    })
    .await
    .unwrap();
}

#[tokio::test]
async fn target_can_send_and_half_close_before_client_writes() {
    timeout(TEST_TIMEOUT, async {
        for protocol in [Protocol::Http1, Protocol::Http2] {
            let fixture =
                Fixture::new(Protocol::Auto, false, Target::ServerFirst, None, 64, false).await;
            let client = fixture.client(protocol, None);
            let mut tunnel = client.connect().await.unwrap();
            let mut response = Vec::new();
            tunnel.io.read_to_end(&mut response).await.unwrap();
            assert_eq!(response, b"server greeting\0\xff");
            tunnel
                .io
                .write_all(b"client follows greeting")
                .await
                .unwrap();
            tunnel.io.shutdown().await.unwrap();
            while fixture.completed_target.load(Ordering::SeqCst) == 0 {
                sleep(Duration::from_millis(1)).await;
            }
            fixture.stop().await;
        }
    })
    .await
    .unwrap();
}

#[tokio::test]
async fn auth_failure_never_opens_target_or_falls_back() {
    timeout(TEST_TIMEOUT, async {
        for tls in [false, true] {
            let fixture =
                Fixture::new(Protocol::Auto, tls, Target::Echo, Some("secret"), 64, false).await;
            for token in [None, Some("wrong")] {
                let client = fixture.client(Protocol::Auto, token);
                let error = client.connect().await.err().unwrap();
                assert!(format!("{error:#}").contains("401"), "{error:#}");
            }
            assert_eq!(fixture.accepted_http.load(Ordering::SeqCst), 2);
            assert_eq!(fixture.accepted_target.load(Ordering::SeqCst), 0);
            fixture.stop().await;
        }
    })
    .await
    .unwrap();
}

#[tokio::test]
async fn target_failure_is_502_and_does_not_trigger_fallback() {
    timeout(TEST_TIMEOUT, async {
        let fixture = Fixture::new(Protocol::Auto, false, Target::Refused, None, 64, false).await;
        let error = fixture
            .client(Protocol::Auto, None)
            .connect()
            .await
            .err()
            .unwrap();
        assert!(format!("{error:#}").contains("502"), "{error:#}");
        assert_eq!(fixture.accepted_http.load(Ordering::SeqCst), 1);
        fixture.stop().await;
    })
    .await
    .unwrap();
}

#[tokio::test]
async fn tunnel_limit_is_enforced_and_released() {
    timeout(TEST_TIMEOUT, async {
        let fixture = Fixture::new(Protocol::Auto, false, Target::Echo, None, 1, false).await;
        let client = fixture.client(Protocol::Auto, None);
        let first = client.connect().await.unwrap();
        let error = client.connect().await.err().unwrap();
        assert!(format!("{error:#}").contains("503"), "{error:#}");
        drop(first);
        let next = loop {
            match client.connect().await {
                Ok(tunnel) => break tunnel,
                Err(error) => {
                    assert!(format!("{error:#}").contains("503"), "{error:#}");
                    sleep(Duration::from_millis(10)).await;
                }
            }
        };
        assert_eq!(next.protocol, Version::HTTP_2);
        assert_eq!(fixture.accepted_http.load(Ordering::SeqCst), 1);
        fixture.stop().await;
    })
    .await
    .unwrap();
}

#[tokio::test]
async fn forced_h2_rejects_h1_server_without_fallback() {
    timeout(TEST_TIMEOUT, async {
        for tls in [false, true] {
            let fixture = Fixture::new(Protocol::Http1, tls, Target::Echo, None, 64, false).await;
            assert!(
                fixture
                    .client(Protocol::Http2, None)
                    .connect()
                    .await
                    .is_err()
            );
            assert_eq!(fixture.accepted_http.load(Ordering::SeqCst), 1);
            assert_eq!(fixture.accepted_target.load(Ordering::SeqCst), 0);
            fixture.stop().await;
        }
    })
    .await
    .unwrap();
}

#[tokio::test]
async fn tls_rejects_untrusted_certificate_and_wrong_hostname() {
    timeout(TEST_TIMEOUT, async {
        let fixture = Fixture::new(Protocol::Auto, true, Target::Echo, None, 64, false).await;
        let mut untrusted = fixture.client_config(Protocol::Auto, None);
        untrusted.ca_cert = None;
        let mut wrong_host = fixture.client_config(Protocol::Auto, None);
        wrong_host.server = format!("https://{}", fixture.address);
        for config in [untrusted, wrong_host] {
            let error = Client::new(config).unwrap().connect().await.err().unwrap();
            assert!(format!("{error:#}").contains("certificate"), "{error:#}");
        }
        assert_eq!(fixture.accepted_http.load(Ordering::SeqCst), 2);
        assert_eq!(fixture.accepted_target.load(Ordering::SeqCst), 0);
        fixture.stop().await;
    })
    .await
    .unwrap();
}

#[tokio::test]
async fn h2_connection_is_recreated_for_new_tunnels_after_disconnect() {
    timeout(TEST_TIMEOUT, async {
        let fixture = Fixture::new(Protocol::Auto, false, Target::Echo, None, 64, false).await;
        let client = fixture.client(Protocol::Auto, None);
        roundtrip(&client, Version::HTTP_2, 0).await;
        for handle in fixture.proxy_connections.lock().unwrap().drain(..) {
            handle.abort();
        }
        let new_tunnel = loop {
            match client.connect().await {
                Ok(tunnel) => break tunnel,
                Err(_) => sleep(Duration::from_millis(10)).await,
            }
        };
        assert_eq!(new_tunnel.protocol, Version::HTTP_2);
        assert_eq!(fixture.accepted_http.load(Ordering::SeqCst), 2);
        fixture.stop().await;
    })
    .await
    .unwrap();
}

#[tokio::test]
async fn stalled_h2_negotiation_times_out() {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let mut config = ClientConfig::new(format!("http://{}", listener.local_addr().unwrap()));
    config.protocol = Protocol::Http2;
    config.connect_timeout = Duration::from_millis(100);
    let client = Client::new(config).unwrap();
    let task = tokio::spawn(async move { client.connect().await });
    let (_socket, _) = listener.accept().await.unwrap();
    let error = timeout(Duration::from_secs(2), task)
        .await
        .unwrap()
        .unwrap()
        .err()
        .unwrap();
    assert!(format!("{error:#}").contains("timed out"), "{error:#}");
}

#[tokio::test]
async fn explicit_close_rejects_new_tunnels() {
    let fixture = Fixture::new(Protocol::Auto, false, Target::Echo, None, 64, false).await;
    let client = fixture.client(Protocol::Auto, None);
    client.close();
    let error = client.connect().await.err().unwrap();
    assert!(error.to_string().contains("closed"));
    assert_eq!(fixture.accepted_http.load(Ordering::SeqCst), 0);
    fixture.stop().await;
}

#[tokio::test]
async fn close_wakes_pending_read_even_after_separate_writer_was_polled() {
    timeout(TEST_TIMEOUT, async {
        for protocol in [Protocol::Http1, Protocol::Http2] {
            let fixture = Fixture::new(Protocol::Auto, false, Target::Echo, None, 64, false).await;
            let client = fixture.client(protocol, None);
            let tunnel = client.connect().await.unwrap();
            let (mut reader, mut writer) = tokio::io::split(tunnel.io);
            let reading = tokio::spawn(async move { reader.read_u8().await });
            tokio::task::yield_now().await;
            writer.flush().await.unwrap();
            client.close();
            let error = timeout(Duration::from_secs(1), reading)
                .await
                .unwrap()
                .unwrap()
                .unwrap_err();
            assert_eq!(error.kind(), std::io::ErrorKind::ConnectionAborted);
            // Repeated I/O after cancellation must return an error, not repoll
            // a completed cancellation future and panic.
            assert!(writer.write_all(b"x").await.is_err());
            assert!(writer.shutdown().await.is_err());
            fixture.stop().await;
        }
    })
    .await
    .unwrap();
}

#[tokio::test]
async fn tunnel_keeps_temporary_client_alive() {
    timeout(TEST_TIMEOUT, async {
        for protocol in [Protocol::Http1, Protocol::Http2] {
            let fixture = Fixture::new(Protocol::Auto, false, Target::Echo, None, 64, false).await;
            let mut tunnel = fixture.client(protocol, None).connect().await.unwrap();
            tunnel.io.write_all(b"retained client").await.unwrap();
            tunnel.io.shutdown().await.unwrap();
            let mut received = Vec::new();
            tunnel.io.read_to_end(&mut received).await.unwrap();
            assert_eq!(received, b"retained client");
            fixture.stop().await;
        }
    })
    .await
    .unwrap();
}

#[tokio::test]
async fn upgraded_tunnel_retains_physical_connection_permit() {
    timeout(TEST_TIMEOUT, async {
        for protocol in [Protocol::Http1, Protocol::Http2] {
            let fixture = Fixture::with_connection_limit(
                Protocol::Auto,
                false,
                Target::Echo,
                None,
                64,
                false,
                1,
            )
            .await;
            let client = fixture.client(protocol, None);
            let tunnel = client.connect().await.unwrap();
            let other = fixture.client(protocol, None);
            assert!(
                other.connect().await.is_err(),
                "second physical connection must be rejected"
            );
            drop(tunnel);
            client.close();
            let next = loop {
                match other.connect().await {
                    Ok(tunnel) => break tunnel,
                    Err(_) => sleep(Duration::from_millis(10)).await,
                }
            };
            assert_eq!(
                next.protocol,
                if protocol == Protocol::Http2 {
                    Version::HTTP_2
                } else {
                    Version::HTTP_11
                }
            );
            fixture.stop().await;
        }
    })
    .await
    .unwrap();
}

#[tokio::test]
async fn forced_h2_server_rejects_h1_client() {
    timeout(TEST_TIMEOUT, async {
        for tls in [false, true] {
            let fixture = Fixture::new(Protocol::Http2, tls, Target::Echo, None, 64, false).await;
            assert!(
                fixture
                    .client(Protocol::Http1, None)
                    .connect()
                    .await
                    .is_err()
            );
            assert_eq!(fixture.accepted_target.load(Ordering::SeqCst), 0);
            fixture.stop().await;
        }
    })
    .await
    .unwrap();
}

#[tokio::test]
async fn incomplete_protocol_preface_is_timed_out_by_server() {
    timeout(TEST_TIMEOUT, async {
        for protocol in [Protocol::Auto, Protocol::Http1, Protocol::Http2] {
            let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
            let address = listener.local_addr().unwrap();
            let mut config = ServerConfig::new("127.0.0.1:9");
            config.protocol = protocol;
            config.connect_timeout = Duration::from_millis(100);
            let shutdown = CancellationToken::new();
            let server = tokio::spawn(server::serve(listener, config, shutdown.clone()));
            let mut socket = TcpStream::connect(address).await.unwrap();
            socket.write_all(b"P").await.unwrap();
            // A forced HTTP/2 driver may send SETTINGS before closing. Drain all
            // bytes and require EOF/reset within the first-request timeout.
            let mut response = Vec::new();
            let _ = timeout(Duration::from_secs(1), socket.read_to_end(&mut response))
                .await
                .unwrap();
            shutdown.cancel();
            server.await.unwrap().unwrap();
        }
    })
    .await
    .unwrap();
}

#[tokio::test]
async fn raw_http1_connect_preserves_bytes_buffered_after_headers() {
    timeout(TEST_TIMEOUT, async {
        let fixture = Fixture::new(Protocol::Auto, false, Target::Echo, None, 64, false).await;
        let mut socket = TcpStream::connect(fixture.address).await.unwrap();
        socket.write_all(b"CONNECT ignored.example:443 HTTP/1.1\r\nHost: ignored.example:443\r\n\r\npipelined\0\xff").await.unwrap();
        let mut headers = Vec::new();
        while !headers.ends_with(b"\r\n\r\n") {
            headers.push(socket.read_u8().await.unwrap());
            assert!(headers.len() < 4096);
        }
        let headers = String::from_utf8(headers).unwrap().to_lowercase();
        assert!(headers.starts_with("http/1.1 200"));
        assert!(!headers.contains("content-length"));
        assert!(!headers.contains("transfer-encoding"));
        socket.shutdown().await.unwrap();
        let mut echoed = Vec::new();
        socket.read_to_end(&mut echoed).await.unwrap();
        assert_eq!(echoed, b"pipelined\0\xff");
        fixture.stop().await;
    }).await.unwrap();
}

#[tokio::test]
async fn configured_h2_pool_reuses_exactly_four_connections() {
    timeout(TEST_TIMEOUT, async {
        for tls in [false, true] {
            let fixture = Fixture::new(Protocol::Auto, tls, Target::Echo, None, 64, false).await;
            let mut config = fixture.client_config(Protocol::Auto, None);
            config.h2_connections = 4;
            let client = Client::new(config).unwrap();
            let mut tasks = JoinSet::new();
            for seed in 0..24 {
                let client = client.clone();
                tasks.spawn(async move {
                    roundtrip(&client, Version::HTTP_2, seed).await;
                });
            }
            while let Some(result) = tasks.join_next().await {
                result.unwrap();
            }
            assert_eq!(fixture.accepted_http.load(Ordering::SeqCst), 4);
            assert_eq!(fixture.accepted_target.load(Ordering::SeqCst), 24);
            client.close();
            fixture.stop().await;
        }
    })
    .await
    .unwrap();
}

#[tokio::test]
async fn path_transport_matrix_binary_data_auth_and_half_close() {
    timeout(Duration::from_secs(30), async {
        for tls in [false, true] {
            for protocol in [Protocol::Http1, Protocol::Http2] {
                for target in [Target::Echo, Target::ReplyAfterEof, Target::ServerFirst] {
                    let fixture =
                        Fixture::new(Protocol::Auto, tls, target, Some("secret"), 64, false).await;
                    let mut config = fixture.client_config(protocol, Some("secret"));
                    config.server.push_str("/tunnel?route=a%2Fb&n=1");
                    let client = Client::new(config).unwrap();
                    let version = if protocol == Protocol::Http2 {
                        Version::HTTP_2
                    } else {
                        Version::HTTP_11
                    };
                    match target {
                        Target::Echo => roundtrip(&client, version, 113).await,
                        Target::ReplyAfterEof => {
                            let mut tunnel = client.connect().await.unwrap();
                            tunnel.io.write_all(b"request\0\xff").await.unwrap();
                            tunnel.io.shutdown().await.unwrap();
                            let mut bytes = Vec::new();
                            tunnel.io.read_to_end(&mut bytes).await.unwrap();
                            assert_eq!(bytes, b"after-eof:request\0\xff");
                        }
                        Target::ServerFirst => {
                            let mut tunnel = client.connect().await.unwrap();
                            let mut bytes = Vec::new();
                            tunnel.io.read_to_end(&mut bytes).await.unwrap();
                            assert_eq!(bytes, b"server greeting\0\xff");
                            tunnel
                                .io
                                .write_all(b"client follows greeting")
                                .await
                                .unwrap();
                            tunnel.io.shutdown().await.unwrap();
                            while fixture.completed_target.load(Ordering::SeqCst) == 0 {
                                sleep(Duration::from_millis(1)).await;
                            }
                        }
                        Target::Refused => unreachable!(),
                    }
                    fixture.stop().await;
                }
            }
        }
    })
    .await
    .unwrap();
}

#[tokio::test]
async fn path_auto_multiplexes_and_falls_back_through_all_schemes() {
    timeout(Duration::from_secs(30), async {
        for tls in [false, true] {
            for server_protocol in [Protocol::Http1, Protocol::Auto] {
                let fixture =
                    Fixture::new(server_protocol, tls, Target::Echo, None, 64, false).await;
                let mut config = fixture.client_config(Protocol::Auto, None);
                config.server.push_str("/tunnel");
                let client = Client::new(config).unwrap();
                let version = if server_protocol == Protocol::Auto {
                    Version::HTTP_2
                } else {
                    Version::HTTP_11
                };
                let mut tasks = JoinSet::new();
                for seed in 0..24 {
                    let client = client.clone();
                    tasks.spawn(async move {
                        roundtrip(&client, version, seed).await;
                    });
                }
                while let Some(result) = tasks.join_next().await {
                    result.unwrap();
                }
                assert_eq!(fixture.accepted_target.load(Ordering::SeqCst), 24);
                assert_eq!(
                    fixture.accepted_http.load(Ordering::SeqCst),
                    if server_protocol == Protocol::Auto {
                        2
                    } else if tls {
                        48
                    } else {
                        50
                    }
                );
                fixture.stop().await;
            }
        }
    })
    .await
    .unwrap();
}

#[tokio::test]
async fn path_failures_do_not_open_target_or_fall_back() {
    timeout(TEST_TIMEOUT, async {
        let fixture = Fixture::new(
            Protocol::Auto,
            false,
            Target::Echo,
            Some("secret"),
            64,
            false,
        )
        .await;
        for (path, token, status) in [
            ("/wrong", Some("secret"), "404"),
            ("/tunnel", None, "401"),
            ("/tunnel", Some("wrong"), "401"),
        ] {
            let mut config = fixture.client_config(Protocol::Auto, token);
            config.server.push_str(path);
            let error = Client::new(config).unwrap().connect().await.err().unwrap();
            assert!(format!("{error:#}").contains(status), "{error:#}");
        }
        assert_eq!(fixture.accepted_http.load(Ordering::SeqCst), 3);
        assert_eq!(fixture.accepted_target.load(Ordering::SeqCst), 0);
        fixture.stop().await;
    })
    .await
    .unwrap();
}

#[tokio::test]
async fn path_drop_releases_quota_and_close_wakes_reader() {
    timeout(TEST_TIMEOUT, async {
        for protocol in [Protocol::Http1, Protocol::Http2] {
            let fixture = Fixture::new(Protocol::Auto, false, Target::Echo, None, 1, false).await;
            let mut config = fixture.client_config(protocol, None);
            config.server.push_str("/tunnel");
            let client = Client::new(config).unwrap();
            let first = client.connect().await.unwrap();
            assert!(format!("{:#}", client.connect().await.err().unwrap()).contains("503"));
            drop(first);
            let next = loop {
                match client.connect().await {
                    Ok(tunnel) => break tunnel,
                    Err(error) => {
                        assert!(format!("{error:#}").contains("503"), "{error:#}");
                        sleep(Duration::from_millis(10)).await;
                    }
                }
            };
            let (mut reader, mut writer) = tokio::io::split(next.io);
            let read = tokio::spawn(async move { reader.read_u8().await });
            writer.flush().await.unwrap();
            client.close();
            assert!(read.await.unwrap().is_err());
            assert!(writer.write_all(b"closed").await.is_err());
            fixture.stop().await;
        }
    })
    .await
    .unwrap();
}

#[tokio::test]
async fn path_pairs_do_not_deadlock_at_h2_stream_quota() {
    timeout(TEST_TIMEOUT, async {
        let fixture = Fixture::new(Protocol::Auto, false, Target::Echo, None, 256, false).await;
        let mut config = fixture.client_config(Protocol::Auto, None);
        config.server.push_str("/tunnel");
        let client = Client::new(config).unwrap();
        let barrier = Arc::new(tokio::sync::Barrier::new(192));
        let mut tasks = JoinSet::new();
        for _ in 0..192 {
            let client = client.clone();
            let barrier = barrier.clone();
            tasks.spawn(async move {
                let mut tunnel = client.connect().await.unwrap();
                barrier.wait().await;
                tunnel.io.write_all(b"hello").await.unwrap();
                tunnel.io.shutdown().await.unwrap();
                let mut result = Vec::new();
                tunnel.io.read_to_end(&mut result).await.unwrap();
                assert_eq!(result, b"hello");
            });
        }
        while let Some(result) = tasks.join_next().await {
            result.unwrap();
        }
        assert_eq!(fixture.accepted_http.load(Ordering::SeqCst), 2);
        fixture.stop().await;
    })
    .await
    .unwrap();
}

#[tokio::test]
async fn unattached_path_session_times_out_and_releases_target() {
    use bytes::Bytes;
    use http_body_util::{BodyExt, Empty};
    use hyper::{Method, Request};
    use hyper_util::rt::TokioIo;
    timeout(TEST_TIMEOUT, async {
        let fixture = Fixture::new(Protocol::Auto, false, Target::Echo, None, 1, false).await;
        let stream = TcpStream::connect(fixture.address).await.unwrap();
        let (mut sender, connection) = hyper::client::conn::http1::handshake(TokioIo::new(stream))
            .await
            .unwrap();
        let driver = tokio::spawn(connection);
        let request = Request::builder()
            .method(Method::POST)
            .uri("/tunnel")
            .header("host", "localhost")
            .header("x-tunnel-action", "download")
            .header("x-tunnel-session", "ab".repeat(32))
            .body(Empty::<Bytes>::new())
            .unwrap();
        let mut response = sender.send_request(request).await.unwrap();
        assert_eq!(response.status(), hyper::StatusCode::OK);
        let frame = response.body_mut().frame().await.unwrap().unwrap();
        assert_eq!(frame.into_data().unwrap().as_ref(), &[0]);
        let interrupted = timeout(Duration::from_secs(5), response.into_body().collect())
            .await
            .unwrap();
        assert!(
            interrupted.is_err(),
            "an unpaired download must terminate with an error"
        );
        while fixture.completed_target.load(Ordering::SeqCst) == 0 {
            sleep(Duration::from_millis(5)).await;
        }
        let mut config = fixture.client_config(Protocol::Http2, None);
        config.server.push_str("/tunnel");
        roundtrip(&Client::new(config).unwrap(), Version::HTTP_2, 9).await;
        driver.abort();
        let _ = driver.await;
        fixture.stop().await;
    })
    .await
    .unwrap();
}
