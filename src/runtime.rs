//! Configuration-driven listeners, named target allowlists and reverse forwarding.
use crate::{
    BoxTransport, TransportMode,
    client::{Client, ClientConfig},
    config::{Config, Mode, Network, validate_auth_key},
    server::{self, ServerConfig},
    tls, udp, webtransport, wire,
};
use anyhow::{Context, Result, bail, ensure};
use ring::digest::{Context as Digest, SHA256};
use serde::{Deserialize, Serialize};
use std::{
    collections::{HashMap, HashSet},
    future::Future,
    io::Read,
    net::SocketAddr,
    path::{Path, PathBuf},
    sync::{Arc, Mutex},
    time::Duration,
};
use tokio::{
    io::{AsyncRead, AsyncWrite},
    net::{TcpListener, TcpStream, UdpSocket},
    sync::{Semaphore, mpsc, oneshot, watch},
    task::JoinSet,
    time::{Instant, MissedTickBehavior, interval, sleep, timeout},
};
use tokio_util::{sync::CancellationToken, task::TaskTracker};
use tracing::{Instrument, debug, info, warn};

#[derive(Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case", deny_unknown_fields)]
enum Request {
    Control {
        targets: Vec<String>,
        forwards: Vec<String>,
        udp_targets: Vec<String>,
        udp_forwards: Vec<String>,
        socks5: bool,
        heartbeat_secs: u64,
        peer_timeout_secs: u64,
    },
    Forward {
        session: String,
        route: String,
    },
    ForwardUdp {
        session: String,
        route: String,
    },
    Socks5 {
        session: String,
        address: String,
    },
    Reverse {
        session: String,
        id: String,
    },
}
#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Reply {
    ok: bool,
    session: Option<String>,
    error: Option<String>,
}
impl Reply {
    fn ok(session: Option<String>) -> Self {
        Self {
            ok: true,
            session,
            error: None,
        }
    }
    fn error(message: &str) -> Self {
        Self {
            ok: false,
            session: None,
            error: Some(message.into()),
        }
    }
    fn check(self) -> Result<Option<String>> {
        ensure!(
            self.ok,
            "peer rejected setup: {}",
            self.error.as_deref().unwrap_or("unspecified")
        );
        Ok(self.session)
    }
}
#[derive(Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case", deny_unknown_fields)]
enum Event {
    Open { id: String, route: String },
    OpenUdp { id: String, route: String },
    OpenSocks5 { id: String, address: String },
    Rejected { id: String },
}
fn reject_reverse(sender: &mpsc::Sender<Event>, id: String) -> Result<()> {
    // A saturated queue must not disconnect established sessions. The server's
    // setup deadline and PendingGuard clean up requests without a rejection.
    match sender.try_send(Event::Rejected { id }) {
        Ok(()) | Err(mpsc::error::TrySendError::Full(_)) => Ok(()),
        Err(mpsc::error::TrySendError::Closed(_)) => bail!("control connection closed"),
    }
}
#[derive(Clone)]
struct Session {
    id: String,
    cancel: CancellationToken,
    sender: mpsc::Sender<Event>,
}
enum LocalEndpoint {
    Tcp(TcpStream),
    Udp(udp::Endpoint),
}
enum ReverseTarget {
    Tcp(String),
    Udp(String),
    Socks5(String),
}
struct Pending {
    session: String,
    sender: oneshot::Sender<(BoxTransport, oneshot::Sender<()>)>,
}
struct ServerState {
    config: Arc<Config>,
    current: Mutex<Option<Session>>,
    pending: Mutex<HashMap<String, Pending>>,
    permits: Arc<Semaphore>,
}
struct Registration {
    state: Arc<ServerState>,
    id: String,
}
impl Drop for Registration {
    fn drop(&mut self) {
        let mut current = self.state.current.lock().unwrap();
        if current.as_ref().is_some_and(|s| s.id == self.id) {
            if let Some(session) = current.take() {
                session.cancel.cancel();
            }
            self.state
                .pending
                .lock()
                .unwrap()
                .retain(|_, pending| pending.session != self.id);
            info!("client control connection closed; waiting for reconnect");
        }
    }
}
struct PendingGuard {
    state: Arc<ServerState>,
    id: String,
}
impl Drop for PendingGuard {
    fn drop(&mut self) {
        self.state.pending.lock().unwrap().remove(&self.id);
    }
}

fn spawn_task(
    tasks: &TaskTracker,
    cancel: CancellationToken,
    future: impl Future<Output = Result<()>> + Send + 'static,
) {
    tasks.spawn(async move {
        tokio::select! {
            biased;
            _ = cancel.cancelled() => {},
            result = future => if let Err(error) = result { debug!(error = %format!("{error:#}"), "tunnel ended"); }
        }
    }.in_current_span());
}
/// Owns a spare descriptor for each listening socket. A reload clones descriptors
/// before stopping workers, so binding/TLS failures cannot take down old routes.
#[derive(Clone, Default)]
pub(crate) struct SocketPool {
    tcp: HashMap<SocketAddr, Arc<std::net::TcpListener>>,
    udp: HashMap<SocketAddr, Arc<std::net::UdpSocket>>,
}
impl SocketPool {
    async fn tcp(&mut self, address: SocketAddr) -> Result<TcpListener> {
        if let std::collections::hash_map::Entry::Vacant(entry) = self.tcp.entry(address) {
            let socket = TcpListener::bind(address)
                .await
                .with_context(|| format!("bind TCP listener {address}"))?;
            entry.insert(Arc::new(socket.into_std()?));
        }
        TcpListener::from_std(self.tcp[&address].try_clone()?).context("prepare TCP listener")
    }
    async fn udp(&mut self, address: SocketAddr) -> Result<UdpSocket> {
        if let std::collections::hash_map::Entry::Vacant(entry) = self.udp.entry(address) {
            let socket = UdpSocket::bind(address)
                .await
                .with_context(|| format!("bind UDP listener {address}"))?;
            entry.insert(Arc::new(socket.into_std()?));
        }
        UdpSocket::from_std(self.udp[&address].try_clone()?).context("prepare UDP listener")
    }
    pub(crate) fn retain<'a>(&mut self, configs: impl Iterator<Item = &'a Config>) {
        let mut tcp = HashSet::new();
        let mut udp = HashSet::new();
        for config in configs {
            if let Some(address) = config.listen {
                if config.uses_http() {
                    tcp.insert(address);
                }
                if config.uses_webtransport() {
                    udp.insert(address);
                }
            }
            for listener in &config.listeners {
                match listener.protocol {
                    Network::Tcp => {
                        tcp.insert(listener.listen);
                    }
                    Network::Udp => {
                        udp.insert(listener.listen);
                    }
                }
            }
            if let Some(address) = config.socks5.as_ref().and_then(|socks5| socks5.listen) {
                tcp.insert(address);
            }
        }
        self.tcp.retain(|address, _| tcp.contains(address));
        self.udp.retain(|address, _| udp.contains(address));
    }
}

#[derive(Clone)]
pub(crate) enum TransportTemplate {
    Server(Box<ServerConfig>),
    Client(Client),
}

