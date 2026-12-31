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
use std::sync::LazyLock;

use bigbrotr_core::doc::{
    DISCOVERY, FailedTable, RoleState, TextIndex, TextIndexStop, failed_first,
};
use bigbrotr_core::num::whole;
use bigbrotr_core::sign::may_sign;
use bigbrotr_core::url::canonical;
use bigbrotr_query::search::TEXT_INDEX;
use bigbrotr_store::disk::Guards;
use bigbrotr_store::lookup::{LISTED_DOWN_HOLD_S, SEEN_ON_NO_OTHER_HIGH, SEEN_ON_NO_OTHER_OF};
use bigbrotr_store::pg::rows::alert_state::Alert;
use bigbrotr_store::pg::rows::governor::Live;
use bigbrotr_store::pg::rows::relay_status::Listed;
use bigbrotr_store::pg::rows::role_status::{PRUNE_PAUSE, Role};

use crate::config::FromKeys;
use crate::date::unix_ms;
use crate::render::form::{age, few, mb, size};
use crate::site::here;
use crate::status::stages::{CHAIN_HOT, LIVE_LAG_S, Late, PARTS_HOT};
use crate::status::{self, FAILED, GovernorRow, PRUNE, Rows, STALE_MS, Unread};

pub(crate) use bigbrotr_query::status::Severity;
use bigbrotr_query::status::relay_of;
use bigbrotr_query::status::roles::{
    CAUSES, CLICKHOUSE_BUSY, CLICKHOUSE_RESTARTS, COLLECTION_PAUSED, ENGINE_DOWN, Life, MAINTAIN,
    POSTGRES_RESTARTS, role_name,
};
pub(crate) use bigbrotr_query::status::roles::{
    COLLECT, LATE_MS, ROLE_DOWN, ROLE_LATE, RoleRow, held, roles, roles_down, roles_late,
};
pub(crate) use eval::{Change, Evaluation, Previous, evaluate};
pub(crate) use reference::{AlertRule, AlertRulesDoc};

/// A day in ms: the day counters of `relay_status` and the time left to the history guard count in it.
const DAY_MS: i64 = 86_400_000;
/// `EngineDown`: ClickHouse has not answered for this long (start value); a normal restart ends before it.
const ENGINE_MS: i64 = 60_000;
/// `ClickHouseBusy`: a role waits this long for ClickHouse to take a statement (start value), before its late tick is an
/// alert of its own.
const BUSY_MS: i64 = 60_000;
/// `PruneStands`: longer than one statement of a prune takes on a disk that keeps up (start value).
const PRUNE_STANDS_MS: i64 = 3_600_000;
/// The rule of the inserts that the engine refused, and how long after the last one it ends (start value): the refusals
/// of one fault come in bursts, a tick with none between them.
const INSERT_REJECTED: &str = "InsertRejected";
const REFUSED_MS: i64 = 600_000;
/// The rule that is `warn` where collect asks one relay: one relay that is down is no fault of the installation.
const NOTHING_LIVE: &str = "NothingLive";
/// `LiveStopped`: a live copy waits for longer than this, seconds (start value). It holds for 5 min too: after an engine
/// that was down as long, the copies that waited are stored in some minutes.
const LIVE_STOPPED_S: f64 = 1_800.0;
/// A collect that asks no relay for this long after its start has none to ask.
const STARTS_MS: i64 = 10 * 60_000;
/// The first words of a `DiskLow` value that the growth fired, for the same reason.
const GROWTH: &str = "history guard in";
/// `BackupLate`: the last good backup is older than this (start value).
pub(crate) const BACKUP_LATE_MS: i64 = 26 * 3_600_000;
/// `BackupLate`: a run that gave no sign for longer than this stands, or its process is dead (start value). Above the
/// 10 min that a run waits for a late live, and the minute between two signs.
pub(crate) const BACKUP_STANDS_MS: i64 = 30 * 60_000;
/// `DiskSyncLate`: a sync of a disk that is only busy took 37 s at most (start value).
const SYNC_LATE_MS: i64 = 5 * 60_000;
/// `DerivedLag`: longer than any rebuild or day job takes on a machine that keeps up (start value).
const DERIVED_MS: i64 = DAY_MS;
/// `DerivedLag`: maintain was killed so many times in a row in one job (start value). Each new run goes on from the last
/// table that ended, so one kill, as at a restart of the host, holds nothing back.
const KILLS: i64 = 2;
/// `StatisticFailed`, `DiscoveryFailed`: a try that fails is made again in an hour at most, so by now two of them have
/// most often failed, and what another statement took at that moment is no more the cause (start value).
const FAILED_MS: i64 = 2 * 3_600_000;
/// `DiskLow`: the 7-day growth reaches the history guard in fewer days than this (start value).
pub(crate) const DISK_DAYS: u64 = 14;

/// One rule. `says` and `fix` are the cells of its row in docs/spec/flow.md#alerts, with the commands as code spans.
#[derive(Debug)]
pub(crate) struct Rule {
    pub(crate) name: &'static str,
    pub(crate) severity: Severity,
    /// A person must act on it, so its start and its end are messages: it is `critical`, or it lasts until somebody does
    /// something. The others end by themselves, and are messages with `[alerts] notify = "all"` alone.
    pub(crate) sends: bool,
    /// The parts of `status` whose own numbers do not say what the alert says, so their answer begins with `says`.
    pub(crate) tells: &'static [Part],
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
    /// The rules before it whose fault gives this one too: while one of them fires, this one does not start.
    pub(crate) because: &'static [&'static str],
    /// Whether this tick read the input of the condition, for a rule with this row; without it the rule stays as it is:
    /// a value that was not read starts no alert and ends none.
    pub(crate) read: fn(&Inputs, &Alert) -> bool,
    pub(crate) says: &'static str,
    pub(crate) fix: &'static str,
}

/// A part of `status` that reads the alerts.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Part {
    Collect,
    Relays,
    Disk,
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

