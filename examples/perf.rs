//! Black-box benchmark of the current YAML-configured executable, with a direct TCP control.
//! The optional TCP link emulator pipelines bytes with shared per-direction pacing;
//! it does not emulate TCP congestion control, packet loss, or TCP handshakes.
//! WebTransport uses a separate bounded UDP packet relay, retaining real QUIC
//! congestion control and allowing packet loss. Neither model replaces WAN tests.
use std::{
    fs::{self, File, OpenOptions},
    io::Write,
    net::SocketAddr,
    path::{Path, PathBuf},
    process::{Child, Command},
    sync::{Arc, Mutex},
    time::Duration,
};

use anyhow::{Context, Result, ensure};
use clap::Parser;
use tokio::{
    io::{AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt},
    net::{TcpListener, TcpStream},
    sync::{Barrier, OwnedSemaphorePermit, Semaphore, mpsc},
    task::JoinSet,
    time::{Instant, sleep, sleep_until, timeout},
};
use tokio_util::sync::CancellationToken;

#[path = "../tests/support/nginx.rs"]
mod nginx_support;
#[path = "support/udp_link.rs"]
mod udp_link;

#[derive(Parser)]
struct Args {
    #[arg(long, default_value = "target/release")]
    binary_dir: PathBuf,
    /// Override the tunnel protocol; otherwise the HTTP version follows each mode.
    #[arg(long, value_parser = ["auto", "webtransport", "websocket", "http2", "http1"])]
    tunnel_protocol: Option<String>,
    /// Measure server-side listeners forwarding to client targets.
    #[arg(long)]
    reverse: bool,
    #[arg(long)]
    output: PathBuf,
    #[arg(long, default_value = "run")]
    label: String,
    #[arg(long, default_value = "0")]
    rtt_ms: u64,
    /// Shared capacity in each direction, 0 = unlimited.
    #[arg(long, default_value = "0")]
    bandwidth_mbps: u64,
    /// QUIC packet loss per direction in parts per million (10000 = 1%).
    #[arg(long, default_value = "0", value_parser = clap::value_parser!(u32).range(0..=100000))]
    quic_loss_ppm: u32,
    #[arg(long, default_value = "1500")]
    duration_ms: u64,
    #[arg(long, default_value = "3")]
    repeats: usize,
    #[arg(
        long,
        value_delimiter = ',',
        default_value = "direct,http1,http2,https1,https2"
    )]
    modes: Vec<String>,
    #[arg(
        long,
        value_delimiter = ',',
        default_value = "latency,upload,download,duplex,parallel,mixed"
    )]
    workloads: Vec<String>,
    #[arg(long, default_value = "8")]
    parallel: usize,
    #[arg(long, default_value = "30")]
    samples: usize,
    /// Override the worker count of the two CLI processes, for experiments.
    #[arg(long)]
    workers: Option<usize>,
    /// Override the TCP forwarding buffer for tuning experiments.
    #[arg(long, value_parser = clap::value_parser!(u32).range(1024..=1048576))]
    buffer_size: Option<u32>,
    /// Override both Nginx proxy buffer sizes for tuning experiments.
    #[arg(long, requires = "nginx", value_parser = clap::value_parser!(u32).range(4096..=1048576))]
    nginx_buffer_size: Option<u32>,
    /// Add two real Nginx proxy hops with path rewriting.
    #[arg(long)]
    nginx: Option<PathBuf>,
}