/// Cache only one candidate load: instances sharing a path use identical bytes.
/// A fresh cache on the next command follows symlink-based secret rotations.
#[derive(Default)]
pub(crate) struct ResourceCache {
    pem: HashMap<PathBuf, Arc<[u8]>>,
    auth: HashMap<PathBuf, Arc<[u8]>>,
}
impl ResourceCache {
    fn pem(&mut self, path: &Option<PathBuf>, field: &str) -> Result<Option<Arc<[u8]>>> {
        let Some(path) = path else {
            return Ok(None);
        };
        if !self.pem.contains_key(path) {
            let bytes = tls::read_pem_file(path).with_context(|| field.to_owned())?;
            self.pem.insert(path.clone(), bytes.into());
        }
        Ok(Some(self.pem[path].clone()))
    }
    pub(crate) fn read(&mut self, config: &Config) -> Result<ResourceSnapshot> {
        let auth = match &config.auth_key_file {
            Some(path) => {
                if !self.auth.contains_key(path) {
                    self.auth.insert(path.clone(), read_auth_file(path)?.into());
                }
                Some(self.auth[path].clone())
            }
            None => None,
        };
        Ok(ResourceSnapshot {
            cert: self.pem(&config.tls_cert, "tls.cert")?,
            key: self.pem(&config.tls_key, "tls.key")?,
            ca: self.pem(&config.ca_cert, "tls.ca_cert")?,
            auth,
        })
    }
}

fn read_auth_file(path: &Path) -> Result<Vec<u8>> {
    let file = std::fs::File::open(path).context("auth_key_file: cannot open key file")?;
    let mut bytes = Vec::new();
    file.take(1027)
        .read_to_end(&mut bytes)
        .context("auth_key_file: cannot read key file")?;
    ensure!(
        bytes.len() <= 1026,
        "auth_key_file: file exceeds 1026 bytes"
    );
    auth_from_bytes(&bytes)?;
    Ok(bytes)
}

fn auth_from_bytes(bytes: &[u8]) -> Result<&str> {
    let bytes = bytes
        .strip_suffix(b"\r\n")
        .or_else(|| bytes.strip_suffix(b"\n"))
        .unwrap_or(bytes);
    ensure!(
        !bytes.contains(&b'\r') && !bytes.contains(&b'\n'),
        "auth_key_file: key must be a single line"
    );
    let key = std::str::from_utf8(bytes)
        .map_err(|_| anyhow::anyhow!("auth_key_file: key must be UTF-8"))?;
    validate_auth_key(key).context("auth_key_file")?;
    Ok(key)
}

/// Exact bytes used for reload comparison, TLS construction and authentication.
/// Never derive Debug: snapshots contain shared keys and private TLS keys.
pub(crate) struct ResourceSnapshot {
    cert: Option<Arc<[u8]>>,
    key: Option<Arc<[u8]>>,
    ca: Option<Arc<[u8]>>,
    auth: Option<Arc<[u8]>>,
}
impl ResourceSnapshot {
    #[cfg(test)]
    pub(crate) fn read(config: &Config) -> Result<Self> {
        ResourceCache::default().read(config)
    }
    pub(crate) fn resolve_auth(&self, config: &mut Config) -> Result<()> {
        if config.auth_key_file.is_some() {
            let bytes = self
                .auth
                .as_deref()
                .context("auth_key_file: missing resource snapshot")?;
            config.auth_key = auth_from_bytes(bytes)?.to_owned();
        }
        validate_auth_key(&config.auth_key)
    }
    pub(crate) fn fingerprint(&self) -> [u8; 32] {
        let mut hash = Digest::new(&SHA256);
        for bytes in [&self.cert, &self.key, &self.ca, &self.auth] {
            if let Some(bytes) = bytes {
                hash.update(&(bytes.len() as u64).to_be_bytes());
                hash.update(bytes);
            } else {
                hash.update(&0u64.to_be_bytes());
            }
        }
        hash.finish().as_ref().try_into().unwrap()
    }
}

enum PreparedRole {
    Server(
        Option<TcpListener>,
        Option<std::net::UdpSocket>,
        Box<ServerConfig>,
    ),
    Client(Client),
}
/// All fallible local startup work completes here, before a reload commits.
pub(crate) struct Prepared {
    config: Arc<Config>,
    role: PreparedRole,
    tcp: Vec<(TcpListener, String)>,
    udp: Vec<(UdpSocket, String)>,
    socks5: Option<TcpListener>,
}
impl Prepared {
    pub(crate) async fn new(config: Config, sockets: &mut SocketPool) -> Result<Self> {
        Self::prepare(config, None, sockets).await
    }
    pub(crate) async fn from_resource_snapshot(
        config: Config,
        snapshot: ResourceSnapshot,
        sockets: &mut SocketPool,
    ) -> Result<Self> {
        Self::prepare(config, Some(snapshot), sockets).await
    }
    async fn prepare(
        config: Config,
        snapshot: Option<ResourceSnapshot>,
        sockets: &mut SocketPool,
    ) -> Result<Self> {
        config.validate()?;
        // Library callers also get the same duplicate-listen protection as the CLI.
        let mut addresses = HashSet::new();
        if let Some(address) = config.listen {
            if config.uses_http() {
                addresses.insert((Network::Tcp, address));
            }
            if config.uses_webtransport() {
                addresses.insert((Network::Udp, address));
            }
        }
        for listener in &config.listeners {
            ensure!(
                addresses.insert((listener.protocol, listener.listen)),
                "duplicate instance listener address"
            );
        }
        if let Some(address) = config.socks5.as_ref().and_then(|socks5| socks5.listen) {
            ensure!(
                addresses.insert((Network::Tcp, address)),
                "duplicate instance listener address"
            );
        }
        let (config, template) = tokio::task::spawn_blocking(move || -> Result<_> {
            let mut config = config;
            let snapshot = match snapshot {
                Some(snapshot) => snapshot,
                None => ResourceCache::default().read(&config)?,
            };
            snapshot.resolve_auth(&mut config)?;
            let template = transport_template(&config, &snapshot)?;
            Ok((config, template))
        })
        .await
        .context("prepare instance transport")??;
        Self::from_template(config, template, sockets).await
    }
    pub(crate) async fn from_template(
        config: Config,
        template: TransportTemplate,
        sockets: &mut SocketPool,
    ) -> Result<Self> {
        let config = Arc::new(config);
        let role = match template {
            TransportTemplate::Server(http) => {
                let tcp = if config.uses_http() {
                    Some(sockets.tcp(config.listen.unwrap()).await?)
                } else {
                    None
                };
                let quic = if config.uses_webtransport() {
                    Some(sockets.udp(config.listen.unwrap()).await?.into_std()?)
                } else {
                    None
                };
                PreparedRole::Server(tcp, quic, http)
            }
            TransportTemplate::Client(client) => PreparedRole::Client(client.fresh()),
        };
        let mut tcp = Vec::new();
        let mut udp = Vec::new();
        for listener in &config.listeners {
            match listener.protocol {
                Network::Tcp => {
                    tcp.push((sockets.tcp(listener.listen).await?, listener.route.clone()))
                }
                Network::Udp => {
                    udp.push((sockets.udp(listener.listen).await?, listener.route.clone()))
                }
            }
        }
        let socks5 = match config.socks5.as_ref().and_then(|socks5| socks5.listen) {
            Some(address) => Some(sockets.tcp(address).await?),
            None => None,
        };
        Ok(Self {
            config,
            role,
            tcp,
            udp,
            socks5,
        })
    }
    pub(crate) fn template(&self) -> TransportTemplate {
        match &self.role {
            PreparedRole::Server(_, _, http) => TransportTemplate::Server(http.clone()),
            PreparedRole::Client(client) => TransportTemplate::Client(client.fresh()),
        }
    }
    pub(crate) async fn run(self, shutdown: CancellationToken) -> Result<()> {
        let shutdown = shutdown.child_token();
        let _guard = shutdown.clone().drop_guard();
        for listener in &self.config.listeners {
            match listener.protocol {
                Network::Tcp => {
                    info!(listen = %listener.listen, route = %listener.route, "TCP listener ready")
                }
                Network::Udp => {
                    info!(listen = %listener.listen, route = %listener.route, "UDP listener ready")
                }
            }
        }
        match self.role {
            PreparedRole::Server(listener, quic, http) => {
                run_server(
                    self.config,
                    shutdown,
                    listener,
                    quic,
                    *http,
                    self.tcp,
                    self.udp,
                    self.socks5,
                )
                .await
            }
            PreparedRole::Client(client) => {
                run_client(
                    self.config,
                    shutdown,
                    client,
                    self.tcp,
                    self.udp,
                    self.socks5,
                )
                .await
            }
        }
    }
}
async fn target(config: &Config, route: &str) -> Result<TcpStream> {
    let target = config
        .targets
        .iter()
        .find(|target| target.name == route && target.protocol == Network::Tcp)
        .context("route is not in the configured target allowlist")?;
    let stream = timeout(
        config.connect_timeout(),
        crate::connect::tcp(&target.address),
    )
    .await
    .context("target connection timed out")?
    .context("target connection failed")?;
    stream.set_nodelay(true)?;
    Ok(stream)
}

