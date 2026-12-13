//! One process, isolated named instances, and transactional local configuration reloads.
use crate::{
    config::{Config, ServiceConfig, read_source},
    runtime::{
        Prepared, ResourceCache, ResourceSnapshot, SocketPool, TransportTemplate,
        transport_template,
    },
};
use anyhow::{Context, Result, ensure};
use std::{
    collections::BTreeMap,
    path::{Path, PathBuf},
    time::Duration,
};
use tokio::{
    task::JoinHandle,
    time::{Instant, MissedTickBehavior, interval},
};
use tokio_util::sync::CancellationToken;
use tracing::{Instrument, info, warn};

type Fingerprint = [u8; 32];

struct Candidate {
    config: ServiceConfig,
    resources: BTreeMap<String, Fingerprint>,
    snapshots: BTreeMap<String, ResourceSnapshot>,
}
impl Candidate {
    fn from_source(path: &Path, source: &str) -> Result<Self> {
        let mut config = ServiceConfig::load_source(path, source)?;
        let mut stamps = BTreeMap::new();
        let mut snapshots = BTreeMap::new();
        let mut cache = ResourceCache::default();
        for (name, instance) in &mut config.instances {
            let snapshot = cache
                .read(instance)
                .with_context(|| format!("instances.{name}"))?;
            snapshot
                .resolve_auth(instance)
                .with_context(|| format!("instances.{name}"))?;
            stamps.insert(name.clone(), snapshot.fingerprint());
            snapshots.insert(name.clone(), snapshot);
        }
        Ok(Self {
            config,
            resources: stamps,
            snapshots,
        })
    }
    async fn parse(path: PathBuf, source: String) -> Result<Self> {
        tokio::task::spawn_blocking(move || Self::from_source(&path, &source))
            .await
            .context("read service configuration")?
    }
    fn verify(&self) -> Result<()> {
        Self::verify_files(&self.config, &self.resources)
    }
    fn verify_files(
        config: &ServiceConfig,
        expected: &BTreeMap<String, Fingerprint>,
    ) -> Result<()> {
        let mut cache = ResourceCache::default();
        for (name, instance) in &config.instances {
            ensure!(
                cache
                    .read(instance)
                    .with_context(|| format!("instances.{name}"))?
                    .fingerprint()
                    == expected[name],
                "instances.{name}: key/TLS/CA files changed during preparation; retry reload"
            );
        }
        Ok(())
    }
    async fn verify_resources(&self) -> Result<()> {
        let configs = self.config.instances.clone();
        let expected = self.resources.clone();
        tokio::task::spawn_blocking(move || {
            Self::verify_files(&ServiceConfig { instances: configs }, &expected)
        })
        .await
        .context("verify instance key/TLS/CA files")?
    }
}

/// Validate configuration and referenced resources without binding or dialing.
pub fn check(path: &Path) -> Result<()> {
    let candidate = Candidate::from_source(path, &read_source(path)?)?;
    for (name, config) in &candidate.config.instances {
        let template = transport_template(config, &candidate.snapshots[name])
            .with_context(|| format!("instances.{name}"))?;
        if let TransportTemplate::Client(client) = template {
            client.close();
        }
    }
    candidate.verify()
}

struct Instance {
    config: Config,
    resources: Fingerprint,
    template: TransportTemplate,
    cancel: CancellationToken,
    task: Option<JoinHandle<Result<()>>>,
    retry_at: Instant,
    retry_secs: u64,
    started: Instant,
}
impl Instance {
    fn start(
        name: &str,
        config: Config,
        resources: Fingerprint,
        prepared: Prepared,
        shutdown: &CancellationToken,
    ) -> Self {
        let cancel = shutdown.child_token();
        let template = prepared.template();
        let task = tokio::spawn(
            prepared
                .run(cancel.clone())
                .instrument(tracing::info_span!("instance", name)),
        );
        info!(instance = name, "instance started");
        Self {
            config,
            resources,
            template,
            cancel,
            task: Some(task),
            retry_at: Instant::now(),
            retry_secs: 1,
            started: Instant::now(),
        }
    }
    async fn stop(mut self) {
        self.cancel.cancel();
        if let Some(mut task) = self.task.take()
            && tokio::time::timeout(Duration::from_secs(10), &mut task)
                .await
                .is_err()
        {
            warn!("instance shutdown exceeded 10 seconds; cancelling worker");
            task.abort();
            let _ = task.await;
        }
    }
}
impl Drop for Instance {
    fn drop(&mut self) {
        self.cancel.cancel();
        if let Some(task) = &self.task {
            task.abort();
        }
    }
}

