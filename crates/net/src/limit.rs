//! The message limit under the WebSocket layer (docs/spec/config.md#event-size, docs/spec/flow.md#path, step 2):
//! a data message above the limit is read and dropped as its bytes arrive, never held, and the socket stays open.
//! tungstenite refuses such a frame at its header and leaves the payload on the stream, so a socket that met one
//! could only close, and each new connection took one of the hourly connections of the relay
//! (`addr::CONNECTIONS_PER_RELAY`).
//!
//! `Limit` reads the frames of the relay before tungstenite does. A frame of the relay passes as it is; a message in
//! fragments is joined into one frame, so tungstenite never holds a part of a message that the limit drops later. In
//! place of a dropped message tungstenite reads one binary message, the mark: the random nonce of the socket, then
//! the first `HEAD` bytes of the dropped message, which name its subscription (`Socket::dropped`). A relay cannot
//! write a mark: it does not know the nonce.

use std::io;
use std::pin::Pin;
use std::task::{Context, Poll, ready};

use tokio::io::{AsyncRead, AsyncWrite, ReadBuf};

/// The bytes of a dropped message that its mark keeps: `["EVENT","` and a subscription id of 64 characters, with
/// room for whitespace.
pub(crate) const HEAD: usize = 128;
/// The length of the nonce of a socket.
pub(crate) const NONCE: usize = 16;
/// The bytes read from the socket at once.
const CHUNK: usize = 8 * 1024;
/// The longest frame header of RFC 6455: 2 bytes, a 64-bit length and a mask key.
const HEADER_MAX: usize = 14;
/// The end of the HTTP answer to the upgrade: the frames start after it.
const HTTP_END: &[u8; 4] = b"\r\n\r\n";

/// A socket under the WebSocket layer, with the message limit of its frames.
#[derive(Debug)]
pub struct Limit<S> {
    io: S,
    /// `None`: every byte passes as it is.
    frames: Option<Box<Frames>>,
}

impl<S> Limit<S> {
    /// Frames above `max` bytes are dropped, each with a mark of `nonce`.
    pub(crate) fn new(io: S, max: usize, nonce: [u8; NONCE]) -> Self {
        Self {
            io,
            frames: Some(Box::new(Frames::new(max, nonce))),
        }
    }

    /// Every byte passes as it is: the socket under TLS, whose bytes are records and not frames.
    // The `wss` path moves above TLS once the dial does its own TLS handshake (docs/spec/code.md#dependencies).
    pub(crate) fn raw(io: S) -> Self {
        Self { io, frames: None }
    }
}

