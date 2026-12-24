//! The message limit under the WebSocket layer (docs/spec/config.md#event-size, docs/spec/flow.md#path, step 2):
//! a data message above the limit is read and dropped as its bytes arrive, and the socket stays open. tungstenite
//! refuses such a frame at its header and leaves the payload on the stream, so a socket that met one could only
//! close, and each new connection took one of the hourly connections of the relay (`addr::CONNECTIONS_PER_RELAY`).
//!
//! `Limit` reads the bytes of the relay before tungstenite does, above TLS on a `wss` socket (`dial::upgrade`).
//!
//! The HTTP answer to the upgrade passes as it is, and tungstenite alone decides where it ends. `Limit` cuts one read
//! of the answer at the byte where httparse ends it (`Line`), and tungstenite parses after each read, so it reads no
//! byte after the answer; `client` turns the frame rules on only after tungstenite accepted the `101`. A parser of
//! HTTP of our own that decided the end could disagree with tungstenite (httparse takes bare `\n` line ends) and read
//! frames where tungstenite still reads the answer, or the reverse; a cut at a byte where the answer does not end
//! costs tungstenite only one more read.
//!
//! After the upgrade a text frame passes as it is; a text message in fragments is held up to the limit and joined
//! into one frame, so tungstenite never holds a part of a message that the limit drops later. A binary message is no
//! NIP-01 message: it is dropped at any size, so every binary message that tungstenite reads is a mark of `Limit`.
//! A dropped text message gives two marks, each an empty binary frame at its place in the stream: one when its first
//! `HEAD` bytes are read, one at its end. What a mark says is in a `Mark`, which the actor takes from `Limit` when it
//! reads the frame (`Limit::mark`). No relay byte becomes a mark, and a mark holds no secret that a pong could echo.
//!
//! On a live socket (`client` with a reserve) a text message above the socket reserve waits at its frame header for the
//! bytes above the reserve from the message pool (docs/spec/flow.md#permits, item 5): a `Large` mark before the
//! header asks for them, and no byte of the socket is read until the actor grants them (`Limit::grant`). The bytes of
//! the read that held the header stay unparsed meanwhile: at most one chunk, inside the reserve.

use std::collections::VecDeque;
use std::future::Future;
use std::io;
use std::pin::Pin;
use std::task::{Context, Poll, Waker, ready};

use prometheus_client::metrics::counter::Counter;
use tokio::io::{AsyncRead, AsyncWrite, ReadBuf};
use tokio_tungstenite::WebSocketStream;
use tokio_tungstenite::tungstenite::http::HeaderMap;
use tokio_tungstenite::tungstenite::{self, client::IntoClientRequest, protocol::WebSocketConfig};

use crate::bandwidth::{Bandwidth, Take};

/// The bytes of a dropped message that its first mark keeps: `["EVENT","` and a subscription id of 64 characters,
/// with room for whitespace.
pub(crate) const HEAD: usize = 128;
/// The bytes read from the socket at once.
pub(crate) const CHUNK: usize = 8 * 1024;
/// The longest frame header of RFC 6455: 2 bytes, a 64-bit length and a mask key.
const HEADER_MAX: usize = 14;
/// The frame of a mark: FIN, the binary opcode, no payload.
const MARK_FRAME: [u8; 2] = [0x82, 0];

/// The bytes of a live text message that sit in the fixed socket reserve, outside the pools (docs/spec/flow.md#permits,
/// item 5).
pub(crate) const RESERVE: u64 = 128 * 1024;

