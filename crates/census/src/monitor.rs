//! The checks of a relay and of its host (docs/spec/census.md#checks) and their `checks` rows
//! (docs/spec/census.md#check-result). `Check::row` maps what a dial, a read, a `GET`, a resolution or a handshake gave
//! to a row, pure; `Reader` reads the frames of the answer to the `REQ` of the check, pure. The I/O that feeds them is
//! `checks`; the rows of an address are `places`.
//!
//! Every text of a relay is read for its type, its subscription and its prefix. Only the message of a `CLOSED` is
//! stored, in `reason_text`, with its URLs and addresses replaced; no text of a relay is logged.

use std::collections::BTreeSet;
use std::net::{IpAddr, Ipv6Addr};

use bigbrotr_core::doc::CheckStatus;
use bigbrotr_core::refusal::{Closed, Refusal};
use bigbrotr_core::relay_state::CheckReason;
use bigbrotr_core::{RelayId, parse};
use bigbrotr_net::dial::{DialError, Kept, Outcomes, Phases, Tcp};
use bigbrotr_net::fetch::Fail;
use bigbrotr_net::msg::RelayMsg;
use bigbrotr_net::records::{Records, Unanswered};
use bigbrotr_net::refused::{self, Answer};
use bigbrotr_net::ssl::Handshake;
use bigbrotr_store::writer::{CheckKind, CheckRow, Family, Tcp as RowTcp, Verify};

use crate::nip11::{self, Bad};

/// The `method` of the census checks of this version (`census-v1`, docs/spec/census.md#check-result).
pub const METHOD: u8 = 1;
/// The subscription of the `read` check.
pub const SUB: &str = "census";
/// The largest message of a check socket: the start value of `max_event_size` and 1 KiB for the envelope
/// (docs/spec/collect.md#verification, step 5). A larger one is read past and dropped by the socket.
pub const MESSAGE_MAX: usize = 513 * 1024;
/// `reason_text` holds at most this many characters (docs/spec/census.md#check-result).
pub const REASON_TEXT_CHARS: usize = 200;
/// What a `reason_text` holds in place of a URL, and of an address (docs/spec/census.md#check-result).
pub const URL_MARK: &str = "<url>";
pub const ADDRESS_MARK: &str = "<address>";
/// The `reason_text` of a refused-class `NOTICE`: the text itself is never stored (docs/spec/census.md#refused).
pub const NOTICE_TEXT: &str = "NOTICE";

/// The relay a check is of (id 0 for a check of its host), its host, and the start of the check: the instant of its
/// count in the shared budget.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Subject {
    pub relay: RelayId,
    pub host: u32,
    pub at_ms: i64,
}

/// What a dial gave, as its `open` row stores it.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Open {
    /// `None`: the upgrade answered `101`.
    pub failure: Option<DialError>,
    pub phases: Phases,
    /// The settled TCP outcome of each family.
    pub families: Outcomes,
    /// The address that the dial reached, also when it failed after TCP connected (`dial::Failed::peer`); `None` when
    /// no TCP connection was made.
    pub peer: Option<IpAddr>,
    /// The source address of the connection, which only the vantage reads (`places`). No row holds it.
    pub local: Option<IpAddr>,
    /// The kept headers of an answer other than `101`, and the `Server` of a `101`.
    pub kept: Kept,
    /// The provider of the CDN range that holds `peer`.
    pub cdn: Option<String>,
    /// The sockets of this installation to relays of the host when the check started.
    pub host_sockets: u16,
}

/// What the read of the answer to the `REQ` gave.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Read {
    pub end: ReadEnd,
    /// From the `REQ` to the first `EVENT` of `SUB` or its `EOSE`.
    pub ms: Option<u32>,
    /// `EVENT`s of `SUB` before the end.
    pub events: u32,
    /// An `AUTH` challenge came on the socket.
    pub auth_challenge: bool,
}

impl Read {
    /// Whether the relay answered the `REQ`: `answered` of its `read` row.
    pub fn answered(&self) -> bool {
        let r = read_row(
            self,
            CheckRow::new(CheckKind::Read, 0, 0, 0, CheckStatus::Ok),
        );
        answered(r.status, r.reason, r.auth_challenge)
    }
}

/// How the read ended.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ReadEnd {
    /// `EOSE` of `SUB`.
    Eose,
    /// An `EVENT` of `SUB` came, and the read ended with no `EOSE`: the relay answered.
    Event,
    /// `CLOSED` of `SUB` before any `EVENT`, with its message and its NIP-01 params element: relay text.
    Closed {
        message: String,
        params: Option<String>,
    },
    /// A `NOTICE` of the refused class, with no other answer.
    RefusedNotice(Refusal),
    /// No answer and no `NOTICE` before the read timeout.
    Silent,
    /// Before an answer: the socket ended, a frame was no NIP-01 message, the `REQ` was not sent, or only `NOTICE`s
    /// outside the refused class came.
    Broken,
    /// The pause of the host began before the `REQ` went out: nothing was asked.
    Paused,
}

/// The answer to a `GET` of a NIP-11 document that is one.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Document {
    /// The time of the fetch, its redirects included.
    pub ms: u32,
    pub doc_norm: [u8; 32],
    /// The codes of the rules that the answer breaks (`nip11::conformance`).
    pub conformance: Vec<String>,
}

