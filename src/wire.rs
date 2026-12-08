//! Versioned framing, mutual PSK authentication, heartbeats and TCP half-close.
use crate::config::Config;
use anyhow::{Context, Result, bail, ensure};
use ring::{
    hmac,
    rand::{SecureRandom, SystemRandom},
};
use serde::{Serialize, de::DeserializeOwned};
use std::time::Duration;
use tokio::io::{AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt};
use tokio::time::{MissedTickBehavior, interval, timeout};
use tokio_util::sync::CancellationToken;

const MAGIC: &[u8; 8] = b"THTCP002";
pub(crate) const DATA: u8 = 1;
pub(crate) const FIN: u8 = 2;
pub(crate) const PING: u8 = 3;
pub(crate) const MESSAGE: u8 = 4;
pub(crate) const DATAGRAM: u8 = 5;
pub(crate) const MAX_DATAGRAM: usize = 65_507;
const MAX_DATA: usize = 65_536;
const MAX_MESSAGE: usize = 65_536;

pub(crate) fn random_id() -> Result<String> {
    let mut bytes = [0u8; 32];
    SystemRandom::new()
        .fill(&mut bytes)
        .map_err(|_| anyhow::anyhow!("secure random generator failed"))?;
    Ok(bytes.iter().map(|b| format!("{b:02x}")).collect())
}
pub(crate) fn routing_key(secret: &str) -> String {
    let key = hmac::Key::new(hmac::HMAC_SHA256, secret.as_bytes());
    hmac::sign(&key, b"tcp-http-tunnel/v2/routing")
        .as_ref()
        .iter()
        .map(|b| format!("{b:02x}"))
        .collect()
}
pub(crate) fn gate_key(secret: &str) -> String {
    let key = hmac::Key::new(hmac::HMAC_SHA256, secret.as_bytes());
    hmac::sign(&key, b"tcp-http-tunnel/v2/http-gate")
        .as_ref()
        .iter()
        .map(|b| format!("{b:02x}"))
        .collect()
}

/// Nonces prevent replay; role labels prevent reflection. HTTPS supplies traffic
/// confidentiality and integrity (the PSK handshake alone is not encryption).
pub(crate) async fn authenticate<S: AsyncRead + AsyncWrite + Unpin>(
    io: &mut S,
    secret: &str,
    server: bool,
) -> Result<()> {
    authenticate_inner(io, secret, server, None).await
}

pub(crate) async fn authenticate_and_request<S, T>(
    io: &mut S,
    secret: &str,
    request: &T,
) -> Result<()>
where
    S: AsyncRead + AsyncWrite + Unpin,
    T: Serialize,
{
    let message = serde_json::to_vec(request)?;
    ensure!(message.len() <= MAX_MESSAGE, "setup message too large");
    authenticate_inner(io, secret, false, Some(&message)).await
}

async fn authenticate_inner<S: AsyncRead + AsyncWrite + Unpin>(
    io: &mut S,
    secret: &str,
    server: bool,
    setup_message: Option<&[u8]>,
) -> Result<()> {
    let key = hmac::Key::new(hmac::HMAC_SHA256, secret.as_bytes());
    let mut local = [0u8; 32];
    SystemRandom::new()
        .fill(&mut local)
        .map_err(|_| anyhow::anyhow!("secure random generator failed"))?;
    let mut remote = [0u8; 32];
    let mut magic = [0u8; 8];
    let mut tag = [0u8; 32];
    if server {
        let mut challenge = [0u8; 40];
        challenge[..8].copy_from_slice(MAGIC);
        challenge[8..].copy_from_slice(&local);
        io.write_all(&challenge).await?;
        io.flush().await?;
        io.read_exact(&mut remote).await?;
        io.read_exact(&mut tag).await?;
        let transcript = [MAGIC.as_slice(), &local, &remote, b"client"].concat();
        hmac::verify(&key, &transcript, &tag)
            .map_err(|_| anyhow::anyhow!("client authentication failed"))?;
        let transcript = [MAGIC.as_slice(), &local, &remote, b"server"].concat();
        io.write_all(hmac::sign(&key, &transcript).as_ref()).await?;
        io.flush().await?;
    } else {
        io.read_exact(&mut magic).await?;
        ensure!(&magic == MAGIC, "unsupported tunnel protocol version");
        io.read_exact(&mut remote).await?;
        let transcript = [MAGIC.as_slice(), &remote, &local, b"client"].concat();
        let mut response = Vec::with_capacity(64 + setup_message.map_or(0, |m| 5 + m.len()));
        response.extend_from_slice(&local);
        response.extend_from_slice(hmac::sign(&key, &transcript).as_ref());
        // Pipeline route metadata with the client proof, saving one RTT. The
        // server authenticates before reading it; no TCP payload is sent until
        // the server proof AND route reply have both been verified.
        if let Some(message) = setup_message {
            response.push(MESSAGE);
            response.extend_from_slice(&(message.len() as u32).to_be_bytes());
            response.extend_from_slice(message);
        }
        io.write_all(&response).await?;
        io.flush().await?;
        io.read_exact(&mut tag).await?;
        let transcript = [MAGIC.as_slice(), &remote, &local, b"server"].concat();
        hmac::verify(&key, &transcript, &tag)
            .map_err(|_| anyhow::anyhow!("server authentication failed"))?;
    }
    Ok(())
}