fn socks5_allowed(config: &Config, address: &str) -> bool {
    config.socks5.as_ref().is_some_and(|socks5| {
        socks5
            .allow
            .iter()
            .any(|allowed| allowed == "*" || allowed.eq_ignore_ascii_case(address))
    })
}

async fn socks5_target(config: &Config, address: &str) -> Result<TcpStream> {
    ensure!(
        socks5_allowed(config, address),
        "SOCKS5 destination is not in the configured allowlist"
    );
    let stream = timeout(config.connect_timeout(), crate::connect::tcp(address))
        .await
        .context("SOCKS5 target connection timed out")?
        .context("SOCKS5 target connection failed")?;
    stream.set_nodelay(true)?;
    Ok(stream)
}
fn session(state: &ServerState, id: &str) -> Result<Session> {
    state
        .current
        .lock()
        .unwrap()
        .as_ref()
        .filter(|s| s.id == id && !s.cancel.is_cancelled())
        .cloned()
        .context("no matching authenticated control session")
}

pub async fn run(config: Config, shutdown: CancellationToken) -> Result<()> {
    let mut sockets = SocketPool::default();
    let prepared = Prepared::new(config, &mut sockets).await?;
    drop(sockets);
    prepared.run(shutdown).await
}
async fn drain(
    mut workers: JoinSet<Result<()>>,
    tasks: TaskTracker,
    shutdown: CancellationToken,
) -> Result<()> {
    let result = tokio::select! {
        // A requested shutdown can also finish a worker before we are polled.
        // Give cancellation priority so a normal SIGTERM does not report failure.
        biased;
        _ = shutdown.cancelled() => Ok(()),
        result = workers.join_next() => match result {
            Some(Ok(Err(error))) => Err(error),
            Some(Err(error)) => Err(error.into()),
            _ => Err(anyhow::anyhow!("listener worker stopped unexpectedly")),
        }
    };
    shutdown.cancel();
    while workers.join_next().await.is_some() {}
    tasks.close();
    tasks.wait().await;
    result
}
pub(crate) fn transport_template(
    config: &Config,
    snapshot: &ResourceSnapshot,
) -> Result<TransportTemplate> {
    config.validate()?;
    validate_auth_key(&config.auth_key)?;
    match config.mode {
        Mode::Server => Ok(TransportTemplate::Server(Box::new(server_transport(
            config, snapshot,
        )?))),
        Mode::Client => Ok(TransportTemplate::Client(client_transport(
            config, snapshot,
        )?)),
    }
}

