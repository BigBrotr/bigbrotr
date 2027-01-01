//! The relay life cycle rule (docs/spec/census.md#life-cycle): from the stored rows of the round slices of one relay,
//! the outcome of every round (docs/spec/census.md#health-evidence; `relay_health_day` counts them), every change of
//! state, health and outcome (the rows of `relay_state_log`, docs/spec/data.md#relays) and the run of refusals with
//! its words (docs/spec/census.md#refusals). The census runs it, and every test that computes `relay_state_log`
//! again. No I/O and no clock: every time is an input, in milliseconds. The user's transitions, the canary and the
//! mass-failure guard are not here: a slice comes in already marked `unknown` or not.

use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

use crate::doc::{CheckStatus, Health, Network, RelayState};
use crate::refusal::Refusal;
use crate::time::Date;

const DAY_MS: i64 = 86_400_000;
/// The checks of `Failing` are those of this time.
pub const FAILING_MS: i64 = DAY_MS;

/// Failed rounds in a row that make a relay `down` (start value).
pub const DOWN_AFTER: u32 = 3;
/// Failed collect connections in a row, with no answered one between them, that make one failed round.
pub const COLLECT_FAILS_PER_ROUND: u32 = 3;
/// A `down` relay whose last answered round is this old becomes `dormant` with `down-7d` (start value).
pub const DOWN_DORMANT_MS: i64 = 7 * DAY_MS;
/// A run of refused rounds this old makes an `active` relay `dormant` with `refused-30d` (start value).
pub const REFUSED_DORMANT_MS: i64 = 30 * DAY_MS;
/// A run of refused rounds this old reads "refuses this installation" in place of "paused" (start value).
pub const REFUSES_MS: i64 = 7 * DAY_MS;
/// A 503 without `Retry-After` while this installation holds a socket to the host is `limited` up to this long after
/// the last answered round, and a failed round after it (start value).
pub const LIMITED_503_MS: i64 = 7 * DAY_MS;

// docs/spec/census.md#refusals.
/// The one rule for a run of refused rounds, as every surface names it: `words`. A relay with no run has no word:
/// `None`. An open list.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum Words {
    /// The run is shorter than 7 days: "waiting (rate limit)".
    Paused,
    /// The run is 7 days or more: "refuses this installation".
    Refuses,
    /// 7 days or more of a flat no alone (`Refusal::is_no`): "refuses this installation", and the relay gets one
    /// connection a day.
    RefusesDaily,
    /// 7 days or more of HTTP 403 with `cf-mitigated`: "blocked by the CDN's bot protection", one connection a day.
    BotProtection,
}

impl Words {
    /// The run is 7 days or more: these words take the place of the health word.
    pub fn refuses(self) -> bool {
        self != Words::Paused
    }

    /// The 403 rule holds the relay: the pause of its host is 24 h, and it gets one connection a day.
    pub fn daily(self) -> bool {
        matches!(self, Words::RefusesDaily | Words::BotProtection)
    }
}

/// Whether a run of refused rounds that began at `since_ms` is at `now_ms` old enough for "refuses this installation"
/// in place of "waiting (rate limit)": the part of `words` that a reader of `refused_since` alone can tell.
pub fn refuses(since_ms: i64, now_ms: i64) -> bool {
    now_ms.saturating_sub(since_ms) >= REFUSES_MS
}

/// The outcome of one round (docs/spec/census.md#health-evidence): `round_outcome` of `relay_state_log`.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Outcome {
    Answered,
    Limited,
    Failed,
    Refused,
    Unknown,
}

impl Outcome {
    pub fn as_str(self) -> &'static str {
        match self {
            Outcome::Answered => "answered",
            Outcome::Limited => "limited",
            Outcome::Failed => "failed",
            Outcome::Refused => "refused",
            Outcome::Unknown => "unknown",
        }
    }
}

/// The reason of a `relay_state_log` row that a round wrote.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum ChangeReason {
    /// A change of health or outcome, or a `dormant` relay that answered.
    Round,
    /// `down` and the last answered round 7 days old or more.
    Down7d,
    /// Every round refused or unknown for 30 days.
    Refused30d,
}

impl ChangeReason {
    pub fn as_str(self) -> &'static str {
        match self {
            ChangeReason::Round => "round",
            ChangeReason::Down7d => "down-7d",
            ChangeReason::Refused30d => "refused-30d",
        }
    }
}

