//! The NIP-66 events of the census (docs/spec/nip66.md), unsigned and pure: `build` makes the 30166 of a relay from its
//! stored rows and its last judged round, `Publish` the 10166, the kind 10002 and the kind 0 of the signing key, and
//! `probe_profile` the kind 0 of the probe key.
//!
//! A 30166 rests on the health rule: only an answered round gives one, and each value in it says when it was measured.
//! The texts of a relay go into it as the relay states them, within bounds: no control character, a length and a number.

use std::collections::HashSet;
use std::net::Ipv6Addr;
use std::time::Duration;

use bigbrotr_core::doc::{CheckStatus, Health, Limitation, RelayState};
use bigbrotr_core::relay_state::{CheckReason, Outcome, Round};
use bigbrotr_core::sign::Template;
use bigbrotr_core::url::RelayUrl;
use bigbrotr_core::{Event, EventId, Kind, PubKey, RelayId};
use bigbrotr_net::dial::OPEN_TIMEOUT;
use bigbrotr_net::validate::READ_TIMEOUT;
use bigbrotr_net::{fetch, records, site};
use bigbrotr_store::pg::rows::relay_status::Socket;
use bigbrotr_store::writer::{CertRow, CheckKind, CheckRow, DocRow, IpInfoRow, Verify};
use serde::Serialize;

use crate::installation::Installation;
use crate::nip11;
use crate::places::geohash;
use crate::validate::word;

/// The seconds between two 30166 of a relay that is up (start value, docs/spec/nip66.md#cadence).
pub const FREQUENCY_S: i64 = 3_600;
/// A 30166 expires this many seconds after its `created_at` (docs/spec/nip66.md#expiration).
pub const LIFE_S: i64 = 3 * FREQUENCY_S;
/// No event carries a value older than this many seconds (docs/spec/nip66.md#rules, G4), but one of the write probe.
pub const AGE_MAX_S: i64 = 28_800;
/// The same for the three facts of the write probe, which a relay gets once a day.
pub const PROBE_AGE_MAX_S: i64 = 25 * 3_600;
/// The checks that an event of now can tell are not older than this: `PROBE_AGE_MAX_S` before its `created_at`, which
/// is up to an hour before now. The 24 h of the medians are inside it.
pub const WINDOW_MS: i64 = (PROBE_AGE_MAX_S + 3_600) * 1_000;
/// A relay that is checked less often is announced only while collect holds a live socket to it
/// (docs/spec/nip66.md#cadence).
pub const SPARSE: Duration = Duration::from_secs(2 * 3_600);
/// The format of the extended tags and the page that describes it (docs/spec/nip66.md#extended).
pub const FORMAT: &str = "bigbrotr-1";
pub const FORMAT_PAGE: &str = concat!(site!(), "/nip66/bigbrotr-1");
/// The method page (docs/spec/nip66.md#monitor-identity).
pub const METHOD_PAGE: &str = concat!(site!(), "/nip66");
/// The operators page, as the `User-Agent` names it.
const OPERATORS_PAGE: &str = concat!(site!(), "/operators");
/// The label namespaces (docs/spec/nip66.md#layer-1, #extended).
pub const LANGUAGES: &str = "ISO-639-1";
pub const AS_NUMBERS: &str = "IANA-asn";
pub const COUNTRIES: &str = "ISO-3166-1";

pub const REPORT: Kind = Kind(30_166);
pub const ANNOUNCEMENT: Kind = Kind(10_166);
pub const RELAY_LIST: Kind = Kind(10_002);
pub const PROFILE: Kind = Kind(0);

/// The most tags of one list of a NIP-11 document (`N`, `t`, `l`, `W`), and the most characters of one text.
const LIST_MAX: usize = 64;
const TEXT_CHARS: usize = 128;
/// The `N` tags that stay in the third step of the size rule.
const NIPS_KEPT: usize = 20;
/// The largest NIP-11 document in `content`.
const CONTENT_MAX: usize = 16 * 1024;
/// The most addresses of one family.
const ADDRESSES_MAX: usize = 4;
/// `rtt-open` and `rtt-read` are medians of this long before the event (start value).
const RTT_WINDOW_S: i64 = 86_400;
/// The bits of an event id, which no difficulty is above.
const BITS_MAX: u64 = 256;
const SERVER_CHARS: usize = 64;
/// The timeout of each check of the write probe (start value, docs/spec/census.md#checks).
const PROBE_TIMEOUT: Duration = Duration::from_secs(10);

type Tag = Vec<String>;

fn tag<const N: usize>(parts: [&str; N]) -> Tag {
    parts.map(str::to_owned).to_vec()
}

