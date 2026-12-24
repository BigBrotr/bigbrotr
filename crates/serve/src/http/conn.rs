//! The connections of serve (docs/spec/security.md#hostile-reader): at most `MAX_CONNECTIONS` open at once, and a
//! deadline on every state in which a connection waits for its client. A head arrives in 10 s and holds at most 64 KiB;
//! a connection with no request, and one whose client does not read its answer, ends after 60 s without a byte.

use std::io;
use std::net::SocketAddr;
use std::pin::Pin;
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::task::{Context, Poll, ready};
use std::time::Duration;

use axum::extract::connect_info::Connected;
use axum::serve::{IncomingStream, Listener};
use socket2::SockRef;
use tokio::io::{AsyncRead, AsyncWrite, ReadBuf};
use tokio::net::{TcpListener, TcpStream};
use tokio::sync::{OwnedSemaphorePermit, Semaphore};
use tokio::time::{Instant, Sleep};

const MAX_CONNECTIONS: usize = 1024;
/// From the first byte of a head, or from the start of the connection, to its last byte.
const HEAD_TIME: Duration = Duration::from_secs(10);
/// Without a byte between two requests, or while an answer waits for its reader.
const IDLE_TIME: Duration = Duration::from_secs(60);
/// The most bytes that one connection holds of a head. Below it a head over a limit of `front` gets its status; a
/// head that is longer still ends its connection.
const MAX_HEAD_BYTES: usize = 64 * 1024;
/// The most bytes that the kernel takes of an answer before it can send them. Without it the kernel takes a whole answer
/// of 1 MiB from serve and keeps it for a client that does not read. Its request then counts no more among those at once
/// of its address, and 1024 such answers are more than the memory of serve. The bytes on their way have no bound here,
/// so a client that reads is as fast as before.
const MAX_UNSENT_BYTES: u32 = 64 * 1024;

/// The listener of serve. Beyond the limit a new connection waits in the queue of the kernel until one ends.
pub(super) struct Door {
    listener: TcpListener,
    slots: Arc<Semaphore>,
}

impl Door {
    pub(super) fn new(listener: TcpListener) -> Door {
        Door {
            listener,
            slots: Arc::new(Semaphore::new(MAX_CONNECTIONS)),
        }
    }
}

impl Listener for Door {
    type Io = Conn;
    type Addr = SocketAddr;

    async fn accept(&mut self) -> (Conn, SocketAddr) {
        let Ok(permit) = Arc::clone(&self.slots).acquire_owned().await else {
            // Nothing closes the semaphore.
            return std::future::pending().await;
        };
        let (stream, addr) = Listener::accept(&mut self.listener).await;
        // An answer is written whole; without this the last part of it can wait for an acknowledgement.
        let _ = stream.set_nodelay(true);
        let _ = SockRef::from(&stream).set_tcp_notsent_lowat(MAX_UNSENT_BYTES);
        (Conn::new(stream, permit), addr)
    }

    fn local_addr(&self) -> io::Result<SocketAddr> {
        TcpListener::local_addr(&self.listener)
    }
}

/// How many steps the requests of a connection have made, one at the start of an answer and one at its end: odd while
/// serve works on an answer, and then no deadline runs against the client.
type Steps = Arc<AtomicUsize>;

/// The client of a request: its address, for the debug log, and the state of its connection.
#[derive(Clone, Debug)]
pub(crate) struct Peer {
    addr: SocketAddr,
    steps: Steps,
}

impl Peer {
    pub(super) fn addr(&self) -> SocketAddr {
        self.addr
    }

    /// serve works on an answer until the guard goes.
    pub(crate) fn answering(&self) -> Answering {
        self.steps.fetch_add(1, Ordering::Relaxed);
        Answering(Arc::clone(&self.steps))
    }
}

pub(crate) struct Answering(Steps);

impl Drop for Answering {
    fn drop(&mut self) {
        self.0.fetch_add(1, Ordering::Relaxed);
    }
}

impl Connected<IncomingStream<'_, Door>> for Peer {
    fn connect_info(stream: IncomingStream<'_, Door>) -> Peer {
        Peer {
            addr: *stream.remote_addr(),
            steps: Arc::clone(&stream.io().steps),
        }
    }
}