/// Why a NIP-11 `GET` gave no document. No part of it holds a byte of the answer.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum NoDocument {
    Fetch(Fail),
    /// Status 200, with a body that is no document.
    Body(Bad),
}

impl std::fmt::Display for NoDocument {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            NoDocument::Fetch(e) => e.fmt(f),
            NoDocument::Body(e) => e.fmt(f),
        }
    }
}

/// One check of a relay, as its row stores it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Check {
    Open(Open),
    /// The `read` on the socket of the `open`; `None` after a failed `open`.
    Read(Option<Read>),
    /// The `GET` of the NIP-11 document. The `doc` of its row is the version that `documents` chooses.
    Nip11(Result<Document, NoDocument>),
    /// The `Server` of the answer that made the `open`, empty when it had none; `None` after a failed `open`.
    Http(Option<String>),
    /// The records of the host name, and the time that they took.
    Dns(Records, u32),
    /// The handshake with a port of the host, and its certificate as `certificates::read` names it.
    Ssl(Result<Handshake, DialError>, Option<([u8; 32], Verify)>),
    /// A check that means nothing for the relay or its host.
    NotApplicable(CheckKind),
    /// The host of the relay is paused after a refused answer: the check of this type did not run
    /// (docs/spec/census.md#cadence).
    Paused(CheckKind),
}

impl Check {
    /// The `http` check of the relay that `open` dialled.
    pub fn http(open: &Open) -> Check {
        let answered = open.failure.is_none();
        Check::Http(answered.then(|| open.kept.server.clone().unwrap_or_default()))
    }

    /// The `checks` row of this check of `s`. The round and the monitor are those of the round that takes it.
    pub fn row(&self, s: Subject) -> CheckRow {
        let row = |kind, status| {
            let mut r = CheckRow::new(kind, s.host, s.relay.0, s.at_ms, status);
            r.method = METHOD;
            r
        };
        match self {
            Check::Open(o) => open_row(o, row(CheckKind::Open, CheckStatus::Ok)),
            Check::Read(None) => {
                let mut r = row(CheckKind::Read, CheckStatus::Skip);
                r.reason = Some(CheckReason::Dependency);
                r
            }
            Check::Read(Some(read)) => read_row(read, row(CheckKind::Read, CheckStatus::Ok)),
            Check::Nip11(got) => nip11_row(got, row(CheckKind::Nip11, CheckStatus::Ok)),
            Check::Http(None) => {
                let mut r = row(CheckKind::Http, CheckStatus::Skip);
                r.reason = Some(CheckReason::Dependency);
                r
            }
            Check::Http(Some(server)) => {
                let mut r = row(CheckKind::Http, CheckStatus::Ok);
                (r.http_status, r.server) = (Some(101), Some(server.clone()));
                r
            }
            Check::Dns(records, ms) => {
                let mut r = dns_row(records, row(CheckKind::Dns, CheckStatus::Ok));
                r.ms = Some(*ms);
                r
            }
            Check::Ssl(shaken, cert) => {
                ssl_row(shaken, *cert, row(CheckKind::Ssl, CheckStatus::Ok))
            }
            Check::NotApplicable(kind) => {
                let mut r = row(*kind, CheckStatus::Skip);
                r.reason = Some(CheckReason::NotApplicable);
                r
            }
            Check::Paused(kind) => {
                let mut r = row(*kind, CheckStatus::Skip);
                r.reason = Some(CheckReason::Monitor);
                r
            }
        }
    }
}

fn open_row(o: &Open, mut r: CheckRow) -> CheckRow {
    let p = o.phases;
    (r.ms, r.dns_ms, r.tcp_ms, r.tls_ms, r.upgrade_ms) =
        (p.ms, p.dns_ms, p.tcp_ms, p.tls_ms, p.upgrade_ms);
    r.tcp_v4 = o.families.v4.map(tcp);
    r.tcp_v6 = o.families.v6.map(tcp);
    (r.family, r.ip) = address(o.peer);
    r.cdn = o.cdn.clone().unwrap_or_default();
    r.host_sockets = o.host_sockets;
    let Some(e) = o.failure else {
        return r;
    };
    let (status, reason) = undialed(e);
    (r.status, r.reason) = (status, Some(reason));
    if let DialError::Http(status) = e {
        r.http_status = Some(status);
        r.retry_after.clone_from(&o.kept.retry_after);
        r.server.clone_from(&o.kept.server);
        r.cf_mitigated.clone_from(&o.kept.cf_mitigated);
        r.via.clone_from(&o.kept.via);
    }
    if r.status != CheckStatus::Skip {
        // Our own words: `DialError` names no URL and no address.
        r.reason_text = e.to_string();
    }
    r
}

/// The `family` and the `ip` of a row.
pub(crate) fn address(ip: Option<IpAddr>) -> (Option<Family>, Option<Ipv6Addr>) {
    match ip {
        None => (None, None),
        Some(IpAddr::V4(v4)) => (Some(Family::V4), Some(v4.to_ipv6_mapped())),
        Some(IpAddr::V6(v6)) => (Some(Family::V6), Some(v6)),
    }
}