// docs/spec/census.md#failing.
/// The failed checks of a relay: "2 of 3 checks failed since 14:05". A relay that fails now and then stays `up`, and this
/// says it.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct Failing {
    /// The checks from `since_ms` on that failed.
    pub failed: u32,
    /// The checks from `since_ms` on that the relay answered or failed; the refused ones are in `refused`.
    pub checks: u32,
    /// The first failed check of the last 24 h, in Unix milliseconds.
    pub since_ms: i64,
}

impl Failing {
    /// From the checks of `FAILING_MS` in the order of time, each with whether it failed; `None` when none did.
    pub fn of(checks: &[(i64, bool)]) -> Option<Failing> {
        let first = checks.iter().position(|(_, failed)| *failed)?;
        let since = checks.get(first..)?;
        let count = |n: usize| u32::try_from(n).unwrap_or(u32::MAX);
        Some(Failing {
            failed: count(since.iter().filter(|(_, failed)| *failed).count()),
            checks: count(since.len()),
            since_ms: since.first()?.0,
        })
    }
}

/// The reason of the state that `relay unblock` gives a relay.
pub const UNBLOCKED: &str = "relay-unblock";

/// The start of the reason of the state that an import gives a relay; its number follows.
pub const IMPORTED: &str = "import:";

/// Whether `reason` of the state of a relay says that an import brought it.
// Not a parser: `reason` is one that a role or a command of this program wrote, compared with one constant.
pub fn is_imported(reason: &str) -> bool {
    reason.starts_with(IMPORTED)
}

/// What every surface says of a relay that a user unblocked, until a check (`waits_for_its_check`).
pub const BEING_CHECKED: &str = "unblocked, being checked";

/// Nothing measures the relay.
const NOT_MEASURED: &str = "its health is not measured here";

/// Why no role of this installation asks a relay anything, whatever the relay does: no word on its health is true of it. An open
/// list.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum NotAsked {
    /// An import brought the relay, and no round has checked it.
    Imported,
    /// `[collect] networks` does not hold its network.
    NetworkOff,
}

impl NotAsked {
    /// The word of a relay in `state` whose network is in `[collect] networks` or not: the one rule. An alias and a blocked
    /// relay have a cause of their own. `is_brought`: the reason of its state is an import (`is_imported`), and no round of
    /// it failed or was refused since.
    pub fn of(state: RelayState, is_on: bool, is_brought: bool) -> Option<NotAsked> {
        match state {
            RelayState::Alias | RelayState::Excluded => None,
            _ if !is_on => Some(NotAsked::NetworkOff),
            RelayState::Dormant if is_brought => Some(NotAsked::Imported),
            RelayState::Dormant | RelayState::Active => None,
        }
    }

    /// What every surface says of the relay, whose network is `network`.
    pub fn says(self, network: Network) -> &'static str {
        match (self, network) {
            (NotAsked::Imported, _) => "not asked by this installation",
            (NotAsked::NetworkOff, Network::Clearnet | Network::Tor) => {
                "its network is off: this installation does not ask it; [collect] networks turns it on"
            }
            (NotAsked::NetworkOff, Network::I2p | Network::Loki) => {
                "this release asks no relay of its network"
            }
        }
    }
}

/// What a surface knows of a relay for its `sentence`.
#[derive(Clone, Copy, Debug)]
pub struct Standing<'a> {
    pub state: RelayState,
    /// The reason of its state.
    pub reason: &'a str,
    /// The word that the surface shows: `unknown` also when the census says nothing now, none when nothing measures the
    /// relay: the census is off, or the relay is not in its list.
    pub health: Option<Health>,
    /// The word, and the network of the relay.
    pub not_asked: Option<(NotAsked, Network)>,
    /// The URL of the target of an alias.
    pub copy_of: Option<&'a str>,
    /// The first failed round of a relay with no answer since; none before the last `relay unblock` counts.
    pub silent_since_ms: Option<i64>,
    /// The first round of the run of refusals, and what the relay said last.
    pub refused: Option<(i64, &'a str)>,
    /// It asked for auth (NIP-42) the last time that this installation read, and gave nothing since.
    pub auth_required: bool,
    pub failing: Option<Failing>,
}

/// Whether `relay unblock` gave the relay its state and nothing has checked it since. `silent_since_ms`: as in `Standing`.
// Not a parser: `reason` is a word that this program wrote, compared with one constant.
pub fn waits_for_its_check(
    state: RelayState,
    reason: &str,
    health: Option<Health>,
    silent_since_ms: Option<i64>,
) -> bool {
    let unchecked = match state {
        RelayState::Active => health == Some(Health::Unknown),
        // With no health nothing measures the relay: no check comes.
        RelayState::Dormant => health.is_some() && silent_since_ms.is_none(),
        RelayState::Alias | RelayState::Excluded => false,
    };
    reason == UNBLOCKED && unchecked
}