/// One listed relay with no answer since a failed round.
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
    /// A `backup run` that began before the last good backup was `BACKUP_LATE_MS` old goes on and moves.
    pub(crate) moves: bool,
    /// The partitions whose backup chain a failed verify marked bad; `None` while not read.
    pub(crate) chain_bad: Option<u64>,
    /// The partitions of the record that a verify found damaged on the data disk of this host.
    pub(crate) record_bad: u64,
    /// How many partitions of the newest backup have no proof of the last 33 days (`verify::late`); `None` with none.
    pub(crate) late_proof: Option<String>,
}

/// How far the derived tables are behind the record, ms.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(crate) struct Behind {
    /// Since the end of the oldest closed insert day that a table of the statistics lacks; 0 with none.
    pub(crate) statistics_ms: i64,
    /// The tables and read indexes that are not whole, each for how long, the oldest first.
    pub(crate) incomplete: Vec<(String, i64)>,
    /// The job of the statistics that began most often since a run of it ended, and how often; `None`: none runs, and
    /// none was cut.
    pub(crate) cut: Option<(&'static str, i64)>,
}

/// A ClickHouse that refuses statements of a role, because it runs as many as it takes.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(crate) struct Busy {
    /// The roles that wait, each for how long, ms, the longest first.
    pub(crate) waits: Vec<(String, i64)>,
    /// The most statements that it runs at one time, and those that run now, by user; `None` when it did not say so.
    pub(crate) runs: Option<(u64, Vec<(String, u64)>)>,
}

impl Busy {
    /// `collect waits 6 min, census waits 2 min: clickhouse runs 40 of 40 statements (default 35, census 5)`, once the
    /// longest wait is over `BUSY_MS`.
    fn value(&self) -> Option<String> {
        self.waits.first().filter(|(_, ms)| *ms > BUSY_MS)?;
        let for_ms = |ms: i64| age(u64::try_from(ms).unwrap_or(0));
        let waits: Vec<String> = self
            .waits
            .iter()
            .map(|(role, ms)| format!("{role} waits {}", for_ms(*ms)))
            .collect();
        let runs = self.runs.as_ref().map(|(most, users)| {
            let now: u64 = users.iter().map(|(_, n)| n).sum();
            let named = users.iter().map(|(user, n)| format!("{user} {n}"));
            let named = few(named, USERS_NAMED);
            format!(": clickhouse runs {now} of {most} statements ({named})")
        });
        Some(waits.join(", ") + &runs.unwrap_or_default())
    }
}

/// The values that the conditions read, from the status rows: `None` where the rows hold no value, and no condition
/// holds on a missing value. A rule fed by a status row holds only on a row that is not stale (at most 3 ticks old):
/// the values of a role that stopped writing are old, and `RoleDown` judges that role.
#[derive(Clone, Debug, Default, PartialEq)]
pub(crate) struct Inputs {
    /// The rows were read. With `false` the free space alone is known.
    pub(crate) rows: bool,
    /// The file runs a collect. With `false` the rules on its values do not exist (docs/spec/config.md#questions).
    pub(crate) collects: bool,
    /// The `governor` row is not stale.
    pub(crate) fresh: bool,
    /// The time since the first of the last ticks of maintain that ClickHouse did not answer, ms; 0 when it answers.
    pub(crate) engine_silent_ms: i64,
    /// The relays with a live subscription, and all that collect asks; `None` without a fresh part of collect, while
    /// the collection guard holds the subscriptions closed, and while collect asks none yet, in the first `STARTS_MS` of
    /// its run.
    pub(crate) live: Option<(u64, u64)>,
    /// The role state of collect is `paused` by the collection guard, which holds its live subscriptions closed. `None`
    /// for a collect that does not tick: one that is late, that a prune has wait, or that is stopped.
    pub(crate) paused: Option<bool>,
    /// `lag.live_p95_s` of the document.
    pub(crate) live_lag_p95_s: Option<f64>,
    /// Why live is late, by `roles.collect.bottleneck` of the document; `None` when no stage of live is at its limit.
    pub(crate) late: Option<Late>,
    /// The history credit of collect, bytes; `None` without a fresh part of collect: the tick of a job writes credit 0
    /// into a fresh row (docs/spec/flow.md#governor).
    pub(crate) credit: Option<u64>,
    /// When each engine last started, as maintain read it at this tick; `None` while it was not read.
    pub(crate) postgres_started_ms: Option<i64>,
    pub(crate) clickhouse_started_ms: Option<i64>,
    /// The starts of each engine in the last 10 min that the evaluation saw (`Previous::count`); `None` as above, and for
    /// a count that fires nothing while the process is younger than that.
    pub(crate) postgres_restarts: Option<usize>,
    pub(crate) clickhouse_restarts: Option<usize>,
    /// The roles that ClickHouse refuses statements of; none waits in the default.
    pub(crate) busy: Busy,
    /// How long the prune that has collect wait has moved nothing, ms; `None` with none.
    pub(crate) prune_still_ms: Option<i64>,
    /// The column `rejected` of the `governor` row: `RejectedInserts` of the engine since its start.
    pub(crate) rejected_total: Option<u64>,
    /// The inserts that the engine rejected with less than `REFUSED_MS` between them, from the evaluations before
    /// (`Previous::count`), with the restart rule of docs/spec/flow.md#governor: a value of the counter below the last
    /// one is the new value. `None` with none and from `inputs`.
    pub(crate) refused: Option<u64>,
    /// The lowest free space of the policy, bytes.
    pub(crate) disk_free: Option<u64>,
    /// The free-space thresholds of docs/spec/flow.md#disk, from the `disk_free_min` of the governor: those that
    /// `status disk` shows.
    pub(crate) guards: Option<Guards>,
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
    /// The age of the oldest epoch of live that no sync of the disk has covered, ms, and the bytes of all of them; `None`
    /// while collect is down: its epochs wait for its next start, not for the disk.
    pub(crate) unsynced: Option<(i64, u64)>,
    /// `None`: no backup target, so the backup rules do not exist.
    pub(crate) backup: Option<Backup>,
    /// With an explicit `[collect] relays` list, its relays with no answer since a failed round; empty without a list.
    pub(crate) listed_down: Vec<RelayDown>,
    /// The addresses that the relay map gives themselves although they are aliases, by id: a cycle, or a chain that is
    /// too long.
    pub(crate) map_broken: Vec<u32>,
    /// The host of each relay by its id, for the relays that a value can name.
    pub(crate) hosts: BTreeMap<u32, String>,
    /// The broken or unexpected parts of record tables in `system.detached_parts`; `None` while not read.
    pub(crate) record_parts_broken: Option<u64>,
    /// The events of maintain's last weekly scrub sample whose id or signature does not verify; `None` before one.
    pub(crate) scrub_failed: Option<u64>,
    /// `None` while not read.
    pub(crate) behind: Option<Behind>,
    /// How long the statistics tables that failed have stood so, by the rows of this tick, ms; `None` without a row of
    /// maintain that says it.
    pub(crate) failed: Option<Vec<(FailedTable, i64)>>,
    /// Why maintain stopped the text index; `None` while it runs, or with the key off.
    pub(crate) index_stop: Option<TextIndexStop>,
}

