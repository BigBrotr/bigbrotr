//! The probe of the study "NIP-77 share" (`DECISIONS.md`; `docs/spec/collect.md#nip77`, "The share `f`").
//!
//! It reads the relay URLs of the public NIP-66 feed (the `d` tags of kind 30166 from any author), then asks each
//! clearnet relay once, on one connection: a `COUNT` on the last full month, a `COUNT` on the last hour, and a
//! `NEG-OPEN` on the last hour with an empty local set. An empty local set makes the relay list its whole set, so
//! the ids of the reconciliation are the remote set and the `NEG-MSG` bytes over them are the cost of a first sync.
//! The month `COUNT` is the one the product asks before `NEG-OPEN`; many relays cut it at a limit, so the hour
//! `COUNT` gives a second event share, and it checks the size of the set that `NEG-OPEN` lists.
//!
//! A relay that drops the socket, or stays silent with no `NOTICE`, before its first `NEG-MSG` gets `NEG-OPEN`
//! alone on a second connection: the `COUNT`s must not decide the answer to `NEG-OPEN`. An open that fails in a way
//! that can pass (a timeout, a TCP or I/O error, HTTP 5xx) is tried once more after 20 s.
//!
//! Limits: at most 4 connections per address, 10 s to open, 30 s for each answer, one hour in all. The feed events
//! are not verified: a false `d` tag adds one candidate URL and nothing else. Relay text (a `NEG-ERR` reason, a
//! `NOTICE`) is data: only its start, cut to a small alphabet, is kept.

use std::collections::{BTreeMap, HashMap, HashSet};
use std::io::Write as _;
use std::net::{IpAddr, SocketAddr};
use std::sync::{Arc, Mutex as StdMutex, PoisonError};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use futures_util::{SinkExt, StreamExt};
use negentropy::{Negentropy, NegentropyStorageVector};
use serde_json::{Value, json};
use tokio::net::TcpStream;
use tokio::sync::{Mutex, OwnedSemaphorePermit, Semaphore};
use tokio::time::{Instant, timeout, timeout_at};
use tokio_tungstenite::tungstenite::client::IntoClientRequest;
use tokio_tungstenite::tungstenite::http::HeaderValue;
use tokio_tungstenite::tungstenite::protocol::WebSocketConfig;
use tokio_tungstenite::tungstenite::{Error as WsError, Message};
use tokio_tungstenite::{MaybeTlsStream, WebSocketStream, client_async_tls_with_config};

type Ws = WebSocketStream<MaybeTlsStream<TcpStream>>;

/// The header of every upgrade (`docs/spec/collect.md#user-agent`).
const USER_AGENT: &str = "bigbrotr/0.1.0 (+https://bigbrotr.com/operators)";
/// Relays that carry the kind 30166 events of the public monitors.
const FEEDS: [&str; 5] = [
    "wss://relay.nostr.watch",
    "wss://relaypag.es",
    "wss://monitorlizard.nostr1.com",
    "wss://relay.damus.io",
    "wss://nos.lol",
];
const OPEN_TIMEOUT: Duration = Duration::from_secs(10);
/// The wait before the second try of an open that failed in a way that can pass.
const RETRY_WAIT: Duration = Duration::from_secs(20);
const ANSWER_TIMEOUT: Duration = Duration::from_secs(30);
/// One relay never holds its connection longer than this.
const SESSION_LIMIT: Duration = Duration::from_secs(300);
const FEED_LIMIT: Duration = Duration::from_secs(600);
const FEED_PAGE: u64 = 500;
const PER_ADDRESS: usize = 4;
const SOCKETS: usize = 256;
const RESOLVERS: usize = 64;
/// The message limit inside a NIP-77 session (`docs/spec/collect.md#limits`).
const MAX_MESSAGE: usize = 2 << 20;
const MAX_IDS: usize = 5_000_000;

struct Target {
    url: String,
    host: String,
    port: u16,
}

/// What the feed says about one relay URL.
struct Candidate {
    target: Target,
    feed_at: u64,
    /// The newest event with `N` tags: its time, and whether 77 is among them.
    nips: Option<(u64, bool)>,
    /// The software family of the newest event that names one.
    family: Option<(u64, String)>,
}

struct Windows {
    month_since: u64,
    month_until: u64,
    since: u64,
    until: u64,
}

/// What one relay answered.
#[derive(Default)]
struct Answers {
    count_month: Option<u64>,
    count_hour: Option<u64>,
    count_refused: Option<String>,
    auth: bool,
    notices: u32,
    notice: Option<String>,
    notice_class: Option<&'static str>,
    outcome: String,
    reason: Option<String>,
    detail: Option<String>,
    ids: u64,
    rounds: u32,
    open_bytes: u64,
    out_bytes: u64,
    in_bytes: u64,
    frames_in: u32,
    largest_in: u64,
    first_ms: Option<u64>,
    neg_ms: Option<u64>,
    neg_alone: bool,
    /// The outcome of the first connection, when `neg_alone`.
    first_outcome: Option<String>,
}

struct Row {
    url: String,
    feed_at: u64,
    declared: Option<bool>,
    family: Option<String>,
    ip: Option<IpAddr>,
    /// The failure of the first open, when a second one was tried.
    first_open: Option<String>,
    connected: bool,
    answers: Answers,
}

struct Shared {
    windows: Windows,
    deadline: Instant,
    resolvers: Semaphore,
    sockets: Arc<Semaphore>,
    per_address: Mutex<HashMap<IpAddr, Arc<Semaphore>>>,
}

fn now() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| d.as_secs())
}

/// Days since 1970-01-01 of a civil date (the algorithm of Howard Hinnant).
fn days_from_civil(y: i64, m: i64, d: i64) -> i64 {
    let y = if m <= 2 { y - 1 } else { y };
    let era = y.div_euclid(400);
    let yoe = y.rem_euclid(400);
    let doy = (153 * (if m > 2 { m - 3 } else { m + 9 }) + 2) / 5 + d - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    era * 146_097 + doe - 719_468
}

fn civil_from_days(z: i64) -> (i64, i64) {
    let z = z + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z.rem_euclid(146_097);
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let m = if mp < 10 { mp + 3 } else { mp - 9 };
    (yoe + era * 400 + i64::from(m <= 2), m)
}