pub(crate) async fn write_frame<W: AsyncWrite + Unpin>(
    writer: &mut W,
    kind: u8,
    data: &[u8],
) -> Result<()> {
    let mut header = [0u8; 5];
    header[0] = kind;
    header[1..].copy_from_slice(&(data.len() as u32).to_be_bytes());
    // Batch header + payload: prevents two tiny HTTP body chunks per data frame.
    let mut packet = Vec::with_capacity(5 + data.len());
    packet.extend_from_slice(&header);
    packet.extend_from_slice(data);
    writer.write_all(&packet).await?;
    writer.flush().await?;
    Ok(())
}

async fn read_exact_idle<R: AsyncRead + Unpin>(
    reader: &mut R,
    mut bytes: &mut [u8],
    idle: Option<Duration>,
) -> Result<()> {
    while !bytes.is_empty() {
        let count = match idle {
            Some(duration) => timeout(duration, reader.read(bytes))
                .await
                .context("peer heartbeat/data timed out")??,
            None => reader.read(bytes).await?,
        };
        ensure!(count > 0, "tunnel transport ended before FIN");
        bytes = &mut bytes[count..];
    }
    Ok(())
}

async fn read_packet<R: AsyncRead + Unpin>(
    reader: &mut R,
    data: &mut Vec<u8>,
    idle: Option<Duration>,
) -> Result<u8> {
    let mut header = [0u8; 5];
    read_exact_idle(reader, &mut header, idle).await?;
    let kind = header[0];
    let len = u32::from_be_bytes(header[1..].try_into().unwrap()) as usize;
    ensure!(
        match kind {
            DATA => (1..=MAX_DATA).contains(&len),
            DATAGRAM => len <= MAX_DATAGRAM,
            MESSAGE => (1..=MAX_MESSAGE).contains(&len),
            FIN | PING => len == 0,
            _ => false,
        },
        "invalid tunnel frame type or length"
    );
    data.resize(len, 0);
    read_exact_idle(reader, data, idle).await?;
    Ok(kind)
}

pub(crate) async fn read_frame<R: AsyncRead + Unpin>(
    reader: &mut R,
    data: &mut Vec<u8>,
) -> Result<u8> {
    read_packet(reader, data, None).await
}
pub(crate) async fn read_frame_idle<R: AsyncRead + Unpin>(
    reader: &mut R,
    data: &mut Vec<u8>,
    idle: Duration,
) -> Result<u8> {
    read_packet(reader, data, Some(idle)).await
}
pub(crate) async fn write_all_idle<W: AsyncWrite + Unpin>(
    writer: &mut W,
    mut data: &[u8],
    idle: Duration,
) -> Result<()> {
    while !data.is_empty() {
        let count = timeout(idle, writer.write(data))
            .await
            .context("write stalled")??;
        ensure!(count > 0, "transport stopped accepting bytes");
        data = &data[count..];
    }
    Ok(())
}

pub(crate) async fn send_message<W: AsyncWrite + Unpin, T: Serialize>(
    writer: &mut W,
    value: &T,
) -> Result<()> {
    let data = serde_json::to_vec(value)?;
    ensure!(data.len() <= MAX_MESSAGE, "control message too large");
    write_frame(writer, MESSAGE, &data).await
}
pub(crate) async fn receive_message<R: AsyncRead + Unpin, T: DeserializeOwned>(
    reader: &mut R,
) -> Result<T> {
    let mut data = Vec::new();
    ensure!(
        read_frame(reader, &mut data).await? == MESSAGE,
        "expected control message"
    );
    serde_json::from_slice(&data).context("invalid control message")
}