/// A name with no answer of A, AAAA or NS fails the check, with `timeout` when the time ran out; `cname` and `ptr` stay
/// empty for a question with no answer, or one not asked (docs/spec/census.md#check-result).
fn dns_row(records: &Records, mut r: CheckRow) -> CheckRow {
    let Records {
        no_name,
        a,
        aaaa,
        cname,
        ns,
        ptr,
    } = records;
    let mut failed = Vec::new();
    let mut late = false;
    for (record, why) in [
        ("A", a.as_ref().err()),
        ("AAAA", aaaa.as_ref().err()),
        ("NS", ns.as_ref().err()),
    ] {
        if let Some(why) = why {
            failed.push(record);
            late |= *why == Unanswered::Timeout;
        }
    }
    if *no_name || !failed.is_empty() {
        r.status = CheckStatus::Fail;
        r.reason = Some(match (no_name, late) {
            (true, _) => CheckReason::NoName,
            (false, true) => CheckReason::Timeout,
            (false, false) => CheckReason::Dns,
        });
        r.reason_text = match no_name {
            true => "NXDOMAIN".to_owned(),
            false => failed.join(" "),
        };
    }
    r.a = a.clone().unwrap_or_default();
    r.aaaa = aaaa.clone().unwrap_or_default();
    r.ns = ns.clone().unwrap_or_default();
    // The address that the PTR question was for.
    (r.family, r.ip) = address(r.a.first().copied().map(IpAddr::V4));
    let answered = |name: &Result<Option<String>, Unanswered>| {
        let name = name.as_ref().ok()?;
        Some(name.clone().unwrap_or_default())
    };
    (r.cname, r.ptr) = (answered(cname), answered(ptr));
    r
}

/// `ok` only for a handshake that ended and a certificate that verifies. A certificate that does not is `tls`, whatever
/// the handshake came to after it.
fn ssl_row(
    shaken: &Result<Handshake, DialError>,
    cert: Option<([u8; 32], Verify)>,
    mut r: CheckRow,
) -> CheckRow {
    let shaken = match shaken {
        Ok(shaken) => shaken,
        Err(e) => {
            let (status, reason) = undialed(*e);
            (r.status, r.reason) = (status, Some(reason));
            if status != CheckStatus::Skip {
                r.reason_text = e.to_string();
            }
            return r;
        }
    };
    r.ms = Some(shaken.ms);
    (r.family, r.ip) = address(shaken.peer.map(|p| p.ip()));
    r.cert = cert.map(|(fingerprint, _)| fingerprint);
    let (verify, failure) = match (cert, shaken.version) {
        (Some((_, Verify::Ok)), Ok(version)) => {
            r.tls_version = Some(version.to_owned());
            (Verify::Ok, None)
        }
        (Some((_, Verify::Ok)) | None, Err(e)) => (Verify::Error, Some(e)),
        (None, Ok(_)) => (Verify::Error, Some(DialError::Tls("no certificate"))),
        (Some((_, verify)), version) => {
            r.tls_version = version.ok().map(str::to_owned);
            let why = DialError::Tls("the certificate does not verify");
            (verify, Some(why))
        }
    };
    r.verify = Some(verify);
    if let Some(e) = failure {
        (r.status, r.reason) = (CheckStatus::Fail, Some(e.reason()));
        // Our own words, of the handshake and never of the certificate.
        r.reason_text = e.to_string();
    }
    r
}

/// The status and the reason of a check whose connection ended with `e`.
fn undialed(e: DialError) -> (CheckStatus, CheckReason) {
    match e {
        // No connection was made: a pace decision of this installation, no relay evidence.
        DialError::Paused(_) | DialError::Revisit => (CheckStatus::Skip, CheckReason::Monitor),
        DialError::NotApplicable => (CheckStatus::Skip, CheckReason::NotApplicable),
        // No route for any family on this host, or no proxy: a local fault (docs/spec/census.md#refused, "Local
        // faults").
        DialError::Monitor | DialError::ProxyUnreachable => {
            (CheckStatus::Unknown, CheckReason::Monitor)
        }
        other => (CheckStatus::Fail, other.reason()),
    }
}

fn nip11_row(got: &Result<Document, NoDocument>, mut r: CheckRow) -> CheckRow {
    let why = match got {
        Ok(answer) => {
            r.ms = Some(answer.ms);
            r.doc_norm = Some(answer.doc_norm);
            r.conformance.clone_from(&answer.conformance);
            r.rule_version = nip11::RULE_VERSION;
            return r;
        }
        Err(why) => why,
    };
    let (status, reason) = match why {
        NoDocument::Fetch(Fail::Dial(e)) => undialed(*e),
        NoDocument::Fetch(e) => {
            r.http_status = e.http_status();
            (CheckStatus::Fail, e.reason())
        }
        NoDocument::Body(_) => (CheckStatus::Fail, CheckReason::Protocol),
    };
    (r.status, r.reason) = (status, Some(reason));
    if status != CheckStatus::Skip {
        // Our own words: neither error names a URL, an address or a byte of the answer.
        r.reason_text = why.to_string();
    }
    r
}

fn read_row(read: &Read, mut r: CheckRow) -> CheckRow {
    r.auth_challenge = read.auth_challenge;
    let failed = |reason| (CheckStatus::Fail, Some(reason));
    (r.status, r.reason) = match &read.end {
        ReadEnd::Eose | ReadEnd::Event => {
            r.ms = read.ms;
            r.events = Some(read.events);
            (CheckStatus::Ok, None)
        }
        ReadEnd::Closed { message, .. } => {
            r.reason_text = clean(message);
            failed(Closed::parse(message).reason())
        }
        ReadEnd::RefusedNotice(_) => {
            r.reason_text = NOTICE_TEXT.to_owned();
            failed(CheckReason::RateLimited)
        }
        ReadEnd::Silent => failed(CheckReason::Timeout),
        ReadEnd::Broken => failed(CheckReason::Protocol),
        ReadEnd::Paused => (CheckStatus::Skip, Some(CheckReason::Monitor)),
    };
    r
}

