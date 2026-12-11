//! HTTP/3 WebTransport: one QUIC session, independently flow-controlled streams,
//! and bounded, association-addressed datagrams. No raw-QUIC shortcut or 0-RTT.
use crate::{BoxTransport, config::Config, server::ServerConfig};
use anyhow::{Context, Result, bail, ensure};
use bytes::Bytes;
use futures_util::task::AtomicWaker;
use futures_util::{StreamExt, stream::FuturesUnordered};
use quinn::{AsyncUdpSocket, Runtime};
use std::{
    collections::HashMap,
    future::Future,
    io,
    net::{SocketAddr, UdpSocket},
    pin::Pin,
    sync::{
        Arc, Mutex, Weak,
        atomic::{AtomicU64, AtomicUsize, Ordering},
    },
    task::{Context as TaskContext, Poll},
    time::{Duration, Instant},
};
use tokio::{
    io::{AsyncRead, AsyncWrite, ReadBuf},
    sync::{Semaphore, mpsc},
    task::JoinSet,
    time::timeout,
};
use tokio_util::{
    sync::{CancellationToken, ReusableBoxFuture},
    task::TaskTracker,
};
use tracing::{debug, info, warn};
use wtransport::{Connection, Endpoint, VarInt, endpoint::ConnectOptions, quinn};

const CACHE: Duration = Duration::from_secs(60);
const DATAGRAM_HEADER: usize = 8;
const STREAM_WINDOW: u32 = 4 * 1024 * 1024;
const CONNECTION_WINDOW: u32 = 32 * 1024 * 1024;
const DATAGRAM_QUEUE_BYTES: usize = 1024 * 1024;
// Account for queue/Bytes ownership metadata as well as payloads (including empty).
const DATAGRAM_QUEUE_OVERHEAD: usize = 128;

const MIN_SEND_WINDOW: u64 = 512 * 1024;
const MIN_RATE_SAMPLE: Duration = Duration::from_millis(250);
// Bound each writer's turn before competing streams try the shared send window.
// QUIC's frame scheduler is fair only after writes have entered that window.
const WRITE_QUANTUM: usize = 16 * 1024;

/// Estimates queue headroom over at least two current RTTs. A single quiet
/// interval can mean waiting for ACKs, not an idle application: shrink only
/// after two complete low-rate samples, using the larger of their estimates.
struct AdaptiveSendWindow {
    window: u64,
    sampled_at: Instant,
    sent_bytes: u64,
    sample_rtt: Duration,
    lower_target: Option<u64>,
}
impl AdaptiveSendWindow {
    fn new(now: Instant, sent_bytes: u64) -> Self {
        Self {
            window: MIN_SEND_WINDOW,
            sampled_at: now,
            sent_bytes,
            sample_rtt: Duration::ZERO,
            lower_target: None,
        }
    }
    fn update(&mut self, now: Instant, sent_bytes: u64, rtt: Duration, cwnd: u64) -> Option<u64> {
        self.sample_rtt = self.sample_rtt.max(rtt);
        let elapsed = now.saturating_duration_since(self.sampled_at);
        let sample_length = MIN_RATE_SAMPLE.max(self.sample_rtt.saturating_mul(2));
        if elapsed < sample_length {
            return None;
        }

        // Use the current smoothed RTT rather than the lifetime minimum. A
        // longer route / ACK delay must not create a self-limiting fixed point
        // where a small window reduces measured rate and prevents its growth.
        // udp_tx includes protocol overhead and retransmissions, so this is a
        // bounded headroom estimate, not a goodput or delivery-rate statistic.
        let bytes = sent_bytes.saturating_sub(self.sent_bytes);
        let bdp = (u128::from(bytes)
            .saturating_mul(rtt.as_nanos())
            .saturating_mul(2)
            / elapsed.as_nanos())
        .min(u128::from(u64::MAX)) as u64;
        let desired = cwnd
            .saturating_mul(2)
            .min(bdp.saturating_add(MIN_SEND_WINDOW))
            .clamp(MIN_SEND_WINDOW, u64::from(CONNECTION_WINDOW));
        self.sampled_at = now;
        self.sent_bytes = sent_bytes;
        self.sample_rtt = rtt;

        let next = if desired > self.window.saturating_add(self.window / 4) {
            self.lower_target = None;
            desired
        } else if desired < self.window - self.window / 4 {
            let previous = self.lower_target.replace(desired)?;
            self.lower_target = None;
            previous.max(desired)
        } else {
            self.lower_target = None;
            return None;
        };
        self.window = next;
        Some(next)
    }
}

struct QueuedDatagram {
    payload: Bytes,
    _budget: tokio::sync::OwnedSemaphorePermit,
}
impl AsRef<[u8]> for QueuedDatagram {
    fn as_ref(&self) -> &[u8] {
        &self.payload
    }
}
fn queued_datagram(payload: &[u8], budget: &Arc<Semaphore>) -> Option<Bytes> {
    let permit = budget
        .clone()
        .try_acquire_many_owned((payload.len() + DATAGRAM_QUEUE_OVERHEAD) as u32)
        .ok()?;
    Some(Bytes::from_owner(QueuedDatagram {
        payload: Bytes::copy_from_slice(payload),
        _budget: permit,
    }))
}

fn transport(
    max_connections: usize,
    heartbeat: Duration,
    peer_timeout: Duration,
) -> Result<quinn::TransportConfig> {
    let mut transport = quinn::TransportConfig::default();
    // Includes the HTTP CONNECT and application control stream. Connection-wide
    // windows bound memory independently of the number of open streams.
    transport.max_concurrent_bidi_streams(quinn::VarInt::from_u32(
        (max_connections.min(100_000) + 2) as u32,
    ));
    transport.max_concurrent_uni_streams(quinn::VarInt::from_u32(8));
    transport.stream_receive_window(STREAM_WINDOW.into());
    transport.receive_window(CONNECTION_WINDOW.into());
    transport.send_window(MIN_SEND_WINDOW);
    transport.datagram_receive_buffer_size(Some(1024 * 1024));
    transport.datagram_send_buffer_size(1024 * 1024);
    transport.keep_alive_interval(Some(heartbeat));
    transport.max_idle_timeout(Some(peer_timeout.try_into()?));
    Ok(transport)
}

pub(crate) fn server_config(
    tls: &rustls::ServerConfig,
    config: &Config,
) -> Result<quinn::ServerConfig> {
    let mut tls = tls.clone();
    tls.alpn_protocols = vec![b"h3".to_vec()];
    tls.max_early_data_size = 0;
    let crypto = quinn::crypto::rustls::QuicServerConfig::try_from(tls)
        .context("WebTransport TLS configuration")?;
    let mut quic = quinn::ServerConfig::with_crypto(Arc::new(crypto));
    quic.max_incoming(config.max_http_connections.min(1024));
    quic.incoming_buffer_size(64 * 1024);
    quic.incoming_buffer_size_total(4 * 1024 * 1024);
    quic.transport_config(Arc::new(transport(
        config.max_connections,
        config.heartbeat(),
        config.peer_timeout(),
    )?));
    Ok(quic)
}

pub(crate) fn client_config(
    tls: &rustls::ClientConfig,
    config: &crate::client::ClientConfig,
) -> Result<quinn::ClientConfig> {
    let mut tls = tls.clone();
    tls.alpn_protocols = vec![b"h3".to_vec()];
    tls.enable_early_data = false;
    let crypto = quinn::crypto::rustls::QuicClientConfig::try_from(tls)
        .context("WebTransport TLS configuration")?;
    let mut quic = quinn::ClientConfig::new(Arc::new(crypto));
    quic.transport_config(Arc::new(transport(
        config.max_connections,
        config.heartbeat,
        config.peer_timeout,
    )?));
    Ok(quic)
}