impl Inputs {
    /// The free space alone, for a tick that has not read the rows.
    pub(crate) fn of_disk(collects: bool, free: u64, guards: Guards) -> Inputs {
        Inputs {
            collects,
            disk_free: Some(free),
            guards: Some(guards),
            ..Inputs::default()
        }
    }

    /// The relay `id` as the value of a rule names it: its host and never the rest of its URL, which can hold a secret,
    /// with the id beside it, which tells two relays of one host apart (docs/spec/security.md#outbound).
    fn relay(&self, id: u32) -> String {
        match self.hosts.get(&id) {
            Some(host) => format!("{host} (relay {id})"),
            None => format!("relay {id}"),
        }
    }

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
    pub(crate) postgres_started_ms: Option<i64>,
    pub(crate) clickhouse_started_ms: Option<i64>,
    pub(crate) busy: Busy,
    /// `None`: no backup target.
    pub(crate) backup: Option<Backup>,
    /// With an explicit `[collect] relays` list: its relays with no answer since a failed round.
    pub(crate) listed: Vec<RelayDown>,
    /// The relays that collect asks: `active`, and of the list when there is one. The row of another relay can hold its
    /// last share until the next tick of collect.
    pub(crate) collected: BTreeSet<i32>,
    pub(crate) map_broken: Vec<u32>,
    /// `Inputs::hosts`.
    pub(crate) hosts: BTreeMap<u32, String>,
    pub(crate) record_parts_broken: Option<u64>,
    /// `Inputs::unsynced`.
    pub(crate) unsynced: (i64, u64),
    pub(crate) scrub_failed: Option<u64>,
    pub(crate) behind: Option<Behind>,
    pub(crate) growth_per_day: Option<u64>,
}