/// Whether a census `read` row says that the relay answered the `REQ` (docs/spec/census.md#health-evidence,
/// "answered"): `ok` (an `EOSE` or an `EVENT`), an `AUTH` challenge, or a `fail` whose reason is the prefix of a
/// `CLOSED` other than `rate-limited:` and `blocked:`. The other reasons that `read_row` writes, `rate-limited` (also a
/// `NOTICE` of the refused class), `timeout` and `protocol`, are no answer; nor is a skipped read.
pub fn answered(status: CheckStatus, reason: Option<CheckReason>, auth_challenge: bool) -> bool {
    match status {
        CheckStatus::Ok => true,
        _ if auth_challenge => true,
        CheckStatus::Fail => !matches!(
            reason,
            None | Some(
                CheckReason::RateLimited
                    | CheckReason::Blocked
                    | CheckReason::Timeout
                    | CheckReason::Protocol
            )
        ),
        _ => false,
    }
}

fn tcp(t: Tcp) -> RowTcp {
    match t {
        Tcp::Ok => RowTcp::Ok,
        Tcp::NotTried => RowTcp::NotTried,
        Tcp::Timeout => RowTcp::Timeout,
        Tcp::PortClosed => RowTcp::PortClosed,
        Tcp::Unreachable => RowTcp::Unreachable,
        Tcp::Monitor => RowTcp::Monitor,
    }
}

/// The refused-class answer of a check and the relay's own wait in it, in seconds (`net::refused`): an upgrade
/// answer of the `open`, or a `CLOSED` or `NOTICE` of the `read`, `blocked:` too. `unix_ms`: the time against which a
/// `Retry-After` date counts. `None`: no answer of the class.
pub fn refusal(open: &Open, read: Option<&Read>, unix_ms: i64) -> Option<(Refusal, Option<u32>)> {
    match read.map(|read| &read.end) {
        Some(ReadEnd::Closed { message, params }) if open.failure.is_none() => refused_answer(
            &Answer::Read {
                message,
                params: params.as_deref(),
            },
            unix_ms,
        ),
        _ => test_refusal(open, read, unix_ms),
    }
}

/// As `refusal`, of a connection of an alias test: a `blocked:` there is the access answer of the path, which the test
/// compares, and no refusal.
pub fn test_refusal(
    open: &Open,
    read: Option<&Read>,
    unix_ms: i64,
) -> Option<(Refusal, Option<u32>)> {
    match (open.failure, read) {
        (Some(DialError::Http(status)), _) => refused_answer(
            &Answer::Upgrade {
                status,
                retry_after: open.kept.retry_after.as_deref(),
            },
            unix_ms,
        ),
        (None, Some(read)) => read_refusal(read, unix_ms),
        _ => None,
    }
}

/// As `test_refusal`, of the answer to a `REQ` alone.
pub fn read_refusal(read: &Read, unix_ms: i64) -> Option<(Refusal, Option<u32>)> {
    match &read.end {
        ReadEnd::Closed { message, params } => refused_answer(
            &Answer::Closed {
                message,
                params: params.as_deref(),
            },
            unix_ms,
        ),
        ReadEnd::RefusedNotice(refusal) => Some((*refusal, None)),
        _ => None,
    }
}

fn refused_answer(answer: &Answer<'_>, unix_ms: i64) -> Option<(Refusal, Option<u32>)> {
    refused::classify(answer).map(|r| (r, refused::own_wait_s(answer, unix_ms)))
}

/// The read of the answer to the `REQ` of a check, one text frame at a time. A frame of another subscription
/// is read past; an `AUTH` challenge is noted and not answered (the census reads as an anonymous client).
#[derive(Debug)]
pub struct Reader {
    sub: &'static str,
    /// The ids of the first `keep` events of `sub`.
    ids: BTreeSet<[u8; 32]>,
    keep: u32,
    events: u32,
    first_ms: Option<u32>,
    auth_challenge: bool,
    notice: bool,
}

impl Default for Reader {
    fn default() -> Reader {
        Reader::keeping(SUB, 0)
    }
}

impl Reader {
    /// The read of the answer to a `REQ` of `sub`, which keeps the ids of its first `keep` events (`into_ids`).
    pub fn keeping(sub: &'static str, keep: u32) -> Reader {
        Reader {
            sub,
            ids: BTreeSet::new(),
            keep,
            events: 0,
            first_ms: None,
            auth_challenge: false,
            notice: false,
        }
    }

