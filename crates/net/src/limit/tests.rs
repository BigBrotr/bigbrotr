//! Property: through `Limit`, tungstenite reads every data message of at most the limit whole and in order, one
//! mark with the first `HEAD` bytes in the place of each message above it, and every ping; it never meets a message
//! above the limit. Source of truth: the messages the test writes, framed here by RFC 6455 (section 5.2), and the
//! frame reader of tungstenite, configured with the same limit, which fails on any message above it.

#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

use std::collections::VecDeque;
use std::io::{self, Read, Write};
use std::pin::Pin;
use std::task::{Context, Poll, Waker};

use proptest::prelude::*;
use tokio::io::{AsyncRead, ReadBuf};
use tokio_tungstenite::tungstenite::protocol::{Role, WebSocket, WebSocketConfig};
use tokio_tungstenite::tungstenite::{self, Message};

use super::{HEAD, Limit, NONCE};

const HTTP: &[u8] = b"HTTP/1.1 101 Switching Protocols\r\nUpgrade: websocket\r\n\r\n";
const NONCE_OF_TEST: [u8; NONCE] = [7; NONCE];

/// The bytes of a stream in the pieces in which the socket gives them.
struct Pieces(VecDeque<Vec<u8>>);

impl AsyncRead for Pieces {
    fn poll_read(
        mut self: Pin<&mut Self>,
        _: &mut Context<'_>,
        buf: &mut ReadBuf<'_>,
    ) -> Poll<io::Result<()>> {
        if let Some(mut piece) = self.0.pop_front() {
            let n = piece.len().min(buf.remaining());
            buf.put_slice(&piece[..n]);
            if n < piece.len() {
                self.0.push_front(piece.split_off(n));
            }
        }
        Poll::Ready(Ok(()))
    }
}

/// What `Limit` gives for `stream` cut at `cuts`, read to its end, or its error.
fn through(stream: &[u8], cuts: &[usize], max: usize) -> io::Result<Vec<u8>> {
    let mut at = 0;
    let mut pieces = VecDeque::new();
    for &cut in cuts {
        let cut = cut.min(stream.len());
        if cut > at {
            pieces.push_back(stream[at..cut].to_vec());
            at = cut;
        }
    }
    pieces.push_back(stream[at..].to_vec());
    let mut limit = Limit::new(Pieces(pieces), max, NONCE_OF_TEST);
    let mut cx = Context::from_waker(Waker::noop());
    let mut out = Vec::new();
    loop {
        let mut space = [0; 1000];
        let mut buf = ReadBuf::new(&mut space);
        match Pin::new(&mut limit).poll_read(&mut cx, &mut buf) {
            Poll::Ready(Ok(())) if buf.filled().is_empty() => return Ok(out),
            Poll::Ready(Ok(())) => out.extend_from_slice(buf.filled()),
            Poll::Ready(Err(e)) => return Err(e),
            Poll::Pending => panic!("the pieces are always ready"),
        }
    }
}

/// An unmasked frame of a server, its length in the shortest form.
fn frame(fin: bool, opcode: u8, payload: &[u8]) -> Vec<u8> {
    let mut f = vec![if fin { 0x80 | opcode } else { opcode }];
    match payload.len() {
        n @ 0..=125 => f.push(u8::try_from(n).unwrap()),
        n @ 126..=65_535 => {
            f.push(126);
            f.extend_from_slice(&u16::try_from(n).unwrap().to_be_bytes());
        }
        n => {
            f.push(127);
            f.extend_from_slice(&u64::try_from(n).unwrap().to_be_bytes());
        }
    }
    f.extend_from_slice(payload);
    f
}

/// The frames after the HTTP answer, read by tungstenite with the limit `max`.
struct Pipe(io::Cursor<Vec<u8>>);

impl Read for Pipe {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        self.0.read(buf)
    }
}

impl Write for Pipe {
    // The pongs of tungstenite go nowhere.
    fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
        Ok(buf.len())
    }

    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}

fn messages(frames: Vec<u8>, max: usize) -> Vec<Message> {
    let config = WebSocketConfig::default()
        .max_message_size(Some(max))
        .max_frame_size(Some(max));
    let mut ws =
        WebSocket::from_raw_socket(Pipe(io::Cursor::new(frames)), Role::Client, Some(config));
    let mut got = Vec::new();
    loop {
        match ws.read() {
            Ok(m) => got.push(m),
            Err(tungstenite::Error::Io(e)) if e.kind() == io::ErrorKind::UnexpectedEof => {
                return got;
            }
            Err(tungstenite::Error::Protocol(
                tungstenite::error::ProtocolError::ResetWithoutClosingHandshake,
            )) => return got,
            Err(e) => panic!("tungstenite: {e}"),
        }
    }
}

