//! The alert rules of docs/spec/flow.md#alerts, each defined once: its name, its severity, a pure condition over the
//! plain data of the status rows, the time the condition must hold, what it says and its `fix`. A condition answers
//! only "holds now"; the hold time, the onset, the state of each rule and the verdict are the evaluation of maintain
//! (`eval`), at each tick, over the inputs that `inputs` reads from the rows.

mod eval;
pub(crate) mod metrics;
pub(crate) mod notify;
mod reference;
pub(crate) mod rules_file;

use std::collections::{BTreeMap, BTreeSet};

use bigbrotr_core::doc::{RoleState, TextIndex, TextIndexStop};
use bigbrotr_core::sign::may_sign;
use bigbrotr_core::url::canonical;
use bigbrotr_query::search::TEXT_INDEX;
use bigbrotr_store::lookup::{LISTED_DOWN_HOLD_S, SEEN_ON_NO_OTHER_HIGH};
use bigbrotr_store::pg::rows::alert_state::{Alert, State as AlertState};
use bigbrotr_store::pg::rows::governor::Live;
use bigbrotr_store::pg::rows::relay_status::Listed;
use bigbrotr_store::pg::rows::role_status::{PRUNE_PAUSE, Role, RoleStatus, Sessions, State};

use crate::config::Derived;
use crate::date::unix_ms;
use crate::render::form::{age, disk_size, size};
use crate::site::here;
use crate::status::stages::{CHAIN_HOT, Collect, MaintainSeen, PARTS_HOT};
use crate::status::{self, PRUNE, Rows, STALE_MS, Unread};

pub(crate) use eval::{Change, Evaluation, Previous, Starts, evaluate, verdict};
pub(crate) use reference::{AlertRule, AlertRulesDoc};

/// A day in ms: the day counters of `relay_status` and the time left to the history guard count in it.
const DAY_MS: i64 = 86_400_000;
/// `RoleDown`: more starts of one role than this in `RESTARTS_MS` (start values).
pub(crate) const RESTARTS: usize = 3;
const RESTARTS_MS: i64 = 600_000;
/// `RoleDown` for a role whose process lives and gives no tick for this long. A guard, not a measure (start value): a
/// healthy role ends a tick in seconds, and while an engine that holds it has its own alert (`EngineDown`) no time makes
/// it down, so after this time the process hangs and a restart costs less than more waiting.
pub(crate) const LATE_MS: i64 = 600_000;
/// `RoleDown` for a role with no row this long after the start of collect (start value): each role starts with it, and
/// its first tick is 10 s after its start.
const FIRST_TICK_MS: i64 = 120_000;
/// The word of a value that names a role whose process lives, and those of one that never gave a tick: the fix of the
/// role follows from them.
pub(crate) const LATE: &str = " late ";
pub(crate) const NO_ROW: &str = "has no status row";
/// What holds a late collect when an epoch of it has been open for longer than 3 ticks.
const CHAIN: &str = "chain";
/// What a person reads for the stage that holds a role: no word for a part of the program
/// (docs/spec/cli.md#first-screen, rule 5).
pub(crate) fn held(stage: Option<&str>) -> &'static str {
    match stage {
        Some(CHAIN) => "a write takes long",
        _ => "an engine or the disk is slow",
    }
}

/// `EngineDown`: ClickHouse has not answered for this long (start value); a normal restart ends before it.
const ENGINE_MS: i64 = 60_000;
const ENGINE_DOWN: &str = "EngineDown";
/// The word of a `RoleDown` value that restarts fired: the stored row of an earlier maintain tells its cause by it.
const RESTARTED: &str = "restarted";
/// The rule that is `warn` where collect asks one relay: one relay that is down is no fault of the installation.
const NOTHING_LIVE: &str = "NothingLive";
/// The first words of a `DiskLow` value that the growth fired, for the same reason.
const GROWTH: &str = "history guard in";
/// The names of collect and of maintain in the rows of the roles.
const COLLECT: &str = "collect";
const MAINTAIN: &str = "maintain";
/// `BackupLate`: the last good backup is older than this (start value).
pub(crate) const BACKUP_LATE_MS: i64 = 26 * 3_600_000;
/// `DiskLow`: the 7-day growth reaches the history guard in fewer days than this (start value).
const DISK_DAYS: u64 = 14;

/// How a rule wakes a person and sets the verdict (docs/spec/flow.md#alerts, "Severity and verdict").
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Severity {
    /// The record or a role is at risk now: the verdict is `fail`.
    Critical,
    /// The installation works, and a person must act soon: the verdict is `warn`.
    Warn,
    /// A warning: it shows in `status` and on the status page, wakes nobody, and makes the verdict `warn`.
    Warning,
}

impl Severity {
    /// The word of `alert_state.severity` and of a notification: a warning is `warn`, as for the verdict.
    pub(crate) fn word(self) -> &'static str {
        match self {
            Severity::Critical => "critical",
            Severity::Warn | Severity::Warning => "warn",
        }
    }
}

/// One rule. `says` and `fix` are the cells of its row in docs/spec/flow.md#alerts, with the commands as code spans.
#[derive(Debug)]
pub(crate) struct Rule {
    pub(crate) name: &'static str,
    pub(crate) severity: Severity,
    /// The sentence of the condition, with its start value and its hold time, for `schema alerts`.
    pub(crate) when: &'static str,
    /// The value as shown while the condition holds now, else `None`.
    pub(crate) condition: fn(&Inputs) -> Option<String>,
    /// How long the condition holds before the rule fires, seconds.
    pub(crate) hold_s: u64,
    /// A clause of the condition that fires the rule at once, with no hold (the time left of `DiskLow`).
    pub(crate) at_once: Option<fn(&Inputs) -> Option<String>>,
    /// Whether the rule exists on this installation: a backup rule only with a backup target.
    pub(crate) exists: fn(&Inputs) -> bool,
    /// Whether this tick read the input of the condition, for a rule that fires with this row; without it the rule goes
    /// on: a value that was not read ends no alert.
    pub(crate) read: fn(&Inputs, &Alert) -> bool,
    pub(crate) says: &'static str,
    pub(crate) fix: &'static str,
}

impl Rule {
    /// The commands of `fix`: its code spans, in order, as a notification and the verdict carry them.
    pub(crate) fn commands(&self) -> Vec<String> {
        self.fix
            .split('`')
            .skip(1)
            .step_by(2)
            .map(str::to_owned)
            .collect()
    }
}