struct Process(Child);
impl Drop for Process {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

struct Fixture {
    address: SocketAddr,
    shutdown: CancellationToken,
    tasks: JoinSet<()>,
    processes: Vec<Process>,
    proxies: Vec<nginx_support::Nginx>,
    _files: tempfile::TempDir,
}
impl Drop for Fixture {
    fn drop(&mut self) {
        self.shutdown.cancel();
    }
}

#[derive(Clone)]
struct Link {
    delay: Duration,
    bytes_per_second: f64,
    next: Arc<Mutex<Instant>>,
    queued_bytes: Arc<Semaphore>,
}
impl Link {
    fn schedule(&self, bytes: usize) -> Instant {
        let now = Instant::now();
        if self.bytes_per_second == 0.0 {
            return now + self.delay;
        }
        let mut next = self.next.lock().unwrap();
        *next = (*next).max(now) + Duration::from_secs_f64(bytes as f64 / self.bytes_per_second);
        *next + self.delay
    }
}

async fn pipe<R: AsyncRead + Unpin, W: AsyncWrite + Unpin>(
    mut read: R,
    mut write: W,
    link: Link,
) -> Result<()> {
    // The queue is shared across ALL sockets in a direction, so HTTP/1 and
    // multiplexed HTTP/2 have identical aggregate link capacity and queue depth.
    let (send, mut receive) = mpsc::channel::<(Instant, Vec<u8>, OwnedSemaphorePermit)>(128);
    let producer = async {
        let mut buffer = vec![0u8; 64 * 1024];
        loop {
            let count = read.read(&mut buffer).await?;
            if count == 0 {
                break;
            }
            let permit = link
                .queued_bytes
                .clone()
                .acquire_many_owned(count as u32)
                .await?;
            let deadline = link.schedule(count);
            send.send((deadline, buffer[..count].to_vec(), permit))
                .await
                .context("link receiver closed")?;
        }
        drop(send);
        Ok::<_, anyhow::Error>(())
    };
    let consumer = async {
        while let Some((deadline, bytes, _permit)) = receive.recv().await {
            if deadline > Instant::now() {
                sleep_until(deadline).await;
            }
            write.write_all(&bytes).await?;
        }
        write.shutdown().await?;
        Ok::<_, anyhow::Error>(())
    };
    tokio::try_join!(producer, consumer)?;
    Ok(())
}

async fn target(mut stream: TcpStream) -> Result<()> {
    stream.set_nodelay(true)?;
    let mode = stream.read_u8().await?;
    let millis = stream.read_u64().await?;
    stream.write_u8(1).await?;
    if mode == b'E' {
        let (mut read, mut write) = stream.into_split();
        tokio::io::copy(&mut read, &mut write).await?;
        write.shutdown().await?;
        return Ok(());
    }
    ensure!(stream.read_u8().await? == 1, "bad start marker");
    let (mut read, mut write) = stream.into_split();
    match mode {
        b'U' => {
            let count = drain(&mut read).await?;
            write.write_u64(count).await?;
            write.shutdown().await?;
        }
        b'D' => {
            send_for(&mut write, Duration::from_millis(millis)).await?;
        }
        b'X' => {
            tokio::try_join!(
                async { send_for(&mut write, Duration::from_millis(millis)).await },
                async { drain(&mut read).await }
            )?;
        }
        _ => anyhow::bail!("unknown target operation"),
    }
    Ok(())
}

async fn send_for<W: AsyncWrite + Unpin>(write: &mut W, duration: Duration) -> Result<u64> {
    let block = [0x5au8; 64 * 1024];
    let deadline = Instant::now() + duration;
    let mut bytes = 0;
    while Instant::now() < deadline {
        write.write_all(&block).await?;
        bytes += block.len() as u64;
        if bytes % (256 * 1024) == 0 {
            tokio::task::yield_now().await;
        }
    }
    write.shutdown().await?;
    Ok(bytes)
}

async fn drain<R: AsyncRead + Unpin>(read: &mut R) -> Result<u64> {
    let mut buffer = [0u8; 64 * 1024];
    let mut bytes = 0;
    let mut since_yield = 0;
    loop {
        let count = read.read(&mut buffer).await?;
        if count == 0 {
            return Ok(bytes);
        }
        bytes += count as u64;
        since_yield += count;
        if since_yield >= 256 * 1024 {
            tokio::task::yield_now().await;
            since_yield = 0;
        }
    }
}

fn available_port() -> Result<u16> {
    Ok(std::net::TcpListener::bind("127.0.0.1:0")?
        .local_addr()?
        .port())
}

async fn start(command: &mut Command, log: &Path, marker: &str) -> Result<Process> {
    let log_file = File::create(log)?;
    command
        .stdout(log_file.try_clone()?)
        .stderr(log_file)
        .env("RUST_LOG", "info");
    let mut process = Process(command.spawn().context("start release CLI")?);
    timeout(Duration::from_secs(10), async {
        loop {
            ensure!(process.0.try_wait()?.is_none(), "CLI exited during startup");
            if fs::read_to_string(log)?.contains(marker) {
                return Ok::<_, anyhow::Error>(());
            }
            sleep(Duration::from_millis(5)).await;
        }
    })
    .await
    .context("CLI startup timed out")??;
    Ok(process)
}

impl Fixture {
    async fn new(args: &Args, mode: &str, repeat: usize) -> Result<Self> {
        let tunnel_protocol = args
            .tunnel_protocol
            .as_deref()
            .unwrap_or(if mode.ends_with('1') {
                "http1"
            } else {
                "http2"
            });
        if tunnel_protocol == "webtransport" && mode != "direct" {
            ensure!(
                mode.starts_with("https"),
                "WebTransport benchmark requires an HTTPS mode"
            );
            ensure!(
                args.nginx.is_none(),
                "Nginx HTTP proxy cannot carry WebTransport"
            );
        }
        let server_protocol =
            if args.nginx.is_some() && matches!(tunnel_protocol, "http1" | "http2") {
                "http1"
            } else {
                tunnel_protocol
            };
        let files = tempfile::tempdir()?;
        let shutdown = CancellationToken::new();
        let mut tasks = JoinSet::new();
        let target_listener = TcpListener::bind("127.0.0.1:0").await?;
        let target_address = target_listener.local_addr()?;
        let cancel = shutdown.clone();
        tasks.spawn(async move {
            let mut children = JoinSet::new();
            loop {
                tokio::select! {
                    _ = cancel.cancelled() => break,
                    Some(_) = children.join_next(), if !children.is_empty() => {},
                    accepted = target_listener.accept() => {
                        if let Ok((stream, _)) = accepted { children.spawn(target(stream)); }
                    }
                }
            }
        });
        let tls = mode.starts_with("https");
        let h1 = mode.ends_with('1');
        let mut processes = Vec::new();
        let mut proxies = Vec::new();
        let mut remote = target_address;
        let reverse_address = SocketAddr::from(([127, 0, 0, 1], available_port()?));
        let cert = files.path().join("cert.pem");
        let key = files.path().join("key.pem");
        if mode != "direct" {
            remote = SocketAddr::from(([127, 0, 0, 1], available_port()?));
            if tls {
                let generated = rcgen::generate_simple_self_signed(vec![
                    "localhost".into(),
                    "127.0.0.1".into(),
                ])?;
                fs::write(&cert, generated.cert.pem())?;
                fs::write(&key, generated.signing_key.serialize_pem())?;
            }
            let config_path = files.path().join("server.yml");
            let mut config = serde_json::json!({
                "mode": "server",
                "tunnel_protocol": server_protocol,
                "auth_key": "benchmark-only-0123456789abcdef0123456789",
                "listen": remote.to_string(),
            });
            if tls && args.nginx.is_none() {
                config["tls"] = serde_json::json!({ "cert": cert, "key": key });
            }
            if let Some(size) = args.buffer_size {
                config["tuning"] = serde_json::json!({ "buffer_size": size });
            }
            if args.reverse {
                config["forwards"] = serde_json::json!([
                    { "listen": reverse_address.to_string(), "target": "bench" }
                ]);
            } else {
                config["targets"] = serde_json::json!({
                    "bench": { "address": target_address.to_string() }
                });
            }
            fs::write(&config_path, serde_yaml_ng::to_string(&config)?)?;
            let mut command = Command::new(args.binary_dir.join("tcpudp-http-tunnel"));
            command.arg("--config").arg(config_path);
            if let Some(workers) = args.workers {
                command.env("TOKIO_WORKER_THREADS", workers.to_string());
            }
            processes.push(
                start(
                    &mut command,
                    &args
                        .output
                        .with_extension(format!("{mode}.{repeat}.server.log")),
                    if server_protocol == "webtransport" {
                        "WebTransport UDP listener ready"
                    } else {
                        "tunnel server listening"
                    },
                )
                .await?,
            );
        }
        if mode != "direct"
            && let Some(binary) = &args.nginx
        {
            let (inner, inner_address) = nginx_support::Hop {
                binary,
                directory: files.path(),
                name: "inner",
                upstream: remote,
                route: "/relay",
                upstream_route: "/tunnel",
                tls: None,
                http2: false,
            }
            .start_tuned(3600, None, args.nginx_buffer_size.map(|size| size as usize))
            .await?;
            let (outer, outer_address) = nginx_support::Hop {
                binary,
                directory: files.path(),
                name: "outer",
                upstream: inner_address,
                route: "/edge/tcp",
                upstream_route: "/relay",
                tls: tls.then_some((cert.as_path(), key.as_path())),
                http2: !h1,
            }
            .start_tuned(3600, None, args.nginx_buffer_size.map(|size| size as usize))
            .await?;
            proxies.extend([inner, outer]);
            remote = outer_address;
        }
        if tunnel_protocol == "webtransport"
            && mode != "direct"
            && (args.rtt_ms != 0 || args.bandwidth_mbps != 0 || args.quic_loss_ppm != 0)
        {
            remote = udp_link::start(
                remote,
                udp_link::Settings {
                    rtt_ms: args.rtt_ms,
                    bandwidth_mbps: args.bandwidth_mbps,
                    loss_ppm: args.quic_loss_ppm,
                },
                shutdown.clone(),
                &mut tasks,
            )
            .await?;
        } else if args.rtt_ms != 0 || args.bandwidth_mbps != 0 {
            let listener = TcpListener::bind("127.0.0.1:0").await?;
            let destination = remote;
            remote = listener.local_addr()?;
            let up = Link {
                delay: Duration::from_secs_f64(args.rtt_ms as f64 / 2000.0),
                bytes_per_second: args.bandwidth_mbps as f64 * 1e6 / 8.0,
                next: Arc::new(Mutex::new(Instant::now())),
                queued_bytes: Arc::new(Semaphore::new(8 * 1024 * 1024)),
            };
            let down = Link {
                next: Arc::new(Mutex::new(Instant::now())),
                queued_bytes: Arc::new(Semaphore::new(8 * 1024 * 1024)),
                ..up.clone()
            };
            let cancel = shutdown.clone();
            tasks.spawn(async move {
                let mut children = JoinSet::new();
                loop {
                    tokio::select! {
                        _ = cancel.cancelled() => break,
                        Some(_) = children.join_next(), if !children.is_empty() => {},
                        accepted = listener.accept() => {
                            if let Ok((incoming, _)) = accepted {
                                let (up, down) = (up.clone(), down.clone());
                                children.spawn(async move {
                                    let outgoing = TcpStream::connect(destination).await?;
                                    incoming.set_nodelay(true)?;
                                    outgoing.set_nodelay(true)?;
                                    let (ir, iw) = incoming.into_split();
                                    let (or, ow) = outgoing.into_split();
                                    tokio::try_join!(pipe(ir, ow, up), pipe(or, iw, down))?;
                                    Ok::<_, anyhow::Error>(())
                                });
                            }
                        }
                    }
                }
            });
        }
        let mut address = remote;
        if mode != "direct" {
            address = SocketAddr::from(([127, 0, 0, 1], available_port()?));
            let scheme = if tls { "https" } else { "http" };
            let route = if args.nginx.is_some() {
                "/edge/tcp?route=benchmark"
            } else {
                "/tunnel"
            };
            let config_path = files.path().join("client.yml");
            let mut config = serde_json::json!({
                "mode": "client",
                "tunnel_protocol": tunnel_protocol,
                "auth_key": "benchmark-only-0123456789abcdef0123456789",
                "server": format!("{scheme}://{remote}{route}"),
            });
            if tls {
                config["tls"] = serde_json::json!({ "ca_cert": cert });
            }
            if let Some(size) = args.buffer_size {
                config["tuning"] = serde_json::json!({ "buffer_size": size });
            }
            if args.reverse {
                config["targets"] = serde_json::json!({
                    "bench": { "address": target_address.to_string() }
                });
                address = reverse_address;
            } else {
                config["forwards"] = serde_json::json!([
                    { "listen": address.to_string(), "target": "bench" }
                ]);
            }
            fs::write(&config_path, serde_yaml_ng::to_string(&config)?)?;
            let mut command = Command::new(args.binary_dir.join("tcpudp-http-tunnel"));
            command.arg("--config").arg(config_path);
            if let Some(workers) = args.workers {
                command.env("TOKIO_WORKER_THREADS", workers.to_string());
            }
            processes.push(
                start(
                    &mut command,
                    &args
                        .output
                        .with_extension(format!("{mode}.{repeat}.client.log")),
                    "authenticated server connected",
                )
                .await?,
            );
        }
        Ok(Self {
            address,
            shutdown,
            tasks,
            processes,
            proxies,
            _files: files,
        })
    }

