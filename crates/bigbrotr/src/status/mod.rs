//! `bigbrotr status` and its parts (docs/spec/cli.md#status, docs/spec/flow.md#status): what the roles do now, read
//! from the status rows in PostgreSQL alone, so it works with ClickHouse down and shows the last state after collect
//! stops; only the part of the census reads ClickHouse. `read` takes the rows, `build` is pure over them, and the
//! `View` gives the document of the first screen and of each part (`parts`), which `render::status` prints.

/// The value of `format` of the document of a part.
macro_rules! format_word {
    ($name:ident, $word:literal) => {
        #[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
        pub(crate) enum $name {
            #[serde(rename = $word)]
            V1,
        }
    };
}

pub(crate) mod backup;
pub(crate) mod parts;
pub(crate) mod relays;
pub(crate) mod stages;

use std::collections::{BTreeMap, BTreeSet};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use bigbrotr_census::canary::Pools;
use bigbrotr_census::status::Outward;
use bigbrotr_core::doc::{
    Alert as AlertDoc, AlertSeverity, BackupStatus as BackupStatusDoc, CensusStatus, CollectRelays,
    CollectStatus, Delivery, EndedAlert, Governor as GovernorDoc, HistoryLeft, Lag, MaintainStatus,
    Memory, MemoryUse, ProblemType, RelayState, RoleState, Roles, SchemaVersions, Seen, SetupGap,
    SetupId, SetupState, Sought, StatusDoc, StatusFormat, Traffic, Verdict, VerdictState,
    VerifyCycle, every_key_required,
};
use bigbrotr_core::pace::HOST_PER_HOUR;
use bigbrotr_core::shell_word;
use bigbrotr_core::url::RelayUrl;
use bigbrotr_net::addr::{CONNECTIONS_PER_RELAY, Part as Budget};
use bigbrotr_store::coordination::{Coordination, RelayLookup};
use bigbrotr_store::disk::{self, Guards, Volume};
use bigbrotr_store::governor::WANTED_MAX;
use bigbrotr_store::lookup::LookupError;
use bigbrotr_store::pg::rows::alert_state::{self, Alert, State as AlertState};
use bigbrotr_store::pg::rows::batch::Batch;
use bigbrotr_store::pg::rows::governor::{Governor, Live};
use bigbrotr_store::pg::rows::job::BackupStatus;
use bigbrotr_store::pg::rows::relay_status::{HostStatus, RelayStatus};
use bigbrotr_store::pg::rows::role_status::{Role, RoleStatus, Sessions, State};
use bigbrotr_store::pg::rows::seen;
use bigbrotr_store::transfer::MonthCount;
use bigbrotr_store::{Error, interrupt};
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

use crate::alerts::{self, Life, RoleRow};
use crate::cli::{Class, Failure, Global, Out, StatusArgs, StatusPart, Style};
use crate::config::{Config, Derived, Relays};
use crate::date::{Date, unix_ms};
use crate::login::User;
use crate::render::form::{age, float, whole};
use crate::render::status as text;
use parts::{MonthsRow, PartitionBytes, PartitionName};
use stages::{Collect, Inputs};

/// A collect whose tick is older than 3 ticks is `stale` (docs/spec/flow.md#status).
pub(crate) const STALE_MS: i64 = 30_000;
/// The epochs whose chain times give `lag.chain_s`.
const CHAIN_EPOCHS: u32 = 30;
/// `alerts_ended` holds the alerts that ended in this time.
const ENDED_MS: i64 = 86_400_000;

/// The rows that `status` reads, from one snapshot.
pub(crate) struct Rows {
    pub(crate) governor: Option<Governor>,
    /// The newest batch rows of collect, the highest epoch first.
    pub(crate) epochs: Vec<Batch>,
    pub(crate) marked_days: usize,
    /// The highest version of the PostgreSQL ledger; `None` with no row, or when the user may not read the ledger.
    pub(crate) postgres_schema: Option<i32>,
    /// The `role_status` row of each role but collect that ever ran.
    pub(crate) roles: Vec<RoleStatus>,
    /// The roles whose process lives.
    pub(crate) sessions: Sessions,
    /// The oldest epoch of collect that is not acknowledged: its number is the ms of its seal.
    pub(crate) open_epoch: Option<i64>,
    /// The `alert_state` rows of the last tick of maintain.
    pub(crate) alerts: Vec<Alert>,
    /// The growth of the ClickHouse tables in the last 7 days, bytes a day (docs/spec/flow.md#growth).
    pub(crate) growth_per_day: Option<u64>,
    pub(crate) backup: BackupStatus,
    /// What collect has written since its first epoch.
    pub(crate) seen: Option<seen::Seen>,
}

/// SQLSTATE `insufficient_privilege`.
const NO_GRANT: &str = "42501";

/// Reads the rows from one committed state, so a document never mixes two ticks of collect. The ledger is read
/// apart: only `migrate` changes it, never a tick. `now` bounds the readings of the growth and the ends of the backups:
/// a later one comes from a clock that was ahead.
pub(crate) async fn read(c: &mut Coordination, now: SystemTime) -> Result<Rows, Error> {
    let s = c.snapshot(CHAIN_EPOCHS).await?;
    let postgres_schema = match c.postgres_schema().await {
        Ok(v) => v,
        // A user without the grant on the ledger reads the rows of the roles: the version is not read, never 0.
        Err(Error::Postgres { source, .. })
            if source
                .as_db_error()
                .is_some_and(|d| d.code().code() == NO_GRANT) =>
        {
            None
        }
        Err(e) => return Err(e),
    };
    Ok(Rows {
        governor: s.governor,
        epochs: s.epochs,
        marked_days: s.marked_days.len(),
        postgres_schema,
        roles: s.roles,
        sessions: s.sessions,
        open_epoch: s.open_epoch,
        alerts: c.alerts().await?,
        growth_per_day: c.growth_per_day(now).await?,
        backup: c.backup_status(now).await?,
        seen: s.seen,
    })
}

/// One day.
const DAY_MS: i64 = 86_400_000;

/// `seen` of the first screen at `now_ms`: the days are those of the reader.
fn seen_doc(s: &seen::Seen, now_ms: i64) -> Seen {
    let today = now_ms.div_euclid(DAY_MS);
    Seen {
        events: unsigned(s.events),
        sightings: unsigned(s.sightings),
        relays: u32::try_from(s.relays).unwrap_or(0),
        since_ms: unix_ms(s.since),
        events_today: unsigned(s.events_of(today)),
        events_yesterday: unsigned(s.events_of(today - 1)),
    }
}

/// The key of the setup gaps in `fields` of the `role_status` row of maintain, the role that reads the backup target
/// and the two alert targets.
pub(crate) const SETUP: &str = "setup";
/// The key of the kind of the backup target in the same `fields`: null with no target.
pub(crate) const BACKUP_TARGET: &str = "backup_target";
/// The key of the heavy migration whose rewrite has not ended, in the same `fields`.
pub(crate) const MIGRATION: &str = "migration";
/// The key of the removal that `keep` has announced, in the same `fields`.
pub(crate) const KEEP: &str = "keep";
/// The key of the last tick that evaluated the rules, Unix ms, and of the conditions that hold and have not fired their
/// rule, in the same `fields`.
pub(crate) const EVALUATED: &str = "evaluated_ms";
pub(crate) const PENDING: &str = "pending";
/// The fix while the roles wait for a `migrate` that lives.
pub(crate) const MIGRATE_LOG: &str = "docker compose logs migrate";
/// What holds a collect that stands still for a prune (docs/spec/collect.md#prune-pause).
pub(crate) const PRUNE: &str = "prune";
/// Whether maintain waits for the schema lock with no `migrate` announced, so it evaluates nothing, in the same `fields`.
pub(crate) const WAITS: &str = "waits_for_lock";
/// The `alert_state` row of the last heartbeat request.
pub(crate) const HEARTBEAT: &str = "heartbeat";

