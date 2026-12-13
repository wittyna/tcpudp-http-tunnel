//! Minimal SOCKS5 CONNECT support for dynamic TCP forwarding.
use anyhow::{Context, Result, bail, ensure};
use std::net::{IpAddr, Ipv4Addr, Ipv6Addr};
use tokio::{
    io::{AsyncReadExt, AsyncWriteExt},
    net::TcpStream,
};

const VERSION: u8 = 5;
const NO_AUTH: u8 = 0;
const NO_ACCEPTABLE_METHODS: u8 = 0xff;

/// Complete the client-side SOCKS5 negotiation and return the requested
/// authority in the canonical `host:port` form used by the tunnel request.
pub(crate) async fn negotiate(stream: &mut TcpStream) -> Result<String> {
    ensure!(
        stream.read_u8().await? == VERSION,
        "SOCKS5 version is required"
    );
    let methods = stream.read_u8().await?;
    let mut offered = vec![0u8; methods as usize];
    stream.read_exact(&mut offered).await?;
    if !offered.contains(&NO_AUTH) {
        stream.write_all(&[VERSION, NO_ACCEPTABLE_METHODS]).await?;
        stream.flush().await?;
        bail!("SOCKS5 client does not offer no-authentication");
    }
    stream.write_all(&[VERSION, NO_AUTH]).await?;
    stream.flush().await?;

    ensure!(
        stream.read_u8().await? == VERSION,
        "SOCKS5 request version is required"
    );
    let command = stream.read_u8().await?;
    let reserved = stream.read_u8().await?;
    let atyp = stream.read_u8().await?;
    if command != 1 || reserved != 0 {
        reply(stream, 0x07).await?;
        bail!("SOCKS5 supports CONNECT only");
    }
    let host = match atyp {
        1 => IpAddr::V4(Ipv4Addr::from(stream.read_u32().await?)).to_string(),
        3 => {
            let length = stream.read_u8().await? as usize;
            ensure!((1..=255).contains(&length), "invalid SOCKS5 domain length");
            let mut bytes = vec![0u8; length];
            stream.read_exact(&mut bytes).await?;
            String::from_utf8(bytes).context("SOCKS5 domain is not UTF-8")?
        }
        4 => {
            let mut bytes = [0u8; 16];
            stream.read_exact(&mut bytes).await?;
            IpAddr::V6(Ipv6Addr::from(bytes)).to_string()
        }
        _ => {
            reply(stream, 0x08).await?;
            bail!("unsupported SOCKS5 address type");
        }
    };
    let port = stream.read_u16().await?;
    ensure!(port > 0, "SOCKS5 destination port must be nonzero");
    Ok(if host.contains(':') {
        format!("[{host}]:{port}")
    } else {
        format!("{host}:{port}")
    })
}

pub(crate) async fn reply(stream: &mut TcpStream, code: u8) -> Result<()> {
    stream
        .write_all(&[VERSION, code, 0, 1, 0, 0, 0, 0, 0, 0])
        .await?;
    stream.flush().await?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use tokio::{
        io::{AsyncReadExt, AsyncWriteExt},
        net::TcpListener,
    };

    #[tokio::test]
    async fn negotiates_ipv4_domain_and_ipv6_connect_requests() {
        let mut ipv6 = vec![5, 1, 0, 4];
        ipv6.extend([0u8; 15]);
        ipv6.extend([1, 0x04, 0xd2]);
        for (request, expected) in [
            (vec![5, 1, 0, 1, 127, 0, 0, 1, 0x04, 0xd2], "127.0.0.1:1234"),
            (
                vec![
                    5, 1, 0, 3, 8, b'd', b'b', b'.', b'l', b'o', b'c', b'a', b'l', 0x04, 0xd2,
                ],
                "db.local:1234",
            ),
            (ipv6, "[::1]:1234"),
        ] {
            let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
            let address = listener.local_addr().unwrap();
            let server = tokio::spawn(async move {
                let (mut stream, _) = listener.accept().await.unwrap();
                negotiate(&mut stream).await.unwrap()
            });
            let mut client = TcpStream::connect(address).await.unwrap();
            client.write_all(&[5, 1, 0]).await.unwrap();
            let mut method = [0; 2];
            client.read_exact(&mut method).await.unwrap();
            assert_eq!(method, [5, 0]);
            client.write_all(&request).await.unwrap();
            assert_eq!(server.await.unwrap(), expected);
        }
    }

    #[tokio::test]
    async fn rejects_authentication_and_non_connect_requests() {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let address = listener.local_addr().unwrap();
        let server = tokio::spawn(async move {
            let (mut stream, _) = listener.accept().await.unwrap();
            assert!(negotiate(&mut stream).await.is_err());
        });
        let mut client = TcpStream::connect(address).await.unwrap();
        client.write_all(&[5, 1, 2]).await.unwrap();
        let mut reply = [0; 2];
        client.read_exact(&mut reply).await.unwrap();
        assert_eq!(reply, [5, NO_ACCEPTABLE_METHODS]);
        server.await.unwrap();

        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let address = listener.local_addr().unwrap();
        let server = tokio::spawn(async move {
            let (mut stream, _) = listener.accept().await.unwrap();
            assert!(negotiate(&mut stream).await.is_err());
        });
        let mut client = TcpStream::connect(address).await.unwrap();
        client.write_all(&[5, 1, 0]).await.unwrap();
        let mut method = [0; 2];
        client.read_exact(&mut method).await.unwrap();
        client
            .write_all(&[5, 2, 0, 1, 127, 0, 0, 1, 0, 80])
            .await
            .unwrap();
        let mut response = [0; 10];
        client.read_exact(&mut response).await.unwrap();
        assert_eq!(response[0..2], [5, 7]);
        server.await.unwrap();
    }
}
