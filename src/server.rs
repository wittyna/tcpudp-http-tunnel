use std::{
    collections::HashMap,
    convert::Infallible,
    future::Future,
    pin::Pin,
    sync::{Arc, Mutex},
    time::Duration,
};

use anyhow::{Context, Result, ensure};
use http_body_util::{BodyExt, Limited};
use hyper::{Method, Request, Response, StatusCode, body::Incoming, header, service::service_fn};
use hyper_util::{
    rt::{TokioExecutor, TokioIo, TokioTimer},
    server::conn::auto,
};
use tokio::{
    io::{AsyncReadExt, AsyncWriteExt, BufReader},
    net::{TcpListener, TcpStream},
    sync::{Notify, OwnedSemaphorePermit, Semaphore, oneshot},
    time::timeout,
};
use tokio_rustls::TlsAcceptor;
use tokio_util::{sync::CancellationToken, task::TaskTracker};
use tracing::{debug, info, warn};

use crate::stream::{self, BodyReader, WireBody};
use crate::tuning::Tuning;
use crate::{BoxTransport, Protocol, TunnelTransport, auth_header, websocket};

/// The future owns the transport until its complete lifetime ends, including
/// reverse connections handed to another task. This retains connection permits.
pub(crate) type Application =
    Arc<dyn Fn(BoxTransport) -> Pin<Box<dyn Future<Output = Result<()>> + Send>> + Send + Sync>;

#[derive(Clone)]
pub struct ServerConfig {
    /// Fixed destination: the CONNECT authority never changes this target.
    pub target: String,
    /// Internal authenticated application endpoint, used by the unified runtime.
    pub(crate) application: Option<Application>,
    pub protocol: Protocol,
    pub tunnel_transport: TunnelTransport,
    pub tls: Option<Arc<rustls::ServerConfig>>,
    pub(crate) quic: Option<wtransport::quinn::ServerConfig>,
    pub token: Option<String>,
    pub connect_timeout: Duration,
    pub max_tunnels: usize,
    pub(crate) udp_queue_capacity: usize,
    pub max_connections: usize,
    pub(crate) connection_permits: Option<Arc<Semaphore>>,
    pub(crate) tunnel_permits: Option<Arc<Semaphore>>,
    pub tuning: Tuning,
    /// Exact path accepted by the paired POST transport (query does not affect matching).
    pub path: String,
}

impl ServerConfig {
    pub fn new(target: impl Into<String>) -> Self {
        Self {
            target: target.into(),
            application: None,
            protocol: Protocol::Auto,
            tunnel_transport: TunnelTransport::Http,
            tls: None,
            quic: None,
            token: None,
            connect_timeout: Duration::from_secs(10),
            max_tunnels: 1024,
            udp_queue_capacity: 32,
            max_connections: 1024,
            connection_permits: None,
            tunnel_permits: None,
            tuning: Tuning::default(),
            path: "/tunnel".to_owned(),
        }
    }
}

type Attachment = (Incoming, oneshot::Sender<Result<(), String>>);

struct State {
    config: ServerConfig,
    authorization: Option<header::HeaderValue>,
    tunnels: Arc<Semaphore>,
    shutdown: CancellationToken,
    tasks: TaskTracker,
    pending: Mutex<HashMap<String, Option<oneshot::Sender<Attachment>>>>,
}