/// What the row and the session of a role say of its process.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Life {
    /// It ticks, its operator stopped it, or a prune has it wait.
    Well,
    /// Its process lives, and its last tick is older than 3 ticks: slow is not down.
    Late,
    Down,
}

/// A role as `RoleDown`, `RoleLate` and `status` judge it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct RoleRow {
    pub(crate) role: &'static str,
    /// The age of its last sign of life, ms: its heartbeat, or the start of its session when that is newer. Without a
    /// row, the time since the start of collect.
    pub(crate) age_ms: i64,
    /// A session of the role holds the schema lock, as each role does while it runs: its process lives.
    pub(crate) alive: bool,
    /// The role never gave a tick: it has no row.
    pub(crate) no_row: bool,
    /// Its session is young and its tick old: a start that has given no tick. It proves nothing yet: a role can end at
    /// each start, before its first tick.
    pub(crate) starts: bool,
    /// What holds a role that does not tick, when it is known: a stage, by a row, or `PRUNE`, by its lock.
    pub(crate) held_by: Option<&'static str>,
    /// `EngineDown` fires and the first tick of the role needs ClickHouse: it can be late for as long as that lasts, and
    /// its restart mends nothing.
    pub(crate) engine_down: bool,
    /// The row says the role stopped cleanly: its operator stopped it, so it is not down.
    pub(crate) stopped: bool,
    /// The start of this run of the role, Unix ms: a new value is a start.
    pub(crate) since_ms: i64,
    /// The starts of the role in the last 10 min, as `Starts` counted them; those of maintain as collect did.
    pub(crate) restarts: usize,
    /// `restarts` misses no start: the counter ran for the last 10 min, or the role started before them.
    pub(crate) restarts_known: bool,
}

impl RoleRow {
    /// The one judgement of a role from its row and its session (docs/spec/flow.md#alerts); its restarts are apart.
    pub(crate) fn life(&self) -> Life {
        let most = if self.no_row { FIRST_TICK_MS } else { STALE_MS };
        if self.stopped || self.waits() || self.age_ms <= most {
            Life::Well
        } else if self.alive && (self.engine_down || self.age_ms <= LATE_MS) {
            Life::Late
        } else {
            Life::Down
        }
    }

    /// A prune has the role stand still, however long it takes, and its process lives.
    pub(crate) fn waits(&self) -> bool {
        self.held_by == Some(PRUNE)
    }

    /// `collect late 47 s: a write takes long`, for a role that is late or was for too long.
    fn late(&self) -> String {
        let held = self
            .held_by
            .map_or(String::new(), |by| format!(": {}", held(Some(by))));
        let age = age(u64::try_from(self.age_ms).unwrap_or(0));
        format!("{}{LATE}{age}{held}", self.role)
    }
}

/// One listed relay with no answer since a failed round, by its id alone: the value of a rule goes into the log of
/// maintain, which names a relay by its id (docs/spec/security.md#logs).
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct RelayDown {
    pub(crate) relay: u32,
    /// `failing` or `down`.
    pub(crate) word: &'static str,
}

/// The backup facts of an installation with a backup target.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(crate) struct Backup {
    /// The age of the last good backup, ms: the `ended` of the newest `done` job row `backup`, else the `started` of
    /// the `queued` one; `None` while maintain cannot read the rows.
    pub(crate) age_ms: Option<i64>,
    /// No backup is done yet: `age_ms` counts from the first sight of the target.
    pub(crate) none_done: bool,
    /// The partitions whose backup chain a failed verify marked bad; `None` while not read.
    pub(crate) chain_bad: Option<u64>,
    /// How many partitions of the newest backup have no proof of the last 33 days (`verify::late`); `None` with none.
    pub(crate) late_proof: Option<String>,
}

/// The values that the conditions read, from the status rows: `None` where the rows hold no value, and no condition
/// holds on a missing value. A rule fed by a status row holds only on a row that is not stale (at most 3 ticks old):
/// the values of a role that stopped writing are old, and `RoleDown` judges that role.
#[derive(Clone, Debug, PartialEq)]
pub(crate) struct Inputs {
    /// The file runs a collect. With `false` the rules on its values do not exist (docs/spec/config.md#questions).
    pub(crate) collects: bool,
    /// The `governor` row is not stale.
    pub(crate) fresh: bool,
    /// The time since the first of the last ticks of maintain that ClickHouse did not answer, ms; 0 when it answers.
    pub(crate) engine_silent_ms: i64,
    /// The relays with a live subscription, and all that collect asks; `None` without a fresh part of collect, and while
    /// the collection guard holds the subscriptions closed.
    pub(crate) live: Option<(u64, u64)>,
    /// The role state of collect is `paused` by the collection guard, which holds its live subscriptions closed. `None`
    /// for a collect that does not tick: one that is late, that a prune has wait, or that is stopped.
    pub(crate) paused: Option<bool>,
    /// `lag.live_p95_s` of the part of collect.
    pub(crate) live_lag_p95_s: Option<f64>,
    /// The history credit of collect, bytes; `None` without a fresh part of collect: the tick of a job writes credit 0
    /// into a fresh row (docs/spec/flow.md#governor).
    pub(crate) credit: Option<u64>,
    /// The column `rejected` of the `governor` row: `RejectedInserts` of the engine since its start.
    pub(crate) rejected_total: Option<u64>,
    /// The inserts that the engine rejected since the evaluation read `rejected_total` before (`Previous::count`), with
    /// the restart rule of docs/spec/flow.md#governor: a value below the last one is the new value. `None` at the first
    /// reading and from `inputs`.
    pub(crate) rejected_inserts: Option<u64>,
    /// `ingest.repeated_bodies_share` of the part of collect.
    pub(crate) repeated_bodies: Option<f64>,
    /// The lowest free space of the policy, bytes.
    pub(crate) disk_free: Option<u64>,
    /// The alert floor of docs/spec/flow.md#disk, 2 × the `disk_free_min` of the governor, bytes: the limit that
    /// `status disk` shows.
    pub(crate) disk_alert: Option<u64>,
    /// The collection guard, 4/3 × the `disk_free_min` of the governor, and the free space above which it is left, bytes.
    pub(crate) collection_guard: Option<(u64, u64)>,
    /// The history guard, 5/3 × the `disk_free_min` of the governor, bytes.
    pub(crate) history_guard: Option<u64>,
    /// The growth of the record of the last 7 days, bytes a day; `None` while it is not known.
    pub(crate) growth_per_day: Option<u64>,
    /// The offset of the host clock as the census measures it, seconds (docs/spec/census.md#clock); `None` while it is
    /// not known.
    pub(crate) clock_offset_s: Option<i64>,
    /// The seen-on-no-other share of each relay that collect asks (docs/spec/flow.md#seen-on-no-other); `None` while
    /// that share is not known.
    pub(crate) shares: BTreeMap<i32, Option<f64>>,
    /// The hosts refused more than once on the day of the counters, and the hosts with a status row of that day.
    pub(crate) refused_hosts: (u32, u32),
    /// collect where the file runs it, from its part of the `governor` row, and each other role with a status row.
    pub(crate) roles: Vec<RoleRow>,
    /// P and L of the `governor` row; `None` when its tick could not read the engine.
    pub(crate) parts: Option<f64>,
    pub(crate) chain: Option<f64>,
    /// The limit of the epoch transaction, ms (`stages.store.commit_limit_ms` of the `governor` row); `None` before
    /// the first transaction of a writer, and on a key that is no whole number of ms.
    pub(crate) commit_limit_ms: Option<u64>,
    /// `None`: no backup target, so the backup rules do not exist.
    pub(crate) backup: Option<Backup>,
    /// With an explicit `[collect] relays` list, its relays with no answer since a failed round; empty without a list.
    pub(crate) listed_down: Vec<RelayDown>,
    /// The addresses that the relay map gives themselves although they are aliases, by id: a cycle, or a chain that is
    /// too long.
    pub(crate) map_broken: Vec<u32>,
    /// The broken or unexpected parts of record tables in `system.detached_parts`; `None` while not read.
    pub(crate) record_parts_broken: Option<u64>,
    /// The events of maintain's last weekly scrub sample whose id or signature does not verify; `None` before one.
    pub(crate) scrub_failed: Option<u64>,
    /// Why maintain stopped the text index; `None` while it runs, or with the key off.
    pub(crate) index_stop: Option<TextIndexStop>,
}

