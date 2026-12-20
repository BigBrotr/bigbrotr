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
//! alone on a second connection: the `COUNT`s must not decide the answer to `NEG-OPEN`.
//!
//! The network of the host must not decide the result either. The probe dials the IPv6 address of a relay first
//! and its IPv4 address when that fails at TCP. Every new IPv4 connection of the probe (a relay open, a feed
//! relay, a control connect, the canary) takes a slot of one pace, 0.1 s or more after the one before (`OPEN_GAP`:
//! the IPv4 path of the development host refuses a burst with ICMP unreachable; `DECISIONS.md`, "A probe of live
//! relays"). A canary connect every 15 s says whether IPv4 connections open at all: while it fails the
//! IPv4 relay opens wait, take their turn only after it, and their gap doubles. An IPv4 open that ends in ICMP unreachable, or fails at TCP while the canary fails, is tried
//! again, up to three times in all. Before a failure at TCP becomes the relay's outcome, one control connect to
//! the canary address follows it at once; when that fails, or the canary failed at the last try, the relay counts
//! as `path_failed`. HTTP 5xx or an I/O error gets one more try. A lookup with no answer (`dns_failed`,
//! `dns_timeout`) gets three tries. With over 5% of the relays not measured (`not_reached`, `path_failed`, the
//! lookups with no answer), the run prints `NOT VALID` and exits 1.
//!
//! Limits: at most 4 connections per address, 10 s to open, 30 s for each answer, two hours in all; the relays
//! that the feed saw last are asked first. The feed events are not verified: a false `d` tag adds one candidate
//! URL and nothing else. Relay text (a `NEG-ERR` reason, a `NOTICE`) is data: only its start, cut to a small
//! alphabet, is kept, and the summary prints only words of the probe.

use std::collections::{BTreeMap, HashMap, HashSet};
use std::io::Write as _;
use std::net::{IpAddr, SocketAddr};
use std::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, Ordering};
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
/// The time between two new IPv4 connections, all relays together (`--open-gap-ms`): 10 a second, the budget of the
/// development host (`DECISIONS.md`, "A probe of live relays"; its IPv4 path took 50 a second). Its IPv6 path took
/// 20 a second for 40 s (measured 2026-12-13).
const OPEN_GAP: Duration = Duration::from_millis(100);
const OPEN_GAP_V6: Duration = Duration::from_millis(100);
/// The address of the canary: a public resolver that answers on 443 from everywhere, over IPv4.
const CANARY: ([u8; 4], u16) = ([1, 1, 1, 1], 443);
const CANARY_EVERY: Duration = Duration::from_secs(15);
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
    /// The failure of the open over IPv6, when the IPv4 address was tried after it.
    v6_failed: Option<String>,
    /// The failure of the first open, when a second one was tried.
    first_open: Option<String>,
    connected: bool,
    answers: Answers,
}

struct Shared {
    windows: Windows,
    deadline: Instant,
    resolvers: Semaphore,
    /// The sockets of the probe, over IPv6 and over IPv4: the slow IPv4 opens do not hold back the IPv6 ones.
    sockets: [Arc<Semaphore>; 2],
    per_address: Mutex<HashMap<IpAddr, Arc<Semaphore>>>,
    /// The time between two IPv4 relay opens at the start, and the time now (the canary moves it).
    open_gap: Duration,
    open_gap_ms: AtomicU64,
    /// The instant of the next free open over IPv6.
    next_v6: Mutex<Instant>,
    ipv4: Arc<Pace4>,
    canary_addr: SocketAddr,
    canary: Canary,
}

/// The one pace of all new IPv4 connections of the probe. The relay opens queue for it one at a time (`opens`), so
/// a connect that is no relay open (a control, the canary) waits at most for the open that holds the next slot.
#[derive(Default)]
struct Pace4 {
    opens: Mutex<()>,
    slots: Mutex<Slots>,
}

/// The starts of the pace: the last one, how many, and the closest two (the summary prints them).
#[derive(Default)]
struct Slots {
    last: Option<Instant>,
    starts: u32,
    closest: Option<Duration>,
}