/// What `[census.publish]`, `[identity]` and the running checks give the events.
#[derive(Clone, Debug, Default)]
pub struct Publish {
    /// Where the events go, with the limits that the NIP-11 of each relay states.
    pub relays: Vec<(RelayUrl, Limits)>,
    /// The archive relay of this installation, which serves the events too.
    pub served_at: Option<RelayUrl>,
    pub extended: bool,
    /// `[census] geohash_precision`: 0 to 9.
    pub geohash_precision: usize,
    /// `[census] write_probe`.
    pub write_probe: bool,
    /// The edition of each address database that is read (docs/spec/census.md#geo).
    pub asn: Option<String>,
    pub geo: Option<String>,
    /// The geohash of the place that this census measures from; `None`: not known, or turned off.
    pub vantage: Option<String>,
    /// `[identity]`.
    pub name: Option<String>,
    pub nip05: Option<String>,
    pub contact: Option<String>,
}

/// The NIP-11 limits of a publish relay that bound an event; `None`: it states none.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Limits {
    pub max_event_tags: Option<u64>,
    /// Of the whole `EVENT` message.
    pub max_message_length: Option<u64>,
}

impl Limits {
    /// Of `facts`, the JSON object of `docs.facts`.
    pub fn of(facts: &str) -> Limits {
        let facts: serde_json::Value = serde_json::from_str(facts).unwrap_or_default();
        let stated = |name| facts["limitation"][name].as_u64();
        Limits {
            max_event_tags: stated("max_event_tags"),
            max_message_length: stated("max_message_length"),
        }
    }

    fn strictest(self, other: Limits) -> Limits {
        let least = |a: Option<u64>, b: Option<u64>| a.into_iter().chain(b).min();
        Limits {
            max_event_tags: least(self.max_event_tags, other.max_event_tags),
            max_message_length: least(self.max_message_length, other.max_message_length),
        }
    }

    /// Whether a relay with these limits takes `event`.
    pub fn hold(self, event: &Template) -> bool {
        let within = |size: usize, max: Option<u64>| {
            max.is_none_or(|max| u64::try_from(size).is_ok_and(|size| size <= max))
        };
        within(event.tags.len(), self.max_event_tags)
            && (self.max_message_length.is_none()
                || within(message_length(event), self.max_message_length))
    }
}

/// The bytes of `["EVENT",<event>]` of the signed `event`.
pub fn message_length(event: &Template) -> usize {
    let signed = Event {
        id: EventId([0; 32]),
        pubkey: PubKey([0; 32]),
        created_at: event.created_at,
        kind: event.kind,
        tags: event.tags.clone(),
        content: event.content.clone(),
        sig: [0; 64],
    };
    r#"["EVENT",]"#.len() + signed.canonical_size()
}

/// What the census knows of a relay at the end of a round.
#[derive(Clone, Copy, Debug)]
pub struct Observed<'a> {
    pub id: RelayId,
    pub host: u32,
    pub url: &'a RelayUrl,
    pub state: RelayState,
    pub health: Health,
    /// Its last judged round (`Judge::last`).
    pub last: Option<Round>,
    /// The time between two `open` + `read` checks of it (docs/spec/census.md#host-part).
    pub interval: Duration,
    /// Its socket state in `relay_status`, and whether collect runs: the `collect` part of the `governor` row is fresh.
    pub socket: Option<Socket>,
    pub collect_runs: bool,
    /// The `created_at` of its last 30166.
    pub published_at: Option<i64>,
    /// The census rows of the relay and of its host of the last `WINDOW_MS`. A row of another subject counts for nothing.
    pub checks: &'a [CheckRow],
    /// The rounds of `checks` that are stored `unknown`.
    pub unknown_rounds: &'a HashSet<u32>,
    /// The documents and the certificates that `checks` cites.
    pub docs: &'a [DocRow],
    pub certs: &'a [CertRow],
    /// What the editions of today say of the addresses of `checks`.
    pub asn: &'a [IpInfoRow],
    pub geo: &'a [IpInfoRow],
}

/// A 30166 and the publish relays that get it: each but those whose limits are below the smallest event.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Report<'a> {
    pub event: Template,
    pub to: Vec<&'a RelayUrl>,
}

/// Whether a relay whose checks are `interval` apart is announced (docs/spec/nip66.md#cadence): at a longer interval
/// than `SPARSE` its event would expire before the next check, so only a live socket of collect carries it.
pub fn announced(interval: Duration, socket: Option<Socket>, collect_runs: bool) -> bool {
    interval <= SPARSE || (collect_runs && socket == Some(Socket::Connected))
}

/// Whether a round that started at `started_ms` gives the event of the hour of the relay: its point in the hour came
/// after its last event. In whole seconds, as `created_at` has them.
fn due(of: Installation, relay: RelayId, started_ms: i64, published_at: Option<i64>) -> bool {
    let hour = |at_s| of.interval(relay.0, FREQUENCY_S, at_s);
    published_at.is_none_or(|at_s| hour(at_s) < hour(seconds(started_ms)))
}