impl Inputs {
    /// Whether a role other than maintain is late or down by its row.
    pub(crate) fn silent(&self) -> bool {
        let silent = |r: &RoleRow| r.role != MAINTAIN && r.life() != Life::Well;
        self.roles.iter().any(silent)
    }
}

/// What maintain reads beside the status rows, for the rules of v0.3.
#[derive(Clone, Debug, Default, PartialEq)]
pub(crate) struct Beside {
    pub(crate) engine_silent_ms: i64,
    /// `None`: no backup target.
    pub(crate) backup: Option<Backup>,
    /// With an explicit `[collect] relays` list: its relays with no answer since a failed round.
    pub(crate) listed: Vec<RelayDown>,
    /// The relays that collect asks: `active`, and of the list when there is one. The row of another relay can hold its
    /// last share until the next tick of collect.
    pub(crate) collected: BTreeSet<i32>,
    pub(crate) map_broken: Vec<u32>,
    pub(crate) record_parts_broken: Option<u64>,
    pub(crate) scrub_failed: Option<u64>,
    pub(crate) growth_per_day: Option<u64>,
}

fn always(_: &Inputs) -> bool {
    true
}

/// For a rule whose rows always hold its value: a tick that cannot read them evaluates no rule.
fn in_rows(_: &Inputs, _: &Alert) -> bool {
    true
}

/// The value of the stored row `w` holds `word`.
fn says(w: &Alert, word: &str) -> bool {
    w.value.as_deref().is_some_and(|v| v.contains(word))
}

/// The relay that the value of `SeenOnNoOtherHigh` in the row `w` names.
fn relay_of(w: &Alert) -> Option<i32> {
    let (relay, _) = w
        .value
        .as_deref()?
        .strip_prefix("relay ")?
        .split_once(':')?;
    relay.parse().ok()
}

fn with_collect(i: &Inputs) -> bool {
    i.collects
}

fn with_target(i: &Inputs) -> bool {
    i.backup.is_some()
}

/// How many addresses `RelayMapCycle` names.
const NAMED: usize = 20;

