//! Reproduce concurrent WS capability discovery through a WS-rejecting proxy.
//! This is a synthetic localhost proxy, not an Nginx or production benchmark.
use anyhow::{Result, ensure};
use clap::Parser;
use std::{
    path::PathBuf,
    sync::{
        Arc,
        atomic::{AtomicUsize, Ordering},
    },
    time::Duration,
};
use tcpudp_http_tunnel::{
    Protocol, TransportMode, TunnelTransport,
    client::{Client, ClientConfig},
    server::{self, ServerConfig},
};
use tokio::{
    io::{AsyncReadExt, AsyncWriteExt},
    net::{TcpListener, TcpStream},
    sync::{Barrier, Semaphore},
    task::JoinSet,
    time::{Instant, sleep, timeout},
};
use tokio_util::sync::CancellationToken;

#[derive(Parser)]
struct Args {
    #[arg(long, default_value_t = 32)]
    connections: usize,
    #[arg(long, default_value_t = 100)]
    rejection_ms: u64,
    /// Maximum simultaneous WS rejection handlers in the synthetic proxy.
    #[arg(long, default_value_t = 32)]
    probe_slots: usize,
    #[arg(long, default_value_t = 10000)]
    connect_timeout_ms: u64,
    /// Prime HTTP fallback and wait for the real 60-second cache to expire.
    #[arg(long)]
    warm_cache: bool,
    /// Use HTTP/2 for fallback and reuse its session during cache refresh.
    #[arg(long)]
    http2: bool,
    /// Optional paired-run coordinator; signals only after the idle warmup.
    #[arg(long, requires = "start_file")]
    ready_file: Option<PathBuf>,
    #[arg(long, requires = "ready_file")]
    start_file: Option<PathBuf>,
}

#[tokio::main]
async fn main() -> Result<()> {
    let args = Args::parse();
    ensure!(
        args.connections > 0 && args.connections <= 128 && args.probe_slots > 0,
        "connections must be 1..=128 and probe-slots must be positive"
    );
    ensure!(
        args.connect_timeout_ms > 0,
        "connect timeout must be positive"
    );
    timeout(Duration::from_secs(120), run(args)).await??;
    Ok(())
}