fn seconds(ms: i64) -> i64 {
    ms.div_euclid(1_000)
}

/// The address of the 30166 of the relay `url`: `kind:d`.
pub fn report_address(url: &RelayUrl) -> String {
    format!("{}:{}", REPORT.0, published(url))
}

/// The text of `url` in an event: its canonical form, the root with its `/`.
fn published(url: &RelayUrl) -> String {
    match url.path() {
        "" => format!("{}/", url.as_str()),
        _ => url.as_str().to_owned(),
    }
}

/// Whether the last round of `r` gives a 30166 (docs/spec/nip66.md#rules, G1; #cadence): the relay is `up`, the round is
/// `answered`, its URL is not secret, it is `announced`, and its hour has no event yet. It reads no row of `r`.
pub fn gives(of: Installation, r: &Observed<'_>) -> bool {
    (r.state, r.health) == (RelayState::Active, Health::Up)
        && !r.url.secret_path()
        && announced(r.interval, r.socket, r.collect_runs)
        && r.last.is_some_and(|last| {
            last.outcome == Outcome::Answered && due(of, r.id, last.at_ms, r.published_at)
        })
}

/// The 30166 of `r`, or `None` when its last round `gives` none. `created_at` is the time of the evidence of that round.
pub fn build<'a>(p: &'a Publish, of: Installation, r: &Observed<'_>) -> Option<Report<'a>> {
    let last = r.last.filter(|_| gives(of, r))?;
    let results = Results {
        r,
        created_at: seconds(last.evidence_ms),
    };
    let created_at = u64::try_from(results.created_at).ok()?;
    let mut parts = results.parts(p);
    let least = parts.smallest().template(created_at);
    let to: Vec<&(RelayUrl, Limits)> = p.relays.iter().filter(|(_, l)| l.hold(&least)).collect();
    let limits = to
        .iter()
        .fold(Limits::default(), |all, (_, l)| all.strictest(*l));
    let mut event = parts.template(created_at);
    for drop in DROPS {
        if limits.hold(&event) {
            break;
        }
        drop(&mut parts);
        event = parts.template(created_at);
    }
    Some(Report {
        event,
        to: to.into_iter().map(|(url, _)| url).collect(),
    })
}

/// The parts of a 30166, in the order of its tags.
#[derive(Clone, Debug, Default)]
struct Parts {
    /// `d`, `n` and the `rtt-*` tags.
    base: Vec<Tag>,
    nips: Vec<Tag>,
    software: Vec<Tag>,
    requirements: Vec<Tag>,
    topics: Vec<Tag>,
    languages: Vec<Tag>,
    /// The `g` tags: the location, then its prefixes.
    places: Vec<Tag>,
    outcomes: Vec<Tag>,
    extended: Vec<Tag>,
    content: String,
}

/// What an event over a limit loses, one step after the other until it fits (docs/spec/nip66.md#size). After the last
/// step it is the smallest event, so no step takes a `c` tag, an `R` or a part of `base`.
const DROPS: [fn(&mut Parts); 9] = [
    |p| p.extended.clear(),
    |p| p.places.truncate(1),
    |p| p.nips.truncate(NIPS_KEPT),
    |p| p.content.clear(),
    |p| p.nips.clear(),
    |p| p.topics.clear(),
    |p| p.languages.clear(),
    |p| p.software.clear(),
    |p| p.places.clear(),
];

impl Parts {
    fn smallest(&self) -> Parts {
        Parts {
            base: self.base.clone(),
            requirements: self.requirements.clone(),
            outcomes: self.outcomes.clone(),
            ..Parts::default()
        }
    }

    fn template(&self, created_at: u64) -> Template {
        let tags = [
            &self.base,
            &self.nips,
            &self.software,
            &self.requirements,
            &self.topics,
            &self.languages,
            &self.places,
            &self.outcomes,
            &self.extended,
        ];
        Template {
            created_at,
            kind: REPORT,
            tags: tags.into_iter().flatten().cloned().collect(),
            content: self.content.clone(),
        }
    }
}

/// The results of the relay as an event of `created_at` tells them.
struct Results<'a> {
    r: &'a Observed<'a>,
    created_at: i64,
}