impl Slots {
    /// The instant of the next slot at `gap`: now, or `gap` after the last start.
    fn due(&self, gap: Duration) -> Instant {
        let now = Instant::now();
        self.last.map_or(now, |l| (l + gap).max(now))
    }

    fn start(&mut self) {
        let now = Instant::now();
        if let Some(l) = self.last {
            self.closest = Some(self.closest.map_or(now - l, |c| c.min(now - l)));
        }
        self.last = Some(now);
        self.starts += 1;
    }
}

impl Pace4 {
    /// The next slot at `gap`, ahead of the relay opens that wait for theirs: for a connect that is no relay open.
    async fn next(&self, gap: Duration) {
        let mut slots = self.slots.lock().await;
        tokio::time::sleep_until(slots.due(gap)).await;
        slots.start();
    }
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

/// The addresses to dial, in order: the first public IPv6 address, then the first public IPv4 one. IPv6 comes
/// first because the IPv4 path of the development host takes few new connections (`OPEN_GAP`).
async fn resolve(t: &Target) -> Result<Vec<SocketAddr>, String> {
    let found = timeout(
        OPEN_TIMEOUT,
        tokio::net::lookup_host((t.host.as_str(), t.port)),
    )
    .await;
    let all: Vec<SocketAddr> = match found {
        Err(_) => return Err("dns_timeout".to_owned()),
        Ok(Err(e)) => return Err(dns_error(&e.to_string()).to_owned()),
        Ok(Ok(a)) => a.collect(),
    };
    let first = |v4: bool| {
        all.iter()
            .copied()
            .find(|a| a.is_ipv4() == v4 && global(a.ip()))
    };
    let addrs: Vec<SocketAddr> = [first(false), first(true)].into_iter().flatten().collect();
    match (addrs.is_empty(), all.is_empty()) {
        (false, _) => Ok(addrs),
        (true, false) => Err("guarded".to_owned()),
        (true, true) => Err("dns".to_owned()),
    }
}

/// Why a lookup failed: `dns` when a name server answered that the name has no address (the relay's outcome),
/// `dns_failed` for any other failure, which this host or its resolver can cause (`SERVFAIL`, no answer). The
/// standard library gives only the text of `gai_strerror`; these are the glibc texts of `EAI_NONAME` and
/// `EAI_NODATA`.
fn dns_error(text: &str) -> &'static str {
    let no_name = [
        "Name or service not known",
        "No address associated with hostname",
    ];
    if no_name.iter().any(|n| text.contains(n)) {
        "dns"
    } else {
        "dns_failed"
    }
}

/// A lookup failure that says nothing about the relay.
fn dns_unclear(e: &str) -> bool {
    e == "dns_failed" || e == "dns_timeout"
}