/// The upgrade of `io` to a WebSocket, with the frames above `max` bytes dropped, and the headers of its `101`. Any answer other than `101` is
/// tungstenite's error, with its headers. `reserve`: on a live socket, the bytes of a text message above which it
/// waits for the message pool at each frame header (`Mark::Large`); the history socket reads its messages under the
/// permit of its request, with `None`.
pub(crate) async fn client<S, R>(
    request: R,
    io: S,
    max: usize,
    reserve: Option<u64>,
    config: WebSocketConfig,
) -> Result<(WebSocketStream<Limit<S>>, HeaderMap), tungstenite::Error>
where
    S: AsyncRead + AsyncWrite + Unpin,
    R: IntoClientRequest + Unpin,
{
    let (mut ws, answer) =
        tokio_tungstenite::client_async_with_config(request, Limit::new(io, max), Some(config))
            .await?;
    let frames = &mut ws.get_mut().frames;
    frames.reserve = reserve;
    frames.start_frames();
    Ok((ws, answer.into_parts().0.headers))
}

/// What a mark says, in the order of the marks.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum Mark {
    /// A text message above the limit: its first `HEAD` bytes (all of them when it is shorter), which name its
    /// subscription, and the bytes of its payload read up to this mark.
    Head { head: Vec<u8>, bytes: u64 },
    /// Its end: the bytes of its payload after its `Head`.
    Tail { bytes: u64 },
    /// A text message under the limit passes the reserve with its next frame: the socket waits for `bytes` more
    /// from the message pool (`Limit::grant`).
    Large { bytes: u64 },
}

/// A socket under the WebSocket layer, with the message limit of its frames, the count of the bytes it reads
/// (`bb_net_received_bytes_total`), and on a history socket the bandwidth budget of its reads.
pub struct Limit<S> {
    io: S,
    frames: Box<Frames>,
    /// The series of the method that the socket reads for now; `None` until the owner names it, and on a live socket.
    counter: Option<Counter>,
    /// Bytes read with no series: the HTTP answer of the upgrade, and on a live socket the bytes since its last frame.
    uncounted: u64,
    gate: Option<Gate>,
    /// The bytes left that the socket reads while its owner has no request on it (`Limit::idle`).
    idle: Option<usize>,
}

impl<S: std::fmt::Debug> std::fmt::Debug for Limit<S> {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Limit")
            .field("io", &self.io)
            .field("frames", &self.frames)
            .finish_non_exhaustive()
    }
}

/// The bandwidth budget of a history socket (docs/spec/flow.md#governor, "Bandwidth"): no byte is read beyond the
/// bytes taken. The first take of a request comes from the actor (`Limit::allow`); the reads past it take `CHUNK` at
/// a time as they come, and while such a take waits the socket is not read.
struct Gate {
    bandwidth: Bandwidth,
    held: Option<Take>,
    waiting: Option<Pin<Box<dyn Future<Output = Take> + Send + Sync>>>,
    /// Counts each start and each end of a wait for a take: odd while one waits.
    stamp: u64,
}

impl<S> Limit<S> {
    fn new(io: S, max: usize) -> Self {
        Self {
            io,
            frames: Box::new(Frames::new(max)),
            counter: None,
            uncounted: 0,
            gate: None,
            idle: None,
        }
    }

    /// The bytes read from here on count in `counter`, and so do the bytes read before any counter was named.
    pub(crate) fn count(&mut self, counter: Counter) {
        self.count_read(&counter);
        self.counter = Some(counter);
    }

    /// The bytes read and not counted yet count in `counter`: a socket with no series of its own (the live socket,
    /// whose frames name the session they belong to only once parsed) counts its bytes frame by frame.
    pub(crate) fn count_read(&mut self, counter: &Counter) {
        counter.inc_by(std::mem::take(&mut self.uncounted));
    }

    /// From here on the socket reads only bytes taken from `bandwidth`.
    pub(crate) fn gate(&mut self, bandwidth: Bandwidth) {
        self.gate = Some(Gate {
            bandwidth,
            held: None,
            waiting: None,
            stamp: 0,
        });
    }

    /// The first take of a request: its answer reads it before it takes more.
    pub(crate) fn allow(&mut self, take: Take) {
        if let Some(gate) = self.gate.as_mut() {
            match gate.held.as_mut() {
                Some(held) => held.join(take),
                None => gate.held = Some(take),
            }
        }
    }

