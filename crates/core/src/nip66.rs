//! What this installation says of relays to others, in the form of NIP-66: which relay has an event, what the event holds,
//! and what no event ever holds. It takes values and gives unsigned events; who reads, signs and sends is not known here.
//!
//! An event says that the relay answered at its `created_at`. So a relay that does not answer has none, and the one
//! before runs out: no event here ever says "down".

use core::net::IpAddr;
use std::collections::{BTreeMap, HashSet};

use serde_json::{Value, json};

use crate::pace::OwnHosts;
use crate::relay_check::State;
use crate::relay_fact::{FactName, field};
use crate::said::addresses;
use crate::sign::Template;
use crate::url::{RelayUrl, canonical};
use crate::{Event, EventId, Kind, PubKey, RelayId};

pub const RELAY: Kind = Kind(30_166);
pub const MONITOR: Kind = Kind(10_166);
pub const RELAY_LIST: Kind = Kind(10_002);
pub const PROFILE: Kind = Kind(0);

/// A relay that answers has a new event this often.
pub const FREQUENCY_S: i64 = 3_600;
/// An event without a newer one is over after this.
pub const LIFE_S: i64 = 3 * FREQUENCY_S;
/// What a check saw is told no longer than this.
const CHECK_AGE_S: i64 = 8 * 3_600;
/// The same of a fact that is asked once a day.
const FACT_AGE_S: i64 = 25 * 3_600;

/// The form of our own tags, and its name in the 10166.
pub const FORM: &str = "bigbrotr-1";

/// Entries of one list, and characters of one text, of somebody else.
const LIST_MAX: usize = 64;
const TEXT_MAX: usize = 128;
const DOCUMENT_MAX: usize = 16 << 10;
const ADDRESSES_MAX: usize = 4;
/// The numbers of NIPs that stay when an event is too large for a relay.
const NIPS_KEPT: usize = 20;
/// The letters of a place: a region, never a house.
const PLACE_MAX: usize = 4;
/// No proof of work is above the bits of an id.
const BITS_MAX: u64 = 256;

const LANGUAGES: &str = "ISO-639-1";
const COUNTRIES: &str = "ISO-3166-1";
const AS_NUMBERS: &str = "IANA-asn";

type Tag = Vec<String>;

fn tag<const N: usize>(parts: [&str; N]) -> Tag {
    parts.map(str::to_owned).to_vec()
}

/// How a relay stands when somebody asks whether it has an event. Times in Unix milliseconds.
#[derive(Clone, Copy, Debug)]
pub struct Candidate<'a> {
    pub relay: RelayId,
    pub url: &'a RelayUrl,
    pub state: State,
    /// Nobody knows how it stands from here on.
    pub until_ms: i64,
    /// Its last answer, and the next time that it is looked at.
    pub answered_ms: i64,
    pub next_ms: i64,
    /// It is known to be a relay of its own, and no second address of another one.
    pub is_its_own: bool,
    /// It has a place among those that are read: whoever invents relays by the thousand makes no events here.
    pub is_read: bool,
    /// Live hears it now.
    pub is_heard: bool,
    /// The `created_at` of its last event, in Unix seconds.
    pub told_s: Option<i64>,
}

/// Whether the relay has an event. What is not known to be good has none: a new state or a new doubt says nothing until
/// somebody writes here that it does.
pub fn has_event(c: &Candidate<'_>, own_hosts: &OwnHosts, now_ms: i64) -> bool {
    // Else it would look gone to others each time before it is looked at again.
    let is_seen_again = c.is_heard || c.next_ms < c.answered_ms + LIFE_S * 1_000;
    matches!(c.state, State::Online | State::AuthRequired)
        && now_ms < c.until_ms
        && c.is_its_own
        && c.is_read
        && is_seen_again
        && !c.url.secret_path()
        && !own_hosts.hold(c.url)
}

