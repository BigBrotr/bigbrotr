//! What a person who chooses a relay asks of it (docs/spec/api.md#relay-facts): what it asks before it serves, what it
//! does with an event that a stranger writes, how far back it goes, who names it. The relay document and each item of
//! the relay list hold the same fields, so each word is made here and on no surface.

use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

use super::{CheckStatus, MissingWord, RetentionEntry};
use crate::relay_state::CheckReason;

const DAY_S: u64 = 86_400;

/// One thing that a relay asks for. An open list.
#[derive(
    Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize, JsonSchema,
)]
#[serde(rename_all = "lowercase")]
pub enum Asks {
    /// A login (NIP-42).
    Auth,
    Payment,
}

impl Asks {
    pub fn as_str(self) -> &'static str {
        match self {
            Asks::Auth => "auth",
            Asks::Payment => "payment",
        }
    }
}

/// What the relay asks of a client before it serves: what its document states and what its answers asked, each apart.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct RelayAccess {
    /// What the relay states or asked; empty for a relay that a check read with nothing asked.
    pub asks: Vec<Asks>,
    /// What its latest information document states; null with no document.
    pub stated: Option<Vec<Asks>>,
    /// What its latest answers to this installation asked for; null when its latest check read nothing and it asked for nothing.
    pub seen: Option<Vec<Asks>>,
}

impl RelayAccess {
    /// `None` when nothing asks for something and no check read the relay: a document alone never says that it is open.
    pub fn new(stated: Option<Vec<Asks>>, seen: Option<Vec<Asks>>) -> Option<RelayAccess> {
        let mut asks: Vec<Asks> = stated.iter().chain(&seen).flatten().copied().collect();
        asks.sort_unstable();
        asks.dedup();
        (seen.is_some() || !asks.is_empty()).then_some(RelayAccess { asks, stated, seen })
    }

    /// `open`, `auth`, `payment` or `auth, payment`.
    pub fn label(&self) -> String {
        if self.asks.is_empty() {
            return "open".to_owned();
        }
        let asks: Vec<&str> = self.asks.iter().map(|a| a.as_str()).collect();
        asks.join(", ")
    }
}

/// The name of a software that a relay states, as a person reads it: `strfry` of
/// `git+https://github.com/hoytech/strfry.git`. A text that is no URL is its own name, and so is a URL with none in it.
pub fn software_name(stated: &str) -> &str {
    if !stated.contains("://") {
        return stated;
    }
    let way = stated.trim_end_matches('/');
    let last = way.rsplit('/').next().unwrap_or(way);
    let name = last.trim_end_matches(".git");
    if name.trim().is_empty() { stated } else { name }
}

// docs/spec/census.md#write-probe.
/// What the relay did with the event of the write probe. An open list.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum Written {
    /// The relay said no to the newest event.
    Refused,
    /// The relay gave no answer to the newest event.
    NoAnswer,
    /// The relay took it, and it was not read again.
    Accepted,
    /// Found on a second connection, and not read a day later yet.
    Stored,
    /// Not found at once, and not read a day later yet.
    NotReadableYet,
    /// Found at once and a day later.
    Kept,
    /// Found at once and not a day later.
    Gone,
    /// Not found at once, and found a day later.
    ReadableLate,
    /// Found neither at once nor a day later.
    NotReadable,
}

/// The write probe in one fact. The words join only the checks of one event.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct RelayWrites {
    pub word: Written,
    /// The seconds from the write to the last read of the event; null when it was not read a day later.
    pub age_s: Option<u32>,
    /// Why the relay refused the newest event, or `after-auth` when it took it after a login; null for any other answer.
    pub reason: Option<CheckReason>,
    /// The time of the check that the word rests on, in Unix milliseconds.
    pub at_ms: i64,
}

/// One check of the write probe that ran.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ProbeRead {
    pub event: [u8; 32],
    pub at_ms: i64,
    /// Whether the relay gave the event.
    pub found: bool,
}

/// The newest `write` check that ran: its time, its status and its reason.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ProbeWrite {
    pub at_ms: i64,
    pub status: CheckStatus,
    pub reason: Option<CheckReason>,
}

impl RelayWrites {
    /// The fact of the newest write and of the reads of every event, `stored` at once and `retained` a day later, both
    /// newest first. A refusal of the newest event comes before what the relay did with the ones before. The event of
    /// the last probe has no second read yet, so the word is that of the newest event that has one; without one, that of
    /// the newest event. `None` with no write.
    pub fn new(
        write: Option<ProbeWrite>,
        stored: &[ProbeRead],
        retained: &[ProbeRead],
    ) -> Option<RelayWrites> {
        let write = write?;
        let fact = |word, at_ms, age_s| RelayWrites {
            word,
            age_s,
            reason: write.reason,
            at_ms,
        };
        if write.status != CheckStatus::Ok {
            // An `OK false` with any prefix but `mute:` refuses the event. `ANSWERS` leaves out the two that refuse
            // the reader of a `REQ`.
            let says_no = |r: CheckReason| match r {
                CheckReason::RateLimited | CheckReason::Blocked => true,
                r => r.is_answer() && r != CheckReason::Mute,
            };
            let word = match write.reason.is_some_and(says_no) {
                true => Written::Refused,
                false => Written::NoAnswer,
            };
            return Some(fact(word, write.at_ms, None));
        }
        let both = retained.iter().find_map(|later| {
            let at_once = stored.iter().find(|s| s.event == later.event)?;
            Some((at_once, later))
        });
        if let Some((at_once, later)) = both {
            let word = match (at_once.found, later.found) {
                (true, true) => Written::Kept,
                (true, false) => Written::Gone,
                (false, true) => Written::ReadableLate,
                (false, false) => Written::NotReadable,
            };
            let age = later.at_ms.saturating_sub(at_once.at_ms) / 1000;
            return Some(fact(word, later.at_ms, u32::try_from(age).ok()));
        }
        // the read of an event before the newest one is no fact of the newest
        Some(match stored.first().filter(|s| s.at_ms >= write.at_ms) {
            Some(s) if s.found => fact(Written::Stored, s.at_ms, None),
            Some(s) => fact(Written::NotReadableYet, s.at_ms, None),
            None => fact(Written::Accepted, write.at_ms, None),
        })
    }