    async fn stop(mut self) {
        self.shutdown.cancel();
        self.tasks.abort_all();
        while self.tasks.join_next().await.is_some() {}
        self.processes.clear();
        self.proxies.clear();
    }

    fn usage(&self) -> (f64, u64) {
        let mut cpu = 0.0;
        let mut rss = 0;
        for pid in self
            .processes
            .iter()
            .map(|c| c.0.id())
            .chain(self.proxies.iter().map(|c| c.0.id()))
        {
            if let Ok(output) = Command::new("ps")
                .args(["-p", &pid.to_string(), "-o", "time=,rss="])
                .output()
            {
                let text = String::from_utf8_lossy(&output.stdout);
                let mut fields = text.split_whitespace();
                if let Some(time) = fields.next() {
                    cpu += time.split(':').fold(0.0, |total, part| {
                        total * 60.0 + part.parse::<f64>().unwrap_or(0.0)
                    });
                }
                rss += fields
                    .next()
                    .and_then(|value| value.parse::<u64>().ok())
                    .unwrap_or(0);
            }
        }
        (cpu, rss)
    }
}

async fn prepare(address: SocketAddr, operation: u8, duration: Duration) -> Result<TcpStream> {
    let mut stream = TcpStream::connect(address).await?;
    stream.set_nodelay(true)?;
    let mut header = [0u8; 9];
    header[0] = operation;
    header[1..].copy_from_slice(&(duration.as_millis() as u64).to_be_bytes());
    stream.write_all(&header).await?;
    ensure!(stream.read_u8().await? == 1, "bad ready marker");
    Ok(stream)
}

async fn rtt(stream: &mut TcpStream, size: usize) -> Result<f64> {
    let payload = vec![0x5a; size];
    let mut echoed = vec![0; size];
    let started = Instant::now();
    stream.write_all(&payload).await?;
    stream.read_exact(&mut echoed).await?;
    let elapsed = started.elapsed().as_secs_f64() * 1000.0;
    ensure!(echoed == payload, "echo data mismatch");
    Ok(elapsed)
}

fn percentile(values: &[f64], fraction: f64) -> f64 {
    if values.is_empty() {
        return 0.0;
    }
    let mut sorted = values.to_vec();
    sorted.sort_by(f64::total_cmp);
    sorted[((sorted.len() - 1) as f64 * fraction).ceil() as usize]
}

async fn transfer(
    mut stream: TcpStream,
    operation: u8,
    duration: Duration,
    barrier: Arc<Barrier>,
) -> Result<(u64, u64)> {
    barrier.wait().await;
    stream.write_u8(1).await?;
    let (mut read, mut write) = stream.into_split();
    match operation {
        b'U' => {
            let bytes = send_for(&mut write, duration).await?;
            let acknowledged = read.read_u64().await?;
            ensure!(bytes == acknowledged, "upload byte count mismatch");
            Ok((bytes, 0))
        }
        b'D' => {
            write.shutdown().await?;
            let bytes = drain(&mut read).await?;
            Ok((0, bytes))
        }
        b'X' => {
            let (up, down) = tokio::try_join!(send_for(&mut write, duration), async {
                drain(&mut read).await
            })?;
            Ok((up, down))
        }
        _ => unreachable!(),
    }
}

struct Row<'a> {
    workload: &'a str,
    connections: usize,
    samples: Vec<f64>,
    up: u64,
    down: u64,
    seconds: f64,
    cpu: f64,
    rss: u64,
}
fn emit(output: &mut File, args: &Args, mode: &str, repeat: usize, row: Row<'_>) -> Result<()> {
    let mbps = (row.up + row.down) as f64 * 8.0 / row.seconds.max(1e-9) / 1e6;
    writeln!(
        output,
        "{},{},{},{},{},{},{},{},{:.6},{:.6},{:.6},{},{},{:.6},{:.3},{:.3},{},{},{},{}",
        args.label,
        mode,
        args.rtt_ms,
        args.bandwidth_mbps,
        repeat,
        row.workload,
        row.connections,
        row.samples.len(),
        percentile(&row.samples, 0.5),
        percentile(&row.samples, 0.95),
        percentile(&row.samples, 0.99),
        row.up,
        row.down,
        row.seconds,
        mbps,
        row.cpu / row.seconds.max(1e-9),
        row.rss,
        args.tunnel_protocol.as_deref().unwrap_or("by-mode"),
        args.reverse,
        args.quic_loss_ppm
    )?;
    output.flush()?;
    eprintln!(
        "{} {} rtt={} rate={} repeat={} {}: p50={:.3}ms p95={:.3}ms {:.1}Mbps CPU={:.2} cores RSS={:.1}MiB",
        args.label,
        mode,
        args.rtt_ms,
        args.bandwidth_mbps,
        repeat,
        row.workload,
        percentile(&row.samples, 0.5),
        percentile(&row.samples, 0.95),
        mbps,
        row.cpu / row.seconds.max(1e-9),
        row.rss as f64 / 1024.0
    );
    Ok(())
}

