//! Strict YAML configuration for one or more client and server instances.
use crate::{Protocol, TunnelTransport, tuning::Tuning};
use anyhow::{Context, Result, ensure};
use serde::{Deserialize, Serialize};
use serde_yaml_ng::{Mapping, Value};
use std::{
    collections::{BTreeMap, HashMap, HashSet},
    io::Read,
    net::{IpAddr, SocketAddr},
    path::{Path, PathBuf},
    time::Duration,
};

#[derive(Clone, Copy, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "lowercase")]
pub enum Mode {
    Server,
    Client,
}

/// Tunnel protocol selection, independent of the forwarded TCP/UDP business protocol.
/// Auto prefers WebSocket, then HTTP/2, then HTTP/1.1. Explicit modes never fall back.
#[derive(Clone, Copy, Debug, Default, Deserialize, Serialize, PartialEq, Eq)]
#[serde(rename_all = "lowercase")]
pub enum TunnelProtocol {
    #[default]
    Auto,
    Websocket,
    Webtransport,
    Http2,
    Http1,
}

impl TunnelProtocol {
    pub(crate) fn transport(self) -> TunnelTransport {
        match self {
            Self::Auto => TunnelTransport::Auto,
            Self::Websocket => TunnelTransport::Ws,
            Self::Webtransport => TunnelTransport::Webtransport,
            Self::Http2 | Self::Http1 => TunnelTransport::Http,
        }
    }

    pub(crate) fn http_protocol(self) -> Protocol {
        match self {
            Self::Auto | Self::Webtransport => Protocol::Auto,
            Self::Websocket | Self::Http1 => Protocol::Http1,
            Self::Http2 => Protocol::Http2,
        }
    }
}

/// Business protocol at the local listener and remote target (not the tunnel transport).
#[derive(Clone, Copy, Debug, Default, Deserialize, Serialize, PartialEq, Eq, Hash)]
#[serde(rename_all = "lowercase")]
pub enum Network {
    #[default]
    Tcp,
    Udp,
}

#[derive(Clone, PartialEq, Eq)]
pub struct Listener {
    pub protocol: Network,
    pub listen: SocketAddr,
    pub route: String,
}
#[derive(Clone, PartialEq, Eq)]
pub struct Target {
    pub protocol: Network,
    pub name: String,
    pub address: String,
}

#[derive(Clone, PartialEq, Eq)]
pub struct Socks5Config {
    /// Optional local SOCKS5 CONNECT listener.
    pub listen: Option<SocketAddr>,
    /// Targets this instance allows its peer to reach through SOCKS5.
    pub allow: Vec<String>,
}

// Deliberately no Debug: never print the PSK in diagnostics.
#[derive(Clone, PartialEq, Eq)]
pub struct Config {
    pub mode: Mode,
    pub auth_key: String,
    /// File source before resolution; accepted runtimes also retain the resolved key above.
    pub auth_key_file: Option<PathBuf>,
    pub listen: Option<SocketAddr>,
    pub server: Option<String>,
    pub path: String,
    pub tunnel_protocol: TunnelProtocol,
    pub tls_cert: Option<PathBuf>,
    pub tls_key: Option<PathBuf>,
    pub ca_cert: Option<PathBuf>,
    pub connect_timeout_secs: u64,
    pub heartbeat_secs: u64,
    pub peer_timeout_secs: u64,
    pub reconnect_min_ms: u64,
    pub reconnect_max_ms: u64,
    pub max_connections: usize,
    pub max_http_connections: usize,
    pub h2_connections: usize,
    pub tuning: Tuning,
    /// UDP associations expire on application inactivity; heartbeats do not extend this.
    pub udp_idle_timeout_secs: u64,
    pub udp_queue_capacity: usize,
    pub listeners: Vec<Listener>,
    pub targets: Vec<Target>,
    pub socks5: Option<Socks5Config>,
}
fn udp_idle() -> u64 {
    60
}
fn udp_queue() -> usize {
    32
}
fn default_path() -> String {
    "/tunnel".into()
}
fn connect_timeout() -> u64 {
    10
}
fn heartbeat() -> u64 {
    15
}
fn peer_timeout() -> u64 {
    90
}
fn reconnect_min() -> u64 {
    250
}
fn reconnect_max() -> u64 {
    10_000
}
fn max_connections() -> usize {
    1024
}
fn max_http() -> usize {
    4096
}
fn h2_connections() -> usize {
    1
}

/// Bound both initial loads and every reload, including files growing during a read.
pub const MAX_CONFIG_BYTES: usize = 1_048_576;

pub fn read_source(path: &Path) -> Result<String> {
    let file = std::fs::File::open(path).context("open configuration file")?;
    let mut source = String::new();
    file.take(MAX_CONFIG_BYTES as u64 + 1)
        .read_to_string(&mut source)
        .context("read UTF-8 configuration file")?;
    check_source_size(&source)?;
    Ok(source)
}

fn check_source_size(source: &str) -> Result<()> {
    ensure!(
        source.len() <= MAX_CONFIG_BYTES,
        "configuration exceeds 1 MiB"
    );
    Ok(())
}

fn ensure_yaml_path(path: &Path) -> Result<()> {
    ensure!(
        path.extension()
            .and_then(|extension| extension.to_str())
            .is_some_and(|extension| extension.eq_ignore_ascii_case("yml")
                || extension.eq_ignore_ascii_case("yaml")),
        "configuration file must use a .yml or .yaml extension"
    );
    Ok(())
}

fn yaml_error(error: serde_yaml_ng::Error) -> anyhow::Error {
    // Error text can contain source lines, scalar values, and authentication keys.
    // Report only coordinates; from_value errors may have no source location.
    if let Some(location) = error.location() {
        anyhow::anyhow!(
            "invalid YAML configuration at line {}, column {} (check field names and types)",
            location.line(),
            location.column()
        )
    } else {
        anyhow::anyhow!("invalid YAML configuration (check field names and types)")
    }
}

// Parse schema fields explicitly so diagnostics name a safe field path rather
// than echoing Serde's offending scalar (which might contain a shared secret).
fn object<'a>(value: &'a Value, path: &str) -> Result<&'a Mapping> {
    value
        .as_mapping()
        .with_context(|| format!("{path}: expected a mapping"))
}

fn field<'a>(map: &'a Mapping, name: &str) -> Option<&'a Value> {
    map.get(Value::String(name.into()))
}

fn required<'a>(map: &'a Mapping, name: &str, path: &str) -> Result<&'a Value> {
    field(map, name).with_context(|| format!("{path}.{name}: required field is missing"))
}

fn fields(map: &Mapping, allowed: &[&str], path: &str) -> Result<()> {
    for key in map.keys() {
        let name = key
            .as_str()
            .with_context(|| format!("{path}.<key>: expected a string field name"))?;
        // Do not print arbitrary unknown keys: a misplaced key may itself be a secret.
        ensure!(
            allowed.contains(&name),
            "{path}.<unknown>: unknown field; allowed fields: {}",
            allowed.join(", ")
        );
    }
    Ok(())
}

fn text<'a>(value: &'a Value, path: &str) -> Result<&'a str> {
    value
        .as_str()
        .with_context(|| format!("{path}: expected a string"))
}

fn unsigned(value: &Value, path: &str) -> Result<u64> {
    value
        .as_u64()
        .with_context(|| format!("{path}: expected a nonnegative integer"))
}

fn count(map: &Mapping, name: &str, default: usize, path: &str) -> Result<usize> {
    match field(map, name) {
        Some(value) => usize::try_from(unsigned(value, &format!("{path}.{name}"))?)
            .with_context(|| format!("{path}.{name}: integer is too large")),
        None => Ok(default),
    }
}