/// The last full UTC month before `t` and the hour that ends 5 minutes before `t`. `since` and `until` are both
/// included (NIP-01).
fn windows(t: u64) -> Windows {
    let (y, m) = civil_from_days(i64::try_from(t / 86_400).unwrap_or(0));
    let (py, pm) = if m == 1 { (y - 1, 12) } else { (y, m - 1) };
    let start = |y, m| u64::try_from(days_from_civil(y, m, 1) * 86_400).unwrap_or(0);
    Windows {
        month_since: start(py, pm),
        month_until: start(y, m) - 1,
        since: t - 3_900,
        until: t - 300,
    }
}

/// A relay URL in one form: lower-case scheme and host, no default port, no trailing slash. An error names why the
/// URL is not dialed.
fn normalize(d: &str) -> Result<Target, &'static str> {
    let d = d.trim();
    if d.len() > 200 || !d.bytes().all(|b| b.is_ascii_graphic()) {
        return Err("bad_url");
    }
    let lower = d.to_ascii_lowercase();
    let (scheme, rest) = if let Some(r) = lower.strip_prefix("wss://") {
        ("wss", r)
    } else if let Some(r) = lower.strip_prefix("ws://") {
        ("ws", r)
    } else {
        return Err("bad_url");
    };
    // The path keeps its case; only the scheme and the host are lower-cased.
    let rest = &d[d.len() - rest.len()..];
    if rest.contains(['@', '?', '#']) {
        return Err("bad_url");
    }
    let (authority, path) = rest.split_once('/').map_or((rest, ""), |(a, p)| (a, p));
    let authority = authority.to_ascii_lowercase();
    let (host, port) = match authority.rsplit_once(':') {
        Some((h, p)) if !h.is_empty() && !p.is_empty() && p.bytes().all(|b| b.is_ascii_digit()) => {
            (h.to_owned(), Some(p.parse::<u16>().map_err(|_| "bad_url")?))
        }
        _ => (authority.clone(), None),
    };
    // No address literal with brackets, no empty label: a host name or a dotted IPv4 address.
    if host.is_empty()
        || !host
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'.' || b == b'-')
        || host.split('.').any(str::is_empty)
    {
        return Err("bad_url");
    }
    if [".onion", ".i2p", ".loki"]
        .iter()
        .any(|s| host.ends_with(s))
    {
        return Err("overlay");
    }
    let path = path.trim_end_matches('/');
    if path.split('/').any(|s| s.len() >= 32) {
        return Err("secret_path");
    }
    let default = if scheme == "wss" { 443 } else { 80 };
    let port = port.unwrap_or(default);
    let mut url = format!("{scheme}://{host}");
    if port != default {
        url.push_str(&format!(":{port}"));
    }
    if !path.is_empty() {
        url.push('/');
        url.push_str(path);
    }
    Ok(Target { url, host, port })
}

/// Only addresses of the public internet are dialed.
fn global(ip: IpAddr) -> bool {
    match ip {
        IpAddr::V4(a) => {
            let o = a.octets();
            !(a.is_private()
                || a.is_loopback()
                || a.is_link_local()
                || a.is_unspecified()
                || a.is_broadcast()
                || a.is_multicast()
                || a.is_documentation()
                || o[0] == 0
                || o[0] >= 240
                || (o[0] == 100 && (o[1] & 0xc0) == 64)
                || (o[0] == 192 && o[1] == 0 && o[2] == 0)
                || (o[0] == 198 && (o[1] & 0xfe) == 18))
        }
        IpAddr::V6(a) => {
            if let Some(v4) = a.to_ipv4_mapped() {
                return global(IpAddr::V4(v4));
            }
            let s = a.segments();
            !(a.is_loopback()
                || a.is_unspecified()
                || a.is_multicast()
                || (s[0] & 0xfe00) == 0xfc00
                || (s[0] & 0xffc0) == 0xfe80
                || (s[0] == 0x2001 && s[1] == 0x0db8))
        }
    }
}

/// The first word of a relay's text, in a small alphabet.
fn token(text: &str) -> String {
    let word = text.split([':', ' ']).find(|w| !w.is_empty()).unwrap_or("");
    let t: String = word
        .chars()
        .take(24)
        .map(|c| {
            if c.is_ascii_alphanumeric() {
                c.to_ascii_lowercase()
            } else {
                '_'
            }
        })
        .collect();
    if t.is_empty() { "empty".to_owned() } else { t }
}

/// What a `NOTICE` says, as one of the probe's own words: the summary never prints relay text.
fn notice_class(text: &str) -> &'static str {
    let t = text.to_ascii_lowercase();
    let has = |words: &[&str]| words.iter().any(|w| t.contains(w));
    if has(&["negentropy disabled"]) {
        "neg_disabled"
    } else if has(&["missing elements"]) {
        // strfry before negentropy protocol 1: its NEG-OPEN had 5 elements.
        "neg_old_protocol"
    } else if has(&["auth"]) {
        "auth"
    } else if has(&["rate", "too many", "too fast", "slow down"]) {
        "rate"
    } else if has(&[
        "unknown",
        "unsupported",
        "not supported",
        "unrecognized",
        "invalid",
        "parse",
        "bad msg",
    ]) {
        "unknown_message"
    } else {
        "other"
    }
}

/// The start of a relay's text, in a small alphabet: for the result file only.
fn detail(text: &str) -> String {
    text.chars()
        .take(64)
        .map(|c| {
            if c.is_ascii_alphanumeric() || c == ' ' || c == ':' || c == '-' {
                c.to_ascii_lowercase()
            } else {
                '_'
            }
        })
        .collect()
}

fn hex(bytes: &[u8]) -> String {
    const DIGITS: &[u8; 16] = b"0123456789abcdef";
    let mut s = String::with_capacity(bytes.len() * 2);
    for b in bytes {
        s.push(char::from(DIGITS[usize::from(b >> 4)]));
        s.push(char::from(DIGITS[usize::from(b & 15)]));
    }
    s
}

fn unhex(s: &str) -> Option<Vec<u8>> {
    let digit = |c: u8| match c {
        b'0'..=b'9' => Some(c - b'0'),
        b'a'..=b'f' => Some(c - b'a' + 10),
        b'A'..=b'F' => Some(c - b'A' + 10),
        _ => None,
    };
    let (pairs, rest) = s.as_bytes().as_chunks::<2>();
    if !rest.is_empty() {
        return None;
    }
    pairs
        .iter()
        .map(|p| Some(digit(p[0])? << 4 | digit(p[1])?))
        .collect()
}