async fn measure(args: &Args, mode: &str, repeat: usize, output: &mut File) -> Result<()> {
    let fixture = Fixture::new(args, mode, repeat).await?;
    let duration = Duration::from_millis(args.duration_ms);
    let started = Instant::now();
    let mut echo = prepare(fixture.address, b'E', duration).await?;
    emit(
        output,
        args,
        mode,
        repeat,
        Row {
            workload: "cold_ready",
            connections: 1,
            samples: vec![started.elapsed().as_secs_f64() * 1000.0],
            up: 0,
            down: 0,
            seconds: 0.0,
            cpu: 0.0,
            rss: 0,
        },
    )?;
    if args.workloads.iter().any(|w| w == "latency") {
        for size in [64, 16 * 1024] {
            for _ in 0..5 {
                rtt(&mut echo, size).await?;
            }
            let mut samples = Vec::new();
            for _ in 0..args.samples {
                samples.push(rtt(&mut echo, size).await?);
            }
            emit(
                output,
                args,
                mode,
                repeat,
                Row {
                    workload: if size == 64 { "rtt_64b" } else { "rtt_16k" },
                    connections: 1,
                    samples,
                    up: 0,
                    down: 0,
                    seconds: 0.0,
                    cpu: 0.0,
                    rss: 0,
                },
            )?;
        }
        let mut samples = Vec::new();
        for _ in 0..args.samples.min(10) {
            let started = Instant::now();
            let connection = prepare(fixture.address, b'E', duration).await?;
            samples.push(started.elapsed().as_secs_f64() * 1000.0);
            drop(connection);
        }
        emit(
            output,
            args,
            mode,
            repeat,
            Row {
                workload: "warm_ready",
                connections: 1,
                samples,
                up: 0,
                down: 0,
                seconds: 0.0,
                cpu: 0.0,
                rss: 0,
            },
        )?;
    }
    for workload in &args.workloads {
        if workload == "latency" {
            continue;
        }
        if workload == "slowreader" {
            let mut stalled = prepare(fixture.address, b'D', Duration::from_secs(60)).await?;
            stalled.write_u8(1).await?;
            sleep(Duration::from_millis(300)).await;
            let mut samples = Vec::new();
            for _ in 0..args.samples {
                samples.push(
                    timeout(Duration::from_secs(3), rtt(&mut echo, 64))
                        .await
                        .context("a stalled reader blocked another stream")??,
                );
            }
            let usage = fixture.usage();
            emit(
                output,
                args,
                mode,
                repeat,
                Row {
                    workload,
                    connections: 2,
                    samples,
                    up: 0,
                    down: 0,
                    seconds: 0.0,
                    cpu: 0.0,
                    rss: usage.1,
                },
            )?;
            drop(stalled);
            continue;
        }
        let (operation, concurrency, mixed) = match workload.as_str() {
            "upload" => (b'U', 1, false),
            "download" => (b'D', 1, false),
            "duplex" => (b'X', 1, false),
            "parallel" => (b'D', args.parallel, false),
            "mixed" => (b'D', args.parallel, true),
            _ => anyhow::bail!("unknown workload: {workload}"),
        };
        let barrier = Arc::new(Barrier::new(concurrency + 1));
        let mut tasks = JoinSet::new();
        for _ in 0..concurrency {
            let stream = timeout(
                Duration::from_secs(30),
                prepare(fixture.address, operation, duration),
            )
            .await
            .with_context(|| format!("{workload}: prepare timed out"))??;
            tasks.spawn(transfer(stream, operation, duration, barrier.clone()));
        }
        let before = fixture.usage();
        let started = Instant::now();
        barrier.wait().await;
        let mut samples = Vec::new();
        if mixed {
            while started.elapsed() < duration {
                samples.push(
                    timeout(Duration::from_secs(30), rtt(&mut echo, 64))
                        .await
                        .context("mixed: echo timed out under load")??,
                );
            }
        }
        let (mut up, mut down) = (0, 0);
        while let Some(result) = timeout(Duration::from_secs(30), tasks.join_next())
            .await
            .with_context(|| format!("{workload}: data did not drain within 30 seconds"))?
        {
            let (u, d) = result??;
            up += u;
            down += d;
        }
        let seconds = started.elapsed().as_secs_f64();
        let after = fixture.usage();
        emit(
            output,
            args,
            mode,
            repeat,
            Row {
                workload,
                connections: concurrency,
                samples,
                up,
                down,
                seconds,
                cpu: (after.0 - before.0).max(0.0),
                rss: after.1,
            },
        )?;
        sleep(Duration::from_millis(args.rtt_ms + 30)).await;
    }
    drop(echo);
    fixture.stop().await;
    Ok(())
}