/// The rules, those of a dead engine and of no live relay first: they are the cause of others. The conditions are start
/// values.
pub(crate) const RULES: &[Rule] = &[
    Rule {
        name: ENGINE_DOWN,
        severity: Severity::Critical,
        when: "ClickHouse has not answered a tick of maintain for 60 s",
        condition: |i| {
            let silent = i.engine_silent_ms;
            (silent > ENGINE_MS).then(|| {
                let silent = age(u64::try_from(silent).unwrap_or(0));
                format!("clickhouse has not answered for {silent}")
            })
        },
        hold_s: 0,
        at_once: None,
        exists: always,
        read: in_rows,
        says: "ClickHouse does not answer: nothing is archived until it does",
        fix: "`docker compose ps clickhouse`; `docker compose logs clickhouse --tail 50`",
    },
    Rule {
        name: NOTHING_LIVE,
        severity: Severity::Critical,
        when: "collect asks relays and none has a live subscription for 10 min",
        condition: |i| {
            let (_, asked) = i.live.filter(|(live, asked)| *live == 0 && *asked > 0)?;
            Some(format!("0 of {asked} relays live"))
        },
        hold_s: 10 * 60,
        at_once: None,
        exists: with_collect,
        read: |i, _| i.live.is_some(),
        says: "no relay has a live subscription: what the relays send now is not read",
        fix: "check the network and the DNS of this host first; `bigbrotr status relays` gives the reason of each relay",
    },
    Rule {
        name: "LiveLagHigh",
        severity: Severity::Warn,
        when: "live lag above 5 s for 5 min",
        condition: |i| {
            let lag = i.live_lag_p95_s.filter(|s| *s > 5.0)?;
            Some(format!("live lag {lag:.2} s"))
        },
        hold_s: 5 * 60,
        at_once: None,
        exists: with_collect,
        read: |i, _| i.live_lag_p95_s.is_some(),
        says: "the chain or the engine cannot keep up, or the epoch has grown",
        fix: "`bigbrotr status collect` names the slow stage; with parts high, `bigbrotr status history`",
    },
    Rule {
        name: "HistoryCreditZero",
        severity: Severity::Warn,
        when: "the history credit is 0 for 30 min",
        condition: |i| (i.credit? == 0).then(|| "history speed 0 %".to_owned()),
        hold_s: 30 * 60,
        at_once: None,
        exists: with_collect,
        read: |i, _| i.credit.is_some(),
        says: "history has had no credit for half an hour: the engine is saturated (parts, merges or disk) or cannot be \
               read, or the day's share of the monthly transfer limit is spent",
        fix: "`bigbrotr status history`",
    },
    Rule {
        name: "CollectionPaused",
        severity: Severity::Critical,
        when: "collect has closed its live subscriptions at the collection guard of the disk",
        condition: |i| {
            let (free, (guard, left)) = (i.disk_free?, i.collection_guard?);
            i.paused?.then(|| {
                let limit = if free < guard {
                    format!("stops below {}", disk_size(guard))
                } else {
                    format!("starts again above {}", disk_size(left))
                };
                format!("{} free, live {limit}", disk_size(free))
            })
        },
        hold_s: 0,
        at_once: None,
        exists: with_collect,
        read: |i, _| i.paused.is_some() && i.disk_free.is_some(),
        says: "live collection is stopped: what relays send now is not read, and its first-seen times cannot be had \
               later",
        fix: "`bigbrotr status disk`",
    },
    Rule {
        name: "InsertRejected",
        severity: Severity::Critical,
        when: "any rejected insert",
        condition: |i| {
            let n = i.rejected_inserts.filter(|n| *n > 0)?;
            Some(format!("rejected inserts since the last tick: {n}"))
        },
        hold_s: 0,
        at_once: None,
        exists: always,
        read: |i, _| i.rejected_total.is_some(),
        says: "the engine refused an insert: its last defence fired",
        fix: "`bigbrotr status disk`; free space with `bigbrotr prune --before <YYYY-MM>` or more disk",
    },
    Rule {
        name: "RepeatedBodies",
        severity: Severity::Warn,
        when: "the share of repeated bodies above 1%",
        condition: |i| {
            let r = i.repeated_bodies.filter(|r| *r > 0.01)?;
            Some(format!("repeated bodies {:.2}%", r * 100.0))
        },
        hold_s: 0,
        at_once: None,
        exists: with_collect,
        read: |i, _| i.repeated_bodies.is_some(),
        says: "the dedupe map leaks: memory or a bug",
        fix: "`bigbrotr status collect -v` (dedupe line); report it with `bigbrotr doctor --report`",
    },
    Rule {
        name: "DiskLow",
        severity: Severity::Warn,
        when: "the growth of the last 7 days reaches the history guard in less than 14 days, or the free space \
              below 2 × `disk_free_min` for 10 min",
        condition: |i| {
            let (free, alert) = (i.disk_free?, i.disk_alert?);
            (free < alert).then(|| format!("free {} below {}", size(free), size(alert)))
        },
        hold_s: 10 * 60,
        at_once: Some(|i| {
            let (free, growth) = (i.disk_free?, i.growth_per_day.filter(|g| *g > 0)?);
            let left = free.saturating_sub(i.history_guard?);
            (left < DISK_DAYS.saturating_mul(growth))
                .then(|| format!("{GROWTH} {} days at {}/day", left / growth, size(growth)))
        }),
        exists: always,
        read: |i, w| i.disk_free.is_some() && (i.growth_per_day.is_some() || !says(w, GROWTH)),
        says: "history stops at the history guard, then live at the collection guard",
        fix: "`bigbrotr status disk`",
    },
    Rule {
        name: "ClockOffset",
        severity: Severity::Warn,
        when: "the absolute offset of the host clock above 60 s",
        condition: |i| {
            let s = i.clock_offset_s.filter(|s| !may_sign(Some(*s)))?;
            Some(format!("clock offset {s} s"))
        },
        hold_s: 0,
        at_once: None,
        exists: always,
        read: |i, _| i.clock_offset_s.is_some(),
        says: "nothing is signed for the network, and each arrival time is wrong by the offset",
        fix: "check time synchronisation on the host (`timedatectl status`)",
    },
    // The relay by its id alone: its URL holds bytes that a relay list chose, and no notification carries them
    // (docs/spec/security.md#outbound, `notify_has_no_relay_bytes`).
    Rule {
        name: "SeenOnNoOtherHigh",
        severity: Severity::Warn,
        when: "the seen-on-no-other share of one relay above 25%",
        condition: |i| {
            let (relay, share) = i
                .shares
                .iter()
                .filter_map(|(relay, share)| {
                    Some((relay, share.filter(|s| *s > SEEN_ON_NO_OTHER_HIGH)?))
                })
                .max_by(|a, b| a.1.total_cmp(&b.1))?;
            Some(format!(
                "relay {relay}: seen on no other {:.1}%",
                share * 100.0
            ))
        },
        hold_s: 0,
        at_once: None,
        exists: with_collect,
        // The share of the relay that fired it, or the news that collect asks that relay no more: `relay block`.
        read: |i, w| {
            relay_of(w).is_none_or(|relay| i.shares.get(&relay).is_none_or(Option::is_some))
        },
        says: "past the history guard its live subscription closes first; keep, ask for fewer kinds, or block: the \
               person decides",
        fix: "`bigbrotr relay show <url>` shows what it sends; `bigbrotr relay block <url>` if the person decides so",
    },
    Rule {
        name: "RefusedHigh",
        severity: Severity::Warn,
        when: "more than 5% of the active hosts refused this installation more than once on the current UTC day",
        condition: |i| {
            let (refused, hosts) = i.refused_hosts;
            (u64::from(refused) * 20 > u64::from(hosts)).then(|| {
                format!("{refused} of {hosts} hosts refused this installation more than once today")
            })
        },
        hold_s: 0,
        at_once: None,
        exists: always,
        read: in_rows,
        says: "relays rate-limit or block this installation; coverage falls where they do",
        fix: "`bigbrotr relay list --socket refused`; the operators page says what relays see",
    },
    Rule {
        name: "BackupLate",
        severity: Severity::Warn,
        when: "a backup target is set, and the last good backup is more than 26 h old; with no backup yet, the \
              target was set more than 26 h ago; or a partition of the newest backup has had no passed proof for 33 days",
        condition: |i| {
            let b = i.backup.as_ref()?;
            let Some(age_ms) = b.age_ms.filter(|a| *a > BACKUP_LATE_MS) else {
                return b.late_proof.clone();
            };
            let hours = age_ms / 3_600_000;
            Some(if b.none_done {
                format!("no backup since the target was set {hours} h ago")
            } else {
                format!("last backup {hours} h ago")
            })
        },
        hold_s: 0,
        at_once: None,
        exists: with_target,
        read: |i, _| i.backup.as_ref().is_none_or(|b| b.age_ms.is_some()),
        says: "the backup schedule fails, or the proof of a backup does not come",
        fix: "`bigbrotr backup run` shows the error; `bigbrotr backup list`; for a proof, `bigbrotr status backup` shows \
              what it waits for",
    },
    // The file judges collect: it is never down where every kind is `skip`. A row that says `stopped` is a role that its
    // operator stopped.
    Rule {
        name: ROLE_DOWN,
        severity: Severity::Critical,
        when: "the last sign of life of a role that did not stop cleanly is older than 3 ticks (30 s), or its process \
              lives and gave no tick for 10 min, or it has no status row 2 min after the start of collect, or it \
              restarted more than 3 times in 10 min",
        condition: |i| roles_down(&i.roles),
        hold_s: 0,
        at_once: None,
        exists: always,
        read: |i, w| {
            let missed =
                |r: &RoleRow| !r.restarts_known && says(w, &format!("{} {RESTARTED}", r.role));
            // A role that ends at each start is down through all of them, with one post.
            let starts = |r: &RoleRow| r.starts && says(w, r.role);
            !i.roles.iter().any(|r| missed(r) || starts(r))
        },
        says: "the role is down or restarts again and again",
        fix: "`docker compose ps`; `docker compose logs <role>`",
    },
    Rule {
        name: ROLE_LATE,
        severity: Severity::Warn,
        when: "the process of a role lives, and its last tick is more than 30 s old, for 1 min",
        condition: |i| roles_late(&i.roles),
        hold_s: 60,
        at_once: None,
        exists: always,
        read: in_rows,
        says: "the role runs, and its ticks wait: an engine or the disk is slow",
        fix: "`bigbrotr status collect` names the slow stage; `docker compose logs <role>`",
    },
    Rule {
        name: "ListedRelayDown",
        severity: Severity::Warn,
        when: "with an explicit `[collect] relays` list: a listed relay gives no answer for 5 min",
        condition: |i| {
            let down: Vec<String> = i
                .listed_down
                .iter()
                .map(|r| format!("relay {} {}", r.relay, r.word))
                .collect();
            (!down.is_empty()).then(|| down.join(", "))
        },
        hold_s: LISTED_DOWN_HOLD_S,
        at_once: None,
        exists: always,
        read: in_rows,
        says: "the relay does not answer NIP-01 on a fresh connection",
        fix: "`bigbrotr relay show <url>` gives the reason",
    },
    Rule {
        name: "RelayMapCycle",
        severity: Severity::Warn,
        when: "the relay map holds an alias chain longer than 8 steps or a cycle",
        condition: |i| {
            // An import can bring any number of them.
            let named: Vec<String> = i
                .map_broken
                .iter()
                .take(NAMED)
                .map(|relay| format!("relay {relay}"))
                .collect();
            let more = match i.map_broken.len().saturating_sub(NAMED) {
                0 => String::new(),
                n => format!(" and {n} more"),
            };
            (!named.is_empty()).then(|| format!("{}{more}", named.join(", ")))
        },
        hold_s: 0,
        at_once: None,
        exists: always,
        read: in_rows,
        says: "the addresses of that chain map to themselves, so their sightings count apart",
        fix: "`bigbrotr relay show <url>` for each address named; report it with `bigbrotr doctor --report`",
    },
    Rule {
        name: "BackupVerifyFailed",
        severity: Severity::Warn,
        when: "a step of `bigbrotr backup verify` found a piece that does not restore, or counts that differ",
        condition: |i| {
            let n = i.backup.as_ref()?.chain_bad.filter(|n| *n > 0)?;
            Some(format!("the backup chain of {n} partitions is marked bad"))
        },
        hold_s: 0,
        at_once: None,
        exists: with_target,
        read: |i, _| i.backup.as_ref().is_none_or(|b| b.chain_bad.is_some()),
        says: "a backup is damaged at the target; the record itself is not touched",
        fix: "the failed verify marks the backup chain of that partition bad, and the next backup starts a new base for \
              it: `bigbrotr backup run` does it now; `bigbrotr backup verify <id> --all` checks the other pieces; delete \
              nothing",
    },
    Rule {
        name: "RecordPartBroken",
        severity: Severity::Critical,
        when: "`system.detached_parts` holds a broken or unexpected part of a record table",
        condition: |i| {
            let n = i.record_parts_broken.filter(|n| *n > 0)?;
            Some(format!("{n} broken or unexpected parts of record tables"))
        },
        hold_s: 0,
        at_once: None,
        exists: always,
        read: |i, _| i.record_parts_broken.is_some(),
        says: "the engine set record rows aside; a record row cannot be rebuilt",
        fix: "delete nothing; `bigbrotr doctor --report` into an issue; if the rows matter, restore a backup into \
              a new data folder",
    },
    Rule {
        name: "ScrubFailed",
        severity: Severity::Critical,
        when: "the weekly scrub sample of maintain found a stored event whose id or signature does not verify",
        condition: |i| {
            let n = i.scrub_failed.filter(|n| *n > 0)?;
            Some(format!("{n} events of the scrub sample do not verify"))
        },
        hold_s: 0,
        at_once: None,
        exists: always,
        read: |i, _| i.scrub_failed.is_some(),
        says: "record rows are damaged: the disk, memory or a bug",
        fix: "delete nothing; `bigbrotr scrub --json` over every row, then open an issue with its output",
    },
    // 5 s is the floor of the limit (docs/spec/flow.md#commit-limit): above it, the p99 of the last commits has
    // raised it.
    Rule {
        name: "CommitSlow",
        severity: Severity::Warn,
        when: "the limit of the epoch transaction above 5 s for 10 min",
        condition: |i| {
            let ms = i.commit_limit_ms.filter(|ms| *ms > 5_000)?;
            Some(format!("epoch transaction limit {ms} ms"))
        },
        hold_s: 10 * 60,
        at_once: None,
        exists: always,
        // A fresh row with no key: no writer uses a limit.
        read: |i, _| i.fresh,
        says: "epoch transactions in PostgreSQL take seconds at p99: a slow or full disk, or a busy PostgreSQL; each \
               one can now hold the chain up to the limit",
        fix: "`bigbrotr status collect -v` (chain line); check the disk and the load of PostgreSQL",
    },
    Rule {
        name: "TextIndexStopped",
        severity: Severity::Warn,
        when: "maintain stopped the text index, because an insert, a merge or its build failed on memory, and the key \
               is still on",
        condition: |i| i.index_stop.as_ref().map(status::index_stopped),
        hold_s: 0,
        at_once: None,
        exists: always,
        read: in_rows,
        says: "search answers as off; collection and merges go on without the index",
        fix: "`bigbrotr config env && docker compose up -d`, after enabled = false in [search], ends the alert; after \
              enabled = true, with more memory in [resources], the same command builds the index again",
    },
    Rule {
        name: "PartsHigh",
        severity: Severity::Warning,
        when: "the parts of one partition above 300 for 10 min",
        condition: |i| {
            let p = i.parts.filter(|p| *p > PARTS_HOT)?;
            Some(format!("parts {p:.0}"))
        },
        hold_s: 10 * 60,
        at_once: None,
        exists: always,
        read: |i, _| i.parts.is_some(),
        says: "merges fall behind the inserts: the parts of one partition pile up",
        fix: "`bigbrotr status collect -v` (engine line); `bigbrotr status history`",
    },
    Rule {
        name: "ChainSlow",
        severity: Severity::Warning,
        when: "the chain above 50% of the epoch for 10 min",
        condition: |i| {
            let l = i.chain.filter(|l| *l > CHAIN_HOT)?;
            Some(format!("chain {:.0}% of the epoch", l * 100.0))
        },
        hold_s: 10 * 60,
        at_once: None,
        exists: always,
        read: |i, _| i.chain.is_some(),
        says: "the chain uses more than half of each epoch: the engine or the disk slows the writer",
        fix: "`bigbrotr status collect -v` (chain line); with parts high, `bigbrotr status history`",
    },
];