pub(crate) async fn relay<S, T>(io: S, tcp: T, config: &Config) -> Result<()>
where
    S: AsyncRead + AsyncWrite + Unpin,
    T: AsyncRead + AsyncWrite + Unpin,
{
    let (mut wire_read, mut wire_write) = tokio::io::split(io);
    let (mut tcp_read, mut tcp_write) = tokio::io::split(tcp);
    let local_fin = CancellationToken::new();
    let remote_fin = CancellationToken::new();
    let upload = async {
        // Reserve the wire header in the same reusable buffer as TCP payload.
        // This avoids allocating and copying 64 KiB for every DATA frame.
        let mut data = vec![0u8; 5 + config.tuning.buffer_size.min(MAX_DATA)];
        let mut ticks = interval(config.heartbeat());
        ticks.set_missed_tick_behavior(MissedTickBehavior::Delay);
        ticks.tick().await;
        loop {
            if local_fin.is_cancelled() && remote_fin.is_cancelled() {
                break;
            }
            let (kind, len) = tokio::select! {
                _ = remote_fin.cancelled(), if local_fin.is_cancelled() => break,
                _ = ticks.tick() => {
                    (PING, 0)
                },
                result = tcp_read.read(&mut data[5..]), if !local_fin.is_cancelled() => {
                    let len = result?;
                    (if len == 0 { FIN } else { DATA }, len)
                }
            };
            data[0] = kind;
            data[1..5].copy_from_slice(&(len as u32).to_be_bytes());
            write_all_idle(&mut wire_write, &data[..len + 5], config.peer_timeout()).await?;
            timeout(config.peer_timeout(), wire_write.flush())
                .await
                .context("tunnel flush stalled")??;
            if kind == FIN {
                local_fin.cancel();
            }
        }
        timeout(config.peer_timeout(), wire_write.shutdown())
            .await
            .context("tunnel shutdown timed out")??;
        Ok::<_, anyhow::Error>(())
    };
    let download = async {
        let mut data = Vec::with_capacity(MAX_DATA);
        loop {
            if local_fin.is_cancelled() && remote_fin.is_cancelled() {
                break;
            }
            let kind = tokio::select! {
                _ = local_fin.cancelled(), if remote_fin.is_cancelled() => break,
                result = read_frame_idle(&mut wire_read, &mut data, config.peer_timeout()) => result?,
            };
            match kind {
                DATA => {
                    ensure!(!remote_fin.is_cancelled(), "DATA received after FIN");
                    write_all_idle(&mut tcp_write, &data, config.peer_timeout())
                        .await
                        .context("TCP receiver stalled")?;
                }
                FIN => {
                    ensure!(!remote_fin.is_cancelled(), "duplicate FIN");
                    tcp_write.shutdown().await?;
                    remote_fin.cancel();
                }
                PING => {}
                _ => bail!("unexpected frame on data tunnel"),
            }
        }
        Ok::<_, anyhow::Error>(())
    };
    tokio::try_join!(upload, download)?;
    Ok(())
}

pub(crate) async fn deadline<T>(
    duration: Duration,
    operation: impl std::future::Future<Output = Result<T>>,
) -> Result<T> {
    timeout(duration, operation)
        .await
        .context("connection/authentication/setup timed out")?
}

#[cfg(test)]
mod tests {
    use super::*;
    const KEY: &str = "test-key-0123456789abcdef0123456789";
    #[tokio::test]
    async fn mutual_authentication_and_wrong_key() {
        for matching in [true, false] {
            let (mut server, mut client) = tokio::io::duplex(1024);
            let server = async move { authenticate(&mut server, KEY, true).await };
            let client = async move {
                authenticate(&mut client, if matching { KEY } else { "wrong" }, false).await
            };
            let (server, client) = timeout(Duration::from_secs(1), async {
                tokio::join!(server, client)
            })
            .await
            .unwrap();
            assert_eq!(server.is_ok(), matching);
            assert_eq!(client.is_ok(), matching);
        }
    }
    #[tokio::test]
    async fn client_rejects_server_without_key() {
        let (mut fake, mut client) = tokio::io::duplex(1024);
        let server = async move {
            fake.write_all(MAGIC).await.unwrap();
            fake.write_all(&[42; 32]).await.unwrap();
            let mut response = [0; 64];
            fake.read_exact(&mut response).await.unwrap();
            fake.write_all(&[0; 32]).await.unwrap();
        };
        let client = async move { authenticate(&mut client, KEY, false).await };
        let (_, result) = tokio::join!(server, client);
        assert!(
            result
                .unwrap_err()
                .to_string()
                .contains("server authentication failed")
        );
    }
    #[tokio::test]
    async fn authentication_proof_cannot_be_replayed_with_a_fresh_nonce() {
        let (mut fake, mut client) = tokio::io::duplex(1024);
        let capture = async move {
            fake.write_all(MAGIC).await.unwrap();
            fake.write_all(&[42; 32]).await.unwrap();
            let mut proof = [0; 64];
            fake.read_exact(&mut proof).await.unwrap();
            fake.write_all(&[0; 32]).await.unwrap();
            proof
        };
        let (_, proof) = tokio::join!(authenticate(&mut client, KEY, false), capture);
        let (mut real_server, mut attacker) = tokio::io::duplex(1024);
        let server = async move { authenticate(&mut real_server, KEY, true).await };
        let replay = async move {
            let mut challenge = [0; 40];
            attacker.read_exact(&mut challenge).await.unwrap();
            attacker.write_all(&proof).await.unwrap();
            let mut server_proof = [0; 32];
            assert!(attacker.read_exact(&mut server_proof).await.is_err());
        };
        let (result, ()) = tokio::join!(server, replay);
        assert!(
            result
                .unwrap_err()
                .to_string()
                .contains("client authentication failed")
        );
    }