#[tokio::main(worker_threads = 4)]
async fn main() -> Result<()> {
    let args = Args::parse();
    ensure!(
        args.quic_loss_ppm == 0
            || (args.tunnel_protocol.as_deref() == Some("webtransport")
                && !args.modes.iter().any(|mode| mode == "direct")),
        "QUIC packet loss requires only WebTransport tunnel modes"
    );
    ensure!(
        args.parallel > 0 && args.duration_ms > 0 && args.samples > 0 && args.repeats > 0,
        "counts and duration must be positive"
    );
    let fresh = !args.output.exists();
    let mut output = OpenOptions::new()
        .create(true)
        .append(true)
        .open(&args.output)?;
    if fresh {
        writeln!(
            output,
            "label,mode,rtt_ms,bandwidth_mbps,repeat,workload,connections,samples,p50_ms,p95_ms,p99_ms,upload_bytes,download_bytes,seconds,mbps,cpu_cores,rss_kib,tunnel_protocol,reverse,quic_loss_ppm"
        )?;
    }
    for repeat in 0..args.repeats {
        // Rotate order across repetitions to reduce warm-up/order bias.
        for offset in 0..args.modes.len() {
            let mode = &args.modes[(offset + repeat) % args.modes.len()];
            ensure!(
                ["direct", "http1", "http2", "https1", "https2"].contains(&mode.as_str()),
                "unknown mode"
            );
            timeout(
                Duration::from_secs(180),
                measure(&args, mode, repeat, &mut output),
            )
            .await
            .context("scenario timed out")??;
        }
    }
    Ok(())
}
