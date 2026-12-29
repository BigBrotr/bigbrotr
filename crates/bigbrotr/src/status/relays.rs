//! The document of `bigbrotr status relays` (docs/spec/cli.md#status, "Parts"): the relays without a live socket, the
//! hosts paused for a refusal, the relays with no new connection left and the relays in backoff, each with its reason,
//! from the rows of `relay_status`.

use std::collections::{BTreeMap, BTreeSet};
use std::time::SystemTime;

use bigbrotr_core::doc::{CollectRelays, RoleState, StatusDoc, Verdict, every_key_required};
use bigbrotr_core::relay_state::refuses;
use bigbrotr_core::url::canonical;
use bigbrotr_store::pg::rows::relay_status::{Listed, NoLive, Outcome, RelayStatus, Socket};
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

use super::parts::Fires;
use crate::alerts::Part;
use crate::date::unix_ms;

/// `bigbrotr.status.relays/1`: the relays that collect does not read live now, and why.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[schemars(transform = every_key_required)]
pub(crate) struct RelaysDoc {
    pub(crate) format: RelaysFormat,
    pub(crate) ok: bool,
    pub(crate) as_of_ms: i64,
    /// `verdict` of `bigbrotr.status/1`: a part does not see the faults of the others.
    pub(crate) verdict: Verdict,
    /// The alerts that fire for this part and that its lists do not say. `[]`: read, and none; null while no rule was
    /// evaluated, as in `bigbrotr.status/1`.
    pub(crate) alerts: Option<Vec<Fires>>,
    /// `collects` of `bigbrotr.status/1`; `false`: no collect has a socket, so `revisit`, `no_live`, `spent` and `backoff`
    /// are empty.
    pub(crate) collects: bool,
    /// The state of collect: the lists are those of its last tick. Null before the first one.
    pub(crate) collect: Option<RoleState>,
    /// The age of that tick.
    pub(crate) heartbeat_age_s: Option<u64>,
    /// What holds a collect that is late or waits, when it is known (`held_by` of `bigbrotr.status/1`).
    pub(crate) held_by: Option<String>,
    /// `roles.collect.relays` of `bigbrotr.status/1`, of that tick: every relay that collect asks.
    pub(crate) relays: Option<CollectRelays>,
    /// The relays without a live socket: the daily `req` revisit reads them.
    pub(crate) revisit: Vec<Revisit>,
    /// The relays that refuse what live asks: they get no live connection before their next probe.
    pub(crate) no_live: Vec<Revisit>,
    /// The hosts whose pause has not ended, the first to end first. Their relays are in no other list.
    pub(crate) paused: Vec<PausedHost>,
    /// The relays whose live socket waits for a new connection, as theirs or those of their host are spent, the first to
    /// have one first.
    pub(crate) spent: Vec<Spent>,
    /// The relays that wait after a failed connection, the next attempt first.
    pub(crate) backoff: Vec<Backoff>,
}
format_word!(RelaysFormat, "bigbrotr.status.relays/1");

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub(crate) struct Revisit {
    /// The canonical URL (URL rules v1).
    #[serde(rename = "relay")]
    pub(crate) url: String,
    /// Its number in the registry.
    pub(crate) relay_id: i32,
    // docs/spec/collect.md#relays, rule 3, and #no-live.
    /// `live_budget`, `address_cap` or `traffic_limit`, and in `no_live` `auth_required`, `blocked` or
    /// `broad_filters_refused`; null in a row that does not say it.
    pub(crate) reason: Option<String>,
}

// docs/spec/collect.md#limits.
/// A relay with no new connection left.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[schemars(transform = every_key_required)]
pub(crate) struct Spent {
    /// The canonical URL (URL rules v1).
    #[serde(rename = "relay")]
    pub(crate) url: String,
    /// Its number in the registry.
    pub(crate) relay_id: i32,
    /// When the next connection can go, in Unix milliseconds; null in a row that does not say it.
    pub(crate) next_attempt_ms: Option<i64>,
}

// docs/spec/collect.md#backoff.
/// One paused host.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[schemars(transform = every_key_required)]
pub(crate) struct PausedHost {
    /// The name of the host.
    pub(crate) host: String,
    /// `refusing`: the run of refused rounds is 7 days or more, "refuses this installation"; else `paused`.
    pub(crate) state: PauseState,
    /// The end of the pause.
    pub(crate) until_ms: i64,
    /// The first refused round of the run; null before the census has seen one.
    pub(crate) refused_since_ms: Option<i64>,
    /// The answers that refused: that of the last connection of collect (`429`, `rate-limited`), else those of the last
    /// day with one. Empty: no row holds one.
    pub(crate) reasons: Vec<String>,
    /// The relays of the host that collect asks.
    pub(crate) relays: Vec<String>,
}

