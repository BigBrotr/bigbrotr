//! Properties of `Limit`, each against an independent source of truth: the messages the test writes, framed here by
//! RFC 6455 (section 5.2); the frame reader of tungstenite, set to the same limit, which fails on any message above
//! it; and tungstenite alone on the same bytes, for the HTTP answer and every stream with no message above the limit.
//!
//! - Through `Limit`, tungstenite reads every text message of at most the limit whole and in order, two marks in the
//!   place of each text message above it (its `Head` and its `Tail`, which count each payload byte once), every ping,
//!   and no binary message.
//! - tungstenite alone decides where the HTTP answer ends: for every line end that httparse takes and every split of
//!   the stream, `Limit` reads its first frame at the byte after the answer, and a non-`101` answer is never read as
//!   frames.
//! - A broken frame order fails the stream only after the frames before it.
//! - On a live socket a text message under the limit and above the reserve waits at each frame header that passes
//!   the reserve, after one `Large` mark with the bytes above the reserve that it does not hold yet; while it waits,
//!   no byte of the socket is read past the read that held the header.

#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

use std::collections::VecDeque;
use std::io::{self, Read, Write};
use std::pin::Pin;
use std::task::{Context, Poll, Waker};

use futures_util::StreamExt;
use proptest::prelude::*;
use tokio::io::{AsyncRead, AsyncWrite, ReadBuf};
use tokio_tungstenite::WebSocketStream;
use tokio_tungstenite::tungstenite::handshake::derive_accept_key;
use tokio_tungstenite::tungstenite::protocol::{Role, WebSocket, WebSocketConfig};
use tokio_tungstenite::tungstenite::{self, Message};

use super::{CHUNK, HEAD, Limit, Mark};

/// The bytes of a stream in the pieces in which the socket gives them; what is written to it is kept.
struct Pieces {
    pieces: VecDeque<Vec<u8>>,
    written: Vec<u8>,
}

impl Pieces {
    fn new(stream: &[u8], cuts: &[usize]) -> Self {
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
        Self {
            pieces,
            written: Vec::new(),
        }
    }
}

impl AsyncRead for Pieces {
    fn poll_read(
        mut self: Pin<&mut Self>,
        _: &mut Context<'_>,
        buf: &mut ReadBuf<'_>,
    ) -> Poll<io::Result<()>> {
        if let Some(mut piece) = self.pieces.pop_front() {
            let n = piece.len().min(buf.remaining());
            buf.put_slice(&piece[..n]);
            if n < piece.len() {
                self.pieces.push_front(piece.split_off(n));
            }
        }
        Poll::Ready(Ok(()))
    }
}

impl AsyncWrite for Pieces {
    fn poll_write(
        mut self: Pin<&mut Self>,
        _: &mut Context<'_>,
        buf: &[u8],
    ) -> Poll<io::Result<usize>> {
        self.written.extend_from_slice(buf);
        Poll::Ready(Ok(buf.len()))
    }

    fn poll_flush(self: Pin<&mut Self>, _: &mut Context<'_>) -> Poll<io::Result<()>> {
        Poll::Ready(Ok(()))
    }

    fn poll_shutdown(self: Pin<&mut Self>, _: &mut Context<'_>) -> Poll<io::Result<()>> {
        Poll::Ready(Ok(()))
    }
}

/// `Limit` after the upgrade, over `frames` cut at `cuts`.
fn after_upgrade(frames: &[u8], cuts: &[usize], max: usize) -> Limit<Pieces> {
    let mut limit = Limit::new(Pieces::new(frames, cuts), max);
    limit.frames.start_frames();
    limit
}

/// What `limit` gives, read to its end, and its error, if any.
fn read_all(limit: &mut Limit<Pieces>) -> (Vec<u8>, Option<io::Error>) {
    let mut cx = Context::from_waker(Waker::noop());
    let mut out = Vec::new();
    loop {
        let mut space = [0; 1000];
        let mut buf = ReadBuf::new(&mut space);
        match Pin::new(&mut *limit).poll_read(&mut cx, &mut buf) {
            Poll::Ready(Ok(())) if buf.filled().is_empty() => return (out, None),
            Poll::Ready(Ok(())) => out.extend_from_slice(buf.filled()),
            Poll::Ready(Err(e)) => return (out, Some(e)),
            Poll::Pending => panic!("the pieces are always ready"),
        }
    }
}