/// The name of the rule that judges a role as down, and of the one that judges it as late.
pub(crate) const ROLE_DOWN: &str = "RoleDown";
pub(crate) const ROLE_LATE: &str = "RoleLate";

/// The rule `name`.
pub(crate) fn rule(name: &str) -> Option<&'static Rule> {
    RULES.iter().find(|r| r.name == name)
}

/// The link to the section of the rule `name` on the alerts page: the name in lower case with a hyphen before each
/// inner capital (`DiskLow` → `…/alerts#disk-low`).
pub(crate) fn anchor(name: &str) -> String {
    let mut s = here("alerts") + "#";
    for (i, c) in name.chars().enumerate() {
        if c.is_ascii_uppercase() && i > 0 {
            s.push('-');
        }
        s.push(c.to_ascii_lowercase());
    }
    s
}

/// The name of a role of `role_status`.
fn role_name(role: Role) -> &'static str {
    match role {
        Role::Census => "census",
        Role::Serve => "serve",
        Role::Maintain => MAINTAIN,
    }
}

/// The `role_status` rows as the rules of the roles read them at `now_ms`, with the sessions of the roles that live. A
/// role with no row counts from the start of collect, `started_ms`; with no start known it is left out.
fn role_rows(
    rows: &[RoleStatus],
    sessions: &Sessions,
    started_ms: Option<i64>,
    now_ms: i64,
) -> Vec<RoleRow> {
    let of = |role: Role| {
        let name = role_name(role);
        let row = rows.iter().find(|r| r.role == role);
        // Until v0.6 nothing starts serve (docs/spec/cli.md#status).
        if row.is_none() && role == Role::Serve {
            return None;
        }
        let at_ms = row.map(|r| unix_ms(r.at)).or(started_ms)?;
        let since_ms = row.map_or(at_ms, |r| unix_ms(r.since));
        Some(RoleRow {
            age_ms: last_sign(sessions, name, at_ms, now_ms),
            alive: sessions.contains_key(name),
            no_row: row.is_none(),
            starts: starts(sessions, name, row.map(|r| unix_ms(r.at)), now_ms),
            held_by: None,
            engine_down: false,
            stopped: row.is_some_and(|r| r.state == State::Stopped),
            since_ms,
            restarts: 0,
            restarts_known: now_ms - since_ms > RESTARTS_MS,
            role: name,
        })
    };
    [Role::Census, Role::Maintain, Role::Serve]
        .into_iter()
        .filter_map(of)
        .collect()
}

