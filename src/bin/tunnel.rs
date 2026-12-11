use anyhow::{Context, Result};
use clap::Parser;
use std::path::PathBuf;
use tcpudp_http_tunnel::service;
use tokio_util::sync::CancellationToken;

#[derive(Parser)]
#[command(
    version,
    about = "Authenticated multi-port TCP/UDP forwarding over WebSocket, HTTP/3 WebTransport or HTTP(S); multiple clients and servers in one process; manual YAML reload via SIGHUP (Unix) or Ctrl+Break (Windows)"
)]
struct Args {
    /// YAML (.yml/.yaml) configuration. Reload with SIGHUP (Unix) or Ctrl+Break (Windows); saving alone has no effect. Key and certificate paths are relative to this file.
    #[arg(short, long, required_unless_present = "generate_key")]
    config: Option<PathBuf>,
    /// Generate a cryptographically random shared key and exit.
    #[arg(long, conflicts_with_all = ["config", "check"])]
    generate_key: bool,
    /// Validate configuration, authentication keys and TLS files without binding ports or connecting to peers.
    #[arg(long, requires = "config")]
    check: bool,
}
#[tokio::main]
async fn main() -> Result<()> {
    tcpudp_http_tunnel::init_logging();
    let args = Args::parse();
    if args.generate_key {
        use ring::rand::{SecureRandom, SystemRandom};
        let mut bytes = [0u8; 32];
        SystemRandom::new()
            .fill(&mut bytes)
            .map_err(|_| anyhow::anyhow!("secure random generation failed"))?;
        println!(
            "{}",
            bytes.iter().map(|b| format!("{b:02x}")).collect::<String>()
        );
        return Ok(());
    }
    let path = args.config.expect("clap requires --config");
    if args.check {
        service::check(&path)?;
        println!("configuration valid");
        return Ok(());
    }
    let cancel = CancellationToken::new();
    let running = service::run(path, cancel.clone());
    tokio::pin!(running);
    tokio::select! {
        result = &mut running => result,
        signal = shutdown_signal() => {
            signal?;
            cancel.cancel();
            running.await
        }
    }
}
async fn shutdown_signal() -> Result<()> {
    #[cfg(unix)]
    {
        let mut terminate =
            tokio::signal::unix::signal(tokio::signal::unix::SignalKind::terminate())
                .context("install SIGTERM handler")?;
        tokio::select! {
            result = tokio::signal::ctrl_c() => result.context("install Ctrl-C handler"),
            _ = terminate.recv() => Ok(()),
        }
    }
    #[cfg(not(unix))]
    {
        tokio::signal::ctrl_c()
            .await
            .context("install Ctrl-C handler")
    }
}
