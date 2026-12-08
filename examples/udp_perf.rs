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
#[derive(Parser)]
struct Args {
    #[arg(long, default_value = "target/release/tcpudp-http-tunnel")]
    binary: PathBuf,
    #[arg(long, default_value = "wss", value_parser = ["direct", "ws", "wss", "http1", "http2", "https1", "https2"])]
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
async fn ready(address: SocketAddr) -> Result<UdpSocket> {
    let socket = UdpSocket::bind("127.0.0.1:0").await?;
    socket.connect(address).await?;
    timeout(Duration::from_secs(10), async {
        let mut buf = [0; 64];
        loop {
            socket.send(b"ready").await?;
            if let Ok(Ok(n)) = timeout(Duration::from_millis(300), socket.recv(&mut buf)).await
                && &buf[..n] == b"ready"
            {
                return Ok::<_, anyhow::Error>(());
            }
        }
    })
    .await
    .context("UDP route setup timeout")??;
    // Drain repeated startup probes before measuring this socket.
    socket.send(b"confirmed").await?;
    loop {
        let mut buf = [0; 64];
        let n = timeout(Duration::from_secs(2), socket.recv(&mut buf)).await??;
        if &buf[..n] == b"confirmed" {
            break;
        }
    }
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
        let secure = args.mode == "wss" || args.mode.starts_with("https");
        let http_mode = args.mode.starts_with("http");
        let protocol = if args.mode.ends_with('2') {
            "http2"
        } else {
            "http1"
        };
        let tunnel_protocol = if http_mode { protocol } else { "websocket" };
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
    for i in 0..220 {
        let start = Instant::now();
        latency.send(&data).await?;
        let n = timeout(Duration::from_secs(2), latency.recv(&mut buf)).await??;
        ensure!(buf[..n] == data, "latency payload mismatch");
        if i >= 20 {
            rtts.push(start.elapsed().as_secs_f64() * 1000.0);
        }
    }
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
        tasks.spawn(async move {
            let send=async {let mut data=vec![0x5a;size];data[16..24].copy_from_slice(&(stream as u64).to_be_bytes());let mut count=0u64;sleep_until(start).await;
                while Instant::now()<start+duration {
                    data[..8].copy_from_slice(&count.to_be_bytes());data[8..16].copy_from_slice(&(start.elapsed().as_nanos()as u64).to_be_bytes());socket.send(&data).await?;count+=1;
                    ensure!(count<2_000_000,"benchmark sequence limit reached");
                    if count.is_multiple_of(16){if rate>0{sleep_until(start+Duration::from_secs_f64(count as f64*parallel as f64/rate as f64)).await;}else{tokio::task::yield_now().await;}}
                }Ok::<_,anyhow::Error>(count)};
            let receive=async {let mut seen=vec![false;2_000_000];let mut count=0u64;let mut in_window=0u64;let mut duplicates=0u64;let mut rtt=Vec::new();let mut buf=vec![0;65536];
                loop{tokio::select!{_ = sleep_until(start+duration+Duration::from_millis(350))=>break,r=socket.recv(&mut buf)=>{let n=r?;ensure!(n==size,"datagram size mismatch");let seq=u64::from_be_bytes(buf[..8].try_into()? )as usize;ensure!(seq<seen.len()&&u64::from_be_bytes(buf[16..24].try_into()?)==stream as u64&&buf[24..n].iter().all(|b|*b==0x5a),"corrupt datagram");if seen[seq]{duplicates+=1;continue;}seen[seq]=true;count+=1;if Instant::now() < start + duration { in_window += 1; }let sent=u64::from_be_bytes(buf[8..16].try_into()?);rtt.push((start.elapsed().as_nanos()as u64-sent)as f64/1e6);}}}
                Ok::<_,anyhow::Error>((count,in_window,duplicates,rtt))};
            let(sent,(received,in_window,duplicates,rtt))=tokio::try_join!(send,receive)?;Ok::<_,anyhow::Error>((sent,received,in_window,duplicates,rtt))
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
    let record = serde_json::json!({"mode":args.mode,"nginx":args.nginx.is_some(),"reverse":args.reverse,"duration_ms":args.duration_ms,"size":args.size,"parallel":args.parallel,"offered_rate":args.rate,"sent":sent,"received":received,"received_in_window":in_window,"drain_ms":350,"duplicates":duplicates,"loss_pct":loss,"delivered_pps":pps,"delivered_mbps":mbps,"setup_ms":setup_ms,"idle_p50_ms":idle_p50,"idle_p95_ms":idle_p95,"loaded_p50_ms":p50,"loaded_p95_ms":p95,"loaded_p99_ms":p99});
    fs::write(&args.output, serde_json::to_string_pretty(&record)? + "\n")?;
    println!("{record}");
    cancel.cancel();
    echo_task.await??;
    drop(processes);
    drop(proxies);
    sleep(Duration::from_millis(50)).await;
    Ok(())
}
