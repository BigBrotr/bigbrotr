//! A WebSocket tap between an actor and a replay relay, on real loopback sockets. It logs every text frame in both
//! directions, in the order it forwards them, and it can play a relay that cuts its pages: it lowers the `limit` of
//! each `REQ` to its cut, as a relay with a maximum page answers (docs/spec/collect.md#req-walk, rule 4). The tap
//! reads the wire with no code of the actor, so its log is an independent count of the requests and subscriptions
//! that were open at once. The replay server has a page cut of its own (`Hostile::PageCap`), but that is a hostile
//! mode, and a replay relay plays one mode at a time. The cut of the tap goes with any mode of the relay
//! (`Hostile::SameSecond` in `walk::against_replay`, `Hostile::Refuse` in `walk::host_ceiling`) and with the hooks of
//! `Play`, so the tests of `net` cut their pages here only.
//!
//! `Tap::play` gives the other answers of real relays that the replay server does not play (findings on the
//! Hardening issue of lane `measure`): each frame of the actor goes through `Play::up`, which can pass it, answer it
//! in place of the relay, or close the connection; each frame of the relay goes through `Play::down`, which can change
//! or drop it. `Tap.reset` ends the open connections with a TCP reset, as a host that drops a connection: the next
//! write of the actor on it fails.

// Test code: clippy.toml allows these in #[test] functions only.
#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

use std::collections::HashSet;
use std::net::SocketAddr;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use futures_util::{SinkExt, StreamExt};
use tokio::net::{TcpListener, TcpStream};
use tokio::sync::{Notify, mpsc};
use tokio_tungstenite::tungstenite::Message;

/// What the tap does with a text frame of the actor.
pub(crate) enum Up {
    /// To the relay, as this text.
    Pass(String),
    /// Not to the relay: this text goes back to the actor in its place.
    Answer(String),
    /// Not to the relay: these texts go back to the actor, each after its wait from now on the tokio clock.
    Later(Vec<(Duration, String)>),
    /// Not to the relay: the tap closes both sides.
    Close,
}

/// What the tap makes of a text frame of the actor.
pub(crate) type UpHook = Box<dyn Fn(&str) -> Up + Send + Sync>;
/// What the tap makes of a text frame of the relay: `None` drops it.
pub(crate) type DownHook = Box<dyn Fn(&str) -> Option<String> + Send + Sync>;

/// The hooks of a tap. `up` sees each text frame of the actor, `down` each one of the relay.
pub(crate) struct Play {
    pub(crate) up: UpHook,
    pub(crate) down: DownHook,
}

impl Play {
    /// Every frame as it is.
    pub(crate) fn pass() -> Self {
        Self {
            up: Box::new(|text| Up::Pass(text.to_owned())),
            down: Box::new(|text| Some(text.to_owned())),
        }
    }