    /// The answer of a request ended: what it did not read goes back to the budget, and a take that waits leaves the
    /// queue.
    pub(crate) fn settle(&mut self) {
        if let Some(gate) = self.gate.as_mut() {
            gate.held = None;
            if gate.waiting.take().is_some() {
                // The wait ends here: the stamp is even again.
                gate.stamp += 1;
            }
        }
    }

    /// With `bytes` the socket has no request: it reads at most so many bytes, outside the budget, and then fails. A take
    /// for each socket that stands without work would keep from the budget what no relay sends; and nothing asked for
    /// what comes, so a relay that goes on sending must not go on for ever. `None`: its next request goes out.
    pub(crate) fn idle(&mut self, bytes: Option<usize>) {
        self.idle = bytes;
    }

    /// A number that changes at each start and each end of a wait for the budget, odd while one waits: a reader that
    /// sees it change, or odd, knows that the socket was not read for the budget, which is not silence.
    pub(crate) fn starved(&self) -> u64 {
        self.gate.as_ref().map_or(0, |g| g.stamp)
    }

    /// The socket under the limit: plain TCP, or TLS for `wss`.
    pub fn get_ref(&self) -> &S {
        &self.io
    }

    /// The limit of the messages that start from here on: a NIP-77 session reads its frames on the history socket
    /// with a limit of its own (docs/spec/flow.md#path, step 2). The limit of tungstenite, set at the upgrade, must
    /// not be below it.
    pub(crate) fn set_max(&mut self, max: usize) {
        self.frames.max = u64::try_from(max).unwrap_or(u64::MAX);
    }

    /// What the mark that tungstenite gave last says; each mark gives one.
    pub(crate) fn mark(&mut self) -> Option<Mark> {
        self.frames.marks.pop_front()
    }

    /// The bytes of the last `Large` mark are held: the frame goes on, and so does the socket.
    pub(crate) fn grant(&mut self) {
        let frames = &mut self.frames;
        let Some(bytes) = frames.wants.take() else {
            return;
        };
        frames.granted = frames.granted.saturating_add(bytes);
        let parked = std::mem::take(&mut frames.parked);
        frames.parse(&parked);
        if let Some(waker) = frames.waker.take() {
            waker.wake();
        }
    }

    /// The payload bytes of dropped messages that no mark taken so far counts: at the end of the socket, the bytes
    /// of a message whose end never came.
    pub(crate) fn unmarked(&self) -> u64 {
        let marked = self.frames.marks.iter().map(|m| match m {
            Mark::Head { bytes, .. } | Mark::Tail { bytes } => *bytes,
            Mark::Large { .. } => 0,
        });
        let running = match &self.frames.message {
            Message::Dropped { bytes, .. } | Message::Marked { bytes } => *bytes,
            Message::None | Message::Held { .. } | Message::Binary => 0,
        };
        marked.fold(running, u64::saturating_add)
    }
}