fn server_transport(config: &Config, snapshot: &ResourceSnapshot) -> Result<ServerConfig> {
    let mut http = ServerConfig::new("");
    http.path = config.path.clone();
    http.protocol = config.tunnel_protocol.http_protocol();
    http.tunnel_transport = config.tunnel_protocol.transport();
    http.token = Some(wire::gate_key(&config.auth_key));
    http.connect_timeout = config.connect_timeout();
    http.tuning = config.tuning.clone();
    http.max_tunnels = config.max_connections + 1;
    http.udp_queue_capacity = config.udp_queue_capacity;
    http.max_connections = config.max_http_connections;
    if config.tls_cert.is_some() {
        http.tls = Some(tls::server_config_from_pem(
            snapshot
                .cert
                .as_deref()
                .context("missing TLS certificate snapshot")?,
            snapshot
                .key
                .as_deref()
                .context("missing TLS private key snapshot")?,
            config.tunnel_protocol.http_protocol(),
        )?);
    }
    if config.uses_webtransport() {
        http.quic = Some(webtransport::server_config(
            http.tls.as_ref().context("WebTransport requires TLS")?,
            config,
        )?);
    }
    Ok(http)
}
#[allow(clippy::too_many_arguments)]
async fn run_server(
    config: Arc<Config>,
    shutdown: CancellationToken,
    listener: Option<TcpListener>,
    quic: Option<std::net::UdpSocket>,
    mut http: ServerConfig,
    bound: Vec<(TcpListener, String)>,
    udp_bound: Vec<(UdpSocket, String)>,
    socks5_listener: Option<TcpListener>,
) -> Result<()> {
    let tasks = TaskTracker::new();
    let state = Arc::new(ServerState {
        permits: Arc::new(Semaphore::new(config.max_connections)),
        config,
        current: Mutex::new(None),
        pending: Mutex::new(HashMap::new()),
    });
    let application_state = state.clone();
    http.application = Some(Arc::new(move |io| {
        Box::pin(handle_server(io, application_state.clone()))
    }));
    // Both listeners belong to one instance: switching transports must not
    // multiply its physical connection or unauthenticated stream allowance.
    http.connection_permits = Some(Arc::new(Semaphore::new(http.max_connections)));
    http.tunnel_permits = Some(Arc::new(Semaphore::new(http.max_tunnels)));
    let mut workers = JoinSet::new();
    if let Some(socket) = quic {
        workers
            .spawn(webtransport::serve(socket, http.clone(), shutdown.clone()).in_current_span());
    }
    if let Some(listener) = listener {
        workers.spawn(server::serve(listener, http, shutdown.clone()).in_current_span());
    }
    for (listener, route) in bound {
        let state = state.clone();
        let cancel = shutdown.clone();
        let tasks = tasks.clone();
        workers.spawn(async move {
            loop {
                let (tcp, _) = tokio::select! {
                    _ = cancel.cancelled() => return Ok(()),
                    result = listener.accept() => result?,
                };
                tcp.set_nodelay(true)?;
                let Some(session) = state.current.lock().unwrap().clone() else { continue; };
                let Ok(permit) = state.permits.clone().try_acquire_owned() else { continue; };
                let state = state.clone();
                let route = route.clone();
                spawn_task(&tasks, cancel.clone(), async move {
                    let _permit = permit;
                    tokio::select! {
                        _ = session.cancel.cancelled() => Ok(()),
                        result = async {
                            let id = wire::random_id()?;
                            let (sender, receiver) = oneshot::channel();
                            state.pending.lock().unwrap().insert(id.clone(), Pending { session: session.id.clone(), sender });
                            let _guard = PendingGuard { state: state.clone(), id: id.clone() };
                            let (io, finished) = wire::deadline(state.config.connect_timeout(), async {
                                session.sender.send(Event::Open { id, route }).await.context("control connection closed")?;
                                receiver.await.context("reverse connection refused or interrupted")
                            }).await?;
                            let result = wire::relay(io, tcp, &state.config).await;
                            let _ = finished.send(());
                            result
                        } => result,
                    }
                });
            }
        }.in_current_span());
    }
    if let Some(listener) = socks5_listener {
        let state = state.clone();
        let cancel = shutdown.clone();
        let tasks = tasks.clone();
        workers.spawn(async move {
            loop {
                let (mut tcp, _) = tokio::select! {
                    _ = cancel.cancelled() => return Ok(()),
                    result = listener.accept() => result?,
                };
                tcp.set_nodelay(true)?;
                let Ok(address) = crate::socks5::negotiate(&mut tcp).await else {
                    continue;
                };
                let Some(session) = state.current.lock().unwrap().clone() else {
                    let _ = crate::socks5::reply(&mut tcp, 0x01).await;
                    continue;
                };
                let Ok(permit) = state.permits.clone().try_acquire_owned() else {
                    let _ = crate::socks5::reply(&mut tcp, 0x01).await;
                    continue;
                };
                let state = state.clone();
                spawn_task(&tasks, cancel.clone(), async move {
                    let _permit = permit;
                    tokio::select! {
                        _ = session.cancel.cancelled() => Ok(()),
                        result = async {
                            let id = wire::random_id()?;
                            let (sender, receiver) = oneshot::channel();
                            state.pending.lock().unwrap().insert(id.clone(), Pending { session: session.id.clone(), sender });
                            let _guard = PendingGuard { state: state.clone(), id: id.clone() };
                            let setup = wire::deadline(state.config.connect_timeout(), async {
                                session.sender.send(Event::OpenSocks5 { id, address }).await.context("control connection closed")?;
                                receiver.await.context("reverse SOCKS5 connection refused or interrupted")
                            }).await;
                            match setup {
                                Ok((io, finished)) => {
                                    crate::socks5::reply(&mut tcp, 0).await?;
                                    let result = wire::relay(io, tcp, &state.config).await;
                                    let _ = finished.send(());
                                    result
                                }
                                Err(error) => {
                                    let _ = crate::socks5::reply(&mut tcp, 0x01).await;
                                    Err(error)
                                }
                            }
                        } => result,
                    }
                });
            }
        }.in_current_span());
    }
    for (socket, route) in udp_bound {
        let state = state.clone();
        workers.spawn(udp::listen(socket, state.config.clone(), shutdown.clone(), move |endpoint| {
            let session = state.current.lock().unwrap().clone().filter(|s| !s.cancel.is_cancelled())?;
            let permit = state.permits.clone().try_acquire_owned().ok()?;
            let state = state.clone();
            let route = route.clone();
            Some(async move {
                let _permit = permit;
                tokio::select! {
                    _ = session.cancel.cancelled() => Ok(()),
                    result = async {
                        let id = wire::random_id()?;
                        let (sender, receiver) = oneshot::channel();
                        state.pending.lock().unwrap().insert(id.clone(), Pending { session: session.id.clone(), sender });
                        let _guard = PendingGuard { state: state.clone(), id: id.clone() };
                        let (io, finished) = wire::deadline(state.config.connect_timeout(), async {
                            session.sender.send(Event::OpenUdp { id, route }).await.context("control connection closed")?;
                            receiver.await.context("reverse UDP setup refused or interrupted")
                        }).await?;
                        let result = udp::relay(io, endpoint, &state.config).await;
                        let _ = finished.send(());
                        result
                    } => result,
                }
            })
        }).in_current_span());
    }
    drain(workers, tasks, shutdown).await
}

