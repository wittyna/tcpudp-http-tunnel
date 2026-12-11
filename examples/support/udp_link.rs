//! Local-only, single-client QUIC packet impairment for benchmarks.
//! Each direction has a bounded queue, independent rate cap and reproducible
//! pseudo-random loss. This is not a kernel network emulator or an Internet model.
use anyhow::Result;
use std::{net::SocketAddr, sync::Arc, time::Duration};
use tokio::{
    net::UdpSocket,
    sync::mpsc,
    task::JoinSet,
    time::{Instant, sleep_until},
};
use tokio_util::sync::CancellationToken;

#[derive(Clone, Copy)]
pub struct Settings {
    pub rtt_ms: u64,
    pub bandwidth_mbps: u64,
    pub loss_ppm: u32,
}

struct Packet {
    data: Vec<u8>,
    peer: SocketAddr,
    due: Instant,
}

async fn direction(
    read: Arc<UdpSocket>,
    write: Arc<UdpSocket>,
    fixed_peer: Option<SocketAddr>,
    client: Arc<std::sync::Mutex<Option<SocketAddr>>>,
    settings: Settings,
    mut random: u64,
) -> Result<()> {
    // ~6 MiB per direction; full queues drop. Emulate IPv4 MTU 1500, without
    // truncating a larger datagram into an apparently valid QUIC packet.
    let (tx, mut rx) = mpsc::channel::<Packet>(4096);
    let receive = async {
        let mut buffer = [0u8; 65536];
        let mut next = Instant::now();
        loop {
            let (len, source) = read.recv_from(&mut buffer).await?;
            if len > 1472 {
                continue;
            }
            let peer = if let Some(peer) = fixed_peer {
                *client.lock().unwrap() = Some(source);
                peer
            } else {
                let Some(peer) = *client.lock().unwrap() else {
                    continue;
                };
                peer
            };
            random ^= random << 13;
            random ^= random >> 7;
            random ^= random << 17;
            if random % 1_000_000 < u64::from(settings.loss_ppm) {
                continue;
            }
            let Ok(permit) = tx.try_reserve() else {
                continue;
            };
            next = next.max(Instant::now());
            if settings.bandwidth_mbps != 0 {
                next += Duration::from_secs_f64(
                    len as f64 * 8.0 / (settings.bandwidth_mbps as f64 * 1e6),
                );
            }
            permit.send(Packet {
                data: buffer[..len].to_vec(),
                peer,
                due: next + Duration::from_secs_f64(settings.rtt_ms as f64 / 2000.0),
            });
        }
        #[allow(unreachable_code)]
        Ok::<_, anyhow::Error>(())
    };
    let send = async {
        while let Some(packet) = rx.recv().await {
            sleep_until(packet.due).await;
            if fixed_peer.is_some() {
                write.send(&packet.data).await?;
            } else {
                write.send_to(&packet.data, packet.peer).await?;
            }
        }
        Ok::<_, anyhow::Error>(())
    };
    tokio::try_join!(receive, send)?;
    Ok(())
}

pub async fn start(
    upstream: SocketAddr,
    settings: Settings,
    cancel: CancellationToken,
    tasks: &mut JoinSet<()>,
) -> Result<SocketAddr> {
    let front = Arc::new(UdpSocket::bind("127.0.0.1:0").await?);
    let back = Arc::new(UdpSocket::bind("127.0.0.1:0").await?);
    back.connect(upstream).await?;
    let address = front.local_addr()?;
    let client = Arc::new(std::sync::Mutex::new(None));
    tasks.spawn(async move {
        tokio::select! {
            _ = cancel.cancelled() => {},
            result = async {
                tokio::try_join!(
                    direction(front.clone(), back.clone(), Some(upstream), client.clone(), settings, 0x987654321),
                    direction(back, front, None, client, settings, 0x123456789),
                )
            } => { if let Err(error) = result { eprintln!("QUIC benchmark link ended: {error:#}"); } }
        }
    });
    Ok(address)
}
