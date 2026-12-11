//! Black-box UDP benchmark. Reports delivered datagrams, loss, duplicates and RTT,
//! including a direct UDP control; the offered rate is not claimed as throughput.
use anyhow::{Context, Result, ensure};
use clap::Parser;
use std::{
    fs::{self, File},
    net::SocketAddr,
    path::PathBuf,
    process::{Child, Command, Stdio},
    time::Duration,
};
use tokio::{
    net::{TcpListener, UdpSocket},
    task::JoinSet,
    time::{Instant, sleep, sleep_until, timeout},
};
use tokio_util::sync::CancellationToken;
#[path = "../tests/support/nginx.rs"]
mod nginx;
#[path = "support/udp_link.rs"]
mod udp_link;
#[derive(Parser)]
struct Args {
    #[arg(long, default_value = "target/release/tcpudp-http-tunnel")]
    binary: PathBuf,
    #[arg(long, default_value = "wss", value_parser = ["direct", "ws", "wss", "http1", "http2", "https1", "https2", "webtransport"])]
    mode: String,
    #[arg(long)]
    nginx: Option<PathBuf>,
    #[arg(long)]
    reverse: bool,
    #[arg(long, default_value = "2000")]
    duration_ms: u64,
    #[arg(long, default_value = "1200")]
    size: usize,
    #[arg(long, default_value = "1")]
    parallel: usize,
    /// Total offered datagrams/second across sources; 0 = saturation.
    #[arg(long, default_value = "20000")]
    rate: u64,
    /// Datagrams sent per source before pacing; use 1 for evenly paced low rates.
    #[arg(long, default_value = "16", value_parser = clap::value_parser!(u64).range(1..=256))]
    batch_size: u64,
    /// Additional receive window after the offered-load window, in milliseconds.
    #[arg(long, default_value = "350", value_parser = clap::value_parser!(u64).range(0..=60000))]
    drain_ms: u64,
    /// Added QUIC RTT, only with --mode webtransport.
    #[arg(long, default_value = "0")]
    rtt_ms: u64,
    /// Per-direction QUIC packet bandwidth cap, 0 = unlimited.
    #[arg(long, default_value = "0")]
    bandwidth_mbps: u64,
    /// QUIC packet loss per direction in parts per million (10000 = 1%).
    #[arg(long, default_value = "0", value_parser = clap::value_parser!(u32).range(0..=100000))]
    quic_loss_ppm: u32,
    #[arg(long)]
    output: PathBuf,
}
struct Process(Child);
impl Drop for Process {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}
fn udp_port() -> SocketAddr {
    std::net::UdpSocket::bind("127.0.0.1:0")
        .unwrap()
        .local_addr()
        .unwrap()
}
const READY_PROBE: &[u8] = b"ready";
const CONFIRMED_PROBE: &[u8] = b"confirmed";
fn is_setup_probe(data: &[u8]) -> bool {
    data == READY_PROBE || data == CONFIRMED_PROBE
}
async fn ready(address: SocketAddr) -> Result<UdpSocket> {
    let socket = UdpSocket::bind("127.0.0.1:0").await?;
    socket.connect(address).await?;
    timeout(Duration::from_secs(10), async {
        let mut buf = [0; 64];
        for probe in [READY_PROBE, CONFIRMED_PROBE] {
            loop {
                if let Err(error) = socket.send(probe).await {
                    if error.kind() == std::io::ErrorKind::ConnectionRefused {
                        sleep(Duration::from_millis(25)).await;
                        continue;
                    }
                    return Err(error.into());
                }
                let received = timeout(Duration::from_millis(300), async {
                    loop {
                        let n = socket.recv(&mut buf).await?;
                        ensure!(is_setup_probe(&buf[..n]), "unexpected UDP setup response");
                        if &buf[..n] == probe {
                            return Ok::<_, anyhow::Error>(());
                        }
                    }
                })
                .await;
                match received {
                    Ok(Ok(())) => break,
                    Ok(Err(error))
                        if error.downcast_ref::<std::io::Error>().is_some_and(|error| {
                            error.kind() == std::io::ErrorKind::ConnectionRefused
                        }) =>
                    {
                        sleep(Duration::from_millis(25)).await;
                    }
                    Ok(Err(error)) => return Err(error),
                    Err(_) => {}
                }
            }
        }
        Ok::<_, anyhow::Error>(())
    })
    .await
    .context("UDP route setup timeout")??;
    // Delayed/reordered retries can still arrive after confirmation. Receivers
    // ignore only these exact probes, never an arbitrary short or corrupt packet.
    Ok(socket)
}
fn percentile(values: &mut [f64], p: f64) -> f64 {
    values.sort_by(f64::total_cmp);
    if values.is_empty() {
        0.0
    } else {
        values[((values.len() - 1) as f64 * p) as usize]
    }
}
#[tokio::main(flavor = "multi_thread", worker_threads = 4)]
async fn main() -> Result<()> {
    let args = Args::parse();
    let impaired = args.rtt_ms != 0 || args.bandwidth_mbps != 0 || args.quic_loss_ppm != 0;
    ensure!(
        !impaired || args.mode == "webtransport",
        "QUIC packet impairment requires --mode webtransport"
    );
    ensure!(
        (24..=8192).contains(&args.size)
            && args.parallel > 0
            && args.parallel <= 64
            && args.duration_ms > 0,
        "invalid benchmark limits"
    );
    let files = tempfile::tempdir()?;
    let cancel = CancellationToken::new();
    let _guard = cancel.clone().drop_guard();
    let mut link_tasks = JoinSet::new();
    let echo = UdpSocket::bind("127.0.0.1:0").await?;
    let target = echo.local_addr()?;
    let echo_cancel = cancel.clone();
    let echo_task = tokio::spawn(async move {
        let mut buf = vec![0; 65536];
        loop {
            tokio::select! {_ = echo_cancel.cancelled()=>return Ok::<_,anyhow::Error>(()),r=echo.recv_from(&mut buf)=>{let(n,p)=r?;echo.send_to(&buf[..n],p).await?;}}
        }
    });
    let mut processes = Vec::new();
    let mut proxies = Vec::new();
    let address = if args.mode == "direct" {
        target
    } else {
        let tcp = TcpListener::bind("127.0.0.1:0").await?;
        let http = tcp.local_addr()?;
        drop(tcp);
        let listener = udp_port();
        let secure =
            args.mode == "wss" || args.mode.starts_with("https") || args.mode == "webtransport";
        ensure!(
            args.mode != "webtransport" || args.nginx.is_none(),
            "Nginx HTTP proxy cannot carry WebTransport"
        );
        let http_mode = args.mode.starts_with("http");
        let protocol = if args.mode.ends_with('2') {
            "http2"
        } else {
            "http1"
        };
        let tunnel_protocol = if args.mode == "webtransport" {
            "webtransport"
        } else if http_mode {
            protocol
        } else {
            "websocket"
        };
        let common = serde_json::json!({
            "auth_key": "benchmark-0123456789abcdef0123456789",
            "tunnel_protocol": tunnel_protocol,
            "heartbeat_interval": "1s",
            "peer_timeout": "10s",
            "udp_idle_timeout": "60s",
        });
        let mut server = common.clone();
        server["mode"] = serde_json::json!("server");
        server["listen"] = serde_json::json!(http.to_string());
        let mut client = common;
        client["mode"] = serde_json::json!("client");
        let mut server_url = format!("http://{http}/tunnel");
        let cert = files.path().join("cert.pem");
        let key = files.path().join("key.pem");
        if secure {
            let generated = rcgen::generate_simple_self_signed(vec!["localhost".into()])?;
            fs::write(&cert, generated.cert.pem())?;
            fs::write(&key, generated.signing_key.serialize_pem())?;
            client["tls"] = serde_json::json!({ "ca_cert": cert });
            server_url = format!("https://localhost:{}/tunnel", http.port());
            if args.nginx.is_none() {
                server["tls"] = serde_json::json!({ "cert": cert, "key": key });
            }
        }
        if let Some(binary) = &args.nginx {
            let (inner, addr) = nginx::Hop {
                binary,
                directory: files.path(),
                name: "inner",
                upstream: http,
                route: "/internal",
                upstream_route: "/tunnel",
                tls: None,
                http2: false,
            }
            .start()
            .await?;
            let (outer, addr) = nginx::Hop {
                binary,
                directory: files.path(),
                name: "outer",
                upstream: addr,
                route: "/helloworld",
                upstream_route: "/internal",
                tls: secure.then_some((cert.as_path(), key.as_path())),
                http2: true,
            }
            .start()
            .await?;
            proxies.push(inner);
            proxies.push(outer);
            server_url = format!(
                "{}://localhost:{}/helloworld",
                if secure { "https" } else { "http" },
                addr.port()
            );
        }
        if args.nginx.is_some() && http_mode {
            // Nginx uses HTTP/1.1 on its final upstream hop.
            server["tunnel_protocol"] = serde_json::json!("http1");
        }
        if impaired {
            let entry = udp_link::start(
                http,
                udp_link::Settings {
                    rtt_ms: args.rtt_ms,
                    bandwidth_mbps: args.bandwidth_mbps,
                    loss_ppm: args.quic_loss_ppm,
                },
                cancel.clone(),
                &mut link_tasks,
            )
            .await?;
            server_url = format!("https://localhost:{}/tunnel", entry.port());
        }
        client["server"] = serde_json::json!(server_url);
        let forwards = serde_json::json!([
            { "protocol": "udp", "listen": listener.to_string(), "target": "echo" }
        ]);
        let targets = serde_json::json!({
            "echo": { "protocol": "udp", "address": target.to_string() }
        });
        if args.reverse {
            server["forwards"] = forwards;
            client["targets"] = targets;
        } else {
            server["targets"] = targets;
            client["forwards"] = forwards;
        }
        for (role, config) in [("server", server), ("client", client)] {
            let p = files.path().join(format!("{role}.yml"));
            fs::write(&p, serde_yaml_ng::to_string(&config)?)?;
            let log_path = args.output.with_extension(format!("{role}.log"));
            let log = File::create(log_path)?;
            processes.push(Process(
                Command::new(&args.binary)
                    .args(["--config"])
                    .arg(p)
                    .env("TOKIO_WORKER_THREADS", "4")
                    .stdout(Stdio::from(log.try_clone()?))
                    .stderr(Stdio::from(log))
                    .spawn()?,
            ));
        }
        listener
    };
    let began = Instant::now();
    let latency = ready(address).await?;
    let setup_ms = began.elapsed().as_secs_f64() * 1000.0;
    let mut rtts = Vec::new();
    let data = vec![0xa5; 64];
    let mut buf = vec![0; 65536];
    let mut idle_lost = 0;
    for i in 0..220 {
        let start = Instant::now();
        let mut packet = data.clone();
        packet[..8].copy_from_slice(&(i as u64).to_be_bytes());
        latency.send(&packet).await?;
        let reply = timeout(Duration::from_millis((args.rtt_ms * 4).max(200)), async {
            loop {
                let n = latency.recv(&mut buf).await?;
                if n == packet.len() && buf[..n] == packet {
                    return Ok::<_, anyhow::Error>(());
                }
            }
        })
        .await;
        if i >= 20 {
            match reply {
                Ok(result) => {
                    result?;
                    rtts.push(start.elapsed().as_secs_f64() * 1000.0);
                }
                Err(_) => idle_lost += 1,
            }
        }
    }
    ensure!(!rtts.is_empty(), "no idle UDP replies received");
    let idle_p50 = percentile(&mut rtts, 0.50);
    let idle_p95 = percentile(&mut rtts, 0.95);
    let mut sockets = Vec::new();
    for _ in 0..args.parallel {
        sockets.push(ready(address).await?);
    }
    let start = Instant::now() + Duration::from_millis(30);
    let duration = Duration::from_millis(args.duration_ms);
    let mut tasks = JoinSet::new();
    for (stream, socket) in sockets.into_iter().enumerate() {
        let size = args.size;
        let rate = args.rate;
        let parallel = args.parallel;
        let batch_size = args.batch_size;
        let drain = Duration::from_millis(args.drain_ms);
        tasks.spawn(async move {
            let send = async {
                let mut data = vec![0x5a; size];
                data[16..24].copy_from_slice(&(stream as u64).to_be_bytes());
                let mut count = 0u64;
                sleep_until(start).await;
                while Instant::now() < start + duration {
                    data[..8].copy_from_slice(&count.to_be_bytes());
                    data[8..16].copy_from_slice(&(start.elapsed().as_nanos() as u64).to_be_bytes());
                    socket.send(&data).await?;
                    count += 1;
                    ensure!(count < 2_000_000, "benchmark sequence limit reached");
                    if count.is_multiple_of(batch_size) {
                        if rate > 0 {
                            let due = start
                                + Duration::from_secs_f64(
                                    count as f64 * parallel as f64 / rate as f64,
                                );
                            sleep_until(due.min(start + duration)).await;
                        } else {
                            tokio::task::yield_now().await;
                        }
                    }
                }
                Ok::<_, anyhow::Error>(count)
            };
            let receive = async {
                let mut seen = vec![false; 2_000_000];
                let mut count = 0u64;
                let mut in_window = 0u64;
                let mut duplicates = 0u64;
                let mut rtt = Vec::new();
                let mut buf = vec![0; 65536];
                loop {
                    let n = tokio::select! {
                        biased;
                        _ = sleep_until(start + duration + drain) => break,
                        result = socket.recv(&mut buf) => result?,
                    };
                    if is_setup_probe(&buf[..n]) {
                        continue;
                    }
                    ensure!(n == size, "datagram size mismatch");
                    let seq = u64::from_be_bytes(buf[..8].try_into()?) as usize;
                    ensure!(
                        seq < seen.len()
                            && u64::from_be_bytes(buf[16..24].try_into()?) == stream as u64
                            && buf[24..n].iter().all(|b| *b == 0x5a),
                        "corrupt datagram"
                    );
                    let sent = u64::from_be_bytes(buf[8..16].try_into()?);
                    let elapsed = start.elapsed().as_nanos() as u64;
                    ensure!(sent <= elapsed, "invalid datagram timestamp");
                    if seen[seq] {
                        duplicates += 1;
                        continue;
                    }
                    seen[seq] = true;
                    count += 1;
                    if Instant::now() < start + duration {
                        in_window += 1;
                    }
                    rtt.push((elapsed - sent) as f64 / 1e6);
                }
                Ok::<_, anyhow::Error>((count, in_window, duplicates, rtt))
            };
            let (sent, (received, in_window, duplicates, rtt)) = tokio::try_join!(send, receive)?;
            Ok::<_, anyhow::Error>((sent, received, in_window, duplicates, rtt))
        });
    }
    let (mut sent, mut received, mut in_window, mut duplicates, mut rtts) =
        (0u64, 0u64, 0u64, 0u64, Vec::new());
    while let Some(result) = tasks.join_next().await {
        let (s, r, w, d, mut times) = result??;
        sent += s;
        received += r;
        in_window += w;
        duplicates += d;
        rtts.append(&mut times);
    }
    let p50 = percentile(&mut rtts, 0.5);
    let p95 = percentile(&mut rtts, 0.95);
    let p99 = percentile(&mut rtts, 0.99);
    let loss = 100.0 * (sent - received) as f64 / sent.max(1) as f64;
    let pps = in_window as f64 / duration.as_secs_f64();
    let mbps = pps * args.size as f64 * 8.0 / 1e6;
    let record = serde_json::json!({"mode":args.mode,"nginx":args.nginx.is_some(),"reverse":args.reverse,"duration_ms":args.duration_ms,"size":args.size,"parallel":args.parallel,"offered_rate":args.rate,"batch_size":args.batch_size,"sent":sent,"received":received,"received_in_window":in_window,"drain_ms":args.drain_ms,"duplicates":duplicates,"loss_pct":loss,"delivered_pps":pps,"delivered_mbps":mbps,"setup_ms":setup_ms,"idle_p50_ms":idle_p50,"idle_p95_ms":idle_p95,"loaded_p50_ms":p50,"loaded_p95_ms":p95,"loaded_p99_ms":p99});
    let mut record = record;
    record["rtt_ms"] = args.rtt_ms.into();
    record["bandwidth_mbps"] = args.bandwidth_mbps.into();
    record["quic_loss_ppm"] = args.quic_loss_ppm.into();
    record["idle_loss_pct"] = (idle_lost as f64 / 2.0).into();
    fs::write(&args.output, serde_json::to_string_pretty(&record)? + "\n")?;
    println!("{record}");
    cancel.cancel();
    while link_tasks.join_next().await.is_some() {}
    echo_task.await??;
    drop(processes);
    drop(proxies);
    sleep(Duration::from_millis(50)).await;
    Ok(())
}