async fn handle_server(mut io: BoxTransport, state: Arc<ServerState>) -> Result<()> {
    let request = wire::deadline(state.config.connect_timeout(), async {
        wire::authenticate(&mut io, &state.config.auth_key, true).await?;
        wire::receive_message::<_, Request>(&mut io).await
    })
    .await?;
    match request {
        Request::Control {
            targets,
            forwards,
            udp_targets,
            udp_forwards,
            socks5,
            heartbeat_secs,
            peer_timeout_secs,
        } => {
            let targets: HashSet<_> = targets.into_iter().collect();
            let udp_targets: HashSet<_> = udp_targets.into_iter().collect();
            let valid = state.config.listeners.iter().all(|l| match l.protocol {
                Network::Tcp => targets.contains(&l.route),
                Network::Udp => udp_targets.contains(&l.route),
            }) && forwards.iter().all(|f| {
                state
                    .config
                    .targets
                    .iter()
                    .any(|t| &t.name == f && t.protocol == Network::Tcp)
            }) && udp_forwards.iter().all(|f| {
                state
                    .config
                    .targets
                    .iter()
                    .any(|t| &t.name == f && t.protocol == Network::Udp)
            }) && heartbeat_secs > 0
                && heartbeat_secs <= state.config.peer_timeout_secs / 3
                && peer_timeout_secs >= state.config.heartbeat_secs * 3
                && socks5 == state.config.socks5.is_some();
            if !valid {
                wire::send_message(
                    &mut io,
                    &Reply::error(
                        "route names or heartbeat timeouts do not match the peer configuration",
                    ),
                )
                .await?;
                bail!("invalid control registration");
            }
            let id = wire::random_id()?;
            let (sender, receiver) = mpsc::channel(256);
            let active = Session {
                id: id.clone(),
                cancel: CancellationToken::new(),
                sender,
            };
            let registered = {
                let mut current = state.current.lock().unwrap();
                if current.is_some() {
                    false
                } else {
                    *current = Some(active);
                    true
                }
            };
            if !registered {
                wire::send_message(
                    &mut io,
                    &Reply::error("another client is already connected"),
                )
                .await?;
                bail!("duplicate control registration");
            }
            let _guard = Registration {
                state: state.clone(),
                id: id.clone(),
            };
            wire::deadline(
                state.config.connect_timeout(),
                wire::send_message(&mut io, &Reply::ok(Some(id.clone()))),
            )
            .await?;
            info!("authenticated client registered; forward and reverse routes ready");
            let event_state = state.clone();
            control(io, receiver, &state.config, move |event| match event {
                Event::Rejected { id: pending_id } => {
                    let mut pending = event_state.pending.lock().unwrap();
                    if pending.get(&pending_id).is_some_and(|p| p.session == id) {
                        pending.remove(&pending_id);
                    }
                    Ok(())
                }
                _ => bail!("unexpected control event from client"),
            })
            .await
        }
        Request::Forward { session: id, route } => {
            let session = session(&state, &id)?;
            let _permit = state
                .permits
                .clone()
                .try_acquire_owned()
                .context("active TCP connection limit reached")?;
            tokio::select! {
                _ = session.cancel.cancelled() => Ok(()),
                result = async {
                    let tcp = match target(&state.config, &route).await {
                        Ok(tcp) => tcp,
                        Err(error) => {
                            wire::deadline(state.config.connect_timeout(), wire::send_message(&mut io, &Reply::error("target is unavailable or route is not allowed"))).await?;
                            return Err(error);
                        }
                    };
                    wire::deadline(state.config.connect_timeout(), wire::send_message(&mut io, &Reply::ok(None))).await?;
                    wire::relay(io, tcp, &state.config).await
                } => result,
            }
        }
        Request::ForwardUdp { session: id, route } => {
            let session = session(&state, &id)?;
            let _permit = state
                .permits
                .clone()
                .try_acquire_owned()
                .context("active TCP/UDP connection limit reached")?;
            tokio::select! {
                _ = session.cancel.cancelled() => Ok(()),
                result = async {
                    let endpoint = match udp::target(&state.config, &route).await {
                        Ok(endpoint) => endpoint,
                        Err(error) => {
                            wire::deadline(state.config.connect_timeout(), wire::send_message(&mut io, &Reply::error("UDP target is unavailable or route is not allowed"))).await?;
                            return Err(error);
                        }
                    };
                    wire::deadline(state.config.connect_timeout(), wire::send_message(&mut io, &Reply::ok(None))).await?;
                    udp::relay(io, endpoint, &state.config).await
                } => result,
            }
        }
        Request::Socks5 {
            session: id,
            address,
        } => {
            let session = session(&state, &id)?;
            let _permit = state
                .permits
                .clone()
                .try_acquire_owned()
                .context("active TCP/UDP connection limit reached")?;
            tokio::select! {
                _ = session.cancel.cancelled() => Ok(()),
                result = async {
                    let tcp = match socks5_target(&state.config, &address).await {
                        Ok(tcp) => tcp,
                        Err(error) => {
                            wire::deadline(state.config.connect_timeout(), wire::send_message(&mut io, &Reply::error("SOCKS5 target is unavailable or route is not allowed"))).await?;
                            return Err(error);
                        }
                    };
                    wire::deadline(state.config.connect_timeout(), wire::send_message(&mut io, &Reply::ok(None))).await?;
                    wire::relay(io, tcp, &state.config).await
                } => result,
            }
        }
        Request::Reverse {
            session: session_id,
            id,
        } => {
            let _session = session(&state, &session_id)?;
            let pending = {
                let mut pending = state.pending.lock().unwrap();
                ensure!(
                    pending.get(&id).is_some_and(|p| p.session == session_id),
                    "unknown or expired reverse request"
                );
                pending.remove(&id).unwrap()
            };
            wire::deadline(
                state.config.connect_timeout(),
                wire::send_message(&mut io, &Reply::ok(None)),
            )
            .await?;
            let (finished, completion) = oneshot::channel();
            pending
                .sender
                .send((io, finished))
                .map_err(|_| anyhow::anyhow!("reverse TCP listener already closed"))?;
            // Retain transport permits until the handed-off stream is dropped.
            completion.await.context("reverse TCP relay interrupted")
        }
    }
}

async fn control<S, F>(
    io: S,
    mut events: mpsc::Receiver<Event>,
    config: &Config,
    mut on_event: F,
) -> Result<()>
where
    S: AsyncRead + AsyncWrite + Unpin,
    F: FnMut(Event) -> Result<()>,
{
    let (mut reader, mut writer) = tokio::io::split(io);
    let reading = async {
        let mut data = Vec::new();
        loop {
            match wire::read_frame_idle(&mut reader, &mut data, config.peer_timeout())
                .await
                .context("control heartbeat timed out")?
            {
                wire::PING => {}
                wire::MESSAGE => {
                    on_event(serde_json::from_slice(&data).context("invalid control event")?)?
                }
                _ => bail!("unexpected control frame"),
            }
        }
        #[allow(unreachable_code)]
        Ok::<_, anyhow::Error>(())
    };
    let writing = async {
        let mut ticks = interval(config.heartbeat());
        ticks.set_missed_tick_behavior(MissedTickBehavior::Delay);
        loop {
            tokio::select! {
                _ = ticks.tick() => { timeout(config.peer_timeout(), wire::write_frame(&mut writer, wire::PING, &[])).await.context("control write stalled")??; },
                event = events.recv() => {
                    let event = event.context("control event queue closed")?;
                    timeout(config.peer_timeout(), wire::send_message(&mut writer, &event)).await.context("control write stalled")??;
                }
            }
        }
        #[allow(unreachable_code)]
        Ok::<_, anyhow::Error>(())
    };
    tokio::try_join!(reading, writing)?;
    Ok(())
}

