use std::time::Duration;

use tcpudp_http_tunnel::config::Config;
use tcpudp_http_tunnel::runtime;
use tokio::{
    io::{AsyncReadExt, AsyncWriteExt},
    net::{TcpListener, TcpStream},
    time::{sleep, timeout},
};
use tokio_util::sync::CancellationToken;

const KEY: &str = "8ac763d1aa42dc700089b21fea439755";

async fn echo_target(listener: TcpListener) -> anyhow::Result<()> {
    loop {
        let (stream, _) = listener.accept().await?;
        tokio::spawn(async move {
            let (mut read, mut write) = stream.into_split();
            let _ = tokio::io::copy(&mut read, &mut write).await;
        });
    }
}

async fn wait_for_connection(address: std::net::SocketAddr) -> TcpStream {
    timeout(Duration::from_secs(20), async {
        loop {
            if let Ok(stream) = TcpStream::connect(address).await {
                return stream;
            }
            sleep(Duration::from_millis(20)).await;
        }
    })
    .await
    .expect("SOCKS5 listener did not start")
}

async fn socks_connect(
    mut proxy: TcpStream,
    target: std::net::SocketAddr,
) -> anyhow::Result<TcpStream> {
    proxy.write_all(&[5, 1, 0]).await?;
    let mut response = [0; 2];
    proxy.read_exact(&mut response).await?;
    assert_eq!(response, [5, 0]);
    let ip = match target.ip() {
        std::net::IpAddr::V4(ip) => ip.octets(),
        std::net::IpAddr::V6(_) => anyhow::bail!("test uses an IPv4 target"),
    };
    let mut request = vec![5, 1, 0, 1];
    request.extend(ip);
    request.extend(target.port().to_be_bytes());
    proxy.write_all(&request).await?;
    let mut response = [0; 10];
    proxy.read_exact(&mut response).await?;
    assert_eq!(response[0], 5);
    assert_eq!(response[1], 0, "SOCKS5 CONNECT failed: {response:?}");
    Ok(proxy)
}

#[tokio::test]
async fn socks5_forwards_in_both_directions_over_authenticated_websocket() {
    let server_tunnel = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let server_tunnel_address = server_tunnel.local_addr().unwrap();
    drop(server_tunnel);
    let server_socks = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let server_socks_address = server_socks.local_addr().unwrap();
    drop(server_socks);
    let client_socks = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let client_socks_address = client_socks.local_addr().unwrap();
    drop(client_socks);
    let server_target = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let server_target_address = server_target.local_addr().unwrap();
    let client_target = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let client_target_address = client_target.local_addr().unwrap();

    let server = Config::parse(&format!(
        "mode: server\nauth_key: '{KEY}'\nlisten: '{server_tunnel_address}'\ntunnel_protocol: websocket\nheartbeat_interval: 1s\npeer_timeout: 6s\nconnect_timeout: 2s\nsocks5:\n  listen: '{server_socks_address}'\n  allow: ['{server_target_address}']\n"
    ))
    .unwrap();
    let client = Config::parse(&format!(
        "mode: client\nauth_key: '{KEY}'\nserver: 'http://{server_tunnel_address}/tunnel'\ntunnel_protocol: websocket\nheartbeat_interval: 1s\npeer_timeout: 6s\nconnect_timeout: 2s\nsocks5:\n  listen: '{client_socks_address}'\n  allow: ['{client_target_address}']\n"
    ))
    .unwrap();

    let cancel = CancellationToken::new();
    let server_cancel = cancel.clone();
    let server_task = tokio::spawn(runtime::run(server, server_cancel));
    let client_task = tokio::spawn(runtime::run(client, cancel.clone()));
    let server_echo = tokio::spawn(echo_target(server_target));
    let client_echo = tokio::spawn(echo_target(client_target));

    let mut via_server = socks_connect(
        wait_for_connection(client_socks_address).await,
        server_target_address,
    )
    .await
    .unwrap();
    via_server.write_all(b"client-to-server").await.unwrap();
    let mut data = vec![0; 16];
    via_server.read_exact(&mut data).await.unwrap();
    assert_eq!(&data, b"client-to-server");

    let mut via_client = socks_connect(
        wait_for_connection(server_socks_address).await,
        client_target_address,
    )
    .await
    .unwrap();
    via_client.write_all(b"server-to-client").await.unwrap();
    let mut data = vec![0; 16];
    via_client.read_exact(&mut data).await.unwrap();
    assert_eq!(&data, b"server-to-client");

    cancel.cancel();
    server_echo.abort();
    client_echo.abort();
    server_task.abort();
    client_task.abort();
    let _ = server_task.await;
    let _ = client_task.await;
}