/// Serve a bound listener until cancellation. Cancellation closes active tunnels
/// and waits for all connection/tunnel tasks to finish.
pub async fn serve(
    listener: TcpListener,
    config: ServerConfig,
    shutdown: CancellationToken,
) -> Result<()> {
    config.tuning.validate()?;
    let parsed_path: hyper::http::uri::PathAndQuery =
        config.path.parse().context("invalid stream path")?;
    ensure!(
        config.path.starts_with('/')
            && !config.path.starts_with("//")
            && parsed_path.query().is_none()
            && parsed_path.path() == config.path,
        "--path must be an absolute URL path without query or fragment"
    );
    ensure!(
        config.path != "/healthz",
        "path: /healthz is reserved for health checks"
    );
    ensure!(
        config.max_tunnels > 0 && config.max_connections > 0,
        "connection limits must be positive"
    );
    ensure!(
        !config.connect_timeout.is_zero(),
        "connect timeout must be positive"
    );
    ensure!(
        config.application.is_some() || !config.target.is_empty(),
        "target must not be empty"
    );
    let authorization = auth_header(config.token.as_deref())?;
    let shutdown = shutdown.child_token();
    let _cancel_on_drop = shutdown.clone().drop_guard();
    let state = Arc::new(State {
        tunnels: config
            .tunnel_permits
            .clone()
            .unwrap_or_else(|| Arc::new(Semaphore::new(config.max_tunnels))),
        authorization,
        config,
        shutdown: shutdown.clone(),
        tasks: TaskTracker::new(),
        pending: Mutex::new(HashMap::new()),
    });
    let connections = state
        .config
        .connection_permits
        .clone()
        .unwrap_or_else(|| Arc::new(Semaphore::new(state.config.max_connections)));
    info!(listen = %listener.local_addr()?, target = %state.config.target, tls = state.config.tls.is_some(), "tunnel server listening");
    let accept_result = loop {
        let accepted = tokio::select! {
            biased;
            _ = shutdown.cancelled() => break Ok(()),
            result = listener.accept() => result,
        };
        let (stream, peer) = match accepted {
            Ok(value) => value,
            Err(error) => break Err(error).context("accept HTTP connection"),
        };
        let Ok(permit) = connections.clone().try_acquire_owned() else {
            warn!(%peer, "HTTP connection limit reached");
            continue;
        };
        let state_for_task = state.clone();
        state.tasks.spawn(async move {
            let connection_permit = Arc::new(permit);
            tokio::select! {
                biased;
                _ = state_for_task.shutdown.cancelled() => {},
                result = serve_connection(stream, state_for_task.clone(), connection_permit) => {
                    if let Err(error) = result {
                        debug!(%peer, error = %format!("{error:#}"), "HTTP connection ended");
                    }
                }
            }
        });
    };
    shutdown.cancel();
    state.tasks.close();
    state.tasks.wait().await;
    accept_result
}