/// What a relay is to this installation now, in one sentence (docs/spec/census.md#sentence): every surface that says it
/// has it from here. The times are UTC.
pub fn sentence(s: &Standing<'_>) -> String {
    if let Some((not_asked, network)) = s.not_asked {
        return not_asked.says(network).to_owned();
    }
    match (s.state, s.refused) {
        (RelayState::Alias, _) => {
            return format!("it is a copy of {}", s.copy_of.unwrap_or("another relay"));
        }
        (RelayState::Excluded, _) => return "you blocked it".to_owned(),
        (_, Some((since, said))) => {
            return format!("it refuses this installation since {} ({said})", utc(since));
        }
        (RelayState::Active, _) if s.auth_required && s.health != Some(Health::Down) => {
            return "it asks for a login (NIP-42): nothing can be read without it".to_owned();
        }
        _ => {}
    }
    if waits_for_its_check(s.state, s.reason, s.health, s.silent_since_ms) {
        return BEING_CHECKED.to_owned();
    }
    match (s.state, s.health) {
        (RelayState::Active, Some(Health::Up)) => s.failing.map_or_else(
            || "it answers".to_owned(),
            |f| {
                let checks = if f.checks == 1 { "check" } else { "checks" };
                let since = utc(f.since_ms);
                format!(
                    "it answers, but {} of {} {checks} failed since {since}",
                    f.failed, f.checks
                )
            },
        ),
        (RelayState::Active, Some(Health::Unknown)) => "not known yet".to_owned(),
        (RelayState::Active, None) => NOT_MEASURED.to_owned(),
        (_, health) => match s.silent_since_ms {
            Some(since) => format!("it does not answer since {}", utc(since)),
            None if health.is_none() && s.reason == UNBLOCKED => NOT_MEASURED.to_owned(),
            None => "it does not answer".to_owned(),
        },
    }
}

/// `2026-11-02 14:05 UTC`.
fn utc(ms: i64) -> String {
    let minute = ms.rem_euclid(DAY_MS) / 60_000;
    let day = Date::from_days(ms.div_euclid(DAY_MS));
    format!("{day} {:02}:{:02} UTC", minute / 60, minute % 60)
}

// docs/spec/census.md#check-result.
/// The closed reason list of a `checks` row; serde names them as the `reason` column stores them. An open list.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "kebab-case")]
pub enum CheckReason {
    Timeout,
    /// The host name does not exist, or has no address.
    NoName,
    /// The resolver of this host gave no answer, or an error.
    Dns,
    PortClosed,
    Unreachable,
    Tls,
    Http,
    Protocol,
    AuthRequired,
    PaymentRequired,
    Pow,
    Restricted,
    Blocked,
    RateLimited,
    Invalid,
    Unsupported,
    Duplicate,
    Mute,
    Error,
    Missing,
    Replaced,
    AfterAuth,
    Disabled,
    NotApplicable,
    NoDatabase,
    Dependency,
    Monitor,
    BlockedAddress,
}

impl CheckReason {
    /// The `CLOSED` prefixes other than `rate-limited:` and `blocked:`, which refuse the reader: the relay answered the
    /// `REQ`.
    pub const ANSWERS: [CheckReason; 9] = [
        CheckReason::AuthRequired,
        CheckReason::PaymentRequired,
        CheckReason::Pow,
        CheckReason::Restricted,
        CheckReason::Invalid,
        CheckReason::Unsupported,
        CheckReason::Duplicate,
        CheckReason::Mute,
        CheckReason::Error,
    ];

    pub fn is_answer(self) -> bool {
        CheckReason::ANSWERS.contains(&self)
    }
}

/// The writer of a connection's rows: `method` below 128 is the census, from 128 collect.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Writer {
    Census,
    Collect,
}

/// The fields of an `open` row that the rule reads.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Open {
    pub status: CheckStatus,
    pub reason: Option<CheckReason>,
    pub http_status: Option<u16>,
    /// The answer had a `Retry-After` header.
    pub retry_after: bool,
    /// The answer had a `cf-mitigated` header.
    pub cf_mitigated: bool,
    /// The sockets of this installation open to relays of the same host when the connection started.
    pub host_sockets: u16,
}