impl<S: AsyncRead + Unpin> AsyncRead for Limit<S> {
    fn poll_read(
        self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        buf: &mut ReadBuf<'_>,
    ) -> Poll<io::Result<()>> {
        let this = self.get_mut();
        let frames = &mut this.frames;
        loop {
            if frames.give(buf) {
                return Poll::Ready(Ok(()));
            }
            // A broken frame order fails the stream only after every byte before it went to tungstenite.
            if let Some(error) = frames.failed {
                return Poll::Ready(Err(io::Error::new(io::ErrorKind::InvalidData, error)));
            }
            // The frame waits for its bytes of the message pool: the socket is not read, and `grant` wakes the read.
            if frames.wants.is_some() {
                frames.waker = Some(cx.waker().clone());
                return Poll::Pending;
            }
            let room = match (this.idle, this.gate.as_mut()) {
                (Some(0), _) => return Poll::Ready(Err(io::Error::other("too much unasked"))),
                (Some(left), _) => left.min(CHUNK),
                (None, Some(gate)) => ready!(gate.room(cx)),
                (None, None) => CHUNK,
            };
            let mut chunk = ReadBuf::new(frames.chunk.get_mut(..room).unwrap_or_default());
            ready!(Pin::new(&mut this.io).poll_read(cx, &mut chunk))?;
            let n = chunk.filled().len();
            if n == 0 {
                // The end of the stream: tungstenite sees it, also inside a frame.
                return Poll::Ready(Ok(()));
            }
            let read = u64::try_from(n).unwrap_or(u64::MAX);
            match &this.counter {
                Some(counter) => {
                    counter.inc_by(read);
                }
                None => this.uncounted = this.uncounted.saturating_add(read),
            }
            if let Some(left) = this.idle.as_mut() {
                *left = left.saturating_sub(n);
            } else if let Some(held) = this.gate.as_mut().and_then(|g| g.held.as_mut()) {
                held.spend(read);
            }
            frames.feed(n);
        }
    }
}

impl<S: AsyncWrite + Unpin> AsyncWrite for Limit<S> {
    fn poll_write(
        self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        buf: &[u8],
    ) -> Poll<io::Result<usize>> {
        Pin::new(&mut self.get_mut().io).poll_write(cx, buf)
    }

    fn poll_flush(self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<io::Result<()>> {
        Pin::new(&mut self.get_mut().io).poll_flush(cx)
    }

    fn poll_shutdown(self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<io::Result<()>> {
        Pin::new(&mut self.get_mut().io).poll_shutdown(cx)
    }
}

impl Gate {
    /// The bytes that the next read may take, at most `CHUNK`; a take of `CHUNK` from the budget when none are held.
    fn room(&mut self, cx: &mut Context<'_>) -> Poll<usize> {
        let held = self.held.as_ref().map_or(0, Take::bytes);
        if held > 0 {
            return Poll::Ready(usize::try_from(held).unwrap_or(usize::MAX).min(CHUNK));
        }
        let bandwidth = &self.bandwidth;
        let stamp = &mut self.stamp;
        let waiting = self.waiting.get_or_insert_with(|| {
            *stamp += 1;
            Box::pin(bandwidth.take(u64::try_from(CHUNK).unwrap_or(u64::MAX)))
        });
        let take = ready!(waiting.as_mut().poll(cx));
        self.waiting = None;
        self.stamp += 1;
        let room = usize::try_from(take.bytes())
            .unwrap_or(usize::MAX)
            .min(CHUNK);
        self.held = Some(take);
        Poll::Ready(room)
    }
}

/// Where the next byte of the stream belongs.
#[derive(Clone, Copy, Debug)]
enum At {
    /// The HTTP answer, given as it is: the bytes of its current line given so far (`Line`).
    Http(Line),
    /// A frame header, collected in `Frames::header`.
    Header,
    /// Payload bytes left of a frame that passes, joins the held message, or is dropped.
    Pass(u64),
    Hold(u64),
    Drop(u64),
}

/// The line of the HTTP answer that the last given byte is in. httparse 1.10 skips empty lines before the status line
/// (`skip_empty_lines`), and the answer ends at the `\n` of the first empty line after it, `\n` or `\r\n`
/// (`parse_headers_iter_uninit`): the one read of tungstenite that `Limit` cuts ends there.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Line {
    /// No byte but `\r` and `\n` yet.
    Start,
    Empty,
    /// The line holds only `\r`.
    Cr,
    Other,
}

/// The data message that runs.
#[derive(Debug)]
enum Message {
    None,
    /// A text message in fragments of at most `max` bytes so far: its payload.
    Held {
        bytes: Vec<u8>,
    },
    /// A text message above `max`: its first bytes while they are fewer than `HEAD`, and its payload bytes read.
    Dropped {
        head: Vec<u8>,
        bytes: u64,
    },
    /// Its `Head` mark is out: the payload bytes read since.
    Marked {
        bytes: u64,
    },
    /// A binary message, dropped whole.
    Binary,
}

#[derive(Debug)]
struct Frames {
    max: u64,
    at: At,
    message: Message,
    header: [u8; HEADER_MAX],
    header_len: usize,
    /// The FIN bit of the frame whose payload runs.
    fin: bool,
    chunk: Box<[u8]>,
    /// Bytes for tungstenite, and how many of them it has read.
    out: Vec<u8>,
    given: usize,
    /// The marks in `out` or in tungstenite that the actor has not taken.
    marks: VecDeque<Mark>,
    /// Frames out of order (RFC 6455, section 5.4): the stream fails when `out` is empty.
    failed: Option<&'static str>,
    /// The socket reserve of a text message on a live socket; `None`: no message waits.
    reserve: Option<u64>,
    /// The bytes of the message pool that the message that runs holds above the reserve.
    granted: u64,
    /// The bytes of the last `Large` mark, until `grant`: no byte is parsed or read.
    wants: Option<u64>,
    /// The bytes read after the frame header that waits, parsed at `grant`.
    parked: Vec<u8>,
    /// The read that returned `Pending` while the frame waits.
    waker: Option<Waker>,
}

impl Frames {
    fn new(max: usize) -> Self {
        Self {
            max: u64::try_from(max).unwrap_or(u64::MAX),
            at: At::Http(Line::Start),
            message: Message::None,
            header: [0; HEADER_MAX],
            header_len: 0,
            fin: false,
            chunk: vec![0; CHUNK].into_boxed_slice(),
            out: Vec::new(),
            given: 0,
            marks: VecDeque::new(),
            failed: None,
            reserve: None,
            granted: 0,
            wants: None,
            parked: Vec::new(),
            waker: None,
        }
    }