    #[tokio::test]
    async fn datagrams_preserve_empty_and_maximum_boundaries() {
        let mut input = Vec::new();
        for len in [0usize, MAX_DATAGRAM, 1, 0] {
            input.push(DATAGRAM);
            input.extend_from_slice(&(len as u32).to_be_bytes());
            input.resize(input.len() + len, 0xa5);
        }
        let mut input = input.as_slice();
        let mut data = Vec::new();
        for len in [0usize, MAX_DATAGRAM, 1, 0] {
            assert_eq!(read_frame(&mut input, &mut data).await.unwrap(), DATAGRAM);
            assert_eq!(data, vec![0xa5; len]);
        }
        assert!(input.is_empty());
    }

    #[tokio::test]
    async fn reject_malformed_frames_before_allocation() {
        for header in [
            [DATA, 0xff, 0xff, 0xff, 0xff],
            [DATAGRAM, 0, 0, 0xff, 0xe4],
            [PING, 0, 0, 0, 1],
            [FIN, 0, 0, 0, 1],
            [99, 0, 0, 0, 0],
        ] {
            let mut input = header.as_slice();
            let mut data = Vec::new();
            assert!(read_frame(&mut input, &mut data).await.is_err());
            assert_eq!(data.capacity(), 0);
        }
        let mut truncated = [DATA, 0, 0, 0, 2, 42].as_slice();
        assert!(read_frame(&mut truncated, &mut Vec::new()).await.is_err());
    }
}

#[cfg(test)]
mod liveness_tests {
    use super::*;
    #[tokio::test]
    async fn partial_progress_resets_idle_deadlines() {
        let (mut sender, mut reader) = tokio::io::duplex(16);
        let send = async move {
            for byte in [DATA, 0, 0, 0, 4, 1, 2, 3, 4] {
                sender.write_u8(byte).await.unwrap();
                tokio::time::sleep(Duration::from_millis(80)).await;
            }
        };
        let receive = async move {
            let mut data = Vec::new();
            assert_eq!(
                read_frame_idle(&mut reader, &mut data, Duration::from_millis(250))
                    .await
                    .unwrap(),
                DATA
            );
            assert_eq!(data, [1, 2, 3, 4]);
        };
        tokio::join!(send, receive);
        let (mut writer, mut reader) = tokio::io::duplex(1);
        let slow_read = async move {
            for expected in 1..=9 {
                assert_eq!(reader.read_u8().await.unwrap(), expected);
                tokio::time::sleep(Duration::from_millis(80)).await;
            }
        };
        let slow_write = async move {
            write_all_idle(
                &mut writer,
                &[1, 2, 3, 4, 5, 6, 7, 8, 9],
                Duration::from_millis(250),
            )
            .await
            .unwrap();
        };
        tokio::join!(slow_read, slow_write);
    }

    #[tokio::test]
    async fn silent_peer_times_out_and_does_not_inject_heartbeats_into_tcp() {
        let config = Config::parse("mode: 'server'\nauth_key: '0123456789abcdef0123456789abcdef'\nlisten: '127.0.0.1:8080'\nheartbeat_interval: 1s\npeer_timeout: 3s\n").unwrap();
        let (wire, mut remote) = tokio::io::duplex(1024);
        let (tcp, mut app) = tokio::io::duplex(1024);
        let task = tokio::spawn(async move { relay(wire, tcp, &config).await });
        let mut frame = Vec::new();
        assert_eq!(
            timeout(Duration::from_secs(2), read_frame(&mut remote, &mut frame))
                .await
                .unwrap()
                .unwrap(),
            PING
        );
        let error = timeout(Duration::from_secs(3), task)
            .await
            .unwrap()
            .unwrap()
            .unwrap_err();
        assert!(error.to_string().contains("peer heartbeat/data timed out"));
        let mut application_bytes = Vec::new();
        app.read_to_end(&mut application_bytes).await.unwrap();
        assert!(application_bytes.is_empty());
    }
}