    /// The words of the table of docs/spec/census.md#write-probe, with the measured time.
    pub fn label(&self) -> String {
        let hours = (u64::from(self.age_s.unwrap_or(0)) + 1800) / 3600;
        match self.word {
            Written::Refused => "refused".to_owned(),
            Written::NoAnswer => "no answer".to_owned(),
            Written::Accepted => "accepted".to_owned(),
            Written::Stored => "stored".to_owned(),
            Written::NotReadableYet => "not readable yet".to_owned(),
            Written::Kept => format!("stored, kept {hours} h"),
            Written::Gone => format!("stored, gone after {hours} h"),
            Written::ReadableLate => "stored, readable late".to_owned(),
            Written::NotReadable => format!("accepted, not readable after {hours} h"),
        }
    }
}

/// How far back the relay goes: what the audits measured, beside what its document states.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct RelayKeeps {
    /// When an audit last compared the events of the relay with the record, in Unix milliseconds; null, with
    /// `not_audited` in `missing`, when none did.
    pub audited_ms: Option<i64>,
    /// The seconds back from `observed_ms` up to which the relay held events and before which it held none of those that
    /// the audit asked for, but for the kinds of `kinds`; null when no audit found such a limit.
    pub horizon_s: Option<u64>,
    /// When the audit that found the limit ended, in Unix milliseconds; null with no limit.
    pub observed_ms: Option<i64>,
    /// The kinds that the relay drops sooner than the rest, in their order, each with its own limit; empty with none.
    pub kinds: Vec<KindKept>,
    /// What the relay states in its latest information document; null when it states nothing.
    pub declared: Option<Vec<RetentionEntry>>,
}

/// How far back the relay goes for one kind.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct KindKept {
    pub kind: u16,
    /// The seconds back from `observed_ms` up to which the relay held events of the kind and before which it held none.
    pub horizon_s: u64,
    /// When the audit that found the limit ended, in Unix milliseconds.
    pub observed_ms: i64,
}

impl KindKept {
    /// `kind 1: 7 d`.
    pub fn label(&self) -> String {
        format!("kind {}: {}", self.kind, span(self.horizon_s))
    }
}

impl RelayKeeps {
    /// `90 d measured`, `no limit seen` or `not audited`; after a comma the kinds that the relay drops sooner: `kind 1: 7 d`,
    /// or their number.
    pub fn measured_label(&self) -> String {
        let whole = match (self.audited_ms, self.horizon_s) {
            (_, Some(s)) => format!("{} measured", span(s)),
            (Some(_), None) => "no limit seen".to_owned(),
            (None, None) => MissingWord::NotAudited.label().to_owned(),
        };
        match &self.kinds[..] {
            [] => whole,
            [one] => format!("{whole}, {}", one.label()),
            kinds => format!("{whole}, {} kinds sooner", kinds.len()),
        }
    }

    /// `365 d declared`, from the entry for every other kind; `declared by kind` with none; `None` when the relay
    /// declares nothing.
    pub fn declared_label(&self) -> Option<String> {
        let entries = self.declared.as_ref().filter(|d| !d.is_empty())?;
        let general = entries.iter().find(|e| e.kinds.is_none());
        Some(match general.map(|e| (e.time, e.count)) {
            None => "declared by kind".to_owned(),
            Some((Some(Some(s)), _)) => format!("{} declared", span(s)),
            Some((_, Some(Some(n)))) => format!("{n} events declared"),
            Some(_) => "no limit declared".to_owned(),
        })
    }
}

/// A span of time in whole days, or in hours under two days.
fn span(s: u64) -> String {
    match s {
        s if s >= 2 * DAY_S => format!("{} d", s / DAY_S),
        s => format!("{} h", s / 3600),
    }
}

/// The authors whose current relay list (kind 10002) names the relay, seen there or not.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct DeclaredBy {
    /// The number of these authors.
    pub authors: u64,
    /// The part of the (event, relay) pairs of the relay that come from these authors; null when no event was seen on
    /// the relay.
    pub events_share: Option<f64>,
    /// The last closed insert day in the numbers, `YYYY-MM-DD`.
    pub as_of: String,
}

// docs/spec/statistics.md#restricted-served.
/// The direct messages (kinds 4 and 1059) that the relay gave this installation, which is no party of them, with no
/// login.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct DmWithoutAuth {
    /// The insert days that are counted: `30d`, up to `as_of`.
    pub last: String,
    pub events: u64,
    /// The last closed insert day in the number, `YYYY-MM-DD`.
    pub as_of: String,
}

impl DmWithoutAuth {
    pub const LABEL: &str = "serves direct-message kinds without AUTH";
}

// docs/spec/statistics.md#relay-first.
/// The events of the last complete month that the relay delivered live, and those that came from it first. It is no
/// measure of speed: the time holds the network distance from this host.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct ArrivedFirst {
    /// `YYYY-MM`.
    pub month: String,
    /// The last closed insert day in the numbers, `YYYY-MM-DD`.
    pub as_of: String,
    /// The events that the relay delivered live: the denominator.
    pub events: u64,
    /// Those of which the first live arrival at this host came from the relay.
    pub first: u64,
    /// `first / events`.
    pub share: f64,
}