async fn serve_connection(
    stream: TcpStream,
    state: Arc<State>,
    connection_permit: Arc<OwnedSemaphorePermit>,
) -> Result<()> {
    stream.set_nodelay(true)?;
    let mut protocol = if state.config.tunnel_transport == TunnelTransport::Http {
        state.config.protocol
    } else {
        Protocol::Auto
    };
    let transport: BoxTransport = if let Some(tls_config) = &state.config.tls {
        let stream = timeout(
            state.config.connect_timeout,
            TlsAcceptor::from(tls_config.clone()).accept(stream),
        )
        .await
        .context("TLS handshake timed out")?
        .context("TLS handshake failed")?;
        // Enforce the actual ALPN result; do not sniff a different protocol inside TLS.
        protocol = match stream.get_ref().1.alpn_protocol() {
            Some(b"h2") if protocol != Protocol::Http1 => Protocol::Http2,
            Some(b"http/1.1") if protocol != Protocol::Http2 => Protocol::Http1,
            None if protocol != Protocol::Http2 => Protocol::Http1,
            _ => anyhow::bail!("client did not negotiate an allowed HTTP protocol"),
        };
        Box::new(stream)
    } else {
        Box::new(stream)
    };
    let service_state = state.clone();
    let first_request = Arc::new(Notify::new());
    let request_arrived = first_request.clone();
    let service = service_fn(move |request| {
        request_arrived.notify_one();
        handle(request, service_state.clone(), connection_permit.clone())
    });
    let connection = async {
        let io = TokioIo::new(transport);
        // auto::Builder's *_only() flags are ignored by its upgrade-capable
        // method, so use version-specific drivers when the version is fixed.
        match protocol {
            Protocol::Http1 => hyper::server::conn::http1::Builder::new()
                .timer(TokioTimer::new())
                .header_read_timeout(state.config.connect_timeout)
                .serve_connection(io, service)
                .with_upgrades()
                .await
                .map_err(|error| anyhow::anyhow!("HTTP/1.1 connection: {error}")),
            Protocol::Http2 => hyper::server::conn::http2::Builder::new(TokioExecutor::new())
                .initial_stream_window_size(state.config.tuning.h2_stream_window)
                .initial_connection_window_size(state.config.tuning.h2_connection_window)
                .max_frame_size(state.config.tuning.h2_max_frame_size)
                .adaptive_window(state.config.tuning.h2_adaptive_window)
                .timer(TokioTimer::new())
                .keep_alive_interval(Duration::from_secs(30))
                .keep_alive_timeout(Duration::from_secs(10))
                .max_concurrent_streams(256)
                .serve_connection(io, service)
                .await
                .map_err(|error| anyhow::anyhow!("HTTP/2 connection: {error}")),
            Protocol::Auto => {
                let mut builder = auto::Builder::new(TokioExecutor::new());
                builder
                    .http1()
                    .timer(TokioTimer::new())
                    .header_read_timeout(state.config.connect_timeout);
                builder
                    .http2()
                    .initial_stream_window_size(state.config.tuning.h2_stream_window)
                    .initial_connection_window_size(state.config.tuning.h2_connection_window)
                    .max_frame_size(state.config.tuning.h2_max_frame_size)
                    .adaptive_window(state.config.tuning.h2_adaptive_window)
                    .timer(TokioTimer::new())
                    .keep_alive_interval(Duration::from_secs(30))
                    .keep_alive_timeout(Duration::from_secs(10))
                    .max_concurrent_streams(256);
                builder
                    .serve_connection_with_upgrades(io, service)
                    .await
                    .map_err(|error| anyhow::anyhow!("HTTP connection: {error}"))
            }
        }
    };
    tokio::pin!(connection);
    // Include auto-detection and HTTP/2 preface/initial headers in the deadline;
    // HTTP/1's header timer does not cover the auto-detection phase.
    tokio::select! {
        result = &mut connection => return result,
        result = timeout(state.config.connect_timeout, first_request.notified()) => {
            result.context("first HTTP request timed out")?;
        }
    }
    connection.await
}

fn response(status: StatusCode, message: &'static str) -> Response<WireBody> {
    Response::builder()
        .status(status)
        .body(WireBody::full(message))
        .unwrap()
}

// Avoid early exit based on token content. Length is not a secret.
pub(crate) fn token_matches(actual: &[u8], expected: &[u8]) -> bool {
    if actual.len() != expected.len() {
        return false;
    }
    actual
        .iter()
        .zip(expected)
        .fold(0u8, |diff, (a, b)| diff | (a ^ b))
        == 0
}