/// The fields of a `read` row that the rule reads.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Read {
    pub status: CheckStatus,
    pub reason: Option<CheckReason>,
    /// An `AUTH` challenge arrived: an answer of the relay.
    pub auth_challenge: bool,
}

/// One connection to the relay: its `open` row and its `read` row, when it has one.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Attempt {
    /// `at` of the `open` row.
    pub at_ms: i64,
    pub writer: Writer,
    pub open: Open,
    pub read: Option<Read>,
}

/// One round slice of the census (a `rounds` row) and the rows of one relay in it: the connections whose `at` is in
/// `[from_ms, to_ms)`, and the `live` rows `(at, last_at)` that overlap it. The caller selects the rows.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Slice {
    pub round: u32,
    pub from_ms: i64,
    pub to_ms: i64,
    /// The round is stored `unknown`: it failed the canary or the mass-failure guard.
    pub unknown: bool,
    pub live: Vec<(i64, i64)>,
    pub attempts: Vec<Attempt>,
}

/// What the rule keeps of a relay between two slices. Health is `Unknown` in every state other than `active`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Relay {
    pub state: RelayState,
    pub health: Health,
    /// The reason of the latest change of state (`validated`, `down-7d`, …).
    pub reason: String,
    /// The last answered round, else the validation; `None` for a row that was never validated, which an answered
    /// round does not make `active` (it must pass validation).
    pub last_answered_ms: Option<i64>,
    /// The first refused round of the current run of refusals.
    pub refused_since_ms: Option<i64>,
    /// Every refused round of the run was a flat no (`Refusal::is_no`).
    pub refused_no_only: bool,
    /// Every refused round of the run was HTTP 403 with `cf-mitigated`.
    pub cf_mitigated: bool,
    /// The run of failed rounds toward `down`.
    pub failed_rounds: u32,
    /// Failed collect connections not yet counted as a round.
    pub collect_failed_run: u32,
    /// The outcome of the last round; `None` before the first.
    pub outcome: Option<Outcome>,
}

impl Relay {
    /// A relay that passed validation at `at_ms`: `active`, `unknown`, reason `validated`.
    pub fn validated(at_ms: i64) -> Relay {
        Relay {
            state: RelayState::Active,
            health: Health::Unknown,
            reason: "validated".to_owned(),
            last_answered_ms: Some(at_ms),
            refused_since_ms: None,
            refused_no_only: false,
            cf_mitigated: false,
            failed_rounds: 0,
            collect_failed_run: 0,
            outcome: None,
        }
    }
}

/// One `relay_state_log` row that a round wrote. `alias_of` is 0: no round makes an alias.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Change {
    pub at_ms: i64,
    pub round: u32,
    pub from_state: RelayState,
    pub to_state: RelayState,
    /// After the change.
    pub health: Health,
    pub outcome: Outcome,
    pub reason: ChangeReason,
}

/// One round of the relay (docs/spec/census.md#health-evidence): a fresh connection with an outcome, three failed
/// collect connections, or a slice in which only a `live` row answered. `relay_health_day` counts them by the UTC day
/// of `at_ms`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Round {
    pub at_ms: i64,
    pub outcome: Outcome,
    /// When the relay said what the outcome rests on: `at_ms`, but in a slice in which only a `live` row answered,
    /// whose round starts with the slice, the newest `last_at` of its `live` rows.
    pub evidence_ms: i64,
}

/// What one round says: the outcome, with the facts of a refused answer that the run of refusals keeps.
#[derive(Clone, Copy)]
enum Said {
    Answered,
    Limited,
    Failed,
    Refused { no: bool, cf_mitigated: bool },
    Unknown,
}