/// Explicit ownership prevents cancelled handshakes from leaving QUIC drivers alive.
struct ClientEndpoint(Endpoint<wtransport::endpoint::endpoint_side::Client>);
// Quinn keeps connection and endpoint drivers alive while closing. The service
// socket may be cloned for a reload transaction, so simply dropping Endpoint
// allows an old driver to steal packets from its replacement. Closing this owner
// synchronously removes every reference to the real socket, including pollers.
#[derive(Debug)]
struct OwnedSocket {
    state: Mutex<SocketState>,
    address: SocketAddr,
    reader: AtomicWaker,
}
#[derive(Debug)]
struct SocketState {
    socket: Option<Arc<dyn AsyncUdpSocket>>,
    pollers: Vec<Weak<SocketPoller>>,
}
#[derive(Debug)]
struct SocketPoller {
    inner: Mutex<Option<Pin<Box<dyn quinn::UdpPoller>>>>,
    waker: AtomicWaker,
}
impl OwnedSocket {
    fn new(socket: UdpSocket) -> io::Result<Arc<Self>> {
        let address = socket.local_addr()?;
        let socket = quinn::TokioRuntime.wrap_udp_socket(socket)?;
        Ok(Arc::new(Self {
            state: Mutex::new(SocketState {
                socket: Some(socket),
                pollers: Vec::new(),
            }),
            address,
            reader: AtomicWaker::new(),
        }))
    }
    fn stop(&self) {
        let mut state = self.state.lock().unwrap();
        state.socket.take();
        for poller in state.pollers.drain(..).filter_map(|p| p.upgrade()) {
            poller.inner.lock().unwrap().take();
            poller.waker.wake();
        }
        self.reader.wake();
    }
}
fn socket_closed() -> io::Error {
    io::Error::new(io::ErrorKind::NotConnected, "WebTransport socket closed")
}
#[derive(Debug)]
struct SocketPollerHandle(Arc<SocketPoller>);
impl quinn::UdpPoller for SocketPollerHandle {
    fn poll_writable(self: Pin<&mut Self>, cx: &mut TaskContext<'_>) -> Poll<io::Result<()>> {
        self.0.waker.register(cx.waker());
        match self.0.inner.lock().unwrap().as_mut() {
            Some(inner) => inner.as_mut().poll_writable(cx),
            None => Poll::Ready(Err(socket_closed())),
        }
    }
}
impl AsyncUdpSocket for OwnedSocket {
    fn create_io_poller(self: Arc<Self>) -> Pin<Box<dyn quinn::UdpPoller>> {
        let mut state = self.state.lock().unwrap();
        let poller = Arc::new(SocketPoller {
            inner: Mutex::new(state.socket.as_ref().map(|s| s.clone().create_io_poller())),
            waker: AtomicWaker::new(),
        });
        state.pollers.retain(|p| p.strong_count() > 0);
        state.pollers.push(Arc::downgrade(&poller));
        Box::pin(SocketPollerHandle(poller))
    }
    fn try_send(&self, transmit: &quinn::udp::Transmit) -> io::Result<()> {
        self.state
            .lock()
            .unwrap()
            .socket
            .as_ref()
            .ok_or_else(socket_closed)?
            .try_send(transmit)
    }
    fn poll_recv(
        &self,
        cx: &mut TaskContext<'_>,
        bufs: &mut [io::IoSliceMut<'_>],
        meta: &mut [quinn::udp::RecvMeta],
    ) -> Poll<io::Result<usize>> {
        self.reader.register(cx.waker());
        match self.state.lock().unwrap().socket.as_ref() {
            Some(socket) => socket.poll_recv(cx, bufs, meta),
            None => Poll::Ready(Err(socket_closed())),
        }
    }
    fn local_addr(&self) -> io::Result<SocketAddr> {
        Ok(self.address)
    }
    fn max_transmit_segments(&self) -> usize {
        self.state
            .lock()
            .unwrap()
            .socket
            .as_ref()
            .map_or(1, |s| s.max_transmit_segments())
    }
    fn max_receive_segments(&self) -> usize {
        self.state
            .lock()
            .unwrap()
            .socket
            .as_ref()
            .map_or(1, |s| s.max_receive_segments())
    }
    fn may_fragment(&self) -> bool {
        self.state
            .lock()
            .unwrap()
            .socket
            .as_ref()
            .is_none_or(|s| s.may_fragment())
    }
}
#[derive(Debug, Default)]
struct OwnedRuntime {
    tasks: TaskTracker,
    cancel: CancellationToken,
}
impl Runtime for OwnedRuntime {
    fn new_timer(&self, at: Instant) -> Pin<Box<dyn quinn::AsyncTimer>> {
        quinn::TokioRuntime.new_timer(at)
    }
    fn wrap_udp_socket(&self, socket: UdpSocket) -> io::Result<Arc<dyn AsyncUdpSocket>> {
        quinn::TokioRuntime.wrap_udp_socket(socket)
    }
    fn spawn(&self, task: Pin<Box<dyn Future<Output = ()> + Send>>) {
        let cancel = self.cancel.clone();
        self.tasks.spawn(async move {
            tokio::select! { biased; _ = cancel.cancelled() => {}, _ = task => {} }
        });
    }
}
struct ServerEndpoint {
    endpoint: quinn::Endpoint,
    socket: Arc<OwnedSocket>,
    runtime: Arc<OwnedRuntime>,
}
impl ServerEndpoint {
    fn new(socket: UdpSocket, config: quinn::ServerConfig) -> io::Result<Self> {
        let socket = OwnedSocket::new(socket)?;
        let runtime = Arc::new(OwnedRuntime::default());
        let endpoint = quinn::Endpoint::new_with_abstract_socket(
            quinn::EndpointConfig::default(),
            Some(config),
            socket.clone(),
            runtime.clone(),
        )?;
        Ok(Self {
            endpoint,
            socket,
            runtime,
        })
    }
    async fn shutdown(&self) {
        self.endpoint.close(0u32.into(), b"server stopped");
        // Allow close notifications a bounded opportunity to reach peers; never
        // let QUIC's multi-second drain timer delay manual reload indefinitely.
        let _ = timeout(Duration::from_millis(100), self.endpoint.wait_idle()).await;
        self.socket.stop();
        self.runtime.cancel.cancel();
        self.runtime.tasks.close();
        self.runtime.tasks.wait().await;
    }
}
impl Drop for ServerEndpoint {
    fn drop(&mut self) {
        self.endpoint.close(0u32.into(), b"server endpoint closed");
        self.socket.stop();
        self.runtime.cancel.cancel();
    }
}
impl Drop for ClientEndpoint {
    fn drop(&mut self) {
        self.0.close(VarInt::from_u32(0), b"client endpoint closed");
    }
}

struct Session {
    connection: Connection,
    active_writers: AtomicUsize,
    routes: Arc<Mutex<HashMap<u64, mpsc::Sender<Bytes>>>>,
    receiver: tokio::task::JoinHandle<()>,
    _endpoint: Option<ClientEndpoint>,
    queue_capacity: usize,
}
impl Session {
    fn new(
        connection: Connection,
        endpoint: Option<ClientEndpoint>,
        queue_capacity: usize,
    ) -> Arc<Self> {
        let routes = Arc::new(Mutex::new(HashMap::<u64, mpsc::Sender<Bytes>>::new()));
        let dropped = Arc::new(AtomicU64::new(0));
        let budget = Arc::new(Semaphore::new(DATAGRAM_QUEUE_BYTES));
        let receiver = tokio::spawn({
            let connection = connection.clone();
            let routes = routes.clone();
            let dropped = dropped.clone();
            async move {
                let mut report = tokio::time::interval(Duration::from_secs(30));
                report.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
                let mut tune = tokio::time::interval(Duration::from_millis(50));
                tune.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
                let mut send_window = AdaptiveSendWindow::new(
                    Instant::now(),
                    connection.quic_connection().stats().udp_tx.bytes,
                );
                loop {
                    tokio::select! {
                        _ = tune.tick() => {
                            let stats = connection.quic_connection().stats();
                            if let Some(window) = send_window.update(
                                Instant::now(), stats.udp_tx.bytes, stats.path.rtt, stats.path.cwnd,
                            ) {
                                connection.quic_connection().set_send_window(window);
                            }
                        }
                        _ = report.tick() => {
                            let count = dropped.swap(0, Ordering::Relaxed);
                            if count > 0 { warn!(dropped = count, "WebTransport datagrams dropped: association unavailable or queue full"); }
                        }
                        datagram = connection.receive_datagram() => {
                            let Ok(datagram) = datagram else { break };
                            let data = datagram.payload();
                            if data.len() < DATAGRAM_HEADER || data.len() > DATAGRAM_HEADER + crate::wire::MAX_DATAGRAM { continue; }
                            let id = u64::from_be_bytes(data[..8].try_into().unwrap());
                            let routes = routes.lock().unwrap();
                            // Do not block a shared receiver behind a slow UDP association.
                            if let Some(sender) = routes.get(&id)
                                && let Ok(permit) = sender.try_reserve()
                                && let Some(payload) = queued_datagram(&data[DATAGRAM_HEADER..], &budget)
                            {
                                permit.send(payload);
                                continue;
                            }
                            dropped.fetch_add(1, Ordering::Relaxed);
                        }
                    }
                }
            }
        });
        Arc::new(Self {
            connection,
            active_writers: AtomicUsize::new(0),
            routes,
            receiver,
            _endpoint: endpoint,
            queue_capacity,
        })
    }
    fn stream(
        self: &Arc<Self>,
        streams: (wtransport::SendStream, wtransport::RecvStream),
    ) -> StreamIo {
        let id = quinn::VarInt::from(streams.0.quic_stream().id()).into_inner();
        let (sender, receiver) = mpsc::channel(self.queue_capacity);
        self.routes.lock().unwrap().insert(id, sender);
        StreamIo {
            stream: streams.into(),
            session: self.clone(),
            id,
            receiver: Some(receiver),
            finished: false,
            writing: false,
            write_budget: WRITE_QUANTUM,
            write_yield: ReusableBoxFuture::new(tokio::task::yield_now()),
        }
    }
    fn close(&self) {
        self.connection
            .close(VarInt::from_u32(0), b"tunnel session closed");
    }
}
impl Drop for Session {
    fn drop(&mut self) {
        self.close();
        self.receiver.abort();
    }
}

pub(crate) struct StreamIo {
    stream: wtransport::stream::BiStream,
    session: Arc<Session>,
    id: u64,
    receiver: Option<mpsc::Receiver<Bytes>>,
    finished: bool,
    writing: bool,
    write_budget: usize,
    write_yield: ReusableBoxFuture<'static, ()>,
}
impl StreamIo {
    fn stop_writing(&mut self) {
        if self.writing {
            self.session.active_writers.fetch_sub(1, Ordering::Relaxed);
            self.writing = false;
        }
    }
    fn datagrams(&mut self) -> Option<Datagrams> {
        self.receiver.take().map(|receiver| Datagrams {
            session: self.session.clone(),
            id: self.id,
            receiver,
        })
    }
}
impl Drop for StreamIo {
    fn drop(&mut self) {
        self.stop_writing();
        self.session.routes.lock().unwrap().remove(&self.id);
        // A cancelled relay must release flow-control/stream credits promptly.
        if !self.finished {
            let _ = self.stream.send_mut().reset(VarInt::from_u32(1));
        }
    }
}
impl AsyncRead for StreamIo {
    fn poll_read(
        mut self: Pin<&mut Self>,
        cx: &mut TaskContext<'_>,
        buf: &mut ReadBuf<'_>,
    ) -> Poll<io::Result<()>> {
        Pin::new(&mut self.stream).poll_read(cx, buf)
    }
}
impl AsyncWrite for StreamIo {
    fn poll_write(
        mut self: Pin<&mut Self>,
        cx: &mut TaskContext<'_>,
        buf: &[u8],
    ) -> Poll<io::Result<usize>> {
        if buf.is_empty() {
            let result = Pin::new(&mut self.stream).poll_write(cx, buf);
            if matches!(result, Poll::Ready(Err(_))) {
                self.stop_writing();
            }
            return result;
        }
        if !self.writing {
            self.session.active_writers.fetch_add(1, Ordering::Relaxed);
            self.writing = true;
        }
        if self.write_budget == 0 {
            if self.session.active_writers.load(Ordering::Relaxed) > 1 {
                std::task::ready!(self.write_yield.poll(cx));
            }
            // Reuse the allocation for every turn; yielding does not add a timer.
            self.write_yield.set(tokio::task::yield_now());
            self.write_budget = WRITE_QUANTUM;
        }
        let length = buf.len().min(self.write_budget);
        let result = Pin::new(&mut self.stream).poll_write(cx, &buf[..length]);
        if let Poll::Ready(Ok(written)) = &result {
            self.write_budget -= written;
        } else if matches!(result, Poll::Ready(Err(_))) {
            self.stop_writing();
        }
        result
    }
    fn poll_flush(mut self: Pin<&mut Self>, cx: &mut TaskContext<'_>) -> Poll<io::Result<()>> {
        let result = Pin::new(&mut self.stream).poll_flush(cx);
        if result.is_ready() {
            self.stop_writing();
        }
        result
    }
    fn poll_shutdown(mut self: Pin<&mut Self>, cx: &mut TaskContext<'_>) -> Poll<io::Result<()>> {
        self.stop_writing();
        let result = Pin::new(&mut self.stream).poll_shutdown(cx);
        if matches!(result, Poll::Ready(Ok(()))) {
            self.finished = true;
        }
        result
    }
}

/// Acquired only after route authentication. Small packets bypass reliable stream
/// retransmission; oversized packets remain framed on the association's stream.
pub(crate) struct Datagrams {
    session: Arc<Session>,
    id: u64,
    pub(crate) receiver: mpsc::Receiver<Bytes>,
}
impl Datagrams {
    pub(crate) fn send(&self, payload: &[u8]) -> Result<bool> {
        if self.session.connection.max_datagram_size().unwrap_or(0)
            < DATAGRAM_HEADER + payload.len()
        {
            return Ok(false);
        }
        let mut packet = Vec::with_capacity(DATAGRAM_HEADER + payload.len());
        packet.extend_from_slice(&self.id.to_be_bytes());
        packet.extend_from_slice(payload);
        match self.session.connection.send_datagram(packet) {
            Ok(()) => Ok(true),
            Err(wtransport::error::SendDatagramError::TooLarge) => Ok(false),
            Err(error) => Err(error.into()),
        }
    }
}
pub(crate) fn take_datagrams(io: &mut BoxTransport) -> Option<Datagrams> {
    if let Some(stream) = io.as_mut().as_any_mut().downcast_mut::<StreamIo>() {
        return stream.datagrams();
    }
    io.as_mut()
        .as_any_mut()
        .downcast_mut::<crate::client::TunnelIo>()
        .and_then(crate::client::TunnelIo::datagrams)
}

#[derive(Default)]
struct PoolState {
    session: Option<Arc<Session>>,
    retry_at: Option<Instant>,
    closed: bool,
    rejected: bool,
    generation: CancellationToken,
}
/// Only initial handshake is serialized. Opening established streams never holds a lock.
pub(crate) struct Pool {
    config: quinn::ClientConfig,
    state: Mutex<PoolState>,
    dial: tokio::sync::Mutex<()>,
    queue_capacity: usize,
}
impl Pool {
    pub(crate) fn new(config: quinn::ClientConfig, queue_capacity: usize) -> Self {
        Self {
            config,
            state: Mutex::new(PoolState::default()),
            dial: tokio::sync::Mutex::new(()),
            queue_capacity,
        }
    }
    pub(crate) fn reset(&self) {
        let mut state = self.state.lock().unwrap();
        state.rejected = false;
        state.generation.cancel();
        state.generation = CancellationToken::new();
        if let Some(session) = state.session.take() {
            session.close();
        }
    }
    pub(crate) fn close(&self) {
        let mut state = self.state.lock().unwrap();
        state.closed = true;
        state.generation.cancel();
        if let Some(session) = state.session.take() {
            session.close();
        }
    }
    fn cached(&self, required: bool) -> Result<Option<Arc<Session>>> {
        let state = self.state.lock().unwrap();
        ensure!(!state.closed, "WebTransport client is closed");
        if let Some(session) = &state.session
            && session
                .connection
                .quic_connection()
                .close_reason()
                .is_none()
        {
            return Ok(Some(session.clone()));
        }
        if !required && state.retry_at.is_some_and(|until| until > Instant::now()) {
            bail!("WebTransport capability probe is cooling down");
        }
        Ok(None)
    }
    pub(crate) async fn open(
        &self,
        url: &str,
        token: Option<&str>,
        budget: Duration,
        required: bool,
    ) -> Result<Option<BoxTransport>> {
        let generation = {
            let state = self.state.lock().unwrap();
            ensure!(!state.closed, "WebTransport client is closed");
            state.generation.clone()
        };
        let deadline = tokio::time::Instant::now() + budget;
        tokio::select! {
            biased;
            _ = generation.cancelled() => bail!("WebTransport session reset or client closed"),
            result = self.open_until(url, token, deadline, required, &generation) => result,
        }
    }
    async fn open_until(
        &self,
        url: &str,
        token: Option<&str>,
        deadline: tokio::time::Instant,
        required: bool,
        generation: &CancellationToken,
    ) -> Result<Option<BoxTransport>> {
        ensure!(
            !self.state.lock().unwrap().rejected,
            "WebTransport handshake rejected; check TLS, credentials and path"
        );
        let session = match self.cached(required) {
            Ok(Some(session)) => session,
            Err(_) if !required && !self.state.lock().unwrap().closed => return Ok(None),
            Err(error) => return Err(error),
            Ok(None) => {
                let _guard = match tokio::time::timeout_at(deadline, self.dial.lock()).await {
                    Ok(guard) => guard,
                    Err(_) if !required => return Ok(None),
                    Err(_) => bail!("WebTransport setup timed out waiting for session"),
                };
                ensure!(
                    !generation.is_cancelled(),
                    "WebTransport session reset or client closed"
                );
                ensure!(
                    !self.state.lock().unwrap().rejected,
                    "WebTransport handshake rejected; check TLS, credentials and path"
                );
                match self.cached(required) {
                    Ok(Some(session)) => session,
                    Err(_) if !required && !self.state.lock().unwrap().closed => return Ok(None),
                    Err(error) => return Err(error),
                    Ok(None) => {
                        let attempt = self.connect(url, token);
                        match tokio::time::timeout_at(deadline, attempt).await {
                            Ok(Ok(session)) => {
                                let mut state = self.state.lock().unwrap();
                                ensure!(
                                    !state.closed && !generation.is_cancelled(),
                                    "WebTransport session reset or client closed"
                                );
                                state.session = Some(session.clone());
                                state.retry_at = None;
                                info!(
                                    "using WebTransport HTTP/3; independent streams share one QUIC session"
                                );
                                session
                            }
                            Ok(Err(error)) if fatal_handshake(&error) => {
                                let mut state = self.state.lock().unwrap();
                                ensure!(
                                    !generation.is_cancelled(),
                                    "WebTransport session reset or client closed"
                                );
                                state.rejected = true;
                                return Err(error)
                                    .context("WebTransport rejected; fallback disabled");
                            }
                            result => {
                                {
                                    let mut state = self.state.lock().unwrap();
                                    ensure!(
                                        !generation.is_cancelled(),
                                        "WebTransport session reset or client closed"
                                    );
                                    state.retry_at = Some(Instant::now() + CACHE);
                                }
                                if required {
                                    return match result {
                                        Ok(Err(error)) => Err(error),
                                        _ => {
                                            Err(anyhow::anyhow!("WebTransport handshake timed out"))
                                        }
                                    };
                                }
                                // No application bytes have been sent. HTTPS fallback still
                                // validates the same certificate roots and mutual shared key.
                                info!("WebTransport unavailable; trying HTTP (retry in 60s)");
                                return Ok(None);
                            }
                        }
                    }
                }
            }
        };
        let stream = tokio::time::timeout_at(deadline, async {
            Ok::<_, anyhow::Error>(session.connection.open_bi().await?.await?)
        })
        .await
        .context("WebTransport stream setup timed out")??;
        Ok(Some(Box::new(session.stream(stream))))
    }
    async fn connect(&self, url: &str, token: Option<&str>) -> Result<Arc<Session>> {
        let parsed = url::Url::parse(url)?;
        let host = match parsed.host().context("WebTransport URL has no host")? {
            url::Host::Domain(name) => name.to_owned(),
            url::Host::Ipv4(ip) => ip.to_string(),
            url::Host::Ipv6(ip) => ip.to_string(),
        };
        let mut addresses: Vec<_> =
            tokio::net::lookup_host((host.as_str(), parsed.port().unwrap_or(443)))
                .await?
                .collect();
        addresses.dedup();
        ensure!(
            !addresses.is_empty(),
            "WebTransport hostname has no addresses"
        );
        // Try the other family second even if DNS returned many preferred-family
        // addresses first. All losing endpoints close when their future is dropped.
        if let Some(index) = addresses
            .iter()
            .position(|a| a.is_ipv4() != addresses[0].is_ipv4())
        {
            addresses.swap(1, index);
        }
        let mut attempts = FuturesUnordered::new();
        for (index, address) in addresses.into_iter().take(8).enumerate() {
            attempts.push(async move {
                if index > 0 {
                    tokio::time::sleep(Duration::from_millis(50 * index as u64)).await;
                }
                self.connect_address(url, token, address).await
            });
        }
        let mut last = None;
        while let Some(result) = attempts.next().await {
            match result {
                Ok(session) => return Ok(session),
                Err(error) if fatal_handshake(&error) => return Err(error),
                Err(error) => last = Some(error),
            }
        }
        Err(last.unwrap_or_else(|| anyhow::anyhow!("WebTransport connection failed")))
    }
    async fn connect_address(
        &self,
        url: &str,
        token: Option<&str>,
        address: SocketAddr,
    ) -> Result<Arc<Session>> {
        // --check and reload preparation never bind. Each attempt owns its
        // endpoint, so timeout/cancellation also closes HTTP/3 background drivers.
        let bind: SocketAddr = if address.is_ipv4() {
            "0.0.0.0:0"
        } else {
            "[::]:0"
        }
        .parse()
        .unwrap();
        let mut config = wtransport::ClientConfig::builder()
            .with_bind_address(bind)
            .build_with_quic_config(self.config.clone());
        config.set_dns_resolver(FixedAddress(address));
        let endpoint =
            ClientEndpoint(Endpoint::client(config).context("bind WebTransport client socket")?);
        let mut options = ConnectOptions::builder(url);
        if let Some(token) = token {
            options = options.add_header("authorization", format!("Bearer {token}"));
        }
        let connection = endpoint
            .0
            .connect(options.build())
            .await
            .context("WebTransport handshake failed")?;
        Ok(Session::new(
            connection,
            Some(endpoint),
            self.queue_capacity,
        ))
    }
}
impl Drop for Pool {
    fn drop(&mut self) {
        self.close();
    }
}

#[derive(Debug)]
struct FixedAddress(SocketAddr);
impl wtransport::config::DnsResolver for FixedAddress {
    fn resolve(&self, _: &str) -> Pin<Box<dyn wtransport::config::DnsLookupFuture>> {
        let address = self.0;
        Box::pin(async move { Ok(Some(address)) })
    }
}
fn fatal_handshake(error: &anyhow::Error) -> bool {
    use wtransport::error::{ConnectingError, ConnectionError};
    // This library does not expose an HTTP rejection status or TLS alert code.
    // Conservatively fail closed for rejections and protocol/TLS errors; only
    // unavailability/timeouts may fall back. Never parse untrusted error strings.
    matches!(
        error.downcast_ref::<ConnectingError>(),
        Some(
            ConnectingError::SessionRejected
                | ConnectingError::ConnectionError(
                    ConnectionError::QuicProto(_)
                        | ConnectionError::ConnectionClosed(_)
                        | ConnectionError::ApplicationClosed(_)
                        | ConnectionError::LocalH3Error(_)
                )
        )
    )
}

pub(crate) async fn serve(
    socket: UdpSocket,
    config: ServerConfig,
    shutdown: CancellationToken,
) -> Result<()> {
    let address = socket.local_addr()?;
    let quic = config
        .quic
        .clone()
        .context("missing WebTransport configuration")?;
    let endpoint = ServerEndpoint::new(socket, quic).context("start WebTransport endpoint")?;
    let authorization = crate::auth_header(config.token.as_deref())?;
    let connections = config
        .connection_permits
        .clone()
        .unwrap_or_else(|| Arc::new(Semaphore::new(config.max_connections)));
    let streams = config
        .tunnel_permits
        .clone()
        .unwrap_or_else(|| Arc::new(Semaphore::new(config.max_tunnels)));
    let mut tasks = JoinSet::new();
    info!(listen = %address, path = %config.path, "WebTransport UDP listener ready");
    loop {
        tokio::select! {
            biased;
            _ = shutdown.cancelled() => break,
            Some(result) = tasks.join_next(), if !tasks.is_empty() => {
                if let Err(error) = result { debug!(%error, "WebTransport session task ended"); }
            }
            incoming = endpoint.endpoint.accept() => {
                let incoming = incoming.context("WebTransport endpoint stopped unexpectedly")?;
                // Stateless Retry prevents spoofed addresses from allocating TLS state.
                if !incoming.remote_address_validated() { let _ = incoming.retry(); continue; }
                let Ok(permit) = connections.clone().try_acquire_owned() else { incoming.refuse(); continue; };
                let config = config.clone();
                let authorization = authorization.clone();
                let streams = streams.clone();
                tasks.spawn(async move {
                    let _permit = permit;
                    let operation = async {
                        let request = wtransport::endpoint::IncomingSessionFuture::with_quic_incoming(incoming).await?;
                        if request.path().split('?').next() != Some(config.path.as_str()) { request.not_found().await; return Ok(None); }
                        if authorization.as_ref().is_some_and(|expected| !request.headers().get("authorization").is_some_and(|actual| crate::server::token_matches(actual.as_bytes(), expected.as_bytes()))) { request.forbidden().await; return Ok(None); }
                        Ok::<_, anyhow::Error>(Some(request.accept().await?))
                    };
                    let session = match timeout(config.connect_timeout, operation).await {
                        Ok(Ok(Some(connection))) => Session::new(connection, None, config.udp_queue_capacity),
                        _ => return,
                    };
                    let mut workers = JoinSet::new();
                    loop {
                        tokio::select! {
                            biased;
                            _ = session.connection.closed() => break,
                            Some(_) = workers.join_next(), if !workers.is_empty() => {},
                            stream = session.connection.accept_bi() => {
                                let Ok(stream) = stream else { break };
                                let Ok(permit) = streams.clone().try_acquire_owned() else { let (mut send, recv) = stream; let _ = send.reset(VarInt::from_u32(1)); recv.stop(VarInt::from_u32(1)); continue; };
                                let io = session.stream(stream);
                                let application = config.application.clone().expect("WebTransport requires application");
                                workers.spawn(async move {
                                    let _permit = permit;
                                    if let Err(error) = application(Box::new(io)).await { debug!(error = %format!("{error:#}"), "WebTransport stream ended"); }
                                });
                            }
                        }
                    }
                    workers.abort_all();
                    while workers.join_next().await.is_some() {}
                });
            }
        }
    }
    endpoint.endpoint.close(0u32.into(), b"server stopped");
    tasks.abort_all();
    while tasks.join_next().await.is_some() {}
    endpoint.shutdown().await;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{
        Protocol, TransportMode, TunnelTransport,
        client::{Client, ClientConfig},
    };
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    const KEY: &str = "webtransport-test-key-0123456789abcdef";

    #[test]
    fn handshake_classification_uses_error_variants_not_remote_reason_text() {
        use wtransport::error::{ConnectingError, ConnectionError};

        let explicit = [
            ConnectingError::SessionRejected,
            ConnectingError::ConnectionError(
                quinn::ConnectionError::ApplicationClosed(quinn::ApplicationClose {
                    error_code: 0u32.into(),
                    reason: Bytes::from_static(b"timed out; please retry HTTP"),
                })
                .into(),
            ),
            ConnectingError::ConnectionError(
                quinn::ConnectionError::ConnectionClosed(quinn::ConnectionClose {
                    error_code: quinn::TransportErrorCode::NO_ERROR,
                    frame_type: None,
                    reason: Bytes::from_static(b"unavailable"),
                })
                .into(),
            ),
            ConnectingError::ConnectionError(quinn::ConnectionError::Reset.into()),
        ];
        for error in explicit {
            let error = anyhow::Error::new(error).context("outer handshake context");
            assert!(fatal_handshake(&error), "explicit rejection: {error:#}");
        }
        for error in [
            ConnectingError::ConnectionError(ConnectionError::TimedOut),
            ConnectingError::DnsLookup(io::Error::new(io::ErrorKind::TimedOut, "lookup failed")),
            ConnectingError::DnsNotFound,
        ] {
            let error = anyhow::Error::new(error).context("outer handshake context");
            assert!(!fatal_handshake(&error), "unavailable transport: {error:#}");
        }
    }

    struct Fixture {
        config: ClientConfig,
        tls: Arc<rustls::ClientConfig>,
        cancel: CancellationToken,
        task: tokio::task::JoinHandle<Result<()>>,
        accepted: mpsc::Receiver<BoxTransport>,
        connection_permits: Arc<Semaphore>,
        tunnel_permits: Arc<Semaphore>,
    }
    async fn fixture() -> Fixture {
        let generated = rcgen::generate_simple_self_signed(vec!["localhost".into()]).unwrap();
        let cert = generated.cert.pem();
        let key = generated.signing_key.serialize_pem();
        let socket = UdpSocket::bind("127.0.0.1:0").unwrap();
        socket.set_nonblocking(true).unwrap();
        let address = socket.local_addr().unwrap();
        let config = Config::parse(&format!(
            "mode: server\nlisten: '{address}'\nauth_key: '{KEY}'\n"
        ))
        .unwrap();
        let tls =
            crate::tls::server_config_from_pem(cert.as_bytes(), key.as_bytes(), Protocol::Auto)
                .unwrap();
        let mut server = ServerConfig::new("");
        server.quic = Some(server_config(&tls, &config).unwrap());
        server.token = Some(KEY.into());
        server.path = "/nested/tunnel".into();
        server.connect_timeout = Duration::from_secs(2);
        let connection_permits = Arc::new(Semaphore::new(16));
        let tunnel_permits = Arc::new(Semaphore::new(128));
        server.connection_permits = Some(connection_permits.clone());
        server.tunnel_permits = Some(tunnel_permits.clone());
        let (sender, receiver) = mpsc::channel(256);
        server.application = Some(Arc::new(move |io| {
            let sender = sender.clone();
            Box::pin(async move {
                sender
                    .send(io)
                    .await
                    .map_err(|_| anyhow::anyhow!("test receiver closed"))?;
                std::future::pending().await
            })
        }));
        let cancel = CancellationToken::new();
        let task = tokio::spawn(serve(socket, server, cancel.clone()));
        let mut client = ClientConfig::new(format!(
            "https://localhost:{}/nested/tunnel?test=1",
            address.port()
        ));
        client.transport = TransportMode::Stream;
        client.tunnel_transport = TunnelTransport::Webtransport;
        client.token = Some(KEY.into());
        client.connect_timeout = Duration::from_secs(3);
        let tls =
            crate::tls::client_config_from_pem(Some(cert.as_bytes()), Protocol::Auto).unwrap();
        Fixture {
            config: client,
            tls,
            cancel,
            task,
            accepted: receiver,
            connection_permits,
            tunnel_permits,
        }
    }
    fn stream(io: &mut BoxTransport) -> &mut StreamIo {
        io.as_mut().as_any_mut().downcast_mut().unwrap()
    }

    #[tokio::test(flavor = "current_thread")]
    async fn cancelled_yielded_write_preserves_bytes_and_half_close() {
        let Fixture {
            config,
            tls,
            cancel,
            task,
            mut accepted,
            ..
        } = fixture().await;
        let pool = Pool::new(client_config(&tls, &config).unwrap(), 8);
        timeout(Duration::from_secs(15), async {
            let mut io = pool
                .open(&config.server, Some(KEY), Duration::from_secs(5), true)
                .await
                .unwrap()
                .unwrap();
            let session = stream(&mut io).session.clone();
            let prefix: Vec<_> = (0..2 * WRITE_QUANTUM).map(|i| (i % 251) as u8).collect();
            let suffix: Vec<_> = (0..2 * WRITE_QUANTUM)
                .map(|i| (250 - i % 251) as u8)
                .collect();
            io.write_all(&prefix[..WRITE_QUANTUM]).await.unwrap();
            let mut peer = accepted.recv().await.unwrap();
            assert_eq!(stream(&mut io).write_budget, 0);
            assert_eq!(session.active_writers.load(Ordering::Relaxed), 1);
            // There is room in the send window: a lone writer must not yield
            // solely because its previous write exhausted the quantum.
            std::future::poll_fn(|cx| {
                let result = Pin::new(&mut io).poll_write(cx, &prefix[WRITE_QUANTUM..]);
                assert!(matches!(result, Poll::Ready(Ok(WRITE_QUANTUM))));
                Poll::Ready(())
            })
            .await;
            assert_eq!(stream(&mut io).write_budget, 0);

            let mut competitor = pool
                .open(&config.server, Some(KEY), Duration::from_secs(5), true)
                .await
                .unwrap()
                .unwrap();
            competitor.write_u8(99).await.unwrap();
            let mut competitor_peer = accepted.recv().await.unwrap();
            assert_eq!(competitor_peer.read_u8().await.unwrap(), 99);
            assert!(Arc::ptr_eq(&stream(&mut competitor).session, &session));
            assert_eq!(session.active_writers.load(Ordering::Relaxed), 2);

            // Poll exactly once, then drop only the pending write future. Its
            // buffer must remain wholly unconsumed when the caller retries.
            {
                let write = io.write(&suffix);
                tokio::pin!(write);
                std::future::poll_fn(|cx| {
                    assert!(write.as_mut().poll(cx).is_pending());
                    Poll::Ready(())
                })
                .await;
            }
            io.write_all(&suffix).await.unwrap();
            assert_eq!(stream(&mut io).write_budget, 0);

            // Empty writes and flushing must not spend or replenish the next
            // write turn; shutting down must also work with a pending yield.
            assert_eq!(io.write(&[]).await.unwrap(), 0);
            assert_eq!(session.active_writers.load(Ordering::Relaxed), 2);
            io.flush().await.unwrap();
            assert_eq!(session.active_writers.load(Ordering::Relaxed), 1);
            io.flush().await.unwrap();
            assert_eq!(session.active_writers.load(Ordering::Relaxed), 1);
            assert_eq!(stream(&mut io).write_budget, 0);
            {
                let write = io.write(b"cancelled bytes must not reach the peer");
                tokio::pin!(write);
                std::future::poll_fn(|cx| {
                    assert!(write.as_mut().poll(cx).is_pending());
                    Poll::Ready(())
                })
                .await;
            }
            assert_eq!(session.active_writers.load(Ordering::Relaxed), 2);
            io.shutdown().await.unwrap();
            assert!(stream(&mut io).finished);
            assert_eq!(session.active_writers.load(Ordering::Relaxed), 1);
            let mut received = Vec::new();
            peer.read_to_end(&mut received).await.unwrap();
            let mut expected = prefix;
            expected.extend_from_slice(&suffix);
            assert_eq!(received, expected);

            // A local FIN must leave the opposite stream direction usable.
            peer.write_all(b"reply after client FIN").await.unwrap();
            peer.shutdown().await.unwrap();
            let mut reply = Vec::new();
            io.read_to_end(&mut reply).await.unwrap();
            assert_eq!(reply, b"reply after client FIN");
            drop(io);
            assert_eq!(session.active_writers.load(Ordering::Relaxed), 1);
            // Dropping an unfinished competing stream also releases its slot.
            drop(competitor);
            assert_eq!(session.active_writers.load(Ordering::Relaxed), 0);
        })
        .await
        .expect("cancelled writes and half-close must complete");
        pool.close();
        cancel.cancel();
        task.await.unwrap().unwrap();
    }

    #[tokio::test(flavor = "current_thread")]
    async fn bulk_and_small_streams_progress_on_single_thread() {
        let Fixture {
            config,
            tls,
            cancel,
            task,
            mut accepted,
            ..
        } = fixture().await;
        let pool = Pool::new(client_config(&tls, &config).unwrap(), 8);
        timeout(Duration::from_secs(20), async {
            let mut bulk = pool
                .open(&config.server, Some(KEY), Duration::from_secs(5), true)
                .await
                .unwrap()
                .unwrap();
            bulk.write_u8(1).await.unwrap();
            bulk.flush().await.unwrap();
            let mut bulk_peer = accepted.recv().await.unwrap();
            assert_eq!(bulk_peer.read_u8().await.unwrap(), 1);
            let mut small = pool
                .open(&config.server, Some(KEY), Duration::from_secs(5), true)
                .await
                .unwrap()
                .unwrap();
            small.write_u8(2).await.unwrap();
            small.flush().await.unwrap();
            let mut small_peer = accepted.recv().await.unwrap();
            assert_eq!(small_peer.read_u8().await.unwrap(), 2);
            assert_eq!(
                stream(&mut bulk).session.connection.stable_id(),
                stream(&mut small).session.connection.stable_id()
            );
            let session = stream(&mut bulk).session.clone();
            assert_eq!(session.active_writers.load(Ordering::Relaxed), 0);

            let stop = CancellationToken::new();
            let writer_stop = stop.clone();
            let bulk_writer = tokio::spawn(async move {
                let payload = vec![0x5a; 4 * WRITE_QUANTUM];
                let mut written = 0usize;
                loop {
                    tokio::select! {
                        biased;
                        _ = writer_stop.cancelled() => break,
                        result = bulk.write(&payload) => {
                            let count = result.unwrap();
                            assert!(count > 0);
                            written += count;
                        }
                    }
                }
                bulk.shutdown().await.unwrap();
                let mut reply = Vec::new();
                bulk.read_to_end(&mut reply).await.unwrap();
                assert!(reply.is_empty());
                written
            });
            let (started, receiving) = tokio::sync::oneshot::channel();
            let bulk_reader = tokio::spawn(async move {
                let mut buffer = vec![0; 4 * WRITE_QUANTUM];
                let mut received = 0usize;
                let mut started = Some(started);
                loop {
                    let count = bulk_peer.read(&mut buffer).await.unwrap();
                    if count == 0 {
                        break;
                    }
                    assert!(buffer[..count].iter().all(|byte| *byte == 0x5a));
                    received += count;
                    if received >= 4 * WRITE_QUANTUM
                        && let Some(started) = started.take()
                    {
                        started.send(()).unwrap();
                    }
                }
                bulk_peer.shutdown().await.unwrap();
                received
            });
            // Bulk traffic remains active until all independent round trips
            // complete. Assert liveness, not a platform-dependent latency SLA.
            receiving.await.unwrap();
            let echo = async {
                for _ in 0..16 {
                    let mut message = [0; 69];
                    small_peer.read_exact(&mut message).await.unwrap();
                    small_peer.write_all(&message).await.unwrap();
                    small_peer.flush().await.unwrap();
                }
                small_peer.shutdown().await.unwrap();
            };
            let probes = async {
                for sequence in 0..16u8 {
                    let message = [sequence; 69];
                    small.write_all(&message).await.unwrap();
                    small.flush().await.unwrap();
                    let mut reply = [0; 69];
                    small.read_exact(&mut reply).await.unwrap();
                    assert_eq!(reply, message);
                }
                small.shutdown().await.unwrap();
                let mut tail = Vec::new();
                small.read_to_end(&mut tail).await.unwrap();
                assert!(tail.is_empty());
            };
            tokio::join!(echo, probes);
            stop.cancel();
            let written = bulk_writer.await.unwrap();
            let received = bulk_reader.await.unwrap();
            assert!(written >= 4 * WRITE_QUANTUM);
            assert_eq!(received, written);
            assert_eq!(session.active_writers.load(Ordering::Relaxed), 0);
        })
        .await
        .expect("bulk traffic must allow small streams to make progress");
        pool.close();
        cancel.cancel();
        task.await.unwrap().unwrap();
    }

    #[tokio::test]
    async fn pooled_independent_streams_native_datagrams_and_cancellation() {
        let Fixture {
            config,
            tls,
            cancel,
            task,
            mut accepted,
            ..
        } = fixture().await;
        let client = Client::new_with_tls(config, tls).unwrap();
        let mut first = client.connect().await.unwrap();
        assert_eq!(first.protocol, hyper::Version::HTTP_3);
        first.io.write_u8(42).await.unwrap();
        let mut peer = accepted.recv().await.unwrap();
        assert_eq!(peer.read_u8().await.unwrap(), 42);
        let id = stream(&mut peer).session.connection.stable_id();
        let mut one = first.io.datagrams().unwrap();
        let mut two = take_datagrams(&mut peer).unwrap();
        assert!(one.send(b"native datagram").unwrap());
        assert_eq!(
            timeout(Duration::from_secs(2), two.receiver.recv())
                .await
                .unwrap()
                .unwrap(),
            "native datagram"
        );
        assert!(two.send(b"").unwrap());
        assert!(
            timeout(Duration::from_secs(2), one.receiver.recv())
                .await
                .unwrap()
                .unwrap()
                .is_empty()
        );
        assert!(!one.send(&vec![7; 65507]).unwrap());
        assert!(
            stream(&mut peer)
                .session
                .connection
                .quic_connection()
                .stats()
                .frame_rx
                .datagram
                > 0
        );
        // A full queue is lossy rather than blocking unrelated streams.
        for _ in 0..128 {
            assert!(one.send(b"overload").unwrap());
        }
        let mut tunnels = Vec::new();
        let mut peers = Vec::new();
        for _ in 0..64 {
            let mut tunnel = client.connect().await.unwrap();
            tunnel.io.write_u8(23).await.unwrap();
            let mut peer = accepted.recv().await.unwrap();
            assert_eq!(peer.read_u8().await.unwrap(), 23);
            assert_eq!(stream(&mut peer).session.connection.stable_id(), id);
            tunnel.io.shutdown().await.unwrap();
            assert!(peer.read_u8().await.is_err());
            peer.write_u8(24).await.unwrap();
            assert_eq!(tunnel.io.read_u8().await.unwrap(), 24);
            tunnels.push(tunnel);
            peers.push(peer);
        }
        client.close();
        assert!(
            timeout(Duration::from_secs(1), first.io.read_u8())
                .await
                .unwrap()
                .is_err()
        );
        cancel.cancel();
        task.await.unwrap().unwrap();
    }

    #[tokio::test]
    async fn wrong_key_path_and_untrusted_cert_never_fall_back() {
        let Fixture {
            config: base,
            tls,
            cancel,
            task,
            mut accepted,
            ..
        } = fixture().await;
        for case in 0..3 {
            let mut config = base.clone();
            config.tunnel_transport = TunnelTransport::Auto;
            if case == 0 {
                config.token = Some("wrong-key".into());
            }
            if case == 1 {
                config.server = config.server.replace("/nested/tunnel", "/wrong");
            }
            let client = if case == 2 {
                Client::new(config).unwrap()
            } else {
                Client::new_with_tls(config, tls.clone()).unwrap()
            };
            for _ in 0..2 {
                let error = client
                    .connect()
                    .await
                    .err()
                    .expect("reject invalid connection");
                assert!(format!("{error:#}").contains("WebTransport"), "{error:#}");
            }
            client.close();
        }
        assert!(accepted.try_recv().is_err());
        cancel.cancel();
        task.await.unwrap().unwrap();
    }
    #[tokio::test]
    async fn pool_parallel_cold_start_uses_one_connection() {
        let Fixture {
            config,
            tls,
            cancel,
            task,
            mut accepted,
            connection_permits,
            ..
        } = fixture().await;
        let pool = Arc::new(Pool::new(client_config(&tls, &config).unwrap(), 8));
        let mut jobs = JoinSet::new();
        for value in 0..32u8 {
            let pool = pool.clone();
            let config = config.clone();
            jobs.spawn(async move {
                let mut io = pool
                    .open(
                        &config.server,
                        config.token.as_deref(),
                        Duration::from_secs(3),
                        true,
                    )
                    .await
                    .unwrap()
                    .unwrap();
                io.write_u8(value).await.unwrap();
                io
            });
        }
        let mut tunnels = Vec::new();
        while let Some(io) = jobs.join_next().await {
            tunnels.push(io.unwrap());
        }
        let mut stable_id = None;
        for _ in 0..32 {
            let mut io = timeout(Duration::from_secs(2), accepted.recv())
                .await
                .unwrap()
                .unwrap();
            io.read_u8().await.unwrap();
            let id = stream(&mut io).session.connection.stable_id();
            if let Some(expected) = stable_id {
                assert_eq!(id, expected);
            }
            stable_id = Some(id);
        }
        assert_eq!(connection_permits.available_permits(), 15);
        pool.close();
        cancel.cancel();
        task.await.unwrap().unwrap();
        assert_eq!(connection_permits.available_permits(), 16);
    }

    #[tokio::test]
    async fn pool_budget_includes_lock_wait_and_close_cancels_waiters() {
        let Fixture {
            config,
            tls,
            cancel,
            task,
            ..
        } = fixture().await;
        let pool = Arc::new(Pool::new(client_config(&tls, &config).unwrap(), 8));
        let guard = pool.dial.lock().await;
        let open = pool.open(
            &config.server,
            config.token.as_deref(),
            Duration::from_millis(30),
            true,
        );
        let result = timeout(Duration::from_millis(250), open)
            .await
            .expect("dial lock wait obeys caller budget");
        assert!(result.is_err());
        let open = pool.open(
            &config.server,
            config.token.as_deref(),
            Duration::from_millis(30),
            false,
        );
        assert!(
            timeout(Duration::from_millis(250), open)
                .await
                .unwrap()
                .unwrap()
                .is_none()
        );
        let pending = {
            let pool = pool.clone();
            let config = config.clone();
            tokio::spawn(async move {
                pool.open(
                    &config.server,
                    config.token.as_deref(),
                    Duration::from_secs(30),
                    true,
                )
                .await
            })
        };
        tokio::task::yield_now().await;
        pool.close();
        let result = timeout(Duration::from_millis(250), pending)
            .await
            .expect("close wakes lock waiters")
            .unwrap();
        assert!(result.is_err());
        drop(guard);
        assert!(pool.state.lock().unwrap().session.is_none());
        cancel.cancel();
        task.await.unwrap().unwrap();
    }

    #[tokio::test]
    async fn unavailable_probe_cache_expires_and_reset_cancels_inflight_dial() {
        let Fixture {
            config,
            tls,
            cancel,
            task,
            mut accepted,
            ..
        } = fixture().await;
        let pool = Arc::new(Pool::new(client_config(&tls, &config).unwrap(), 8));
        // Bound UDP socket deliberately consumes no packets: deterministic timeout,
        // with no external network or OS-dependent ICMP behavior.
        let blackhole = UdpSocket::bind("127.0.0.1:0").unwrap();
        let unavailable = format!(
            "https://localhost:{}/nested/tunnel",
            blackhole.local_addr().unwrap().port()
        );
        assert!(
            pool.open(&unavailable, Some(KEY), Duration::from_millis(40), false)
                .await
                .unwrap()
                .is_none()
        );
        let retry_at = pool.state.lock().unwrap().retry_at.unwrap();
        assert!(retry_at > Instant::now());
        // A valid peer still must not be probed while the negative result is cached.
        assert!(
            pool.open(&config.server, Some(KEY), Duration::from_secs(1), false)
                .await
                .unwrap()
                .is_none()
        );
        assert_eq!(pool.state.lock().unwrap().retry_at, Some(retry_at));
        assert!(accepted.try_recv().is_err());
        pool.state.lock().unwrap().retry_at = Some(Instant::now() - Duration::from_millis(1));
        let mut io = pool
            .open(&config.server, Some(KEY), Duration::from_secs(2), false)
            .await
            .unwrap()
            .unwrap();
        io.write_u8(7).await.unwrap();
        let mut peer = timeout(Duration::from_secs(2), accepted.recv())
            .await
            .unwrap()
            .unwrap();
        assert_eq!(peer.read_u8().await.unwrap(), 7);
        pool.reset();
        assert!(pool.state.lock().unwrap().session.is_none());
        let blackhole = UdpSocket::bind("127.0.0.1:0").unwrap();
        let unavailable = format!(
            "https://localhost:{}/nested/tunnel",
            blackhole.local_addr().unwrap().port()
        );
        let pending = {
            let pool = pool.clone();
            tokio::spawn(async move {
                pool.open(&unavailable, Some(KEY), Duration::from_secs(30), true)
                    .await
            })
        };
        // Receiving an initial QUIC packet proves the handshake is in flight.
        blackhole.set_nonblocking(true).unwrap();
        let blackhole = tokio::net::UdpSocket::from_std(blackhole).unwrap();
        let mut packet = [0u8; 2048];
        timeout(Duration::from_secs(2), blackhole.recv(&mut packet))
            .await
            .unwrap()
            .unwrap();
        tokio::task::yield_now().await;
        pool.reset();
        assert!(
            timeout(Duration::from_millis(250), pending)
                .await
                .unwrap()
                .unwrap()
                .is_err()
        );
        assert!(pool.state.lock().unwrap().session.is_none());
        pool.close();
        cancel.cancel();
        task.await.unwrap().unwrap();
    }

    #[tokio::test]
    async fn shared_session_and_stream_limits_release_capacity() {
        let Fixture {
            config,
            tls,
            cancel,
            task,
            mut accepted,
            connection_permits,
            tunnel_permits,
        } = fixture().await;
        let all_connections = connection_permits
            .acquire_many(connection_permits.available_permits() as u32)
            .await
            .unwrap();
        let denied = Client::new_with_tls(config.clone(), tls.clone()).unwrap();
        assert!(
            timeout(Duration::from_secs(4), denied.connect())
                .await
                .unwrap()
                .is_err()
        );
        denied.close();
        drop(all_connections);
        let client = Client::new_with_tls(config.clone(), tls.clone()).unwrap();
        let mut first = client.connect().await.unwrap();
        first.io.write_u8(11).await.unwrap();
        let mut peer = timeout(Duration::from_secs(2), accepted.recv())
            .await
            .unwrap()
            .unwrap();
        assert_eq!(peer.read_u8().await.unwrap(), 11);
        let remaining = tunnel_permits.available_permits();
        assert_eq!(remaining, 127);
        let all_streams = tunnel_permits.acquire_many(remaining as u32).await.unwrap();
        let mut blocked = client.connect().await.unwrap();
        let _ = blocked.io.write_u8(12).await;
        assert!(
            timeout(Duration::from_secs(2), blocked.io.read_u8())
                .await
                .unwrap()
                .is_err()
        );
        assert!(accepted.try_recv().is_err());
        drop(all_streams);
        let mut restored = client.connect().await.unwrap();
        restored.io.write_u8(13).await.unwrap();
        let mut peer = timeout(Duration::from_secs(2), accepted.recv())
            .await
            .unwrap()
            .unwrap();
        assert_eq!(peer.read_u8().await.unwrap(), 13);
        client.close();
        cancel.cancel();
        task.await.unwrap().unwrap();
        assert_eq!(connection_permits.available_permits(), 16);
        assert_eq!(tunnel_permits.available_permits(), 128);
    }

    #[test]
    fn queued_datagrams_hold_budget_until_last_clone_is_released() {
        let budget = Arc::new(Semaphore::new(2 * DATAGRAM_QUEUE_OVERHEAD + 4));
        let first = queued_datagram(b"test", &budget).unwrap();
        let clone = first.clone();
        assert_eq!(&first[..], b"test");
        assert_eq!(budget.available_permits(), DATAGRAM_QUEUE_OVERHEAD);
        drop(first);
        assert_eq!(budget.available_permits(), DATAGRAM_QUEUE_OVERHEAD);
        let empty = queued_datagram(b"", &budget).unwrap();
        assert_eq!(budget.available_permits(), 0);
        assert!(queued_datagram(b"", &budget).is_none());
        drop(clone);
        assert_eq!(budget.available_permits(), DATAGRAM_QUEUE_OVERHEAD + 4);
        drop(empty);
        assert_eq!(budget.available_permits(), 2 * DATAGRAM_QUEUE_OVERHEAD + 4);
    }
    #[test]
    fn adaptive_window_grows_for_current_high_rtt_and_ignores_short_gaps() {
        let start = Instant::now();
        let mut window = AdaptiveSendWindow::new(start, 0);
        let rtt = Duration::from_millis(200);
        let cwnd = 16 * 1024 * 1024;
        let bytes = 4 * 1024 * 1024;
        // A burst followed by several quiet ticks remains one full-RTT sample.
        for millis in [50, 100, 150, 200, 250, 300, 350] {
            assert_eq!(
                window.update(start + Duration::from_millis(millis), bytes, rtt, cwnd),
                None
            );
        }
        assert_eq!(
            window.update(start + Duration::from_millis(400), bytes, rtt, cwnd),
            Some(bytes + MIN_SEND_WINDOW)
        );
        let grown = window.window;
        // No shrink during the ACK wait, nor after just one complete quiet sample.
        for millis in [450, 500, 600, 750, 800] {
            assert_eq!(
                window.update(start + Duration::from_millis(millis), bytes, rtt, cwnd),
                None
            );
            assert_eq!(window.window, grown);
        }
        // Traffic resumes: the pending low-rate sample must not cause a shrink.
        assert_eq!(
            window.update(start + Duration::from_millis(1200), bytes * 2, rtt, cwnd),
            None
        );
        assert_eq!(window.window, grown);
        assert_eq!(window.lower_target, None);
    }

    #[test]
    fn adaptive_window_uses_longer_current_rtt_after_path_change() {
        let start = Instant::now();
        let mut window = AdaptiveSendWindow::new(start, 0);
        let cwnd = 16 * 1024 * 1024;
        let bytes = 2 * 1024 * 1024;
        let initial = window
            .update(
                start + Duration::from_millis(250),
                bytes,
                Duration::from_millis(20),
                cwnd,
            )
            .unwrap();
        // The observed path becomes slower. A historical 20ms minimum must not
        // cap the new 200ms path to less than a megabyte of in-flight data.
        assert_eq!(
            window.update(
                start + Duration::from_millis(500),
                bytes * 2,
                Duration::from_millis(200),
                cwnd
            ),
            None
        );
        let next = window
            .update(
                start + Duration::from_millis(650),
                bytes * 3,
                Duration::from_millis(200),
                cwnd,
            )
            .unwrap();
        assert!(next > initial * 4);
        assert_eq!(next, bytes * 2 + MIN_SEND_WINDOW);
    }

    #[test]
    fn adaptive_window_shrinks_only_after_sustained_low_rate_and_is_bounded() {
        let start = Instant::now();
        let mut window = AdaptiveSendWindow::new(start, 0);
        let rtt = Duration::from_millis(10);
        let bytes = 16 * 1024 * 1024;
        let grown = window
            .update(start + Duration::from_millis(250), bytes, rtt, u64::MAX)
            .unwrap();
        assert!(grown > MIN_SEND_WINDOW);
        assert_eq!(
            window.update(start + Duration::from_millis(500), bytes, rtt, u64::MAX),
            None
        );
        assert_eq!(
            window.update(start + Duration::from_millis(750), bytes, rtt, u64::MAX),
            Some(MIN_SEND_WINDOW)
        );
        assert_eq!(
            window.update(start + Duration::from_millis(1000), u64::MAX, rtt, u64::MAX),
            Some(u64::from(CONNECTION_WINDOW))
        );
        assert_eq!(
            window.update(start + Duration::from_millis(1250), u64::MAX, rtt, 1),
            None
        );
        assert_eq!(
            window.update(start + Duration::from_millis(1500), u64::MAX, rtt, 1),
            Some(MIN_SEND_WINDOW)
        );
    }
}