fn duration(map: &Mapping, name: &str, default: u64, seconds: bool, path: &str) -> Result<u64> {
    let Some(value) = field(map, name) else {
        return Ok(default);
    };
    let path = format!("{path}.{name}");
    let value = text(value, &path)?;
    let (number, multiplier) = if let Some(number) = value.strip_suffix("ms") {
        (number, 1u64)
    } else if let Some(number) = value.strip_suffix('s') {
        (number, 1000)
    } else if let Some(number) = value.strip_suffix('m') {
        (number, 60_000)
    } else if let Some(number) = value.strip_suffix('h') {
        (number, 3_600_000)
    } else {
        anyhow::bail!("{path}: expected a positive integer followed by ms, s, m or h");
    };
    ensure!(
        !number.is_empty() && number.bytes().all(|byte| byte.is_ascii_digit()),
        "{path}: expected a positive integer followed by ms, s, m or h"
    );
    let milliseconds = number
        .parse::<u64>()
        .ok()
        .and_then(|number| number.checked_mul(multiplier))
        .filter(|number| *number > 0)
        .with_context(|| {
            format!("{path}: duration must be positive and fit in 64-bit milliseconds")
        })?;
    if seconds {
        ensure!(
            milliseconds.is_multiple_of(1000),
            "{path}: duration must be a whole number of seconds"
        );
        Ok(milliseconds / 1000)
    } else {
        Ok(milliseconds)
    }
}

fn network(map: &Mapping, path: &str) -> Result<Network> {
    match field(map, "protocol") {
        None => Ok(Network::Tcp),
        Some(value) => match text(value, &format!("{path}.protocol"))? {
            "tcp" => Ok(Network::Tcp),
            "udp" => Ok(Network::Udp),
            _ => anyhow::bail!("{path}.protocol: expected tcp or udp"),
        },
    }
}

fn socket(value: &Value, path: &str) -> Result<SocketAddr> {
    text(value, path)?
        .parse()
        .map_err(|_| anyhow::anyhow!("{path}: expected an IP address and port"))
}

fn file_path(value: &Value, path: &str) -> Result<PathBuf> {
    let value = text(value, path)?;
    ensure!(!value.is_empty(), "{path}: file path must not be empty");
    Ok(PathBuf::from(value))
}

pub(crate) fn validate_auth_key(key: &str) -> Result<()> {
    ensure!(
        key != "REPLACE_WITH_SAME_RANDOM_SECRET_ON_BOTH_SIDES",
        "replace the example auth_key on both sides; use --generate-key"
    );
    ensure!(
        (32..=1024).contains(&key.len()) && !key.trim().is_empty(),
        "auth_key must contain 32..1024 bytes; generate a random key and configure it on both sides"
    );
    ensure!(
        !key.contains(['\r', '\n']),
        "auth_key must be a single line without CR or LF"
    );
    Ok(())
}

fn valid_instance_name(name: &str) -> bool {
    !name.is_empty()
        && name.len() <= 64
        && name
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'_' || b == b'-')
}

/// Each map key is a stable identity used to apply only affected instances.
/// An explicit `instances: {}` keeps the process running with no listeners.
#[derive(Clone, PartialEq, Eq)]
pub struct ServiceConfig {
    pub instances: BTreeMap<String, Config>,
}

impl ServiceConfig {
    pub fn load(path: &Path) -> Result<Self> {
        Self::load_source(path, &read_source(path)?)
    }

    /// Parse YAML (the primary format). A single-instance YAML document is also accepted.
    pub fn parse(source: &str) -> Result<Self> {
        check_source_size(source)?;
        // The Value deserializer rejects duplicate mapping keys at every depth,
        // before converting an instances mapping into a BTreeMap.
        let value: Value = serde_yaml_ng::from_str(source).map_err(yaml_error)?;
        let mapping = object(&value, "configuration")?;
        let mut config = if let Some(instances) = field(mapping, "instances") {
            fields(mapping, &["instances"], "configuration")?;
            let mut parsed = BTreeMap::new();
            for (name, value) in object(instances, "instances")? {
                let name = text(name, "instances.<name>")?;
                ensure!(
                    valid_instance_name(name),
                    "instances.<name>: names must be 1..64 ASCII letters/digits/_/-"
                );
                parsed.insert(
                    name.to_owned(),
                    Config::from_value(value, &format!("instances.{name}"))?,
                );
            }
            Self { instances: parsed }
        } else {
            let instance = Config::from_value(&value, "instance")?;
            Self {
                instances: BTreeMap::from([("default".into(), instance)]),
            }
        };
        config.validate()?;
        config.canonicalize();
        Ok(config)
    }

    /// Certificate paths are resolved against the YAML configuration file's directory.
    pub fn load_source(path: &Path, source: &str) -> Result<Self> {
        ensure_yaml_path(path)?;
        let mut config = Self::parse(source)?;
        config.validate()?;
        for instance in config.instances.values_mut() {
            instance.resolve_paths(path);
        }
        config.canonicalize();
        Ok(config)
    }

    fn canonicalize(&mut self) {
        for instance in self.instances.values_mut() {
            instance.canonicalize();
        }
    }

    pub fn validate(&self) -> Result<()> {
        ensure!(
            self.instances.len() <= 64,
            "at most 64 instances are allowed"
        );
        let mut bindings: HashMap<(Network, u16), AddressBindings> = HashMap::new();
        for (name, instance) in &self.instances {
            ensure!(
                valid_instance_name(name),
                "instance names must be 1..64 ASCII letters/digits/_/-"
            );
            instance
                .validate()
                .with_context(|| format!("invalid instance '{name}'"))?;
            if let Some(address) = instance.listen {
                ensure!(address.port() > 0, "server listener port must be nonzero");
                for network in [Network::Tcp, Network::Udp] {
                    if (network == Network::Tcp && instance.uses_http())
                        || (network == Network::Udp && instance.uses_webtransport())
                    {
                        bindings
                            .entry((network, address.port()))
                            .or_default()
                            .insert(address, name)?;
                    }
                }
            }
            for listener in &instance.listeners {
                bindings
                    .entry((listener.protocol, listener.listen.port()))
                    .or_default()
                    .insert(listener.listen, name)?;
            }
            if let Some(socks5) = &instance.socks5
                && let Some(address) = socks5.listen
            {
                bindings
                    .entry((Network::Tcp, address.port()))
                    .or_default()
                    .insert(address, name)?;
            }
        }
        Ok(())
    }
}

#[derive(Default)]
struct AddressBindings {
    addresses: HashMap<IpAddr, String>,
    first_v4: Option<String>,
    first_v6: Option<String>,
}

impl AddressBindings {
    fn insert(&mut self, address: SocketAddr, instance: &str) -> Result<()> {
        // A v4-mapped IPv6 address occupies the same IPv4 endpoint. Treat IPv6
        // wildcard binds conservatively as dual-stack across supported platforms.
        let ip = match address.ip() {
            IpAddr::V6(ip) => ip.to_ipv4_mapped().map_or(IpAddr::V6(ip), IpAddr::V4),
            ip => ip,
        };
        let v4_any = IpAddr::V4(std::net::Ipv4Addr::UNSPECIFIED);
        let v6_any = IpAddr::V6(std::net::Ipv6Addr::UNSPECIFIED);
        let conflict = self
            .addresses
            .get(&ip)
            .or_else(|| self.addresses.get(&v6_any))
            .or_else(|| match ip {
                IpAddr::V4(ip) if ip.is_unspecified() => self.first_v4.as_ref(),
                IpAddr::V4(_) => self.addresses.get(&v4_any),
                IpAddr::V6(ip) if ip.is_unspecified() => {
                    self.first_v4.as_ref().or(self.first_v6.as_ref())
                }
                _ => None,
            });
        if let Some(other) = conflict {
            anyhow::bail!(
                "overlapping listener addresses in instances '{other}' and '{instance}' at port {}",
                address.port()
            );
        }
        if ip.is_ipv4() {
            self.first_v4.get_or_insert_with(|| instance.to_owned());
        } else {
            self.first_v6.get_or_insert_with(|| instance.to_owned());
        }
        self.addresses.insert(ip, instance.to_owned());
        Ok(())
    }
}