/// The software family of a NIP-11 `software` value: the last path part, lower case, without `.git`
/// (the rule of `gates/corpus/families.sh`).
fn family(software: &str) -> Option<String> {
    let last = software
        .trim()
        .trim_end_matches('/')
        .rsplit('/')
        .next()?
        .to_ascii_lowercase();
    let name = last.strip_suffix(".git").unwrap_or(&last);
    let ok = !name.is_empty()
        && name.len() <= 40
        && name.as_bytes()[0].is_ascii_alphanumeric()
        && name
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'_' | b'+' | b'-'));
    ok.then(|| name.to_owned())
}

async fn resolve(t: &Target) -> Result<SocketAddr, String> {
    let found = timeout(
        OPEN_TIMEOUT,
        tokio::net::lookup_host((t.host.as_str(), t.port)),
    )
    .await;
    let addrs: Vec<SocketAddr> = match found {
        Err(_) => return Err("dns_timeout".to_owned()),
        Ok(Err(_)) => return Err("dns".to_owned()),
        Ok(Ok(a)) => a.collect(),
    };
    let addr = addrs
        .iter()
        .find(|a| a.is_ipv4())
        .or(addrs.first())
        .ok_or("dns")?;
    if global(addr.ip()) {
        Ok(*addr)
    } else {
        Err("guarded".to_owned())
    }
}

/// TCP, TLS and the upgrade inside one open timeout.
async fn open(t: &Target, addr: SocketAddr) -> Result<Ws, String> {
    let mut request = t
        .url
        .as_str()
        .into_client_request()
        .map_err(|_| "bad_url")?;
    request
        .headers_mut()
        .insert("User-Agent", HeaderValue::from_static(USER_AGENT));
    let config = WebSocketConfig::default()
        .max_message_size(Some(MAX_MESSAGE))
        .max_frame_size(Some(MAX_MESSAGE));
    let connect = async {
        let tcp = TcpStream::connect(addr)
            .await
            .map_err(|_| "tcp".to_owned())?;
        match client_async_tls_with_config(request, tcp, Some(config), None).await {
            Ok((ws, _)) => Ok(ws),
            Err(WsError::Http(r)) => Err(format!("http_{}", r.status().as_u16())),
            Err(WsError::Io(e)) if e.get_ref().is_some_and(|i| i.is::<rustls::Error>()) => {
                Err("tls".to_owned())
            }
            Err(WsError::Io(_)) => Err("io".to_owned()),
            Err(WsError::Tls(_)) => Err("tls".to_owned()),
            Err(_) => Err("upgrade".to_owned()),
        }
    };
    timeout(OPEN_TIMEOUT, connect)
        .await
        .unwrap_or(Err("open_timeout".to_owned()))
}

enum In {
    Text(String),
    Closed,
    Timeout,
    TooBig,
}

async fn next_text(ws: &mut Ws, deadline: Instant) -> In {
    loop {
        match timeout_at(deadline, ws.next()).await {
            Err(_) => return In::Timeout,
            Ok(Some(Ok(Message::Text(t)))) => return In::Text(t.as_str().to_owned()),
            Ok(Some(Ok(Message::Close(_))) | None) => return In::Closed,
            Ok(Some(Ok(_))) => {}
            Ok(Some(Err(WsError::Capacity(_)))) => return In::TooBig,
            Ok(Some(Err(_))) => return In::Closed,
        }
    }
}

async fn send(ws: &mut Ws, text: String) -> bool {
    matches!(
        timeout(OPEN_TIMEOUT, ws.send(Message::text(text))).await,
        Ok(Ok(()))
    )
}

/// One connection inside the limits: a permit of its address and one of the sockets, held as long as the result.
async fn dial(
    t: &Target,
    addr: SocketAddr,
    shared: &Shared,
) -> Result<(Ws, [OwnedSemaphorePermit; 2]), String> {
    let address = shared
        .per_address
        .lock()
        .await
        .entry(addr.ip())
        .or_insert_with(|| Arc::new(Semaphore::new(PER_ADDRESS)))
        .clone();
    let closed = |_| "client_error".to_owned();
    let address = address.acquire_owned().await.map_err(closed)?;
    let socket = shared
        .sockets
        .clone()
        .acquire_owned()
        .await
        .map_err(closed)?;
    if Instant::now() >= shared.deadline {
        return Err("not_reached".to_owned());
    }
    Ok((open(t, addr).await?, [address, socket]))
}