/// The parts of the installation that are not set up, from those that are (docs/spec/deploy.md#setup-gaps): the one
/// list of `config check`, of the status row of maintain and of `status`. A gap never sets the verdict.
pub(crate) fn setup_gaps(backup: bool, notify: bool, heartbeat: bool) -> Vec<SetupGap> {
    let secret = |file: &str| {
        vec![
            format!("write the URL into the secret file secrets/{file}"),
            "bigbrotr config env".to_owned(),
            "docker compose up -d".to_owned(),
        ]
    };
    let gap = |id, state, fix| SetupGap { id, state, fix };
    [
        (!backup).then(|| {
            let fix = [
                "set BIGBROTR_BACKUP_URL in .env",
                "bigbrotr config env",
                "docker compose up -d",
            ];
            gap(
                SetupId::Backup,
                SetupState::None,
                fix.map(str::to_owned).to_vec(),
            )
        }),
        (!notify).then(|| gap(SetupId::Notify, SetupState::Off, secret("notify_url"))),
        (!heartbeat).then(|| gap(SetupId::Heartbeat, SetupState::Off, secret("heartbeat_url"))),
    ]
    .into_iter()
    .flatten()
    .collect()
}

/// The key `key` of the `fields` of a role; `None` when the role wrote none, or another shape (an older build).
pub(crate) fn field<T: serde::de::DeserializeOwned>(row: &RoleStatus, key: &str) -> Option<T> {
    serde_json::from_value(row.fields.get(key)?.clone()).ok()
}

/// The state of `role`: `own` is the one that it wrote. One that does not tick is late for as long as its process
/// lives, also when that is long enough to be down: a start does nothing for it.
fn judged(role: Option<&RoleRow>, own: RoleState) -> RoleState {
    match role.map_or(Life::Well, RoleRow::life) {
        Life::Well => own,
        Life::Down if role.is_none_or(|r| !r.alive) => RoleState::Stale,
        Life::Late | Life::Down => RoleState::Late,
    }
}

/// The state of a role that writes a `role_status` row, and the age of its heartbeat in seconds.
fn role_state(row: &RoleStatus, role: Option<&RoleRow>, now_ms: i64) -> (RoleState, u64) {
    let own = match row.state {
        State::Stopped => RoleState::Stopped,
        State::Running => RoleState::Running,
        State::Idle => RoleState::Idle,
    };
    let age_ms = now_ms.saturating_sub(unix_ms(row.at));
    (judged(role, own), unsigned(age_ms / 1000))
}

fn census(row: &RoleStatus, role: Option<&RoleRow>, now_ms: i64) -> CensusStatus {
    let (state, heartbeat_age_s) = role_state(row, role, now_ms);
    CensusStatus {
        state,
        since_ms: unix_ms(row.since),
        heartbeat_age_s,
        last_check_ms: field(row, "last_check_ms"),
        relays: field(row, "relays").unwrap_or_default(),
    }
}

fn maintain(row: &RoleStatus, role: Option<&RoleRow>, now_ms: i64) -> MaintainStatus {
    let (state, heartbeat_age_s) = role_state(row, role, now_ms);
    MaintainStatus {
        state,
        since_ms: unix_ms(row.since),
        heartbeat_age_s,
        next: field(row, "next").unwrap_or_default(),
        keep: field(row, KEEP),
        text_index: None,
        rank: None,
        migration: field(row, MIGRATION),
    }
}

/// The firing rules of `rows`: the alerts, then the warnings, each the critical ones first, then the oldest first. The
/// row of a name that is no rule of this build is in neither.
fn firing(rows: &[Alert]) -> (Vec<AlertDoc>, Vec<AlertDoc>) {
    let mut firing: Vec<(&alerts::Rule, AlertDoc)> = rows
        .iter()
        .filter(|w| w.state == AlertState::Firing)
        .filter_map(|w| {
            let rule = alerts::rule(&w.alert)?;
            let doc = AlertDoc {
                name: rule.name.to_owned(),
                severity: severity(w),
                since_ms: w.since.map_or(0, unix_ms),
                value: w.value.clone().unwrap_or_default(),
                fix: alerts::fix(rule, w),
                doc: alerts::anchor(rule.name),
            };
            Some((rule, doc))
        })
        .collect();
    firing.sort_by_key(|(_, a)| (a.severity != AlertSeverity::Critical, a.since_ms));
    let (warnings, alerts): (Vec<_>, Vec<_>) = firing
        .into_iter()
        .partition(|(rule, _)| rule.severity == alerts::Severity::Warning);
    let docs = |list: Vec<(&alerts::Rule, AlertDoc)>| list.into_iter().map(|(_, a)| a).collect();
    (docs(alerts), docs(warnings))
}

fn severity(row: &Alert) -> AlertSeverity {
    match row.severity {
        alert_state::Severity::Critical => AlertSeverity::Critical,
        alert_state::Severity::Warn => AlertSeverity::Warn,
    }
}

/// The alerts of `rows` that ended in the last 24 hours, in the order of their ends.
fn ended(rows: &[Alert], now_ms: i64) -> Vec<EndedAlert> {
    let mut ended: Vec<EndedAlert> = rows
        .iter()
        .filter(|w| w.state == AlertState::Resolved)
        .filter_map(|w| {
            let rule = alerts::rule(&w.alert)?;
            let ended_ms = unix_ms(w.resolved_at?);
            let shown = rule.severity != alerts::Severity::Warning
                && now_ms.saturating_sub(ended_ms) <= ENDED_MS;
            shown.then(|| EndedAlert {
                name: rule.name.to_owned(),
                severity: severity(w),
                since_ms: w.since.map_or(ended_ms, unix_ms),
                ended_ms,
            })
        })
        .collect();
    ended.sort_by_key(|a| a.ended_ms);
    ended
}

/// maintain evaluated the rules in the last 3 ticks. A time further ahead is of a clock that was set back since: it says
/// nothing of now.
fn judged_now(maintain: &RoleStatus, now_ms: i64) -> bool {
    field::<i64>(maintain, EVALUATED)
        .is_some_and(|at| (-STALE_MS..=STALE_MS).contains(&now_ms.saturating_sub(at)))
}