async fn run(args: Args) -> Result<()> {
    let protocol = if args.http2 {
        Protocol::Http2
    } else {
        Protocol::Http1
    };
    let http_version = if args.http2 {
        hyper::Version::HTTP_2
    } else {
        hyper::Version::HTTP_11
    };
    let target = TcpListener::bind("127.0.0.1:0").await?;
    let backend = TcpListener::bind("127.0.0.1:0").await?;
    let backend_address = backend.local_addr()?;
    let proxy = TcpListener::bind("127.0.0.1:0").await?;
    let proxy_address = proxy.local_addr()?;
    let mut config = ServerConfig::new(target.local_addr()?.to_string());
    config.protocol = protocol;
    config.token = Some("probe-benchmark-only".into());
    let cancel = CancellationToken::new();
    let mut workers = JoinSet::new();
    workers.spawn(server::serve(backend, config, cancel.clone()));
    workers.spawn(async move {
        let mut tasks = JoinSet::new();
        loop {
            tokio::select! {
                Some(result) = tasks.join_next(), if !tasks.is_empty() => { result??; },
                result = target.accept() => {
                    let (mut stream, _) = result?;
                    tasks.spawn(async move {
                        stream.set_nodelay(true)?;
                        let (mut reader, mut writer) = stream.split();
                        tokio::io::copy(&mut reader, &mut writer).await?;
                        Ok::<_, anyhow::Error>(())
                    });
                }
            }
        }
    });
    let attempts = Arc::new(AtomicUsize::new(0));
    let count = attempts.clone();
    let gate = Arc::new(Semaphore::new(args.probe_slots));
    workers.spawn(async move {
        let mut tasks = JoinSet::new();
        loop {
            tokio::select! {
                Some(result) = tasks.join_next(), if !tasks.is_empty() => { result??; },
                result = proxy.accept() => {
                    let (mut socket, _) = result?;
                    let count = count.clone();
                    let gate = gate.clone();
                    tasks.spawn(async move {
                        socket.set_nodelay(true)?;
                        let mut prefix = [0; 4];
                        socket.read_exact(&mut prefix).await?;
                        if &prefix == b"GET " {
                            count.fetch_add(1, Ordering::Relaxed);
                            let _slot = gate.acquire().await?;
                            let mut header = prefix.to_vec();
                            while !header.ends_with(b"\r\n\r\n") {
                                ensure!(header.len() < 8192, "oversized request");
                                header.push(socket.read_u8().await?);
                            }
                            sleep(Duration::from_millis(args.rejection_ms)).await;
                            // A timed-out probe can have disconnected already.
                            let _ = socket.write_all(b"HTTP/1.1 400 Bad Request\r\nContent-Length: 0\r\nConnection: close\r\n\r\n").await;
                        } else {
                            let mut upstream = TcpStream::connect(backend_address).await?;
                            upstream.set_nodelay(true)?;
                            upstream.write_all(&prefix).await?;
                            let _ = tokio::io::copy_bidirectional(&mut socket, &mut upstream).await;
                        }
                        Ok::<_, anyhow::Error>(())
                    });
                }
            }
        }
    });
    let mut config = ClientConfig::new(format!("http://{proxy_address}/tunnel"));
    config.transport = TransportMode::Stream;
    config.tunnel_transport = TunnelTransport::Auto;
    config.protocol = protocol;
    config.token = Some("probe-benchmark-only".into());
    config.connect_timeout = Duration::from_millis(args.connect_timeout_ms);
    let client = Client::new(config)?;
    if args.warm_cache {
        let primed = client.connect().await?;
        ensure!(!primed.websocket, "expected HTTP while priming cache");
        ensure!(primed.protocol == http_version, "unexpected HTTP version");
        drop(primed);
        sleep(Duration::from_secs(61)).await;
    }
    if let (Some(ready), Some(start)) = (&args.ready_file, &args.start_file) {
        std::fs::write(ready, b"ready\n")?;
        while !start.exists() {
            sleep(Duration::from_millis(10)).await;
        }
    }
    let barrier = Arc::new(Barrier::new(args.connections));
    let mut connections = JoinSet::new();
    for index in 0..args.connections {
        let client = client.clone();
        let barrier = barrier.clone();
        connections.spawn(async move {
            barrier.wait().await;
            let start = Instant::now();
            let mut tunnel = client.connect().await?;
            ensure!(!tunnel.websocket, "expected HTTP fallback");
            ensure!(tunnel.protocol == http_version, "unexpected HTTP version");
            let payload = vec![index as u8; 4096];
            tunnel.io.write_all(&payload).await?;
            tunnel.io.flush().await?;
            let mut received = vec![0; payload.len()];
            tunnel.io.read_exact(&mut received).await?;
            ensure!(received == payload, "corrupt echo");
            Ok::<_, anyhow::Error>(start.elapsed().as_secs_f64() * 1000.0)
        });
    }
    let mut times = Vec::new();
    while let Some(result) = connections.join_next().await {
        times.push(result??);
    }
    times.sort_by(f64::total_cmp);
    // Repeating a connection within the cache duration should not probe again.
    let before_cached = attempts.load(Ordering::Relaxed);
    let cached = client.connect().await?;
    ensure!(
        !cached.websocket
            && cached.protocol == http_version
            && attempts.load(Ordering::Relaxed) == before_cached,
        "cached connection unexpectedly probed WebSocket"
    );
    println!(
        "version,connections,rejection_ms,probe_slots,ws_attempts,p50_ms,p95_ms,max_ms,warm_cache,connect_timeout_ms,http2"
    );
    println!(
        "{},{},{},{},{},{:.3},{:.3},{:.3},{},{},{}",
        env!("CARGO_PKG_VERSION"),
        args.connections,
        args.rejection_ms,
        args.probe_slots,
        attempts.load(Ordering::Relaxed),
        times[times.len() / 2],
        times[(times.len() * 95).div_ceil(100) - 1],
        times.last().unwrap(),
        args.warm_cache,
        args.connect_timeout_ms,
        args.http2
    );
    client.close();
    cancel.cancel();
    // Surface failures from the echo/proxy/server workers before cleanup.
    while let Some(result) = workers.try_join_next() {
        result??;
    }
    workers.abort_all();
    while workers.join_next().await.is_some() {}
    Ok(())
}
