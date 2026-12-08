mod support {
    pub mod nginx;
}
use std::{path::PathBuf, time::Duration};
use support::nginx::Hop;
use tcpudp_http_tunnel::{
    client::{Client, ClientConfig},
    server::{self, ServerConfig},
};
use tokio::{
    io::{AsyncReadExt, AsyncWriteExt},
    net::TcpListener,
    task::JoinSet,
    time::timeout,
};
use tokio_util::sync::CancellationToken;

#[tokio::test]
#[ignore = "requires NGINX_BIN pointing to nginx >= 1.25.1"]
async fn two_nginx_hops_rewrite_paths_and_preserve_streams() {
    timeout(Duration::from_secs(60), async {
        let binary = PathBuf::from(std::env::var_os("NGINX_BIN").expect("set NGINX_BIN"));
        let files = tempfile::tempdir().unwrap();
        let cert = files.path().join("cert.pem");
        let key = files.path().join("key.pem");
        let generated = rcgen::generate_simple_self_signed(vec!["localhost".into()]).unwrap();
        std::fs::write(&cert, generated.cert.pem()).unwrap();
        std::fs::write(&key, generated.signing_key.serialize_pem()).unwrap();
        for tls in [false, true] {
            for h2 in [false, true] {
                for server_first in [false, true] {
                    eprintln!("nginx matrix: tls={tls}, h2={h2}, server_first={server_first}");
                    let target = TcpListener::bind("127.0.0.1:0").await.unwrap();
                    let mut config = ServerConfig::new(target.local_addr().unwrap().to_string());
                    config.token = Some("proxy-test-secret".into());
                    let target_task = tokio::spawn(async move {
                        let mut tasks = JoinSet::new();
                        loop {
                            tokio::select! {
                                Some(result) = tasks.join_next(), if !tasks.is_empty() => { result.unwrap(); },
                                accepted = target.accept() => {
                                    let (mut stream, _) = accepted.unwrap();
                                    tasks.spawn(async move {
                                        if server_first {
                                            stream.write_all(b"greeting").await.unwrap();
                                            stream.shutdown().await.unwrap();
                                            let mut data = Vec::new();
                                            stream.read_to_end(&mut data).await.unwrap();
                                            assert_eq!(data, b"client after EOF");
                                        } else {
                                            let (mut read, mut write) = stream.split();
                                            let _ = tokio::io::copy(&mut read, &mut write).await;
                                            let _ = write.shutdown().await;
                                        }
                                    });
                                }
                            }
                        }
                    });
                    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
                    let address = listener.local_addr().unwrap();
                    let cancel = CancellationToken::new();
                    let server = tokio::spawn(server::serve(listener, config, cancel.clone()));
                    let (_inner, inner) = Hop { binary: &binary, directory: files.path(), name: "inner", upstream: address,
                        route: "/relay", upstream_route: "/tunnel", tls: None, http2: false }.start().await.unwrap();
                    let (_outer, outer) = Hop { binary: &binary, directory: files.path(), name: "outer", upstream: inner,
                        route: "/edge/tcp", upstream_route: "/relay", tls: tls.then_some((cert.as_path(), key.as_path())), http2: h2 }.start().await.unwrap();
                    let scheme = if tls { "https" } else { "http" };
                    let mut config = ClientConfig::new(format!("{scheme}://localhost:{}/edge/tcp?route=a%2Fb", outer.port()));
                    config.token = Some("proxy-test-secret".into());
                    config.connect_timeout = Duration::from_secs(4);
                    if tls { config.ca_cert = Some(cert.clone()); }
                    let client = Client::new(config).unwrap();
                    let mut tasks = JoinSet::new();
                    for _ in 0..8 {
                        let client = client.clone();
                        let logs = files.path().to_owned();
                        tasks.spawn(async move {
                            let mut tunnel = client.connect().await.unwrap_or_else(|e| panic!("{e:#}\nouter: {}\ninner: {}", std::fs::read_to_string(logs.join("outer.log")).unwrap_or_default(), std::fs::read_to_string(logs.join("inner.log")).unwrap_or_default()));
                            assert_eq!(tunnel.protocol, if h2 { hyper::Version::HTTP_2 } else { hyper::Version::HTTP_11 });
                            if server_first {
                                let mut bytes = Vec::new();
                                tunnel.io.read_to_end(&mut bytes).await.unwrap();
                                assert_eq!(bytes, b"greeting");
                                tunnel.io.write_all(b"client after EOF").await.unwrap();
                                tunnel.io.shutdown().await.unwrap();
                            } else {
                                let payload: Vec<u8> = (0..2*1024*1024).map(|i| i as u8).collect();
                                let (mut read, mut write) = tokio::io::split(tunnel.io);
                                let sending = async { write.write_all(&payload).await.unwrap(); write.shutdown().await.unwrap(); };
                                let receiving = async { let mut bytes = Vec::new(); read.read_to_end(&mut bytes).await.unwrap(); assert_eq!(bytes, payload); };
                                tokio::join!(sending, receiving);
                            }
                        });
                    }
                    while let Some(result) = tasks.join_next().await { result.unwrap(); }
                    client.close();
                    cancel.cancel();
                    server.await.unwrap().unwrap();
                    target_task.abort();
                    let _ = target_task.await;
                    // Verify both rewrites retained the query string in real proxy logs.
                    let outer_log = std::fs::read_to_string(files.path().join("outer-access.log")).unwrap();
                    let inner_log = std::fs::read_to_string(files.path().join("inner-access.log")).unwrap();
                    assert!(outer_log.contains("/edge/tcp?route=a%2Fb"));
                    assert!(inner_log.contains("/relay?route=a%2Fb"));
                }
            }
        }
    }).await.unwrap();
}