/// The frames that `Limit` gives for `frames`, and the marks, in order.
fn through(frames: &[u8], cuts: &[usize], max: usize) -> (Vec<u8>, Vec<Mark>) {
    let mut limit = after_upgrade(frames, cuts, max);
    let (out, error) = read_all(&mut limit);
    assert!(error.is_none(), "{error:?}");
    let marks = std::iter::from_fn(|| limit.mark()).collect();
    (out, marks)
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

fn config(max: usize) -> WebSocketConfig {
    WebSocketConfig::default()
        .max_message_size(Some(max))
        .max_frame_size(Some(max))
}

fn messages(frames: Vec<u8>, max: usize) -> Vec<Message> {
    let mut ws = WebSocket::from_raw_socket(
        Pipe(io::Cursor::new(frames)),
        Role::Client,
        Some(config(max)),
    );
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

/// The two marks of a dropped text message, as tungstenite reads them.
fn two_marks() -> [Message; 2] {
    [Message::binary(Vec::new()), Message::binary(Vec::new())]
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

impl Sent {
    /// The marks of this message under `max`: none for a message that passes or a binary one. The `Head` counts the
    /// bytes held when the message passed the limit, or its first `HEAD` bytes when they are more.
    fn marks(&self, max: usize) -> Vec<Mark> {
        let len = self.payload.len();
        if !self.text || len <= max {
            return Vec::new();
        }
        let mut held = 0;
        for (from, to) in [0]
            .iter()
            .chain(&self.cuts)
            .zip(self.cuts.iter().chain([&len]))
        {
            if to - from + held > max {
                break;
            }
            held += to - from;
        }
        let head_bytes = held.max(len.min(HEAD));
        vec![
            Mark::Head {
                head: self.payload[..len.min(HEAD)].to_vec(),
                bytes: u64::try_from(head_bytes).unwrap(),
            },
            Mark::Tail {
                bytes: u64::try_from(len - head_bytes).unwrap(),
            },
        ]
    }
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
    let mut stream = Vec::new();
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
    fn keeps_each_text_message_or_marks_it(
        sent in proptest::collection::vec(sent(), 0..12),
        cuts in proptest::collection::vec(0..10_000_usize, 0..40),
        // Below `HEAD` too: a dropped message shorter than `HEAD` gets its `Head` at its end.
        max in 1..600_usize,
    ) {
        let stream = wire(&sent);
        let mut cuts = cuts;
        cuts.sort_unstable();
        let (out, marks) = through(&stream, &cuts, max);
        let got = messages(out, max);
        let pings = got.iter().filter(|m| matches!(m, Message::Ping(_))).count();
        let data: Vec<Message> = got.into_iter().filter(|m| !matches!(m, Message::Ping(_))).collect();
        let want: Vec<Message> = sent
            .iter()
            .filter(|s| s.text)
            .flat_map(|s| {
                if s.payload.len() > max {
                    two_marks().to_vec()
                } else {
                    vec![Message::text(String::from_utf8(s.payload.clone()).unwrap())]
                }
            })
            .collect();
        prop_assert_eq!(data, want);
        let want_marks: Vec<Mark> = sent.iter().flat_map(|s| s.marks(max)).collect();
        prop_assert_eq!(marks, want_marks);
        let want_pings: usize = sent.iter().filter(|s| s.ping).map(|s| s.cuts.len()).sum();
        prop_assert_eq!(pings, want_pings);
    }
}

/// Fragments whose sum is exactly the limit pass as one message; one byte more drops it.
#[test]
fn fragments_that_sum_to_the_limit() {
    let max = 1_000;
    for (first, want_whole) in [(max - 1, true), (max, false)] {
        let payload = vec![b'x'; first + 1];
        let mut stream = frame(false, 1, &payload[..first]);
        stream.extend(frame(true, 0, &payload[first..]));
        let (out, marks) = through(&stream, &[], max);
        if want_whole {
            assert_eq!(
                messages(out, max),
                [Message::text(String::from_utf8(payload).unwrap())]
            );
            assert!(marks.is_empty());
        } else {
            assert_eq!(messages(out, max), two_marks());
            let held = u64::try_from(first).unwrap();
            assert_eq!(
                marks,
                [
                    Mark::Head {
                        head: payload[..HEAD].to_vec(),
                        bytes: held
                    },
                    Mark::Tail { bytes: 1 }
                ]
            );
        }
    }
}

/// The pool wait at the frame header (docs/spec/flow.md#permits, item 5), with a reserve of 1,000 bytes: a message
/// under the reserve, one of 50,000 bytes (it waits for 49,000), one in three fragments of 600 (it waits at the second
/// for 200 and at the third for 600), one above the limit (dropped, it asks nothing), one at the reserve exactly. At
/// each wait the next read returns `Pending` and reads nothing; the bytes read from the socket end at most one chunk
/// after the header that waits. tungstenite reads every message whole after its grant.
#[test]
fn waits_for_the_pool_at_the_header() {
    let (reserve, max) = (1_000, 100_000);
    let texts: Vec<Vec<u8>> = [500, 50_000, 1_800, 200_000, 1_000]
        .iter()
        .zip(b'a'..)
        .map(|(&n, c)| vec![c; n])
        .collect();
    let mut stream = Vec::new();
    // The byte after each header that passes the reserve.
    let mut headers = Vec::new();
    for (i, text) in texts.iter().enumerate() {
        if i == 2 {
            for (j, part) in text.chunks(600).enumerate() {
                let f = frame(j == 2, if j == 0 { 1 } else { 0 }, part);
                if j > 0 {
                    headers.push(stream.len() + f.len() - part.len());
                }
                stream.extend(f);
            }
            continue;
        }
        let f = frame(true, 1, text);
        if i == 1 {
            headers.push(stream.len() + f.len() - text.len());
        }
        stream.extend(f);
    }
    let mut limit = Limit::new(Pieces::new(&stream, &[]), max);
    limit.frames.reserve = Some(reserve);
    limit.frames.start_frames();
    let unread = |l: &Limit<Pieces>| l.get_ref().pieces.iter().map(Vec::len).sum::<usize>();
    let mut cx = Context::from_waker(Waker::noop());
    let (mut out, mut waits) = (Vec::new(), Vec::new());
    loop {
        let mut space = [0; 1000];
        let mut buf = ReadBuf::new(&mut space);
        match Pin::new(&mut limit).poll_read(&mut cx, &mut buf) {
            Poll::Ready(Ok(())) if buf.filled().is_empty() => break,
            Poll::Ready(Ok(())) => out.extend_from_slice(buf.filled()),
            Poll::Ready(Err(e)) => panic!("{e}"),
            Poll::Pending => {
                let read = stream.len() - unread(&limit);
                let header = headers[waits.len()];
                assert!(
                    read >= header && read - header < CHUNK,
                    "{read} read, header at {header}"
                );
                let mut buf = ReadBuf::new(&mut space);
                assert!(
                    Pin::new(&mut limit)
                        .poll_read(&mut cx, &mut buf)
                        .is_pending()
                );
                assert_eq!(stream.len() - unread(&limit), read);
                waits.push(limit.frames.wants.unwrap());
                limit.grant();
            }
        }
    }
    assert_eq!(waits, [49_000, 200, 600]);
    let marks: Vec<Mark> = std::iter::from_fn(|| limit.mark()).collect();
    let large: Vec<u64> = marks
        .iter()
        .filter_map(|m| match m {
            Mark::Large { bytes } => Some(*bytes),
            _ => None,
        })
        .collect();
    assert_eq!(large, waits);
    assert!(matches!(marks[3..], [Mark::Head { .. }, Mark::Tail { .. }]));
    let got = messages(out, max);
    let text = |i: usize| Message::text(String::from_utf8(texts[i].clone()).unwrap());
    let mark = || Message::binary(Vec::new());
    assert_eq!(
        got,
        [
            text(0),
            mark(),
            text(1),
            mark(),
            mark(),
            text(2),
            mark(),
            mark(),
            text(4)
        ]
    );
}

/// A continuation with no message before it breaks RFC 6455 (section 5.4): the stream fails as a socket error, after
/// the text frame that came before it in the same read.
#[test]
fn broken_order_fails_after_the_frames_before_it() {
    let text = br#"["EVENT","live",{}]"#;
    let mut stream = frame(true, 1, text);
    stream.extend(frame(true, 0, b"x"));
    let mut limit = after_upgrade(&stream, &[], 100);
    let (out, error) = read_all(&mut limit);
    assert_eq!(error.unwrap().kind(), io::ErrorKind::InvalidData);
    assert_eq!(out, frame(true, 1, text));
    // A new message inside one breaks it too.
    let mut stream = frame(false, 1, b"a");
    stream.extend(frame(true, 1, b"b"));
    let (out, error) = read_all(&mut after_upgrade(&stream, &[], 100));
    assert_eq!(error.unwrap().kind(), io::ErrorKind::InvalidData);
    assert!(out.is_empty());
}

/// A frame header cut anywhere, also inside its 64-bit length: the message above the limit is still two marks.
#[test]
fn header_cut_anywhere() {
    let payload = vec![b'x'; 70_000];
    let stream = frame(true, 1, &payload);
    for cut in 0..10 {
        let (out, marks) = through(&stream, &[cut, cut + 1], 1_000);
        assert_eq!(messages(out, 1_000), two_marks());
        assert_eq!(
            marks,
            [
                Mark::Head {
                    head: payload[..HEAD].to_vec(),
                    bytes: 128
                },
                Mark::Tail {
                    bytes: 70_000 - 128
                }
            ]
        );
    }
}

/// A binary message of the relay never reaches tungstenite, whatever its size or fragments; a text after it does.
/// So no relay byte becomes a mark.
#[test]
fn binary_messages_are_dropped() {
    let mut stream = frame(true, 2, b"");
    stream.extend(frame(true, 2, b"\x82\x00"));
    stream.extend(frame(false, 2, b"one"));
    stream.extend(frame(true, 9, b"ping"));
    stream.extend(frame(true, 0, b"two"));
    stream.extend(frame(true, 2, &[0; 5_000]));
    stream.extend(frame(true, 1, b"after"));
    let (out, marks) = through(&stream, &[], 1_000);
    assert_eq!(
        messages(out, 1_000),
        [Message::Ping("ping".into()), Message::text("after")]
    );
    assert!(marks.is_empty());
}

/// A relay that sends `count` text messages of `len` bytes each, one frame each, made as they are read: the test
/// holds none of them either.
struct Flood {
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
        if self.count > 0 {
            let mut f = vec![0x81, 127];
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

/// Property: a flood of single-frame messages above the limit gives two marks each, which count every payload byte,
/// and holds none of their bytes: what `Limit` keeps stays under the size of one read, and it reads the socket in
/// chunks, not byte by byte. Source of truth: the bytes the relay sent, counted by `Flood`, and the size of the reads.
#[test]
fn flood_holds_no_dropped_byte() {
    const COUNT: usize = 40;
    const LEN: u64 = 600_000;
    let max = 525_312;
    let flood = Flood {
        count: COUNT,
        len: LEN,
        at: 0,
        reads: 0,
    };
    let mut limit = Limit::new(flood, max);
    limit.frames.start_frames();
    let mut cx = Context::from_waker(Waker::noop());
    let mut out = Vec::new();
    let mut marks = Vec::new();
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
            super::Message::Held { bytes } => bytes.capacity(),
            super::Message::Dropped { head, .. } => head.capacity(),
            super::Message::None | super::Message::Marked { .. } | super::Message::Binary => 0,
        };
        most_kept = most_kept.max(frames.out.capacity() + held + frames.marks.len() * HEAD);
        marks.extend(std::iter::from_fn(|| limit.mark()));
    }
    assert_eq!(messages(out, max).len(), 2 * COUNT);
    let one = [
        Mark::Head {
            head: vec![b'x'; HEAD],
            bytes: 128,
        },
        Mark::Tail { bytes: LEN - 128 },
    ];
    assert_eq!(
        marks,
        one.iter()
            .cycle()
            .take(2 * COUNT)
            .cloned()
            .collect::<Vec<_>>()
    );
    assert_eq!(limit.unmarked(), 0);
    assert!(most_kept <= 2 * super::CHUNK, "{most_kept} B kept");
    let sent = u64::try_from(COUNT).unwrap() * (LEN + 10);
    let chunks = usize::try_from(sent / u64::try_from(super::CHUNK).unwrap()).unwrap();
    assert!(
        limit.io.reads <= chunks + 2 * COUNT + 2,
        "{} reads",
        limit.io.reads
    );
}

/// A header whose length the payload never fills: the bytes read after its `Head` mark are `unmarked`, for the
/// session that runs when the socket ends.
#[test]
fn unfilled_length_is_unmarked() {
    let mut stream = vec![0x81, 127];
    stream.extend_from_slice(&(1_u64 << 62).to_be_bytes());
    stream.extend(vec![b'x'; 200]);
    let mut limit = after_upgrade(&stream, &[], 1_000);
    let (out, _) = read_all(&mut limit);
    assert_eq!(messages(out, 1_000), [Message::binary(Vec::new())]);
    assert_eq!(limit.unmarked(), 128 + 72);
    assert_eq!(
        limit.mark(),
        Some(Mark::Head {
            head: vec![b'x'; HEAD],
            bytes: 128
        })
    );
    assert_eq!(limit.unmarked(), 72);
    // Fewer bytes than `HEAD`: no mark yet, every byte unmarked.
    let mut limit = after_upgrade(&stream[..10 + 10], &[], 1_000);
    let (out, _) = read_all(&mut limit);
    assert!(out.is_empty());
    assert_eq!((limit.mark(), limit.unmarked()), (None, 10));
}

// The HTTP answer: tungstenite alone decides where it ends.

/// The frames after the answer in the tests of the answer: an event, a message above `MAX`, a ping, an event.
const MAX: usize = 300;

/// The answer to the upgrade request in `request`, with the line end `eol` and the end of the head `end`.
fn answer(request: &[u8], status: &str, eol: &str, end: &str, headers: usize) -> Vec<u8> {
    let request = String::from_utf8_lossy(request);
    let key = request
        .lines()
        .find_map(|l| l.strip_prefix("Sec-WebSocket-Key: "))
        .unwrap();
    let mut a = format!("HTTP/1.1 {status}{eol}Upgrade: websocket{eol}Connection: Upgrade{eol}");
    a.push_str(&format!(
        "Sec-WebSocket-Accept: {}",
        derive_accept_key(key.trim().as_bytes())
    ));
    for i in 0..headers {
        a.push_str(&format!("{eol}X-Filler-{i}: {i}"));
    }
    a.push_str(eol);
    a.push_str(end);
    a.into_bytes()
}

/// A relay that answers the upgrade request when it has read it: `respond` makes the bytes of the answer and after
/// it from the request, and they arrive cut at `cuts`.
struct Relay<F> {
    respond: Option<F>,
    cuts: Vec<usize>,
    stream: Pieces,
}

impl<F: FnOnce(&[u8]) -> Vec<u8> + Unpin> AsyncRead for Relay<F> {
    fn poll_read(
        mut self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        buf: &mut ReadBuf<'_>,
    ) -> Poll<io::Result<()>> {
        let this = &mut *self;
        if let Some(respond) = this.respond.take() {
            let bytes = respond(&this.stream.written);
            let written = std::mem::take(&mut this.stream.written);
            this.stream = Pieces::new(&bytes, &this.cuts);
            this.stream.written = written;
        }
        Pin::new(&mut this.stream).poll_read(cx, buf)
    }
}

impl<F: Unpin> AsyncWrite for Relay<F> {
    fn poll_write(
        mut self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        buf: &[u8],
    ) -> Poll<io::Result<usize>> {
        Pin::new(&mut self.stream).poll_write(cx, buf)
    }

    fn poll_flush(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<io::Result<()>> {
        Pin::new(&mut self.stream).poll_flush(cx)
    }

    fn poll_shutdown(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<io::Result<()>> {
        Pin::new(&mut self.stream).poll_shutdown(cx)
    }
}

fn relay<F: FnOnce(&[u8]) -> Vec<u8> + Unpin>(respond: F, cuts: &[usize]) -> Relay<F> {
    Relay {
        respond: Some(respond),
        cuts: cuts.to_vec(),
        stream: Pieces::new(&[], &[]),
    }
}

/// The messages of `ws` to its end, and whether it ended in an error.
async fn read_ws<S: AsyncRead + AsyncWrite + Unpin>(
    ws: &mut WebSocketStream<S>,
) -> (Vec<Message>, bool) {
    let mut got = Vec::new();
    loop {
        match ws.next().await {
            Some(Ok(m)) => got.push(m),
            Some(Err(tungstenite::Error::Protocol(
                tungstenite::error::ProtocolError::ResetWithoutClosingHandshake,
            )))
            | None => return (got, false),
            Some(Err(_)) => return (got, true),
        }
    }
}

const URL: &str = "ws://relay.test/";
/// The key line of an upgrade request: the length of an answer does not depend on the key.
const KEY_LINE: &[u8] = b"Sec-WebSocket-Key: dGhlIHNhbXBsZSBub25jZQ==\r\n";

/// The upgrade through `Limit` and tungstenite alone, on the same bytes: what each reads, `Limit`'s marks, and the
/// status of an answer other than `101`.
#[derive(Debug, PartialEq)]
enum Read2 {
    Open {
        messages: Vec<Message>,
        failed: bool,
    },
    Status(u16),
}

async fn both<F>(respond: F, cuts: &[usize]) -> (Read2, Read2, Vec<Mark>)
where
    F: Fn(&[u8]) -> Vec<u8> + Clone + Unpin,
{
    let limited =
        match super::client(URL, relay(respond.clone(), cuts), MAX, None, config(MAX)).await {
            Ok((mut ws, _)) => {
                let (messages, failed) = read_ws(&mut ws).await;
                let marks = std::iter::from_fn(|| ws.get_mut().mark()).collect();
                (Read2::Open { messages, failed }, marks)
            }
            Err(tungstenite::Error::Http(a)) => (Read2::Status(a.status().as_u16()), Vec::new()),
            Err(e) => panic!("through Limit: {e}"),
        };
    let alone = match tokio_tungstenite::client_async_with_config(
        URL,
        relay(respond, cuts),
        Some(config(MAX)),
    )
    .await
    {
        Ok((mut ws, _)) => {
            let (messages, failed) = read_ws(&mut ws).await;
            Read2::Open { messages, failed }
        }
        Err(tungstenite::Error::Http(a)) => Read2::Status(a.status().as_u16()),
        Err(e) => panic!("tungstenite alone: {e}"),
    };
    (limited.0, alone, limited.1)
}

/// Every line end that httparse takes (bare `\n`, `\r\n`, and the two mixed at the end of the head), and the stream
/// cut at every byte: through `Limit` tungstenite reads the answer and the frames after it as it does alone, but for
/// the message above the limit, which is two marks.
#[tokio::test]
async fn answer_ends_where_tungstenite_says() {
    let huge = vec![b'x'; MAX + 1];
    let mut frames = frame(true, 1, br#"["EVENT","live",{}]"#);
    frames.extend(frame(true, 1, &huge));
    frames.extend(frame(true, 9, b"p"));
    frames.extend(frame(true, 1, b"[\"EOSE\",\"live\"]"));
    for (eol, end) in [
        ("\r\n", "\r\n"),
        ("\n", "\n"),
        ("\r\n", "\n"),
        ("\n", "\r\n"),
    ] {
        let frames = frames.clone();
        let respond = move |req: &[u8]| {
            let mut bytes = answer(req, "101 Switching Protocols", eol, end, 0);
            bytes.extend_from_slice(&frames);
            bytes
        };
        let len = respond(KEY_LINE).len();
        let marks = [
            Mark::Head {
                head: huge[..HEAD].to_vec(),
                bytes: 128,
            },
            Mark::Tail {
                bytes: u64::try_from(MAX + 1 - HEAD).unwrap(),
            },
        ];
        for cut in 0..=len {
            let (limited, alone, got_marks) = both(respond.clone(), &[cut]).await;
            let Read2::Open { messages, failed } = alone else {
                panic!("{eol:?} {end:?}: {alone:?}");
            };
            // tungstenite alone fails at the message above the limit.
            assert!(failed);
            let mut want = messages.clone();
            want.extend(two_marks());
            want.push(Message::Ping("p".into()));
            want.push(Message::text("[\"EOSE\",\"live\"]"));
            assert_eq!(
                limited,
                Read2::Open {
                    messages: want,
                    failed: false
                },
                "{eol:?} {end:?} cut at {cut}"
            );
            assert_eq!(got_marks, marks);
        }
    }
}

/// The case of the review of #1245: a bare-`\n` answer, then a ping whose payload holds `\r\n\r\n` and the header of
/// a frame above the limit, then that frame's bytes. A parser that ended the answer at `\r\n\r\n` would read frames
/// inside the ping and put its mark in the pong. Through `Limit` tungstenite reads the ping as sent, its payload
/// unchanged, and then fails on the bytes after it as it does alone; no mark is made.
#[tokio::test]
async fn ping_that_looks_like_the_end_of_the_answer() {
    let m = MAX + 1;
    let mut payload = b"\r\n\r\n\x81\x7e".to_vec();
    payload.extend_from_slice(&u16::try_from(m).unwrap().to_be_bytes());
    payload.resize(125, b'x');
    let mut after = frame(true, 9, &payload);
    after.extend(vec![b'x'; m]);
    let respond = move |req: &[u8]| {
        let mut bytes = answer(req, "101 Switching Protocols", "\n", "\n", 0);
        bytes.extend_from_slice(&after);
        bytes
    };
    for cut in 0..=respond(KEY_LINE).len() {
        let (limited, alone, marks) = both(respond.clone(), &[cut]).await;
        assert_eq!(limited, alone, "cut at {cut}");
        let Read2::Open { messages, failed } = limited else {
            panic!("{limited:?}");
        };
        assert_eq!(messages, [Message::Ping(payload.clone().into())]);
        assert!(failed);
        assert!(marks.is_empty());
    }
}

/// An answer other than `101` with a body whose first bytes look like frames (a continuation, a masked frame, a
/// text frame above the limit): tungstenite reads its status and headers, and `Limit` never reads the body as frames.
#[tokio::test]
async fn refused_upgrade_body_is_no_frame() {
    for body in [
        vec![0x00, 0x80, 0x01],
        vec![0x80, 0x01, b'x'],
        vec![0x81, 127, 0xff, 0, 0, 0, 0, 0, 0, 0],
    ] {
        let respond = move |req: &[u8]| {
            let mut bytes = answer(req, "403 Forbidden", "\r\n", "\r\n", 0);
            bytes.extend_from_slice(&body);
            bytes
        };
        for cut in 0..=respond(KEY_LINE).len() {
            let (limited, alone, _) = both(respond.clone(), &[cut]).await;
            assert_eq!(limited, Read2::Status(403), "cut at {cut}");
            assert_eq!(alone, Read2::Status(403));
        }
    }
}

/// The most headers tungstenite takes (124 in httparse's buffer, 4 of them ours), and 100 empty lines before the
/// status line, which httparse skips: `Limit` cuts one read of the answer, at its end, so the many lines cost
/// tungstenite no more reads, and its packet check (more than 64 reads of less than 128 B on average fail) passes as
/// alone.
#[tokio::test]
async fn answer_with_many_lines() {
    for (empty_lines, headers) in [(0, 120), (100, 0)] {
        let respond = move |req: &[u8]| {
            let mut bytes = "\r\n\n".repeat(empty_lines / 2).into_bytes();
            bytes.extend(answer(
                req,
                "101 Switching Protocols",
                "\r\n",
                "\r\n",
                headers,
            ));
            bytes.extend(frame(true, 1, b"[]"));
            bytes
        };
        let (limited, alone, _) = both(respond, &[]).await;
        assert_eq!(limited, alone);
        assert_eq!(
            limited,
            Read2::Open {
                messages: vec![Message::text("[]")],
                failed: false
            }
        );
    }
}

/// The upgrade answer, a text frame and a lone continuation, all in one read: tungstenite reads the `101` and the
/// text, then the stream fails, as tungstenite alone fails at the continuation.
#[tokio::test]
async fn broken_order_after_the_answer_in_one_read() {
    let respond = |req: &[u8]| {
        let mut bytes = answer(req, "101 Switching Protocols", "\r\n", "\r\n", 0);
        bytes.extend(frame(true, 1, br#"["EVENT","live",{}]"#));
        bytes.extend(frame(true, 0, b"x"));
        bytes
    };
    let (limited, alone, _) = both(respond, &[]).await;
    assert_eq!(limited, alone);
    assert_eq!(
        limited,
        Read2::Open {
            messages: vec![Message::text(r#"["EVENT","live",{}]"#)],
            failed: true
        }
    );
}