    /// A relay that states `default_limit` and `max_limit` (NIP-11): a `REQ` with no `limit` gets the first, and the
    /// second lowers every `limit`.
    pub(crate) fn stated(default_limit: u64, max_limit: u64) -> Self {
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
pub(crate) type Asked = Arc<Mutex<Option<tokio::time::Instant>>>;

impl Play {
    /// A relay that never answers its first history request and sends other frames instead, every `every` for
    /// `span`: a `NOTICE` that refuses nothing, an `OK`, and an `EVENT` (with `event`, an event's JSON) and an `EOSE`
    /// of a subscription that is not ours. No frame answers the request (docs/spec/collect.md#req-walk, rule 8). Every
    /// other frame passes. The time the tap got the request goes to the `Asked`.
    pub(crate) fn unanswered(event: &str, every: Duration, span: Duration) -> (Self, Asked) {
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
pub(crate) struct Frame {
    /// The connection, numbered from 0 in the order they were accepted.
    pub(crate) conn: usize,
    /// From the actor to the relay.
    pub(crate) out: bool,
    /// Its first `KEPT` bytes, cut at a character.
    pub(crate) text: String,
    /// Its length in bytes.
    pub(crate) len: usize,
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
    pub(crate) fn head(&self) -> (&str, &str) {
        let mut parts = self.text.split('"');
        let kind = parts.nth(1).unwrap_or_default();
        let sub = parts.nth(1).unwrap_or_default();
        (kind, sub)
    }
}

pub(crate) struct Tap {
    pub(crate) addr: SocketAddr,
    log: Arc<Mutex<Vec<Frame>>>,
    /// `notify_waiters` ends each connection of the tap that is open with a reset (RST) to the actor, after the
    /// frames that the tap sent it; a connection accepted after the call stays. A hook of `Play` that holds a clone
    /// ends its connection right after the frame that it passes.
    pub(crate) reset: Arc<Notify>,
}

impl Tap {
    /// A tap in front of the relay at `relay`; `cut` lowers the `limit` of each `REQ` to at most that value.
    pub(crate) async fn spawn(relay: SocketAddr, cut: Option<u64>) -> Self {
        let mut play = Play::pass();
        if let Some(cut) = cut {
            play.up = Box::new(move |text| Up::Pass(lower_limit(text, cut)));
        }
        Self::play(relay, play).await
    }

    /// A tap in front of the relay at `relay` with the hooks of `play`.
    pub(crate) async fn play(relay: SocketAddr, play: Play) -> Self {
        let play = Arc::new(play);
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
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

    pub(crate) fn log(&self) -> Vec<Frame> {
        self.log.lock().unwrap().clone()
    }

    /// The frames of the history connections: every connection with no subscription `live`.
    pub(crate) fn history(&self) -> Vec<Frame> {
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
    pub(crate) fn most_open(&self) -> (usize, usize) {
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
    tcp: TcpStream,
    relay: SocketAddr,
    conn: usize,
    (play, log, reset): (Arc<Play>, Arc<Mutex<Vec<Frame>>>, Arc<Notify>),
) {
    // No Nagle delay, as the replay relay: a delayed segment waits on a kernel timer of the wall clock, which the
    // paused clock does not see, so a silence limit would fire with the bytes still held.
    tcp.set_nodelay(true).unwrap();
    // A second handle on the socket, for its linger at a reset: the WebSocket below owns the first.
    let tcp = tcp.into_std().unwrap();
    let linger = tcp.try_clone().unwrap();
    let tcp = TcpStream::from_std(tcp).unwrap();
    let reset = async move {
        reset.notified().await;
        // With a linger of 0 the last close of the socket, when `forward` returns, is a reset.
        TcpStream::from_std(linger)
            .unwrap()
            .set_zero_linger()
            .unwrap();
    };
    let Ok(actor) = tokio_tungstenite::accept_async(tcp).await else {
        return;
    };
    let upstream = TcpStream::connect(relay).await.unwrap();
    upstream.set_nodelay(true).unwrap();
    let (relay_ws, _) = tokio_tungstenite::client_async(format!("ws://{relay}/"), upstream)
        .await
        .unwrap();
    let (mut to_actor, mut from_actor) = actor.split();
    let (mut to_relay, mut from_relay) = relay_ws.split();
    let (answers, mut answered) = mpsc::unbounded_channel::<String>();
    let out_log = log.clone();
    let up_play = play.clone();
    let up = async move {
        while let Some(Ok(msg)) = from_actor.next().await {
            let msg = match msg {
                Message::Text(text) => {
                    // The log has the text that the actor sent; the relay gets what `up` makes of it.
                    out_log.lock().unwrap().push(Frame::of(conn, true, &text));
                    match (up_play.up)(&text) {
                        Up::Pass(text) => Message::text(text),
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
                        Up::Close => break,
                    }
                }
                other => other,
            };
            if to_relay.send(msg).await.is_err() {
                break;
            }
        }
        let _ = to_relay.close().await;
    };
    let down = async move {
        loop {
            let msg = tokio::select! {
                Some(text) = answered.recv() => Message::text(text),
                msg = from_relay.next() => match msg {
                    Some(Ok(Message::Text(text))) => match (play.down)(&text) {
                        Some(text) => Message::text(text),
                        None => continue,
                    },
                    Some(Ok(other)) => other,
                    _ => break,
                },
            };
            if let Message::Text(text) = &msg {
                log.lock().unwrap().push(Frame::of(conn, false, text));
            }
            if to_actor.send(msg).await.is_err() {
                break;
            }
        }
        let _ = to_actor.close().await;
    };
    // In this order: a hook of `down` that resets passes its frame first, and the reset follows it in the same turn,
    // before the actor can answer it.
    tokio::select! {
        biased;
        () = up => {}
        () = down => {}
        () = reset => {}
    }
}

/// The `REQ` with its `"limit":N` lowered to at most `cut`; any other text as it is. The page cut of the tap, also in
/// a hook of `Play` (see the header for why not `Hostile::PageCap`).
pub(crate) fn lower_limit(text: &str, cut: u64) -> String {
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
