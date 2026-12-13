//! Bidirectional TCP/UDP forwarding over WebSocket, WebTransport or HTTP tunnels.
//! WS/WSS, HTTP/3 WebTransport, pooled HTTP/2, HTTP/1.1 and TLS are supported.

pub mod client;
pub mod config;
mod connect;
pub mod runtime;
pub mod server;
pub mod service;
mod socks5;
mod stream;
pub mod tls;
pub mod tuning;
mod udp;
mod websocket;
mod webtransport;
mod wire;

use std::time::Duration;

use anyhow::{Context, Result};
use clap::ValueEnum;
use tokio::io::{AsyncRead, AsyncWrite};

/// `Auto` prefers HTTP/2 and allows HTTP/1.1 fallback during negotiation only.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq, ValueEnum, serde::Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Protocol {
    #[default]
    Auto,
    #[value(alias = "h2")]
    Http2,
    #[value(alias = "http1.1", alias = "h1")]
    Http1,
}

/// Auto selects path-routed streaming for URLs with a path/query, CONNECT otherwise.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq, ValueEnum, serde::Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum TransportMode {
    #[default]
    Auto,
    Connect,
    Stream,
}

/// Auto prefers WebSocket, then HTTPS WebTransport, then the HTTP fallback.
/// WebSocket uses HTTP/1.1 Upgrade; WebTransport uses HTTP/3 over QUIC.
/// `protocol` selects the HTTP fallback version.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq, serde::Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum TunnelTransport {
    #[default]
    Auto,
    Ws,
    Webtransport,
    Http,
}

impl Protocol {
    pub(crate) fn alpn(self) -> Vec<Vec<u8>> {
        match self {
            Self::Auto => vec![b"h2".to_vec(), b"http/1.1".to_vec()],
            Self::Http2 => vec![b"h2".to_vec()],
            Self::Http1 => vec![b"http/1.1".to_vec()],
        }
    }
}

pub(crate) trait Transport: AsyncRead + AsyncWrite + Unpin + Send {
    fn as_any_mut(&mut self) -> &mut dyn std::any::Any;
}
impl<T: AsyncRead + AsyncWrite + Unpin + Send + 'static> Transport for T {
    fn as_any_mut(&mut self) -> &mut dyn std::any::Any {
        self
    }
}
pub(crate) type BoxTransport = Box<dyn Transport>;

pub(crate) fn auth_header(token: Option<&str>) -> Result<Option<hyper::header::HeaderValue>> {
    token
        .map(|token| {
            anyhow::ensure!(!token.is_empty(), "token must not be empty");
            let mut value = hyper::header::HeaderValue::from_str(&format!("Bearer {token}"))
                .context("token contains invalid HTTP header characters")?;
            value.set_sensitive(true);
            Ok(value)
        })
        .transpose()
}

/// Parse a positive timeout for the command-line interfaces.
pub fn positive_seconds(value: &str) -> Result<Duration, String> {
    let seconds: u64 = value.parse().map_err(|_| "expected a positive integer")?;
    if seconds == 0 {
        return Err("timeout must be greater than zero".to_owned());
    }
    Ok(Duration::from_secs(seconds))
}

pub fn init_logging() {
    tracing_subscriber::fmt()
        .with_env_filter(
            tracing_subscriber::EnvFilter::try_from_default_env()
                .unwrap_or_else(|_| "tcpudp_http_tunnel=info".into()),
        )
        .init();
}