/// The verdict of docs/spec/flow.md#alerts at the time of the read, on the roles `lives`: a role that is down, by its
/// row or by what collect counted of the starts of maintain (`maintain_down`); a critical rule that maintain left
/// firing; a role that is late; `unknown` when no rule was evaluated in the last 3 ticks, because no rule that fires
/// then means nothing; the other rules. `migrates`: a `migrate` lives.
fn verdict(
    lives: &[RoleRow],
    maintain_down: Option<String>,
    maintain: Option<&RoleStatus>,
    (rows, migrates): (&[Alert], bool),
    now_ms: i64,
) -> Verdict {
    if let Some(value) = alerts::roles_down(lives).or(maintain_down) {
        // The roles wait for a `migrate` that lives, and a start of one waits too.
        if migrates {
            return Verdict {
                state: VerdictState::Fail,
                reason: Some(alerts::ROLE_DOWN.to_owned()),
                value: Some(format!("{value}: the roles wait for migrate")),
                fix: vec![MIGRATE_LOG.to_owned()],
            };
        }
        // Nothing is archived until collect starts, so its start comes before its log. One whose process lives and
        // hangs is no role that a start mends.
        let gone = |r: &RoleRow| r.role == "collect" && !r.alive && r.life() == Life::Down;
        return Verdict {
            state: VerdictState::Fail,
            reason: Some(alerts::ROLE_DOWN.to_owned()),
            fix: if lives.iter().any(gone) {
                text::start("collect").to_vec()
            } else {
                alerts::role_fix(alerts::ROLE_DOWN, &value)
            },
            value: Some(value),
        };
    }
    let rules = alerts::verdict(&rows.iter().collect::<Vec<_>>());
    let maintain = maintain.filter(|r| r.state != State::Stopped);
    if maintain.is_some() && rules.state == VerdictState::Fail {
        return rules;
    }
    if let Some(value) = alerts::roles_late(lives) {
        return Verdict {
            state: VerdictState::Warn,
            reason: Some(alerts::ROLE_LATE.to_owned()),
            fix: alerts::role_fix(alerts::ROLE_LATE, &value),
            value: Some(value),
        };
    }
    let (value, fix) = match maintain {
        Some(r) if judged_now(r, now_ms) && lives.iter().any(RoleRow::waits) => {
            return Verdict {
                state: VerdictState::Warn,
                reason: None,
                value: Some("collect waits for a prune: no relay is read until it ends".to_owned()),
                fix: Vec::new(),
            };
        }
        // The operator stopped it, so no rule fires, but `ok` would say that relays are read.
        Some(r) if judged_now(r, now_ms) && lives.iter().any(collect_stopped) => {
            return Verdict {
                state: VerdictState::Warn,
                reason: None,
                value: Some("collect is stopped: no relay is read".to_owned()),
                fix: text::start("collect").to_vec(),
            };
        }
        Some(r) if judged_now(r, now_ms) => return rules,
        Some(r) if field(r, WAITS) == Some(true) => (
            "maintain waits for the schema lock, which PostgreSQL has not given".to_owned(),
            "docker compose logs postgres --tail 50".to_owned(),
        ),
        Some(r) => (
            match field::<i64>(r, EVALUATED) {
                Some(at) if at > now_ms => {
                    "the last check of maintain is later than now: a clock was set back".to_owned()
                }
                Some(at) => {
                    let age = age(unsigned(now_ms.saturating_sub(at)));
                    format!("maintain has checked nothing for {age}")
                }
                None => "maintain has checked nothing yet".to_owned(),
            },
            "docker compose logs maintain --tail 50".to_owned(),
        ),
        None => {
            let [start] = text::start("maintain");
            ("maintain does not run".to_owned(), start)
        }
    };
    Verdict {
        state: VerdictState::Unknown,
        reason: None,
        value: Some(value),
        fix: vec![fix],
    }
}

fn collect_stopped(role: &RoleRow) -> bool {
    role.role == "collect" && role.stopped
}

/// The last delivery to an alert target that is `on`, from the rows of its requests: the newest request when it was
/// answered; else the oldest change that no request delivered since the last one that was answered, so the time says
/// since when the target fails. A target that is off shows no delivery.
fn delivery<'a>(on: bool, rows: impl Iterator<Item = &'a Alert>) -> Delivery {
    let sent: Vec<(i64, &Alert)> = rows
        .filter(|_| on)
        .filter_map(|r| Some((unix_ms(r.notified_at?), r)))
        .collect();
    let answered = sent
        .iter()
        .filter(|(_, r)| r.notify_error.is_none())
        .map(|(t, _)| *t)
        .max();
    let failed = sent
        .iter()
        .filter(|(t, r)| r.notify_error.is_some() && answered.is_none_or(|ok| *t > ok))
        .map(|(t, r)| (r.resolved_at.or(r.since).map_or(*t, unix_ms).min(*t), *r))
        .min_by_key(|(t, _)| *t);
    Delivery {
        on,
        last_sent_ms: failed.map(|(t, _)| t).or(answered),
        last_error: failed.and_then(|(_, r)| r.notify_error.clone()),
    }
}

/// The rows as judged once: the document of the first screen, and the values that the parts and the alert rules read
/// beside it.
#[derive(Clone, Debug, PartialEq)]
pub(crate) struct View {
    pub(crate) doc: StatusDoc,
    /// The part of collect as read; `None` when the row has none.
    pub(crate) collect: Option<Collect>,
    pub(crate) governor: GovernorRow,
    /// The newest epoch of collect: its number is the millisecond of its seal (docs/spec/flow.md#epoch-number).
    pub(crate) epoch: Option<i64>,
    pub(crate) marked_days: u64,
    pub(crate) limits: Limits,
    /// The transfer of the month as of the reading; `None` when the row holds no count.
    pub(crate) transfer: Option<MonthCount>,
    pub(crate) growth_per_day: Option<u64>,
    pub(crate) backup: BackupStatus,
}

/// The columns of the `governor` row that the parts and the alert rules read.
#[derive(Clone, Debug, PartialEq)]
pub(crate) struct GovernorRow {
    pub(crate) at_ms: i64,
    pub(crate) credit: u64,
    pub(crate) cap: u64,
    pub(crate) epoch_ms: u64,
    pub(crate) parts: Option<f64>,
    pub(crate) merges: Option<f64>,
    pub(crate) chain: Option<f64>,
    /// Delayed inserts in the last governor tick, from `stages.store.delayed_inserts`; `None` when the key is absent:
    /// the first tick of a governor and a tick that could not read the counter measured nothing
    /// (docs/spec/flow.md#status).
    pub(crate) delayed: Option<u64>,
    /// Rejected inserts in the last governor tick, from `stages.store.rejected_inserts`; `None` when the key is absent,
    /// as for `delayed`.
    pub(crate) rejected: Option<u64>,
    /// The limit of the epoch transaction of the writer of collect, from `stages.store.commit_limit_ms`; `None` when
    /// the key is absent (no transaction yet, or a governor with no writer) or holds no whole number of ms
    /// (docs/spec/flow.md#commit-limit).
    pub(crate) commit_limit_ms: Option<u64>,
    pub(crate) disk_free: u64,
    pub(crate) wanted: u64,
    /// The bound on `wanted` of the last governor tick, from `stages.store.wanted_max`: collect takes it from its
    /// PostgreSQL share (docs/spec/flow.md#wanted-share). A row with no such key: `governor::WANTED_MAX`.
    pub(crate) wanted_max: u64,
    /// `none`, `history` or `collection`.
    pub(crate) guard: String,
    /// The reason of the governor's last change.
    pub(crate) reason: String,
    pub(crate) tables_bytes: u64,
    pub(crate) volume_bytes: u64,
    /// `disk_free_min` of the last governor tick, the one source of the disk thresholds (`guards`): the file gives
    /// `"auto"` only its floor.
    pub(crate) disk_free_min_bytes: u64,
    /// What the governor adds to the sizes when it knows it; each `None` when the row does not hold it.
    pub(crate) credit_zero_since_ms: Option<i64>,
    pub(crate) largest_partition: Option<PartitionBytes>,
    pub(crate) most_parts: Option<PartitionName>,
    pub(crate) months: Option<MonthsRow>,
}