/// The age of the last sign of life of `role`: its tick `at_ms`, or the start of its session when that is newer, so a
/// role that has just started is not late for the time that it was off.
fn last_sign(sessions: &Sessions, role: &str, at_ms: i64, now_ms: i64) -> i64 {
    let session = sessions.get(role).copied().flatten().map(unix_ms);
    now_ms.saturating_sub(session.map_or(at_ms, |s| s.max(at_ms)))
}

/// `RoleRow::starts` of `role`, whose last tick is `at_ms`.
fn starts(sessions: &Sessions, role: &str, at_ms: Option<i64>, now_ms: i64) -> bool {
    let session = sessions.get(role).copied().flatten().map(unix_ms);
    let recent = |at: i64| now_ms.saturating_sub(at) <= STALE_MS;
    session.is_some_and(recent) && !at_ms.is_some_and(recent)
}

/// Every role as the rules and `status` judge it at `now_ms`: collect, where the file runs it (`collects`), from its
/// part of the `governor` row, the others from `role_status`. A collect with no part and no session never started.
pub(crate) fn roles(
    rows: &Rows,
    collects: bool,
    collect: Option<&Collect>,
    now_ms: i64,
) -> Vec<RoleRow> {
    // The number of an epoch is the ms of its seal.
    let held = rows
        .open_epoch
        .is_some_and(|e| now_ms.saturating_sub(e) > STALE_MS);
    let at_ms = collect.map_or(0, |c| c.started_ms.map_or(c.at_ms, |s| s.max(c.at_ms)));
    let age_ms = last_sign(&rows.sessions, COLLECT, at_ms, now_ms);
    // A collect that waits holds a session of its own, a new one at each look, and one that died in the wait has none
    // (docs/spec/collect.md#prune-pause). With an old one it hangs, and the prune is no excuse for it.
    let alive = rows.sessions.contains_key(COLLECT);
    let prunes = alive && age_ms <= LATE_MS && rows.sessions.contains_key(PRUNE_PAUSE);
    let fires = |a: &Alert| a.alert == ENGINE_DOWN && a.state == AlertState::Firing;
    let since_ms = collect.map_or(now_ms, |c| c.since_ms);
    let mut roles: Vec<RoleRow> = collects
        .then(|| RoleRow {
            role: COLLECT,
            age_ms,
            alive,
            no_row: collect.is_none(),
            // The session of a collect that waits for a prune is always young, and the wait is a sign of life.
            starts: !prunes && starts(&rows.sessions, COLLECT, collect.map(|c| c.at_ms), now_ms),
            held_by: if prunes {
                Some(PRUNE)
            } else {
                held.then_some(CHAIN)
            },
            engine_down: rows.alerts.iter().any(fires),
            stopped: collect.is_some_and(|c| c.stopped),
            since_ms,
            restarts: 0,
            restarts_known: now_ms - since_ms > RESTARTS_MS,
        })
        .into_iter()
        .collect();
    let maintain = rows.roles.iter().find(|r| r.role == Role::Maintain);
    let started_ms = match collect {
        Some(c) => Some(c.since_ms),
        None => maintain.map(|r| unix_ms(r.since)),
    };
    roles.extend(role_rows(&rows.roles, &rows.sessions, started_ms, now_ms));
    roles
}

