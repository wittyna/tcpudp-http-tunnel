use anyhow::{Result, ensure};
use std::{
    fs,
    net::SocketAddr,
    path::Path,
    process::{Child, Command, Stdio},
    time::Duration,
};
use tokio::{
    net::TcpStream,
    time::{sleep, timeout},
};

pub struct Nginx(pub Child);
impl Drop for Nginx {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}
pub struct Hop<'a> {
    pub binary: &'a Path,
    pub directory: &'a Path,
    pub name: &'a str,
    pub upstream: SocketAddr,
    pub route: &'a str,
    pub upstream_route: &'a str,
    pub tls: Option<(&'a Path, &'a Path)>,
    pub http2: bool,
}
// Individual test/benchmark binaries use different helper entry points.
#[allow(dead_code)]
impl Hop<'_> {
    pub async fn start(&self) -> Result<(Nginx, SocketAddr)> {
        self.start_at(3600, None).await
    }
    pub async fn start_at(
        &self,
        timeout_secs: u64,
        address: Option<SocketAddr>,
    ) -> Result<(Nginx, SocketAddr)> {
        self.start_tuned(timeout_secs, address, None).await
    }
    pub async fn start_tuned(
        &self,
        timeout_secs: u64,
        address: Option<SocketAddr>,
        proxy_buffer_size: Option<usize>,
    ) -> Result<(Nginx, SocketAddr)> {
        let proxy_buffer = proxy_buffer_size
            .map(|size| {
                format!(
                    "proxy_buffer_size {size}; proxy_buffers 8 {size}; proxy_busy_buffers_size {};",
                    size * 2
                )
            })
            .unwrap_or_default();
        let listener =
            std::net::TcpListener::bind(address.unwrap_or_else(|| "127.0.0.1:0".parse().unwrap()))?;
        let address = listener.local_addr()?;
        drop(listener);
        let log = self.directory.join(format!("{}.log", self.name));
        let config = self.directory.join(format!("{}.conf", self.name));
        let ssl = if let Some((cert, key)) = self.tls {
            format!(
                "ssl_certificate '{}'; ssl_certificate_key '{}';",
                cert.display(),
                key.display()
            )
        } else {
            String::new()
        };
        fs::write(
            &config,
            format!(
                r#"
worker_processes 1;
pid '{dir}/{name}.pid';
error_log '{log}' info;
events {{ worker_connections 2048; }}
http {{
    map $http_upgrade $tunnel_upgrade {{ default upgrade; '' ''; }}
    log_format tunnel '$request | $http_x_tunnel_client | $http_x_tunnel_session';
    access_log '{dir}/{name}-access.log' tunnel;
    client_body_temp_path '{dir}/{name}-body';
    proxy_temp_path '{dir}/{name}-proxy';
    client_max_body_size 0;
    # Nginx uses this buffer as the unbuffered H2 upload receive window.
    client_body_buffer_size 8m;
    http2_chunk_size 64k;
    client_body_timeout {timeout_secs}s;
    send_timeout {timeout_secs}s;
    server {{
        listen {address} {ssl_flag};
        http2 {h2};
        {ssl}
        location = {route} {{
            proxy_pass http://{upstream}{upstream_route};
            proxy_http_version 1.1;
            proxy_set_header Upgrade $http_upgrade;
            proxy_set_header Connection $tunnel_upgrade;
            proxy_request_buffering off;
            proxy_buffering off;
            proxy_cache off;
            {proxy_buffer}
            proxy_read_timeout {timeout_secs}s;
            proxy_send_timeout {timeout_secs}s;
        }}
    }}
}}
"#,
                dir = self.directory.display(),
                name = self.name,
                log = log.display(),
                ssl_flag = if self.tls.is_some() { "ssl" } else { "" },
                h2 = if self.http2 { "on" } else { "off" },
                route = self.route,
                upstream = self.upstream,
                upstream_route = self.upstream_route
            ),
        )?;
        let mut child = Nginx(
            Command::new(self.binary)
                .arg("-p")
                .arg(self.directory)
                .arg("-c")
                .arg(&config)
                .args(["-g", "daemon off; master_process off;"])
                .stdout(Stdio::null())
                .stderr(Stdio::null())
                .spawn()?,
        );
        timeout(Duration::from_secs(5), async {
            loop {
                ensure!(
                    child.0.try_wait()?.is_none(),
                    "Nginx exited: {}",
                    fs::read_to_string(&log).unwrap_or_default()
                );
                if TcpStream::connect(address).await.is_ok() {
                    return Ok::<_, anyhow::Error>(());
                }
                sleep(Duration::from_millis(10)).await;
            }
        })
        .await??;
        Ok((child, address))
    }
}