    /// tungstenite accepted the answer: it read no byte after it, so the bytes not given yet are the first frames.
    fn start_frames(&mut self) {
        let rest = self.out.split_off(self.given);
        self.out.clear();
        self.given = 0;
        self.at = At::Header;
        self.parse(&rest);
    }

    /// Copies waiting bytes into `buf`; false when none wait. A read of the HTTP answer ends where the answer can end.
    fn give(&mut self, buf: &mut ReadBuf<'_>) -> bool {
        let waiting = self.out.get(self.given..).unwrap_or_default();
        if waiting.is_empty() {
            return false;
        }
        let mut n = waiting.len().min(buf.remaining());
        if let At::Http(mut line) = self.at {
            for (i, &b) in waiting.iter().take(n).enumerate() {
                line = match (b, line) {
                    (b'\n', Line::Empty | Line::Cr) => {
                        n = i + 1;
                        Line::Empty
                    }
                    (b'\n', Line::Other) => Line::Empty,
                    (b'\r', Line::Empty) => Line::Cr,
                    (b'\r' | b'\n', Line::Start) => Line::Start,
                    _ => Line::Other,
                };
                if n == i + 1 {
                    break;
                }
            }
            self.at = At::Http(line);
        }
        buf.put_slice(waiting.get(..n).unwrap_or_default());
        self.given += n;
        if self.given == self.out.len() {
            self.out.clear();
            self.given = 0;
        }
        true
    }

    /// The first `n` bytes of `chunk`.
    fn feed(&mut self, n: usize) {
        let chunk = std::mem::take(&mut self.chunk);
        let bytes = chunk.get(..n).unwrap_or_default();
        if matches!(self.at, At::Http(_)) {
            self.out.extend_from_slice(bytes);
        } else {
            self.parse(bytes);
        }
        self.chunk = chunk;
    }