/// How a host refuses: for some time, or for 7 days and more. A closed list.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "lowercase")]
pub(crate) enum PauseState {
    Paused,
    Refusing,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[schemars(transform = every_key_required)]
pub(crate) struct Backoff {
    #[serde(rename = "relay")]
    pub(crate) url: String,
    /// Its number in the registry.
    pub(crate) relay_id: i32,
    /// The failed attempts in a row.
    pub(crate) attempts: i32,
    /// The next attempt to connect, in Unix milliseconds; null when none waits.
    pub(crate) next_attempt_ms: Option<i64>,
    // docs/spec/census.md#check-result.
    /// The word of the last error; null when none is known.
    pub(crate) reason: Option<String>,
}

/// The document of `rows` (`Coordination::out_of_live`) at `now_ms`. `is_read`: whether the file has collect read the
/// relay of a URL, because the row of a relay that left the list, or whose network was turned off, keeps its last state,
/// as each row does where no collect runs. `status`: that of the same read.
pub(crate) fn document(
    rows: &[Listed],
    is_read: impl Fn(&str) -> bool,
    status: &StatusDoc,
) -> RelaysDoc {
    let (now_ms, collects) = (status.as_of_ms, status.collects);
    let collect = status.roles.collect.as_ref();
    let alerts = Fires::of(status, Part::Relays);
    let pauses = pauses(rows, now_ms);
    let (paused, free): (Vec<&Listed>, Vec<&Listed>) = rows
        .iter()
        .filter(|l| is_read(&l.url))
        .partition(|l| pauses.contains_key(&host(l)));
    let of = |socket: Socket| {
        let free = free.iter().filter(move |_| collects);
        free.filter(move |l| l.row.tick.socket == socket)
    };
    let mut backoff: Vec<Backoff> = of(Socket::Backoff)
        .map(|l| Backoff {
            url: l.url.clone(),
            relay_id: l.row.tick.relay,
            attempts: l.row.tick.attempts,
            next_attempt_ms: l.row.tick.next_attempt.map(unix_ms),
            reason: l.row.tick.last_error.clone(),
        })
        .collect();
    backoff.sort_by_key(|b| (b.next_attempt_ms, b.relay_id));
    let mut spent: Vec<Spent> = of(Socket::Spent)
        .map(|l| Spent {
            url: l.url.clone(),
            relay_id: l.row.tick.relay,
            next_attempt_ms: l.row.tick.next_attempt.map(unix_ms),
        })
        .collect();
    spent.sort_by_key(|s| (s.next_attempt_ms, s.relay_id));
    let by_rule = |l: &&Listed| Revisit {
        url: l.url.clone(),
        relay_id: l.row.tick.relay,
        reason: l.row.tick.no_live.map(|r| r.as_str().to_owned()),
    };
    let shut = |l: &&&Listed| l.row.tick.no_live.is_some_and(NoLive::refuses);
    let no_live = free.iter().filter(|l| collects && shut(l));
    RelaysDoc {
        format: RelaysFormat::V1,
        ok: true,
        as_of_ms: now_ms,
        verdict: status.verdict.clone(),
        alerts,
        collects,
        collect: collect.map(|c| c.state),
        heartbeat_age_s: collect.map(|c| c.heartbeat_age_s),
        held_by: collect.and_then(|c| c.held_by.clone()),
        relays: collect.map(|c| c.relays),
        revisit: of(Socket::Revisit)
            .filter(|l| !shut(l))
            .map(by_rule)
            .collect(),
        no_live: no_live.map(by_rule).collect(),
        paused: paused_hosts(&paused, &pauses, now_ms),
        spent,
        backoff,
    }
}

/// The host of a relay; a stored URL that the URL rules refuse stands for its own host.
fn host(l: &Listed) -> String {
    canonical(&l.url).map_or_else(|_| l.url.clone(), |u| u.host().to_owned())
}

/// The end of the pause of each paused host. The pause is one for all relays of a host, and a relay that joined it
/// later has no pause in its own row.
fn pauses(rows: &[Listed], now_ms: i64) -> BTreeMap<String, i64> {
    let mut hosts = BTreeMap::new();
    for l in rows {
        if let Some(until_ms) = l.row.refused_until.map(unix_ms).filter(|u| *u > now_ms) {
            let end = hosts.entry(host(l)).or_insert(until_ms);
            *end = until_ms.max(*end);
        }
    }
    hosts
}

/// The hosts of `rows`, each with its end in `pauses`.
fn paused_hosts(rows: &[&Listed], pauses: &BTreeMap<String, i64>, now_ms: i64) -> Vec<PausedHost> {
    let mut hosts: BTreeMap<String, Vec<&Listed>> = BTreeMap::new();
    for l in rows {
        hosts.entry(host(l)).or_default().push(l);
    }
    let mut paused: Vec<PausedHost> = hosts
        .into_iter()
        .map(|(host, rows)| {
            let since = rows.iter().filter_map(|l| l.row.refused_since).min();
            let refused_since_ms = since.map(unix_ms);
            PausedHost {
                until_ms: pauses.get(&host).copied().unwrap_or(now_ms),
                host,
                state: if refused_since_ms.is_some_and(|s| refuses(s, now_ms)) {
                    PauseState::Refusing
                } else {
                    PauseState::Paused
                },
                refused_since_ms,
                reasons: reasons(rows.iter().map(|l| &l.row)),
                relays: rows.iter().map(|l| l.url.clone()).collect(),
            }
        })
        .collect();
    paused.sort_by(|a, b| (a.until_ms, &a.host).cmp(&(b.until_ms, &b.host)));
    paused
}

/// The answers that refused a host. The census writes no outcome of its own, only the counts of `refusals_day`.
fn reasons<'a>(rows: impl Iterator<Item = &'a RelayStatus> + Clone) -> Vec<String> {
    let last: Option<(SystemTime, &str)> = rows
        .clone()
        .filter(|r| r.tick.outcome == Some(Outcome::Refused))
        .filter_map(|r| Some((r.tick.outcome_at?, r.tick.outcome_reason.as_deref()?)))
        .max();
    if let Some((_, reason)) = last {
        return vec![reason.to_owned()];
    }
    let day = rows
        .clone()
        .filter(|r| {
            r.refusals_day
                .as_ref()
                .is_some_and(|v| v.as_object().is_some_and(|m| !m.is_empty()))
        })
        .filter_map(|r| r.day)
        .max();
    let answers: BTreeSet<String> = rows
        .filter(|r| r.day == day)
        .filter_map(|r| r.refusals_day.as_ref()?.as_object())
        .flat_map(|m| m.keys().cloned())
        .collect();
    answers.into_iter().collect()
}