    pub fn sub(&self) -> &'static str {
        self.sub
    }

    /// The ids that it kept: relay data, as the relay wrote them.
    pub fn into_ids(self) -> BTreeSet<[u8; 32]> {
        self.ids
    }

    /// One text frame that came `ms` after the `REQ`; `Some` when it ends the read.
    pub fn frame(&mut self, raw: &[u8], ms: u32) -> Option<ReadEnd> {
        let answered = self.events > 0;
        let Ok(msg) = RelayMsg::parse(raw) else {
            return Some(self.broken());
        };
        match msg {
            RelayMsg::Event { sub, event } if sub == self.sub => {
                if self.events < self.keep
                    && let Ok(p) = parse(event)
                {
                    self.ids.insert(p.event.id.0);
                }
                self.events = self.events.saturating_add(1);
                self.first_ms.get_or_insert(ms);
                None
            }
            RelayMsg::Eose { sub } if sub == self.sub => {
                self.first_ms.get_or_insert(ms);
                Some(ReadEnd::Eose)
            }
            // A `CLOSED` after an `EVENT` ends a read that has its answer.
            RelayMsg::Closed { sub, .. } if sub == self.sub && answered => Some(ReadEnd::Event),
            RelayMsg::Closed {
                sub,
                message,
                params,
            } if sub == self.sub => Some(ReadEnd::Closed { message, params }),
            RelayMsg::Notice { message } => {
                if let Some(refusal) = Refusal::from_notice(&message, answered) {
                    return Some(ReadEnd::RefusedNotice(refusal));
                }
                self.notice = true;
                None
            }
            RelayMsg::Other => {
                self.auth_challenge |= RelayMsg::kind(raw).as_deref() == Some("AUTH");
                None
            }
            RelayMsg::Event { .. }
            | RelayMsg::Eose { .. }
            | RelayMsg::Closed { .. }
            | RelayMsg::Count { .. }
            | RelayMsg::NegMsg { .. }
            | RelayMsg::NegErr { .. } => None,
        }
    }

    /// The end when the socket ended or broke the read.
    pub fn broken(&self) -> ReadEnd {
        if self.events > 0 {
            ReadEnd::Event
        } else {
            ReadEnd::Broken
        }
    }

    /// The end when the read timeout passed: a `NOTICE` alone is no answer of NIP-01 (`protocol`, as in the
    /// validation, docs/spec/census.md#candidates).
    pub fn timed_out(&self) -> ReadEnd {
        match (self.events > 0, self.notice) {
            (true, _) => ReadEnd::Event,
            (false, true) => ReadEnd::Broken,
            (false, false) => ReadEnd::Silent,
        }
    }

    /// The `Read` that ended with `end`.
    pub fn read(&self, end: ReadEnd) -> Read {
        Read {
            ms: matches!(end, ReadEnd::Eose | ReadEnd::Event)
                .then_some(self.first_ms)
                .flatten(),
            events: self.events,
            auth_challenge: self.auth_challenge,
            end,
        }
    }
}

/// `text` with each URL replaced by `URL_MARK` and each IP address (with or without a port) by `ADDRESS_MARK`, cut to
/// `REASON_TEXT_CHARS` characters. A word is a run of characters between white space; the punctuation around a word
/// stays.
pub fn clean(text: &str) -> String {
    let mut out = String::new();
    let mut word = String::new();
    // A bound on the work: each word of the output holds at least one character.
    for c in text.chars().take(REASON_TEXT_CHARS * 64) {
        if c.is_whitespace() {
            out.push_str(&mark(&word));
            word.clear();
            out.push(c);
        } else {
            word.push(c);
        }
        if out.chars().count() >= REASON_TEXT_CHARS {
            break;
        }
    }
    out.push_str(&mark(&word));
    out.chars().take(REASON_TEXT_CHARS).collect()
}

/// One word with its URL or address replaced, the punctuation around it kept.
fn mark(word: &str) -> String {
    const AROUND: &[char] = &[
        // Not `[` and `]`: they belong to an IPv6 address with a port.
        '(', ')', '<', '>', '"', '\'', ',', ';', '.', '!', '?', '`',
    ];
    let core = word.trim_matches(AROUND);
    if core.is_empty() {
        return word.to_owned();
    }
    let at = word.find(core).unwrap_or(0);
    let (head, tail) = (&word[..at], &word[at + core.len()..]);
    let replaced = if core.contains("://") {
        URL_MARK
    } else if is_address(core) {
        ADDRESS_MARK
    } else {
        return word.to_owned();
    };
    format!("{head}{replaced}{tail}")
}