/// `census restarted 4 times in 10 min`.
pub(crate) fn restarted(role: &str, times: usize) -> String {
    format!("{role} {RESTARTED} {times} times in 10 min")
}

/// The value of `RoleDown`: the roles that are down or restart again and again.
pub(crate) fn roles_down(roles: &[RoleRow]) -> Option<String> {
    let down = |r: &RoleRow| {
        if r.restarts > RESTARTS {
            return Some(restarted(r.role, r.restarts));
        }
        (r.life() == Life::Down).then(|| {
            if r.alive {
                r.late()
            } else if r.no_row {
                format!("{} {NO_ROW}", r.role)
            } else {
                format!("{} status row {} s old", r.role, r.age_ms / 1000)
            }
        })
    };
    joined(roles.iter().filter_map(down))
}

/// The value of `RoleLate`: the roles that live and do not tick.
pub(crate) fn roles_late(roles: &[RoleRow]) -> Option<String> {
    let late = roles.iter().filter(|r| r.life() == Life::Late);
    joined(late.map(RoleRow::late))
}

fn joined(values: impl Iterator<Item = String>) -> Option<String> {
    let values: Vec<String> = values.collect();
    (!values.is_empty()).then(|| values.join(", "))
}

/// What collect says of maintain at `now_ms`, from the `role_status` rows and the sessions: it evaluates `RoleDown` for
/// maintain alone (docs/spec/flow.md#alerts). `starts`: what its ticks before saw; the first of them is the start that
/// a maintain with no row counts from.
pub(crate) fn maintain_seen(
    rows: &[RoleStatus],
    sessions: &Sessions,
    starts: &mut Starts,
    now_ms: i64,
) -> MaintainSeen {
    let started_ms = starts.first(now_ms);
    let mut roles = role_rows(rows, sessions, Some(started_ms), now_ms);
    roles.retain(|r| r.role == MAINTAIN);
    let has_row = |r: &&mut RoleRow| !r.no_row;
    starts.count(roles.iter_mut().filter(has_row), now_ms);
    MaintainSeen {
        down: roles_down(&roles),
        // A count that can miss a start says nothing but that it is past the limit.
        restarts: roles
            .first()
            .filter(|r| r.restarts_known || r.restarts > RESTARTS)
            .map(|r| r.restarts),
    }
}

/// The commands of the fix of `RoleDown` or `RoleLate` with the value `value`, for the role that it names first. A role
/// whose process lives and hangs needs a restart, and `up -d` starts only one that does not run.
pub(crate) fn role_fix(name: &str, value: &str) -> Vec<String> {
    let first = value.split(", ").next().unwrap_or_default();
    let role = first.split(' ').next().unwrap_or_default();
    if name == ROLE_DOWN && first.contains(LATE) {
        return vec![
            format!("docker compose restart {role}"),
            format!("docker compose logs {role}"),
        ];
    }
    if name == ROLE_DOWN && first.ends_with(NO_ROW) {
        return vec![
            format!("docker compose up -d {role}"),
            format!("docker compose logs {role}"),
        ];
    }
    let commands = rule(name).map(Rule::commands).unwrap_or_default();
    commands
        .into_iter()
        .map(|c| c.replace("<role>", role))
        .collect()
}

/// The commands of the fix of `rule` for its firing row: those of a role name the role that its value names first, and
/// a `BackupLate` of a proof has its own one, since a new backup does not prove one.
pub(crate) fn fix(rule: &Rule, row: &Alert) -> Vec<String> {
    match &row.value {
        Some(value) if [ROLE_DOWN, ROLE_LATE].contains(&rule.name) => role_fix(rule.name, value),
        Some(_) if rule.name == "BackupLate" && says(row, "proof") => {
            vec!["bigbrotr status backup".to_owned()]
        }
        _ => rule.commands(),
    }
}

/// The hosts refused more than once on the UTC day of `now_ms`, and the hosts with a status row of that day: the day
/// counters of `relay_status`, summed per host (docs/spec/collect.md#limits, the refusal measure). A row of another
/// day counts nothing: its counters start again at 0 on its next count.
fn refused_hosts(relays: &[Listed], now_ms: i64) -> (u32, u32) {
    let today = i32::try_from(now_ms.div_euclid(DAY_MS)).unwrap_or(i32::MAX);
    let mut hosts: BTreeMap<String, i64> = BTreeMap::new();
    for l in relays.iter().filter(|l| l.row.day == Some(today)) {
        // A stored URL that the URL rules refuse names no host here.
        let Ok(url) = canonical(&l.url) else { continue };
        let refusals: i64 = l
            .row
            .refusals_day
            .as_ref()
            .and_then(serde_json::Value::as_object)
            .map_or(0, |m| {
                m.values().filter_map(serde_json::Value::as_i64).sum()
            });
        *hosts.entry(url.host().to_owned()).or_default() += refusals;
    }
    let count = |n: usize| u32::try_from(n).unwrap_or(u32::MAX);
    (
        count(hosts.values().filter(|n| **n > 1).count()),
        count(hosts.len()),
    )
}