#[derive(Default)]
struct Supervisor {
    instances: BTreeMap<String, Instance>,
    sockets: SocketPool,
}
impl Supervisor {
    async fn apply(
        &mut self,
        mut candidate: Candidate,
        shutdown: &CancellationToken,
    ) -> Result<()> {
        // Keep all original descriptors alive until *every* changed instance has
        // prepared successfully. A failed candidate only drops its own new sockets.
        let mut sockets = self.sockets.clone();
        let mut prepared = BTreeMap::new();
        for (name, config) in &candidate.config.instances {
            let unchanged = self.instances.get(name).is_some_and(|old| {
                old.config == *config && old.resources == candidate.resources[name]
            });
            if !unchanged {
                prepared.insert(
                    name.clone(),
                    Prepared::from_resource_snapshot(
                        config.clone(),
                        candidate
                            .snapshots
                            .remove(name)
                            .expect("snapshot for every parsed instance"),
                        &mut sockets,
                    )
                    .await
                    .with_context(|| format!("prepare instance {name}"))?,
                );
            }
        }
        // Unchanged instances keep their accepted templates. Release their PEM
        // snapshots before the final disk check rather than retaining private keys.
        candidate.snapshots.clear();
        candidate.verify_resources().await?;
        ensure!(!shutdown.is_cancelled(), "service is shutting down");
        let removed: Vec<_> = self
            .instances
            .keys()
            .filter(|name| {
                !candidate.config.instances.contains_key(*name) || prepared.contains_key(*name)
            })
            .cloned()
            .collect();
        let mut stops = tokio::task::JoinSet::new();
        for name in &removed {
            let instance = self.instances.remove(name).unwrap();
            instance.cancel.cancel();
            stops.spawn(instance.stop());
        }
        while stops.join_next().await.is_some() {}
        let changed = prepared.len();
        for (name, prepared) in prepared {
            if shutdown.is_cancelled() {
                break;
            }
            self.instances.insert(
                name.clone(),
                Instance::start(
                    &name,
                    candidate.config.instances[&name].clone(),
                    candidate.resources[&name],
                    prepared,
                    shutdown,
                ),
            );
        }
        sockets.retain(candidate.config.instances.values());
        self.sockets = sockets;
        info!(
            instances = self.instances.len(),
            started = changed,
            stopped = removed.len(),
            "service configuration applied"
        );
        Ok(())
    }

    // A listener error is isolated to its instance. Runtime client connection
    // failures already reconnect internally; this handles actual worker exits.
    async fn supervise(&mut self, shutdown: &CancellationToken) {
        for (name, instance) in &mut self.instances {
            if shutdown.is_cancelled() {
                return;
            }
            if instance
                .task
                .as_ref()
                .is_some_and(|task| task.is_finished())
            {
                let result = instance.task.take().unwrap().await;
                if instance.started.elapsed() >= Duration::from_secs(60) {
                    instance.retry_secs = 1;
                }
                warn!(instance = name, error = ?result, "instance stopped; scheduling restart");
                instance.retry_at = Instant::now() + Duration::from_secs(instance.retry_secs);
                instance.retry_secs = (instance.retry_secs * 2).min(60);
            }
            if instance.task.is_none() && Instant::now() >= instance.retry_at {
                // Use a temporary pool here too, so failed retries release new descriptors.
                let mut sockets = self.sockets.clone();
                match Prepared::from_template(
                    instance.config.clone(),
                    instance.template.clone(),
                    &mut sockets,
                )
                .await
                {
                    Ok(prepared) => {
                        instance.cancel = shutdown.child_token();
                        instance.task = Some(tokio::spawn(
                            prepared
                                .run(instance.cancel.clone())
                                .instrument(tracing::info_span!("instance", name)),
                        ));
                        instance.started = Instant::now();
                        self.sockets = sockets;
                        info!(instance = name, "instance restarted");
                    }
                    Err(error) => {
                        warn!(instance = name, error = %format!("{error:#}"), "instance restart failed");
                        instance.retry_at =
                            Instant::now() + Duration::from_secs(instance.retry_secs);
                        instance.retry_secs = (instance.retry_secs * 2).min(60);
                    }
                }
            }
        }
    }
    async fn stop(self) {
        let mut stops = tokio::task::JoinSet::new();
        for instance in self.instances.into_values() {
            instance.cancel.cancel();
            stops.spawn(instance.stop());
        }
        while stops.join_next().await.is_some() {}
        // self.sockets stays alive until every accept/UDP worker has exited.
    }
}