/// Whether its event is made in the round from `last_ms` to `now_ms`. Each relay has its own minute of the hour, so that
/// two thousand are no burst; one that has no event, or missed its minute, waits for none.
pub fn is_due(c: &Candidate<'_>, last_ms: i64, now_ms: i64) -> bool {
    let Some(told_s) = c.told_s else {
        return true;
    };
    let every_ms = FREQUENCY_S * 1_000;
    let minute_ms = (i64::from(c.relay.0.wrapping_mul(2_654_435_761)) * every_ms) >> 32;
    let hours = |ms: i64| (ms - minute_ms).div_euclid(every_ms);
    let is_late = now_ms / 1_000 - told_s > 2 * FREQUENCY_S;
    c.answered_ms / 1_000 > told_s && (is_late || hours(last_ms) < hours(now_ms))
}

/// What the checks of 24 hours saw: those that connected, and not what live hears.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Checks {
    /// Unix seconds of the newest one that opened.
    pub opened_s: Option<i64>,
    /// Medians, in milliseconds: to open, and from the question to the first answer.
    pub open_ms: Option<u32>,
    pub read_ms: Option<u32>,
}

/// What this installation alone can say of a relay.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Own {
    /// The different events that it found there.
    pub events: Option<u64>,
    /// Unix seconds.
    pub known_since_s: Option<i64>,
    /// Of 30 days, in thousandths: the time that somebody looked, and how much of it the relay was online.
    pub looked: Option<u32>,
    pub online: Option<u32>,
}

/// What is known of a relay whose event is made.
#[derive(Clone, Debug)]
pub struct Known<'a> {
    pub url: &'a RelayUrl,
    pub state: State,
    /// Unix seconds of its last answer.
    pub answered_s: i64,
    pub checks: Checks,
    /// Each with the Unix seconds at which it was last seen so.
    pub facts: BTreeMap<FactName, (Value, i64)>,
    pub own: Own,
}

/// What this installation asks of the relays: their events are counted among these alone.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Asked {
    pub is_all_kinds: bool,
    /// The oldest `created_at` that it asks for, in Unix seconds; 0: all.
    pub since_s: u64,
}

/// What a relay takes, by its own document.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Limits {
    pub max_event_tags: Option<u64>,
    /// Of the whole `EVENT` message.
    pub max_message_length: Option<u64>,
}

impl Limits {
    /// Of the value of a document.
    pub fn of(document: &Value) -> Limits {
        let stated = |name| field(document, name).and_then(Value::as_u64);
        Limits {
            max_event_tags: stated("limitation/max_event_tags"),
            max_message_length: stated("limitation/max_message_length"),
        }
    }

    pub fn strictest(self, other: Limits) -> Limits {
        let least = |a: Option<u64>, b: Option<u64>| a.into_iter().chain(b).min();
        Limits {
            max_event_tags: least(self.max_event_tags, other.max_event_tags),
            max_message_length: least(self.max_message_length, other.max_message_length),
        }
    }

    pub fn hold(self, event: &Template) -> bool {
        let within = |size: usize, most: Option<u64>| {
            most.is_none_or(|most| u64::try_from(size).is_ok_and(|size| size <= most))
        };
        within(event.tags.len(), self.max_event_tags)
            && within(message_length(event), self.max_message_length)
    }
}