/// One accepted connection, which ends itself when its deadline passes.
pub(super) struct Conn {
    stream: TcpStream,
    deadline: Pin<Box<Sleep>>,
    /// The bytes of the head that arrives now; `None` between two requests.
    head: Option<usize>,
    steps: Steps,
    /// `steps` when this connection last looked.
    seen: usize,
    _permit: OwnedSemaphorePermit,
}

impl Conn {
    fn new(stream: TcpStream, permit: OwnedSemaphorePermit) -> Conn {
        Conn {
            stream,
            deadline: Box::pin(tokio::time::sleep(HEAD_TIME)),
            head: Some(0),
            steps: Steps::default(),
            seen: 0,
            _permit: permit,
        }
    }

    fn arm(&mut self, time: Duration) {
        self.deadline.as_mut().reset(Instant::now() + time);
    }

    /// Whether serve works on an answer now. After one, the connection waits for its client again.
    fn working(&mut self) -> bool {
        let steps = self.steps.load(Ordering::Relaxed);
        if steps != self.seen {
            self.seen = steps;
            self.head = None;
            self.arm(IDLE_TIME);
        }
        !steps.is_multiple_of(2)
    }

    /// The end of the connection, once its deadline has passed.
    fn overdue(&mut self, cx: &mut Context<'_>) -> Poll<io::Error> {
        self.deadline
            .as_mut()
            .poll(cx)
            .map(|()| io::ErrorKind::TimedOut.into())
    }

    /// `written` bytes went out, or none can: then the client has `IDLE_TIME` to read some.
    fn wrote(
        &mut self,
        cx: &mut Context<'_>,
        written: Poll<io::Result<usize>>,
    ) -> Poll<io::Result<usize>> {
        if written.is_ready() {
            self.arm(IDLE_TIME);
            return written;
        }
        Poll::Ready(Err(ready!(self.overdue(cx))))
    }
}

impl AsyncRead for Conn {
    fn poll_read(
        mut self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        buf: &mut ReadBuf<'_>,
    ) -> Poll<io::Result<()>> {
        if self.working() {
            // The body of the request has the deadline of its reader (`params`).
            return Pin::new(&mut self.stream).poll_read(cx, buf);
        }
        if self.head.is_some_and(|n| n > MAX_HEAD_BYTES) {
            return Poll::Ready(Err(io::ErrorKind::InvalidData.into()));
        }
        if let Poll::Ready(e) = self.overdue(cx) {
            return Poll::Ready(Err(e));
        }
        let before = buf.filled().len();
        ready!(Pin::new(&mut self.stream).poll_read(cx, buf))?;
        let n = buf.filled().len() - before;
        if self.head.is_none() && n > 0 {
            self.arm(HEAD_TIME);
        }
        self.head = Some(self.head.unwrap_or_default() + n);
        Poll::Ready(Ok(()))
    }
}

impl AsyncWrite for Conn {
    fn poll_write(
        mut self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        buf: &[u8],
    ) -> Poll<io::Result<usize>> {
        self.working();
        let written = Pin::new(&mut self.stream).poll_write(cx, buf);
        self.wrote(cx, written)
    }

    fn poll_write_vectored(
        mut self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        bufs: &[io::IoSlice<'_>],
    ) -> Poll<io::Result<usize>> {
        self.working();
        let written = Pin::new(&mut self.stream).poll_write_vectored(cx, bufs);
        self.wrote(cx, written)
    }

    fn is_write_vectored(&self) -> bool {
        self.stream.is_write_vectored()
    }

    fn poll_flush(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<io::Result<()>> {
        Pin::new(&mut self.stream).poll_flush(cx)
    }

    fn poll_shutdown(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<io::Result<()>> {
        Pin::new(&mut self.stream).poll_shutdown(cx)
    }
}

// The test connects clients, and no file under `src` but the dial of `net` opens a socket
// (docs/spec/census.md#dial-guard).
#[cfg(test)]
#[path = "../../tests/unit/conn.rs"]
mod tests;
