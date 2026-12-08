//! RFC 6455 binary messages adapted to the existing authenticated byte protocol.
//! Application FIN/heartbeat frames remain inside WS binary messages.
use bytes::{Buf, Bytes};
use futures_util::{Sink, Stream};
use std::{
    io,
    pin::Pin,
    task::{Context, Poll},
};
use tokio::io::{AsyncRead, AsyncWrite, ReadBuf};
use tokio_tungstenite::{
    WebSocketStream,
    tungstenite::{Error, Message, protocol::WebSocketConfig},
};

pub(crate) const SUBPROTOCOL: &str = "tcp-http-tunnel.v1";
const CHUNK: usize = 65_536;
// A full wire DATA frame contains a 64 KiB payload and its five-byte header.
const WRITE_CHUNK: usize = CHUNK + 5;

pub(crate) fn config() -> WebSocketConfig {
    WebSocketConfig::default()
        .write_buffer_size(0)
        .max_write_buffer_size(4 * CHUNK)
        .max_frame_size(Some(2 * CHUNK))
        .max_message_size(Some(2 * CHUNK))
}

pub(crate) struct WebSocketIo<S> {
    socket: WebSocketStream<S>,
    pending: Bytes,
    flush_control: bool,
    read_closed: bool,
}
impl<S> WebSocketIo<S> {
    pub(crate) fn new(socket: WebSocketStream<S>) -> Self {
        Self {
            socket,
            pending: Bytes::new(),
            flush_control: false,
            read_closed: false,
        }
    }
}
fn io_error(error: Error) -> io::Error {
    io::Error::other(error)
}
impl<S: AsyncRead + AsyncWrite + Unpin> AsyncRead for WebSocketIo<S> {
    fn poll_read(
        self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        output: &mut ReadBuf<'_>,
    ) -> Poll<io::Result<()>> {
        let this = self.get_mut();
        if output.remaining() == 0 {
            return Poll::Ready(Ok(()));
        }
        // Bound work per poll even if a peer sends a flood of empty/control frames.
        for _ in 0..32 {
            if this.flush_control {
                match Pin::new(&mut this.socket).poll_flush(cx) {
                    Poll::Pending => return Poll::Pending,
                    Poll::Ready(Ok(())) | Poll::Ready(Err(Error::ConnectionClosed)) => {
                        this.flush_control = false
                    }
                    Poll::Ready(Err(error)) => return Poll::Ready(Err(io_error(error))),
                }
            }
            if !this.pending.is_empty() {
                let count = output.remaining().min(this.pending.len());
                output.put_slice(&this.pending[..count]);
                this.pending.advance(count);
                if this.pending.is_empty() {
                    // Release the frame's shared allocation before the codec
                    // tries to reserve/reuse its buffer for the next message.
                    this.pending = Bytes::new();
                }
                return Poll::Ready(Ok(()));
            }
            if this.read_closed {
                return Poll::Ready(Ok(()));
            }
            match std::task::ready!(Pin::new(&mut this.socket).poll_next(cx)) {
                Some(Ok(Message::Binary(data))) => this.pending = data,
                Some(Ok(Message::Ping(_))) => this.flush_control = true,
                Some(Ok(Message::Pong(_))) => {}
                Some(Ok(Message::Close(_))) => {
                    this.read_closed = true;
                    this.flush_control = true;
                }
                None | Some(Err(Error::ConnectionClosed)) => this.read_closed = true,
                Some(Ok(_)) => {
                    return Poll::Ready(Err(io::Error::new(
                        io::ErrorKind::InvalidData,
                        "expected a binary WebSocket tunnel message",
                    )));
                }
                Some(Err(error)) => return Poll::Ready(Err(io_error(error))),
            }
        }
        cx.waker().wake_by_ref();
        Poll::Pending
    }
}
impl<S: AsyncRead + AsyncWrite + Unpin> AsyncWrite for WebSocketIo<S> {
    fn poll_write(
        self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        data: &[u8],
    ) -> Poll<io::Result<usize>> {
        let this = self.get_mut();
        if data.is_empty() {
            return Poll::Ready(Ok(0));
        }
        std::task::ready!(Pin::new(&mut this.socket).poll_ready(cx)).map_err(io_error)?;
        let count = data.len().min(WRITE_CHUNK);
        Pin::new(&mut this.socket)
            .start_send(Message::Binary(Bytes::copy_from_slice(&data[..count])))
            .map_err(io_error)?;
        Poll::Ready(Ok(count))
    }
    fn poll_flush(self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<io::Result<()>> {
        Pin::new(&mut self.get_mut().socket)
            .poll_flush(cx)
            .map_err(io_error)
    }
    fn poll_shutdown(self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<io::Result<()>> {
        // wire::relay calls this only after both application FINs; never translate
        // a single TCP half-close into a WebSocket Close frame.
        match Pin::new(&mut self.get_mut().socket).poll_close(cx) {
            Poll::Ready(Err(Error::ConnectionClosed | Error::AlreadyClosed)) => Poll::Ready(Ok(())),
            result => result.map_err(io_error),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{
        Protocol, TransportMode, TunnelTransport,
        client::{Client, ClientConfig},
        server::{self, ServerConfig},
    };
    use futures_util::{SinkExt, StreamExt};
    use std::time::Duration;
    use tokio::{
        io::{AsyncReadExt, AsyncWriteExt},
        net::TcpListener,
        sync::mpsc,
        time::timeout,
    };
    use tokio_tungstenite::tungstenite::protocol::Role;
    use tokio_util::sync::CancellationToken;

    #[tokio::test]
    async fn consumed_message_releases_storage_before_the_next_read() {
        use std::sync::{
            Arc,
            atomic::{AtomicBool, Ordering},
        };
        struct Owned {
            data: [u8; 4],
            dropped: Arc<AtomicBool>,
        }
        impl AsRef<[u8]> for Owned {
            fn as_ref(&self) -> &[u8] {
                &self.data
            }
        }
        impl Drop for Owned {
            fn drop(&mut self) {
                self.dropped.store(true, Ordering::SeqCst);
            }
        }
        let (socket, _peer) = tokio::io::duplex(64);
        let mut io = WebSocketIo::new(
            WebSocketStream::from_raw_socket(socket, Role::Server, Some(config())).await,
        );
        let dropped = Arc::new(AtomicBool::new(false));
        io.pending = Bytes::from_owner(Owned {
            data: *b"ping",
            dropped: dropped.clone(),
        });
        let mut part = [0; 2];
        io.read_exact(&mut part).await.unwrap();
        assert_eq!(&part, b"pi");
        assert!(
            !dropped.load(Ordering::SeqCst),
            "partially read payload must remain owned"
        );
        io.read_exact(&mut part).await.unwrap();
        assert_eq!(&part, b"ng");
        assert!(
            dropped.load(Ordering::SeqCst),
            "consumed payload must release its storage before another frame arrives"
        );
    }

    async fn endpoint(
        mode: TunnelTransport,
        protocol: Protocol,
    ) -> (
        String,
        CancellationToken,
        tokio::task::JoinHandle<anyhow::Result<()>>,
        mpsc::Receiver<tokio::io::DuplexStream>,
    ) {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let url = format!(
            "http://{}/tunnel?route=ws-test",
            listener.local_addr().unwrap()
        );
        let mut config = ServerConfig::new("");
        config.tunnel_transport = mode;
        config.protocol = protocol;
        config.token = Some("test-gate".into());
        let (sender, receiver) = mpsc::channel(16);
        config.application = Some(std::sync::Arc::new(move |mut io| {
            let sender = sender.clone();
            Box::pin(async move {
                let (mut local, remote) = tokio::io::duplex(65_536);
                sender.send(remote).await?;
                crate::tuning::Tuning::default()
                    .relay(&mut io, &mut local)
                    .await?;
                Ok(())
            })
        }));
        let cancel = CancellationToken::new();
        let task = tokio::spawn(server::serve(listener, config, cancel.clone()));
        (url, cancel, task, receiver)
    }
    fn client(url: String, mode: TunnelTransport) -> Client {
        let mut config = ClientConfig::new(url);
        config.transport = TransportMode::Stream;
        config.tunnel_transport = mode;
        config.token = Some("test-gate".into());
        Client::new(config).unwrap()
    }

    #[tokio::test]
    async fn auto_prefers_ws_and_http_fallback_preserves_protocol_selection() {
        for mode in [TunnelTransport::Auto, TunnelTransport::Http] {
            for protocol in [Protocol::Http1, Protocol::Http2] {
                let (url, cancel, task, mut incoming) = endpoint(mode, protocol).await;
                let client = client(url, TunnelTransport::Auto);
                for _ in 0..2 {
                    let mut tunnel = timeout(Duration::from_secs(5), client.connect())
                        .await
                        .unwrap()
                        .unwrap();
                    assert_eq!(tunnel.websocket, mode == TunnelTransport::Auto);
                    if !tunnel.websocket {
                        assert_eq!(
                            tunnel.protocol,
                            if protocol == Protocol::Http2 {
                                hyper::Version::HTTP_2
                            } else {
                                hyper::Version::HTTP_11
                            }
                        );
                    }
                    let mut peer = incoming.recv().await.unwrap();
                    tunnel.io.write_all(b"hello").await.unwrap();
                    tunnel.io.flush().await.unwrap();
                    let mut bytes = [0; 5];
                    peer.read_exact(&mut bytes).await.unwrap();
                    assert_eq!(&bytes, b"hello");
                    // Cancellation must wake pending WS reads as well as HTTP reads.
                    if mode == TunnelTransport::Auto {
                        let read = tunnel.io.read_u8();
                        tokio::pin!(read);
                        assert!(timeout(Duration::from_millis(20), &mut read).await.is_err());
                    }
                }
                client.close();
                cancel.cancel();
                task.await.unwrap().unwrap();
            }
        }
    }

    #[tokio::test]
    async fn required_ws_does_not_fall_back_and_auth_failure_never_opens_application() {
        let (url, cancel, task, mut incoming) =
            endpoint(TunnelTransport::Http, Protocol::Auto).await;
        assert!(client(url, TunnelTransport::Ws).connect().await.is_err());
        assert!(incoming.try_recv().is_err());
        cancel.cancel();
        task.await.unwrap().unwrap();
        let (url, cancel, task, mut incoming) =
            endpoint(TunnelTransport::Auto, Protocol::Auto).await;
        let mut config = ClientConfig::new(url);
        config.transport = TransportMode::Stream;
        config.tunnel_transport = TunnelTransport::Auto;
        config.token = Some("wrong-gate".into());
        let error = Client::new(config).unwrap().connect().await.err().unwrap();
        assert!(format!("{error:#}").contains("401"));
        assert!(incoming.try_recv().is_err());
        cancel.cancel();
        task.await.unwrap().unwrap();
    }

    #[tokio::test]
    async fn ping_pong_does_not_enter_application_and_text_is_rejected() {
        let (one, two) = tokio::io::duplex(4096);
        let mut io = WebSocketIo::new(
            WebSocketStream::from_raw_socket(one, Role::Server, Some(config())).await,
        );
        let mut peer = WebSocketStream::from_raw_socket(two, Role::Client, Some(config())).await;
        timeout(Duration::from_secs(3), async {
            let read = async {
                assert_eq!(io.read_u8().await.unwrap(), 42);
                assert!(io.read_u8().await.is_err());
            };
            let send = async {
                peer.send(Message::Ping(Bytes::from_static(b"ping")))
                    .await
                    .unwrap();
                assert_eq!(
                    peer.next().await.unwrap().unwrap(),
                    Message::Pong(Bytes::from_static(b"ping"))
                );
                peer.send(Message::Binary(Bytes::from_static(&[42])))
                    .await
                    .unwrap();
                peer.send(Message::Text("bad".into())).await.unwrap();
            };
            tokio::join!(read, send);
        })
        .await
        .unwrap();
    }

    #[tokio::test]
    async fn close_wakes_a_pending_websocket_reader() {
        let (url, cancel, task, mut incoming) =
            endpoint(TunnelTransport::Auto, Protocol::Auto).await;
        let client = client(url, TunnelTransport::Auto);
        let mut tunnel = client.connect().await.unwrap();
        let _peer = incoming.recv().await.unwrap();
        let read = tunnel.io.read_u8();
        tokio::pin!(read);
        assert!(timeout(Duration::from_millis(20), &mut read).await.is_err());
        client.close();
        assert!(
            timeout(Duration::from_secs(1), read)
                .await
                .unwrap()
                .is_err()
        );
        cancel.cancel();
        task.await.unwrap().unwrap();
    }

    #[tokio::test]
    async fn invalid_upgrade_proof_is_not_a_reason_to_fall_back() {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let client = client(
            format!("http://{}/tunnel", listener.local_addr().unwrap()),
            TunnelTransport::Auto,
        );
        let server = async {
            let (mut tcp, _) = listener.accept().await.unwrap();
            let mut bytes = Vec::new();
            while !bytes.ends_with(b"\r\n\r\n") {
                bytes.push(tcp.read_u8().await.unwrap());
            }
            assert!(bytes.starts_with(b"GET /tunnel "));
            tcp.write_all(b"HTTP/1.1 101 Switching Protocols\r\nConnection: Upgrade\r\nUpgrade: websocket\r\nSec-WebSocket-Accept: invalid\r\nSec-WebSocket-Protocol: tcp-http-tunnel.v1\r\n\r\n").await.unwrap();
            assert!(
                timeout(Duration::from_millis(200), listener.accept())
                    .await
                    .is_err()
            );
        };
        timeout(Duration::from_secs(3), async {
            let ((), result) = tokio::join!(server, client.connect());
            assert!(result.is_err());
        })
        .await
        .unwrap();
    }

    #[tokio::test]
    async fn oversized_websocket_messages_are_bounded() {
        let (one, two) = tokio::io::duplex(4096);
        let mut io = WebSocketIo::new(
            WebSocketStream::from_raw_socket(one, Role::Server, Some(config())).await,
        );
        let mut peer = WebSocketStream::from_raw_socket(two, Role::Client, None).await;
        timeout(Duration::from_secs(3), async {
            tokio::select! {
                result = io.read_u8() => assert!(result.is_err()),
                result = peer.send(Message::Binary(vec![0; 4 * CHUNK].into())) => panic!("oversized frame unexpectedly sent: {result:?}"),
            }
        }).await.unwrap();
    }

    #[tokio::test]
    async fn full_application_frame_fits_in_one_websocket_message() {
        let (one, two) = tokio::io::duplex(2 * CHUNK);
        let mut io = WebSocketIo::new(
            WebSocketStream::from_raw_socket(one, Role::Client, Some(config())).await,
        );
        let mut peer = WebSocketStream::from_raw_socket(two, Role::Server, Some(config())).await;
        let mut frame = vec![17; WRITE_CHUNK];
        frame[0] = crate::wire::DATA;
        frame[1..5].copy_from_slice(&(CHUNK as u32).to_be_bytes());
        timeout(Duration::from_secs(2), async {
            io.write_all(&frame).await.unwrap();
            io.flush().await.unwrap();
            assert_eq!(
                peer.next().await.unwrap().unwrap(),
                Message::Binary(frame.into())
            );
        })
        .await
        .unwrap();
    }
}
