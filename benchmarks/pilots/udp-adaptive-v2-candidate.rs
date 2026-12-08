//! Datagram forwarding over the existing authenticated, ordered tunnel.
//! One association per listener/source address isolates reply routing and queues.
use crate::{
    config::{Config, Network},
    wire,
};
use anyhow::{Context, Result, bail, ensure};
use bytes::Bytes;
use std::{
    collections::HashMap,
    future::Future,
    net::SocketAddr,
    sync::{
        Arc,
        atomic::{AtomicU64, Ordering},
    },
    time::Duration,
};
use tokio::{
    io::{AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt},
    net::{UdpSocket, lookup_host},
    sync::mpsc,
    task::JoinSet,
    time::{Instant, MissedTickBehavior, interval, sleep_until, timeout},
};
use tokio_util::sync::CancellationToken;
use tracing::{debug, warn};

const INITIAL_BUFFER: usize = 8 * 1024;
const READ_LIMIT: usize = 5 + wire::MAX_DATAGRAM;

fn grow_buffer(buffer: &mut Vec<u8>, size: usize) {
    if buffer.len() < size {
        buffer.reserve_exact(size - buffer.len());
        buffer.resize(size, 0);
    }
}

pub(crate) struct Endpoint {
    socket: Arc<UdpSocket>,
    peer: Option<SocketAddr>,
    incoming: Option<mpsc::Receiver<Bytes>>,
}

pub(crate) async fn target(config: &Config, route: &str) -> Result<Endpoint> {
    let target = config
        .targets
        .iter()
        .find(|t| t.name == route && t.protocol == Network::Udp)
        .context("route is not in the UDP target allowlist")?;
    wire::deadline(config.connect_timeout(), async {
        let addresses = lookup_host(&target.address)
            .await
            .context("resolve UDP target")?;
        let mut last = None;
        for address in addresses {
            let result = async {
                let socket = UdpSocket::bind(if address.is_ipv4() {
                    "0.0.0.0:0"
                } else {
                    "[::]:0"
                })
                .await?;
                socket.connect(address).await?;
                Ok::<_, std::io::Error>(socket)
            }
            .await;
            match result {
                Ok(socket) => {
                    return Ok(Endpoint {
                        socket: Arc::new(socket),
                        peer: None,
                        incoming: None,
                    });
                }
                Err(error) => last = Some(error),
            }
        }
        bail!(
            "cannot open UDP target: {}",
            last.map_or_else(|| "no resolved addresses".into(), |e| e.to_string())
        )
    })
    .await
}

struct Association {
    generation: u64,
    sender: mpsc::Sender<Bytes>,
}

/// The caller acquires the shared TCP/UDP permit before accepting an association.
/// The first datagram is queued while authentication and route setup complete.
pub(crate) async fn listen<F, Fut>(
    socket: UdpSocket,
    config: Arc<Config>,
    cancel: CancellationToken,
    mut start: F,
) -> Result<()>
where
    F: FnMut(Endpoint) -> Option<Fut>,
    Fut: Future<Output = Result<()>> + Send + 'static,
{
    let socket = Arc::new(socket);
    let mut peers: HashMap<SocketAddr, Association> = HashMap::new();
    let mut tasks = JoinSet::new();
    // Large enough to detect/reject oversized IPv6 datagrams without truncating them.
    let mut buffer = vec![0u8; 65_536];
    let mut generation = 0u64;
    let mut dropped = 0u64;
    let mut report = interval(Duration::from_secs(30));
    report.set_missed_tick_behavior(MissedTickBehavior::Delay);
    loop {
        tokio::select! {
            biased;
            _ = cancel.cancelled() => {
                tasks.abort_all();
                while tasks.join_next().await.is_some() {}
                return Ok(());
            }
            Some(result) = tasks.join_next(), if !tasks.is_empty() => {
                let (peer, finished, result) = result.context("UDP association task panicked")?;
                if peers.get(&peer).is_some_and(|p| p.generation == finished) { peers.remove(&peer); }
                if let Err(error) = result { debug!(%peer, error = %format!("{error:#}"), "UDP association ended"); }
            }
            _ = report.tick() => {
                if dropped > 0 { warn!(dropped, "UDP datagrams dropped: queue full, limit reached, oversized or tunnel unavailable"); dropped = 0; }
            }
            received = socket.recv_from(&mut buffer) => {
                let (len, peer) = received.context("receive local UDP datagram")?;
                if len > wire::MAX_DATAGRAM { dropped += 1; continue; }
                if peers.get(&peer).is_some_and(|p| p.sender.is_closed()) { peers.remove(&peer); }
                if let std::collections::hash_map::Entry::Vacant(entry) = peers.entry(peer) {
                    let (sender, incoming) = mpsc::channel(config.udp_queue_capacity);
                    let endpoint = Endpoint { socket: socket.clone(), peer: Some(peer), incoming: Some(incoming) };
                    let Some(future) = start(endpoint) else { dropped += 1; continue; };
                    generation = generation.wrapping_add(1);
                    let current = generation;
                    entry.insert(Association { generation: current, sender });
                    tasks.spawn(async move { (peer, current, future.await) });
                }
                let sender = &peers.get(&peer).unwrap().sender;
                // Reserve before copying: overload does not allocate a packet just to drop it.
                match sender.try_reserve() {
                    Ok(permit) => permit.send(Bytes::copy_from_slice(&buffer[..len])),
                    Err(_) => dropped += 1,
                }
            }
        }
    }
}