/// What of `is` failed for `FAILED_MS` or longer, how long, and why.
fn failed_for(i: &Inputs, is: impl Fn(&str) -> bool) -> Option<String> {
    let of = i.failed.iter().flatten();
    let late = of.filter(|(failed, ms)| *ms >= FAILED_MS && is(&failed.table));
    let (late, times): (Vec<FailedTable>, Vec<i64>) = late.cloned().unzip();
    let (named, first) = failed_first(&late)?;
    let (_, ms) = late
        .iter()
        .zip(times)
        .find(|(failed, _)| *failed == first)?;
    let for_ms = age(u64::try_from(ms).unwrap_or(0));
    Some(format!("{named} failed for {for_ms}: {}", first.reason))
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

/// `value` with each relay by its id alone, `relay 45 down` for `relay.example.com (relay 45) down`: a line of the log and
/// a report for a stranger name no host of a relay (docs/spec/security.md#logs).
pub(crate) fn by_id(value: &str) -> String {
    const NAMED: &str = " (relay ";
    let mut out = String::with_capacity(value.len());
    let mut rest = value;
    while let Some((before, after)) = rest.split_once(NAMED) {
        let Some((id, after)) = after.split_once(')') else {
            break;
        };
        // no host holds a space
        let host = before.rfind(' ').map_or(0, |at| at + 1);
        out += &before[..host];
        out += "relay ";
        out += id;
        rest = after;
    }
    out + rest
}

/// For a rule on the values of collect. Its operator stopped a collect that ended cleanly and did not start again in the
/// time in which one that hangs is down: no value of it comes.
fn while_collect_runs(i: &Inputs) -> bool {
    let is_stopped = |r: &RoleRow| r.role == COLLECT && r.stopped && r.age_ms > LATE_MS;
    i.collects && !i.roles.iter().any(is_stopped)
}

fn with_collect(i: &Inputs) -> bool {
    i.collects
}

fn with_target(i: &Inputs) -> bool {
    i.backup.is_some()
}

/// The value of an engine that started again more than once in 10 min (start value). One restart is that of an upgrade or
/// of a new limit. The value names the key, because `status` shows of a fix only its commands.
fn restarted(service: &str, restarts: Option<usize>) -> Option<String> {
    let n = restarts.filter(|n| *n > 1)?;
    Some(format!(
        "{service} started again {n} times in 10 min, most often for lack of memory: raise {service} in \
         [resources.memory_parts]"
    ))
}

/// How many relays a value names: a list can hold every relay, and an import can break any number of aliases.
pub(crate) const RELAYS_NAMED: usize = 3;
/// How many users `ClickHouseBusy` names.
const USERS_NAMED: usize = 5;
/// How many tables `DerivedLag` names: after a restore each of them waits.
const TABLES_NAMED: usize = 3;

/// The rules, those of a full disk, of an engine and of no live relay first: they are the cause of others. The
/// conditions are start values.
pub(crate) const RULES: &[Rule] = &[
    Rule {
        name: COLLECTION_PAUSED,
        severity: Severity::Critical,
        sends: true,
        tells: &[],
        when: "the free space is below the collection guard of the disk, or collect has closed its live subscriptions at it",
        condition: |i| {
            let (free, guards) = (i.disk_free?, i.guards?);
            let full = free < guards.collection || i.paused == Some(true);
            full.then(|| status::paused_value(free, guards))
        },
        hold_s: 0,
        at_once: None,
        exists: with_collect,
        because: &[],
        // Room alone does not end it: live has to go on.
        read: |i, _| i.paused.is_some() && i.disk_free.is_some(),
        says: "live collection is stopped: what relays send now is not read, and its first-seen times cannot be had \
               later",
        fix: "`bigbrotr status disk`",
    },
    Rule {
        name: ENGINE_DOWN,
        severity: Severity::Critical,
        sends: true,
        tells: &[Part::Collect],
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
        because: &[COLLECTION_PAUSED],
        read: in_rows,
        says: "ClickHouse does not answer: nothing is archived until it does",
        fix: "`docker compose up -d --no-recreate clickhouse`; `docker compose ps -a clickhouse`; \
              `docker compose logs clickhouse --tail 50`",
    },
    Rule {
        name: POSTGRES_RESTARTS,
        severity: Severity::Critical,
        sends: true,
        tells: &[Part::Collect],
        when: "PostgreSQL started again more than once in 10 min",
        condition: |i| restarted("postgres", i.postgres_restarts),
        hold_s: 0,
        at_once: None,
        exists: always,
        because: &[COLLECTION_PAUSED],
        read: |i, _| i.postgres_restarts.is_some(),
        says: "PostgreSQL ended the connections of every role and started again, more than once; the usual cause is its \
               part of the memory",
        fix: "`docker compose logs postgres --tail 50` (signal 9: the kernel ended a process for its memory); a larger postgres in [resources.memory_parts] of \
              bigbrotr.toml, then `bigbrotr config env && docker compose up -d`",
    },
    Rule {
        name: CLICKHOUSE_RESTARTS,
        severity: Severity::Critical,
        sends: true,
        tells: &[Part::Collect],
        when: "ClickHouse started again more than once in 10 min",
        condition: |i| restarted("clickhouse", i.clickhouse_restarts),
        hold_s: 0,
        at_once: None,
        exists: always,
        because: &[COLLECTION_PAUSED],
        read: |i, _| i.clickhouse_restarts.is_some(),
        says: "ClickHouse ended the connections of every role and started again, more than once; the usual cause is its \
               part of the memory",
        fix: "`docker compose logs clickhouse --tail 50`; a larger clickhouse in [resources.memory_parts] of \
              bigbrotr.toml, then `bigbrotr config env && docker compose up -d`",
    },
    Rule {
        name: CLICKHOUSE_BUSY,
        severity: Severity::Critical,
        sends: true,
        tells: &[Part::Collect],
        when: "ClickHouse has refused a statement of a role for 60 s, because it runs as many as it takes",
        condition: |i| i.busy.value(),
        hold_s: 0,
        at_once: None,
        exists: always,
        because: &[COLLECTION_PAUSED, ENGINE_DOWN],
        read: in_rows,
        says: "ClickHouse runs as many statements as it takes, and those of a role wait: nothing is lost, and nothing new \
               is stored until it takes them",
        fix: "stop the program whose user the value names; `docker compose restart --no-deps clickhouse` ends every \
              statement, and no stored row is lost",
    },
    Rule {
        name: "PruneStands",
        severity: Severity::Critical,
        sends: true,
        tells: &[Part::Collect],
        when: "a prune that has collect wait has done no step, no partition and no statement that writes for 1 h",
        condition: |i| {
            let still = i.prune_still_ms.filter(|ms| *ms > PRUNE_STANDS_MS)?;
            let still = age(u64::try_from(still).unwrap_or(0));
            Some(format!(
                "the prune has moved nothing for {still}, and collect waits for it"
            ))
        },
        hold_s: 0,
        at_once: None,
        exists: always,
        because: &CAUSES,
        read: in_rows,
        says: "a prune stands still, and collect waits for it: what the relays send now is not read",
        fix: "`bigbrotr doctor` names the prune and its step; stop it where it runs, then `docker compose restart \
              maintain`, which goes on from that step",
    },
    Rule {
        name: NOTHING_LIVE,
        severity: Severity::Critical,
        sends: true,
        tells: &[],
        when: "collect asks relays and none has a live subscription for 10 min",
        condition: |i| {
            let (_, asked) = i.live.filter(|(live, asked)| *live == 0 && *asked > 0)?;
            Some(format!("0 of {asked} relays live"))
        },
        hold_s: 10 * 60,
        at_once: None,
        exists: while_collect_runs,
        because: &[COLLECTION_PAUSED],
        read: |i, _| i.live.is_some(),
        says: "no relay has a live subscription: what the relays send now is not read",
        fix: "`bigbrotr status relays` gives the reason of each relay; if connections fail, check the network and the DNS of this host first",
    },
    Rule {
        name: "LiveLagHigh",
        severity: Severity::Warn,
        sends: false,
        tells: &[],
        when: "live lag above 5 s for 5 min",
        condition: |i| {
            let lag = i.live_lag_p95_s.filter(|s| *s > LIVE_LAG_S)?;
            let why = i
                .late
                .map_or(String::new(), |late| format!(": {}", late.as_str()));
            Some(format!("live lag {lag:.2} s{why}"))
        },
        hold_s: 5 * 60,
        at_once: None,
        exists: while_collect_runs,
        because: &CAUSES,
        read: |i, _| i.live_lag_p95_s.is_some(),
        says: "what the relays send now is stored late; the value says what holds it when a stage is at its limit: the \
               database, as on a slow disk while a heavy job runs, the processor or the memory",
        fix: "`bigbrotr status collect` says what to do; with parts high, `bigbrotr status history`",
    },
    Rule {
        name: "HistoryCreditZero",
        severity: Severity::Warn,
        sends: false,
        tells: &[],
        when: "the history credit is 0 for 30 min",
        condition: |i| (i.credit? == 0).then(|| "history speed 0 %".to_owned()),
        hold_s: 30 * 60,
        at_once: None,
        exists: while_collect_runs,
        because: &CAUSES,
        read: |i, _| i.credit.is_some(),
        says: "history has had no credit for half an hour: the engine is saturated (parts, merges or disk) or cannot be \
               read, or the day's share of the monthly transfer limit is spent",
        fix: "`bigbrotr status history`",
    },
    Rule {
        name: INSERT_REJECTED,
        severity: Severity::Critical,
        sends: true,
        tells: &[Part::Collect, Part::Disk],
        when: "any rejected insert; it ends 10 min after the last one",
        condition: |i| {
            let n = i.refused?;
            let inserts = if n == 1 { "insert" } else { "inserts" };
            Some(format!("{n} {inserts} refused"))
        },
        hold_s: 0,
        at_once: None,
        exists: always,
        because: &[COLLECTION_PAUSED],
        read: |i, _| i.rejected_total.is_some(),
        says: "ClickHouse refused to store what came, its last defence: it is sent again until it is stored",
        fix: "`bigbrotr status disk`; free space with `bigbrotr prune --before <YYYY-MM>` or more disk",
    },
    Rule {
        name: "LiveStopped",
        severity: Severity::Critical,
        sends: true,
        tells: &[],
        when: "live lag above 30 min for 5 min",
        condition: |i| {
            let lag = i.live_lag_p95_s.filter(|s| *s > LIVE_STOPPED_S)?;
            Some(format!("live {} behind", age(whole(lag * 1_000.0))))
        },
        hold_s: 5 * 60,
        at_once: None,
        exists: while_collect_runs,
        because: &[
            COLLECTION_PAUSED,
            ENGINE_DOWN,
            POSTGRES_RESTARTS,
            CLICKHOUSE_RESTARTS,
            CLICKHOUSE_BUSY,
            INSERT_REJECTED,
        ],
        read: |i, _| i.live_lag_p95_s.is_some(),
        says: "live stands still: what the relays send now is not stored",
        fix: "`docker compose logs collect --tail 50` has the error of the write that is sent again; `bigbrotr status \
              collect` names the stage that holds it",
    },
    // The hold is for the first hour after a pause of the host: the days of the pause close at once and are counted then.
    Rule {
        name: "DerivedLag",
        severity: Severity::Warn,
        sends: true,
        tells: &[],
        when: "at once when maintain was killed 2 times in a row in the same job of the statistics; else a closed insert \
               day that the statistics lack ended more than 24 h ago, or a table of them or a read index is not whole for \
               more than 24 h, for 60 min",
        condition: |i| {
            let behind = i.behind.as_ref()?;
            let is_late = |ms: i64| ms > DERIVED_MS;
            let for_ms = |ms: i64| age(u64::try_from(ms).unwrap_or(0));
            let mut facts = Vec::new();
            if is_late(behind.statistics_ms) {
                facts.push(format!(
                    "statistics {} behind",
                    for_ms(behind.statistics_ms)
                ));
            }
            let late = behind.incomplete.iter().filter(|(_, ms)| is_late(*ms));
            let late: Vec<(&str, i64)> = late.map(|(table, ms)| (table.as_str(), *ms)).collect();
            if let Some((_, oldest)) = late.first() {
                let named = few(late.iter().map(|(table, _)| *table), TABLES_NAMED);
                facts.push(format!("{named} not whole for {}", for_ms(*oldest)));
            }
            (!facts.is_empty()).then(|| facts.join(", "))
        },
        hold_s: 60 * 60,
        at_once: Some(|i| {
            let (job, starts) = i.behind.as_ref()?.cut?;
            let kills = starts - 1;
            (kills >= KILLS).then(|| {
                format!(
                    "maintain was killed {kills} times in a row in {job}, most often for lack of memory: raise maintain \
                     in [resources.memory_parts]"
                )
            })
        }),
        exists: always,
        because: &CAUSES,
        read: |i, _| i.behind.is_some(),
        says: "searches by id or tag, or statistics, are incomplete",
        fix: "`bigbrotr doctor` names what is not whole; `docker compose logs maintain --tail 50` has the error of a job \
              that fails each time; for a killed maintain, a larger maintain in [resources.memory_parts] of bigbrotr.toml, \
              then `bigbrotr config env && docker compose up -d`",
    },
    Rule {
        name: "DiskLow",
        severity: Severity::Warn,
        sends: true,
        tells: &[Part::Disk],
        when: "the growth of the last 7 days reaches the history guard in less than 14 days, or the free space \
              below 2 × `disk_free_min` for 10 min",
        condition: |i| {
            let (free, alert) = (i.disk_free?, i.guards?.alert);
            (free < alert).then(|| format!("free {} below {}", size(free), size(alert)))
        },
        hold_s: 10 * 60,
        at_once: Some(|i| {
            let (free, growth) = (i.disk_free?, i.growth_per_day.filter(|g| *g > 0)?);
            let left = free.saturating_sub(i.guards?.history);
            (left < DISK_DAYS.saturating_mul(growth))
                .then(|| format!("{GROWTH} {} days at {}/day", left / growth, size(growth)))
        }),
        exists: always,
        because: &[COLLECTION_PAUSED],
        read: |i, w| i.disk_free.is_some() && (i.growth_per_day.is_some() || !says(w, GROWTH)),
        says: "history stops at the history guard, then live at the collection guard",
        fix: "`bigbrotr status disk`",
    },
    Rule {
        name: "ClockOffset",
        severity: Severity::Warn,
        sends: true,
        tells: &[Part::Collect],
        when: "the absolute offset of the host clock above 60 s",
        condition: |i| {
            let s = i.clock_offset_s.filter(|s| !may_sign(Some(*s)))?;
            Some(format!("clock offset {s} s"))
        },
        hold_s: 0,
        at_once: None,
        exists: always,
        because: &[],
        read: |i, _| i.clock_offset_s.is_some(),
        says: "the clock of this host is off: nothing is signed for the network, and each arrival time is wrong by the \
               offset",
        fix: "check time synchronisation on the host (`timedatectl status`)",
    },
    Rule {
        name: "SeenOnNoOtherHigh",
        severity: Severity::Warn,
        sends: false,
        tells: &[],
        when: "the seen-on-no-other share of one relay above 25% where collect asks 10 relays or more",
        condition: |i| {
            if i.shares.len() < SEEN_ON_NO_OTHER_OF {
                return None;
            }
            let (relay, share) = i
                .shares
                .iter()
                .filter_map(|(relay, share)| {
                    Some((relay, share.filter(|s| *s > SEEN_ON_NO_OTHER_HIGH)?))
                })
                .max_by(|a, b| a.1.total_cmp(&b.1))?;
            let relay = i.relay(u32::try_from(*relay).ok()?);
            Some(format!("{relay}: seen on no other {:.1}%", share * 100.0))
        },
        hold_s: 0,
        at_once: None,
        exists: while_collect_runs,
        because: &[],
        // The share of the relay that fired it, or the news that collect asks that relay no more: `relay block`.
        read: |i, w| {
            let relay = w.value.as_deref().and_then(relay_of);
            let relay = relay.and_then(|relay| i32::try_from(relay).ok());
            relay.is_none_or(|relay| i.shares.get(&relay).is_none_or(Option::is_some))
        },
        says: "what live makes new comes to a quarter or more from this relay alone; keep, ask for fewer kinds, or \
               block: the person decides",
        fix: "`bigbrotr relay show <url>` shows what it sends; `bigbrotr relay block <url> --dry-run` says what a block \
              would end, and changes nothing",
    },
    Rule {
        name: "RefusedHigh",
        severity: Severity::Warn,
        sends: false,
        tells: &[Part::Relays],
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
        because: &[],
        read: in_rows,
        says: "relays rate-limit or block this installation; coverage falls where they do",
        fix: "`bigbrotr relay list --socket refused`; the operators page says what relays see",
    },
    Rule {
        name: "BackupLate",
        severity: Severity::Warn,
        sends: true,
        tells: &[],
        when: "a backup target is set, the last good backup is more than 26 h old (with no backup yet, the target was set \
              more than 26 h ago), and no run that began before that goes on and gave a sign in the last 30 min; or a \
              partition of the newest backup has had no passed proof for 33 days",
        condition: |i| {
            let b = i.backup.as_ref()?;
            let late = b.age_ms.filter(|a| *a > BACKUP_LATE_MS && !b.moves);
            let Some(age_ms) = late else {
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
        because: &[],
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
        sends: true,
        tells: &[Part::Collect],
        when: "the last sign of life of a role that did not stop cleanly is older than 3 ticks (30 s), or its process \
              lives and gave no tick for 10 min, or a census that lives has ended no round of checks for 30 min, or \
              it has no status row 2 min after the start of collect, or it restarted more than 3 times in 10 min",
        condition: |i| roles_down(&i.roles),
        hold_s: 0,
        at_once: None,
        exists: always,
        because: &CAUSES,
        // A role that ends at each start is down through all of them, with one post.
        read: |i, w| !i.roles.iter().any(|r| r.starts && says(w, r.role)),
        says: "the role is down or restarts again and again",
        fix: "`docker compose up -d --no-recreate <role>`; `docker compose logs <role> --tail 50`",
    },
    Rule {
        name: ROLE_LATE,
        severity: Severity::Warn,
        sends: false,
        tells: &[],
        when: "the process of a role lives, and its last tick is more than 30 s old, for 1 min",
        condition: |i| roles_late(&i.roles),
        hold_s: 60,
        at_once: None,
        exists: always,
        because: &CAUSES,
        read: in_rows,
        says: "the role runs, and its ticks wait: an engine or the disk is slow",
        fix: "`bigbrotr status collect` names the slow stage; `docker compose logs <role> --tail 50`",
    },
    Rule {
        name: "ListedRelayDown",
        severity: Severity::Warn,
        sends: false,
        tells: &[],
        when: "with an explicit `[collect] relays` list: a listed relay gives no answer for 5 min",
        condition: |i| {
            let down = i.listed_down.iter();
            let down = down.map(|r| format!("{} {}", i.relay(r.relay), r.word));
            (down.len() > 0).then(|| few(down, RELAYS_NAMED))
        },
        hold_s: LISTED_DOWN_HOLD_S,
        at_once: None,
        exists: always,
        because: &[],
        read: in_rows,
        says: "the relay does not answer NIP-01 on a fresh connection",
        fix: "`bigbrotr relay show <url>` gives the reason",
    },
    Rule {
        name: "RelayMapCycle",
        severity: Severity::Warn,
        sends: false,
        tells: &[],
        when: "the relay map holds an alias chain longer than 8 steps or a cycle",
        condition: |i| {
            let broken = i.map_broken.iter().map(|relay| i.relay(*relay));
            (broken.len() > 0).then(|| few(broken, RELAYS_NAMED))
        },
        hold_s: 0,
        at_once: None,
        exists: always,
        because: &[],
        read: in_rows,
        says: "the addresses of that chain map to themselves, so their sightings count apart",
        fix: "`bigbrotr relay show <url>` for each address named; report it with `bigbrotr doctor --report`",
    },
    Rule {
        name: "BackupVerifyFailed",
        severity: Severity::Warn,
        sends: true,
        tells: &[],
        when: "a step of `bigbrotr backup verify` found a piece that does not restore, or counts that differ, and the \
               partition of the record is whole",
        condition: |i| {
            let n = i.backup.as_ref()?.chain_bad.filter(|n| *n > 0)?;
            Some(format!("the backup chain of {n} partitions is marked bad"))
        },
        hold_s: 0,
        at_once: None,
        exists: with_target,
        because: &[],
        read: |i, _| i.backup.as_ref().is_none_or(|b| b.chain_bad.is_some()),
        says: "a backup is damaged at the target; the record itself is not touched",
        fix: "the failed verify marks the backup chain of that partition bad, and the next backup starts a new base for \
              it: `bigbrotr backup run` does it now; `bigbrotr backup verify <id> --all` checks the other pieces; delete \
              nothing",
    },
    Rule {
        name: "RecordPartBroken",
        severity: Severity::Critical,
        sends: true,
        tells: &[],
        when: "`system.detached_parts` holds a broken or unexpected part of a record table, or a step of `bigbrotr backup \
               verify` found a damaged one on the data disk",
        condition: |i| {
            let damaged = i.backup.as_ref().map_or(0, |b| b.record_bad);
            let facts = [
                (
                    i.record_parts_broken?,
                    "broken or unexpected parts of record tables",
                ),
                (
                    damaged,
                    "partitions of the record with damaged files on the data disk",
                ),
            ];
            let facts = facts.iter().filter(|(n, _)| *n > 0);
            let facts: Vec<String> = facts.map(|(n, what)| format!("{n} {what}")).collect();
            (!facts.is_empty()).then(|| facts.join(", "))
        },
        hold_s: 0,
        at_once: None,
        exists: always,
        because: &[],
        read: |i, _| i.record_parts_broken.is_some(),
        says: "record rows are damaged on the data disk, or the engine set them aside; a record row cannot be rebuilt",
        fix: "delete nothing; `bigbrotr doctor --report` into an issue; if the rows matter, restore a backup into \
              a new data folder",
    },
    Rule {
        name: "ScrubFailed",
        severity: Severity::Critical,
        sends: true,
        tells: &[],
        when: "the weekly scrub sample of maintain found a stored event whose id or signature does not verify",
        condition: |i| {
            let n = i.scrub_failed.filter(|n| *n > 0)?;
            Some(format!("{n} events of the scrub sample do not verify"))
        },
        hold_s: 0,
        at_once: None,
        exists: always,
        because: &[],
        read: |i, _| i.scrub_failed.is_some(),
        says: "record rows are damaged: the disk, memory or a bug",
        fix: "delete nothing; `bigbrotr scrub --json` over every row, then open an issue with its output",
    },
    // 5 s is the floor of the limit (docs/spec/flow.md#commit-limit): above it, the p99 of the last commits has
    // raised it.
    Rule {
        name: "CommitSlow",
        severity: Severity::Warn,
        sends: false,
        tells: &[Part::Collect],
        when: "the limit of the epoch transaction above 5 s for 10 min",
        condition: |i| {
            let ms = i.commit_limit_ms.filter(|ms| *ms > 5_000)?;
            let tenths = ms.div_ceil(100);
            let (s, tenth) = (tenths / 10, tenths % 10);
            Some(format!("a commit gets up to {s}.{tenth} s, 5 s is usual"))
        },
        hold_s: 10 * 60,
        at_once: None,
        exists: always,
        because: &[COLLECTION_PAUSED],
        // A fresh row with no key: no writer uses a limit.
        read: |i, _| i.fresh,
        says: "commits to PostgreSQL take seconds, because the disk or PostgreSQL is slow: each one can hold up what \
               comes after it",
        fix: "`bigbrotr status collect -v` (chain line); check the disk and the load of PostgreSQL",
    },
    // It holds for 2 min: after a stop of collect its old epochs are sent again and covered before that.
    Rule {
        name: "DiskSyncLate",
        severity: Severity::Warn,
        sends: true,
        tells: &[Part::Collect, Part::Disk],
        when: "an epoch of live that no sync of the disk of ClickHouse has covered is older than 5 min for 2 min",
        condition: |i| {
            let (age_ms, bytes) = i.unsynced?;
            (age_ms > SYNC_LATE_MS).then(|| {
                let waits = age(u64::try_from(age_ms).unwrap_or(0));
                let kept = mb(bytes);
                format!(
                    "no sync of the disk for {waits}; PostgreSQL keeps {kept} MB of live events"
                )
            })
        },
        hold_s: 2 * 60,
        at_once: None,
        exists: while_collect_runs,
        because: &CAUSES,
        read: |i, _| i.unsynced.is_some(),
        says: "the disk of ClickHouse does not finish a sync, or it loses writes; no event is lost, as PostgreSQL \
               keeps those of live, but history waits now, and live waits at 512 MB",
        fix: "`sudo dmesg --level err,warn` names an error of the disk; `docker compose logs collect --tail 50` names \
              a sync that failed",
    },
    Rule {
        name: "TextIndexStopped",
        severity: Severity::Warn,
        sends: true,
        tells: &[],
        when: "maintain stopped the text index, because an insert, a merge or its build failed on memory, and the key \
               is still on",
        condition: |i| i.index_stop.as_ref().map(status::index_stopped),
        hold_s: 0,
        at_once: None,
        exists: always,
        because: &[COLLECTION_PAUSED],
        read: in_rows,
        says: "search answers as off; collection and merges go on without the index",
        fix: "`bigbrotr config env && docker compose up -d`, after enabled = false in [search], ends the alert; after \
              enabled = true, with more memory in [resources], the same command builds the index again",
    },
    Rule {
        name: "PartsHigh",
        severity: Severity::Warning,
        sends: false,
        tells: &[],
        when: "the parts of one partition above 300 for 10 min",
        condition: |i| {
            let p = i.parts.filter(|p| *p > PARTS_HOT)?;
            Some(format!("parts {p:.0}"))
        },
        hold_s: 10 * 60,
        at_once: None,
        exists: always,
        because: &CAUSES,
        read: |i, _| i.parts.is_some(),
        says: "merges fall behind the inserts: the parts of one partition pile up",
        fix: "`bigbrotr status collect -v` (engine line); `bigbrotr status history`",
    },
    // `DerivedLag` is the message, after a day: here a person only finds it, and most often the next try ends it.
    Rule {
        name: "StatisticFailed",
        severity: Severity::Warning,
        sends: false,
        tells: &[],
        when: "a table of the statistics failed, and no try of it ended well for 2 h",
        condition: |i| failed_for(i, |table| table != DISCOVERY),
        hold_s: 0,
        at_once: None,
        exists: always,
        because: &CAUSES,
        read: |i, _| i.failed.is_some(),
        says: "a statistic cannot be counted: its answer has older numbers, or none",
        fix: "`docker compose logs maintain --tail 50` has the error of the engine; `bigbrotr status disk` when the disk has \
              no room; when the memory is not enough at each try, a larger memory in [resources] of bigbrotr.toml",
    },
    Rule {
        name: "DiscoveryFailed",
        severity: Severity::Warning,
        sends: false,
        tells: &[],
        when: "a pass of the discovery could not read some of the events, and no pass after it could for 2 h",
        condition: |i| failed_for(i, |table| table == DISCOVERY),
        hold_s: 0,
        at_once: None,
        exists: always,
        because: &CAUSES,
        read: |i, _| i.failed.is_some(),
        says: "relays that some events name are not found; the other events are read",
        fix: "`docker compose logs census --tail 50` has the error of the engine; `bigbrotr status disk` when the disk has \
              no room; when the memory is not enough at each try, a larger memory in [resources] of bigbrotr.toml",
    },
    Rule {
        name: "ChainSlow",
        severity: Severity::Warning,
        sends: false,
        tells: &[],
        when: "the chain of history above 50% of its epoch for 10 min",
        condition: |i| {
            let l = i.chain.filter(|l| *l > CHAIN_HOT)?;
            Some(format!("chain of history {:.0}% of its epoch", l * 100.0))
        },
        hold_s: 10 * 60,
        at_once: None,
        exists: while_collect_runs,
        because: &CAUSES,
        read: |i, _| i.chain.is_some(),
        says: "the chain of history uses more than half of each epoch: the engine or the disk slows the writer",
        fix: "`bigbrotr status history` (writes and parts lines)",
    },
];

/// What `status` says of each rule, in the order of `RULES`.
pub(crate) fn said() -> &'static [status::Rule] {
    static SAID: LazyLock<Vec<status::Rule>> = LazyLock::new(|| {
        let said = |r: &Rule| status::Rule {
            name: r.name,
            severity: r.severity,
            fix: r.commands(),
            doc: anchor(r.name),
        };
        RULES.iter().map(said).collect()
    });
    &SAID
}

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

/// The commands of the fix of `rule` for its firing row.
pub(crate) fn fix(rule: &Rule, row: &Alert) -> Vec<String> {
    let said = said().iter().find(|r| r.name == rule.name);
    said.map(|r| r.fix_of(row)).unwrap_or_default()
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
/// write. Before the first `governor` row the rules on it have no value, and `RoleDown` judges the roles. `Err` is the
/// answer of `status` on the same rows (a part that no collect writes): no inputs, which a caller takes as a failure,
/// never as "no rule holds".
pub(crate) fn inputs(
    rows: &Rows,
    relays: &[Listed],
    keys: &FromKeys,
    beside: &Beside,
    now_ms: i64,
) -> Result<Inputs, Unread> {
    let view = match status::build(rows, &keys.limits(), now_ms) {
        Ok(view) => Some(view),
        Err(Unread::NoRow) => None,
        Err(e) => return Err(e),
    };
    let part = view.as_ref().and_then(|v| v.collect.as_ref());
    // A stale part or row holds no rule but `RoleDown`, which judges it.
    let is_fresh = |at_ms: i64| now_ms.saturating_sub(at_ms) <= STALE_MS;
    let collect = part.filter(|c| is_fresh(c.at_ms));
    let row = view.as_ref().and_then(|v| v.governor.as_ref());
    let g = row.filter(|g| is_fresh(g.at_ms));
    // The limits move with the largest partition, not in a minute: those of an old row hold on a disk that takes no new
    // one.
    let guards = row.map(GovernorRow::guards);
    let roles = roles(rows, keys.limits().runs(), part, now_ms);
    let mut collects = roles.iter().filter(|r| r.role == COLLECT);
    let collect_lives = collects.any(|r| r.life() != Life::Down);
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
    let live = collect.filter(|_| open).and_then(|c| {
        let r = &c.relays;
        let (live, asked) = (u64::from(r.live), r.collected());
        let starts = now_ms.saturating_sub(c.since_ms) <= STARTS_MS;
        (asked > 0 || !starts).then_some((live, asked))
    });
    let maintain = rows.roles.iter().find(|r| r.role == Role::Maintain);
    Ok(Inputs {
        rows: true,
        collects: keys.collects,
        fresh: g.is_some(),
        engine_silent_ms: beside.engine_silent_ms,
        postgres_started_ms: beside.postgres_started_ms,
        clickhouse_started_ms: beside.clickhouse_started_ms,
        postgres_restarts: None,
        clickhouse_restarts: None,
        busy: beside.busy.clone(),
        prune_still_ms: (rows.sessions.live.get(PRUNE_PAUSE).copied().flatten())
            .map(|moved| now_ms.saturating_sub(unix_ms(moved))),
        live,
        paused,
        // 0 says that no copy waits: with a live relay, or in a process that had the time to have one.
        live_lag_p95_s: collect.and_then(|c| {
            let lag = view.as_ref().and_then(|v| v.doc.lag.live_p95_s);
            let is_young = now_ms.saturating_sub(c.since_ms) <= STARTS_MS;
            lag.or((c.relays.live > 0 || !is_young).then_some(0.0))
        }),
        late: collect_doc.and_then(|c| Late::of(&c.bottleneck)),
        credit: collect.and(g).map(|g| g.credit),
        rejected_total: rows
            .governor
            .as_ref()
            .filter(|_| g.is_some())
            .and_then(|r| u64::try_from(r.rejected).ok()),
        refused: None,
        disk_free: row.and_then(|row| row.free_now(now_ms)),
        guards,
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
        unsynced: collect_lives.then_some(beside.unsynced),
        backup: beside.backup.clone(),
        listed_down: beside.listed.clone(),
        map_broken: beside.map_broken.clone(),
        hosts: beside.hosts.clone(),
        record_parts_broken: beside.record_parts_broken,
        scrub_failed: beside.scrub_failed,
        behind: beside.behind.clone(),
        failed: maintain
            .and_then(|r| status::field::<Vec<FailedTable>>(r, FAILED))
            .map(|failed| {
                let for_ms = |failed: FailedTable| {
                    let ms = now_ms - failed.since_ms;
                    (failed, ms)
                };
                failed.into_iter().map(for_ms).collect()
            }),
        index_stop: maintain.and_then(|r| status::field::<TextIndex>(r, TEXT_INDEX)?.stop),
    })
}

#[cfg(test)]
mod tests;