/// The requests of one connection: both `COUNT`s when `counts`, then `NEG-OPEN`, all sent at once so that a relay
/// that answers none costs one answer timeout. The outcome of the reconciliation goes to `a.outcome`.
async fn session(ws: &mut Ws, counts: bool, w: &Windows, a: &mut Answers) {
    let start = Instant::now();
    let notices_before = a.notices;
    let mut pending = 0;
    if counts {
        let month = json!(["COUNT", "c-month", {"since": w.month_since, "until": w.month_until}]);
        let hour = json!(["COUNT", "c-hour", {"since": w.since, "until": w.until}]);
        if !send(ws, month.to_string()).await || !send(ws, hour.to_string()).await {
            a.outcome = "socket_closed".to_owned();
            return;
        }
        pending = 2;
    }
    let mut storage = NegentropyStorageVector::new();
    let opened = storage
        .seal()
        .and_then(|()| Negentropy::owned(storage, 0))
        .and_then(|mut n| Ok((n.initiate()?, n)));
    let Ok((initial, mut neg)) = opened else {
        a.outcome = "client_error".to_owned();
        return;
    };
    let open =
        json!(["NEG-OPEN", "neg", {"since": w.since, "until": w.until}, hex(&initial)]).to_string();
    a.open_bytes = open.len() as u64;
    if !send(ws, open).await {
        a.outcome = "socket_closed".to_owned();
        return;
    }
    let count_deadline = start + ANSWER_TIMEOUT;
    let mut neg_deadline = start + ANSWER_TIMEOUT;
    let mut ids: HashSet<[u8; 32]> = HashSet::new();
    let mut done: Option<&'static str> = None;
    while done.is_none() || pending > 0 {
        let deadline = if done.is_none() {
            neg_deadline
        } else {
            count_deadline
        };
        let text = match next_text(ws, deadline.min(start + SESSION_LIMIT)).await {
            In::Text(t) => t,
            In::Timeout => {
                done = done.or(Some(if start.elapsed() >= SESSION_LIMIT {
                    "slow"
                } else {
                    "no_answer"
                }));
                break;
            }
            In::Closed => {
                done = done.or(Some("socket_closed"));
                break;
            }
            In::TooBig => {
                done = done.or(Some("frame_too_big"));
                break;
            }
        };
        let Ok(Value::Array(msg)) = serde_json::from_str::<Value>(&text) else {
            continue;
        };
        let label = msg.first().and_then(Value::as_str).unwrap_or("");
        let sub = msg.get(1).and_then(Value::as_str).unwrap_or("");
        let third = msg.get(2).and_then(Value::as_str).unwrap_or("");
        match (label, sub) {
            ("COUNT", "c-month" | "c-hour") => {
                let n = msg
                    .get(2)
                    .and_then(|o| o.get("count"))
                    .and_then(Value::as_u64);
                if sub == "c-month" {
                    a.count_month = n
                } else {
                    a.count_hour = n
                }
                pending -= 1;
                // The relay answers in order: NEG-OPEN, sent last, gets its 30 s from here.
                neg_deadline = Instant::now() + ANSWER_TIMEOUT;
            }
            ("CLOSED", "c-month" | "c-hour") => {
                a.count_refused = Some(token(third));
                pending -= 1;
                neg_deadline = Instant::now() + ANSWER_TIMEOUT;
            }
            ("AUTH", _) => a.auth = true,
            // NEG-OPEN is the last request, so the last NOTICE is the one that can be about it.
            ("NOTICE", _) => {
                a.notices += 1;
                a.notice = Some(detail(sub));
                a.notice_class = Some(notice_class(sub));
            }
            ("NEG-ERR" | "CLOSED", "neg") if done.is_none() => {
                a.reason = Some(token(third));
                a.detail = Some(detail(third));
                done = Some(if label == "NEG-ERR" {
                    "neg_err"
                } else {
                    "closed"
                });
            }
            ("NEG-MSG", "neg") if done.is_none() => {
                a.first_ms.get_or_insert(start.elapsed().as_millis() as u64);
                a.frames_in += 1;
                a.in_bytes += text.len() as u64;
                a.largest_in = a.largest_in.max(text.len() as u64);
                let (mut have, mut need) = (Vec::new(), Vec::new());
                let next = unhex(third).ok_or(()).and_then(|q| {
                    neg.reconcile_with_ids(&q, &mut have, &mut need)
                        .map_err(|_| ())
                });
                ids.extend(need.iter().map(|id| id.to_bytes()));
                match next {
                    Err(()) => done = Some("bad_msg"),
                    Ok(_) if ids.len() > MAX_IDS => done = Some("too_many"),
                    Ok(None) => {
                        a.neg_ms = Some(start.elapsed().as_millis() as u64);
                        send(ws, json!(["NEG-CLOSE", "neg"]).to_string()).await;
                        done = Some("complete");
                    }
                    Ok(Some(reply)) => {
                        let reply = json!(["NEG-MSG", "neg", hex(&reply)]).to_string();
                        a.rounds += 1;
                        a.out_bytes += reply.len() as u64;
                        if !send(ws, reply).await {
                            done = Some("socket_closed");
                        }
                        neg_deadline = Instant::now() + ANSWER_TIMEOUT;
                    }
                }
            }
            _ => {}
        }
    }
    a.ids = ids.len() as u64;
    a.outcome = match done.unwrap_or("no_answer") {
        "no_answer" if a.notices > notices_before => "notice",
        other => other,
    }
    .to_owned();
}

async fn probe(c: Candidate, shared: Arc<Shared>) -> Row {
    let mut row = Row {
        url: c.target.url.clone(),
        feed_at: c.feed_at,
        declared: c.nips.map(|(_, d)| d),
        family: c.family.map(|(_, f)| f),
        ip: None,
        first_open: None,
        connected: false,
        answers: Answers::default(),
    };
    let resolved = {
        let _permit = shared.resolvers.acquire().await;
        resolve(&c.target).await
    };
    let addr = match resolved {
        Ok(a) => a,
        Err(e) => {
            row.answers.outcome = e;
            return row;
        }
    };
    row.ip = Some(addr.ip());
    let mut dialed = dial(&c.target, addr, &shared).await;
    // A failure that can pass (a full proxy, a slow start) gets one more try: one refused upgrade must not make a
    // relay that serves count as one that does not.
    if let Err(e) = &dialed
        && (matches!(e.as_str(), "open_timeout" | "tcp" | "io") || e.starts_with("http_5"))
        && Instant::now() + RETRY_WAIT < shared.deadline
    {
        row.first_open = Some(e.clone());
        tokio::time::sleep(RETRY_WAIT).await;
        dialed = dial(&c.target, addr, &shared).await;
    }
    let (mut ws, _permits) = match dialed {
        Ok(d) => d,
        Err(e) => {
            row.answers.outcome = e;
            return row;
        }
    };
    row.connected = true;
    session(&mut ws, true, &shared.windows, &mut row.answers).await;
    let _ = timeout(Duration::from_secs(2), ws.close(None)).await;
    // The COUNTs must not decide the answer to NEG-OPEN: a relay that dropped the socket, or stayed silent with
    // no NOTICE, before its first NEG-MSG gets NEG-OPEN alone on a second connection.
    let unclear = matches!(row.answers.outcome.as_str(), "socket_closed" | "no_answer")
        && row.answers.frames_in == 0;
    if unclear
        && Instant::now() < shared.deadline
        && let Ok(mut second) = open(&c.target, addr).await
    {
        row.answers.first_outcome = Some(std::mem::take(&mut row.answers.outcome));
        row.answers.neg_alone = true;
        session(&mut second, false, &shared.windows, &mut row.answers).await;
        let _ = timeout(Duration::from_secs(2), second.close(None)).await;
    }
    row
}

/// What the feed relays gave, merged: each event counts once, whichever relay served it.
#[derive(Default)]
struct Feed {
    seen: HashSet<String>,
    monitors: HashSet<String>,
    cands: HashMap<String, Candidate>,
    skipped: HashMap<String, &'static str>,
}