pub(crate) async fn relay<S>(io: S, endpoint: Endpoint, config: &Config) -> Result<()>
where
    S: AsyncRead + AsyncWrite + Unpin,
{
    let Endpoint {
        socket,
        peer,
        mut incoming,
    } = endpoint;
    let (mut reader, mut writer) = tokio::io::split(io);
    let started = Instant::now();
    let activity = AtomicU64::new(0);
    let touch = || activity.store(started.elapsed().as_millis() as u64, Ordering::Relaxed);
    let upload = async {
        // At most 16 ready datagrams / ~128 KiB per write. No batching timer:
        // a lone datagram is flushed immediately. The extra space detects oversized input.
        // Listener payload lengths are known before copying. Allocate small and
        // grow only as needed; socket receives still need full-size scratch space
        // so oversized datagrams can be detected instead of silently truncated.
        let mut packet = vec![
            0u8;
            if incoming.is_some() {
                INITIAL_BUFFER
            } else {
                5 + 65_536 * 2
            }
        ];
        let mut ticks = interval(config.heartbeat());
        ticks.set_missed_tick_behavior(MissedTickBehavior::Delay);
        ticks.tick().await;
        loop {
            let receive = async {
                if let Some(queue) = &mut incoming {
                    let data = queue.recv().await.context("UDP listener closed")?;
                    grow_buffer(&mut packet, 5 + data.len());
                    packet[5..5 + data.len()].copy_from_slice(&data);
                    Ok::<_, anyhow::Error>(data.len())
                } else {
                    Ok(socket.recv(&mut packet[5..5 + 65_536]).await?)
                }
            };
            let (kind, len) = tokio::select! {
                _ = ticks.tick() => (wire::PING, 0),
                result = receive => {
                    let len = result?;
                    if len > wire::MAX_DATAGRAM { continue; }
                    touch();
                    (wire::DATAGRAM, len)
                }
            };
            packet[0] = kind;
            packet[1..5].copy_from_slice(&(len as u32).to_be_bytes());
            let mut used = 5 + len;
            if kind == wire::DATAGRAM {
                for _ in 1..16 {
                    if used >= 65_536 {
                        break;
                    }
                    let next = if let Some(queue) = &mut incoming {
                        match queue.try_recv() {
                            Ok(data) => {
                                grow_buffer(&mut packet, used + 5 + data.len());
                                packet[used + 5..used + 5 + data.len()].copy_from_slice(&data);
                                data.len()
                            }
                            Err(_) => break,
                        }
                    } else {
                        match socket.try_recv(&mut packet[used + 5..used + 5 + 65_536]) {
                            Ok(len) => len,
                            Err(error) if error.kind() == std::io::ErrorKind::WouldBlock => break,
                            Err(error) => return Err(error.into()),
                        }
                    };
                    if next > wire::MAX_DATAGRAM {
                        continue;
                    }
                    packet[used] = wire::DATAGRAM;
                    packet[used + 1..used + 5].copy_from_slice(&(next as u32).to_be_bytes());
                    used += 5 + next;
                }
            }
            wire::write_all_idle(&mut writer, &packet[..used], config.peer_timeout()).await?;
            timeout(config.peer_timeout(), writer.flush())
                .await
                .context("UDP tunnel flush stalled")??;
        }
        #[allow(unreachable_code)]
        Ok::<_, anyhow::Error>(())
    };
    let download = async {
        let mut frames = DatagramReader::new();
        loop {
            let (kind, data) = frames.next(&mut reader, config.peer_timeout()).await?;
            match kind {
                wire::PING => {}
                wire::FIN => return Ok::<_, anyhow::Error>(()),
                wire::DATAGRAM => {
                    let sent = timeout(config.peer_timeout(), async {
                        if let Some(peer) = peer {
                            socket.send_to(data, peer).await
                        } else {
                            socket.send(data).await
                        }
                    })
                    .await
                    .context("UDP socket write stalled")??;
                    ensure!(sent == data.len(), "partial UDP datagram send");
                    touch();
                }
                _ => bail!("unexpected frame on UDP tunnel"),
            }
        }
    };
    let expire = async {
        let idle = Duration::from_secs(config.udp_idle_timeout_secs);
        loop {
            let last = Duration::from_millis(activity.load(Ordering::Relaxed));
            let deadline = started + last + idle;
            if Instant::now() >= deadline {
                break;
            }
            sleep_until(deadline).await;
        }
    };
    // UDP has no half-close. Dropping the stream also discards in-flight packets;
    // reconnecting creates a fresh association and never replays old datagrams.
    tokio::select! {
        result = upload => result,
        result = download => result,
        _ = expire => Ok(()),
    }
}