impl<'a> Results<'a> {
    /// The census rows of the check `kind`: of the relay, of its host for `dns`, of the port of its certificate for
    /// `ssl`.
    fn rows(&self, kind: CheckKind) -> impl Iterator<Item = &'a CheckRow> {
        let r = self.r;
        r.checks.iter().filter(move |c| {
            let of = match kind {
                CheckKind::Ssl => {
                    (c.relay, c.host) == (0, r.host) && r.url.tls() && c.port == r.url.port()
                }
                CheckKind::Dns => (c.relay, c.host) == (0, r.host),
                _ => c.relay == r.id.0,
            };
            // From 128 on `method` is collect.
            of && c.kind == kind && c.method < 128
        })
    }

    /// Whether the check of `c` ran: nothing of a skipped or an `unknown` one, nor of an unknown round, is told.
    fn ran(&self, c: &CheckRow) -> bool {
        matches!(c.status, CheckStatus::Ok | CheckStatus::Fail)
            && !self.r.unknown_rounds.contains(&c.round)
    }

    fn fresh(&self, c: &CheckRow) -> bool {
        let age_max_s = match c.kind {
            CheckKind::Write | CheckKind::Stored | CheckKind::Retained => PROBE_AGE_MAX_S,
            _ => AGE_MAX_S,
        };
        seconds(c.at_ms) >= self.created_at - age_max_s
    }

    /// The newest check of `kind`, when it ran and is fresh enough.
    fn newest(&self, kind: CheckKind) -> Option<&'a CheckRow> {
        self.rows(kind)
            .max_by_key(|c| c.at_ms)
            .filter(|c| self.ran(c) && self.fresh(c))
    }

    /// The newest `open` that is `ok`, with its `read`, when no newer check failed to open: a check that did not run
    /// to its end by a fault or a pause of this host leaves the word to the one before it. One without a `read`, as
    /// one still under way, says nothing.
    fn answer(&self) -> Option<(&'a CheckRow, &'a CheckRow)> {
        let (open, read) = self
            .rows(CheckKind::Open)
            .filter(|open| self.ran(open))
            .filter_map(|open| {
                if open.status == CheckStatus::Fail {
                    return Some((open, None));
                }
                let mut reads = self.rows(CheckKind::Read);
                let read = reads.find(|read| read.at_ms == open.at_ms && self.ran(read))?;
                Some((open, Some(read)))
            })
            .max_by_key(|(open, _)| open.at_ms)?;
        self.fresh(open).then_some((open, read?))
    }

    /// The address that the newest `open` reached, with the time of the latest `dns` check that returned it
    /// (docs/spec/census.md#checks, "Address-level checks run on change"); an address that the URL holds has the time
    /// of the `open`.
    fn address(&self) -> Option<(Ipv6Addr, i64)> {
        let open = self
            .rows(CheckKind::Open)
            .filter(|c| c.ip.is_some() && self.ran(c) && self.fresh(c))
            .max_by_key(|c| c.at_ms)?;
        let ip = open.ip?;
        if self.r.url.ip().is_some() {
            return Some((ip, open.at_ms));
        }
        let returned =
            |c: &CheckRow| c.a.iter().any(|a| a.to_ipv6_mapped() == ip) || c.aaaa.contains(&ip);
        let dns = self
            .rows(CheckKind::Dns)
            .filter(|c| returned(c) && self.ran(c) && self.fresh(c))
            .max_by_key(|c| c.at_ms)?;
        Some((ip, dns.at_ms))
    }

    fn parts(&self, p: &Publish) -> Parts {
        let mut out = Parts {
            base: vec![
                tag(["d", &published(self.r.url)]),
                tag(["n", self.r.url.network().as_str()]),
            ],
            ..Parts::default()
        };
        let answer = self.answer();
        if let Some((open, read)) = answer {
            self.answered(open, read, &mut out);
        }
        let written = self.told(CheckKind::Write, "write", &mut out);
        if let Some(ms) = written.and_then(|c| c.ms) {
            out.base.push(tag(["rtt-write", &ms.to_string()]));
        }
        self.told(CheckKind::Stored, "stored", &mut out);
        let retained = self.told(CheckKind::Retained, "retained", &mut out);
        let doc = self.told(CheckKind::Nip11, "nip11", &mut out);
        let stated = doc.and_then(|c| self.document(c, &mut out));
        let read = answer.map(|(_, read)| read);
        let write = self.newest(CheckKind::Write);
        out.requirements = requirements(read, write, stated.as_ref());
        let http = self.told(CheckKind::Http, "http", &mut out);
        if let Some(ssl) = self.told(CheckKind::Ssl, "ssl", &mut out) {
            self.certificate(ssl, &mut out);
        }
        if let Some(dns) = self.told(CheckKind::Dns, "dns", &mut out) {
            names(dns, &mut out);
        }
        self.place(p, &mut out);
        if let Some(server) = http.and_then(|c| c.server.as_deref()) {
            let server: String = server.chars().take(SERVER_CHARS).collect();
            if plain(&server) {
                out.extended.push(tag(["http-server", &server]));
            }
        }
        if let Some(age) = retained.and_then(|c| c.probe_age_s) {
            out.extended.push(tag(["write-age", &age.to_string()]));
        }
        if let Some((_, read)) = answer
            && (read.status, read.events) == (CheckStatus::Ok, Some(0))
        {
            out.extended.push(tag(["read-empty", "1"]));
        }
        if !p.extended {
            out.extended.clear();
        }
        out
    }

    /// The outcome tags of the newest check that counts: `c open` is `ok`, and `c read` is left out when the relay
    /// refused the `REQ` or gave no answer.
    fn answered(&self, open: &CheckRow, read: &CheckRow, out: &mut Parts) {
        // The check that the event rests on has the time of the event.
        let at_s = seconds(open.at_ms);
        let time = (at_s != self.created_at).then(|| at_s.to_string());
        let ok = |check| {
            let mut t = tag(["c", check, "ok"]);
            t.extend(time.clone());
            t
        };
        out.outcomes.push(ok("open"));
        self.median(CheckKind::Open, "rtt-open", out);
        match (read.status, read.reason) {
            (CheckStatus::Ok, _) => {
                out.outcomes.push(ok("read"));
                self.median(CheckKind::Read, "rtt-read", out);
            }
            (_, Some(reason)) if reason.is_answer() && reason != CheckReason::Blocked => {
                let time = time.as_deref().unwrap_or_default();
                let failed = tag(["c", "read", "fail", time, &word(reason)]);
                out.outcomes.push(failed);
            }
            _ => {}
        }
    }

    /// The tag `name` with the median, of the nearest rank, of the `ms` of the `ok` checks of `kind` of the
    /// `RTT_WINDOW_S` before the event. The `ms` of an `open` has no DNS time.
    fn median(&self, kind: CheckKind, name: &str, out: &mut Parts) {
        let within = self.created_at - RTT_WINDOW_S + 1..=self.created_at;
        let mut ms: Vec<u32> = self
            .rows(kind)
            .filter(|c| c.status == CheckStatus::Ok && self.ran(c))
            .filter(|c| within.contains(&seconds(c.at_ms)))
            .filter_map(|c| c.ms)
            .collect();
        ms.sort_unstable();
        let nearest = ms.len().div_ceil(2).checked_sub(1);
        if let Some(ms) = nearest.and_then(|n| ms.get(n)) {
            out.base.push(tag([name, &ms.to_string()]));
        }
    }

    /// Puts the outcome tag of the newest check of `kind` into `out`; returns its row when it is `ok`, which alone
    /// gives value tags.
    fn told(&self, kind: CheckKind, name: &str, out: &mut Parts) -> Option<&'a CheckRow> {
        let c = self.newest(kind)?;
        let time = seconds(c.at_ms).to_string();
        if c.status == CheckStatus::Ok {
            let mut t = tag(["c", name, "ok", &time]);
            if c.reason == Some(CheckReason::AfterAuth) {
                t.push(word(CheckReason::AfterAuth));
            }
            out.outcomes.push(t);
            return Some(c);
        }
        // The dial guard refused the address: a rule of this host, no fact of the relay.
        let reason = c.reason.filter(|r| *r != CheckReason::BlockedAddress)?;
        let why = c
            .verify
            .and_then(verified)
            .map_or_else(|| word(reason), str::to_owned);
        let mut t = tag(["c", name, "fail", &time, &why]);
        t.extend(match reason {
            CheckReason::Http => c.http_status.map(|status| status.to_string()),
            CheckReason::Pow => bits(&c.reason_text).map(|bits| bits.to_string()),
            _ => None,
        });
        out.outcomes.push(t);
        None
    }

    /// The tags and the `content` of the NIP-11 document that the check `c` got; returns its `limitation`. A
    /// `min_pow_difficulty` that is absent there is 0, and one of a wrong type says nothing.
    fn document(&self, c: &CheckRow, out: &mut Parts) -> Option<Limitation> {
        let doc = self.r.docs.iter().find(|d| Some(d.sha256) == c.doc);
        let body = &doc?.body;
        let doc = nip11::parse(body).ok()?;
        let wrong = nip11::conformance(&doc, true)
            .iter()
            .any(|code| code == "type:limitation.min_pow_difficulty");
        let lists = nip11::lists(&doc);
        out.topics = texts(&lists.tags).map(|t| tag(["t", t])).collect();
        let languages: Vec<String> = lists
            .language_tags
            .iter()
            .filter_map(|t| language(t))
            .collect();
        out.languages = texts(&languages)
            .map(|l| tag(["l", l, LANGUAGES]))
            .collect();
        if !out.languages.is_empty() {
            out.languages.insert(0, tag(["L", LANGUAGES]));
        }
        out.extended
            .extend(texts(&lists.attributes).map(|t| tag(["W", t])));
        let facts = nip11::extract(doc);
        let mut met = HashSet::new();
        out.nips = facts
            .declared_nips
            .unwrap_or_default()
            .into_iter()
            .filter(|nip| met.insert(*nip))
            .take(LIST_MAX)
            .map(|nip| tag(["N", &nip.to_string()]))
            .collect();
        // A part of a longer text would name another software.
        let software = facts.software.filter(|s| plain(s));
        out.software = software.map(|s| tag(["s", &s])).into_iter().collect();
        if body.len() <= CONTENT_MAX {
            out.content.clone_from(body);
        }
        let mut stated = facts.limitation?;
        if !wrong {
            stated.min_pow_difficulty.get_or_insert(0);
        }
        Some(stated)
    }

    fn certificate(&self, c: &CheckRow, out: &mut Parts) {
        let cert = self.r.certs.iter().find(|k| Some(k.fingerprint) == c.cert);
        let tags = &mut out.extended;
        if let Some(cert) = cert {
            tags.push(tag(["ssl-expires", &cert.not_after.to_string()]));
            if plain(&cert.issuer_org) {
                tags.push(tag(["ssl-issuer", &cert.issuer_org]));
            }
        }
        if let Some(version) = &c.tls_version {
            tags.push(tag(["ssl-protocol", version]));
        }
        if let Some(fingerprint) = c.cert {
            let hex: String = fingerprint.iter().map(|b| format!("{b:02x}")).collect();
            tags.push(tag(["ssl-fingerprint", &hex]));
        }
    }

    /// `net` and `geo`: each `ok` when its database answered for the address, also with no value. An address of a CDN
    /// is that of an edge: it says no place of the relay.
    fn place(&self, p: &Publish, out: &mut Parts) {
        let Some((ip, at_ms)) = self.address() else {
            return;
        };
        let time = seconds(at_ms).to_string();
        if let Some(net) = self.r.asn.iter().find(|i| i.ip == ip) {
            out.outcomes.push(tag(["c", "net", "ok", &time]));
            let tags = &mut out.extended;
            tags.push(tag(["net-ip", &ip.to_canonical().to_string()]));
            for (name, value) in [("net-prefix", &net.prefix), ("net-asn-org", &net.as_org)] {
                if plain(value) {
                    tags.push(tag([name, value]));
                }
            }
            if let Some(asn) = net.asn {
                tags.push(tag(["L", AS_NUMBERS]));
                tags.push(tag(["l", &asn.to_string(), AS_NUMBERS]));
            }
            if plain(&net.cdn) {
                tags.push(tag(["net-cdn", &net.cdn]));
            }
        }
        if let Some(geo) = self.r.geo.iter().find(|i| i.ip == ip) {
            out.outcomes.push(tag(["c", "geo", "ok", &time]));
            if !geo.cdn.is_empty() {
                return;
            }
            if let (Some(lat), Some(lon)) = (geo.lat, geo.lon) {
                let chars = precision(geo.accuracy_km, p.geohash_precision);
                let cell = geohash(lat.into(), lon.into(), chars);
                let prefixes = (1..=chars).rev().filter_map(|n| cell.get(..n));
                out.places = prefixes.map(|g| tag(["g", g])).collect();
            }
            if let Some(country) = geo.country.and_then(|c| String::from_utf8(c.to_vec()).ok()) {
                out.extended.push(tag(["L", COUNTRIES]));
                out.extended.push(tag(["l", &country, COUNTRIES]));
            }
        }
    }
}