/// The inputs of the rules at `now_ms`: the rows that `status` reads, through the same `status::build`, so a rule
/// and `status` read one value the same way, the `relay_status` rows, and what maintain reads `beside` them. No
/// write. Before the first `governor` row its rules have no value, and `RoleDown` judges the roles. `Err` is the
/// answer of `status` on the same rows (a part that no collect writes): no inputs, which a caller takes as a failure,
/// never as "no rule holds".
pub(crate) fn inputs(
    rows: &Rows,
    relays: &[Listed],
    derived: &Derived,
    beside: &Beside,
    now_ms: i64,
) -> Result<Inputs, Unread> {
    let view = match status::build(rows, derived, now_ms) {
        Ok(view) => Some(view),
        Err(Unread::NoRow) => None,
        Err(e) => return Err(e),
    };
    let part = view.as_ref().and_then(|v| v.collect.as_ref());
    // A stale part or row holds no rule but `RoleDown`, which judges it.
    let is_fresh = |at_ms: i64| now_ms.saturating_sub(at_ms) <= STALE_MS;
    let collect = part.filter(|c| is_fresh(c.at_ms));
    let g = view
        .as_ref()
        .map(|v| &v.governor)
        .filter(|g| is_fresh(g.at_ms));
    let guards = g.map(|g| g.guards());
    let mut roles = roles(rows, derived.collects, part, now_ms);
    // maintain cannot count its own starts, and collect does: without them its verdict is `ok` while `status` says
    // `fail`, and its heartbeat goes on. What collect says of the age of its row is old once maintain ticks.
    if let Some(n) = collect.and_then(|c| c.maintain.restarts)
        && let Some(m) = roles.iter_mut().find(|r| r.role == MAINTAIN)
    {
        (m.restarts, m.restarts_known) = (n, true);
    }
    // The rows hold the shares of now only while the part says so: a collect that is down leaves its last ones, also
    // for a relay that is blocked and unblocked meanwhile, and the first tick of a new one writes the rows before its
    // part. A share that is not a number is not known.
    let sample = collect.and_then(|c| c.no_other);
    let held: BTreeMap<i32, f64> = relays
        .iter()
        .filter_map(|l| Some((l.row.tick.relay, f64::from(l.row.tick.seen_on_no_other?))))
        .filter(|(_, share)| share.is_finite())
        .collect();
    let share = |relay: &i32| match sample? {
        s if s.enough => held.get(relay).copied(),
        // Too few new bodies in 24 h for a share: no relay floods.
        s if now_ms.saturating_sub(s.since_ms) >= DAY_MS => Some(0.0),
        _ => None,
    };
    // A relay with no actor because of the 403 rule gets no share for as long as the rule holds its host, up to weeks:
    // collect asks it no more (docs/spec/collect.md#backoff, rule 7).
    let barred: BTreeSet<i32> = relays
        .iter()
        .filter(|l| l.row.refused_daily)
        .map(|l| l.row.tick.relay)
        .collect();
    let enough = sample.is_some_and(|s| s.enough);
    let shares = beside
        .collected
        .iter()
        .map(|r| (*r, share(r)))
        .filter(|(r, share)| !(enough && share.is_none() && barred.contains(r)))
        .collect();
    let collect_doc = view.as_ref().and_then(|v| v.doc.roles.collect.as_ref());
    let paused = collect_doc.and_then(|c| match c.state {
        // A prune has it wait, and its row says nothing of the guard until it goes on.
        RoleState::Paused if c.held_by.as_deref() == Some(PRUNE) => None,
        RoleState::Paused => Some(true),
        RoleState::Running => Some(false),
        // Also a clean stop at the guard, as that of a restart: live has not gone on.
        _ => None,
    });
    let open = rows
        .governor
        .as_ref()
        .is_some_and(|g| g.live != Live::Closed);
    let live = collect.filter(|_| open).map(|c| {
        let r = &c.relays;
        let others = [
            r.beyond_live_budget,
            r.connecting,
            r.backoff,
            r.paused,
            r.refusing,
        ];
        let live = u64::from(r.live);
        (live, others.iter().fold(live, |sum, n| sum + u64::from(*n)))
    });
    Ok(Inputs {
        collects: derived.collects,
        fresh: g.is_some(),
        engine_silent_ms: beside.engine_silent_ms,
        live,
        paused,
        live_lag_p95_s: collect.map(|c| c.lag.live_p95_s),
        credit: collect.and(g).map(|g| g.credit),
        rejected_total: rows
            .governor
            .as_ref()
            .filter(|_| g.is_some())
            .and_then(|r| u64::try_from(r.rejected).ok()),
        rejected_inserts: None,
        repeated_bodies: collect.map(|c| c.ingest.repeated_bodies_share),
        disk_free: g.map(|g| g.disk_free),
        disk_alert: guards.map(|g| g.alert),
        collection_guard: guards.map(|g| (g.collection, g.collection + g.resume)),
        history_guard: guards.map(|g| g.history),
        growth_per_day: beside.growth_per_day,
        clock_offset_s: rows
            .roles
            .iter()
            .find(|r| r.role == Role::Census)
            .map(|row| {
                let role = roles.iter().find(|r| r.role == role_name(Role::Census));
                status::census(row, role, now_ms)
            })
            .filter(|c| c.state == RoleState::Running)
            .and_then(|c| c.clock_offset_s),
        shares,
        refused_hosts: refused_hosts(relays, now_ms),
        roles,
        parts: g.and_then(|g| g.parts),
        chain: g.and_then(|g| g.chain),
        commit_limit_ms: g.and_then(|g| g.commit_limit_ms),
        backup: beside.backup.clone(),
        listed_down: beside.listed.clone(),
        map_broken: beside.map_broken.clone(),
        record_parts_broken: beside.record_parts_broken,
        scrub_failed: beside.scrub_failed,
        index_stop: rows
            .roles
            .iter()
            .find(|r| r.role == Role::Maintain)
            .and_then(|r| status::field::<TextIndex>(r, TEXT_INDEX)?.stop),
    })
}

#[cfg(test)]
mod tests;