/// Read ahead across frame boundaries and send payloads directly from this buffer.
/// Partial headers/payloads survive refills; untrusted lengths never grow it.
struct DatagramReader {
    buffer: Vec<u8>,
    start: usize,
    end: usize,
}

impl DatagramReader {
    fn new() -> Self {
        Self {
            buffer: vec![0; INITIAL_BUFFER],
            start: 0,
            end: 0,
        }
    }

    async fn next<R: AsyncRead + Unpin>(
        &mut self,
        reader: &mut R,
        idle: Duration,
    ) -> Result<(u8, &[u8])> {
        loop {
            let mut needed = 5;
            if self.end - self.start >= 5 {
                let kind = self.buffer[self.start];
                let len = u32::from_be_bytes(
                    self.buffer[self.start + 1..self.start + 5]
                        .try_into()
                        .unwrap(),
                ) as usize;
                ensure!(
                    match kind {
                        wire::DATAGRAM => len <= wire::MAX_DATAGRAM,
                        wire::FIN | wire::PING => len == 0,
                        _ => false,
                    },
                    "invalid UDP tunnel frame type or length"
                );
                if self.end - self.start >= 5 + len {
                    let payload = self.start + 5;
                    self.start = payload + len;
                    return Ok((kind, &self.buffer[payload..self.start]));
                }
                needed = 5 + len;
            }
            // Full reads indicate a batch/burst. Grow read-ahead geometrically,
            // but never beyond one maximum frame. Small idle flows stay small.
            let size = if self.end == self.buffer.len() {
                (self.buffer.len() * 2).min(READ_LIMIT).max(needed)
            } else {
                needed
            };
            if self.start > 0 {
                self.buffer.copy_within(self.start..self.end, 0);
                self.end -= self.start;
                self.start = 0;
            }
            grow_buffer(&mut self.buffer, size);
            // A valid incomplete frame always leaves space. Reset the deadline
            // on actual transport progress, as in the existing TCP frame reader.
            let count = timeout(idle, reader.read(&mut self.buffer[self.end..]))
                .await
                .context("peer heartbeat/data timed out")??;
            ensure!(count > 0, "tunnel transport ended before FIN");
            self.end += count;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[tokio::test]
    async fn full_source_queue_drops_without_blocking_another_source() {
        let config = Arc::new(Config::parse("mode='server'\nauth_key='0123456789abcdef0123456789abcdef'\nlisten='127.0.0.1:8080'\nudp_queue_capacity=2\n").unwrap());
        let socket = UdpSocket::bind("127.0.0.1:0").await.unwrap();
        let address = socket.local_addr().unwrap();
        let cancel = CancellationToken::new();
        let (opened, mut endpoints) = mpsc::unbounded_channel();
        let worker = tokio::spawn(listen(socket, config, cancel.clone(), move |endpoint| {
            opened.send(endpoint).unwrap();
            Some(std::future::pending::<Result<()>>())
        }));
        let first = UdpSocket::bind("127.0.0.1:0").await.unwrap();
        first.send_to(b"first", address).await.unwrap();
        let mut endpoint = timeout(Duration::from_secs(1), endpoints.recv())
            .await
            .unwrap()
            .unwrap();
        for _ in 0..20 {
            first.send_to(b"burst", address).await.unwrap();
        }
        tokio::time::sleep(Duration::from_millis(30)).await;
        let queue = endpoint.incoming.as_mut().unwrap();
        assert_eq!(queue.len(), 2);
        assert_eq!(queue.try_recv().unwrap().as_ref(), b"first");
        assert_eq!(queue.try_recv().unwrap().as_ref(), b"burst");
        assert!(queue.try_recv().is_err());
        let second = UdpSocket::bind("127.0.0.1:0").await.unwrap();
        second.send_to(&[], address).await.unwrap();
        let mut other = timeout(Duration::from_secs(1), endpoints.recv())
            .await
            .unwrap()
            .unwrap();
        assert_eq!(
            other.incoming.as_mut().unwrap().recv().await.unwrap().len(),
            0
        );
        cancel.cancel();
        worker.await.unwrap().unwrap();
    }
}