impl<S: AsyncRead + Unpin> AsyncRead for Limit<S> {
    fn poll_read(
        self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        buf: &mut ReadBuf<'_>,
    ) -> Poll<io::Result<()>> {
        let this = self.get_mut();
        let Some(frames) = this.frames.as_mut() else {
            return Pin::new(&mut this.io).poll_read(cx, buf);
        };
        loop {
            if frames.give(buf) {
                return Poll::Ready(Ok(()));
            }
            let mut chunk = ReadBuf::new(&mut frames.chunk);
            ready!(Pin::new(&mut this.io).poll_read(cx, &mut chunk))?;
            let n = chunk.filled().len();
            if n == 0 {
                // The end of the stream: tungstenite sees it, also inside a frame.
                return Poll::Ready(Ok(()));
            }
            frames.feed(n)?;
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

/// Where the next byte of the stream belongs.
#[derive(Clone, Copy, Debug)]
enum At {
    /// The HTTP answer: the bytes of `HTTP_END` matched so far.
    Http(usize),
    /// A frame header, collected in `Frames::header`.
    Header,
    /// Payload bytes left of a frame that passes, joins the held message, or is dropped.
    Pass(u64),
    Hold(u64),
    Drop(u64),
}

/// The data message that runs in fragments.
#[derive(Debug)]
enum Message {
    None,
    /// At most `max` bytes so far: the opcode of its first frame and its payload.
    Held {
        opcode: u8,
        bytes: Vec<u8>,
    },
    /// Above `max`: its first bytes while they are fewer than `HEAD`.
    Dropped {
        head: Vec<u8>,
    },
    /// Above `max`, and its mark is out.
    Marked,
}

#[derive(Debug)]
struct Frames {
    max: u64,
    nonce: [u8; NONCE],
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
}

impl Frames {
    fn new(max: usize, nonce: [u8; NONCE]) -> Self {
        Self {
            max: u64::try_from(max).unwrap_or(u64::MAX),
            nonce,
            at: At::Http(0),
            message: Message::None,
            header: [0; HEADER_MAX],
            header_len: 0,
            fin: false,
            chunk: vec![0; CHUNK].into_boxed_slice(),
            out: Vec::new(),
            given: 0,
        }
    }

    /// Copies waiting bytes into `buf`; false when none wait.
    fn give(&mut self, buf: &mut ReadBuf<'_>) -> bool {
        let waiting = self.out.get(self.given..).unwrap_or_default();
        if waiting.is_empty() {
            return false;
        }
        let n = waiting.len().min(buf.remaining());
        buf.put_slice(waiting.get(..n).unwrap_or_default());
        self.given += n;
        if self.given == self.out.len() {
            self.out.clear();
            self.given = 0;
        }
        true
    }

    /// The first `n` bytes of `chunk`, through the frame rules.
    fn feed(&mut self, n: usize) -> io::Result<()> {
        let chunk = std::mem::take(&mut self.chunk);
        let result = self.parse(chunk.get(..n).unwrap_or_default());
        self.chunk = chunk;
        result
    }

    fn parse(&mut self, mut bytes: &[u8]) -> io::Result<()> {
        while let Some((&first, rest)) = bytes.split_first() {
            match self.at {
                At::Http(matched) => {
                    self.out.push(first);
                    bytes = rest;
                    let matched = if HTTP_END.get(matched) == Some(&first) {
                        matched + 1
                    } else {
                        usize::from(first == b'\r')
                    };
                    self.at = if matched == HTTP_END.len() {
                        At::Header
                    } else {
                        At::Http(matched)
                    };
                }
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
                        self.frame(len, header_len)?;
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
        Ok(())
    }

    /// A frame header of `header_len` bytes is complete in `header`; `len` is its payload length.
    fn frame(&mut self, len: u64, header_len: usize) -> io::Result<()> {
        let [b0, b1, ..] = self.header;
        let opcode = b0 & 0x0f;
        self.fin = b0 & 0x80 != 0;
        let plain_data = b0 & 0x70 == 0 && b1 & 0x80 == 0 && opcode <= 2;
        self.at = if !plain_data {
            // A control frame, or a frame that tungstenite refuses (reserved bits or opcode, a mask): as it is.
            self.out.extend_from_slice(&self.header[..header_len]);
            At::Pass(len)
        } else {
            match (opcode, &mut self.message) {
                (1 | 2, Message::None) if len > self.max => {
                    self.message = Message::Dropped {
                        head: Vec::with_capacity(HEAD),
                    };
                    At::Drop(len)
                }
                (1 | 2, Message::None) if self.fin => {
                    self.out.extend_from_slice(&self.header[..header_len]);
                    At::Pass(len)
                }
                (1 | 2, Message::None) => {
                    self.message = Message::Held {
                        opcode,
                        bytes: Vec::new(),
                    };
                    At::Hold(len)
                }
                (0, Message::Held { bytes, .. }) => {
                    let held = u64::try_from(bytes.len()).unwrap_or(u64::MAX);
                    if held.saturating_add(len) > self.max {
                        bytes.truncate(HEAD);
                        let head = std::mem::take(bytes);
                        self.message = Message::Dropped { head };
                        self.mark_when_full();
                        At::Drop(len)
                    } else {
                        At::Hold(len)
                    }
                }
                (0, Message::Dropped { .. } | Message::Marked) => At::Drop(len),
                // A continuation with no message, or a new message inside one (RFC 6455, section 5.4).
                _ => {
                    return Err(io::Error::new(
                        io::ErrorKind::InvalidData,
                        "websocket fragments out of order",
                    ));
                }
            }
        };
        if len == 0 {
            self.frame_end();
        }
        Ok(())
    }

    fn payload(&mut self, payload: &[u8]) {
        match (self.at, &mut self.message) {
            (At::Pass(_), _) => self.out.extend_from_slice(payload),
            (At::Hold(_), Message::Held { bytes, .. }) => bytes.extend_from_slice(payload),
            (At::Drop(_), Message::Dropped { head }) => {
                let room = HEAD.saturating_sub(head.len()).min(payload.len());
                head.extend_from_slice(payload.get(..room).unwrap_or_default());
                self.mark_when_full();
            }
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
            Message::Held { opcode, bytes } => self.write_frame(0x80 | opcode, &bytes),
            // Shorter than `HEAD`: only under a limit below `HEAD`.
            Message::Dropped { head } => self.write_mark(&head),
            Message::Marked | Message::None => {}
        }
    }

    /// The mark goes out as soon as the head is full, or at the end of a shorter message (`frame_end`).
    fn mark_when_full(&mut self) {
        if matches!(&self.message, Message::Dropped { head } if head.len() >= HEAD)
            && let Message::Dropped { head } = std::mem::replace(&mut self.message, Message::Marked)
        {
            self.write_mark(&head);
        }
    }

    fn write_mark(&mut self, head: &[u8]) {
        let mut payload = self.nonce.to_vec();
        payload.extend_from_slice(head);
        // FIN and the binary opcode.
        self.write_frame(0x82, &payload);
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
