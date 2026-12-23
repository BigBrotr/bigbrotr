//! A WebSocket tap between a client and a relay, on real loopback sockets. It logs every text frame in both
//! directions, in the order it forwards them, and it can play a relay that cuts its pages: it lowers the `limit` of
//! each `REQ` to its cut, as a relay with a maximum page answers (docs/spec/collect.md#req-walk, rule 4). It reads the
//! wire with no code of `net`, so its log is an independent count of the requests and subscriptions that were open at
//! once. The server has a page cut of its own (`Hostile::PageCap`), but that is a hostile mode, and a relay plays one
//! mode at a time. The cut of the tap goes with any mode of the relay (`Hostile::SameSecond` in `walk::against_replay`,
//! `Hostile::Refuse` in `walk::host_ceiling`) and with the hooks of `Play`, so the tests of `net` cut their pages here
//! only.
//!
//! `Tap::play` gives the other answers of real relays that the server does not play (findings on the Hardening issue of
//! lane `measure`): each text frame of the client goes through `Play::up`, which can pass it, answer it in place of the
//! relay, or close the connection; each one of the relay goes through `Play::down`, which can change or drop it.
//! `Tap.reset` ends the open connections with a TCP reset, as a host that drops a connection: the next write of the
//! client on it fails. The upgrade, the control frames and a text split into several frames pass as they are.

// Test code: clippy.toml allows these in #[test] functions only.
#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

use std::collections::HashSet;
use std::net::SocketAddr;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use tokio::io::{AsyncRead, AsyncReadExt, AsyncWriteExt};
use tokio::net::{TcpListener, TcpStream};
use tokio::sync::{Notify, mpsc};

use crate::wire;

/// What the tap does with a text frame of the client.
pub enum Up {
    /// To the relay, as this text.
    Pass(String),
    /// Not to the relay: this text goes back to the client in its place.
    Answer(String),
    /// Not to the relay: these texts go back to the client, each after its wait from now on the tokio clock.
    Later(Vec<(Duration, String)>),
    /// Not to the relay: the tap closes both sides.
    Close,
}

/// What the tap makes of a text frame of the client.
pub type UpHook = Box<dyn Fn(&str) -> Up + Send + Sync>;
/// What the tap makes of a text frame of the relay: `None` drops it.
pub type DownHook = Box<dyn Fn(&str) -> Option<String> + Send + Sync>;

/// The hooks of a tap. `up` sees each text frame of the client, `down` each one of the relay.
pub struct Play {
    pub up: UpHook,
    pub down: DownHook,
}

impl Play {
    /// Every frame as it is.
    pub fn pass() -> Self {
        Self {
            up: Box::new(|text| Up::Pass(text.to_owned())),
            down: Box::new(|text| Some(text.to_owned())),
        }
    }