/// The limits of the file that the rule and the text compare with, in bytes.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) struct Limits {
    /// Bytes a second; `None` for no limit.
    pub(crate) bandwidth: Option<u64>,
    pub(crate) live_pool: u64,
    pub(crate) cold_quota: u64,
    /// Bytes a calendar month; `None` for no limit.
    pub(crate) transfer_per_month: Option<u64>,
    /// The global pace of new connections, a second.
    pub(crate) new_connections_per_second: usize,
    pub(crate) collect_memory: u64,
}

/// Why no view: the rows hold no state of collect that a reader can trust.
#[derive(Debug, PartialEq)]
pub(crate) enum Unread {
    /// No governor has written its row yet.
    NoRow,
    /// `stages.collect` does not parse.
    Collect(String),
    /// `stages.store` lacks a size that the governor writes with each row: an older build, a crashed or foreign writer.
    Store(&'static str),
}

fn unsigned(v: i64) -> u64 {
    u64::try_from(v).unwrap_or(0)
}

/// The nearest-rank p95 of the chain times, seconds; `None` with no epoch.
fn chain_p95(epochs: &[Batch]) -> Option<f64> {
    let mut times: Vec<i32> = epochs.iter().map(|b| b.chain_ms).collect();
    times.sort_unstable();
    let rank = (times.len() * 95).div_ceil(100).max(1);
    times.get(rank - 1).map(|t| f64::from((*t).max(0)) / 1000.0)
}

/// The document and the view of `rows` at `now_ms`, with the limits of `derived`.
pub(crate) fn build(rows: &Rows, derived: &Derived, now_ms: i64) -> Result<View, Unread> {
    let g = rows.governor.as_ref().ok_or(Unread::NoRow)?;
    // Where collect does not run, a part in the row is of a collect that an earlier file ran.
    let part = g.stages.get("collect").filter(|_| derived.collects);
    let mut collect = match part {
        None => None,
        Some(part) => Some(
            serde_json::from_value::<Collect>(part.clone())
                .map_err(|e| Unread::Collect(e.to_string()))?,
        ),
    };
    let wrong_values = collect.as_mut().map(Collect::mend);
    let store = |key: &str| {
        g.stages
            .get("store")
            .and_then(|s| s.get(key))
            .and_then(serde_json::Value::as_u64)
    };
    let size = |key: &'static str| store(key).ok_or(Unread::Store(key));
    let governor = GovernorRow {
        at_ms: unix_ms(g.at),
        credit: unsigned(g.credit),
        cap: unsigned(g.cap),
        epoch_ms: unsigned(i64::from(g.epoch_ms)),
        parts: g.p.map(f64::from),
        merges: g.m.map(f64::from),
        chain: g.l.map(f64::from),
        delayed: store("delayed_inserts"),
        rejected: store("rejected_inserts"),
        commit_limit_ms: store("commit_limit_ms"),
        disk_free: unsigned(g.disk_free),
        wanted: unsigned(g.wanted),
        wanted_max: store("wanted_max").unwrap_or(WANTED_MAX),
        guard: g.guard.as_str().to_owned(),
        reason: g.reason.clone(),
        tables_bytes: size("tables_bytes")?,
        volume_bytes: size("volume_bytes")?,
        disk_free_min_bytes: size("disk_free_min_bytes")?,
        credit_zero_since_ms: read_part(&g.stages, "store", "credit_zero_since_ms"),
        largest_partition: read_part(&g.stages, "store", "largest_partition"),
        most_parts: read_part(&g.stages, "store", "most_parts"),
        months: read_part(&g.stages, "store", "months"),
    };
    let transfer = g
        .stages
        .get("transfer")
        .and_then(|t| serde_json::from_value::<MonthCount>(t.clone()).ok())
        .map(|count| count.at(instant(now_ms)));
    let limits = Limits {
        bandwidth: derived.bandwidth.filter(|b| *b > 0),
        live_pool: derived.collect.live_bytes,
        cold_quota: derived.collect.cold_total,
        transfer_per_month: derived.transfer_per_month.filter(|b| *b > 0),
        new_connections_per_second: derived.new_connections_per_second,
        collect_memory: derived.split.collect,
    };
    let governor_doc = GovernorDoc {
        credit_share: governor.credit_share(),
        parts_max: governor
            .parts
            .map(|p| u32::try_from(whole(p)).unwrap_or(u32::MAX)),
        merge_pool_share: governor.merges,
        wanted: governor.wanted,
        delayed_inserts: governor.delayed,
    };
    let lives = alerts::roles(rows, derived.collects, collect.as_ref(), now_ms);
    let judge = |name: &str| lives.iter().find(|r| r.role == name);
    let role = collect.as_ref().map(|c| {
        // A collect that ended at the guard leaves `closed` in its row.
        let own = if c.stopped {
            RoleState::Stopped
        } else if g.live == Live::Closed || judge("collect").is_some_and(RoleRow::waits) {
            RoleState::Paused
        } else {
            RoleState::Running
        };
        let state = judged(judge("collect"), own);
        let age_ms = now_ms.saturating_sub(c.at_ms);
        let left = work_left(&c.relays, &governor_doc);
        let bottleneck = inputs(c, state, &governor, &limits, left).bottleneck();
        CollectStatus {
            state,
            since_ms: c.since_ms,
            heartbeat_age_s: unsigned(age_ms / 1000),
            held_by: judge("collect").and_then(|r| r.held_by).map(str::to_owned),
            relays: c.relays,
            ingest: c.ingest,
            governor: governor_doc,
            // Collect does not measure them yet (docs/spec/deploy.md#history-days).
            history: HistoryLeft {
                days_left: None,
                end: None,
            },
            bottleneck: bottleneck.as_str().to_owned(),
        }
    });
    // What collect says of maintain is as old as its part: one that does not tick says nothing of now.
    let maintain_down = collect
        .as_ref()
        .filter(|c| now_ms.saturating_sub(c.at_ms) <= STALE_MS)
        .filter(|c| c.maintain.down.is_some())
        // The text of the row is not shown: its numbers say it.
        .map(|c| match c.maintain.restarts {
            Some(n) if n > alerts::RESTARTS => alerts::restarted("maintain", n),
            _ => "maintain gives no tick".to_owned(),
        });
    let own = |role: Role| rows.roles.iter().find(|r| r.role == role);
    let maintain_row = own(Role::Maintain);
    let setup: Option<Vec<SetupGap>> = maintain_row.and_then(|r| field(r, SETUP));
    let target = |id: SetupId| {
        let on = !setup.as_ref()?.iter().any(|g| g.id == id);
        let beat = id == SetupId::Heartbeat;
        let requests = rows
            .alerts
            .iter()
            .filter(|r| (r.alert == HEARTBEAT) == beat);
        Some(delivery(on, requests))
    };
    let (notify, heartbeat) = (target(SetupId::Notify), target(SetupId::Heartbeat));
    let roles = Roles {
        collect: role,
        census: own(Role::Census).map(|r| census(r, judge("census"), now_ms)),
        // Its line comes with v0.6 (docs/spec/cli.md#status).
        serve: None,
        maintain: maintain_row.map(|r| maintain(r, judge("maintain"), now_ms)),
    };
    // maintain writes the row of every rule at its first evaluation, so no row means that no rule was evaluated.
    let evaluated = rows.alerts.iter().any(|r| r.alert != HEARTBEAT);
    let (firing, warnings) = firing(&rows.alerts);
    let migrates = rows.sessions.contains_key("migrate");
    let fired = (rows.alerts.as_slice(), migrates);
    let verdict = verdict(&lives, maintain_down, maintain_row, fired, now_ms);
    let cycle = rows.backup.cycle;
    let part = |n: Option<u64>| u32::try_from(n.unwrap_or(0)).unwrap_or(u32::MAX);
    let backup = maintain_row.and_then(|r| field::<Option<String>>(r, BACKUP_TARGET));
    let backup = backup.map(|target| BackupStatusDoc {
        target,
        last_ok_ms: rows.backup.last_ok.as_ref().map(|(at, _)| unix_ms(*at)),
        verify: VerifyCycle {
            cycle_done: part(cycle.map(|c| c.done)),
            cycle_total: part(cycle.map(|c| c.total)),
            last_failure_ms: rows.backup.last_failure.map(unix_ms),
        },
    });
    let doc = StatusDoc {
        format: StatusFormat::V1,
        bigbrotr: env!("CARGO_PKG_VERSION").to_owned(),
        as_of_ms: now_ms,
        verdict,
        setup,
        // No PostgreSQL row carries these yet (docs/spec/api.md#res-status).
        config_hash: None,
        config_applied: None,
        generated_current: None,
        schema: SchemaVersions {
            clickhouse: None,
            postgres: rows.postgres_schema.and_then(|v| u32::try_from(v).ok()),
        },
        collects: derived.collects,
        roles,
        seen: rows.seen.as_ref().map(|s| seen_doc(s, now_ms)),
        traffic: limits
            .transfer_per_month
            .map(|cap| traffic(transfer, cap, now_ms)),
        lag: Lag {
            admit_s: collect.as_ref().map(|c| c.lag.admit_s),
            epoch_s: Some(float(governor.epoch_ms) / 1000.0),
            chain_s: chain_p95(&rows.epochs),
            derived_s: collect.as_ref().map(|c| c.lag.derived_s),
            live_p95_s: collect.as_ref().map(|c| c.lag.live_p95_s),
        },
        disk: governor.guards().status(
            governor.tables_bytes,
            Volume {
                free: governor.disk_free,
                total: governor.volume_bytes,
            },
            rows.growth_per_day,
        ),
        memory: Memory {
            collect: collect.as_ref().map_or(
                MemoryUse {
                    used_bytes: None,
                    limit_bytes: limits.collect_memory,
                },
                |c| MemoryUse {
                    used_bytes: Some(c.memory.used_bytes),
                    limit_bytes: c.memory.limit_bytes,
                },
            ),
            // No role reads the cgroup of an engine yet.
            clickhouse: MemoryUse {
                used_bytes: None,
                limit_bytes: derived.split.clickhouse,
            },
            postgres: MemoryUse {
                used_bytes: None,
                limit_bytes: derived.split.postgres,
            },
        },
        backup,
        notify,
        heartbeat,
        alerts: evaluated.then_some(firing),
        alerts_ended: evaluated.then(|| ended(&rows.alerts, now_ms)),
        warnings: evaluated.then_some(warnings),
        pending: maintain_row
            .filter(|r| judged_now(r, now_ms))
            .and_then(|r| field(r, PENDING)),
        wrong_values,
    };
    Ok(View {
        doc,
        collect,
        epoch: rows.epochs.first().map(|b| b.epoch),
        marked_days: u64::try_from(rows.marked_days).unwrap_or(u64::MAX),
        governor,
        limits,
        transfer,
        growth_per_day: rows.growth_per_day,
        backup: rows.backup.clone(),
    })
}

/// The key `key` of the part `part` of `stages`; `None` when it is absent or holds another shape.
fn read_part<T: serde::de::DeserializeOwned>(
    stages: &serde_json::Value,
    part: &str,
    key: &str,
) -> Option<T> {
    serde_json::from_value(stages.get(part)?.get(key)?.clone()).ok()
}

fn instant(ms: i64) -> SystemTime {
    UNIX_EPOCH + Duration::from_millis(unsigned(ms))
}

/// The bytes of the month of `count` against `cap`, and when they reach it at the mean rate of the month so far
/// (docs/spec/flow.md#transfer): no instant when the month ends first, and none without a count.
fn traffic(count: Option<MonthCount>, cap: u64, now_ms: i64) -> Traffic {
    let used = count.map(|c| c.used);
    let today = Date::from_days(now_ms.div_euclid(86_400_000));
    let (from, until) = (today.month_start(), today.next_month());
    let elapsed = now_ms.saturating_sub(from.start_ms()).max(1);
    let reached = used.filter(|used| *used > 0).map(|used| {
        let ms = i128::from(elapsed) * i128::from(cap) / i128::from(used);
        i128::from(from.start_ms()) + ms
    });
    Traffic {
        month_bytes: used,
        cap_bytes: cap,
        cap_reached_ms: reached
            .filter(|at| *at < i128::from(until.start_ms()))
            .and_then(|at| i64::try_from(at).ok()),
    }
}

impl GovernorRow {
    /// The credit as a share of the cap; `None` when the cap is 0, so no share exists.
    pub(crate) fn credit_share(&self) -> Option<f64> {
        (self.cap > 0).then(|| (float(self.credit) / float(self.cap)).clamp(0.0, 1.0))
    }