async fn read(path: PathBuf) -> Result<String> {
    tokio::task::spawn_blocking(move || read_source(&path))
        .await
        .context("read configuration task")?
}

/// Load once at startup, then reload only on SIGHUP (Unix) or Ctrl+Break (Windows).
/// Health checks use accepted in-memory templates and never read configuration files.
pub async fn run(path: PathBuf, shutdown: CancellationToken) -> Result<()> {
    #[cfg(unix)]
    let mut hangup = tokio::signal::unix::signal(tokio::signal::unix::SignalKind::hangup())
        .context("install SIGHUP handler")?;
    #[cfg(windows)]
    let mut console_break =
        tokio::signal::windows::ctrl_break().context("install Ctrl+Break reload handler")?;
    let child = shutdown.child_token();
    let _guard = child.clone().drop_guard();
    let source = tokio::select! {
        biased;
        _ = child.cancelled() => return Ok(()),
        result = read(path.clone()) => result?,
    };
    let initial = tokio::select! {
        biased;
        _ = child.cancelled() => return Ok(()),
        result = Candidate::parse(path.clone(), source) => result?,
    };
    let mut supervisor = Supervisor::default();
    if let Err(error) = supervisor.apply(initial, &child).await {
        if child.is_cancelled() {
            supervisor.stop().await;
            return Ok(());
        }
        return Err(error);
    }
    let mut health = interval(Duration::from_secs(1));
    health.set_missed_tick_behavior(MissedTickBehavior::Delay);
    loop {
        #[cfg(unix)]
        let reload_signal = hangup.recv();
        #[cfg(windows)]
        let reload_signal = console_break.recv();
        #[cfg(not(any(unix, windows)))]
        let reload_signal = std::future::pending::<Option<()>>();
        tokio::select! {
            biased;
            _ = child.cancelled() => break,
            Some(()) = reload_signal => {},
            _ = health.tick() => { supervisor.supervise(&child).await; continue; },
        };
        info!("configuration reload requested");
        let source = match tokio::select! {
            biased;
            _ = child.cancelled() => break,
            result = read(path.clone()) => result,
        } {
            Ok(source) => source,
            Err(error) => {
                warn!(error = %format!("{error:#}"), "configuration read failed; active instances retained");
                continue;
            }
        };
        let candidate = tokio::select! {
            biased;
            _ = child.cancelled() => break,
            result = Candidate::parse(path.clone(), source) => result,
        };
        let result = match candidate {
            Ok(candidate) => supervisor.apply(candidate, &child).await,
            Err(error) => Err(error),
        };
        if let Err(error) = result {
            warn!(error = %format!("{error:#}"), "configuration reload rejected; active instances retained");
        }
    }
    child.cancel();
    supervisor.stop().await;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::net::SocketAddr;
    use tokio::{
        net::{TcpListener, TcpStream, UdpSocket},
        time::timeout,
    };

    const KEY: &str = "service-private-tests-0123456789abcdef";

    fn port() -> SocketAddr {
        // Server instances with `tunnel_protocol: auto` reserve both their
        // TCP and UDP listeners. Probe a port pair in the same order used by
        // the runtime so Windows does not later fail the UDP bind with
        // WSAEACCES after a TCP-only allocation.
        for _ in 0..32 {
            let udp = std::net::UdpSocket::bind("127.0.0.1:0").unwrap();
            let address = udp.local_addr().unwrap();
            if let Ok(tcp) = std::net::TcpListener::bind(address) {
                drop(tcp);
                drop(udp);
                return address;
            }
        }
        panic!("unable to reserve a TCP/UDP localhost port pair")
    }
    fn server(name: &str, address: SocketAddr) -> String {
        format!("  {name}:\n    mode: server\n    auth_key: '{KEY}'\n    listen: '{address}'\n")
    }

    #[tokio::test]
    async fn repeated_rejected_preparation_releases_candidate_only_tcp_udp_sockets() {
        timeout(Duration::from_secs(10), async {
            let files = tempfile::tempdir().unwrap();
            let path = files.path().join("service.yml");
            let current = port();
            let added = port();
            let udp = std::net::UdpSocket::bind("127.0.0.1:0")
                .unwrap()
                .local_addr()
                .unwrap();
            let occupied = TcpListener::bind("127.0.0.1:0").await.unwrap();
            let source = format!("instances:\n{}", server("aaa-current", current));
            let child = CancellationToken::new();
            let mut supervisor = Supervisor::default();
            supervisor
                .apply(Candidate::parse(path.clone(), source.clone()).await.unwrap(), &child)
                .await
                .unwrap();
            let current_task = supervisor.instances["aaa-current"].task.as_ref().unwrap().id();
            let rejected = format!(
                "{source}{}    forwards:\n      - protocol: udp\n        listen: '{udp}'\n        target: reverse\n{}",
                server("bbb-candidate", added),
                server("zzz-occupied", occupied.local_addr().unwrap()),
            );
            for _ in 0..16 {
                let candidate = Candidate::parse(path.clone(), rejected.clone()).await.unwrap();
                assert!(supervisor.apply(candidate, &child).await.is_err());
                // A leaked pool Arc or prepared runtime would keep one of these bound.
                let tcp_probe = TcpListener::bind(added).await.unwrap();
                let udp_probe = UdpSocket::bind(udp).await.unwrap();
                drop((tcp_probe, udp_probe));
                assert_eq!(supervisor.instances.len(), 1);
                assert_eq!(
                    supervisor.instances["aaa-current"].task.as_ref().unwrap().id(),
                    current_task,
                );
                assert!(!supervisor.instances["aaa-current"].cancel.is_cancelled());
            }
            supervisor.stop().await;
            TcpListener::bind(current).await.unwrap();
        })
        .await
        .unwrap();
    }

    #[tokio::test]
    async fn watchdog_restart_uses_last_accepted_tls_and_leaves_other_instance_running() {
        timeout(Duration::from_secs(10), async {
            let files = tempfile::tempdir().unwrap();
            let path = files.path().join("service.yml");
            let certificate = files.path().join("cert.pem");
            let key = files.path().join("key.pem");
            let trust = files.path().join("trust.pem");
            let generated = rcgen::generate_simple_self_signed(vec!["localhost".into()]).unwrap();
            std::fs::write(&certificate, generated.cert.pem()).unwrap();
            std::fs::write(&trust, generated.cert.pem()).unwrap();
            std::fs::write(&key, generated.signing_key.serialize_pem()).unwrap();
            let tls_address = port();
            let other_address = port();
            let source = format!(
                "instances:\n{}    tls:\n      cert: cert.pem\n      key: key.pem\n{}",
                server("alpha", tls_address),
                server("bravo", other_address),
            );
            let child = CancellationToken::new();
            let mut supervisor = Supervisor::default();
            supervisor
                .apply(
                    Candidate::parse(path.clone(), source.clone())
                        .await
                        .unwrap(),
                    &child,
                )
                .await
                .unwrap();
            let tls_config =
                crate::tls::client_config(Some(&trust), crate::Protocol::Http1).unwrap();
            let connector = tokio_rustls::TlsConnector::from(tls_config);
            let probe = || async {
                let stream = TcpStream::connect(tls_address).await.unwrap();
                let name = rustls::pki_types::ServerName::try_from("localhost").unwrap();
                let tls = connector.connect(name, stream).await.unwrap();
                assert_eq!(
                    tls.get_ref().1.peer_certificates().unwrap()[0].as_ref(),
                    generated.cert.der().as_ref(),
                );
            };
            probe().await;
            let original_tls_task = supervisor.instances["alpha"].task.as_ref().unwrap().id();
            let untouched_task = supervisor.instances["bravo"].task.as_ref().unwrap().id();
            // Reject bad material first, then simulate an unrelated instance task crash.
            std::fs::write(&certificate, "invalid PEM from an incomplete rotation").unwrap();
            let invalid = Candidate::parse(path, source).await.unwrap();
            assert!(supervisor.apply(invalid, &child).await.is_err());
            supervisor.instances["alpha"].task.as_ref().unwrap().abort();
            while !supervisor.instances["alpha"]
                .task
                .as_ref()
                .unwrap()
                .is_finished()
            {
                tokio::task::yield_now().await;
            }
            supervisor.supervise(&child).await;
            assert!(supervisor.instances["alpha"].task.is_none());
            assert_eq!(supervisor.instances["alpha"].retry_secs, 2);
            // Advance only this test's retry deadline without sleeping through backoff.
            supervisor.instances.get_mut("alpha").unwrap().retry_at = Instant::now();
            supervisor.supervise(&child).await;
            assert_ne!(
                supervisor.instances["alpha"].task.as_ref().unwrap().id(),
                original_tls_task,
            );
            assert_eq!(
                supervisor.instances["bravo"].task.as_ref().unwrap().id(),
                untouched_task,
            );
            assert!(!supervisor.instances["bravo"].cancel.is_cancelled());
            // No valid certificate exists at its configured path any more: this can
            // succeed only when the restart uses the last accepted in-memory TLS.
            probe().await;
            supervisor.stop().await;
            TcpListener::bind(tls_address).await.unwrap();
            TcpListener::bind(other_address).await.unwrap();
        })
        .await
        .unwrap();
    }

    #[tokio::test]
    async fn tls_fingerprint_and_prepared_server_client_use_the_same_snapshot() {
        timeout(Duration::from_secs(10), async {
            let files = tempfile::tempdir().unwrap();
            let path = files.path().join("service.yml");
            let cert = files.path().join("cert.pem");
            let key = files.path().join("key.pem");
            let ca = files.path().join("ca.pem");
            let a = rcgen::generate_simple_self_signed(vec!["localhost".into()]).unwrap();
            let b = rcgen::generate_simple_self_signed(vec!["localhost".into()]).unwrap();
            let replace = |material: &rcgen::CertifiedKey<rcgen::KeyPair>| {
                std::fs::write(&cert, material.cert.pem()).unwrap();
                std::fs::write(&key, material.signing_key.serialize_pem()).unwrap();
                std::fs::write(&ca, material.cert.pem()).unwrap();
            };
            replace(&a);
            let address = port();
            let source = format!(
                "instances:\n{}    tls:\n      cert: cert.pem\n      key: key.pem\n  client:\n    mode: client\n    auth_key: '{KEY}'\n    server: 'https://localhost:{}/tunnel'\n    tls:\n      ca_cert: ca.pem\n",
                server("server", address), address.port(),
            );
            let mut candidate = Candidate::parse(path, source).await.unwrap();
            // Reproduce A -> B -> A around the transport preparation boundary.
            // The former path-based TLS constructors loaded B but recorded A.
            replace(&b);
            assert!(candidate.verify_resources().await.is_err());
            let mut sockets = SocketPool::default();
            let prepared_server = Prepared::from_resource_snapshot(
                candidate.config.instances["server"].clone(),
                candidate.snapshots.remove("server").unwrap(),
                &mut sockets,
            ).await.unwrap();
            let prepared_client = Prepared::from_resource_snapshot(
                candidate.config.instances["client"].clone(),
                candidate.snapshots.remove("client").unwrap(),
                &mut sockets,
            ).await.unwrap();
            replace(&a);
            candidate.verify_resources().await.unwrap();

            let shutdown = CancellationToken::new();
            let _guard = shutdown.clone().drop_guard();
            let worker = tokio::spawn(prepared_server.run(shutdown.clone()));
            let connector = tokio_rustls::TlsConnector::from(
                crate::tls::client_config(Some(&ca), crate::Protocol::Http1).unwrap(),
            );
            let tcp = TcpStream::connect(address).await.unwrap();
            let name = rustls::pki_types::ServerName::try_from("localhost").unwrap();
            let tls = connector.connect(name, tcp).await.unwrap();
            assert_eq!(
                tls.get_ref().1.peer_certificates().unwrap()[0].as_ref(),
                a.cert.der().as_ref(),
            );
            drop(tls);
            let TransportTemplate::Client(client) = prepared_client.template() else {
                panic!("expected client transport");
            };
            // Connecting to A also proves the client retained snapshot CA A,
            // rather than reading CA B during transport preparation.
            let tunnel = client.connect().await.unwrap();
            drop(tunnel);
            client.close();
            shutdown.cancel();
            worker.await.unwrap().unwrap();
        }).await.unwrap();
    }

    #[tokio::test]
    async fn auth_fingerprint_http_gate_and_hmac_use_one_snapshot() {
        timeout(Duration::from_secs(15), async {
            let files = tempfile::tempdir().unwrap();
            let path = files.path().join("service.yml");
            let secret = files.path().join("shared.key");
            let replacement = "replacement-secret-0123456789abcdef";
            for protocol in ["websocket", "http1", "http2"] {
                std::fs::write(&secret, KEY).unwrap();
                let address = port();
                let source = format!(
                    "instances:\n  server:\n    mode: server\n    listen: '{address}'\n    auth_key_file: shared.key\n    tunnel_protocol: {protocol}\n  client:\n    mode: client\n    server: 'http://{address}/tunnel'\n    auth_key_file: shared.key\n    tunnel_protocol: {protocol}\n"
                );
                let mut candidate = Candidate::parse(path.clone(), source).await.unwrap();
                assert_eq!(candidate.config.instances["server"].auth_key, KEY);
                assert_eq!(candidate.config.instances["client"].auth_key, KEY);
                std::fs::write(&secret, replacement).unwrap();
                assert!(candidate.verify_resources().await.is_err());
                let mut sockets = SocketPool::default();
                let server = Prepared::from_resource_snapshot(
                    candidate.config.instances["server"].clone(),
                    candidate.snapshots.remove("server").unwrap(), &mut sockets,
                ).await.unwrap();
                let client = Prepared::from_resource_snapshot(
                    candidate.config.instances["client"].clone(),
                    candidate.snapshots.remove("client").unwrap(), &mut sockets,
                ).await.unwrap();
                std::fs::write(&secret, KEY).unwrap();
                candidate.verify_resources().await.unwrap();
                // No startup path may reread a different key after preparation.
                std::fs::write(&secret, replacement).unwrap();
                let shutdown = CancellationToken::new();
                let _guard = shutdown.clone().drop_guard();
                let worker = tokio::spawn(server.run(shutdown.clone()));
                let TransportTemplate::Client(client) = client.template() else { panic!("client template"); };
                let mut tunnel = client.connect().await.unwrap();
                crate::wire::authenticate(&mut tunnel.io, KEY, false).await.unwrap();
                drop(tunnel);
                client.close();
                shutdown.cancel();
                worker.await.unwrap().unwrap();
            }
        }).await.unwrap();
    }

    #[tokio::test]
    async fn watchdog_restart_keeps_accepted_auth_key_when_file_is_invalid() {
        timeout(Duration::from_secs(10), async {
            let files = tempfile::tempdir().unwrap();
            let path = files.path().join("service.yml");
            let secret = files.path().join("shared.key");
            std::fs::write(&secret, KEY).unwrap();
            let address = port();
            let source = format!(
                "instances:\n  alpha:\n    mode: server\n    listen: '{address}'\n    auth_key_file: shared.key\n{}",
                server("bravo", port()),
            );
            let shutdown = CancellationToken::new();
            let _guard = shutdown.clone().drop_guard();
            let mut supervisor = Supervisor::default();
            supervisor.apply(Candidate::parse(path.clone(), source.clone()).await.unwrap(), &shutdown).await.unwrap();
            let unchanged = supervisor.instances["bravo"].task.as_ref().unwrap().id();
            std::fs::write(&secret, "invalid").unwrap();
            assert!(Candidate::parse(path, source).await.is_err());
            supervisor.instances["alpha"].task.as_ref().unwrap().abort();
            while !supervisor.instances["alpha"].task.as_ref().unwrap().is_finished() {
                tokio::task::yield_now().await;
            }
            supervisor.supervise(&shutdown).await;
            supervisor.instances.get_mut("alpha").unwrap().retry_at = Instant::now();
            supervisor.supervise(&shutdown).await;
            assert_eq!(supervisor.instances["bravo"].task.as_ref().unwrap().id(), unchanged);
            assert_eq!(supervisor.instances["alpha"].config.auth_key, KEY);
            let mut config = crate::client::ClientConfig::new(format!("http://{address}/tunnel"));
            config.transport = crate::TransportMode::Stream;
            config.tunnel_transport = crate::TunnelTransport::Ws;
            config.token = Some(crate::wire::gate_key(KEY));
            let client = crate::client::Client::new(config).unwrap();
            let mut tunnel = client.connect().await.unwrap();
            crate::wire::authenticate(&mut tunnel.io, KEY, false).await.unwrap();
            drop(tunnel);
            client.close();
            supervisor.stop().await;
        }).await.unwrap();
    }

    #[tokio::test]
    async fn cancelled_startup_is_successful_and_leaves_no_listener() {
        let files = tempfile::tempdir().unwrap();
        let path = files.path().join("service.yml");
        let address = port();
        std::fs::write(&path, format!("instances:\n{}", server("server", address))).unwrap();
        let shutdown = CancellationToken::new();
        shutdown.cancel();
        timeout(Duration::from_secs(2), run(path, shutdown))
            .await
            .unwrap()
            .unwrap();
        TcpListener::bind(address).await.unwrap();
    }
}
