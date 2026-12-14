//! A WebSocket tap between an actor and a replay relay, on real loopback sockets. It logs every text frame in both
//! directions, in the order it forwards them, and it can play a relay that cuts its pages: it lowers the `limit` of
//! each `REQ` to its cut, as a relay with a maximum page answers (docs/spec/collect.md#req-walk, rule 4). The replay
//! server has neither (a finding on its lane's Hardening issue), and the tap reads the wire with no code of the
//! actor, so its log is an independent count of the requests and subscriptions that were open at once.

// Test code: clippy.toml allows these in #[test] functions only.
#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

use std::collections::HashSet;
use std::net::SocketAddr;
use std::sync::{Arc, Mutex};

use futures_util::{SinkExt, StreamExt};
use tokio::net::{TcpListener, TcpStream};
use tokio_tungstenite::tungstenite::Message;

/// One text frame on the wire.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct Frame {
    /// The connection, numbered from 0 in the order they were accepted.
    pub(crate) conn: usize,
    /// From the actor to the relay.
    pub(crate) out: bool,
    pub(crate) text: String,
}

impl Frame {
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
}

impl Tap {
    /// A tap in front of the relay at `relay`; `cut` lowers the `limit` of each `REQ` to at most that value.
    pub(crate) async fn spawn(relay: SocketAddr, cut: Option<u64>) -> Self {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let log = Arc::new(Mutex::new(Vec::new()));
        let shared = log.clone();
        tokio::spawn(async move {
            for conn in 0.. {
                let Ok((tcp, _)) = listener.accept().await else {
                    return;
                };
                tokio::spawn(forward(tcp, relay, conn, cut, shared.clone()));
            }
        });
        Self { addr, log }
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

/// Forwards one connection both ways until either side ends.
async fn forward(
    tcp: TcpStream,
    relay: SocketAddr,
    conn: usize,
    cut: Option<u64>,
    log: Arc<Mutex<Vec<Frame>>>,
) {
    // No Nagle delay, as the replay relay: a delayed segment waits on a kernel timer of the wall clock, which the
    // paused clock does not see, so a silence limit would fire with the bytes still held.
    tcp.set_nodelay(true).unwrap();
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
    let out_log = log.clone();
    let up = async move {
        while let Some(Ok(msg)) = from_actor.next().await {
            let msg = match msg {
                Message::Text(text) => {
                    // The log has the text that the actor sent; the relay gets it with the cut.
                    out_log.lock().unwrap().push(Frame {
                        conn,
                        out: true,
                        text: text.to_string(),
                    });
                    Message::text(
                        cut.map_or_else(|| text.to_string(), |cut| lower_limit(&text, cut)),
                    )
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
        while let Some(Ok(msg)) = from_relay.next().await {
            if let Message::Text(text) = &msg {
                log.lock().unwrap().push(Frame {
                    conn,
                    out: false,
                    text: text.to_string(),
                });
            }
            if to_actor.send(msg).await.is_err() {
                break;
            }
        }
        let _ = to_actor.close().await;
    };
    tokio::select! {
        () = up => {}
        () = down => {}
    }
}

/// The `REQ` with its `"limit":N` lowered to at most `cut`; any other text as it is.
fn lower_limit(text: &str, cut: u64) -> String {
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