impl Feed {
    /// One kind 30166 event: its `d` tag is a candidate URL; its `N` tags and its software are kept when it is
    /// the newest event of that URL that has them.
    fn take(&mut self, event: &Value, id: &str, at: u64) {
        if !self.seen.insert(id.to_owned()) {
            return;
        }
        if let Some(author) = event["pubkey"].as_str().filter(|a| a.len() == 64) {
            self.monitors.insert(author.to_owned());
        }
        let tags: Vec<(&str, &str)> = event["tags"]
            .as_array()
            .map(|t| {
                t.iter()
                    .filter_map(|tag| Some((tag.get(0)?.as_str()?, tag.get(1)?.as_str()?)))
                    .collect()
            })
            .unwrap_or_default();
        let Some(d) = tags.iter().find(|(k, _)| *k == "d").map(|(_, v)| *v) else {
            return;
        };
        let target = match normalize(d) {
            Ok(t) => t,
            Err(why) => {
                let key = if d.len() <= 200 {
                    d.to_owned()
                } else {
                    hex(d.as_bytes().get(..32).unwrap_or(&[]))
                };
                self.skipped.insert(key, why);
                return;
            }
        };
        let c = self.cands.entry(target.url.clone()).or_insert(Candidate {
            target,
            feed_at: 0,
            nips: None,
            family: None,
        });
        c.feed_at = c.feed_at.max(at);
        let nips: Vec<&str> = tags
            .iter()
            .filter(|(k, _)| *k == "N")
            .map(|(_, v)| *v)
            .collect();
        if !nips.is_empty() && c.nips.is_none_or(|(t, _)| at >= t) {
            c.nips = Some((at, nips.contains(&"77")));
        }
        let content: Value = event["content"]
            .as_str()
            .and_then(|s| serde_json::from_str(s).ok())
            .unwrap_or(Value::Null);
        let software = tags
            .iter()
            .find(|(k, _)| *k == "s")
            .map(|(_, v)| *v)
            .or(content["software"].as_str());
        if let Some(f) = software.and_then(family)
            && c.family.as_ref().is_none_or(|(t, _)| at >= *t)
        {
            c.family = Some((at, f));
        }
    }
}

/// All kind 30166 events of one feed relay, newest first, by pages of `until`: the events and the pages read.
async fn read_feed(url: &str, feed: &StdMutex<Feed>) -> Result<(u64, u32), String> {
    let target = normalize(url).map_err(str::to_owned)?;
    let mut ws = open(&target, resolve(&target).await?).await?;
    let stop = Instant::now() + FEED_LIMIT;
    // The ids this relay served: a page with none of them new ends the walk, whatever another feed relay gave.
    let mut mine: HashSet<String> = HashSet::new();
    let (mut pages, mut until) = (0u32, None::<u64>);
    while Instant::now() < stop {
        let mut filter = json!({"kinds": [30166], "limit": FEED_PAGE});
        if let Some(u) = until {
            filter["until"] = json!(u);
        }
        if !send(&mut ws, json!(["REQ", "feed", filter]).to_string()).await {
            break;
        }
        let (mut fresh, mut oldest) = (0u64, u64::MAX);
        loop {
            let In::Text(text) = next_text(&mut ws, Instant::now() + ANSWER_TIMEOUT).await else {
                return if mine.is_empty() {
                    Err("no_answer".to_owned())
                } else {
                    Ok((mine.len() as u64, pages))
                };
            };
            let Ok(Value::Array(msg)) = serde_json::from_str::<Value>(&text) else {
                continue;
            };
            match msg.first().and_then(Value::as_str) {
                Some("EOSE" | "CLOSED") => break,
                Some("EVENT") => {}
                _ => continue,
            }
            let Some(event) = msg.get(2) else { continue };
            let (Some(id), Some(at)) = (event["id"].as_str(), event["created_at"].as_u64()) else {
                continue;
            };
            oldest = oldest.min(at);
            if event["kind"].as_u64() != Some(30166)
                || id.len() != 64
                || !mine.insert(id.to_owned())
            {
                continue;
            }
            fresh += 1;
            feed.lock()
                .unwrap_or_else(PoisonError::into_inner)
                .take(event, id, at);
        }
        send(&mut ws, json!(["CLOSE", "feed"]).to_string()).await;
        pages += 1;
        if fresh == 0 || oldest == u64::MAX {
            break;
        }
        until = Some(oldest);
    }
    let _ = timeout(Duration::from_secs(2), ws.close(None)).await;
    Ok((mine.len() as u64, pages))
}

fn row_json(r: &Row) -> Value {
    let a = &r.answers;
    json!({
        "url": r.url, "feed_at": r.feed_at, "declared": r.declared, "family": r.family,
        "ip": r.ip.map(|i| i.to_string()), "first_open": r.first_open, "connected": r.connected, "outcome": a.outcome,
        "reason": a.reason, "detail": a.detail, "count_month": a.count_month, "count_hour": a.count_hour,
        "count_refused": a.count_refused, "auth": a.auth, "notices": a.notices, "notice": a.notice,
        "notice_class": a.notice_class,
        "ids": a.ids, "rounds": a.rounds, "open_bytes": a.open_bytes, "out_bytes": a.out_bytes,
        "in_bytes": a.in_bytes, "frames_in": a.frames_in, "largest_in": a.largest_in,
        "first_ms": a.first_ms, "neg_ms": a.neg_ms, "neg_alone": a.neg_alone, "first_outcome": a.first_outcome,
    })
}

fn share(part: u64, whole: u64) -> String {
    if whole == 0 {
        "none".to_owned()
    } else {
        format!("{:.3}", part as f64 / whole as f64)
    }
}

fn top(counts: &BTreeMap<String, u64>, n: usize) -> String {
    let mut v: Vec<_> = counts.iter().collect();
    v.sort_by(|a, b| b.1.cmp(a.1).then(a.0.cmp(b.0)));
    v.iter()
        .take(n)
        .map(|(k, c)| format!("{k} {c}"))
        .collect::<Vec<_>>()
        .join(", ")
}

/// The size of a relay's set for one of the windows, when the relay gave it.
type Size = fn(&Answers) -> Option<u64>;

fn complete(r: &Row) -> bool {
    r.answers.outcome == "complete"
}