async fn handle(
    mut request: Request<Incoming>,
    state: Arc<State>,
    connection_permit: Arc<OwnedSemaphorePermit>,
) -> Result<Response<WireBody>, Infallible> {
    if request.method() == Method::GET && request.uri().path() == "/healthz" {
        return Ok(response(StatusCode::OK, "ok\n"));
    }
    let streaming = request.method() == Method::POST;
    let websocket_request = request.method() == Method::GET
        && (request.headers().contains_key(header::UPGRADE)
            || request.headers().contains_key("sec-websocket-key"));
    if (streaming || websocket_request) && request.uri().path() != state.config.path {
        return Ok(response(StatusCode::NOT_FOUND, "unknown tunnel path\n"));
    }
    if request.method() != Method::CONNECT && !streaming && !websocket_request {
        return Ok(response(
            StatusCode::METHOD_NOT_ALLOWED,
            "use WebSocket Upgrade, CONNECT or POST\n",
        ));
    }
    if let Some(expected) = &state.authorization {
        let valid = request
            .headers()
            .get(header::AUTHORIZATION)
            .is_some_and(|actual| token_matches(actual.as_bytes(), expected.as_bytes()));
        if !valid {
            let mut result = response(StatusCode::UNAUTHORIZED, "unauthorized\n");
            result.headers_mut().insert(
                header::WWW_AUTHENTICATE,
                header::HeaderValue::from_static("Bearer"),
            );
            return Ok(result);
        }
    }
    let websocket_response = if websocket_request {
        if state.config.tunnel_transport == TunnelTransport::Http
            || state.config.application.is_none()
        {
            return Ok(response(
                StatusCode::METHOD_NOT_ALLOWED,
                "WebSocket tunnel disabled\n",
            ));
        }
        let accepts_protocol = request
            .headers()
            .get("sec-websocket-protocol")
            .and_then(|value| value.to_str().ok())
            .is_some_and(|value| {
                value
                    .split(',')
                    .any(|value| value.trim() == websocket::SUBPROTOCOL)
            });
        if !accepts_protocol
            || request.version() != hyper::Version::HTTP_11
            || request.headers().contains_key(header::TRANSFER_ENCODING)
            || request
                .headers()
                .get(header::CONTENT_LENGTH)
                .is_some_and(|value| value != "0")
        {
            return Ok(response(
                StatusCode::BAD_REQUEST,
                "invalid WebSocket tunnel handshake\n",
            ));
        }
        let mut handshake = Request::new(());
        *handshake.method_mut() = request.method().clone();
        *handshake.uri_mut() = request.uri().clone();
        *handshake.version_mut() = request.version();
        *handshake.headers_mut() = request.headers().clone();
        let Ok(mut reply) =
            tokio_tungstenite::tungstenite::handshake::server::create_response(&handshake)
        else {
            return Ok(response(
                StatusCode::BAD_REQUEST,
                "invalid WebSocket upgrade\n",
            ));
        };
        reply.headers_mut().insert(
            "sec-websocket-protocol",
            header::HeaderValue::from_static(websocket::SUBPROTOCOL),
        );
        Some(reply.map(|_| WireBody::empty()))
    } else {
        if state.config.tunnel_transport == TunnelTransport::Ws {
            return Ok(response(
                StatusCode::METHOD_NOT_ALLOWED,
                "WebSocket transport required\n",
            ));
        }
        if (state.config.protocol == Protocol::Http2 && request.version() != hyper::Version::HTTP_2)
            || (state.config.protocol == Protocol::Http1
                && request.version() != hyper::Version::HTTP_11)
        {
            return Ok(response(
                StatusCode::HTTP_VERSION_NOT_SUPPORTED,
                "HTTP version disabled\n",
            ));
        }
        None
    };
    if streaming {
        match request
            .headers()
            .get(stream::ACTION)
            .and_then(|v| v.to_str().ok())
        {
            Some("upload") => return Ok(attach_upload(request, state).await),
            Some("download") => {
                // Proxies may re-encode an empty request with chunked framing.
                // Consume it with a zero-byte limit instead of rejecting framing.
                match timeout(
                    state.config.connect_timeout,
                    Limited::new(request.body_mut(), 0).collect(),
                )
                .await
                {
                    Ok(Ok(_)) => {}
                    Ok(Err(_)) => {
                        return Ok(response(
                            StatusCode::BAD_REQUEST,
                            "download request must have an empty body\n",
                        ));
                    }
                    Err(_) => {
                        return Ok(response(
                            StatusCode::REQUEST_TIMEOUT,
                            "download request body timed out\n",
                        ));
                    }
                }
                if !request.headers().get(stream::SESSION).is_some_and(|id| {
                    id.as_bytes().len() == 64 && id.as_bytes().iter().all(u8::is_ascii_hexdigit)
                }) {
                    return Ok(response(StatusCode::BAD_REQUEST, "invalid session\n"));
                }
            }
            _ => return Ok(response(StatusCode::BAD_REQUEST, "missing tunnel action\n")),
        }
    }
    if !streaming
        && !websocket_request
        && request
            .uri()
            .authority()
            .and_then(|authority| authority.port_u16())
            .is_none()
    {
        return Ok(response(
            StatusCode::BAD_REQUEST,
            "CONNECT requires host:port authority\n",
        ));
    }
    let Ok(permit) = state.tunnels.clone().try_acquire_owned() else {
        return Ok(response(
            StatusCode::SERVICE_UNAVAILABLE,
            "tunnel limit reached\n",
        ));
    };
    if let Some(reply) = websocket_response {
        let upgrade = hyper::upgrade::on(&mut request);
        let task_state = state.clone();
        state.tasks.spawn(async move {
            let _permit = permit;
            let _connection_permit = connection_permit;
            let operation = async {
                let upgraded = timeout(task_state.config.connect_timeout, upgrade).await.context("WebSocket upgrade timed out")??;
                let socket = tokio_tungstenite::WebSocketStream::from_raw_socket(
                    TokioIo::new(upgraded), tokio_tungstenite::tungstenite::protocol::Role::Server,
                    Some(websocket::config()),
                ).await;
                // No intermediate duplex queues, copying task or relay buffers.
                task_state.config.application.as_ref().expect("WS requires application")(
                    Box::new(websocket::WebSocketIo::new(socket))
                ).await
            };
            tokio::select! {
                biased;
                _ = task_state.shutdown.cancelled() => {},
                result = operation => if let Err(error) = result { debug!(error = %format!("{error:#}"), "WebSocket tunnel ended"); },
            }
        });
        return Ok(reply);
    }
    let target: BoxTransport = if let Some(application) = &state.config.application {
        let (local, remote) = tokio::io::duplex(state.config.tuning.buffer_size);
        let application = application(Box::new(remote));
        let shutdown = state.shutdown.clone();
        state.tasks.spawn(async move {
            tokio::select! {
                biased;
                _ = shutdown.cancelled() => {},
                result = application => if let Err(error) = result { debug!(error = %format!("{error:#}"), "HTTP application ended"); },
            }
        });
        Box::new(local)
    } else {
        let target = match timeout(
            state.config.connect_timeout,
            crate::connect::tcp(&state.config.target),
        )
        .await
        {
            Ok(Ok(stream)) => stream,
            Ok(Err(error)) => {
                warn!(%error, "target connection failed");
                return Ok(response(
                    StatusCode::BAD_GATEWAY,
                    "target connection failed\n",
                ));
            }
            Err(_) => {
                return Ok(response(
                    StatusCode::GATEWAY_TIMEOUT,
                    "target connection timed out\n",
                ));
            }
        };
        if let Err(error) = target.set_nodelay(true) {
            debug!(%error, "could not enable TCP_NODELAY for target");
        }
        Box::new(target)
    };
    if streaming {
        let Some(id) = request
            .headers()
            .get(stream::SESSION)
            .and_then(|v| v.to_str().ok())
        else {
            return Ok(response(StatusCode::BAD_REQUEST, "missing session\n"));
        };
        if id.len() != 64 || !id.bytes().all(|b| b.is_ascii_hexdigit()) {
            return Ok(response(StatusCode::BAD_REQUEST, "invalid session\n"));
        }
        return Ok(open_download(id.to_owned(), target, state, permit, connection_permit).await);
    }
    let upgrade = hyper::upgrade::on(&mut request);
    let shutdown = state.shutdown.clone();
    let connect_timeout = state.config.connect_timeout;
    let tuning = state.config.tuning.clone();
    state.tasks.spawn(async move {
        let _permit = permit;
        // HTTP/1's driver exits on upgrade, but its socket still consumes a
        // physical connection slot until the upgraded tunnel is dropped.
        let _connection_permit = connection_permit;
        let mut target = target;
        tokio::select! {
            biased;
            _ = shutdown.cancelled() => {},
            result = async {
                let upgraded = timeout(connect_timeout, upgrade).await.context("CONNECT upgrade timed out")??;
                let mut tunnel = TokioIo::new(upgraded);
                let counts = tuning.relay(&mut tunnel, &mut target).await?;
                debug!(to_target = counts.0, from_target = counts.1, "tunnel closed");
                Ok::<_, anyhow::Error>(())
            } => {
                if let Err(error) = result {
                    debug!(error = %format!("{error:#}"), "tunnel ended");
                }
            }
        }
    });
    Ok(response(StatusCode::OK, ""))
}