/// The `R` tags (docs/spec/nip66.md#layer-1, "`R` derivation"), from the `read` and the `write` that count and the
/// `limitation` of the NIP-11 document. A measured answer wins, and what the relay states decides only without one. A
/// refusal of the write can be about the kind of the probe, so it says nothing of `auth` and `writes`.
fn requirements(
    read: Option<&CheckRow>,
    write: Option<&CheckRow>,
    stated: Option<&Limitation>,
) -> Vec<Tag> {
    let failed = |c: Option<&CheckRow>, reason| {
        c.is_some_and(|c| (c.status, c.reason) == (CheckStatus::Fail, Some(reason)))
    };
    let taken = write.is_some_and(|c| c.status == CheckStatus::Ok);
    let anonymous = taken && write.is_some_and(|c| c.reason != Some(CheckReason::AfterAuth));
    let open = read.is_some_and(|c| c.status == CheckStatus::Ok && !c.auth_challenge);

    let auth = if failed(read, CheckReason::AuthRequired) {
        Some(true)
    } else {
        // An empty answer after a challenge can hide what the relay holds, and one that takes a write only after AUTH
        // answers anonymous reads.
        let writes = anonymous || stated.and_then(|l| l.auth_required) == Some(false);
        (open && writes).then_some(false)
    };
    let payment = if failed(write, CheckReason::PaymentRequired) {
        Some(true)
    } else if taken {
        Some(false)
    } else {
        stated.and_then(|l| l.payment_required)
    };
    let writes = match anonymous {
        true => Some(false),
        false => stated.and_then(|l| l.restricted_writes),
    };
    // The bits: `None`, no requirement known; `Some(None)`, one with no number.
    let pow = if failed(write, CheckReason::Pow) {
        Some((true, write.and_then(|c| bits(&c.reason_text))))
    } else if taken {
        Some((false, None))
    } else {
        let least = stated.and_then(|l| l.min_pow_difficulty);
        least.map(|b| (b > 0, Some(b).filter(|b| *b <= BITS_MAX)))
    };

    let of = |name: &str, needed: Option<bool>| {
        let needed = needed?;
        Some(tag([
            "R",
            &format!("{}{name}", if needed { "" } else { "!" }),
        ]))
    };
    let mut pow_tag = of("pow", pow.map(|(needed, _)| needed));
    if let (Some(t), Some((true, Some(bits)))) = (&mut pow_tag, pow) {
        t.push(bits.to_string());
    }
    let tags = [
        of("auth", auth),
        of("payment", payment),
        of("writes", writes),
        pow_tag,
    ];
    tags.into_iter().flatten().collect()
}