impl Config {
    pub fn load(path: &Path) -> Result<Self> {
        ensure_yaml_path(path)?;
        let mut config = Self::parse(&read_source(path)?)?;
        config.resolve_paths(path);
        Ok(config)
    }
    pub fn parse(source: &str) -> Result<Self> {
        check_source_size(source)?;
        let value: Value = serde_yaml_ng::from_str(source).map_err(yaml_error)?;
        let mut config = Self::from_value(&value, "instance")?;
        config.canonicalize();
        Ok(config)
    }
    fn from_value(value: &Value, path: &str) -> Result<Self> {
        const FIELDS: &[&str] = &[
            "mode",
            "auth_key",
            "auth_key_file",
            "listen",
            "server",
            "path",
            "tunnel_protocol",
            "tls",
            "connect_timeout",
            "heartbeat_interval",
            "peer_timeout",
            "reconnect",
            "max_connections",
            "max_http_connections",
            "h2_connections",
            "tuning",
            "udp_idle_timeout",
            "udp_queue_capacity",
            "forwards",
            "targets",
            "socks5",
        ];
        let map = object(value, path)?;
        fields(map, FIELDS, path)?;
        let mode = match text(required(map, "mode", path)?, &format!("{path}.mode"))? {
            "server" => Mode::Server,
            "client" => Mode::Client,
            _ => anyhow::bail!("{path}.mode: expected server or client"),
        };
        let forbidden = match mode {
            Mode::Server => &["server", "reconnect", "h2_connections"][..],
            Mode::Client => &["listen", "path", "max_http_connections"][..],
        };
        for name in forbidden {
            ensure!(
                field(map, name).is_none(),
                "{path}.{name}: field is not supported in {} mode",
                if mode == Mode::Server {
                    "server"
                } else {
                    "client"
                }
            );
        }
        let inline_key = field(map, "auth_key");
        let key_file = field(map, "auth_key_file");
        ensure!(
            inline_key.is_some() != key_file.is_some(),
            "{path}.auth_key: exactly one of auth_key or auth_key_file is required"
        );
        let auth_key = inline_key
            .map(|value| text(value, &format!("{path}.auth_key")).map(str::to_owned))
            .transpose()?
            .unwrap_or_default();
        let auth_key_file = key_file
            .map(|value| file_path(value, &format!("{path}.auth_key_file")))
            .transpose()?;
        let tunnel_protocol = match field(map, "tunnel_protocol") {
            None => TunnelProtocol::Auto,
            Some(value) => match text(value, &format!("{path}.tunnel_protocol"))? {
                "auto" => TunnelProtocol::Auto,
                "websocket" => TunnelProtocol::Websocket,
                "webtransport" => TunnelProtocol::Webtransport,
                "http2" => TunnelProtocol::Http2,
                "http1" => TunnelProtocol::Http1,
                _ => anyhow::bail!(
                    "{path}.tunnel_protocol: expected auto, webtransport, websocket, http2 or http1"
                ),
            },
        };
        let (mut tls_cert, mut tls_key, mut ca_cert) = (None, None, None);
        if let Some(value) = field(map, "tls") {
            let tls_path = format!("{path}.tls");
            let tls = object(value, &tls_path)?;
            fields(tls, &["cert", "key", "ca_cert"], &tls_path)?;
            match mode {
                Mode::Server => {
                    ensure!(
                        field(tls, "ca_cert").is_none(),
                        "{tls_path}.ca_cert: field is only supported in client mode"
                    );
                    tls_cert = Some(file_path(
                        required(tls, "cert", &tls_path)?,
                        &format!("{tls_path}.cert"),
                    )?);
                    tls_key = Some(file_path(
                        required(tls, "key", &tls_path)?,
                        &format!("{tls_path}.key"),
                    )?);
                }
                Mode::Client => {
                    for name in ["cert", "key"] {
                        ensure!(
                            field(tls, name).is_none(),
                            "{tls_path}.{name}: field is only supported in server mode"
                        );
                    }
                    ca_cert = Some(file_path(
                        required(tls, "ca_cert", &tls_path)?,
                        &format!("{tls_path}.ca_cert"),
                    )?);
                }
            }
        }
        let mut reconnect_min_ms = reconnect_min();
        let mut reconnect_max_ms = reconnect_max();
        if let Some(value) = field(map, "reconnect") {
            let reconnect_path = format!("{path}.reconnect");
            let reconnect = object(value, &reconnect_path)?;
            fields(
                reconnect,
                &["min_interval", "max_interval"],
                &reconnect_path,
            )?;
            reconnect_min_ms = duration(
                reconnect,
                "min_interval",
                reconnect_min(),
                false,
                &reconnect_path,
            )?;
            reconnect_max_ms = duration(
                reconnect,
                "max_interval",
                reconnect_max(),
                false,
                &reconnect_path,
            )?;
        }
        let mut tuning = Tuning::default();
        if let Some(value) = field(map, "tuning") {
            let tuning_path = format!("{path}.tuning");
            let map = object(value, &tuning_path)?;
            fields(
                map,
                &[
                    "buffer_size",
                    "h2_stream_window",
                    "h2_connection_window",
                    "h2_max_frame_size",
                    "h2_adaptive_window",
                ],
                &tuning_path,
            )?;
            tuning.buffer_size = count(map, "buffer_size", tuning.buffer_size, &tuning_path)?;
            for (name, output) in [
                ("h2_stream_window", &mut tuning.h2_stream_window),
                ("h2_connection_window", &mut tuning.h2_connection_window),
                ("h2_max_frame_size", &mut tuning.h2_max_frame_size),
            ] {
                if let Some(value) = field(map, name) {
                    *output = u32::try_from(unsigned(value, &format!("{tuning_path}.{name}"))?)
                        .with_context(|| {
                            format!("{tuning_path}.{name}: integer exceeds 32-bit range")
                        })?;
                }
            }
            if let Some(value) = field(map, "h2_adaptive_window") {
                tuning.h2_adaptive_window = value.as_bool().with_context(|| {
                    format!("{tuning_path}.h2_adaptive_window: expected a boolean")
                })?;
            }
        }
        let mut listeners = Vec::new();
        if let Some(value) = field(map, "forwards") {
            let sequence = value.as_sequence().with_context(|| {
                format!("{path}.forwards: expected a sequence; use [] for no forwards")
            })?;
            for (index, value) in sequence.iter().enumerate() {
                let forward_path = format!("{path}.forwards[{index}]");
                let forward = object(value, &forward_path)?;
                fields(forward, &["protocol", "listen", "target"], &forward_path)?;
                listeners.push(Listener {
                    protocol: network(forward, &forward_path)?,
                    listen: socket(
                        required(forward, "listen", &forward_path)?,
                        &format!("{forward_path}.listen"),
                    )?,
                    route: text(
                        required(forward, "target", &forward_path)?,
                        &format!("{forward_path}.target"),
                    )?
                    .to_owned(),
                });
            }
        }
        let mut targets = Vec::new();
        if let Some(value) = field(map, "targets") {
            for (name, value) in object(value, &format!("{path}.targets"))? {
                let name = text(name, &format!("{path}.targets.<name>"))?;
                ensure!(
                    valid_instance_name(name),
                    "{path}.targets.<name>: names must be 1..64 ASCII letters/digits/_/-"
                );
                let target_path = format!("{path}.targets.{name}");
                let target = object(value, &target_path)?;
                fields(target, &["protocol", "address"], &target_path)?;
                targets.push(Target {
                    protocol: network(target, &target_path)?,
                    name: name.to_owned(),
                    address: text(
                        required(target, "address", &target_path)?,
                        &format!("{target_path}.address"),
                    )?
                    .to_owned(),
                });
            }
        }
        let socks5 = if let Some(value) = field(map, "socks5") {
            let socks_path = format!("{path}.socks5");
            let socks = object(value, &socks_path)?;
            fields(socks, &["listen", "allow"], &socks_path)?;
            let listen = field(socks, "listen")
                .map(|value| socket(value, &format!("{socks_path}.listen")))
                .transpose()?;
            let allow = match field(socks, "allow") {
                None => Vec::new(),
                Some(value) => value
                    .as_sequence()
                    .with_context(|| format!("{socks_path}.allow: expected a sequence"))?
                    .iter()
                    .enumerate()
                    .map(|(index, value)| {
                        text(value, &format!("{socks_path}.allow[{index}]")).map(str::to_owned)
                    })
                    .collect::<Result<Vec<_>>>()?,
            };
            Some(Socks5Config { listen, allow })
        } else {
            None
        };
        let config = Self {
            mode,
            auth_key,
            auth_key_file,
            listen: if mode == Mode::Server {
                Some(socket(
                    required(map, "listen", path)?,
                    &format!("{path}.listen"),
                )?)
            } else {
                None
            },
            server: if mode == Mode::Client {
                Some(text(required(map, "server", path)?, &format!("{path}.server"))?.to_owned())
            } else {
                None
            },
            path: field(map, "path")
                .map(|value| text(value, &format!("{path}.path")).map(str::to_owned))
                .transpose()?
                .unwrap_or_else(default_path),
            tunnel_protocol,
            tls_cert,
            tls_key,
            ca_cert,
            connect_timeout_secs: duration(map, "connect_timeout", connect_timeout(), true, path)?,
            heartbeat_secs: duration(map, "heartbeat_interval", heartbeat(), true, path)?,
            peer_timeout_secs: duration(map, "peer_timeout", peer_timeout(), true, path)?,
            reconnect_min_ms,
            reconnect_max_ms,
            max_connections: count(map, "max_connections", max_connections(), path)?,
            max_http_connections: count(map, "max_http_connections", max_http(), path)?,
            h2_connections: count(map, "h2_connections", h2_connections(), path)?,
            tuning,
            udp_idle_timeout_secs: duration(map, "udp_idle_timeout", udp_idle(), true, path)?,
            udp_queue_capacity: count(map, "udp_queue_capacity", udp_queue(), path)?,
            listeners,
            targets,
            socks5,
        };
        config.validate_at(path)?;
        Ok(config)
    }
    fn resolve_paths(&mut self, file: &Path) {
        let base = file.parent().unwrap_or_else(|| Path::new("."));
        for path in [
            &mut self.tls_cert,
            &mut self.tls_key,
            &mut self.ca_cert,
            &mut self.auth_key_file,
        ]
        .into_iter()
        .flatten()
        {
            if path.is_relative() {
                *path = base.join(&*path);
            }
        }
    }
    fn canonicalize(&mut self) {
        self.listeners.sort_by(|a, b| {
            (a.listen, a.protocol as u8, &a.route).cmp(&(b.listen, b.protocol as u8, &b.route))
        });
        self.targets.sort_by(|a, b| a.name.cmp(&b.name));
        if let Some(socks5) = &mut self.socks5 {
            socks5.allow.sort();
        }
    }
    pub fn validate(&self) -> Result<()> {
        self.validate_at("instance")
    }
    fn validate_at(&self, path: &str) -> Result<()> {
        // A parsed file source has no resolved key yet. Snapshots resolve it before
        // preparing a runtime; an accepted runtime retains and revalidates that key.
        if self.auth_key_file.is_none() || !self.auth_key.is_empty() {
            validate_auth_key(&self.auth_key).with_context(|| format!("{path}.auth_key"))?;
        }
        if let Some(file) = &self.auth_key_file {
            ensure!(
                !file.as_os_str().is_empty(),
                "{path}.auth_key_file: file path must not be empty"
            );
        }
        ensure!(
            (1..=3600).contains(&self.connect_timeout_secs),
            "{path}.connect_timeout: must be 1s..1h"
        );
        ensure!(
            (1..=3600).contains(&self.heartbeat_secs),
            "{path}.heartbeat_interval: must be 1s..1h"
        );
        ensure!(
            self.peer_timeout_secs / 3 >= self.heartbeat_secs && self.peer_timeout_secs <= 86400,
            "{path}.peer_timeout: must be at least 3 * heartbeat_interval and at most 24h"
        );
        ensure!(
            self.reconnect_min_ms >= 100
                && self.reconnect_max_ms >= self.reconnect_min_ms
                && self.reconnect_max_ms <= 300_000,
            "{path}.reconnect: intervals must satisfy 100ms <= min_interval <= max_interval <= 5m"
        );
        ensure!(
            (1..=100_000).contains(&self.max_connections),
            "{path}.max_connections: must be 1..100000"
        );
        ensure!(
            (1..=64).contains(&self.h2_connections),
            "{path}.h2_connections: must be 1..64"
        );
        ensure!(
            self.listeners.len() <= 256 && self.targets.len() <= 256,
            "{path}: at most 256 forwards and 256 targets are allowed"
        );
        if let Some(socks5) = &self.socks5 {
            ensure!(
                socks5.listen.is_some() || !socks5.allow.is_empty(),
                "{path}.socks5: configure listen and/or allow"
            );
            if let Some(address) = socks5.listen {
                ensure!(
                    address.port() > 0,
                    "{path}.socks5.listen: port must be nonzero"
                );
            }
            ensure!(
                socks5.allow.len() <= 256,
                "{path}.socks5.allow: at most 256 entries are allowed"
            );
            for (index, allowed) in socks5.allow.iter().enumerate() {
                ensure!(
                    allowed == "*" || !allowed.is_empty(),
                    "{path}.socks5.allow[{index}]: target must not be empty"
                );
                if allowed != "*" {
                    let authority: hyper::http::uri::Authority = allowed.parse().map_err(|_| {
                        anyhow::anyhow!("{path}.socks5.allow[{index}]: expected host:port or *")
                    })?;
                    ensure!(
                        !authority.host().is_empty()
                            && authority.port_u16().is_some_and(|port| port > 0)
                            && !allowed.contains('@'),
                        "{path}.socks5.allow[{index}]: expected host:port with a nonzero port"
                    );
                }
            }
        }
        ensure!(
            (1..=86400).contains(&self.udp_idle_timeout_secs),
            "{path}.udp_idle_timeout: must be 1s..24h"
        );
        ensure!(
            (1..=1024).contains(&self.udp_queue_capacity),
            "{path}.udp_queue_capacity: must be 1..1024"
        );
        ensure!(
            (1024..=1_048_576).contains(&self.tuning.buffer_size),
            "{path}.tuning.buffer_size: must be 1024..1048576 bytes"
        );
        ensure!(
            (65_535..=0x7fff_ffff).contains(&self.tuning.h2_stream_window),
            "{path}.tuning.h2_stream_window: must be 65535..2147483647 bytes"
        );
        ensure!(
            (65_535..=0x7fff_ffff).contains(&self.tuning.h2_connection_window),
            "{path}.tuning.h2_connection_window: must be 65535..2147483647 bytes"
        );
        ensure!(
            (16_384..=16_777_215).contains(&self.tuning.h2_max_frame_size),
            "{path}.tuning.h2_max_frame_size: must be 16384..16777215 bytes"
        );
        match self.mode {
            Mode::Server => {
                ensure!(
                    self.listen.is_some() && self.server.is_none(),
                    "{path}.listen: server mode requires listen and does not accept server"
                );
                ensure!(
                    self.listen.is_some_and(|address| address.port() > 0),
                    "{path}.listen: port must be nonzero"
                );
                ensure!(
                    self.ca_cert.is_none(),
                    "{path}.tls.ca_cert: field is only supported in client mode"
                );
                ensure!(
                    self.tls_cert.is_some() == self.tls_key.is_some(),
                    "{path}.tls: cert and key must be configured together"
                );
                ensure!(
                    self.tunnel_protocol != TunnelProtocol::Webtransport || self.tls_cert.is_some(),
                    "{path}.tls: webtransport requires cert and key"
                );
                let minimum = match self.tunnel_protocol {
                    TunnelProtocol::Auto | TunnelProtocol::Http1 => 4,
                    TunnelProtocol::Websocket
                    | TunnelProtocol::Http2
                    | TunnelProtocol::Webtransport => 2,
                };
                ensure!(
                    (minimum..=400_000).contains(&self.max_http_connections),
                    "{path}.max_http_connections: must be {minimum}..400000 for the selected tunnel_protocol"
                );
                let parsed: hyper::http::uri::PathAndQuery = self
                    .path
                    .parse()
                    .map_err(|_| anyhow::anyhow!("{path}.path: invalid HTTP path"))?;
                ensure!(
                    self.path.starts_with('/')
                        && !self.path.starts_with("//")
                        && parsed.query().is_none()
                        && parsed.path() == self.path,
                    "{path}.path: must be an absolute path without query or fragment"
                );
                ensure!(
                    self.path != "/healthz",
                    "{path}.path: /healthz is reserved for health checks"
                );
            }
            Mode::Client => {
                ensure!(
                    self.listen.is_none() && self.server.is_some(),
                    "{path}.server: client mode requires server and does not accept listen"
                );
                ensure!(
                    self.tls_cert.is_none() && self.tls_key.is_none(),
                    "{path}.tls: cert and key are only supported in server mode"
                );
                let url = url::Url::parse(self.server.as_deref().unwrap())
                    .map_err(|_| anyhow::anyhow!("{path}.server: invalid URL"))?;
                ensure!(
                    matches!(url.scheme(), "http" | "https" | "ws" | "wss")
                        && url.host().is_some()
                        && url.username().is_empty()
                        && url.password().is_none()
                        && url.fragment().is_none(),
                    "{path}.server: expected an HTTP(S)/WS(S) URL without credentials or fragment"
                );
                ensure!(
                    self.tunnel_protocol != TunnelProtocol::Webtransport || url.scheme() == "https",
                    "{path}.server: webtransport requires an HTTPS URL"
                );
                ensure!(
                    !matches!(url.scheme(), "ws" | "wss")
                        || matches!(
                            self.tunnel_protocol,
                            TunnelProtocol::Auto | TunnelProtocol::Websocket
                        ),
                    "{path}.tunnel_protocol: ws:// and wss:// require auto or websocket"
                );
                ensure!(
                    matches!(url.scheme(), "https" | "wss") || self.ca_cert.is_none(),
                    "{path}.tls.ca_cert: requires an HTTPS or WSS server URL"
                );
            }
        }
        let mut names = HashSet::new();
        for target in &self.targets {
            ensure!(
                valid_instance_name(&target.name) && names.insert(&target.name),
                "{path}.targets.<name>: names must be unique, 1..64 ASCII letters/digits/_/-"
            );
            let authority: hyper::http::uri::Authority = target.address.parse().map_err(|_| {
                anyhow::anyhow!(
                    "{path}.targets.{}.address: invalid target address",
                    target.name
                )
            })?;
            ensure!(
                !authority.host().is_empty()
                    && authority.port_u16().is_some_and(|p| p > 0)
                    && !target.address.contains('@'),
                "{path}.targets.{}.address: expected host:port with a nonzero port",
                target.name
            );
        }
        let mut ports = HashSet::new();
        for (index, listener) in self.listeners.iter().enumerate() {
            ensure!(
                valid_instance_name(&listener.route),
                "{path}.forwards[{index}].target: expected 1..64 ASCII letters/digits/_/-"
            );
            ensure!(
                listener.listen.port() > 0 && ports.insert((listener.protocol, listener.listen)),
                "{path}.forwards[{index}].listen: addresses must be unique per protocol and ports must be nonzero"
            );
        }
        Ok(())
    }
    /// QUIC uses UDP on the same address as the HTTPS listener.
    pub(crate) fn uses_webtransport(&self) -> bool {
        self.tunnel_protocol == TunnelProtocol::Webtransport
            || (self.tunnel_protocol == TunnelProtocol::Auto && self.tls_cert.is_some())
    }
    pub(crate) fn uses_http(&self) -> bool {
        self.tunnel_protocol != TunnelProtocol::Webtransport
    }
    pub fn connect_timeout(&self) -> Duration {
        Duration::from_secs(self.connect_timeout_secs)
    }
    pub(crate) fn peer_timeout(&self) -> Duration {
        Duration::from_secs(self.peer_timeout_secs)
    }
    pub(crate) fn heartbeat(&self) -> Duration {
        Duration::from_secs(self.heartbeat_secs)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    const KEY: &str = "0123456789abcdef0123456789abcdef";
    const SERVER: &str =
        "mode: server\nauth_key: '0123456789abcdef0123456789abcdef'\nlisten: '127.0.0.1:8080'\n";
    const CLIENT: &str = "mode: client\nauth_key: '0123456789abcdef0123456789abcdef'\nserver: 'https://localhost/tunnel'\n";

    fn service(entries: &[(&str, &str)]) -> String {
        let mut source = String::from("instances:\n");
        for (name, config) in entries {
            source.push_str(&format!("  {name}:\n"));
            for line in config.lines() {
                source.push_str(&format!("    {line}\n"));
            }
        }
        source
    }

    fn error(source: &str) -> String {
        format!(
            "{:#}",
            ServiceConfig::parse(source)
                .err()
                .expect("must reject invalid YAML")
        )
    }

    #[test]
    fn webtransport_requires_tls_and_reserves_udp_listener() {
        assert!(Config::parse(&format!("{SERVER}tunnel_protocol: webtransport\n")).is_err());
        assert!(
            Config::parse(&format!(
                "{}tunnel_protocol: webtransport\n",
                CLIENT.replace("https://", "http://")
            ))
            .is_err()
        );
        let server = format!(
            "{SERVER}tunnel_protocol: webtransport\ntls: {{cert: cert.pem, key: key.pem}}\n"
        );
        assert!(Config::parse(&server).is_ok());
        assert!(Config::parse(&format!("{CLIENT}tunnel_protocol: webtransport\n")).is_ok());
        let conflict = format!(
            "{server}forwards:\n  - {{listen: '127.0.0.1:8080', target: dns, protocol: udp}}\n"
        );
        assert!(ServiceConfig::parse(&conflict).is_err());
        let tcp_allowed = conflict.replace("protocol: udp", "protocol: tcp");
        assert!(ServiceConfig::parse(&tcp_allowed).is_ok());
        assert!(ServiceConfig::parse(&tcp_allowed.replace("webtransport", "auto")).is_err());
    }

    #[test]
    fn default_values_and_single_and_multiple_instances() {
        let one = ServiceConfig::parse(SERVER).unwrap();
        assert_eq!(one.instances.len(), 1);
        let config = &one.instances["default"];
        assert!(*config == Config::parse(SERVER).unwrap());
        assert_eq!(config.path, "/tunnel");
        assert_eq!(config.tunnel_protocol, TunnelProtocol::Auto);
        assert_eq!(config.connect_timeout_secs, 10);
        assert_eq!(config.heartbeat_secs, 15);
        assert_eq!(config.peer_timeout_secs, 90);
        assert_eq!(config.reconnect_min_ms, 250);
        assert_eq!(config.reconnect_max_ms, 10_000);
        assert_eq!(config.max_connections, 1024);
        assert_eq!(config.max_http_connections, 4096);
        assert_eq!(config.h2_connections, 1);
        assert_eq!(config.udp_idle_timeout_secs, 60);
        assert_eq!(config.udp_queue_capacity, 32);
        assert!(config.auth_key_file.is_none());
        assert!(config.listeners.is_empty() && config.targets.is_empty());
        let multi =
            ServiceConfig::parse(&service(&[("edge", SERVER), ("upstream", CLIENT)])).unwrap();
        assert_eq!(multi.instances.len(), 2);
        assert!(multi.instances["edge"].mode == Mode::Server);
        assert!(multi.instances["upstream"].mode == Mode::Client);
        assert!(
            ServiceConfig::parse("instances: {}\n")
                .unwrap()
                .instances
                .is_empty()
        );
        for empty in ["", "{}", "instances:", "instances: []", "- server"] {
            assert!(ServiceConfig::parse(empty).is_err(), "accepted {empty}");
        }
    }

    #[test]
    fn both_roles_accept_forward_and_target_rules_without_local_reference_requirement() {
        for base in [SERVER, CLIENT] {
            let config = Config::parse(&format!(
                "{base}forwards:\n  - listen: '127.0.0.1:19000'\n    target: peer-tcp\n  - protocol: udp\n    listen: '127.0.0.1:19000'\n    target: peer-udp\ntargets:\n  local-tcp:\n    address: '127.0.0.1:22'\n  local-udp:\n    protocol: udp\n    address: 'localhost:53'\n"
            )).unwrap();
            assert_eq!(config.listeners.len(), 2);
            assert_eq!(config.targets.len(), 2);
            assert_eq!(config.listeners[0].protocol, Network::Tcp);
            assert_eq!(config.listeners[1].protocol, Network::Udp);
            assert_eq!(config.targets[0].name, "local-tcp");
            assert_eq!(config.targets[0].protocol, Network::Tcp);
            assert_eq!(config.targets[1].protocol, Network::Udp);
            assert_eq!(config.listeners[0].route, "peer-tcp");
            assert!(Config::parse(&format!("{base}forwards: []\ntargets: {{}}\n")).is_ok());
        }
    }

    #[test]
    fn explicit_cross_role_fields_are_rejected_even_when_null_or_default() {
        for (base, fields) in [
            (SERVER, &["server", "reconnect", "h2_connections"][..]),
            (CLIENT, &["listen", "path", "max_http_connections"][..]),
        ] {
            for field in fields {
                for value in ["null", "1", "{}", "'/tunnel'"] {
                    let source = service(&[("edge", &format!("{base}{field}: {value}\n"))]);
                    let message = error(&source);
                    assert!(
                        message.contains(&format!("instances.edge.{field}")),
                        "{message}"
                    );
                    assert!(message.contains("not supported"), "{message}");
                }
            }
        }
    }

    #[test]
    fn auth_sources_are_exclusive_and_file_paths_do_not_read_during_parse() {
        let from_file = SERVER.replace(
            &format!("auth_key: '{KEY}'"),
            "auth_key_file: absent-secret.key",
        );
        let mut config = Config::parse(&from_file).unwrap();
        assert!(config.auth_key.is_empty());
        assert_eq!(
            config.auth_key_file,
            Some(PathBuf::from("absent-secret.key"))
        );
        config.validate().unwrap();
        config.auth_key = KEY.into();
        config.validate().unwrap();
        config.auth_key = "short".into();
        assert!(config.validate().is_err());
        for source in [
            SERVER.replace(&format!("auth_key: '{KEY}'\n"), ""),
            format!("{SERVER}auth_key_file: key.txt\n"),
            SERVER.replace(&format!("auth_key: '{KEY}'"), "auth_key: null"),
            SERVER.replace(&format!("auth_key: '{KEY}'"), "auth_key_file: null"),
            SERVER.replace(&format!("auth_key: '{KEY}'"), "auth_key_file: ''"),
            format!("{SERVER}auth_key_file: null\n"),
        ] {
            assert!(Config::parse(&source).is_err());
        }
        for key in [
            "".to_owned(),
            "short".into(),
            " ".repeat(32),
            "x".repeat(1025),
            format!("{KEY}\n"),
            format!("{KEY}\r"),
            "REPLACE_WITH_SAME_RANDOM_SECRET_ON_BOTH_SIDES".into(),
        ] {
            assert!(validate_auth_key(&key).is_err());
        }
        for key in ["x".repeat(32), "x".repeat(1024), format!(" {KEY} ")] {
            validate_auth_key(&key).unwrap();
        }
    }

    #[test]
    fn duration_units_are_exact_and_normalize_before_equality() {
        let a = format!(
            "{CLIENT}connect_timeout: 10000ms\nheartbeat_interval: 15s\npeer_timeout: 90s\nudp_idle_timeout: 1m\nreconnect:\n  min_interval: 250ms\n  max_interval: 10s\n"
        );
        let b = format!(
            "{CLIENT}connect_timeout: 10s\nheartbeat_interval: 15000ms\npeer_timeout: 90000ms\nudp_idle_timeout: 60s\nreconnect:\n  min_interval: 250ms\n  max_interval: 10000ms\n"
        );
        assert!(Config::parse(&a).unwrap() == Config::parse(&b).unwrap());
        let maximum = Config::parse(&format!("{CLIENT}connect_timeout: 1h\nheartbeat_interval: 1h\npeer_timeout: 24h\nudp_idle_timeout: 24h\nreconnect:\n  min_interval: 100ms\n  max_interval: 5m\n")).unwrap();
        assert_eq!(maximum.connect_timeout_secs, 3600);
        assert_eq!(maximum.peer_timeout_secs, 86400);
        assert_eq!(maximum.udp_idle_timeout_secs, 86400);
        assert_eq!(maximum.reconnect_max_ms, 300_000);
        assert!(
            Config::parse(&format!(
                "{CLIENT}reconnect: {{ min_interval: 100ms, max_interval: 100ms }}\n"
            ))
            .is_ok()
        );
    }

    #[test]
    fn invalid_duration_types_formats_overflow_and_ranges_are_rejected() {
        for value in [
            "10",
            "null",
            "false",
            "[]",
            "{}",
            "'10'",
            "'0s'",
            "'-1s'",
            "'+1s'",
            "'1.5s'",
            "'1s500ms'",
            "' 1s'",
            "'1s '",
            "'1S'",
            "'ms'",
            "'18446744073709551616ms'",
            "'18446744073709551615h'",
            "'1500ms'",
        ] {
            for field in [
                "connect_timeout",
                "heartbeat_interval",
                "peer_timeout",
                "udp_idle_timeout",
            ] {
                let message = error(&format!("{SERVER}{field}: {value}\n"));
                assert!(message.contains(field), "{field} {value}: {message}");
            }
        }
        for field in [
            "connect_timeout: 3601s",
            "heartbeat_interval: 3601s",
            "peer_timeout: 44s",
            "peer_timeout: 86401s",
            "udp_idle_timeout: 86401s",
        ] {
            assert!(Config::parse(&format!("{SERVER}{field}\n")).is_err());
        }
        for reconnect in [
            "{ min_interval: 99ms }",
            "{ min_interval: 11s }",
            "{ max_interval: 99ms }",
            "{ max_interval: 300001ms }",
            "{ min_interval: 1.5s }",
            "{ min_interval: 250 }",
        ] {
            assert!(Config::parse(&format!("{CLIENT}reconnect: {reconnect}\n")).is_err());
        }
    }

    #[test]
    fn grouped_tls_is_strict_and_role_specific() {
        let server = Config::parse(&format!(
            "{SERVER}tls: {{ cert: cert.pem, key: key.pem }}\n"
        ))
        .unwrap();
        assert_eq!(server.tls_cert, Some(PathBuf::from("cert.pem")));
        assert_eq!(server.tls_key, Some(PathBuf::from("key.pem")));
        let client = Config::parse(&format!("{CLIENT}tls: {{ ca_cert: ca.pem }}\n")).unwrap();
        assert_eq!(client.ca_cert, Some(PathBuf::from("ca.pem")));
        for (base, tls) in [
            (SERVER, "{}"),
            (CLIENT, "{}"),
            (SERVER, "null"),
            (CLIENT, "null"),
            (SERVER, "{ cert: cert.pem }"),
            (SERVER, "{ key: key.pem }"),
            (SERVER, "{ cert: cert.pem, key: null }"),
            (SERVER, "{ cert: cert.pem, key: key.pem, ca_cert: null }"),
            (CLIENT, "{ ca_cert: ca.pem, cert: null }"),
            (CLIENT, "{ ca_cert: ca.pem, key: null }"),
            (CLIENT, "{ ca_cert: '' }"),
        ] {
            assert!(
                Config::parse(&format!("{base}tls: {tls}\n")).is_err(),
                "accepted {tls}"
            );
        }
        for (base, tls, field) in [
            (SERVER, "{ ca_cert: null }", "ca_cert"),
            (CLIENT, "{ cert: null }", "cert"),
            (CLIENT, "{ key: null }", "key"),
        ] {
            let message = error(&format!("{base}tls: {tls}\n"));
            assert!(message.contains(&format!("instance.tls.{field}")));
        }
        assert!(
            Config::parse(&format!(
                "{}tls: {{ ca_cert: ca.pem }}\n",
                CLIENT.replace("https:", "http:")
            ))
            .is_err()
        );
    }

    #[test]
    fn tunnel_protocols_and_url_schemes_preserve_explicit_ws_rules() {
        for (value, expected) in [
            ("auto", TunnelProtocol::Auto),
            ("websocket", TunnelProtocol::Websocket),
            ("http2", TunnelProtocol::Http2),
            ("http1", TunnelProtocol::Http1),
        ] {
            assert_eq!(
                Config::parse(&format!("{SERVER}tunnel_protocol: {value}\n"))
                    .unwrap()
                    .tunnel_protocol,
                expected
            );
        }
        for invalid in [
            "ws", "wss", "http", "https", "h1", "h2", "http1.1", "quic", "null", "true", "1",
        ] {
            assert!(Config::parse(&format!("{SERVER}tunnel_protocol: {invalid}\n")).is_err());
        }
        for scheme in ["http", "https", "ws", "wss"] {
            let base = CLIENT.replace("https", scheme);
            for protocol in ["auto", "websocket", "http2", "http1"] {
                let source = format!("{base}tunnel_protocol: {protocol}\n");
                let valid =
                    !matches!(scheme, "ws" | "wss") || matches!(protocol, "auto" | "websocket");
                assert_eq!(Config::parse(&source).is_ok(), valid);
                assert_eq!(
                    Config::parse(&format!("{source}tls: {{ ca_cert: ca.pem }}\n")).is_ok(),
                    valid && matches!(scheme, "https" | "wss")
                );
            }
        }
    }

    #[test]
    fn server_reserved_path_and_protocol_specific_http_capacity_are_checked() {
        for mode in ["auto", "websocket", "http2", "http1"] {
            assert!(
                Config::parse(&format!(
                    "{SERVER}tunnel_protocol: {mode}\npath: /healthz\n"
                ))
                .is_err()
            );
            for count in [1, 2, 3, 4, 400_000, 400_001] {
                let minimum = if matches!(mode, "auto" | "http1") {
                    4
                } else {
                    2
                };
                assert_eq!(
                    Config::parse(&format!(
                        "{SERVER}tunnel_protocol: {mode}\nmax_http_connections: {count}\n"
                    ))
                    .is_ok(),
                    (minimum..=400_000).contains(&count)
                );
            }
        }
        for invalid in ["relative", "//other/path", "/tunnel?q=1"] {
            assert!(Config::parse(&format!("{SERVER}path: '{invalid}'\n")).is_err());
        }
    }

    #[test]
    fn old_schema_fields_shapes_and_aliases_are_rejected() {
        for field in [
            "transport: auto",
            "protocol: auto",
            "listeners: []",
            "tls_cert: cert.pem",
            "tls_key: key.pem",
            "ca_cert: ca.pem",
            "connect_timeout_secs: 10",
            "heartbeat_secs: 15",
            "peer_timeout_secs: 90",
            "reconnect_min_ms: 250",
            "reconnect_max_ms: 10000",
            "udp_idle_timeout_secs: 60",
            "reload_interval_ms: 1000",
        ] {
            assert!(
                Config::parse(&format!("{SERVER}{field}\n")).is_err(),
                "accepted {field}"
            );
            assert!(
                ServiceConfig::parse(&service(&[("edge", &format!("{SERVER}{field}\n"))])).is_err()
            );
        }
        for suffix in [
            "targets: []\n",
            "targets: [ { name: ssh, address: '127.0.0.1:22' } ]\n",
            "targets: { ssh: { name: ssh, address: '127.0.0.1:22' } }\n",
            "forwards: [ { listen: '127.0.0.1:19000', route: ssh } ]\n",
            "targets: { ssh: '127.0.0.1:22' }\n",
            "forwards: {}\n",
            "forwards: null\n",
            "targets: null\n",
            "tuning: null\n",
        ] {
            assert!(
                Config::parse(&format!("{SERVER}{suffix}")).is_err(),
                "accepted {suffix}"
            );
        }
        assert!(ServiceConfig::parse("reload_interval_ms: 1000\ninstances: {}\n").is_err());
    }

    #[test]
    fn errors_have_safe_field_paths_without_scalar_values() {
        let cases = [
            (
                format!("{SERVER}tunnel_protocol: '{KEY}'\n"),
                "instances.edge.tunnel_protocol",
            ),
            (
                format!(
                    "{SERVER}forwards: [ {{ listen: '127.0.0.1:19000', target: ssh, protocol: '{KEY}' }} ]\n"
                ),
                "instances.edge.forwards[0].protocol",
            ),
            (
                format!("{SERVER}targets: {{ ssh: {{ address: [ '{KEY}' ] }} }}\n"),
                "instances.edge.targets.ssh.address",
            ),
            (
                format!("{SERVER}tuning: {{ h2_stream_window: '{KEY}' }}\n"),
                "instances.edge.tuning.h2_stream_window",
            ),
            (
                format!("{SERVER}tls: {{ cert: cert.pem, key: [ '{KEY}' ] }}\n"),
                "instances.edge.tls.key",
            ),
            (
                SERVER.replace("mode: server", &format!("mode: '{KEY}'")),
                "instances.edge.mode",
            ),
            (
                format!("{SERVER}unknown: '{KEY}'\n"),
                "instances.edge.<unknown>",
            ),
            (format!("{SERVER}'{KEY}': 1\n"), "instances.edge.<unknown>"),
        ];
        for (source, expected_path) in cases {
            let message = error(&service(&[("edge", &source)]));
            assert!(message.contains(expected_path), "{message}");
            assert!(!message.contains(KEY), "{message}");
        }
        let missing = SERVER.replace(&format!("auth_key: '{KEY}'\n"), "");
        assert!(error(&service(&[("edge", &missing)])).contains("instances.edge.auth_key"));
    }

    #[test]
    fn duplicate_keys_and_syntax_errors_are_rejected_without_secrets() {
        for source in [
            format!("{SERVER}auth_key: '{KEY}'\n"),
            service(&[("edge", SERVER), ("edge", SERVER)]),
            format!("{}instances: {{}}\n", service(&[("edge", SERVER)])),
            format!(
                "{SERVER}targets: {{ ssh: {{ address: '127.0.0.1:22' }}, ssh: {{ address: '{KEY}' }} }}\n"
            ),
            format!(
                "{SERVER}forwards: [ {{ listen: '127.0.0.1:19000', target: ssh, target: '{KEY}' }} ]\n"
            ),
            format!("{SERVER}tls: {{ cert: cert.pem, key: key.pem, key: '{KEY}' }}\n"),
            format!("{SERVER}auth_key: ['{KEY}'\n"),
        ] {
            let message = error(&source);
            assert!(!message.contains(KEY), "{message}");
        }
    }

    #[test]
    fn named_target_and_forward_semantic_errors_identify_the_rule() {
        for (suffix, path) in [
            (
                "targets: { ssh: { address: '127.0.0.1:0' } }",
                "targets.ssh.address",
            ),
            (
                "targets: { ssh: { address: 'invalid' } }",
                "targets.ssh.address",
            ),
            (
                "targets: { 'bad/name': { address: '127.0.0.1:22' } }",
                "targets.<name>",
            ),
            (
                "forwards: [ { listen: '127.0.0.1:0', target: ssh } ]",
                "forwards[0].listen",
            ),
            (
                "forwards: [ { listen: '127.0.0.1:19000', target: 'bad/name' } ]",
                "forwards[0].target",
            ),
            ("tuning: { h2_stream_window: 1 }", "tuning.h2_stream_window"),
            ("udp_queue_capacity: 0", "udp_queue_capacity"),
            ("max_connections: 0", "max_connections"),
        ] {
            assert!(error(&format!("{SERVER}{suffix}\n")).contains(path));
        }
    }

    #[test]
    fn semantic_equality_ignores_map_and_forward_order_and_explicit_defaults() {
        let a = format!(
            "{SERVER}targets:\n  b: {{ address: '127.0.0.1:22' }}\n  a: {{ address: '127.0.0.1:3000' }}\nforwards:\n  - {{ listen: '127.0.0.1:10022', target: b }}\n  - {{ listen: '127.0.0.1:13000', target: a }}\n"
        );
        let b = format!(
            "# comment\nforwards:\n  - {{ target: a, listen: '127.0.0.1:13000', protocol: tcp }}\n  - {{ target: b, listen: '127.0.0.1:10022' }}\ntargets:\n  a: {{ protocol: tcp, address: '127.0.0.1:3000' }}\n  b: {{ address: '127.0.0.1:22' }}\n{SERVER}tunnel_protocol: auto\nconnect_timeout: 10000ms\n"
        );
        assert!(ServiceConfig::parse(&a).unwrap() == ServiceConfig::parse(&b).unwrap());
        assert!(Config::parse(&a).unwrap() == Config::parse(&b).unwrap());
        assert!(
            ServiceConfig::parse(&a).unwrap()
                != ServiceConfig::parse(&b.replace(":3000", ":3001")).unwrap()
        );
    }

    #[test]
    fn instance_and_rule_limits_remain_bounded() {
        for name in ["''", "'bad/name'", "'bad name'", "'bad\\nname'"] {
            assert!(ServiceConfig::parse(&service(&[(name, SERVER)])).is_err());
        }
        assert!(ServiceConfig::parse(&service(&[(&"x".repeat(65), SERVER)])).is_err());
        let entries: Vec<_> = (0..65).map(|i| (format!("client-{i}"), CLIENT)).collect();
        let borrowed: Vec<_> = entries
            .iter()
            .map(|(name, config)| (name.as_str(), *config))
            .collect();
        assert!(ServiceConfig::parse(&service(&borrowed)).is_err());
        assert!(ServiceConfig::parse(&service(&borrowed[..64])).is_ok());
        let targets = (0..257)
            .map(|i| format!("  target-{i}: {{ address: '127.0.0.1:22' }}\n"))
            .collect::<String>();
        assert!(Config::parse(&format!("{SERVER}targets:\n{targets}")).is_err());
        let forwards = (0..257)
            .map(|i| {
                format!(
                    "  - {{ listen: '127.0.0.1:{}', target: ssh }}\n",
                    20_000 + i
                )
            })
            .collect::<String>();
        assert!(Config::parse(&format!("{CLIENT}forwards:\n{forwards}")).is_err());
    }

    #[test]
    fn overlapping_listeners_include_wildcards_and_mapped_ipv4_but_allow_tcp_udp() {
        for (a, b) in [
            ("127.0.0.1:8080", "127.0.0.1:8080"),
            ("0.0.0.0:8080", "127.0.0.1:8080"),
            ("127.0.0.1:8080", "0.0.0.0:8080"),
            ("[::]:8080", "127.0.0.1:8080"),
            ("127.0.0.1:8080", "[::]:8080"),
            ("[::]:8080", "[::1]:8080"),
            ("[::1]:8080", "[::]:8080"),
            ("[::ffff:127.0.0.1]:8080", "127.0.0.1:8080"),
        ] {
            let first = SERVER.replace("127.0.0.1:8080", a);
            let second = SERVER.replace("127.0.0.1:8080", b);
            assert!(ServiceConfig::parse(&service(&[("a", &first), ("b", &second)])).is_err());
        }
        assert!(
            ServiceConfig::parse(&format!(
                "{SERVER}forwards: [ {{ listen: '0.0.0.0:8080', target: app }} ]\n"
            ))
            .is_err()
        );
        let second = SERVER.replace("127.0.0.1:8080", "127.0.0.2:8080");
        assert!(ServiceConfig::parse(&service(&[("a", SERVER), ("b", &second)])).is_ok());
        assert!(
            ServiceConfig::parse(&format!(
                "{SERVER}forwards: [ {{ protocol: udp, listen: '0.0.0.0:8080', target: app }} ]\n"
            ))
            .is_ok()
        );
        assert!(Config::parse(&SERVER.replace(":8080", ":0")).is_err());
    }

    #[test]
    fn source_size_extension_and_relative_resource_paths() {
        let directory = tempfile::tempdir().unwrap();
        let path = directory.path().join("service.yml");
        let source = format!(
            "{}tls: {{ cert: cert.pem, key: secrets/key.pem }}\n",
            SERVER.replace(
                &format!("auth_key: '{KEY}'"),
                "auth_key_file: secrets/auth.key"
            )
        );
        // Only the YAML exists. Parsing/loading does not read resource files.
        std::fs::write(&path, &source).unwrap();
        let config = ServiceConfig::load(&path).unwrap();
        let instance = &config.instances["default"];
        assert_eq!(
            instance.tls_cert.as_deref(),
            Some(directory.path().join("cert.pem").as_path())
        );
        assert_eq!(
            instance.tls_key.as_deref(),
            Some(directory.path().join("secrets/key.pem").as_path())
        );
        assert_eq!(
            instance.auth_key_file.as_deref(),
            Some(directory.path().join("secrets/auth.key").as_path())
        );
        assert!(instance.auth_key.is_empty());
        assert!(Config::load(&path).unwrap() == *instance);
        let client =
            ServiceConfig::load_source(&path, &format!("{CLIENT}tls: {{ ca_cert: trust.pem }}\n"))
                .unwrap();
        assert_eq!(
            client.instances["default"].ca_cert.as_deref(),
            Some(directory.path().join("trust.pem").as_path())
        );
        assert!(ServiceConfig::load_source(&directory.path().join("config.YAML"), SERVER).is_ok());
        assert!(ServiceConfig::load_source(&directory.path().join("config.toml"), SERVER).is_err());
        let huge = format!("#{}", "x".repeat(MAX_CONFIG_BYTES));
        std::fs::write(&path, &huge).unwrap();
        assert!(read_source(&path).is_err());
        assert!(ServiceConfig::parse(&huge).is_err());
        assert!(Config::parse(&huge).is_err());
    }

    #[test]
    fn socks5_configuration_is_symmetric_and_validates_targets() {
        let source = format!(
            "{SERVER}socks5:\n  listen: '127.0.0.1:1080'\n  allow:\n    - 'DB.INTERNAL:5432'\n    - '*'\n"
        );
        let config = Config::parse(&source).unwrap();
        let socks5 = config.socks5.as_ref().unwrap();
        assert_eq!(socks5.listen.unwrap().port(), 1080);
        assert_eq!(socks5.allow, vec!["*", "DB.INTERNAL:5432"]);

        for invalid in [
            format!("{SERVER}socks5: {{ allow: [''] }}\n"),
            format!("{SERVER}socks5: {{ allow: ['localhost'] }}\n"),
            format!("{SERVER}socks5: {{ allow: ['127.0.0.1:0'] }}\n"),
            format!("{SERVER}socks5: {{ listen: '127.0.0.1:0' }}\n"),
            format!("{SERVER}socks5: {{}}\n"),
        ] {
            assert!(Config::parse(&invalid).is_err(), "accepted {invalid}");
        }
    }
}