/// What one connection says before the `live` rows and the 503 rule are read. `None`: the connection is no round,
/// as an `open` with no `read` row (it proves no answer) or a skipped check.
fn said(a: &Attempt) -> Option<Said> {
    match a.open.status {
        CheckStatus::Unknown => Some(Said::Unknown),
        CheckStatus::Skip => None,
        CheckStatus::Fail => {
            let refusal = match (a.open.reason, a.open.http_status) {
                (Some(CheckReason::Http), Some(status)) => {
                    Refusal::from_upgrade(status, a.open.retry_after)
                }
                _ => None,
            };
            Some(match refusal {
                Some(refusal) => Said::Refused {
                    no: refusal.is_no(),
                    cf_mitigated: refusal == Refusal::Http(403) && a.open.cf_mitigated,
                },
                None => Said::Failed,
            })
        }
        CheckStatus::Ok => {
            let read = a.read?;
            match read.status {
                CheckStatus::Skip => None,
                CheckStatus::Unknown => Some(Said::Unknown),
                _ if read.auth_challenge => Some(Said::Answered),
                CheckStatus::Ok => Some(Said::Answered),
                CheckStatus::Fail => Some(match read.reason {
                    Some(reason @ (CheckReason::RateLimited | CheckReason::Blocked)) => {
                        Said::Refused {
                            no: reason == CheckReason::Blocked,
                            cf_mitigated: false,
                        }
                    }
                    Some(reason) if reason.is_answer() => Said::Answered,
                    _ => Said::Failed,
                }),
            }
        }
    }
}

/// A 503 without `Retry-After` while a socket to the host was open, up to 7 days after the last answered round.
fn limited_503(a: &Attempt, last_answered_ms: Option<i64>) -> bool {
    a.open.status == CheckStatus::Fail
        && a.open.reason == Some(CheckReason::Http)
        && a.open.http_status == Some(503)
        && !a.open.retry_after
        && a.open.host_sockets > 0
        && last_answered_ms.is_some_and(|t| a.at_ms.saturating_sub(t) <= LIMITED_503_MS)
}

/// The newest message on a socket of collect in `slice`.
fn last_live(slice: &Slice) -> Option<i64> {
    let of = slice.live.iter();
    of.filter(|&&(at, last_at)| at < slice.to_ms && last_at >= slice.from_ms)
        .map(|&(_, last_at)| last_at)
        .max()
}

/// The newest evidence of `slice` for a relay of `health` (docs/spec/census.md#health-word): a connection with an
/// outcome, or a message on a socket. `None` in a slice stored `unknown`. One failed connection of collect is a part of
/// a round, so it is evidence for `down` alone, whose relay the census does not check while collect reads it.
pub fn evidence_ms(slice: &Slice, health: Health) -> Option<i64> {
    let says = |a: &&Attempt| match said(a) {
        None | Some(Said::Unknown) => false,
        Some(Said::Failed) => a.writer == Writer::Census || health == Health::Down,
        Some(_) => true,
    };
    let checks = slice.attempts.iter().filter(says).map(|a| a.at_ms).max();
    checks.max(last_live(slice)).filter(|_| !slice.unknown)
}

/// The newest check of `slice` that the census left out because the host of the relay is in a pause.
pub fn skipped_ms(slice: &Slice) -> Option<i64> {
    let skipped = |a: &&Attempt| {
        a.writer == Writer::Census
            && (a.open.status, a.open.reason) == (CheckStatus::Skip, Some(CheckReason::Monitor))
    };
    slice.attempts.iter().filter(skipped).map(|a| a.at_ms).max()
}

/// Judges the rounds of one slice in the order of `at`: the relay after them, every round with its outcome, and a
/// change for each round that changed the state, the health or the outcome (so each change is one of the rounds). A
/// `limited` round ends the run of failed rounds, as it ends the run of collect; refused and unknown rounds neither
/// count nor end it. An `alias` or `blocked` relay is never judged.
pub fn judge(relay: &Relay, slice: &Slice) -> (Relay, Vec<Round>, Vec<Change>) {
    let mut r = relay.clone();
    let mut rounds = Vec::new();
    let mut changes = Vec::new();
    if matches!(r.state, RelayState::Alias | RelayState::Excluded) {
        return (r, rounds, changes);
    }
    let mut attempts: Vec<&Attempt> = slice.attempts.iter().collect();
    attempts.sort_by_key(|a| a.at_ms);
    let last_live = last_live(slice);
    let live = last_live.is_some();

    if slice.unknown {
        // The slice judges nothing and discards the collect rows; it ends both runs of failures.
        r.failed_rounds = 0;
        r.collect_failed_run = 0;
        if live || attempts.iter().any(|a| said(a).is_some()) {
            rounds.push(apply(
                &mut r,
                slice,
                slice.from_ms,
                Said::Unknown,
                &mut changes,
            ));
        }
        return (r, rounds, changes);
    }

    for a in attempts {
        let Some(mut s) = said(a) else { continue };
        let blocked = a.open.reason == Some(CheckReason::BlockedAddress);
        match s {
            Said::Refused { .. } if live => s = Said::Limited,
            Said::Failed if !blocked && (live || limited_503(a, r.last_answered_ms)) => {
                s = Said::Limited;
            }
            Said::Failed if a.writer == Writer::Collect => {
                r.collect_failed_run += 1;
                if r.collect_failed_run < COLLECT_FAILS_PER_ROUND {
                    continue;
                }
                r.collect_failed_run = 0;
            }
            _ => {}
        }
        rounds.push(apply(&mut r, slice, a.at_ms, s, &mut changes));
    }
    // A socket that delivered is an answered round when no fresh connection gave an outcome.
    if let Some(evidence_ms) = last_live
        && rounds.is_empty()
    {
        let round = apply(&mut r, slice, slice.from_ms, Said::Answered, &mut changes);
        rounds.push(Round {
            evidence_ms,
            ..round
        });
    }
    (r, rounds, changes)
}