async fn open(
    client: &Client,
    config: &Config,
    request: &Request,
) -> Result<(BoxTransport, Option<String>)> {
    wire::deadline(config.connect_timeout(), async {
        let mut tunnel = client.connect().await?;
        wire::authenticate_and_request(&mut tunnel.io, &config.auth_key, request).await?;
        let reply: Reply = wire::receive_message(&mut tunnel.io).await?;
        let session = reply.check()?;
        Ok((Box::new(tunnel.io) as BoxTransport, session))
    })
    .await
}
fn client_transport(config: &Config, snapshot: &ResourceSnapshot) -> Result<Client> {
    let mut transport = ClientConfig::new(config.server.as_deref().unwrap());
    // HTTP fallback uses paired POSTs, even when the URL is '/'.
    transport.transport = TransportMode::Stream;
    transport.tunnel_transport = config.tunnel_protocol.transport();
    transport.protocol = config.tunnel_protocol.http_protocol();
    transport.ca_cert = config.ca_cert.clone();
    transport.token = Some(wire::gate_key(&config.auth_key));
    transport.connect_timeout = config.connect_timeout();
    transport.tuning = config.tuning.clone();
    transport.h2_connections = config.h2_connections;
    transport.routing_key = Some(wire::routing_key(&config.auth_key));
    transport.max_connections = config.max_connections;
    transport.heartbeat = config.heartbeat();
    transport.peer_timeout = config.peer_timeout();
    transport.udp_queue_capacity = config.udp_queue_capacity;
    let tls = tls::client_config_from_pem(snapshot.ca.as_deref(), transport.protocol)?;
    Client::new_with_tls(transport, tls)
}
async fn run_client(
    config: Arc<Config>,
    shutdown: CancellationToken,
    client: Client,
    bound: Vec<(TcpListener, String)>,
    udp_bound: Vec<(UdpSocket, String)>,
    socks5_listener: Option<TcpListener>,
) -> Result<()> {
    let tasks = TaskTracker::new();
    let permits = Arc::new(Semaphore::new(config.max_connections));
    let (active_tx, active_rx) = watch::channel::<Option<Session>>(None);
    let mut workers = JoinSet::new();
    for (listener, route) in bound {
        let config = config.clone();
        let client = client.clone();
        let active = active_rx.clone();
        let permits = permits.clone();
        let tasks = tasks.clone();
        let cancel = shutdown.clone();
        workers.spawn(
            async move {
                loop {
                    let (tcp, _) = tokio::select! {
                        _ = cancel.cancelled() => return Ok(()),
                        result = listener.accept() => result?,
                    };
                    tcp.set_nodelay(true)?;
                    let Some(session) = active.borrow().clone() else {
                        continue;
                    };
                    let Ok(permit) = permits.clone().try_acquire_owned() else {
                        continue;
                    };
                    let config = config.clone();
                    let client = client.clone();
                    let route = route.clone();
                    spawn_task(&tasks, session.cancel.clone(), async move {
                        let _permit = permit;
                        let (io, _) = open(
                            &client,
                            &config,
                            &Request::Forward {
                                session: session.id,
                                route,
                            },
                        )
                        .await?;
                        wire::relay(io, tcp, &config).await
                    });
                }
            }
            .in_current_span(),
        );
    }
    for (socket, route) in udp_bound {
        let config = config.clone();
        let client = client.clone();
        let active = active_rx.clone();
        let permits = permits.clone();
        workers.spawn(udp::listen(socket, config.clone(), shutdown.clone(), move |endpoint| {
            let session = active.borrow().clone().filter(|s| !s.cancel.is_cancelled())?;
            let permit = permits.clone().try_acquire_owned().ok()?;
            let client = client.clone();
            let config = config.clone();
            let route = route.clone();
            Some(async move {
                let _permit = permit;
                tokio::select! {
                    _ = session.cancel.cancelled() => Ok(()),
                    result = async {
                        let (io, _) = open(&client, &config, &Request::ForwardUdp { session: session.id, route }).await?;
                        udp::relay(io, endpoint, &config).await
                    } => result,
                }
            })
        }).in_current_span());
    }
    if let Some(listener) = socks5_listener {
        let config = config.clone();
        let client = client.clone();
        let active = active_rx.clone();
        let permits = permits.clone();
        let tasks = tasks.clone();
        let cancel = shutdown.clone();
        workers.spawn(
            async move {
                loop {
                    let (mut tcp, _) = tokio::select! {
                        _ = cancel.cancelled() => return Ok(()),
                        result = listener.accept() => result?,
                    };
                    tcp.set_nodelay(true)?;
                    let address = match crate::socks5::negotiate(&mut tcp).await {
                        Ok(address) => address,
                        Err(_) => continue,
                    };
                    let Some(session) = active.borrow().clone() else {
                        let _ = crate::socks5::reply(&mut tcp, 0x01).await;
                        continue;
                    };
                    let Ok(permit) = permits.clone().try_acquire_owned() else {
                        let _ = crate::socks5::reply(&mut tcp, 0x01).await;
                        continue;
                    };
                    let config = config.clone();
                    let client = client.clone();
                    spawn_task(&tasks, session.cancel.clone(), async move {
                        let _permit = permit;
                        let setup = open(
                            &client,
                            &config,
                            &Request::Socks5 {
                                session: session.id,
                                address,
                            },
                        )
                        .await;
                        match setup {
                            Ok((io, _)) => {
                                crate::socks5::reply(&mut tcp, 0).await?;
                                wire::relay(io, tcp, &config).await
                            }
                            Err(error) => {
                                let _ = crate::socks5::reply(&mut tcp, 0x01).await;
                                Err(error)
                            }
                        }
                    });
                }
            }
            .in_current_span(),
        );
    }
    let worker_config = config.clone();
    let worker_client = client.clone();
    let worker_cancel = shutdown.clone();
    let worker_tasks = tasks.clone();
    workers.spawn(async move {
        let config = worker_config;
        let client = worker_client;
        let mut delay_ms = config.reconnect_min_ms;
        loop {
            let started = Instant::now();
            let attempt = async {
                let request = Request::Control {
                    targets: config.targets.iter().filter(|t| t.protocol == Network::Tcp).map(|t| t.name.clone()).collect(),
                    forwards: config.listeners.iter().filter(|l| l.protocol == Network::Tcp).map(|l| l.route.clone()).collect(),
                    udp_targets: config.targets.iter().filter(|t| t.protocol == Network::Udp).map(|t| t.name.clone()).collect(),
                    udp_forwards: config.listeners.iter().filter(|l| l.protocol == Network::Udp).map(|l| l.route.clone()).collect(),
                    socks5: config.socks5.is_some(),
                    heartbeat_secs: config.heartbeat_secs,
                    peer_timeout_secs: config.peer_timeout_secs,
                };
                let (io, id) = open(&client, &config, &request).await?;
                let id = id.context("server omitted control session ID")?;
                let cancel = worker_cancel.child_token();
                let _guard = cancel.clone().drop_guard();
                let (sender, receiver) = mpsc::channel(256);
                active_tx.send_replace(Some(Session { id: id.clone(), cancel: cancel.clone(), sender: sender.clone() }));
                info!("authenticated server connected; forward and reverse routes ready");
                control(io, receiver, &config, |event| {
                    let (request_id, reverse_target) = match event {
                        Event::Open { id, route } => (id, ReverseTarget::Tcp(route)),
                        Event::OpenUdp { id, route } => (id, ReverseTarget::Udp(route)),
                        Event::OpenSocks5 { id, address } => (id, ReverseTarget::Socks5(address)),
                        _ => bail!("unexpected control event from server"),
                    };
                    let Ok(permit) = permits.clone().try_acquire_owned() else {
                        reject_reverse(&sender, request_id)?;
                        return Ok(());
                    };
                    let client = client.clone();
                    let config = config.clone();
                    let id = id.clone();
                    let sender = sender.clone();
                    spawn_task(&worker_tasks, cancel.clone(), async move {
                        let _permit = permit;
                        let setup = wire::deadline(config.connect_timeout(), async {
                            let endpoint = match reverse_target {
                                ReverseTarget::Tcp(route) => LocalEndpoint::Tcp(target(&config, &route).await?),
                                ReverseTarget::Udp(route) => LocalEndpoint::Udp(udp::target(&config, &route).await?),
                                ReverseTarget::Socks5(address) => LocalEndpoint::Tcp(socks5_target(&config, &address).await?),
                            };
                            let (io, _) = open(&client, &config, &Request::Reverse { session: id, id: request_id.clone() }).await?;
                            Ok((io, endpoint))
                        }).await;
                        match setup {
                            Ok((io, LocalEndpoint::Tcp(tcp))) => wire::relay(io, tcp, &config).await,
                            Ok((io, LocalEndpoint::Udp(udp))) => udp::relay(io, udp, &config).await,
                            Err(error) => {
                                let _ = reject_reverse(&sender, request_id);
                                Err(error)
                            }
                        }
                    });
                    Ok(())
                }).await
            };
            let result: Result<()> = tokio::select! {
                _ = worker_cancel.cancelled() => return Ok(()),
                result = attempt => result,
            };
            active_tx.send_replace(None);
            client.reset_webtransport();
            if let Err(error) = result { warn!(error = %format!("{error:#}"), "control disconnected; reconnecting"); }
            if started.elapsed() >= config.peer_timeout() { delay_ms = config.reconnect_min_ms; }
            // Bounded jitter keeps multiple deployments from reconnecting in lockstep.
            let jitter = wire::random_id().ok().and_then(|id| u16::from_str_radix(&id[..4], 16).ok()).unwrap_or(0) as u64 % (delay_ms / 4 + 1);
            tokio::select! {
                _ = worker_cancel.cancelled() => return Ok(()),
                _ = sleep(Duration::from_millis((delay_ms + jitter).min(config.reconnect_max_ms))) => {},
            }
            delay_ms = (delay_ms * 2).min(config.reconnect_max_ms);
        }
    }.in_current_span());
    let result = drain(workers, tasks, shutdown).await;
    client.close();
    result
}