    /// The four free-space thresholds of docs/spec/flow.md#disk, by the rule of the governor.
    pub(crate) fn guards(&self) -> Guards {
        disk::thresholds(self.disk_free_min_bytes)
    }
}

/// History work is left, judged on the fields of the document, so a reader of the document judges the same
/// (docs/spec/flow.md#status, "History work").
fn work_left(relays: &CollectRelays, governor: &GovernorDoc) -> bool {
    relays.history_done < relays.history || governor.wanted > 0
}

/// The values of the bottleneck rule, with `state` of collect: the credit of the row is collect's only while its part
/// is fresh.
fn inputs(
    c: &Collect,
    state: RoleState,
    g: &GovernorRow,
    limits: &Limits,
    work_left: bool,
) -> Inputs {
    Inputs {
        work_left,
        history_bytes_60s: c.stages.sockets.history_bytes_60s,
        bandwidth: limits.bandwidth,
        parts: g.parts,
        merges: g.merges,
        delayed: g.delayed,
        chain: g.chain,
        cold_bytes: c.stages.writer.cold_bytes,
        cold_quota: limits.cold_quota,
        fallback: u64::from(c.stages.dedupe.fallback),
        verify_busy: c.stages.admission.verify_busy_share,
        wanted: g.wanted,
        wanted_max: g.wanted_max,
        live_bytes: c.stages.permits.live_bytes,
        live_pool: limits.live_pool,
        history_bytes: c.stages.permits.history_bytes,
        credit: (state != RoleState::Stale).then_some(g.credit),
        hosts_holding: c.stages.hosts.holding,
    }
}

impl View {
    /// The inputs of the rule, when collect has a part.
    pub(crate) fn inputs(&self) -> Option<Inputs> {
        let c = self.collect.as_ref()?;
        let role = self.doc.roles.collect.as_ref()?;
        Some(inputs(
            c,
            role.state,
            &self.governor,
            &self.limits,
            work_left(&role.relays, &role.governor),
        ))
    }
}

/// `bigbrotr.status.relay/1`: the status row of one relay, as `status relay <relay>` prints it.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, JsonSchema)]
pub(crate) struct RelayDoc {
    pub(crate) format: RelayFormat,
    pub(crate) ok: bool,
    /// The canonical URL (URL rules v1).
    pub(crate) url: String,
    pub(crate) relay_id: i32,
    /// The last write of the row, Unix ms.
    pub(crate) at_ms: i64,
    /// The socket state: `probe`, `connected`, `backoff`, `refused` or `revisit`.
    pub(crate) socket: String,
    /// `nip77`, `paged` or `live`; null before a probe.
    pub(crate) class: Option<String>,
    pub(crate) attempts: i32,
    pub(crate) next_attempt_ms: Option<i64>,
    /// The text of the last error; it can hold bytes of the relay.
    pub(crate) last_error: Option<String>,
    pub(crate) live_rate: Option<f32>,
    /// The kinds of the last live subscription that the relay took: `kept`, `known`, `public` or `all`
    /// (docs/spec/collect.md#live-filter); null before the first.
    pub(crate) live_filter: Option<String>,
    pub(crate) bucket: Option<f32>,
    pub(crate) read_pause_ms: Option<i64>,
    pub(crate) credit_bytes: Option<i64>,
    pub(crate) served_today_bytes: Option<i64>,
    pub(crate) cold_bytes: Option<i64>,
    pub(crate) cold_per_relay_bytes: u64,
    /// The oldest receive time not acknowledged of a cold partition, Unix ms.
    pub(crate) pinned_ms: Option<i64>,
    pub(crate) wanted: Option<i32>,
    /// Counts by reject reason today.
    pub(crate) invalid: Option<serde_json::Value>,
    pub(crate) silence_closes: Option<i32>,
    /// The share of the bodies that live made new in the last 24 h and that no other relay gave
    /// (docs/spec/flow.md#seen-on-no-other); `null`: collect does not ask the relay, or the sample holds fewer than
    /// 1,000 ids.
    pub(crate) seen_on_no_other: Option<f32>,
    pub(crate) host: HostDoc,
    /// The spot checks of the day by result (`passed`, `failed`, `not_checkable`); null with none.
    pub(crate) spot_checks_today: Option<BTreeMap<String, u64>>,
    /// The relay refuses a filter with neither authors nor kinds; null before a probe.
    pub(crate) broad_filters_refused: Option<bool>,
    /// The newest `created_at` of the deepest window that the relay refuses; null with none.
    pub(crate) depth_limit: Option<i64>,
}

/// The new connections, the requests and the refusals of a relay and of its host, all roles and the CLI together,
/// against their limits (docs/spec/collect.md#limits).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[schemars(transform = every_key_required)]
pub(crate) struct HostDoc {
    /// The requests to the host on this UTC day, and the most in any minute.
    pub(crate) requests_today: i64,
    pub(crate) requests_per_minute_max: u32,
    /// The new connections to the relay in this UTC hour.
    pub(crate) relay_connections_hour: i64,
    pub(crate) relay_connections_hour_max: u64,
    pub(crate) host_connections_hour: i64,
    pub(crate) host_connections_hour_max: u32,
    pub(crate) refusals_today: i64,
    /// The end of the pause of the host; null when it is not paused.
    pub(crate) paused_until_ms: Option<i64>,
}

impl HostDoc {
    /// `relay`: the new connections of the relay in the hour of `now_ms`.
    fn of(host: &HostStatus, relay: i64, now_ms: i64) -> HostDoc {
        HostDoc {
            requests_today: host.requests_day,
            requests_per_minute_max: Budget::default().requests_per_minute
                + Budget::CENSUS.requests_per_minute,
            relay_connections_hour: relay,
            relay_connections_hour_max: u64::try_from(CONNECTIONS_PER_RELAY).unwrap_or(u64::MAX),
            host_connections_hour: host.conns_hour,
            host_connections_hour_max: HOST_PER_HOUR,
            refusals_today: host.refusals_day,
            paused_until_ms: host
                .refused_until
                .map(unix_ms)
                .filter(|until| *until > now_ms),
        }
    }
}

/// The spot checks of a `spot_checks_day` value, by claim and then by result, summed over the claims.
fn spot_checks(day: &serde_json::Value) -> BTreeMap<String, u64> {
    let mut sums = BTreeMap::new();
    let claims = day.as_object().into_iter().flatten();
    for (result, n) in claims.filter_map(|(_, r)| r.as_object()).flatten() {
        *sums.entry(result.clone()).or_default() += n.as_u64().unwrap_or(0);
    }
    sums
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub(crate) enum RelayFormat {
    #[serde(rename = "bigbrotr.status.relay/1")]
    V1,
}

impl RelayDoc {
    /// `cold_per_relay`: the quota of the file (`Collect::cold_per_relay`).
    pub(crate) fn of(url: &str, r: &RelayStatus, cold_per_relay: u64, host: HostDoc) -> RelayDoc {
        let t = &r.tick;
        RelayDoc {
            format: RelayFormat::V1,
            ok: true,
            url: url.to_owned(),
            relay_id: t.relay,
            at_ms: unix_ms(r.at),
            socket: t.socket.as_str().to_owned(),
            class: t.class.map(|c| c.as_str().to_owned()),
            attempts: t.attempts,
            next_attempt_ms: t.next_attempt.map(unix_ms),
            last_error: t.last_error.clone(),
            live_rate: t.live_rate,
            live_filter: t.live_filter.map(|f| f.as_str().to_owned()),
            bucket: t.bucket,
            read_pause_ms: t.read_pause_ms,
            credit_bytes: t.credit_bytes,
            served_today_bytes: t.served_today,
            cold_bytes: t.cold_bytes,
            cold_per_relay_bytes: cold_per_relay,
            pinned_ms: t.pinned,
            wanted: t.wanted,
            invalid: t.invalid.clone(),
            silence_closes: t.silence_closes,
            seen_on_no_other: t.seen_on_no_other,
            host,
            spot_checks_today: t.spot_checks_day.as_ref().map(spot_checks),
            broad_filters_refused: t.broad_filters_refused,
            depth_limit: t.depth_limit,
        }
    }
}

/// Why `status` printed no state.
pub(crate) enum Failed {
    Store(Error),
    /// The reason, and the role that writes the `governor` row: collect, or maintain where the file runs no collect.
    Unread(Unread, &'static str),
    /// The views gave no counts of the census.
    Counts(LookupError),
    NoRelay(String),
    /// A relay of the registry with no `relay_status` row of now: collect has not written it yet, or none is to run.
    NoRelayRow {
        url: String,
        collects: bool,
    },
    /// A relay that collect never reads: its URL, why, and the command that says more or changes it.
    NotRead(String, &'static str, String),
}

/// The view of the database of `postgres_url` at `now_ms`.
pub(crate) async fn view(
    postgres_url: &str,
    derived: &Derived,
    now_ms: i64,
) -> Result<View, Failed> {
    let mut c = Coordination::connect(postgres_url)
        .await
        .map_err(Failed::Store)?;
    let rows = read(&mut c, instant(now_ms)).await.map_err(Failed::Store)?;
    let writer = if derived.collects {
        "collect"
    } else {
        "maintain"
    };
    build(&rows, derived, now_ms).map_err(|why| Failed::Unread(why, writer))
}

/// The row of the relay of `url`. Only a URL of no relay is "not found": a relay with no row yet cannot answer, and
/// neither can one whose row an earlier file's collect left where none runs (`collects`).
async fn relay(
    postgres_url: &str,
    url: &RelayUrl,
    cold_per_relay: u64,
    collects: bool,
) -> Result<RelayDoc, Failed> {
    let c = Coordination::connect(postgres_url)
        .await
        .map_err(Failed::Store)?;
    let now_ms = crate::date::now_ms();
    match c.relay(url).await.map_err(Failed::Store)? {
        RelayLookup::Row(r) if collects => {
            let host = c.url_host(url, instant(now_ms)).await;
            // `None` is a host with no relay: this one left the registry between the two reads.
            let Some((counts, host)) = host.map_err(Failed::Store)? else {
                return Err(Failed::NoRelay(url.as_str().to_owned()));
            };
            let host = HostDoc::of(&host, counts.conns_hour.into(), now_ms);
            Ok(RelayDoc::of(url.as_str(), &r, cold_per_relay, host))
        }
        RelayLookup::NoRelay => {
            let waits = c.waits_for_validation(url).await.map_err(Failed::Store)?;
            Err(if waits {
                let why = "the census has not found a relay there yet, and collect asks it after that check";
                not_read(url, why, "relay check")
            } else {
                Failed::NoRelay(url.as_str().to_owned())
            })
        }
        RelayLookup::Row(_) | RelayLookup::NoRow => {
            let row = c.url_host(url, instant(now_ms)).await;
            let row = row.map_err(Failed::Store)?.map(|(row, _)| row);
            Err(match row.filter(|r| r.of(url).is_some()).map(|r| r.state) {
                Some(RelayState::Blocked) => {
                    not_read(url, "it is blocked by hand", "relay unblock")
                }
                Some(RelayState::Alias) => not_read(
                    url,
                    "it is another name of a relay that collect reads",
                    "relay show",
                ),
                Some(RelayState::Dormant) => not_read(
                    url,
                    "it is dormant: the census checks it, and collect asks it when it answers again",
                    "relay show",
                ),
                Some(RelayState::Active) | None => {
                    let url = url.as_str().to_owned();
                    Failed::NoRelayRow { url, collects }
                }
            })
        }
    }
}

/// `why` collect does not read the relay of `url`, and `bigbrotr <command> <url>` as the way forward.
fn not_read(url: &RelayUrl, why: &'static str, command: &str) -> Failed {
    let url = url.as_str();
    let fix = format!("bigbrotr {command} {}", bigbrotr_core::shell_word(url));
    Failed::NotRead(url.to_owned(), why, fix)
}

/// The relays out of live at the time of the view `v`. `only`: the URLs of an explicit `[collect] relays` list.
async fn out_of_live(
    postgres_url: &str,
    v: &View,
    only: Option<&BTreeSet<String>>,
) -> Result<relays::RelaysDoc, Failed> {
    let c = Coordination::connect(postgres_url)
        .await
        .map_err(Failed::Store)?;
    let now_ms = v.doc.as_of_ms;
    let rows = c
        .out_of_live(instant(now_ms))
        .await
        .map_err(Failed::Store)?;
    let collect = v.doc.roles.collect.as_ref();
    let collect = collect.map(|c| (c.state, c.heartbeat_age_s));
    let collects = v.doc.collects;
    Ok(relays::document(&rows, only, collects, collect, now_ms))
}

/// `bigbrotr health` with no role (docs/spec/cli.md#short-commands): exit 0 when the installation is ready; 1 with one
/// line on stderr when it is not, or when its rows cannot be read.
pub(crate) fn health(global: &Global, out: &Out) -> u8 {
    let ready = crate::postgres_url("health reads the status rows in PostgreSQL")
        .map_err(|failure| failure.print(out))
        .and_then(|pg| {
            let derived = crate::derived(global, out, "the installation has no verdict")?;
            Ok((pg, derived, crate::runtime(out)?))
        });
    let (pg, derived, runtime) = match ready {
        Ok(ready) => ready,
        Err(code) => return code,
    };
    match runtime.block_on(installation(&pg, &derived, crate::date::now_ms())) {
        Ok(()) => 0,
        Err(why) => {
            out.line(&format!("the installation is not ready: {why}"));
            1
        }
    }
}

/// Why the installation of `postgres_url` is not ready at `now_ms`, by the rule of the heartbeat: its verdict is neither
/// `ok` nor `warn` (docs/spec/flow.md#alerts).
async fn installation(postgres_url: &str, derived: &Derived, now_ms: i64) -> Result<(), String> {
    let view = view(postgres_url, derived, now_ms).await.map_err(|why| {
        let problem = why.failure().problem;
        format!("{}: {}", problem.title, problem.detail)
    })?;
    let verdict = view.doc.verdict;
    if matches!(verdict.state, VerdictState::Ok | VerdictState::Warn) {
        return Ok(());
    }
    let reason = verdict.reason.into_iter().chain(verdict.value);
    Err(reason.collect::<Vec<_>>().join(": "))
}

/// The time between two screens of `--watch`.
const WATCH: Duration = Duration::from_secs(2);

/// What a run of `status` reads again at each screen of `--watch`.
enum Source {
    /// The first screen and the parts that PostgreSQL alone gives, with the limits of the file.
    Rows {
        part: Part,
        limits: Box<(Config, Derived)>,
    },
    Relay {
        url: RelayUrl,
        cold_per_relay: u64,
        collects: bool,
    },
    /// The census counts, from both engines, with the canary pool of the file and what it turns on.
    Census {
        clickhouse: String,
        pools: Pools,
        outward: Outward,
    },
}

/// A part of the governor row, or the first screen.
#[derive(Clone, Copy)]
enum Part {
    First,
    Collect,
    History,
    Relays,
    Disk,
    Backup,
}

/// The document of one reading.
enum Reading {
    First(Box<StatusDoc>),
    Collect(Box<parts::CollectDoc>),
    History(Box<parts::HistoryDoc>),
    Relays(Box<relays::RelaysDoc>),
    Disk(Box<parts::DiskDoc>),
    Backup(Box<backup::BackupDoc>),
    Relay(Box<RelayDoc>),
    Census(Box<bigbrotr_census::status::CensusStatusDoc>),
}

impl Source {
    /// The arguments, the file and the environment, before any engine. `Err` is the exit code after the problem.
    fn of(part: Option<StatusPart>, global: &Global, out: &Out) -> Result<Source, u8> {
        let rows = |part| {
            let limits = crate::checked_file(global, out, "status has no limits to compare with")?;
            Ok(Source::Rows {
                part,
                limits: Box::new(limits),
            })
        };
        match part {
            None => rows(Part::First),
            Some(StatusPart::Collect) => rows(Part::Collect),
            Some(StatusPart::History) => rows(Part::History),
            Some(StatusPart::Relays) => rows(Part::Relays),
            Some(StatusPart::Disk) => rows(Part::Disk),
            Some(StatusPart::Backup) => rows(Part::Backup),
            Some(StatusPart::Census) => {
                let (config, _) =
                    crate::checked_file(global, out, "status census has no canary pool to show")?;
                let (clickhouse, _) = crate::engines(User::Reader, out)?;
                Ok(Source::Census {
                    clickhouse,
                    pools: crate::census::pools(&config),
                    outward: crate::census::outward(&config),
                })
            }
            Some(StatusPart::Relay { relay }) => {
                let url = crate::cli::relay_reference(&relay, out)?;
                // The quota of one relay is a part of the cold total of the file (docs/spec/flow.md#cold-quota).
                let derived = crate::derived(
                    global,
                    out,
                    "status relay has no cold quota to compare with",
                )?;
                Ok(Source::Relay {
                    url,
                    cold_per_relay: derived.collect.cold_per_relay,
                    collects: derived.collects,
                })
            }
        }
    }

    async fn read(&mut self, postgres_url: &str) -> Result<Reading, Failed> {
        match self {
            Source::Rows { part, limits } => {
                let (config, derived) = &**limits;
                let v = view(postgres_url, derived, crate::date::now_ms()).await?;
                Ok(match part {
                    Part::First => Reading::First(Box::new(v.doc)),
                    Part::Collect => Reading::Collect(Box::new(v.collect_part())),
                    Part::History => Reading::History(Box::new(v.history_part())),
                    Part::Relays => {
                        let only = match &config.relays {
                            Relays::Discovered => None,
                            Relays::Listed(urls) => {
                                Some(urls.iter().map(|u| u.as_str().to_owned()).collect())
                            }
                        };
                        out_of_live(postgres_url, &v, only.as_ref())
                            .await
                            .map(|doc| Reading::Relays(Box::new(doc)))?
                    }
                    Part::Disk => Reading::Disk(Box::new(v.disk_part(config.disk_free_min))),
                    Part::Backup => Reading::Backup(Box::new(v.backup_part())),
                })
            }
            Source::Relay {
                url,
                cold_per_relay,
                collects,
            } => relay(postgres_url, url, *cold_per_relay, *collects)
                .await
                .map(|doc| Reading::Relay(Box::new(doc))),
            Source::Census {
                clickhouse,
                pools,
                outward,
            } => crate::census::document(clickhouse, postgres_url, pools, *outward)
                .await
                .map(|doc| Reading::Census(Box::new(doc)))
                .map_err(|e| match e {
                    LookupError::Store(e) => Failed::Store(e),
                    e => Failed::Counts(e),
                }),
        }
    }
}

impl Reading {
    /// The document or its text; `again` puts it in the place of the last one. `Err` is the exit code of an output
    /// that ended.
    fn print(&self, out: &Out, again: bool) -> Result<u8, u8> {
        fn give<T: Serialize>(
            doc: &T,
            text: impl FnOnce(&Style) -> String,
            out: &Out,
            again: bool,
        ) -> Result<u8, u8> {
            if again {
                out.redraw(doc, text).map(|()| 0)
            } else {
                Ok(out.document(doc, text))
            }
        }
        match self {
            Reading::First(d) => give(d, |style| text::status(d, style), out, again),
            Reading::Collect(d) => give(d, |style| text::collect(d, style), out, again),
            Reading::History(d) => give(d, |style| text::history(d, style), out, again),
            Reading::Relays(d) => give(d, |style| text::relays_part(d, style), out, again),
            Reading::Disk(d) => give(d, |style| text::disk(d, style), out, again),
            Reading::Backup(d) => give(d, |style| text::backup_part(d, style), out, again),
            Reading::Relay(d) => give(d, |style| text::relay(d, style), out, again),
            Reading::Census(d) => give(
                d,
                |style| crate::render::census::status(d, style),
                out,
                again,
            ),
        }
    }
}

/// `bigbrotr status` and its parts: the configuration for the limits, `BIGBROTR_POSTGRES_URL` for the rows; only the
/// part of the census asks ClickHouse. `--watch` reads and prints again every 2 s until Ctrl-C: a reading that fails
/// after one that did not prints its problem, and the next one is tried.
pub(crate) fn command(args: StatusArgs, global: &Global, out: &Out) -> u8 {
    let ready = crate::postgres_url("status reads the status rows in PostgreSQL")
        .map_err(|failure| failure.print(out))
        .and_then(|pg| Source::of(args.part, global, out).map(|source| (pg, source)))
        .and_then(|(pg, source)| crate::runtime(out).map(|runtime| (pg, source, runtime)));
    let (pg, mut source, runtime) = match ready {
        Ok(ready) => ready,
        Err(code) => return code,
    };
    let screens = async {
        let mut printed = false;
        loop {
            match source.read(&pg).await {
                Ok(reading) => match reading.print(out, args.watch) {
                    Ok(0) if args.watch => printed = true,
                    Ok(code) | Err(code) => return code,
                },
                Err(failed) => {
                    let code = failed.print(out);
                    if !printed {
                        return code;
                    }
                }
            }
            tokio::time::sleep(WATCH).await;
        }
    };
    let ended = runtime.block_on(interrupt::until(interrupt::ctrl_c(), screens));
    // A name that the system resolver still looks up does not hold the end.
    runtime.shutdown_background();
    ended.unwrap_or(130)
}

impl Failed {
    /// The problem, and its exit code.
    fn print(&self, out: &Out) -> u8 {
        self.failure().print(out)
    }

    fn failure(&self) -> Failure {
        match self {
            Failed::Store(e) => Failure::store(e),
            Failed::Counts(e) => {
                Failure::internal("status census has no document".into(), e.to_string())
            }
            Failed::Unread(Unread::NoRow, writer) => Failure::unavailable(
                ProblemType::NoStatus,
                format!("{writer} has written no status row yet"),
                format!(
                    "the governor row appears at the first governor tick of {writer}, about 10 s after its start"
                ),
                text::start(writer).to_vec(),
            ),
            Failed::Unread(Unread::Store(key), writer) => status_row(
                "the store",
                writer,
                format!("stages.store has no {key}: the governor writes it with each row"),
            ),
            Failed::Unread(Unread::Collect(why), writer) => status_row(
                "collect",
                writer,
                format!("stages.collect: {}", crate::render::inert(why)),
            ),
            Failed::NoRelay(url) => Failure::not_found(
                Sought::Relay,
                "no relay has this URL".into(),
                format!(
                    "{}: no relay of the registry has this URL",
                    crate::render::inert(url)
                ),
                vec!["bigbrotr relay list".into()],
            ),
            Failed::NotRead(url, why, fix) => Failure::unavailable(
                ProblemType::NoStatus,
                "collect does not read this relay".into(),
                format!("{}: {why}", crate::render::inert(url)),
                vec![fix.clone()],
            ),
            Failed::NoRelayRow {
                url,
                collects: false,
            } => Failure::unavailable(
                ProblemType::NoStatus,
                "no collect runs, so this relay has no status".into(),
                format!(
                    "{}: every kind of the configuration is skip; the census measures the relay",
                    crate::render::inert(url)
                ),
                vec![format!(
                    "bigbrotr relay show {}",
                    shell_word(&crate::render::inert(url))
                )],
            ),
            Failed::NoRelayRow { url, .. } => Failure::unavailable(
                ProblemType::NoStatus,
                "collect has not written the status row of this relay yet".into(),
                format!(
                    "{}: the relay is in the registry, and collect has written no row for it yet",
                    crate::render::inert(url)
                ),
                vec!["docker compose up -d collect".into()],
            ),
        }
    }
}

/// A part of the governor row that no governor of this build writes: an older build, a crashed or foreign writer.
/// `part` as the title names it: `the store` or `collect`; `writer` is the role that writes the row.
fn status_row(part: &str, writer: &str, detail: String) -> Failure {
    Failure::new(
        Class::Runtime,
        ProblemType::StatusRow,
        format!("the part of {part} in the governor row cannot be read"),
        detail,
        vec![format!("docker compose logs {writer} --tail 50")],
    )
}

#[cfg(test)]
pub(crate) mod tests;