/// Applies one round at `at_ms`, and logs it when the state, the health or the outcome changed.
fn apply(r: &mut Relay, slice: &Slice, at_ms: i64, s: Said, changes: &mut Vec<Change>) -> Round {
    let before = (r.state, r.health, r.outcome);
    let active = r.state == RelayState::Active;
    let mut to_dormant = None;
    let outcome = match s {
        Said::Answered => {
            end_refusals(r);
            r.failed_rounds = 0;
            r.collect_failed_run = 0;
            if active || (r.state == RelayState::Dormant && r.last_answered_ms.is_some()) {
                r.state = RelayState::Active;
                r.health = Health::Up;
                r.last_answered_ms = Some(at_ms);
            }
            Outcome::Answered
        }
        Said::Limited => {
            end_refusals(r);
            r.failed_rounds = 0;
            r.collect_failed_run = 0;
            Outcome::Limited
        }
        Said::Failed => {
            end_refusals(r);
            if active {
                r.failed_rounds = r.failed_rounds.saturating_add(1);
                if r.failed_rounds >= DOWN_AFTER {
                    r.health = Health::Down;
                }
                let since_answer = r.last_answered_ms.map(|t| at_ms.saturating_sub(t));
                if r.health == Health::Down && since_answer.is_some_and(|d| d >= DOWN_DORMANT_MS) {
                    to_dormant = Some(ChangeReason::Down7d);
                }
            }
            Outcome::Failed
        }
        Said::Refused { no, cf_mitigated } => {
            let since = match r.refused_since_ms {
                Some(since) => {
                    r.refused_no_only &= no;
                    r.cf_mitigated &= cf_mitigated;
                    since
                }
                None => {
                    r.refused_since_ms = Some(at_ms);
                    r.refused_no_only = no;
                    r.cf_mitigated = cf_mitigated;
                    at_ms
                }
            };
            if active && at_ms.saturating_sub(since) >= REFUSED_DORMANT_MS {
                to_dormant = Some(ChangeReason::Refused30d);
            }
            Outcome::Refused
        }
        // An unknown connection proves nothing: it neither counts in nor ends a run, and keeps `refused_since`. Only
        // a slice stored `unknown` ends the runs, in `judge`.
        Said::Unknown => Outcome::Unknown,
    };
    if let Some(reason) = to_dormant {
        r.state = RelayState::Dormant;
        r.health = Health::Unknown;
        r.failed_rounds = 0;
        r.reason = reason.as_str().to_owned();
    } else if r.state != before.0 {
        r.reason = ChangeReason::Round.as_str().to_owned();
    }
    r.outcome = Some(outcome);
    if (r.state, r.health, r.outcome) != before {
        changes.push(Change {
            at_ms,
            round: slice.round,
            from_state: before.0,
            to_state: r.state,
            health: r.health,
            outcome,
            reason: to_dormant.unwrap_or(ChangeReason::Round),
        });
    }
    Round {
        at_ms,
        outcome,
        evidence_ms: at_ms,
    }
}

/// An answered, `limited` or failed round ends the run of refusals and its 403 rule.
fn end_refusals(r: &mut Relay) {
    r.refused_since_ms = None;
    r.refused_no_only = false;
    r.cf_mitigated = false;
}

/// The words of the relay's run of refusals at `now_ms`; `None` with no run. The line texts are the census's.
pub fn words(relay: &Relay, now_ms: i64) -> Option<Words> {
    let since = relay.refused_since_ms?;
    Some(if !refuses(since, now_ms) {
        Words::Paused
    } else if !relay.refused_no_only {
        Words::Refuses
    } else if relay.cf_mitigated {
        Words::BotProtection
    } else {
        Words::RefusesDaily
    })
}