#[cfg(test)]
mod tests {
    use super::*;

    const TEST_KEY: &str = "resource-key-private-0123456789abcdef";

    #[tokio::test]
    async fn stalled_ws_cold_open_authenticates_within_one_setup_deadline() {
        use crate::{Protocol, config::TunnelProtocol};
        use std::sync::atomic::{AtomicUsize, Ordering};
        use tokio::io::{AsyncReadExt, AsyncWriteExt};

        for connect_secs in [1, 2] {
            for protocol in [Protocol::Http1, Protocol::Http2] {
                for secure in [false, true] {
                    // Bind every listener before starting the measured open.
                    // A Windows connect to an as-yet-unbound port can spend
                    // most of a second waiting for a refusal unrelated to the
                    // protocol-selection/authentication setup deadline.
                    let backend = TcpListener::bind("127.0.0.1:0").await.unwrap();
                    let upstream = backend.local_addr().unwrap();
                    // No QUIC service is present: drop received packets while
                    // retaining the port, making WT fallback independent of
                    // OS-specific ICMP refusal behavior. Bind UDP first so
                    // Windows does not reject the later TCP bind with
                    // WSAEACCES when the two transports share a port.
                    let blackhole = UdpSocket::bind("127.0.0.1:0").await.unwrap();
                    let address = blackhole.local_addr().unwrap();
                    let proxy = TcpListener::bind(address).await.unwrap();
                    let mut server_config = Config::parse(&format!(
                        "mode: server\nauth_key: '{TEST_KEY}'\nlisten: '{upstream}'\n"
                    ))
                    .unwrap();
                    server_config.tunnel_protocol = match protocol {
                        Protocol::Http1 => TunnelProtocol::Http1,
                        Protocol::Http2 => TunnelProtocol::Http2,
                        _ => unreachable!(),
                    };
                    let server = server_transport(
                        &server_config,
                        &ResourceCache::default().read(&server_config).unwrap(),
                    )
                    .unwrap();
                    let mut config = Config::parse(&format!(
                        "mode: client\nauth_key: '{TEST_KEY}'\nserver: '{}://localhost:{}/tunnel'\nconnect_timeout: {connect_secs}s\n",
                        if secure { "https" } else { "http" }, address.port()
                    ))
                    .unwrap();
                    let files = tempfile::tempdir().unwrap();
                    let acceptor = if secure {
                        let certificate =
                            rcgen::generate_simple_self_signed(vec!["localhost".into()]).unwrap();
                        let pem = certificate.cert.pem();
                        let tls = tls::server_config_from_pem(
                            pem.as_bytes(),
                            certificate.signing_key.serialize_pem().as_bytes(),
                            if protocol == Protocol::Http1 {
                                Protocol::Http1
                            } else {
                                Protocol::Auto
                            },
                        )
                        .unwrap();
                        let ca = files.path().join("ca.pem");
                        std::fs::write(&ca, pem).unwrap();
                        config.ca_cert = Some(ca);
                        Some(tokio_rustls::TlsAcceptor::from(tls))
                    } else {
                        None
                    };
                    let client =
                        client_transport(&config, &ResourceCache::default().read(&config).unwrap())
                            .unwrap();
                    let cancel = CancellationToken::new();
                    let _cancel_on_drop = cancel.clone().drop_guard();
                    let mut tasks = JoinSet::new();
                    tasks.spawn(run_server(
                        Arc::new(server_config),
                        cancel.clone(),
                        Some(backend),
                        None,
                        server,
                        Vec::new(),
                        Vec::new(),
                        None,
                    ));
                    let attempts = Arc::new(AtomicUsize::new(0));
                    let observed = attempts.clone();
                    let stopping = cancel.clone();
                    tasks.spawn(async move {
                        let mut relays = JoinSet::new();
                        let mut packet = [0u8; 2048];
                        loop {
                            tokio::select! {
                                _ = stopping.cancelled() => return Ok(()),
                                Some(result) = relays.join_next(), if !relays.is_empty() => { result?; },
                                result = blackhole.recv(&mut packet) => { result?; },
                                accepted = proxy.accept() => {
                                    let (tcp, _) = accepted?;
                                    let acceptor = acceptor.clone();
                                    let observed = observed.clone();
                                    relays.spawn(async move {
                                        let _ = async {
                                            tcp.set_nodelay(true)?;
                                            let mut io: BoxTransport = if let Some(acceptor) = acceptor {
                                                Box::new(acceptor.accept(tcp).await?)
                                            } else { Box::new(tcp) };
                                            let mut prefix = [0; 4];
                                            io.read_exact(&mut prefix).await?;
                                            if &prefix == b"GET " {
                                                observed.fetch_add(1, Ordering::Relaxed);
                                                tokio::io::copy(&mut io, &mut tokio::io::sink()).await?;
                                            } else {
                                                let mut remote = TcpStream::connect(upstream).await?;
                                                remote.set_nodelay(true)?;
                                                remote.write_all(&prefix).await?;
                                                tokio::io::copy_bidirectional(&mut io, &mut remote).await?;
                                            }
                                            Ok::<_, anyhow::Error>(())
                                        }.await;
                                    });
                                }
                            }
                        }
                    });
                    let request = Request::Control {
                        targets: Vec::new(),
                        forwards: Vec::new(),
                        udp_targets: Vec::new(),
                        udp_forwards: Vec::new(),
                        socks5: false,
                        heartbeat_secs: config.heartbeat_secs,
                        peer_timeout_secs: config.peer_timeout_secs,
                    };
                    // Exactly one production open, with its own strict deadline;
                    // no retry or capability cache from a previous attempt.
                    let started = Instant::now();
                    let (io, session) = open(&client, &config, &request).await
                        .unwrap_or_else(|error| panic!(
                            "cold open failed: timeout={connect_secs}s protocol={protocol:?} TLS={secure}: {error:#}"
                        ));
                    assert!(session.is_some());
                    assert_eq!(attempts.load(Ordering::Relaxed), 1);
                    eprintln!(
                        "timeout={connect_secs}s protocol={protocol:?} TLS={secure}: authenticated cold open {:?}",
                        started.elapsed()
                    );
                    drop(io);
                    client.close();
                    cancel.cancel();
                    timeout(Duration::from_secs(3), async {
                        while let Some(result) = tasks.join_next().await {
                            result.unwrap().unwrap();
                        }
                    })
                    .await
                    .unwrap();
                }
            }
        }
    }