/// An IPv4 or IPv6 address, with or without a port or brackets (the `[` of a word may be trimmed as punctuation),
/// also after `name=`.
fn is_address(s: &str) -> bool {
    let s = s.rsplit('=').next().unwrap_or(s).trim_start_matches('[');
    if let Some((ip, port)) = s.split_once("]:") {
        return port.parse::<u16>().is_ok() && ip.parse::<Ipv6Addr>().is_ok();
    }
    let s = s.trim_end_matches(']');
    s.parse::<IpAddr>().is_ok()
        || s.rsplit_once(':').is_some_and(|(ip, port)| {
            port.parse::<u16>().is_ok() && ip.parse::<std::net::Ipv4Addr>().is_ok()
        })
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used)]

    use std::net::Ipv4Addr;

    use bigbrotr_core::refusal::RateWord;

    use super::*;

    const SLOW: Refusal = Refusal::Notice(RateWord::Slow);
    const S: Subject = Subject {
        relay: RelayId(7),
        host: 3,
        at_ms: 1_796_854_500_000,
    };

    fn frames(lines: &[&str]) -> (Reader, Option<ReadEnd>) {
        let mut r = Reader::default();
        for (i, l) in lines.iter().enumerate() {
            if let Some(end) = r.frame(l.as_bytes(), u32::try_from(i).unwrap() * 10) {
                return (r, Some(end));
            }
        }
        (r, None)
    }

    // Property: each answer to the `REQ` ends the read as docs/spec/census.md#checks says (`read`): `EOSE`, an
    // `EVENT` of the subscription, a prefixed `CLOSED`, a refused-class `NOTICE`; frames of another subscription and an
    // `AUTH` challenge do not end it, and the challenge is noted; a relay that lies (a frame that is no NIP-01 message,
    // a `CLOSED` of another subscription) or floods (events past the `limit` of 1) gets its row from what it sent.
    // Source of truth: the `read` row of docs/spec/census.md#checks and the `refused` table of
    // docs/spec/census.md#refused; the frames typed here by hand.
    #[test]
    fn reader_ends() {
        let (r, end) = frames(&[
            r#"["AUTH","c1"]"#,
            r#"["EOSE","other"]"#,
            r#"["EOSE","census"]"#,
        ]);
        let read = r.read(end.unwrap());
        assert_eq!(
            read,
            Read {
                end: ReadEnd::Eose,
                ms: Some(20),
                events: 0,
                auth_challenge: true
            }
        );

        // the hints of NIP-67 are no fault of a relay
        let (r, end) = frames(&[r#"["EOSE","census",["more"]]"#]);
        assert_eq!(r.read(end.unwrap()).end, ReadEnd::Eose);

        let (r, end) = frames(&[
            r#"["AUTH","c1"]"#,
            r#"["CLOSED","other","error: x"]"#,
            r#"["CLOSED","census","auth-required: sign in"]"#,
        ]);
        let read = r.read(end.unwrap());
        assert_eq!(
            read.end,
            ReadEnd::Closed {
                message: "auth-required: sign in".into(),
                params: None
            }
        );
        assert!(read.auth_challenge && read.ms.is_none());

        // A flood: three events for a limit of 1, then the read times out with its answer.
        let event = r#"["EVENT","census",{"id":"00"}]"#;
        let (r, end) = frames(&[event, event, event]);
        assert!(end.is_none());
        let end = r.timed_out();
        let read = r.read(end);
        assert_eq!(
            (read.end, read.ms, read.events),
            (ReadEnd::Event, Some(0), 3)
        );

        let (r, end) = frames(&[r#"["NOTICE","slow down please"]"#]);
        assert_eq!(r.read(end.unwrap()).end, ReadEnd::RefusedNotice(SLOW));
        let (r, end) = frames(&[r#"["NOTICE","hello"]"#]);
        assert!(end.is_none());
        assert_eq!(r.timed_out(), ReadEnd::Broken);
        assert_eq!(Reader::default().timed_out(), ReadEnd::Silent);
        let (r, end) = frames(&["not json"]);
        assert_eq!(r.read(end.unwrap()).end, ReadEnd::Broken);
        // After an answer, a broken socket keeps the answer, and a CLOSED ends the read with it.
        let (r, end) = frames(&[event, r#"["CLOSED","census","error: gone"]"#]);
        assert_eq!((end, r.events), (Some(ReadEnd::Event), 1));
        assert_eq!(r.broken(), ReadEnd::Event);
    }

    // Property: a read that keeps ids holds those of its first events and no more than it was asked to keep, from a
    // relay that sends past the `limit` of its `REQ`; an event of another subscription and one that is no event add
    // none. Source of truth: the `limit` 50 of step 3 of docs/spec/census.md#alias-test; the ids of the events sent.
    #[test]
    fn kept_ids_are_bounded() {
        let events = bigbrotr_replay::fixtures::synthetic(60);
        let frame = |sub: &str, json: &[u8]| {
            let json = std::str::from_utf8(json).unwrap();
            format!(r#"["EVENT","{sub}",{json}]"#)
        };
        let mut r = Reader::keeping(SUB, 50);
        assert!(
            r.frame(frame("other", &events[59].to_json()).as_bytes(), 0)
                .is_none()
        );
        for e in &events {
            assert!(r.frame(frame(SUB, &e.to_json()).as_bytes(), 0).is_none());
        }
        let first: BTreeSet<[u8; 32]> = events[..50].iter().map(|e| e.id.0).collect();
        assert_eq!((first.len(), r.events), (50, 60));
        assert_eq!(r.into_ids(), first);
        let mut r = Reader::keeping(SUB, 50);
        assert!(
            r.frame(frame(SUB, br#"{"id":"00"}"#).as_bytes(), 0)
                .is_none()
        );
        assert_eq!(r.into_ids(), BTreeSet::new());
    }

    // Property: the rows of a dial and a read carry the fields of docs/spec/census.md#check-result: an `ok` open with
    // its phases, family, mapped address, family outcomes, CDN and host sockets; a failed upgrade with its status and
    // kept headers; a local fault `unknown` `monitor`; a paused check `skip` `monitor`; a read `skip` `dependency`
    // after a failed open; `CLOSED` reasons by prefix (an unknown one `error`); a refused `NOTICE` `rate-limited` with
    // the text `NOTICE`. Source of truth: the field table and the reason list of docs/spec/census.md#check-result;
    // the values typed here by hand.
    #[test]
    fn rows_of_checks() {
        let open = Open {
            failure: None,
            phases: Phases {
                dns_ms: Some(1),
                tcp_ms: Some(2),
                tls_ms: None,
                upgrade_ms: Some(3),
                ms: Some(5),
            },
            families: Outcomes {
                v4: Some(Tcp::Ok),
                v6: Some(Tcp::PortClosed),
            },
            peer: Some(IpAddr::V4(Ipv4Addr::new(192, 0, 2, 1))),
            local: None,
            kept: Kept::default(),
            cdn: Some("cloudflare".into()),
            host_sockets: 2,
        };
        let r = Check::Open(open.clone()).row(S);
        assert_eq!(
            (
                r.kind, r.status, r.reason, r.method, r.at_ms, r.relay, r.host
            ),
            (CheckKind::Open, CheckStatus::Ok, None, 1, S.at_ms, 7, 3)
        );
        assert_eq!(
            (r.ms, r.tcp_ms, r.upgrade_ms, r.tls_ms),
            (Some(5), Some(2), Some(3), None)
        );
        assert_eq!(
            (r.family, r.ip, r.tcp_v4, r.tcp_v6),
            (
                Some(Family::V4),
                Some(Ipv4Addr::new(192, 0, 2, 1).to_ipv6_mapped()),
                Some(RowTcp::Ok),
                Some(RowTcp::PortClosed)
            )
        );
        assert_eq!((r.cdn.as_str(), r.host_sockets), ("cloudflare", 2));

        let refused = Open {
            failure: Some(DialError::Http(429)),
            kept: Kept {
                retry_after: Some("120".into()),
                server: Some("nginx".into()),
                cf_mitigated: None,
                via: Some("1.1 proxy".into()),
            },
            ..Open::default()
        };
        let r = Check::Open(refused.clone()).row(S);
        assert_eq!(
            (
                r.status,
                r.reason,
                r.http_status,
                r.retry_after.as_deref(),
                r.server.as_deref()
            ),
            (
                CheckStatus::Fail,
                Some(CheckReason::Http),
                Some(429),
                Some("120"),
                Some("nginx")
            )
        );
        assert_eq!(r.via.as_deref(), Some("1.1 proxy"));
        let pause = refusal(&refused, None, S.at_ms).unwrap();
        assert_eq!(pause, (Refusal::Http(429), Some(120)));
        let bad_gateway = Open {
            failure: Some(DialError::Http(502)),
            ..Open::default()
        };
        assert_eq!(refusal(&bad_gateway, None, S.at_ms), None);

        for (e, status, reason) in [
            (
                DialError::Monitor,
                CheckStatus::Unknown,
                CheckReason::Monitor,
            ),
            (
                DialError::ProxyUnreachable,
                CheckStatus::Unknown,
                CheckReason::Monitor,
            ),
            (DialError::Revisit, CheckStatus::Skip, CheckReason::Monitor),
            (
                DialError::PortClosed,
                CheckStatus::Fail,
                CheckReason::PortClosed,
            ),
            (DialError::Timeout, CheckStatus::Fail, CheckReason::Timeout),
        ] {
            let r = Check::Open(Open {
                failure: Some(e),
                ..Open::default()
            })
            .row(S);
            assert_eq!((r.status, r.reason), (status, Some(reason)), "{e:?}");
            assert!(r.http_status.is_none() && r.ip.is_none());
        }

        let r = Check::Read(None).row(S);
        assert_eq!(
            (r.kind, r.status, r.reason),
            (
                CheckKind::Read,
                CheckStatus::Skip,
                Some(CheckReason::Dependency)
            )
        );
        let r = Check::Paused(CheckKind::Read).row(S);
        assert_eq!(
            (r.status, r.reason),
            (CheckStatus::Skip, Some(CheckReason::Monitor))
        );

        let read = |end| Read {
            end,
            ms: None,
            events: 0,
            auth_challenge: true,
        };
        let closed = |m: &str| {
            Check::Read(Some(read(ReadEnd::Closed {
                message: m.into(),
                params: None,
            })))
            .row(S)
        };
        let r = closed("auth-required: see https://relay.example.com/auth from 198.51.100.7:443");
        assert_eq!(
            (r.status, r.reason, r.auth_challenge),
            (CheckStatus::Fail, Some(CheckReason::AuthRequired), true)
        );
        assert_eq!(r.reason_text, "auth-required: see <url> from <address>");
        assert_eq!(closed("whatever: x").reason, Some(CheckReason::Error));
        assert_eq!(
            closed("rate-limited: slow").reason,
            Some(CheckReason::RateLimited)
        );
        let r = Check::Read(Some(read(ReadEnd::RefusedNotice(SLOW)))).row(S);
        assert_eq!(
            (r.reason, r.reason_text.as_str()),
            (Some(CheckReason::RateLimited), "NOTICE")
        );
        let r = Check::Read(Some(read(ReadEnd::Silent))).row(S);
        assert_eq!(
            (r.reason, r.ms, r.events),
            (Some(CheckReason::Timeout), None, None)
        );
        let r = Check::Read(Some(Read {
            end: ReadEnd::Eose,
            ms: Some(9),
            events: 1,
            auth_challenge: false,
        }))
        .row(S);
        assert_eq!(
            (r.status, r.ms, r.events),
            (CheckStatus::Ok, Some(9), Some(1))
        );
    }

    // Property: the `dns` row says which question had no answer. A name that does not exist, and an A, AAAA or NS question
    // that failed, make it `fail`, `timeout` when the time ran out, and keep the lists that were answered; a CNAME or PTR
    // question that failed, or a PTR question that was not asked, leaves it `ok` with NULL, and an answer with no record
    // is empty and `ok`. `ip` is the first A record. Source of truth: the `a`, `aaaa`, `cname`, `ns`, `ptr` row of docs/spec/census.md#check-result.
    #[test]
    fn dns_rows() {
        let full = Records {
            no_name: false,
            a: Ok(vec![
                Ipv4Addr::new(203, 0, 113, 4),
                Ipv4Addr::new(203, 0, 113, 9),
            ]),
            aaaa: Ok(Vec::new()),
            cname: Ok(None),
            ns: Ok(vec!["ns1.test".to_owned()]),
            ptr: Ok(Some("host.test".to_owned())),
        };
        let row = |records: Records| Check::Dns(records, 18).row(S);
        let said = |r: &CheckRow| (r.status, r.reason, r.reason_text.clone());

        let r = row(full.clone());
        assert_eq!(said(&r), (CheckStatus::Ok, None, String::new()));
        assert_eq!((r.ms, r.a.len(), r.aaaa.len()), (Some(18), 2, 0));
        assert_eq!(
            (r.ip, r.family),
            (
                Some(Ipv4Addr::new(203, 0, 113, 4).to_ipv6_mapped()),
                Some(Family::V4)
            )
        );
        assert_eq!(
            (r.cname.as_deref(), r.ptr.as_deref()),
            (Some(""), Some("host.test"))
        );

        let r = row(Records {
            cname: Err(Unanswered::Failed),
            ptr: Err(Unanswered::Timeout),
            ..full.clone()
        });
        assert_eq!(said(&r), (CheckStatus::Ok, None, String::new()));
        assert_eq!((r.cname, r.ptr), (None, None));

        let r = row(Records {
            ptr: Err(Unanswered::NotAsked),
            ..full.clone()
        });
        assert_eq!(said(&r), (CheckStatus::Ok, None, String::new()));
        assert_eq!((r.ptr, r.a.len(), r.ip.is_some()), (None, 2, true));

        let failed = |reason, text: &str| (CheckStatus::Fail, Some(reason), text.to_owned());
        let r = row(Records {
            aaaa: Err(Unanswered::Failed),
            ns: Err(Unanswered::Failed),
            ..full.clone()
        });
        assert_eq!(said(&r), failed(CheckReason::Dns, "AAAA NS"));
        assert_eq!((r.a.len(), r.ns.len()), (2, 0));
        let r = row(Records {
            a: Err(Unanswered::Timeout),
            ptr: Ok(None),
            ..full
        });
        assert_eq!(said(&r), failed(CheckReason::Timeout, "A"));
        assert_eq!((r.ip, r.family), (None, None));
        let r = row(Records::of_addresses(Err(bigbrotr_net::dial::Dns::NoName)));
        assert_eq!(said(&r), failed(CheckReason::NoName, "NXDOMAIN"));
    }

    // Property: the `read` row of each way a read ends says "answered" exactly for the answers of the outcome table:
    // `EOSE`, an `EVENT`, a `CLOSED` with a prefix other than `rate-limited:` and `blocked:` (also an unknown prefix),
    // and an `AUTH` challenge; not a `CLOSED` with one of the two, a refused `NOTICE`, silence, a broken socket, a
    // paused read or a read after a failed `open`. Source of truth: the outcome table of
    // docs/spec/census.md#health-evidence ("answered").
    #[test]
    fn answered_rows() {
        let row = |end, auth_challenge| {
            Check::Read(Some(Read {
                end,
                ms: None,
                events: 0,
                auth_challenge,
            }))
            .row(S)
        };
        let closed = |m: &str| ReadEnd::Closed {
            message: m.into(),
            params: None,
        };
        let says = |r: CheckRow| answered(r.status, r.reason, r.auth_challenge);
        for (end, auth, want) in [
            (ReadEnd::Eose, false, true),
            (ReadEnd::Event, false, true),
            (closed("restricted: members"), false, true),
            (closed("whatever: x"), false, true),
            (ReadEnd::Silent, true, true),
            (closed("rate-limited: slow"), false, false),
            (closed("blocked: go away"), false, false),
            (ReadEnd::RefusedNotice(SLOW), false, false),
            (ReadEnd::Silent, false, false),
            (ReadEnd::Broken, false, false),
            (ReadEnd::Paused, false, false),
        ] {
            assert_eq!(says(row(end.clone(), auth)), want, "{end:?} {auth}");
        }
        assert!(!says(Check::Read(None).row(S)));
    }

    // Property: `reason_text` holds no URL and no address, IPv4 or IPv6, with or without a port or brackets, keeps
    // the other words and the punctuation around a replaced one, and has at most 200 characters, also for a text of a
    // megabyte. Source of truth: the `reason_text` row of docs/spec/census.md#check-result; the texts typed here.
    #[test]
    fn clean_text() {
        assert_eq!(
            clean(
                "blocked: (wss://a.example/x?y=1), ip=203.0.113.9; [2001:db8::1]:443 and 2001:db8::2."
            ),
            "blocked: (<url>), <address>; <address> and <address>."
        );
        assert_eq!(
            clean("restricted: members only"),
            "restricted: members only"
        );
        let long = "x ".repeat(1 << 19);
        assert_eq!(clean(&long).chars().count(), REASON_TEXT_CHARS);
        assert_eq!(clean(""), "");
    }
}