fn summary(rows: &[Row]) -> String {
    let reached: Vec<&Row> = rows
        .iter()
        .filter(|r| r.answers.outcome != "not_reached")
        .collect();
    let connected: Vec<&Row> = reached.iter().copied().filter(|r| r.connected).collect();
    let done: Vec<&Row> = connected.iter().copied().filter(|r| complete(r)).collect();
    let mut out = format!("relays {} complete {}\n", reached.len(), done.len());
    out += &format!(
        "connected {} f_connected {} f_all {} not_reached {}\n",
        connected.len(),
        share(done.len() as u64, connected.len() as u64),
        share(done.len() as u64, reached.len() as u64),
        rows.len() - reached.len()
    );
    // The third size is the hour COUNT, or the size of the NEG set where a complete relay gave no COUNT.
    let sizes: [(&str, Size); 3] = [
        ("month", |a| a.count_month),
        ("hour", |a| a.count_hour),
        ("hour_or_neg", |a| {
            a.count_hour.or((a.outcome == "complete").then_some(a.ids))
        }),
    ];
    for (name, get) in sizes {
        let with: Vec<(&Row, u64)> = connected
            .iter()
            .filter_map(|r| Some((*r, get(&r.answers)?)))
            .collect();
        let all: u64 = with.iter().map(|(_, n)| n).sum();
        let on: u64 = with
            .iter()
            .filter(|(r, _)| complete(r))
            .map(|(_, n)| n)
            .sum();
        if name == "month" {
            out += &format!(
                "event_share_by_count {} (COUNT of the last full month)\n",
                share(on, all)
            );
        }
        out += &format!(
            "count_{name} relays {} complete_among_them {} events {} on_complete {} share {} largest {}\n",
            with.len(),
            with.iter().filter(|(r, _)| complete(r)).count(),
            all,
            on,
            share(on, all),
            with.iter().map(|(_, n)| *n).max().unwrap_or(0)
        );
    }
    let mut caps: BTreeMap<String, u64> = BTreeMap::new();
    for n in connected
        .iter()
        .filter_map(|r| r.answers.count_month)
        .filter(|n| *n >= 100)
    {
        *caps.entry(n.to_string()).or_insert(0) += 1;
    }
    caps.retain(|_, relays| *relays >= 3);
    out += &format!(
        "count_month values of 3 or more relays (limits): {}\n",
        top(&caps, 8)
    );
    let both: Vec<(u64, u64)> = done
        .iter()
        .filter_map(|r| Some((r.answers.count_hour?, r.answers.ids)))
        .collect();
    out += &format!(
        "neg set against count_hour, complete relays with both {}: equal {}, within 1% {}, neg ids {} count {}\n",
        both.len(),
        both.iter().filter(|(c, i)| c == i).count(),
        both.iter()
            .filter(|(c, i)| c.abs_diff(*i) * 100 <= *c.max(i))
            .count(),
        both.iter().map(|(_, i)| i).sum::<u64>(),
        both.iter().map(|(c, _)| c).sum::<u64>()
    );
    let bytes = |rs: &[&Row]| -> (u64, u64) {
        (
            rs.iter()
                .map(|r| r.answers.in_bytes + r.answers.out_bytes)
                .sum(),
            rs.iter().map(|r| r.answers.ids).sum(),
        )
    };
    let per_id = |(b, i): (u64, u64)| {
        if i == 0 {
            "none".to_owned()
        } else {
            format!("{:.1}", b as f64 / i as f64)
        }
    };
    let (b, i) = bytes(&done);
    out += &format!(
        "bytes_per_id {} (NEG-MSG bytes in and out {b} over {i} ids of {} relays)\n",
        per_id((b, i)),
        done.len()
    );
    for floor in [1_000, 10_000] {
        let big: Vec<&Row> = done
            .iter()
            .copied()
            .filter(|r| r.answers.ids >= floor)
            .collect();
        out += &format!(
            "bytes_per_id_from_{floor}_ids {} ({} relays)\n",
            per_id(bytes(&big)),
            big.len()
        );
    }
    out += &format!(
        "frames largest {} B, relays with more than one round {}, most rounds {}\n",
        done.iter().map(|r| r.answers.largest_in).max().unwrap_or(0),
        done.iter().filter(|r| r.answers.rounds > 0).count(),
        done.iter().map(|r| r.answers.rounds).max().unwrap_or(0)
    );
    let tally = |rs: &[&Row], key: &dyn Fn(&Row) -> Option<String>| {
        let mut m = BTreeMap::new();
        for r in rs {
            if let Some(k) = key(r) {
                *m.entry(k).or_insert(0u64) += 1;
            }
        }
        m
    };
    let unconnected: Vec<&Row> = reached.iter().copied().filter(|r| !r.connected).collect();
    out += &format!(
        "not connected: {}\n",
        top(
            &tally(&unconnected, &|r| Some(r.answers.outcome.clone())),
            20
        )
    );
    out += &format!(
        "outcomes of connected: {}\n",
        top(&tally(&connected, &|r| Some(r.answers.outcome.clone())), 20)
    );
    let refused: Vec<&Row> = connected
        .iter()
        .copied()
        .filter(|r| matches!(r.answers.outcome.as_str(), "neg_err" | "closed"))
        .collect();
    out += &format!(
        "refusal words: {}\n",
        top(
            &tally(&refused, &|r| Some(format!(
                "{}:{}",
                r.answers.outcome,
                r.answers.reason.clone()?
            ))),
            12
        )
    );
    let noticed: Vec<&Row> = connected
        .iter()
        .copied()
        .filter(|r| r.answers.outcome == "notice")
        .collect();
    out += &format!(
        "notices: {}\n",
        top(
            &tally(&noticed, &|r| r.answers.notice_class.map(str::to_owned)),
            12
        )
    );
    out += &format!(
        "NEG-OPEN alone on a second connection {} (complete {}), AUTH challenges {} (complete {})\n",
        connected.iter().filter(|r| r.answers.neg_alone).count(),
        done.iter().filter(|r| r.answers.neg_alone).count(),
        connected.iter().filter(|r| r.answers.auth).count(),
        done.iter().filter(|r| r.answers.auth).count()
    );
    let again: Vec<&Row> = reached
        .iter()
        .copied()
        .filter(|r| r.first_open.is_some())
        .collect();
    out += &format!(
        "second open after a failure that can pass {} (connected {}, complete {})\n",
        again.len(),
        again.iter().filter(|r| r.connected).count(),
        again.iter().filter(|r| complete(r)).count()
    );
    let tagged: Vec<&Row> = connected
        .iter()
        .copied()
        .filter(|r| r.declared.is_some())
        .collect();
    let declared: Vec<&Row> = tagged
        .iter()
        .copied()
        .filter(|r| r.declared == Some(true))
        .collect();
    out += &format!(
        "declared: connected with N tags {} declare 77 {} ({}); declared and complete {}; declared, not complete {}; not declared, complete {}; no N tags, complete {}\n",
        tagged.len(),
        declared.len(),
        share(declared.len() as u64, tagged.len() as u64),
        declared.iter().filter(|r| complete(r)).count(),
        declared.len() - declared.iter().filter(|r| complete(r)).count(),
        tagged
            .iter()
            .filter(|r| r.declared == Some(false) && complete(r))
            .count(),
        done.len() - tagged.iter().filter(|r| complete(r)).count()
    );
    let by_family = tally(&connected, &|r| r.family.clone());
    let done_family = tally(&done, &|r| r.family.clone());
    let mut families: Vec<_> = by_family.iter().collect();
    families.sort_by(|a, b| b.1.cmp(a.1).then(a.0.cmp(b.0)));
    let list: Vec<String> = families
        .iter()
        .take(15)
        .map(|(f, n)| format!("{f} {}/{n}", done_family.get(*f).unwrap_or(&0)))
        .collect();
    out += &format!("families, complete/connected: {}\n", list.join(", "));
    out
}

