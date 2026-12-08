//! Bounded HTTP bodies for the path-routed, paired POST transport.
use std::{
    io,
    pin::Pin,
    task::{Context, Poll, ready},
};

use bytes::{Buf, Bytes};
use hyper::body::{Body, Frame, Incoming, SizeHint};
use tokio::{
    io::{AsyncRead, AsyncWrite, ReadBuf},
    sync::mpsc,
};
use tokio_util::sync::{CancellationToken, PollSender};

pub(crate) const ACTION: &str = "x-tunnel-action";
pub(crate) const SESSION: &str = "x-tunnel-session";
pub(crate) const CONTENT_TYPE: &str = "application/x-tcp-http-tunnel";

pub(crate) enum Chunk {
    Data(Bytes),
    End,
}

pub(crate) enum WireBody {
    Once(Option<Bytes>),
    Stream {
        receiver: mpsc::Receiver<Chunk>,
        finished: bool,
        cancel: CancellationToken,
    },
}

impl WireBody {
    pub(crate) fn empty() -> Self {
        Self::Once(None)
    }
    pub(crate) fn full(data: &'static str) -> Self {
        Self::Once(Some(Bytes::from_static(data.as_bytes())))
    }
    pub(crate) fn channel(chunk_size: usize, cancel: CancellationToken) -> (BodyWriter, Self) {
        let (sender, receiver) = mpsc::channel(4);
        (
            BodyWriter {
                sender: PollSender::new(sender),
                chunk_size,
                closed: false,
            },
            Self::Stream {
                receiver,
                finished: false,
                cancel,
            },
        )
    }
}

impl Body for WireBody {
    type Data = Bytes;
    type Error = io::Error;

    fn poll_frame(
        mut self: Pin<&mut Self>,
        cx: &mut Context<'_>,
    ) -> Poll<Option<Result<Frame<Bytes>, io::Error>>> {
        match &mut *self {
            Self::Once(data) => Poll::Ready(
                data.take()
                    .filter(|b| !b.is_empty())
                    .map(|b| Ok(Frame::data(b))),
            ),
            Self::Stream {
                receiver, finished, ..
            } => {
                if *finished {
                    return Poll::Ready(None);
                }
                match ready!(receiver.poll_recv(cx)) {
                    Some(Chunk::Data(bytes)) => Poll::Ready(Some(Ok(Frame::data(bytes)))),
                    Some(Chunk::End) => {
                        *finished = true;
                        Poll::Ready(None)
                    }
                    None => {
                        *finished = true;
                        Poll::Ready(Some(Err(io::Error::new(
                            io::ErrorKind::UnexpectedEof,
                            "HTTP stream producer aborted",
                        ))))
                    }
                }
            }
        }
    }

    fn is_end_stream(&self) -> bool {
        match self {
            Self::Once(bytes) => bytes.as_ref().is_none_or(Bytes::is_empty),
            Self::Stream { finished, .. } => *finished,
        }
    }
    fn size_hint(&self) -> SizeHint {
        match self {
            Self::Once(bytes) => SizeHint::with_exact(bytes.as_ref().map_or(0, |b| b.len() as u64)),
            _ => SizeHint::default(),
        }
    }
}

impl Drop for WireBody {
    fn drop(&mut self) {
        if let Self::Stream {
            finished: false,
            cancel,
            ..
        } = self
        {
            cancel.cancel();
        }
    }
}

pub(crate) struct BodyWriter {
    sender: PollSender<Chunk>,
    chunk_size: usize,
    closed: bool,
}

fn broken_pipe() -> io::Error {
    io::Error::new(io::ErrorKind::BrokenPipe, "HTTP body closed")
}

impl AsyncWrite for BodyWriter {
    fn poll_write(
        mut self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        data: &[u8],
    ) -> Poll<io::Result<usize>> {
        if self.closed {
            return Poll::Ready(Err(broken_pipe()));
        }
        if data.is_empty() {
            return Poll::Ready(Ok(0));
        }
        ready!(self.sender.poll_reserve(cx)).map_err(|_| broken_pipe())?;
        let size = data.len().min(self.chunk_size);
        self.sender
            .send_item(Chunk::Data(Bytes::copy_from_slice(&data[..size])))
            .map_err(|_| broken_pipe())?;
        Poll::Ready(Ok(size))
    }
    fn poll_flush(self: Pin<&mut Self>, _: &mut Context<'_>) -> Poll<io::Result<()>> {
        // Writes publish each chunk immediately; there is no private staging buffer.
        Poll::Ready(Ok(()))
    }
    fn poll_shutdown(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<io::Result<()>> {
        if !self.closed {
            ready!(self.sender.poll_reserve(cx)).map_err(|_| broken_pipe())?;
            self.sender
                .send_item(Chunk::End)
                .map_err(|_| broken_pipe())?;
            self.sender.close();
            self.closed = true;
        }
        Poll::Ready(Ok(()))
    }
}

pub(crate) struct BodyReader {
    body: Incoming,
    buffered: Bytes,
    eof: bool,
}

impl BodyReader {
    pub(crate) fn new(body: Incoming) -> Self {
        Self {
            body,
            buffered: Bytes::new(),
            eof: false,
        }
    }
}

impl AsyncRead for BodyReader {
    fn poll_read(
        mut self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        buf: &mut ReadBuf<'_>,
    ) -> Poll<io::Result<()>> {
        if buf.remaining() == 0 {
            return Poll::Ready(Ok(()));
        }
        loop {
            if !self.buffered.is_empty() {
                let n = buf.remaining().min(self.buffered.len());
                buf.put_slice(&self.buffered[..n]);
                self.buffered.advance(n);
                if self.buffered.is_empty() {
                    // An empty Bytes can still retain an entire shared frame.
                    self.buffered = Bytes::new();
                }
                return Poll::Ready(Ok(()));
            }
            if self.eof {
                return Poll::Ready(Ok(()));
            }
            match ready!(Pin::new(&mut self.body).poll_frame(cx)) {
                Some(Ok(frame)) => {
                    if let Ok(data) = frame.into_data() {
                        self.buffered = data;
                    }
                }
                Some(Err(error)) => return Poll::Ready(Err(io::Error::other(error))),
                None => {
                    self.eof = true;
                    return Poll::Ready(Ok(()));
                }
            }
        }
    }
}