    #[tokio::test]
    async fn saturated_rejections_preserve_control_and_existing_relay() {
        use tokio::io::{AsyncReadExt, AsyncWriteExt};

        timeout(Duration::from_secs(5), async {
            let config = Arc::new(
                Config::parse(&format!(
                    "mode: server\nauth_key: '{TEST_KEY}'\nlisten: '127.0.0.1:8080'\n"
                ))
                .unwrap(),
            );
            // Keep the control writer blocked while the reader receives more
            // reverse requests than its bounded rejection queue can hold.
            let (io, peer) = tokio::io::duplex(1);
            let (mut peer_read, mut peer_write) = tokio::io::split(peer);
            let (sender, receiver) = mpsc::channel(256);
            let queued = sender.clone();
            let exhausted = Arc::new(Semaphore::new(0));
            let (processed, mut observed) = watch::channel(0usize);
            let session = CancellationToken::new();
            let control_task = tokio::spawn({
                let config = config.clone();
                let session = session.clone();
                async move {
                    let _guard = session.drop_guard();
                    let mut count = 0;
                    control(io, receiver, &config, move |event| {
                        let Event::Open { id, .. } = event else {
                            bail!("unexpected test control event");
                        };
                        assert!(exhausted.clone().try_acquire_owned().is_err());
                        reject_reverse(&sender, id)?;
                        count += 1;
                        processed.send_replace(count);
                        Ok(())
                    })
                    .await
                }
            });
            let (data, mut remote) = tokio::io::duplex(1024);
            let (tcp, mut application) = tokio::io::duplex(1024);
            let relay = tokio::spawn({
                let config = config.clone();
                let session = session.clone();
                async move {
                    tokio::select! {
                        _ = session.cancelled() => bail!("existing relay was cancelled"),
                        result = wire::relay(data, tcp, &config) => result,
                    }
                }
            });
            for id in 0..300 {
                wire::send_message(
                    &mut peer_write,
                    &Event::Open {
                        id: id.to_string(),
                        route: "busy".into(),
                    },
                )
                .await
                .unwrap();
            }
            observed.wait_for(|count| *count == 300).await.unwrap();
            assert_eq!(queued.capacity(), 0, "rejection queue must be full");
            assert!(!session.is_cancelled());
            assert!(!control_task.is_finished());

            wire::write_frame(&mut remote, wire::DATA, b"still connected")
                .await
                .unwrap();
            let mut received = [0; 15];
            application.read_exact(&mut received).await.unwrap();
            assert_eq!(&received, b"still connected");
            application.write_all(b"reply").await.unwrap();
            let mut payload = Vec::new();
            assert_eq!(
                wire::read_frame(&mut remote, &mut payload).await.unwrap(),
                wire::DATA
            );
            assert_eq!(payload, b"reply");

            // Clearing backpressure resumes the same control connection.
            let mut rejected = 0;
            while rejected < 256 {
                if wire::read_frame(&mut peer_read, &mut payload)
                    .await
                    .unwrap()
                    == wire::MESSAGE
                {
                    assert!(matches!(
                        serde_json::from_slice::<Event>(&payload).unwrap(),
                        Event::Rejected { .. }
                    ));
                    rejected += 1;
                }
            }
            assert!(!session.is_cancelled());
            assert!(!control_task.is_finished());
            control_task.abort();
            let _ = control_task.await;
            assert!(relay.await.unwrap().is_err());
        })
        .await
        .unwrap();
    }

    #[test]
    fn key_file_limits_single_line_and_redacted_errors() {
        let directory = tempfile::tempdir().unwrap();
        let path = directory.path().join("key");
        for ending in ["", "\n", "\r\n"] {
            for key in [TEST_KEY.to_owned(), "k".repeat(1024)] {
                std::fs::write(&path, format!("{key}{ending}")).unwrap();
                let bytes = read_auth_file(&path).unwrap();
                assert_eq!(auth_from_bytes(&bytes).unwrap(), key);
            }
        }
        for invalid in [
            Vec::new(),
            b"short".to_vec(),
            vec![b'x'; 1027],
            format!("{TEST_KEY}\n\n").into_bytes(),
            format!("{TEST_KEY}\r").into_bytes(),
            format!("{TEST_KEY}\nsecond line").into_bytes(),
            vec![0xff; 40],
            vec![b' '; 64],
        ] {
            std::fs::write(&path, invalid).unwrap();
            let error = format!("{:#}", read_auth_file(&path).unwrap_err());
            assert!(error.contains("auth_key_file"));
            assert!(!error.contains(TEST_KEY));
        }
        std::fs::write(&path, format!(" {TEST_KEY} \n")).unwrap();
        let bytes = read_auth_file(&path).unwrap();
        assert_eq!(auth_from_bytes(&bytes).unwrap(), format!(" {TEST_KEY} "));
        std::fs::remove_file(&path).unwrap();
        assert!(read_auth_file(&path).is_err());
    }

    #[test]
    fn shared_key_path_is_read_once_per_candidate_and_rechecked_next_time() {
        let directory = tempfile::tempdir().unwrap();
        let path = directory.path().join("service.yml");
        let key_path = directory.path().join("key");
        let config = crate::config::ServiceConfig::load_source(
            &path,
            "mode: server\nauth_key_file: key\nlisten: '127.0.0.1:8080'\n",
        )
        .unwrap();
        let mut config = config.instances["default"].clone();
        std::fs::write(&key_path, TEST_KEY).unwrap();
        let mut cache = ResourceCache::default();
        let first = cache.read(&config).unwrap();
        let replacement = "replacement-key-0123456789abcdefgh";
        std::fs::write(&key_path, replacement).unwrap();
        let shared = cache.read(&config).unwrap();
        first.resolve_auth(&mut config).unwrap();
        assert_eq!(config.auth_key, TEST_KEY);
        shared.resolve_auth(&mut config).unwrap();
        assert_eq!(config.auth_key, TEST_KEY);
        assert_eq!(first.fingerprint(), shared.fingerprint());
        let next = ResourceSnapshot::read(&config).unwrap();
        assert_ne!(first.fingerprint(), next.fingerprint());
        next.resolve_auth(&mut config).unwrap();
        assert_eq!(config.auth_key, replacement);
    }

    #[tokio::test]
    async fn requested_shutdown_succeeds_when_worker_has_already_stopped() {
        for _ in 0..64 {
            let mut workers = JoinSet::new();
            let worker = workers.spawn(async { Ok(()) });
            while !worker.is_finished() {
                tokio::task::yield_now().await;
            }
            let shutdown = CancellationToken::new();
            shutdown.cancel();
            drain(workers, TaskTracker::new(), shutdown).await.unwrap();
        }
    }

    #[tokio::test]
    async fn unrequested_worker_exit_is_still_an_error() {
        let mut workers = JoinSet::new();
        workers.spawn(async { Ok(()) });
        let error = drain(workers, TaskTracker::new(), CancellationToken::new())
            .await
            .unwrap_err();
        assert!(
            error
                .to_string()
                .contains("listener worker stopped unexpectedly")
        );
    }
}