    /// A relay that states `default_limit` and `max_limit` (NIP-11): a `REQ` with no `limit` gets the first, and the
    /// second lowers every `limit`.
    pub fn stated(default_limit: u64, max_limit: u64) -> Self {
        Self {
            up: Box::new(move |text| {
                let text = match text.strip_suffix("}]") {
                    Some(filter)
                        if text.starts_with(r#"["REQ""#) && !text.contains(r#""limit":"#) =>
                    {
                        format!(r#"{filter},"limit":{default_limit}}}]"#)
                    }
                    _ => text.to_owned(),
                };
                Up::Pass(lower_limit(&text, max_limit))
            }),
            ..Self::pass()
        }
    }
}

/// The time the tap got the history request that `Play::unanswered` keeps from the relay.
pub type Asked = Arc<Mutex<Option<tokio::time::Instant>>>;

impl Play {
    /// A relay that never answers its first history request and sends other frames instead, every `every` for
    /// `span`: a `NOTICE` that refuses nothing, an `OK`, and an `EVENT` (with `event`, an event's JSON) and an `EOSE`
    /// of a subscription that is not ours. No frame answers the request (docs/spec/collect.md#req-walk, rule 8). Every
    /// other frame passes. The time the tap got the request goes to the `Asked`.
    pub fn unanswered(event: &str, every: Duration, span: Duration) -> (Self, Asked) {
        let asked: Asked = Arc::default();
        let at = asked.clone();
        let other = [
            r#"["NOTICE","we keep this socket warm"]"#.to_owned(),
            format!(r#"["OK","{}",true,""]"#, "0".repeat(64)),
            format!(r#"["EVENT","other",{event}]"#),
            r#"["EOSE","other"]"#.to_owned(),
        ];
        let play = Self {
            up: Box::new(move |text| {
                let history = text.starts_with(r#"["REQ""#) && !text.contains(r#""live""#);
                let mut at = at.lock().unwrap();
                if !history || at.is_some() {
                    return Up::Pass(text.to_owned());
                }
                *at = Some(tokio::time::Instant::now());
                let n = usize::try_from(span.as_nanos() / every.as_nanos()).unwrap();
                Up::Later(
                    (1..=n)
                        .map(|i| {
                            let wait = every * u32::try_from(i).unwrap();
                            (wait, other[i % other.len()].clone())
                        })
                        .collect(),
                )
            }),
            ..Self::pass()
        };
        (play, asked)
    }
}

/// The text of a frame that the log keeps: enough for its head and a request, while a NIP-77 message of a million ids
/// in hex is not kept whole.
const KEPT: usize = 1_024;

/// One text frame on the wire.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Frame {
    /// The connection, numbered from 0 in the order they were accepted.
    pub conn: usize,
    /// From the client to the relay.
    pub out: bool,
    /// Its first `KEPT` bytes, cut at a character.
    pub text: String,
    /// Its length in bytes.
    pub len: usize,
}

impl Frame {
    fn of(conn: usize, out: bool, text: &str) -> Self {
        let mut end = text.len().min(KEPT);
        while !text.is_char_boundary(end) {
            end -= 1;
        }
        Self {
            conn,
            out,
            text: text[..end].to_owned(),
            len: text.len(),
        }
    }

    /// The message type and the subscription id: the first two strings of the array.
    pub fn head(&self) -> (&str, &str) {
        let mut parts = self.text.split('"');
        let kind = parts.nth(1).unwrap_or_default();
        let sub = parts.nth(1).unwrap_or_default();
        (kind, sub)
    }
}

pub struct Tap {
    pub addr: SocketAddr,
    log: Arc<Mutex<Vec<Frame>>>,
    /// `notify_waiters` ends each connection of the tap that is open with a reset (RST) to the client, after the
    /// frames that the tap sent it; a connection accepted after the call stays. A hook of `Play` that holds a clone
    /// ends its connection right after the frame that it passes.
    pub reset: Arc<Notify>,
}

impl Tap {
    /// A tap in front of the relay at `relay`; `cut` lowers the `limit` of each `REQ` to at most that value.
    pub async fn spawn(relay: SocketAddr, cut: Option<u64>) -> Self {
        let mut play = Play::pass();
        if let Some(cut) = cut {
            play.up = Box::new(move |text| Up::Pass(lower_limit(text, cut)));
        }
        Self::play(relay, play).await
    }

    /// A tap in front of the relay at `relay` with the hooks of `play`, on a port of its own of the same address.
    pub async fn play(relay: SocketAddr, play: Play) -> Self {
        let play = Arc::new(play);
        let listener = TcpListener::bind((relay.ip(), 0)).await.unwrap();
        let addr = listener.local_addr().unwrap();
        let log = Arc::new(Mutex::new(Vec::new()));
        let shared = log.clone();
        let reset = Arc::new(Notify::new());
        let resets = reset.clone();
        tokio::spawn(async move {
            for conn in 0.. {
                let Ok((tcp, _)) = listener.accept().await else {
                    return;
                };
                let ends = (play.clone(), shared.clone(), resets.clone());
                tokio::spawn(forward(tcp, relay, conn, ends));
            }
        });
        Self { addr, log, reset }
    }

    pub fn log(&self) -> Vec<Frame> {
        self.log.lock().unwrap().clone()
    }

    /// The frames of the history connections: every connection with no subscription `live`.
    pub fn history(&self) -> Vec<Frame> {
        let log = self.log();
        let live: HashSet<usize> = log
            .iter()
            .filter(|f| f.out && f.head() == ("REQ", "live"))
            .map(|f| f.conn)
            .collect();
        log.into_iter()
            .filter(|f| !live.contains(&f.conn))
            .collect()
    }

    /// The most history requests in flight at once (a `REQ` out with no `EOSE` or `CLOSED` back yet), and the most
    /// history subscriptions open at once (a `REQ` out with no `CLOSE` out and no `CLOSED` back yet), over every
    /// history connection of the relay. A `REQ` on an open subscription id replaces it: still one subscription.
    pub fn most_open(&self) -> (usize, usize) {
        let (mut in_flight, mut subs) = (HashSet::new(), HashSet::new());
        let (mut most_in_flight, mut most_subs) = (0, 0);
        for f in self.history() {
            let (kind, sub) = f.head();
            let key = (f.conn, sub.to_owned());
            match (f.out, kind) {
                (true, "REQ") => {
                    // A second `REQ` of one id before the answer to the first: two requests in flight.
                    if !in_flight.insert(key.clone()) {
                        most_in_flight = most_in_flight.max(2);
                    }
                    subs.insert(key);
                }
                (true, "CLOSE") => {
                    subs.remove(&key);
                }
                (false, "EOSE") => {
                    in_flight.remove(&key);
                }
                (false, "CLOSED") => {
                    in_flight.remove(&key);
                    subs.remove(&key);
                }
                _ => {}
            }
            most_in_flight = most_in_flight.max(in_flight.len());
            most_subs = most_subs.max(subs.len());
        }
        (most_in_flight, most_subs)
    }
}

/// Forwards one connection both ways until either side ends, `play` closes it, or `reset` ends it.
async fn forward(
    client: TcpStream,
    relay: SocketAddr,
    conn: usize,
    (play, log, reset): (Arc<Play>, Arc<Mutex<Vec<Frame>>>, Arc<Notify>),
) {
    // No Nagle delay, as the server: a delayed segment waits on a kernel timer of the wall clock, which the paused
    // clock does not see, so a silence limit would fire with the bytes still held.
    client.set_nodelay(true).unwrap();
    // A second handle on the socket, for its linger at a reset: the halves below own the first.
    let client = client.into_std().unwrap();
    let linger = client.try_clone().unwrap();
    let client = TcpStream::from_std(client).unwrap();
    let reset = async move {
        reset.notified().await;
        // With a linger of 0 the last close of the socket, when `forward` returns, is a reset.
        TcpStream::from_std(linger)
            .unwrap()
            .set_zero_linger()
            .unwrap();
    };
    // A relay that is down: the client sees its connection end.
    let Ok(relay) = TcpStream::connect(relay).await else {
        return;
    };
    relay.set_nodelay(true).unwrap();
    let (from_client, mut to_client) = client.into_split();
    let (from_relay, mut to_relay) = relay.into_split();
    let (mut from_client, mut from_relay) = (Frames::of(from_client), Frames::of(from_relay));
    let (answers, mut answered) = mpsc::unbounded_channel::<String>();
    let out_log = log.clone();
    let up_play = play.clone();
    let up = async move {
        let Some(head) = from_client.head().await else {
            return;
        };
        if to_relay.write_all(&head).await.is_err() {
            return;
        }
        while let Some((first, mut bytes)) = from_client.next().await {
            if let Some(text) = text_of(first, &bytes) {
                // The log has the text that the client sent; the relay gets what `up` makes of it.
                out_log.lock().unwrap().push(Frame::of(conn, true, text));
                bytes = match (up_play.up)(text) {
                    Up::Pass(text) => text.into_bytes(),
                    Up::Answer(text) => {
                        let _ = answers.send(text);
                        continue;
                    }
                    Up::Later(texts) => {
                        for (wait, text) in texts {
                            let answers = answers.clone();
                            tokio::spawn(async move {
                                tokio::time::sleep(wait).await;
                                let _ = answers.send(text);
                            });
                        }
                        continue;
                    }
                    Up::Close => return,
                };
            }
            // A key of zeros: a client masks each frame, and this one changes no byte.
            let frame = wire::frame(first, Some([0; 4]), &bytes);
            if to_relay.write_all(&frame).await.is_err() {
                return;
            }
        }
    };
    let down = async move {
        let Some(head) = from_relay.head().await else {
            return;
        };
        if to_client.write_all(&head).await.is_err() {
            return;
        }
        loop {
            let (first, bytes) = tokio::select! {
                Some(text) = answered.recv() => (wire::TEXT, text.into_bytes()),
                frame = from_relay.next() => match frame {
                    Some((first, bytes)) => match text_of(first, &bytes).map(|t| (play.down)(t)) {
                        Some(Some(text)) => (first, text.into_bytes()),
                        Some(None) => continue,
                        None => (first, bytes),
                    },
                    None => return,
                },
            };
            if let Some(text) = text_of(first, &bytes) {
                log.lock().unwrap().push(Frame::of(conn, false, text));
            }
            let frame = wire::frame(first, None, &bytes);
            if to_client.write_all(&frame).await.is_err() {
                return;
            }
        }
    };
    // In this order: a hook of `down` that resets passes its frame first, and the reset follows it in the same turn,
    // before the client can answer it.
    tokio::select! {
        biased;
        () = up => {}
        () = down => {}
        () = reset => {}
    }
}

/// The text of a frame that is a whole text message.
fn text_of(first: u8, payload: &[u8]) -> Option<&str> {
    (first == wire::TEXT)
        .then(|| std::str::from_utf8(payload).ok())
        .flatten()
}

/// The bytes of one side of a connection: the head of its upgrade, then its frames. A read that a `select!` drops loses
/// nothing: what came waits in `held`.
struct Frames<R> {
    from: R,
    held: Vec<u8>,
}

impl<R: AsyncRead + Unpin> Frames<R> {
    fn of(from: R) -> Self {
        Self {
            from,
            held: Vec::new(),
        }
    }

    /// Up to the first empty line, included. `None`: this side ended, here and below.
    async fn head(&mut self) -> Option<Vec<u8>> {
        const END: &[u8] = b"\r\n\r\n";
        loop {
            if let Some(at) = self.held.windows(END.len()).position(|w| w == END) {
                return Some(self.held.drain(..at + END.len()).collect());
            }
            self.more().await?;
        }
    }

    /// The first byte and the payload of the next frame, unmasked.
    async fn next(&mut self) -> Option<(u8, Vec<u8>)> {
        loop {
            if let Some((payload, mask)) = wire::extent(&self.held)
                && payload.end <= self.held.len()
            {
                let mut frame: Vec<u8> = self.held.drain(..payload.end).collect();
                let mut bytes = frame.split_off(payload.start);
                for (b, m) in bytes.iter_mut().zip(mask.iter().cycle()) {
                    *b ^= m;
                }
                return Some((frame[0], bytes));
            }
            self.more().await?;
        }
    }

    async fn more(&mut self) -> Option<()> {
        let read = self.from.read_buf(&mut self.held).await;
        read.is_ok_and(|n| n > 0).then_some(())
    }
}

/// The `REQ` with its `"limit":N` lowered to at most `cut`; any other text as it is. The page cut of the tap, also in
/// a hook of `Play` (see the header for why not `Hostile::PageCap`).
pub fn lower_limit(text: &str, cut: u64) -> String {
    const KEY: &str = r#""limit":"#;
    let Some(at) = text.find(KEY).filter(|_| text.starts_with(r#"["REQ""#)) else {
        return text.to_owned();
    };
    let digits = &text[at + KEY.len()..];
    let end = digits
        .find(|c: char| !c.is_ascii_digit())
        .unwrap_or(digits.len());
    let limit: u64 = digits[..end].parse().unwrap();
    format!("{}{KEY}{}{}", &text[..at], limit.min(cut), &digits[end..])
}