/// The bytes of `["EVENT",<event>]` once it is signed.
fn message_length(event: &Template) -> usize {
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

/// `url` in an event: the root with its `/`.
fn named(url: &RelayUrl) -> String {
    match url.path() {
        "" => format!("{}/", url.as_str()),
        _ => url.as_str().to_owned(),
    }
}

/// `kind:d`, under which relays keep one event of a key.
pub fn address(event: &Template) -> String {
    let d = event.tags.iter().find(|t| t[0] == "d");
    format!("{}:{}", event.kind.0, d.map_or("", |t| t[1].as_str()))
}

pub fn address_of(url: &RelayUrl) -> String {
    format!("{}:{}", RELAY.0, named(url))
}

/// The tags of an event, in their order, by what a relay with low limits can lose.
#[derive(Clone, Debug, Default)]
struct Parts {
    /// What every event has: the relay, its times, how it stands, and what was checked.
    base: Vec<Tag>,
    checks: Vec<Tag>,
    nips: Vec<Tag>,
    software: Vec<Tag>,
    topics: Vec<Tag>,
    languages: Vec<Tag>,
    places: Vec<Tag>,
    ours: Vec<Tag>,
    document: String,
}

/// What an event loses, one after the other, until each relay that it goes to takes it.
const LOSES: [fn(&mut Parts); 9] = [
    |p| p.ours.clear(),
    |p| p.places.truncate(1),
    |p| p.nips.truncate(NIPS_KEPT),
    |p| p.document.clear(),
    |p| p.nips.clear(),
    |p| p.topics.clear(),
    |p| p.languages.clear(),
    |p| p.software.clear(),
    |p| p.places.clear(),
];

impl Parts {
    fn event(&self, created_at: u64) -> Template {
        let tags = [
            &self.base,
            &self.nips,
            &self.software,
            &self.topics,
            &self.languages,
            &self.places,
            &self.checks,
            &self.ours,
        ];
        Template {
            created_at,
            kind: RELAY,
            tags: tags.into_iter().flatten().cloned().collect(),
            content: self.document.clone(),
        }
    }
}

/// The event of a relay, and which of `to`, by place, get it: a relay that takes not even the smallest form gets none, and
/// takes nothing from the others. `asked`: `None` when no past is asked of the relays, and then no count is one.
pub fn relay_event(
    known: &Known<'_>,
    asked: Option<Asked>,
    to: &[Limits],
    now_s: i64,
) -> (Template, Vec<usize>) {
    let mut parts = parts(known, asked, now_s);
    let created_at = u64::try_from(known.answered_s).unwrap_or(0);
    let smallest = Parts {
        base: parts.base.clone(),
        checks: parts.checks.clone(),
        ..Parts::default()
    };
    let smallest = smallest.event(created_at);
    let takes: Vec<usize> = (0..to.len()).filter(|&i| to[i].hold(&smallest)).collect();
    let limits = takes
        .iter()
        .fold(Limits::default(), |all, &i| all.strictest(to[i]));
    let mut event = parts.event(created_at);
    for lose in LOSES {
        if limits.hold(&event) {
            break;
        }
        lose(&mut parts);
        event = parts.event(created_at);
    }
    (event, takes)
}

fn parts(known: &Known<'_>, asked: Option<Asked>, now_s: i64) -> Parts {
    let mut out = Parts {
        base: vec![
            tag(["d", &named(known.url)]),
            tag(["n", known.url.network().as_str()]),
        ],
        ..Parts::default()
    };
    checks(known, now_s, &mut out);
    let fact = |name| {
        let (value, seen_s) = known.facts.get(&name)?;
        (now_s - seen_s <= FACT_AGE_S).then_some((value, *seen_s))
    };
    let document = fact(FactName::Document).filter(|(v, _)| v["doc"].is_object());
    if let Some((value, seen_s)) = document {
        out.checks.push(ok("nip11", seen_s));
        of_document(value, &mut out);
    }
    let requires = requirements(known.state, document.map(|(value, _)| value));
    out.base.extend(requires);
    if let Some((value, seen_s)) = fact(FactName::Server) {
        out.checks.push(ok("http", seen_s));
        out.ours.extend(text("http-server", &value["server"]));
    }
    if let Some((value, seen_s)) = fact(FactName::Certificate) {
        of_certificate(value, seen_s, &mut out);
    }
    if let Some((value, seen_s)) = fact(FactName::Addresses) {
        out.checks.push(ok("dns", seen_s));
        for (name, key) in [("dns-a", "a"), ("dns-aaaa", "aaaa")] {
            let addresses = value[key].as_array().into_iter().flatten();
            let tags = addresses.filter_map(|ip| text(name, ip));
            out.ours.extend(tags.take(ADDRESSES_MAX));
        }
        out.ours.extend(text("dns-cname", &value["cname"]));
    }
    if let Some((value, seen_s)) = fact(FactName::Network) {
        out.checks.push(ok("net", seen_s));
        for (name, key) in [
            ("net-prefix", "prefix"),
            ("net-asn-org", "company"),
            ("net-cdn", "cdn"),
        ] {
            out.ours.extend(text(name, &value[key]));
        }
        if let Some(asn) = value["asn"].as_u64() {
            out.ours.push(tag(["L", AS_NUMBERS]));
            out.ours.push(tag(["l", &asn.to_string(), AS_NUMBERS]));
        }
    }
    if let Some((value, seen_s)) = fact(FactName::Country) {
        out.checks.push(ok("geo", seen_s));
        out.places = places(value);
        if let Some(country) = value["country"].as_str() {
            out.ours.push(tag(["L", COUNTRIES]));
            out.ours.push(tag(["l", country, COUNTRIES]));
        }
    }
    ours(&known.own, asked, &mut out.ours);
    out
}

fn ok(check: &str, at_s: i64) -> Tag {
    tag(["c", check, "ok", &at_s.to_string()])
}

/// How it opened and what it said to a question, in the words of NIP-66. A relay whose new connections fail while live
/// hears it has no word about them: others read `open` `fail` as "down".
fn checks(known: &Known<'_>, now_s: i64, out: &mut Parts) {
    let seen = &known.checks;
    let Some(at_s) = seen.opened_s.filter(|s| now_s - s <= CHECK_AGE_S) else {
        return;
    };
    out.checks.push(ok("open", at_s));
    let rtt = |name, ms: Option<u32>| ms.map(|ms| tag([name, &ms.to_string()]));
    out.base.extend(rtt("rtt-open", seen.open_ms));
    if known.state == State::AuthRequired {
        let word = ["c", "read", "fail", &at_s.to_string(), "auth-required"];
        out.checks.push(tag(word));
    } else {
        out.checks.push(ok("read", at_s));
        out.base.extend(rtt("rtt-read", seen.read_ms));
    }
}

fn of_document(value: &Value, out: &mut Parts) {
    let list = |name| {
        let list = field(value, name).and_then(Value::as_array);
        list.into_iter().flatten()
    };
    let mut met = HashSet::new();
    let nips = list("supported_nips").filter_map(Value::as_u64);
    out.nips = nips
        .filter(|n| met.insert(*n))
        .take(LIST_MAX)
        .map(|n| tag(["N", &n.to_string()]))
        .collect();
    out.software = field(value, "software")
        .and_then(|s| text("s", s))
        .into_iter()
        .collect();
    out.topics = each("t", list("tags"));
    let mut met = HashSet::new();
    out.languages = list("language_tags")
        .filter_map(|l| language(l.as_str()?))
        .filter(|l| met.insert(l.clone()))
        .take(LIST_MAX)
        .map(|l| tag(["l", &l, LANGUAGES]))
        .collect();
    if !out.languages.is_empty() {
        out.languages.insert(0, tag(["L", LANGUAGES]));
    }
    out.ours.extend(each("W", list("attributes")));
    // The key in it is that of a person, whom some clients call when they meet it.
    let mut document = value["doc"].clone();
    if let Value::Object(fields) = &mut document {
        fields.remove("pubkey");
    }
    out.document = Some(document.to_string())
        .filter(|d| d.len() <= DOCUMENT_MAX)
        .unwrap_or_default();
}

/// What the relay asks of a client: how it answered wins over what its document says.
fn requirements(state: State, document: Option<&Value>) -> Vec<Tag> {
    let says = |name: &str| document.and_then(|d| field(d, &format!("limitation/{name}")));
    let is = |name: &str| says(name).and_then(Value::as_bool);
    let auth = match state {
        State::AuthRequired => Some(true),
        // It answers a question without a login; what it wants for a write only its document says.
        _ => is("auth_required").filter(|needs| !needs),
    };
    let word = |name: &str, needs: Option<bool>| {
        needs.map(|needs| tag(["R", &format!("{}{name}", if needs { "" } else { "!" })]))
    };
    let pow = says("min_pow_difficulty").and_then(Value::as_u64);
    let mut out: Vec<Tag> = [
        word("auth", auth),
        word("payment", is("payment_required")),
        word("writes", is("restricted_writes")),
        word("pow", pow.map(|bits| bits > 0)),
    ]
    .into_iter()
    .flatten()
    .collect();
    if let (Some(bits @ 1..=BITS_MAX), Some(last)) = (pow, out.last_mut()) {
        last.push(bits.to_string());
    }
    out
}

fn of_certificate(value: &Value, seen_s: i64, out: &mut Parts) {
    let verify = value["verify"].as_str().unwrap_or("bad");
    if verify != "ok" {
        let (at, why) = (seen_s.to_string(), verify.replace('_', "-"));
        out.checks.push(tag(["c", "ssl", "fail", &at, &why]));
        return;
    }
    out.checks.push(ok("ssl", seen_s));
    if let Some(ms) = value["not_after_ms"].as_i64() {
        out.ours
            .push(tag(["ssl-expires", &(ms / 1_000).to_string()]));
    }
    for (name, key) in [
        ("ssl-issuer", "issuer"),
        ("ssl-protocol", "protocol"),
        ("ssl-fingerprint", "fingerprint"),
    ] {
        out.ours.extend(text(name, &value[key]));
    }
}

/// The place, as exact as its file is, then each larger one around it, for who searches by the first letters.
fn places(country: &Value) -> Vec<Tag> {
    let (Some(lat), Some(lon)) = (country["lat"].as_f64(), country["lon"].as_f64()) else {
        return Vec::new();
    };
    let letters = exactness(country["accuracy_km"].as_u64());
    let cell = geohash(lat, lon, letters);
    let sizes = (1..=letters).rev();
    sizes
        .filter_map(|n| cell.get(..n))
        .map(|g| tag(["g", g]))
        .collect()
}

/// As many letters as leave a cell that is not smaller than what the file may be off; 2 when nobody knows that.
fn exactness(accuracy_km: Option<u64>) -> usize {
    /// Across a cell of 1 to 4 letters.
    const ACROSS_KM: [u64; PLACE_MAX] = [7_071, 1_399, 221, 43];
    match accuracy_km {
        None | Some(0) => 2,
        Some(km) => ACROSS_KM.iter().filter(|&&across| across >= km).count(),
    }
}

/// The cell of `letters` letters that holds the place: base 32, five bits a letter, the longitude first.
pub fn geohash(lat: f64, lon: f64, letters: usize) -> String {
    const ALPHABET: &[u8; 32] = b"0123456789bcdefghjkmnpqrstuvwxyz";
    let mut cell = [(-180.0, 180.0, lon), (-90.0, 90.0, lat)];
    let mut out = String::with_capacity(letters);
    let mut axis = 0;
    for _ in 0..letters {
        let mut letter = 0;
        for _ in 0..5 {
            let (low, high, value) = &mut cell[axis];
            let middle = f64::midpoint(*low, *high);
            let upper = *value >= middle;
            *(if upper { low } else { high }) = middle;
            letter = letter * 2 + usize::from(upper);
            axis = 1 - axis;
        }
        out.push(char::from(ALPHABET[letter]));
    }
    out
}

/// What only who stores the events and looks all the time can say. A count is beside what was asked for, and a share beside
/// the time that somebody looked: two installations that differ in these differ in the number, and not in the relay.
fn ours(own: &Own, asked: Option<Asked>, out: &mut Vec<Tag>) {
    if let (Some(events), Some(asked)) = (own.events, asked) {
        let kinds = if asked.is_all_kinds { "all" } else { "some" };
        let since = asked.since_s.to_string();
        out.push(tag(["events-found", &events.to_string(), kinds, &since]));
    }
    if let Some(since_s) = own.known_since_s {
        out.push(tag(["known-since", &since_s.to_string()]));
    }
    if let (Some(online), Some(looked)) = (own.online, own.looked) {
        let share =
            |thousandths: u32| format!("{}.{:03}", thousandths / 1_000, thousandths % 1_000);
        out.push(tag(["online-30-days", &share(online), &share(looked)]));
    }
}

/// A text of somebody else that fits whole into a tag: a part of it would be another text.
fn is_plain(text: &str) -> bool {
    !text.is_empty() && text.chars().count() <= TEXT_MAX && !text.contains(char::is_control)
}

fn text(name: &str, value: &Value) -> Option<Tag> {
    let value = value.as_str().filter(|t| is_plain(t))?;
    Some(tag([name, value]))
}

fn each<'a>(name: &str, list: impl Iterator<Item = &'a Value>) -> Vec<Tag> {
    let mut met = HashSet::new();
    let tags = list.filter_map(|value| text(name, value));
    tags.filter(|t| met.insert(t.clone()))
        .take(LIST_MAX)
        .collect()
}