    /// Bytes after the answer, through the frame rules; nothing after a broken frame order. The bytes after a header
    /// that waits for the message pool are parked.
    fn parse(&mut self, mut bytes: &[u8]) {
        while self.failed.is_none()
            && let Some((&first, rest)) = bytes.split_first()
        {
            if self.wants.is_some() {
                self.parked.extend_from_slice(bytes);
                return;
            }
            match self.at {
                At::Http(_) => return,
                At::Header => {
                    if let Some(slot) = self.header.get_mut(self.header_len) {
                        *slot = first;
                    }
                    self.header_len += 1;
                    bytes = rest;
                    if let Some((len, header_len)) = frame_len(&self.header[..self.header_len])
                        && header_len == self.header_len
                    {
                        self.header_len = 0;
                        self.frame(len, header_len);
                    }
                }
                At::Pass(left) | At::Hold(left) | At::Drop(left) => {
                    let take = usize::try_from(left).unwrap_or(usize::MAX).min(bytes.len());
                    let (payload, rest) = bytes.split_at(take);
                    bytes = rest;
                    self.payload(payload);
                    let left = left - u64::try_from(take).unwrap_or(left);
                    self.at = match self.at {
                        At::Pass(_) => At::Pass(left),
                        At::Hold(_) => At::Hold(left),
                        _ => At::Drop(left),
                    };
                    if left == 0 {
                        self.frame_end();
                    }
                }
            }
        }
    }

    /// A frame header of `header_len` bytes is complete in `header`; `len` is its payload length.
    fn frame(&mut self, len: u64, header_len: usize) {
        let [b0, b1, ..] = self.header;
        let opcode = b0 & 0x0f;
        self.fin = b0 & 0x80 != 0;
        let plain_data = b0 & 0x70 == 0 && b1 & 0x80 == 0 && opcode <= 2;
        self.at = if !plain_data {
            // A control frame, or a frame that tungstenite refuses (reserved bits or opcode, a mask): as it is.
            self.out.extend_from_slice(&self.header[..header_len]);
            At::Pass(len)
        } else {
            if opcode == 1 && matches!(self.message, Message::None) {
                self.granted = 0;
            }
            match (opcode, &mut self.message) {
                (1, Message::None) if len > self.max => {
                    self.message = Message::Dropped {
                        head: Vec::with_capacity(HEAD),
                        bytes: 0,
                    };
                    At::Drop(len)
                }
                (1, Message::None) if self.fin => {
                    // The mark goes before the header: tungstenite reads the payload right after it.
                    self.ask_pool(len);
                    self.out.extend_from_slice(&self.header[..header_len]);
                    At::Pass(len)
                }
                (1, Message::None) => {
                    self.message = Message::Held { bytes: Vec::new() };
                    self.ask_pool(len);
                    At::Hold(len)
                }
                (2, Message::None) => {
                    self.message = Message::Binary;
                    At::Drop(len)
                }
                (0, Message::Held { bytes }) => {
                    let held = u64::try_from(bytes.len()).unwrap_or(u64::MAX);
                    if held.saturating_add(len) > self.max {
                        bytes.truncate(HEAD);
                        let head = std::mem::take(bytes);
                        self.message = Message::Dropped { head, bytes: held };
                        self.mark_when_full();
                        At::Drop(len)
                    } else {
                        self.ask_pool(held.saturating_add(len));
                        At::Hold(len)
                    }
                }
                (0, Message::Dropped { .. } | Message::Marked { .. } | Message::Binary) => {
                    At::Drop(len)
                }
                // A continuation with no message, or a new message inside one.
                _ => {
                    self.failed = Some("websocket fragments out of order");
                    return;
                }
            }
        };
        if len == 0 {
            self.frame_end();
        }
    }

