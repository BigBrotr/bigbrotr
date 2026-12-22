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
pub(super) struct Peer {
    addr: SocketAddr,
    steps: Steps,
}

impl Peer {
    pub(super) fn addr(&self) -> SocketAddr {
        self.addr
    }

    /// serve works on an answer until the guard goes.
    pub(super) fn answering(&self) -> Answering {
        self.steps.fetch_add(1, Ordering::Relaxed);
        Answering(Arc::clone(&self.steps))
    }
}

pub(super) struct Answering(Steps);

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

#[cfg(test)]
mod tests {
    use tokio::time::timeout;

    use super::*;

    // Property: with every slot taken a new connection waits, and the end of one lets it in. Source of truth: "at most
    // 1,024 open connections per serve" (docs/spec/security.md#hostile-reader), here with two slots; the paused clock
    // moves an hour on only when nothing else can go on.
    #[tokio::test(start_paused = true)]
    async fn a_full_house_waits() {
        const HOUR: Duration = Duration::from_secs(3600);
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = TcpListener::local_addr(&listener).unwrap();
        let mut door = Door {
            listener,
            slots: Arc::new(Semaphore::new(2)),
        };
        let mut clients = Vec::new();
        for _ in 0..3 {
            clients.push(TcpStream::connect(addr).await.unwrap());
        }
        let first = door.accept().await;
        let _second = door.accept().await;
        assert!(timeout(HOUR, door.accept()).await.is_err());
        drop(first);
        assert!(timeout(HOUR, door.accept()).await.is_ok());
    }
}