/// `en` of `en-419`; `None` of what names no language of two letters, as `*`.
fn language(tag: &str) -> Option<String> {
    let code = tag.split('-').next()?;
    (code.len() == 2 && code.bytes().all(|b| b.is_ascii_alphabetic()))
        .then(|| code.to_ascii_lowercase())
}

/// Who publishes, and how it looks.
#[derive(Clone, Debug, Default)]
pub struct Monitor {
    /// Each check, with its timeout in milliseconds when it has one of its own.
    pub checks: Vec<(&'static str, Option<u128>)>,
    /// Where it looks from, as a geohash.
    pub place: Option<String>,
    /// The relays that the user named, and the one of this installation.
    pub relays: Vec<RelayUrl>,
    pub name: Option<String>,
    pub nip05: Option<String>,
    pub about: String,
    /// The pages that say how it looks, and what our own tags are.
    pub method: String,
    pub form: String,
}

impl Monitor {
    /// The three events that say who publishes. Without a relay to name there is no list of them.
    pub fn events(&self, own_hosts: &OwnHosts, now_s: i64) -> Vec<Template> {
        let event = |kind, tags, content| Template {
            created_at: u64::try_from(now_s).unwrap_or(0),
            kind,
            tags,
            content,
        };
        let mut tags = vec![tag(["frequency", &FREQUENCY_S.to_string()])];
        tags.extend(self.checks.iter().map(|(name, _)| tag(["c", name])));
        tags.extend(self.checks.iter().filter_map(|(name, ms)| {
            let ms = (*ms)?.to_string();
            Some(tag(["timeout", name, &ms]))
        }));
        tags.extend(self.place.iter().map(|cell| tag(["g", cell])));
        tags.push(tag(["method", &self.method]));
        tags.push(tag(["extension", FORM, &self.form]));
        let mut profile = json!({"about": self.about, "website": self.method});
        for (key, value) in [("name", &self.name), ("nip05", &self.nip05)] {
            if let Some(value) = value {
                profile[key] = json!(value);
            }
        }
        let mut met = HashSet::new();
        let relays = self.relays.iter();
        let relays: Vec<Tag> = relays
            .filter(|url| !url.secret_path() && !own_hosts.hold(url) && met.insert(*url))
            .map(|url| tag(["r", &named(url), "write"]))
            .collect();
        let mut out = vec![
            event(MONITOR, tags, String::new()),
            event(PROFILE, Vec::new(), profile.to_string()),
        ];
        if !relays.is_empty() {
            out.push(event(RELAY_LIST, relays, String::new()));
        }
        out
    }
}

/// What must stay here, for the list below.
#[derive(Clone, Copy, Debug)]
pub struct Private<'a> {
    pub own_hosts: &'a OwnHosts,
    /// The addresses from which this installation goes out, as far as it knows them: behind a router, those at home.
    pub own_addresses: &'a [IpAddr],
    /// The facts of the relay that the event is about.
    pub facts: &'a BTreeMap<FactName, (Value, i64)>,
}