    fn payload(&mut self, payload: &[u8]) {
        let len = u64::try_from(payload.len()).unwrap_or(u64::MAX);
        match (self.at, &mut self.message) {
            (At::Pass(_), _) => self.out.extend_from_slice(payload),
            (At::Hold(_), Message::Held { bytes }) => bytes.extend_from_slice(payload),
            (At::Drop(_), Message::Dropped { head, bytes }) => {
                // The `Head` mark counts the bytes up to its place, whatever the reads of the socket were.
                let room = HEAD.saturating_sub(head.len()).min(payload.len());
                let (first, rest) = payload.split_at(room);
                head.extend_from_slice(first);
                *bytes = bytes.saturating_add(u64::try_from(room).unwrap_or(u64::MAX));
                self.mark_when_full();
                if !rest.is_empty() {
                    self.payload(rest);
                }
            }
            (At::Drop(_), Message::Marked { bytes }) => *bytes = bytes.saturating_add(len),
            _ => {}
        }
    }

    /// The payload of the frame ended. A passed frame never ends the message in fragments: it is a control frame
    /// between two of its fragments, or no message runs.
    fn frame_end(&mut self) {
        let passed = matches!(self.at, At::Pass(_));
        self.at = At::Header;
        if passed || !self.fin {
            return;
        }
        match std::mem::replace(&mut self.message, Message::None) {
            // FIN and the text opcode.
            Message::Held { bytes } => self.write_frame(0x81, &bytes),
            // Shorter than `HEAD`: only under a limit below `HEAD`.
            Message::Dropped { head, bytes } => {
                self.write_mark(Mark::Head { head, bytes });
                self.write_mark(Mark::Tail { bytes: 0 });
            }
            Message::Marked { bytes } => self.write_mark(Mark::Tail { bytes }),
            Message::None | Message::Binary => {}
        }
    }

    /// A text message of `total` bytes up to the end of this frame, under the limit: the bytes above the reserve that
    /// it does not hold yet are asked by a `Large` mark, and the frame waits for them (`Limit::grant`).
    fn ask_pool(&mut self, total: u64) {
        let Some(reserve) = self.reserve else {
            return;
        };
        let need = total.saturating_sub(reserve).saturating_sub(self.granted);
        if need > 0 {
            self.write_mark(Mark::Large { bytes: need });
            self.wants = Some(need);
        }
    }

    /// The `Head` mark goes out as soon as the head is full, or at the end of a shorter message (`frame_end`).
    fn mark_when_full(&mut self) {
        if matches!(&self.message, Message::Dropped { head, .. } if head.len() >= HEAD)
            && let Message::Dropped { head, bytes } =
                std::mem::replace(&mut self.message, Message::Marked { bytes: 0 })
        {
            self.write_mark(Mark::Head { head, bytes });
        }
    }

    fn write_mark(&mut self, mark: Mark) {
        self.out.extend_from_slice(&MARK_FRAME);
        self.marks.push_back(mark);
    }

    /// One unmasked frame of a server (RFC 6455, section 5.2).
    fn write_frame(&mut self, b0: u8, payload: &[u8]) {
        self.out.push(b0);
        let len = payload.len();
        if len < 126 {
            self.out.push(u8::try_from(len).unwrap_or(0));
        } else if let Ok(len) = u16::try_from(len) {
            self.out.push(126);
            self.out.extend_from_slice(&len.to_be_bytes());
        } else {
            self.out.push(127);
            self.out
                .extend_from_slice(&u64::try_from(len).unwrap_or(u64::MAX).to_be_bytes());
        }
        self.out.extend_from_slice(payload);
    }
}

/// The payload length and the header length of a frame whose header starts `header`; `None` while too few bytes.
fn frame_len(header: &[u8]) -> Option<(u64, usize)> {
    let [_, b1, rest @ ..] = header else {
        return None;
    };
    let mask = if b1 & 0x80 == 0 { 0 } else { 4 };
    let (len, ext) = match b1 & 0x7f {
        126 => (
            u64::from(u16::from_be_bytes(rest.get(..2)?.try_into().ok()?)),
            2,
        ),
        127 => (u64::from_be_bytes(rest.get(..8)?.try_into().ok()?), 8),
        n => (u64::from(n), 0),
    };
    Some((len, 2 + ext + mask))
}

#[cfg(test)]
mod tests;