struct Args {
    out: String,
    minutes: u64,
    feeds: Vec<String>,
    urls: Option<String>,
    limit: usize,
}

fn args() -> Result<Args, String> {
    let scratch = std::env::var("BB_SCRATCH").unwrap_or("/work/scratch".to_owned());
    let mut a = Args {
        out: format!("{scratch}/gates/nip77-share/{}", now()),
        minutes: 60,
        feeds: Vec::new(),
        urls: None,
        limit: usize::MAX,
    };
    let mut it = std::env::args().skip(1);
    while let Some(flag) = it.next() {
        let value = it.next().ok_or(format!("{flag}: no value"))?;
        match flag.as_str() {
            "--out" => a.out = value,
            "--minutes" => a.minutes = value.parse().map_err(|_| "--minutes: not a number")?,
            "--feed" => a.feeds.push(value),
            "--urls" => a.urls = Some(value),
            "--limit" => a.limit = value.parse().map_err(|_| "--limit: not a number")?,
            _ => return Err(format!("unknown flag {flag}")),
        }
    }
    if a.feeds.is_empty() {
        a.feeds = FEEDS.iter().map(|s| (*s).to_owned()).collect();
    }
    Ok(a)
}

#[tokio::main]
async fn main() -> Result<(), Box<dyn std::error::Error>> {
    let args = match args() {
        Ok(a) => a,
        Err(e) => {
            eprintln!(
                "nip77-share: {e}\nusage: gates/nip77-share/run [--out DIR] [--minutes N] [--feed URL]... [--urls FILE] [--limit N]"
            );
            std::process::exit(2);
        }
    };
    // The provider of rustls 0.23; a second install in one process is an error that changes nothing.
    #[allow(deprecated)]
    let _ = rustls::crypto::ring::default_provider().install_default();
    let begin = Instant::now();
    std::fs::create_dir_all(&args.out)?;
    let mut feed = Feed::default();
    let mut head = String::new();
    if let Some(file) = &args.urls {
        for line in std::fs::read_to_string(file)?
            .lines()
            .filter(|l| !l.trim().is_empty())
        {
            match normalize(line) {
                Ok(target) => drop(feed.cands.insert(
                    target.url.clone(),
                    Candidate {
                        target,
                        feed_at: 0,
                        nips: None,
                        family: None,
                    },
                )),
                Err(why) => drop(feed.skipped.insert(line.to_owned(), why)),
            }
        }
    } else {
        // The feed relays are read at once: they hold much the same events, and each is slow.
        let merged = Arc::new(StdMutex::new(feed));
        let mut reads = tokio::task::JoinSet::new();
        for url in args.feeds.clone() {
            let merged = merged.clone();
            reads.spawn(async move {
                let read = read_feed(&url, &merged).await;
                (url, read)
            });
        }
        let mut lines = Vec::new();
        while let Some(joined) = reads.join_next().await {
            lines.push(match joined {
                Ok((url, Ok((events, pages)))) => {
                    format!("feed {url} events {events} pages {pages}\n")
                }
                Ok((url, Err(e))) => format!("feed {url} failed {e}\n"),
                Err(_) => "feed task failed\n".to_owned(),
            });
        }
        lines.sort();
        head += &lines.concat();
        feed = std::mem::take(&mut *merged.lock().unwrap_or_else(PoisonError::into_inner));
        head += &format!(
            "feed events {} monitors {} seconds {}\n",
            feed.seen.len(),
            feed.monitors.len(),
            begin.elapsed().as_secs()
        );
    }
    let Feed { cands, skipped, .. } = feed;
    let mut why: BTreeMap<String, u64> = BTreeMap::new();
    for w in skipped.values() {
        *why.entry((*w).to_owned()).or_insert(0) += 1;
    }
    let tagged = cands.values().filter(|c| c.nips.is_some()).count();
    let declared = cands
        .values()
        .filter(|c| c.nips.is_some_and(|(_, d)| d))
        .count();
    head += &format!(
        "urls {} skipped {} ({}); with N tags {tagged} declare 77 {declared} ({})\n",
        cands.len(),
        skipped.len(),
        top(&why, 5),
        share(declared as u64, tagged as u64)
    );
    let mut list: Vec<Candidate> = cands.into_values().collect();
    list.sort_by(|a, b| a.target.url.cmp(&b.target.url));
    list.truncate(args.limit);
    let windows = windows(now());
    head += &format!(
        "windows month {}..{} hour {}..{}\n",
        windows.month_since, windows.month_until, windows.since, windows.until
    );
    eprint!("{head}");
    let shared = Arc::new(Shared {
        windows,
        deadline: begin + Duration::from_secs(args.minutes * 60),
        resolvers: Semaphore::new(RESOLVERS),
        sockets: Arc::new(Semaphore::new(SOCKETS)),
        per_address: Mutex::new(HashMap::new()),
    });
    let mut tasks = tokio::task::JoinSet::new();
    for c in list {
        tasks.spawn(probe(c, shared.clone()));
    }
    let mut file = std::io::BufWriter::new(std::fs::File::create(format!(
        "{}/results.jsonl",
        args.out
    ))?);
    let mut rows = Vec::new();
    while let Some(joined) = tasks.join_next().await {
        // A task that failed is one relay with no row; the summary counts the rows it has.
        let Ok(row) = joined else {
            eprintln!("one relay task failed");
            continue;
        };
        writeln!(file, "{}", row_json(&row))?;
        rows.push(row);
        if rows.len() % 200 == 0 {
            file.flush()?;
            eprintln!(
                "{} relays done, {} s",
                rows.len(),
                begin.elapsed().as_secs()
            );
        }
    }
    file.flush()?;
    let text = format!(
        "{head}{}seconds {}\nresults {}/results.jsonl\n",
        summary(&rows),
        begin.elapsed().as_secs(),
        args.out
    );
    std::fs::write(format!("{}/summary.txt", args.out), &text)?;
    print!("{text}");
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The windows against the calendar: 2026-12-13T15:00:00Z is 1797174000 (`date -u -d @1797174000`).
    #[test]
    fn windows_are_the_last_full_month_and_the_hour_before_five_minutes_ago() {
        let w = windows(1_797_174_000);
        assert_eq!(
            (w.month_since, w.month_until),
            (1_793_491_200, 1_796_083_199)
        );
        assert_eq!((w.since, w.until), (1_797_170_100, 1_797_173_700));
        // In January the last full month is December of the year before: 2027-01-15T00:00:00Z.
        let w = windows(1_799_971_200);
        assert_eq!(
            (w.month_since, w.month_until),
            (1_796_083_200, 1_798_761_599)
        );
    }

    #[test]
    fn a_url_has_one_form_and_a_refused_one_names_why() {
        let url = |d: &str| normalize(d).map(|t| t.url);
        assert_eq!(
            url("WSS://Relay.Example.com:443/"),
            Ok("wss://relay.example.com".to_owned())
        );
        assert_eq!(
            url("ws://relay.example.com:8080/Inbox/"),
            Ok("ws://relay.example.com:8080/Inbox".to_owned())
        );
        assert_eq!(url("https://relay.example.com"), Err("bad_url"));
        assert_eq!(url("wss://user@relay.example.com"), Err("bad_url"));
        assert_eq!(url("wss://relay.example.com/?key=1"), Err("bad_url"));
        assert_eq!(url("wss://abcdefghijklmnop.onion"), Err("overlay"));
        assert_eq!(
            url("wss://relay.example.com/0123456789abcdef0123456789abcdef"),
            Err("secret_path")
        );
    }

    #[test]
    fn only_public_addresses_are_dialed() {
        for a in [
            "127.0.0.1",
            "10.1.2.3",
            "192.168.1.1",
            "169.254.169.254",
            "100.64.0.1",
            "::1",
            "fd00::1",
            "::ffff:10.0.0.1",
        ] {
            assert!(!global(a.parse().unwrap()), "{a}");
        }
        for a in ["1.1.1.1", "142.132.206.70", "2606:4700::1111"] {
            assert!(global(a.parse().unwrap()), "{a}");
        }
    }

    #[test]
    fn relay_text_becomes_the_words_of_the_probe() {
        assert_eq!(
            notice_class("ERROR: bad msg: negentropy disabled"),
            "neg_disabled"
        );
        assert_eq!(
            notice_class("error: negentropy error: negentropy query missing elements"),
            "neg_old_protocol"
        );
        assert_eq!(
            notice_class("unknown message type: NEG-OPEN"),
            "unknown_message"
        );
        assert_eq!(notice_class("hello"), "other");
        assert_eq!(token("blocked: too many <b>records</b>"), "blocked");
        assert_eq!(detail("Bad\u{1b}[31m: x"), "bad__31m: x");
        assert_eq!(unhex("61ff").as_deref(), Some(&[0x61, 0xff][..]));
        assert_eq!(unhex("6"), None);
        assert_eq!(unhex("zz"), None);
    }

    /// An empty local set against the reference server: the reconciliation lists the whole remote set as needed,
    /// which is how the probe counts it, in one frame and in the 65 frames of 1,000,000 ids at the frame limit of
    /// strfry (500,000 B). The bytes are the `NEG-MSG` texts both ways, as the probe counts them.
    #[test]
    fn an_empty_local_set_lists_the_whole_remote_set() {
        for (size, frame_limit, frames) in [(3u32, 0u64, 1u32), (1_000_000, 500_000, 65)] {
            let mut ids: Vec<negentropy::Id> = (0..size)
                .map(|i| {
                    let mut id = [0u8; 32];
                    id[..4].copy_from_slice(&i.wrapping_mul(2_654_435_761).to_be_bytes());
                    id[28..].copy_from_slice(&i.to_be_bytes());
                    negentropy::Id::from_byte_array(id)
                })
                .collect();
            let mut remote = NegentropyStorageVector::new();
            for (i, id) in ids.iter().enumerate() {
                remote
                    .insert(1_700_000_000 + (i as u64 % 2_592_000), *id)
                    .unwrap();
            }
            remote.seal().unwrap();
            let mut server = Negentropy::owned(remote, frame_limit).unwrap();
            let mut local = NegentropyStorageVector::new();
            local.seal().unwrap();
            let mut client = Negentropy::owned(local, 0).unwrap();
            let (mut have, mut need) = (Vec::new(), Vec::new());
            let text = |m: &[u8]| json!(["NEG-MSG", "neg", hex(m)]).to_string().len() as u64;
            let (mut bytes, mut got) = (0u64, 0u32);
            let mut query = Some(client.initiate().unwrap());
            while let Some(q) = query {
                let answer = server.reconcile(&q).unwrap();
                bytes += text(&answer);
                got += 1;
                query = client
                    .reconcile_with_ids(&answer, &mut have, &mut need)
                    .unwrap();
                bytes += query.as_deref().map_or(0, text);
            }
            need.sort_by_key(|id| id.to_bytes());
            ids.sort_by_key(|id| id.to_bytes());
            assert!(have.is_empty());
            assert!(
                need == ids,
                "{size} ids: the needed ids are not the remote set"
            );
            assert_eq!(got, frames, "{size} ids: frames of the server");
            let per_id = bytes as f64 / f64::from(size);
            println!(
                "{size} ids, frame limit {frame_limit}: {got} frames, {bytes} B, {per_id:.3} B per id"
            );
            assert!(size < 1_000 || (64.0..64.1).contains(&per_id), "{per_id}");
        }
    }
}