type Holds = fn(&Template, &Private<'_>) -> bool;

/// What no event ever holds. Each one is held against this list before it is signed, whatever made it: the code above
/// writes none of these, and this is for the day on which somebody changes it.
pub const NEVER: [(&str, Holds); 6] = [
    ("what a relay wrote in an answer", |event, _| {
        event.tags.iter().any(|t| t[0] == "c" && !is_check(t))
    }),
    ("a latitude or a longitude", |event, private| {
        let country = private.facts.get(&FactName::Country).map(|(v, _)| v);
        let place = ["lat", "lon"].map(|key| country.and_then(|v| v[key].as_f64()));
        event.tags.iter().any(|t| {
            let is_place = |v: &String| {
                let number = v.parse::<f64>().ok().filter(|_| v.contains('.'));
                number.is_some() && place.contains(&number)
            };
            (t[0] == "g" && t[1].len() > PLACE_MAX) || t[1..].iter().any(is_place)
        })
    }),
    ("the key of the person behind a relay", |event, private| {
        let document = private.facts.get(&FactName::Document).map(|(v, _)| v);
        let key = document.and_then(|v| v["doc"]["pubkey"].as_str());
        let in_document = serde_json::from_str::<Value>(&event.content);
        in_document.is_ok_and(|doc| doc.get("pubkey").is_some())
            || event
                .tags
                .iter()
                .any(|t| t[0] == "p" || key.is_some_and(|key| t[1..].iter().any(|v| v == key)))
    }),
    ("an address of this installation", |event, private| {
        let texts = event.tags.iter().flatten().chain([&event.content]);
        let mut held = texts.flat_map(|text| addresses(text));
        held.any(|ip| private.own_addresses.contains(&ip))
    }),
    ("an address with a secret path", |event, _| {
        relays_in(&event.tags).any(|url| url.secret_path())
    }),
    ("a host of the user", |event, private| {
        relays_in(&event.tags).any(|url| private.own_hosts.hold(&url))
    }),
];

/// The line of the list that `event` breaks.
pub fn breaks(event: &Template, private: &Private<'_>) -> Option<&'static str> {
    let line = NEVER.iter().find(|(_, holds)| holds(event, private));
    line.map(|(what, _)| *what)
}

/// Whether `tag` holds only our own words of a check, and its time.
fn is_check(tag: &[String]) -> bool {
    const WHY: [&str; 9] = [
        "auth-required",
        "expired",
        "not-yet-valid",
        "other-host",
        "self-signed",
        "incomplete-chain",
        "unknown-issuer",
        "revoked",
        "bad",
    ];
    let parts: Vec<&str> = tag.iter().map(String::as_str).collect();
    let is_time = |s: &str| s.bytes().all(|b| b.is_ascii_digit());
    match parts.as_slice() {
        // In a 10166.
        ["c", _] => true,
        ["c", _, "ok", at] => is_time(at),
        ["c", _, "fail", at, why] => is_time(at) && WHY.contains(why),
        _ => false,
    }
}

/// The relays that the tags of an event name, in any of the tags in which an event of this installation names one.
pub fn relays_in(tags: &[Vec<String>]) -> impl Iterator<Item = RelayUrl> {
    tags.iter().filter_map(|tag| match tag.as_slice() {
        [name, url, ..] if matches!(name.as_str(), "d" | "r" | "relay") => canonical(url).ok(),
        _ => None,
    })
}