/// The difficulty that the refusal `text` of a write asks for: its largest number that a difficulty can be. The number
/// of the refused event, which some relays name too, is smaller.
fn bits(text: &str) -> Option<u64> {
    let numbers = text.split(|c: char| !c.is_ascii_digit());
    let numbers = numbers.filter_map(|n| n.parse().ok());
    numbers.filter(|n| (1..=BITS_MAX).contains(n)).max()
}

/// The records of the name of the host.
fn names(c: &CheckRow, out: &mut Parts) {
    let a = c.a.iter().map(|ip| ("dns-a", ip.to_string()));
    let aaaa = c.aaaa.iter().map(|ip| ("dns-aaaa", ip.to_string()));
    let tags = a.take(ADDRESSES_MAX).chain(aaaa.take(ADDRESSES_MAX));
    out.extended.extend(tags.map(|(name, ip)| tag([name, &ip])));
    if let Some(cname) = c.cname.as_deref().filter(|name| plain(name)) {
        out.extended.push(tag(["dns-cname", cname]));
    }
}

/// The published reason of a certificate that does not verify; `None`: the handshake itself failed.
fn verified(v: Verify) -> Option<&'static str> {
    match v {
        Verify::Expired => Some("expired"),
        Verify::NotYetValid => Some("not-yet-valid"),
        Verify::Hostname => Some("hostname"),
        Verify::Untrusted => Some("untrusted"),
        Verify::SelfSigned => Some("self-signed"),
        Verify::IncompleteChain => Some("incomplete-chain"),
        Verify::Revoked => Some("revoked"),
        Verify::Ok | Verify::Error => None,
    }
}