async fn attach_upload(request: Request<Incoming>, state: Arc<State>) -> Response<WireBody> {
    let Some(id) = request
        .headers()
        .get(stream::SESSION)
        .and_then(|v| v.to_str().ok())
    else {
        return response(StatusCode::BAD_REQUEST, "missing session\n");
    };
    let pending = state
        .pending
        .lock()
        .unwrap()
        .get_mut(id)
        .and_then(Option::take);
    let Some(pending) = pending else {
        return response(
            StatusCode::NOT_FOUND,
            "session expired or already attached\n",
        );
    };
    let (acknowledge, acknowledged) = oneshot::channel();
    if pending.send((request.into_body(), acknowledge)).is_err() {
        return response(StatusCode::GONE, "download closed\n");
    }
    // A final HTTP response is returned only AFTER the complete upload. This
    // avoids relying on early-response/full-duplex support in HTTP/1 proxies.
    tokio::select! {
        _ = state.shutdown.cancelled() => response(StatusCode::SERVICE_UNAVAILABLE, "server stopped\n"),
        result = acknowledged => match result {
            Ok(Ok(())) => response(StatusCode::OK, ""),
            _ => response(StatusCode::BAD_GATEWAY, "upload interrupted\n"),
        },
    }
}

async fn open_download(
    id: String,
    target: BoxTransport,
    state: Arc<State>,
    permit: OwnedSemaphorePermit,
    connection_permit: Arc<OwnedSemaphorePermit>,
) -> Response<WireBody> {
    let (attach, attached) = oneshot::channel::<Attachment>();
    {
        let mut pending = state.pending.lock().unwrap();
        if pending.contains_key(&id) {
            return response(StatusCode::CONFLICT, "session already exists\n");
        }
        pending.insert(id.clone(), Some(attach));
    }
    let shutdown = state.shutdown.child_token();
    let (mut writer, body) = WireBody::channel(state.config.tuning.buffer_size, shutdown.clone());
    // Flush response headers through proxies before waiting for the upload.
    writer.write_all(&[0]).await.expect("new body channel");
    let task_state = state.clone();
    let task_id = id.clone();
    state.tasks.spawn(async move {
        let _permit = permit;
        let _connection_permit = connection_permit;
        let _cancel = shutdown.clone().drop_guard();
        let operation = async {
            let (incoming, ack) = timeout(task_state.config.connect_timeout, attached)
                .await.context("upload attach timed out")?.context("upload attach canceled")?;
            let mut incoming = BodyReader::new(incoming);
            ensure!(timeout(task_state.config.connect_timeout, incoming.read_u8()).await.context("upload handshake timed out")?? == 0, "invalid upload handshake");
            writer.write_all(&[1]).await?;
            let (reader, mut target_writer) = tokio::io::split(target);
            let size = task_state.config.tuning.buffer_size;
            let upload = async {
                let result = async {
                    let mut reader = BufReader::with_capacity(size, incoming);
                    let count = tokio::io::copy_buf(&mut reader, &mut target_writer).await?;
                    target_writer.shutdown().await?;
                    Ok::<_, std::io::Error>(count)
                }.await;
                let _ = ack.send(result.as_ref().map(|_| ()).map_err(ToString::to_string));
                result
            };
            let download = async {
                let mut reader = BufReader::with_capacity(size, reader);
                let count = tokio::io::copy_buf(&mut reader, &mut writer).await?;
                writer.shutdown().await?;
                Ok::<_, std::io::Error>(count)
            };
            let (sent, received) = tokio::try_join!(upload, download)?;
            debug!(sent, received, "path tunnel closed");
            Ok::<_, anyhow::Error>(())
        };
        tokio::select! {
            biased;
            _ = shutdown.cancelled() => {},
            result = operation => if let Err(error) = result { debug!(%error, "path tunnel ended"); },
        }
        task_state.pending.lock().unwrap().remove(&task_id);
    });
    Response::builder()
        .status(StatusCode::OK)
        .header(stream::SESSION, id)
        .header(header::CONTENT_TYPE, stream::CONTENT_TYPE)
        .header(header::CACHE_CONTROL, "no-store")
        .header("x-accel-buffering", "no")
        .body(body)
        .unwrap()
}