/// One data message of the relay: text or binary, its payload, where it is cut into fragments, and whether a ping
/// comes between its fragments.
#[derive(Clone, Debug)]
struct Sent {
    text: bool,
    payload: Vec<u8>,
    cuts: Vec<usize>,
    ping: bool,
}

fn sent() -> impl Strategy<Value = Sent> {
    (
        any::<bool>(),
        0..900_usize,
        proptest::collection::vec(0..900_usize, 0..4),
        any::<bool>(),
    )
        .prop_map(|(text, len, mut cuts, ping)| {
            // ASCII: valid UTF-8 at every cut, so a text message is valid whole.
            let payload = (0..len)
                .map(|i| b'a' + u8::try_from(i % 26).unwrap())
                .collect();
            cuts.retain(|&c| c < len);
            cuts.sort_unstable();
            cuts.dedup();
            Sent {
                text,
                payload,
                cuts,
                ping,
            }
        })
}

fn wire(sent: &[Sent]) -> Vec<u8> {
    let mut stream = HTTP.to_vec();
    for s in sent {
        let opcode = if s.text { 1 } else { 2 };
        let mut from = 0;
        let mut first = true;
        for &cut in s.cuts.iter().chain([&s.payload.len()]) {
            let last = cut == s.payload.len();
            stream.extend(frame(
                last,
                if first { opcode } else { 0 },
                &s.payload[from..cut],
            ));
            if s.ping && !last {
                stream.extend(frame(true, 9, b"p"));
            }
            from = cut;
            first = false;
        }
    }
    stream
}

proptest! {
    #[test]
    fn keeps_each_message_or_marks_it(
        sent in proptest::collection::vec(sent(), 0..12),
        cuts in proptest::collection::vec(0..10_000_usize, 0..40),
        // The mark must fit the limit; the smallest real limit is 2 KiB (docs/spec/config.md, `max_event_size`).
        max in NONCE + HEAD..600_usize,
    ) {
        let stream = wire(&sent);
        let mut cuts = cuts;
        cuts.sort_unstable();
        let out = through(&stream, &cuts, max).unwrap();
        prop_assert_eq!(&out[..HTTP.len()], HTTP);
        let got = messages(out[HTTP.len()..].to_vec(), max);
        let pings = got.iter().filter(|m| matches!(m, Message::Ping(_))).count();
        let data: Vec<Message> = got.into_iter().filter(|m| !matches!(m, Message::Ping(_))).collect();
        let want: Vec<Message> = sent
            .iter()
            .map(|s| {
                if s.payload.len() > max {
                    let mut mark = NONCE_OF_TEST.to_vec();
                    mark.extend_from_slice(&s.payload[..s.payload.len().min(HEAD)]);
                    Message::binary(mark)
                } else if s.text {
                    Message::text(String::from_utf8(s.payload.clone()).unwrap())
                } else {
                    Message::binary(s.payload.clone())
                }
            })
            .collect();
        prop_assert_eq!(data, want);
        let want_pings: usize = sent.iter().filter(|s| s.ping).map(|s| s.cuts.len()).sum();
        prop_assert_eq!(pings, want_pings);
    }
}

/// A continuation with no message before it breaks RFC 6455 (section 5.4): the stream fails, as a socket error.
#[test]
fn continuation_alone_fails() {
    let mut stream = HTTP.to_vec();
    stream.extend(frame(true, 0, b"x"));
    let err = through(&stream, &[], 100).unwrap_err();
    assert_eq!(err.kind(), io::ErrorKind::InvalidData);
}

/// A frame header cut anywhere, also inside its 64-bit length: the message above the limit is still one mark.
#[test]
fn header_cut_anywhere() {
    let payload = vec![b'x'; 70_000];
    let mut stream = HTTP.to_vec();
    stream.extend(frame(true, 1, &payload));
    let at = HTTP.len();
    for cut in at..at + 10 {
        let out = through(&stream, &[cut, cut + 1], 1_000).unwrap();
        let mut mark = NONCE_OF_TEST.to_vec();
        mark.extend_from_slice(&payload[..HEAD]);
        assert_eq!(messages(out[at..].to_vec(), 1_000), [Message::binary(mark)]);
    }
}