/// A text of someone else that a tag can hold whole.
fn plain(text: &str) -> bool {
    !text.is_empty() && text.chars().count() <= TEXT_CHARS && !text.contains(char::is_control)
}

/// The texts of `list` that a tag can hold, each once.
fn texts(list: &[String]) -> impl Iterator<Item = &str> {
    let mut met = HashSet::new();
    list.iter()
        .map(String::as_str)
        .filter(move |t| plain(t) && met.insert(*t))
        .take(LIST_MAX)
}

/// The language code of an IETF language tag: `en` of `en-419`; `None` for one that has none of two letters, as `*`.
fn language(tag: &str) -> Option<String> {
    let code = tag.split('-').next()?;
    (code.len() == 2 && code.bytes().all(|b| b.is_ascii_alphabetic()))
        .then(|| code.to_ascii_lowercase())
}

/// The characters of the first `g`: as many as leave the cell not smaller than the accuracy radius, measured by its
/// diagonal at the equator, and at most `most` (docs/spec/census.md#geo).
fn precision(accuracy_km: Option<u16>, most: usize) -> usize {
    /// The diagonal, in whole km, of a cell of 1 to 6 characters.
    const CELLS_KM: [u16; 6] = [7_071, 1_399, 221, 43, 6, 1];
    match accuracy_km {
        None | Some(0) => most,
        Some(km) => most.min(CELLS_KM.iter().filter(|cell| **cell >= km).count()),
    }
}

/// The profile of a key.
#[derive(Serialize)]
struct Profile<'a> {
    #[serde(skip_serializing_if = "Option::is_none")]
    name: Option<&'a str>,
    #[serde(skip_serializing_if = "Option::is_none")]
    about: Option<String>,
    website: &'a str,
    #[serde(skip_serializing_if = "Option::is_none")]
    nip05: Option<&'a str>,
}

impl Profile<'_> {
    fn event(&self, created_at: u64) -> Template {
        Template {
            created_at,
            kind: PROFILE,
            tags: Vec::new(),
            // Texts alone: no value here fails to serialize.
            content: serde_json::to_string(self).unwrap_or_default(),
        }
    }
}