/// Why a TCP connect failed. The cause can be this host (no free file, no free port), so the name says it.
fn tcp_error(e: &std::io::Error) -> String {
    use std::io::ErrorKind as Kind;
    match e.kind() {
        Kind::ConnectionRefused => "tcp_refused".to_owned(),
        Kind::ConnectionReset | Kind::ConnectionAborted => "tcp_reset".to_owned(),
        Kind::HostUnreachable | Kind::NetworkUnreachable => "tcp_unreachable".to_owned(),
        Kind::TimedOut => "tcp_timeout".to_owned(),
        _ => e
            .raw_os_error()
            .map_or("tcp_other".to_owned(), |n| format!("tcp_os_{n}")),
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
        let tcp = TcpStream::connect(addr).await.map_err(|e| tcp_error(&e))?;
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
    let sockets = shared.sockets[usize::from(addr.is_ipv4())].clone();
    let socket = sockets.acquire_owned().await.map_err(closed)?;
    if Instant::now() >= shared.deadline {
        return Err("not_reached".to_owned());
    }
    Ok((paced_open(t, addr, shared).await?, [address, socket]))
}

/// An open in its turn: the opens of one address family start a gap apart, and an IPv4 open waits while the canary
/// fails. A burst of new IPv4 connections makes the network of the host refuse them all (measured on the
/// development host: ICMP unreachable for relays that serve), and that would count as relays that are down.
async fn paced_open(t: &Target, addr: SocketAddr, shared: &Shared) -> Result<Ws, String> {
    turn(shared, addr.is_ipv4()).await?;
    open(t, addr).await
}

/// The wait for one open: it ends at a slot of its own, a gap after the slot before. An IPv4 open takes its slot
/// of the IPv4 pace only while the canary passes, and waits for a new one when the canary failed by the time its
/// slot came: a slot taken before an outage would come due together with all the others at its end, as one
/// burst. No slot is taken at or after the deadline, so the opens do not start at once there either.
async fn turn(shared: &Shared, v4: bool) -> Result<(), String> {
    if !v4 {
        let at = {
            let mut next = shared.next_v6.lock().await;
            let at = (*next).max(Instant::now());
            *next = at + OPEN_GAP_V6;
            at
        };
        if at >= shared.deadline {
            return Err("not_reached".to_owned());
        }
        tokio::time::sleep_until(at).await;
        return Ok(());
    }
    let failing = || shared.canary.failing.load(Ordering::Relaxed);
    let _queue = shared.ipv4.opens.lock().await;
    loop {
        while failing() {
            if Instant::now() >= shared.deadline {
                return Err("not_reached".to_owned());
            }
            tokio::time::sleep(Duration::from_secs(1)).await;
        }
        let mut slots = shared.ipv4.slots.lock().await;
        let at = slots.due(Duration::from_millis(
            shared.open_gap_ms.load(Ordering::Relaxed),
        ));
        if at >= shared.deadline {
            return Err("not_reached".to_owned());
        }
        tokio::time::sleep_until(at).await;
        if !failing() {
            slots.start();
            return Ok(());
        }
    }
}

/// What the canary saw: a TCP connect to a well-known IPv4 address every `CANARY_EVERY`, for as long as the relays
/// are asked. It says whether this host could open IPv4 connections at all.
#[derive(Default)]
struct Canary {
    passed: AtomicU32,
    failed: AtomicU32,
    failing: AtomicBool,
    last_failed: StdMutex<Option<Instant>>,
    /// The control connects of the relays, and how many of them failed.
    controls: AtomicU32,
    controls_failed: AtomicU32,
}

/// One TCP connect to the canary address, in the next slot of the IPv4 pace at the start gap.
async fn canary_connects(shared: &Shared) -> bool {
    shared.ipv4.next(shared.open_gap).await;
    matches!(
        timeout(OPEN_TIMEOUT, TcpStream::connect(shared.canary_addr)).await,
        Ok(Ok(_))
    )
}

/// A control connect right after a relay failed at TCP over IPv4: whether this host opens IPv4 connections at
/// that moment. The canary connects only every `CANARY_EVERY`, and between two of them other processes of the
/// host can take the IPv4 path; a refusal of the path reaches a connect a few milliseconds later too. It takes the
/// next slot of the IPv4 pace, before the relay opens that wait.
async fn control(shared: &Shared) -> bool {
    let ok = canary_connects(shared).await;
    let c = &shared.canary;
    c.controls.fetch_add(1, Ordering::Relaxed);
    if !ok {
        c.controls_failed.fetch_add(1, Ordering::Relaxed);
        *c.last_failed.lock().unwrap_or_else(PoisonError::into_inner) = Some(Instant::now());
    }
    ok
}

impl Canary {
    /// Whether a connect of the canary failed at `since` or later.
    fn failed_since(&self, since: Instant) -> bool {
        self.last_failed
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .is_some_and(|t| t >= since)
    }
}

/// The canary, and the pace of the IPv4 opens with it: a failed connect doubles the gap (at most 16 times the
/// start value), a passed one takes a fifth of the way back.
async fn canary(shared: Arc<Shared>) {
    let (c, base) = (&shared.canary, shared.open_gap.as_millis() as u64);
    loop {
        let ok = canary_connects(&shared).await;
        let gap = shared.open_gap_ms.load(Ordering::Relaxed);
        if ok {
            c.passed.fetch_add(1, Ordering::Relaxed);
            shared
                .open_gap_ms
                .store(base.max(gap - (gap - base) / 5), Ordering::Relaxed);
        } else {
            c.failed.fetch_add(1, Ordering::Relaxed);
            *c.last_failed.lock().unwrap_or_else(PoisonError::into_inner) = Some(Instant::now());
            shared
                .open_gap_ms
                .store((gap * 2).min(base * 16), Ordering::Relaxed);
        }
        c.failing.store(!ok, Ordering::Relaxed);
        tokio::time::sleep(CANARY_EVERY).await;
    }
}

/// The failures of an open that say nothing about the relay while the path of this host is bad.
fn at_tcp(e: &str) -> bool {
    e == "open_timeout" || e.starts_with("tcp_")
}

/// Whether a failed open can pass on another try, so that one failure does not make a relay that serves count as
/// one that does not: a failure at TCP on IPv4 (the bad path of this host), HTTP 5xx or an I/O error (a full
/// proxy).
fn can_pass(e: &str, v4: bool) -> bool {
    (at_tcp(e) && v4) || e.starts_with("http_5") || e == "io"
}

/// What follows the failed try number `tries` of an open, after its wait.
#[derive(Debug, PartialEq)]
enum Next {
    /// The failure is the outcome of the relay.
    Keep,
    /// The relay is not measured: the canary still failed at its last try.
    PathFailed,
    Again,
}

/// A failure at TCP on IPv4 gets up to three tries in all: always for ICMP unreachable, which is what the bad
/// path of this host answers, also between two connects of the canary; for another failure only while the path
/// was bad (`bad_path`: the canary failed around it, or the control connect right after it failed). HTTP 5xx or
/// an I/O error gets two tries. `tries` is `u32::MAX` when no time is left for another try.
fn next_try(e: &str, v4: bool, bad_path: bool, tries: u32) -> Next {
    let path = at_tcp(e) && v4;
    if path && !bad_path && e != "tcp_unreachable" {
        Next::Keep
    } else if tries < if path { 3 } else { 2 } {
        Next::Again
    } else if bad_path {
        Next::PathFailed
    } else {
        Next::Keep
    }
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
        v6_failed: None,
        first_open: None,
        connected: false,
        answers: Answers::default(),
    };
    // A lookup that failed with no answer that the name has no address is tried again, three tries in all, 20 s
    // apart; when it still fails the relay is not measured.
    let mut resolved = Err(String::new());
    for tries in 1..=3 {
        if tries > 1 {
            if Instant::now() + RETRY_WAIT >= shared.deadline {
                break;
            }
            tokio::time::sleep(RETRY_WAIT).await;
        }
        resolved = {
            let _permit = shared.resolvers.acquire().await;
            resolve(&c.target).await
        };
        if !matches!(&resolved, Err(e) if dns_unclear(e)) {
            break;
        }
    }
    let addrs = match resolved {
        Ok(a) => a,
        Err(e) => {
            row.answers.outcome = e;
            return row;
        }
    };
    let mut addr = addrs[0];
    let mut dialed = dial(&c.target, addr, &shared).await;
    // A host whose IPv6 address does not answer is asked on its IPv4 address.
    if let (Err(e), Some(v4)) = (&dialed, addrs.get(1))
        && at_tcp(e)
    {
        row.v6_failed = Some(e.clone());
        addr = *v4;
        dialed = dial(&c.target, addr, &shared).await;
    }
    row.ip = Some(addr.ip());
    let mut tries = 1;
    while let Err(e) = &dialed {
        let v4 = addr.is_ipv4();
        if !can_pass(e, v4) {
            break;
        }
        let failed_at = Instant::now();
        let tries_now = if failed_at + RETRY_WAIT >= shared.deadline {
            u32::MAX
        } else {
            tries
        };
        let path = at_tcp(e) && v4;
        // The last connect of the canary before the failure, or the one in progress.
        let mut bad_path = path
            && shared
                .canary
                .failed_since(failed_at - OPEN_TIMEOUT - CANARY_EVERY);
        // A failure that would be the relay's outcome gets a control connect first: so a refusal by this host that
        // the canary did not see is not counted as a relay that is down. A relay that is down gets one control.
        if path && !bad_path && next_try(e, v4, false, tries_now) == Next::Keep {
            bad_path = !control(&shared).await;
        }
        match next_try(e, v4, bad_path, tries_now) {
            Next::Keep => break,
            Next::PathFailed => {
                dialed = Err("path_failed".to_owned());
                break;
            }
            Next::Again => {
                row.first_open.get_or_insert(e.clone());
                tries += 1;
                tokio::time::sleep(RETRY_WAIT).await;
                dialed = dial(&c.target, addr, &shared).await;
            }
        }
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
        && let Ok(mut second) = paced_open(&c.target, addr, &shared).await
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

/// All kind 30166 events of one feed relay, newest first, by pages of `until`: the events and the pages read. Its
/// open over IPv4 takes a slot of the IPv4 pace.
async fn read_feed(url: &str, feed: &StdMutex<Feed>, ipv4: &Pace4) -> Result<(u64, u32), String> {
    let target = normalize(url).map_err(str::to_owned)?;
    let addr = resolve(&target).await?[0];
    if addr.is_ipv4() {
        ipv4.next(OPEN_GAP).await;
    }
    let mut ws = open(&target, addr).await?;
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
        "ip": r.ip.map(|i| i.to_string()), "v6_failed": r.v6_failed, "first_open": r.first_open, "connected": r.connected, "outcome": a.outcome,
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

/// A relay that the probe asked, or tried to: not one that the hour, the path of this host or a lookup with no
/// answer kept it from.
fn measured(r: &Row) -> bool {
    !matches!(r.answers.outcome.as_str(), "not_reached" | "path_failed")
        && !dns_unclear(&r.answers.outcome)
}

fn complete(r: &Row) -> bool {
    r.answers.outcome == "complete"
}

fn summary(rows: &[Row]) -> String {
    let reached: Vec<&Row> = rows.iter().filter(|r| measured(r)).collect();
    let connected: Vec<&Row> = reached.iter().copied().filter(|r| r.connected).collect();
    let done: Vec<&Row> = connected.iter().copied().filter(|r| complete(r)).collect();
    let mut out = format!("relays {} complete {}\n", reached.len(), done.len());
    out += &format!(
        "connected {} f_connected {} f_all {} not_reached {} path_failed {} dns_unclear {}\n",
        connected.len(),
        share(done.len() as u64, connected.len() as u64),
        share(done.len() as u64, reached.len() as u64),
        rows.iter()
            .filter(|r| r.answers.outcome == "not_reached")
            .count(),
        rows.iter()
            .filter(|r| r.answers.outcome == "path_failed")
            .count(),
        rows.iter()
            .filter(|r| dns_unclear(&r.answers.outcome))
            .count()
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
    let over = |rs: &[&Row], v6: bool| {
        rs.iter()
            .filter(|r| r.ip.is_some_and(|i| i.is_ipv6() == v6))
            .count()
    };
    let fallback: Vec<&Row> = reached
        .iter()
        .copied()
        .filter(|r| r.v6_failed.is_some())
        .collect();
    out += &format!(
        "addresses: IPv6 {} (connected {}), IPv4 {} (connected {}); IPv4 after a failure at TCP on IPv6 {} (connected {})\n",
        over(&reached, true),
        over(&connected, true),
        over(&reached, false),
        over(&connected, false),
        fallback.len(),
        fallback.iter().filter(|r| r.connected).count()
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
    open_gap: Duration,
}

fn args() -> Result<Args, String> {
    let scratch = std::env::var("BB_SCRATCH").unwrap_or("/work/scratch".to_owned());
    let mut a = Args {
        out: format!("{scratch}/gates/nip77-share/{}", now()),
        minutes: 120,
        feeds: Vec::new(),
        urls: None,
        limit: usize::MAX,
        open_gap: OPEN_GAP,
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
            "--open-gap-ms" => {
                a.open_gap = Duration::from_millis(
                    value.parse().map_err(|_| "--open-gap-ms: not a number")?,
                );
                // DECISIONS.md, "A probe of live relays": at most 10 new IPv4 connections a second.
                if a.open_gap < OPEN_GAP {
                    return Err(format!("--open-gap-ms: {} or more", OPEN_GAP.as_millis()));
                }
            }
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
                "nip77-share: {e}\nusage: gates/nip77-share/run [--out DIR] [--minutes N] [--feed URL]... [--urls FILE] [--limit N] [--open-gap-ms N]"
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
    let ipv4 = Arc::new(Pace4::default());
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
            let (merged, ipv4) = (merged.clone(), ipv4.clone());
            reads.spawn(async move {
                let read = read_feed(&url, &merged, &ipv4).await;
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
    // The relays that the feed saw last come first: when the hour ends, the ones not reached are the oldest.
    list.sort_by(|a, b| {
        b.feed_at
            .cmp(&a.feed_at)
            .then(a.target.url.cmp(&b.target.url))
    });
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
        sockets: [(); 2].map(|()| Arc::new(Semaphore::new(SOCKETS))),
        per_address: Mutex::new(HashMap::new()),
        open_gap: args.open_gap,
        open_gap_ms: AtomicU64::new(args.open_gap.as_millis() as u64),
        next_v6: Mutex::new(Instant::now()),
        ipv4,
        canary_addr: SocketAddr::from(CANARY),
        canary: Canary::default(),
    });
    let canary_task = tokio::spawn(canary(shared.clone()));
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
    canary_task.abort();
    let passed = shared.canary.passed.load(Ordering::Relaxed);
    let failed = shared.canary.failed.load(Ordering::Relaxed);
    // The result stands when at most 5% of the relays are not measured.
    let valid = rows.iter().filter(|r| !measured(r)).count() * 20 <= rows.len();
    let (starts, closest) = {
        let slots = shared.ipv4.slots.lock().await;
        (slots.starts, slots.closest)
    };
    let text = format!(
        "{head}{}canary {passed} of {} TCP connects to {} passed, IPv4 open gap at the end {} ms; control connects {} failed {}\nIPv4 connects {starts}, the closest two {} ms apart\n{}seconds {}\nresults {}/results.jsonl\n",
        summary(&rows),
        passed + failed,
        shared.canary_addr,
        shared.open_gap_ms.load(Ordering::Relaxed),
        shared.canary.controls.load(Ordering::Relaxed),
        shared.canary.controls_failed.load(Ordering::Relaxed),
        closest.map_or("-".to_owned(), |c| c.as_millis().to_string()),
        if valid {
            ""
        } else {
            "NOT VALID: over 5% of the relays were not measured\n"
        },
        begin.elapsed().as_secs(),
        args.out
    );
    std::fs::write(format!("{}/summary.txt", args.out), &text)?;
    print!("{text}");
    if !valid {
        std::process::exit(1);
    }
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
    fn a_failed_open_is_tried_again_only_when_it_can_pass() {
        assert!(can_pass("tcp_unreachable", true) && can_pass("open_timeout", true));
        assert!(can_pass("http_503", false) && can_pass("io", false));
        assert!(
            !can_pass("tcp_unreachable", false)
                && !can_pass("tls", true)
                && !can_pass("http_404", true)
        );
        assert!(!can_pass("not_reached", true) && !can_pass("dns", true));
        // ICMP unreachable on IPv4: three tries, then the relay is down, or not measured while the canary fails.
        assert_eq!(next_try("tcp_unreachable", true, false, 1), Next::Again);
        assert_eq!(next_try("tcp_unreachable", true, false, 2), Next::Again);
        assert_eq!(next_try("tcp_unreachable", true, false, 3), Next::Keep);
        assert_eq!(next_try("tcp_unreachable", true, true, 3), Next::PathFailed);
        // Another failure at TCP: tried again only while the canary fails.
        assert_eq!(next_try("open_timeout", true, false, 1), Next::Keep);
        assert_eq!(next_try("open_timeout", true, true, 1), Next::Again);
        assert_eq!(next_try("open_timeout", true, true, 3), Next::PathFailed);
        // A full proxy: one more try, on either address family.
        assert_eq!(next_try("http_503", false, false, 1), Next::Again);
        assert_eq!(next_try("http_503", true, false, 2), Next::Keep);
        assert_eq!(next_try("io", false, false, 2), Next::Keep);
        // No time left for another try: the failure is decided now.
        assert_eq!(
            next_try("tcp_unreachable", true, false, u32::MAX),
            Next::Keep
        );
        assert_eq!(
            next_try("tcp_unreachable", true, true, u32::MAX),
            Next::PathFailed
        );
        assert_eq!(next_try("http_503", false, false, u32::MAX), Next::Keep);
    }

    fn shared(deadline: Duration) -> Arc<Shared> {
        Arc::new(Shared {
            windows: windows(1_797_174_000),
            deadline: Instant::now() + deadline,
            resolvers: Semaphore::new(RESOLVERS),
            sockets: [(); 2].map(|()| Arc::new(Semaphore::new(SOCKETS))),
            per_address: Mutex::new(HashMap::new()),
            open_gap: OPEN_GAP,
            open_gap_ms: AtomicU64::new(OPEN_GAP.as_millis() as u64),
            next_v6: Mutex::new(Instant::now()),
            ipv4: Arc::new(Pace4::default()),
            canary_addr: SocketAddr::from(CANARY),
            canary: Canary::default(),
        })
    }

    /// The failing input of the review of round 1: 50 IPv4 opens wait through an outage of 180 s, and the run
    /// ends 30 gaps after it. After the outage they start one gap apart, as before it (the time of the test is
    /// tokio's paused clock), and no open starts at the deadline.
    #[tokio::test(start_paused = true)]
    async fn the_ipv4_opens_keep_their_gap_after_an_outage_and_at_the_deadline() {
        let deadline = Duration::from_secs(180) + 30 * OPEN_GAP;
        let s = shared(deadline);
        let start = Instant::now();
        s.canary.failing.store(true, Ordering::Relaxed);
        let mut tasks = tokio::task::JoinSet::new();
        for _ in 0..50 {
            let s = s.clone();
            tasks.spawn(async move { turn(&s, true).await.map(|()| Instant::now()) });
        }
        // An IPv6 open does not wait for the canary of IPv4.
        assert_eq!(turn(&s, false).await, Ok(()));
        assert_eq!(Instant::now(), start);
        tokio::time::sleep(Duration::from_secs(180)).await;
        s.canary.failing.store(false, Ordering::Relaxed);
        let mut opened = Vec::new();
        while let Some(joined) = tasks.join_next().await {
            match joined.unwrap() {
                Ok(at) => opened.push(at - start),
                Err(e) => assert_eq!(e, "not_reached"),
            }
        }
        opened.sort();
        // The canary is looked at once a second: the first open comes at 180 s or 181 s.
        assert!(opened.len() >= 20 && opened.len() < 50, "{} opens", opened.len());
        assert!(opened[0] >= Duration::from_secs(180), "{opened:?}");
        assert!(*opened.last().unwrap() < deadline, "{opened:?}");
        for pair in opened.windows(2) {
            assert!(pair[1] - pair[0] >= OPEN_GAP, "{opened:?}");
        }
    }

    /// An open whose slot comes while the canary fails takes a new slot after the outage, at the gap then.
    #[tokio::test(start_paused = true)]
    async fn a_slot_that_comes_in_an_outage_is_taken_again() {
        let s = shared(Duration::from_secs(600));
        let start = Instant::now();
        s.ipv4.slots.lock().await.last = Some(start + Duration::from_secs(9));
        let waiter = {
            let s = s.clone();
            tokio::spawn(async move { turn(&s, true).await.map(|()| Instant::now() - start) })
        };
        tokio::time::sleep(Duration::from_secs(5)).await;
        s.canary.failing.store(true, Ordering::Relaxed);
        s.open_gap_ms.store(4000, Ordering::Relaxed);
        tokio::time::sleep(Duration::from_secs(100)).await;
        s.canary.failing.store(false, Ordering::Relaxed);
        let at = waiter.await.unwrap().unwrap();
        // Its first slot (10 s) fell in the outage; the second is the first free one after it.
        assert!(
            at >= Duration::from_secs(105) && at <= Duration::from_secs(106),
            "{at:?}"
        );
        turn(&s, true).await.unwrap();
        assert_eq!(Instant::now() - start, at + Duration::from_secs(4));
    }

    /// The row "A probe of live relays" of DECISIONS.md: every new IPv4 connection of the probe takes a slot of
    /// one pace. 5 relay opens wait; 3 controls and the canary (a local listener stands for 1.1.1.1:443) connect
    /// beside them. The pace counts every start and the closest two (the source of truth is tokio's paused clock),
    /// and the first control, asked while the 5 opens wait, takes the slot between the first and the second open.
    #[tokio::test(start_paused = true)]
    async fn every_ipv4_connect_takes_a_slot_and_a_control_comes_before_the_opens_that_wait() {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let mut s = shared(Duration::from_secs(600));
        Arc::get_mut(&mut s).unwrap().canary_addr = listener.local_addr().unwrap();
        let start = Instant::now();
        // A connect started at 0 s: all 5 opens wait for a slot.
        s.ipv4.slots.lock().await.start();
        let mut opens = tokio::task::JoinSet::new();
        for _ in 0..5 {
            let s = s.clone();
            opens.spawn(async move { turn(&s, true).await.map(|()| Instant::now() - start) });
        }
        // The 5 opens queue in the order they were spawned; the first holds the slot at 0.1 s.
        tokio::task::yield_now().await;
        let mut controls = tokio::task::JoinSet::new();
        for _ in 0..3 {
            let s = s.clone();
            controls.spawn(async move { control(&s).await });
            tokio::task::yield_now().await;
        }
        let canary_task = tokio::spawn(canary(s.clone()));
        let mut opened = Vec::new();
        while let Some(joined) = opens.join_next().await {
            opened.push(joined.unwrap().unwrap());
        }
        while let Some(joined) = controls.join_next().await {
            assert!(joined.unwrap(), "the local listener takes the control");
        }
        // The second canary connect comes CANARY_EVERY after the first.
        while s.canary.passed.load(Ordering::Relaxed) < 2 {
            tokio::time::sleep(Duration::from_secs(1)).await;
        }
        canary_task.abort();
        opened.sort();
        let slots = s.ipv4.slots.lock().await;
        assert_eq!(
            slots.starts, 11,
            "the first start, 5 opens, 3 controls, 2 canary connects"
        );
        assert!(slots.closest.unwrap() >= OPEN_GAP, "{:?}", slots.closest);
        assert_eq!(opened[0], Duration::from_millis(100), "the gap of the row");
        assert!(opened[1] >= opened[0] + 2 * OPEN_GAP, "{opened:?}");
        assert_eq!(s.canary.controls.load(Ordering::Relaxed), 3);
    }

    #[tokio::test]
    async fn a_lookup_with_no_answer_is_not_a_relay_that_is_down() {
        assert_eq!(
            dns_error("failed to lookup address information: Name or service not known"),
            "dns"
        );
        assert_eq!(
            dns_error("failed to lookup address information: No address associated with hostname"),
            "dns"
        );
        assert_eq!(
            dns_error("failed to lookup address information: Temporary failure in name resolution"),
            "dns_failed"
        );
        // A name that has no address by RFC 6761: the resolver of this host answers so itself, with no network.
        let t = normalize("wss://relay.invalid").unwrap();
        assert_eq!(resolve(&t).await.err().as_deref(), Some("dns"));
        let row = |outcome: &str| Row {
            url: String::new(),
            feed_at: 0,
            declared: None,
            family: None,
            ip: None,
            v6_failed: None,
            first_open: None,
            connected: false,
            answers: Answers {
                outcome: outcome.to_owned(),
                ..Answers::default()
            },
        };
        let rows: Vec<Row> = [
            "dns",
            "dns_failed",
            "dns_timeout",
            "path_failed",
            "tcp_refused",
        ]
        .into_iter()
        .map(row)
        .collect();
        let text = summary(&rows);
        assert!(text.starts_with("relays 2 complete 0\n"), "{text}");
        assert!(text.contains("path_failed 1 dns_unclear 2\n"), "{text}");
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

    // Property: the build folder that `cargo test` makes here without CARGO_TARGET_DIR is ignored, so `git add -A`
    // cannot commit it. Source of truth: `git check-ignore`.
    #[test]
    fn the_build_folder_is_ignored() {
        let dir = std::path::Path::new(env!("CARGO_MANIFEST_DIR"));
        let status = std::process::Command::new("git")
            .arg("-C")
            .arg(dir)
            .args(["check-ignore", "-q", "target/debug/x"])
            .status()
            .expect("git runs");
        assert!(status.success());
    }
}