/// Under a limit below `HEAD`, a dropped message shorter than `HEAD` gets its mark at its end, with all its bytes.
#[test]
fn short_message_marked_at_its_end() {
    let payload = b"twenty bytes of text";
    let mut stream = HTTP.to_vec();
    stream.extend(frame(false, 1, &payload[..15]));
    stream.extend(frame(true, 0, &payload[15..]));
    let out = through(&stream, &[], 10).unwrap();
    let mut mark = NONCE_OF_TEST.to_vec();
    mark.extend_from_slice(payload);
    assert_eq!(
        messages(out[HTTP.len()..].to_vec(), 1_000),
        [Message::binary(mark)]
    );
}

/// A relay that sends `count` text messages of `len` bytes each, one frame each, made as they are read: the test
/// holds none of them either.
struct Flood {
    http: &'static [u8],
    count: usize,
    len: u64,
    /// Bytes of the current frame given so far, its header included.
    at: u64,
    reads: usize,
}

impl AsyncRead for Flood {
    fn poll_read(
        mut self: Pin<&mut Self>,
        _: &mut Context<'_>,
        buf: &mut ReadBuf<'_>,
    ) -> Poll<io::Result<()>> {
        self.reads += 1;
        if !self.http.is_empty() {
            let http = std::mem::take(&mut self.http);
            buf.put_slice(http);
        } else if self.count > 0 {
            let mut f = frame(true, 1, b"");
            f.truncate(1);
            f.push(127);
            f.extend_from_slice(&self.len.to_be_bytes());
            let header = u64::try_from(f.len()).unwrap();
            let end = header + self.len;
            while buf.remaining() > 0 && self.at < end {
                if self.at < header {
                    buf.put_slice(&[f[usize::try_from(self.at).unwrap()]]);
                    self.at += 1;
                } else {
                    let n = buf.remaining().min(usize::try_from(end - self.at).unwrap());
                    buf.initialize_unfilled_to(n).fill(b'x');
                    buf.advance(n);
                    self.at += u64::try_from(n).unwrap();
                }
            }
            if self.at == end {
                self.at = 0;
                self.count -= 1;
            }
        }
        Poll::Ready(Ok(()))
    }
}

/// Property: a flood of messages above the limit gives one mark each and holds none of their bytes: what `Limit`
/// keeps for tungstenite stays under the size of one read, and it reads the socket in chunks, not byte by byte.
/// Source of truth: the bytes the relay sent, counted by `Flood`, and the size of the reads.
#[test]
fn flood_holds_no_dropped_byte() {
    const COUNT: usize = 40;
    const LEN: u64 = 600_000;
    let max = 525_312;
    let flood = Flood {
        http: HTTP,
        count: COUNT,
        len: LEN,
        at: 0,
        reads: 0,
    };
    let mut limit = Limit::new(flood, max, NONCE_OF_TEST);
    let mut cx = Context::from_waker(Waker::noop());
    let mut out = Vec::new();
    let mut most_kept = 0;
    loop {
        let mut space = [0; 1000];
        let mut buf = ReadBuf::new(&mut space);
        match Pin::new(&mut limit).poll_read(&mut cx, &mut buf) {
            Poll::Ready(Ok(())) if buf.filled().is_empty() => break,
            Poll::Ready(Ok(())) => out.extend_from_slice(buf.filled()),
            other => panic!("{other:?}"),
        }
        let frames = &limit.frames;
        let held = match &frames.message {
            super::Message::Held { bytes, .. } => bytes.capacity(),
            super::Message::Dropped { head } => head.capacity(),
            super::Message::None | super::Message::Marked => 0,
        };
        most_kept = most_kept.max(frames.out.capacity() + held);
    }
    let mut mark = NONCE_OF_TEST.to_vec();
    mark.extend_from_slice(&[b'x'; HEAD]);
    assert_eq!(&out[..HTTP.len()], HTTP);
    assert_eq!(
        messages(out[HTTP.len()..].to_vec(), max),
        vec![Message::binary(mark); COUNT]
    );
    assert!(most_kept <= 2 * super::CHUNK, "{most_kept} B kept");
    let sent = u64::try_from(COUNT).unwrap() * (LEN + 10);
    let chunks = usize::try_from(sent / u64::try_from(super::CHUNK).unwrap()).unwrap();
    assert!(
        limit.io.reads <= chunks + 2 * COUNT + 2,
        "{} reads",
        limit.io.reads
    );
}