impl Publish {
    /// The checks that run, by the names of docs/spec/nip66.md#layer-2, each with its clearnet timeout when it has one
    /// of its own.
    fn checks(&self) -> Vec<(&'static str, Option<Duration>)> {
        let mut out = vec![("open", Some(OPEN_TIMEOUT)), ("read", Some(READ_TIMEOUT))];
        if self.write_probe {
            out.extend(["write", "stored", "retained"].map(|name| (name, Some(PROBE_TIMEOUT))));
        }
        out.extend([
            ("nip11", Some(fetch::TIMEOUT)),
            ("http", None),
            ("ssl", Some(OPEN_TIMEOUT)),
            ("dns", Some(records::TIMEOUT)),
        ]);
        out.extend(self.asn.as_ref().map(|_| ("net", None)));
        out.extend(self.geo.as_ref().map(|_| ("geo", None)));
        out
    }

    /// The 30166 of a relay that answered every check, with only what no limit takes out: by it `config check` says which
    /// publish relays get none (docs/spec/nip66.md#size). The one of a relay that answered fewer is smaller.
    pub fn smallest(&self) -> Template {
        /// Of ten digits, as each time of an event.
        const TIME: u64 = 2_000_000_000;
        let mut base = vec![
            tag(["d", "wss://relay.example.com/"]),
            tag(["n", "clearnet"]),
        ];
        base.extend(["rtt-open", "rtt-read"].map(|name| tag([name, "100"])));
        if self.write_probe {
            base.push(tag(["rtt-write", "100"]));
        }
        let time = TIME.to_string();
        let checks = self.checks();
        let parts = Parts {
            base,
            requirements: ["!auth", "!payment", "!writes", "!pow"]
                .map(|value| tag(["R", value]))
                .into(),
            outcomes: checks
                .iter()
                .map(|(name, _)| tag(["c", name, "ok", &time]))
                .collect(),
            ..Parts::default()
        };
        parts.template(TIME)
    }

    /// The 10166 (docs/spec/nip66.md#announcement).
    pub fn announcement(&self, created_at: u64) -> Template {
        let checks = self.checks();
        let mut tags = vec![tag(["frequency", &FREQUENCY_S.to_string()])];
        tags.extend(checks.iter().map(|(name, _)| tag(["c", name])));
        tags.extend(checks.iter().filter_map(|(name, timeout)| {
            let ms = timeout.as_ref()?.as_millis().to_string();
            Some(tag(["timeout", name, &ms]))
        }));
        if self.extended {
            tags.push(tag(["extension", FORMAT, FORMAT_PAGE]));
            for (check, edition) in [("geo", &self.geo), ("net", &self.asn)] {
                tags.extend(edition.as_ref().map(|e| tag(["source", check, e])));
            }
        }
        tags.push(tag(["method", METHOD_PAGE]));
        tags.extend(self.vantage.as_ref().map(|cell| tag(["g", cell])));
        Template {
            created_at,
            kind: ANNOUNCEMENT,
            tags,
            content: String::new(),
        }
    }

    /// The kind 10002: the publish relays and the archive relay of this installation, marked `write`, but one with a
    /// secret path; `None` with no relay to name.
    pub fn relay_list(&self, created_at: u64) -> Option<Template> {
        let relays = self.relays.iter().map(|(url, _)| url);
        let served = self
            .served_at
            .iter()
            .filter(|own| relays.clone().all(|url| url != *own));
        let named = relays
            .clone()
            .chain(served)
            .filter(|url| !url.secret_path());
        let tags: Vec<Tag> = named
            .map(|url| tag(["r", &published(url), "write"]))
            .collect();
        (!tags.is_empty()).then_some(Template {
            created_at,
            kind: RELAY_LIST,
            tags,
            content: String::new(),
        })
    }

    /// The kind 0 of the signing key (docs/spec/nip66.md#monitor-identity): no name is made up.
    pub fn profile(&self, created_at: u64) -> Template {
        let mut about = format!(
            "NIP-66 relay monitor, run with BigBrotr {}. Operators: {OPERATORS_PAGE}",
            bigbrotr_net::VERSION
        );
        if let Some(contact) = &self.contact {
            about.push_str(" · Contact: ");
            about.push_str(contact);
        }
        Profile {
            name: self.name.as_deref(),
            about: Some(about),
            website: METHOD_PAGE,
            nip05: self.nip05.as_deref(),
        }
        .event(created_at)
    }
}

/// The kind 0 of the probe key: it names no other key and nobody (docs/spec/census.md#write-probe).
pub fn probe_profile(created_at: u64) -> Template {
    Profile {
        name: Some("BigBrotr write probe"),
        about: None,
        website: OPERATORS_PAGE,
        nip05: None,
    }
    .event(created_at)
}
