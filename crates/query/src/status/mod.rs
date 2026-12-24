//! The status of the installation (docs/spec/flow.md#status, docs/spec/api.md#res-status): what the roles do now, read
//! from the status rows in PostgreSQL alone, so it answers with ClickHouse down and shows the last state after collect
//! stops. `read` takes the rows, `build` is pure over them, and the `View` holds the document `bigbrotr.status/1` and
//! what the parts of `bigbrotr status` and the alert rules read beside it.

pub mod stages;

use std::time::{Duration, SystemTime, UNIX_EPOCH};

use bigbrotr_core::doc::{
    AccessMode, Alert as AlertDoc, AlertSeverity, BackupStatus as BackupStatusDoc, CensusStatus,
    CollectRelays, CollectStatus, Delivery, EndedAlert, Governor as GovernorDoc, HistoryLeft, Lag,
    MaintainStatus, Memory, MemoryUse, RoleState, Roles, SchemaVersions, Seen, ServeStatus,
    SetupGap, SetupId, SetupState, StatusDoc, StatusFormat, Traffic, Verdict, VerdictState,
    VerifyCycle,
};
use bigbrotr_core::num::{float, whole};
use bigbrotr_core::time::Date;
use bigbrotr_core::unix_ms;
use bigbrotr_store::Error;
use bigbrotr_store::coordination::Coordination;
use bigbrotr_store::disk::{self, Guards, Volume};
use bigbrotr_store::governor::WANTED_MAX;
use bigbrotr_store::pg::rows::alert_state::{Alert, State as AlertState};
use bigbrotr_store::pg::rows::batch::Batch;
use bigbrotr_store::pg::rows::governor::{Governor, Live};
use bigbrotr_store::pg::rows::job::BackupStatus;
use bigbrotr_store::pg::rows::role_status::{Role, RoleStatus, State};
use bigbrotr_store::pg::rows::seen;
use bigbrotr_store::transfer::MonthCount;
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value, json};

use crate::{Query, ReadError};
use stages::{Collect, Inputs};

/// A collect whose tick is older than 3 ticks is `stale` (docs/spec/flow.md#status).
pub const STALE_MS: i64 = 30_000;
/// The epochs whose chain times give `lag.chain_s`.
const CHAIN_EPOCHS: u32 = 30;
/// `alerts_ended` holds the alerts that ended in this time.
const ENDED_MS: i64 = 86_400_000;

/// The rows that `status` reads, from one snapshot.
pub struct Rows {
    pub governor: Option<Governor>,
    /// The newest batch rows of collect, the highest epoch first.
    pub epochs: Vec<Batch>,
    pub marked_days: usize,
    /// The highest version of the PostgreSQL ledger; `None` with no row, or when the user may not read the ledger.
    pub postgres_schema: Option<i32>,
    /// The `role_status` row of each role but collect that ever ran.
    pub roles: Vec<RoleStatus>,
    /// The `alert_state` rows of the last tick of maintain.
    pub alerts: Vec<Alert>,
    /// The growth of the ClickHouse tables in the last 7 days, bytes a day (docs/spec/flow.md#growth).
    pub growth_per_day: Option<u64>,
    pub backup: BackupStatus,
    /// What collect has written since its first epoch.
    pub seen: Option<seen::Seen>,
}

/// SQLSTATE `insufficient_privilege`.
const NO_GRANT: &str = "42501";

/// Reads the rows from one committed state, so a document never mixes two ticks of collect. The ledger is read
/// apart: only `migrate` changes it, never a tick. `now` bounds the readings of the growth and the ends of the backups:
/// a later one comes from a clock that was ahead.
pub async fn read(c: &mut Coordination, now: SystemTime) -> Result<Rows, Error> {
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
pub const SETUP: &str = "setup";
/// The key of the kind of the backup target in the same `fields`: null with no target.
pub const BACKUP_TARGET: &str = "backup_target";
/// The key of the heavy migration whose rewrite has not ended, in the same `fields`.
pub const MIGRATION: &str = "migration";
/// The key of the removal that `keep` has announced, in the same `fields`.
pub const KEEP: &str = "keep";
/// The `alert_state` row of the last heartbeat request.
pub const HEARTBEAT: &str = "heartbeat";

/// The parts of the installation that are not set up, from those that are (docs/spec/deploy.md#setup-gaps): the one
/// list of `config check`, of the status row of maintain and of `status`. A gap never sets the verdict.
pub fn setup_gaps(backup: bool, notify: bool, heartbeat: bool) -> Vec<SetupGap> {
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
pub fn field<T: serde::de::DeserializeOwned>(row: &RoleStatus, key: &str) -> Option<T> {
    serde_json::from_value(row.fields.get(key)?.clone()).ok()
}

/// The state of a role that writes a `role_status` row, and the age of its heartbeat in seconds: `stale` after 3 ticks,
/// but not after a clean stop.
fn role_state(row: &RoleStatus, now_ms: i64) -> (RoleState, u64) {
    let age_ms = now_ms.saturating_sub(unix_ms(row.at)).max(0);
    let state = match row.state {
        State::Stopped => RoleState::Stopped,
        State::Running | State::Idle if age_ms > STALE_MS => RoleState::Stale,
        State::Running => RoleState::Running,
        State::Idle => RoleState::Idle,
    };
    (state, unsigned(age_ms / 1000))
}

fn census(row: &RoleStatus, now_ms: i64) -> CensusStatus {
    let (state, heartbeat_age_s) = role_state(row, now_ms);
    CensusStatus {
        state,
        since_ms: unix_ms(row.since),
        heartbeat_age_s,
        last_check_ms: field(row, "last_check_ms"),
        relays: field(row, "relays").unwrap_or_default(),
    }
}

/// `None` for a row without the fields that every tick of serve writes.
fn serve(row: &RoleStatus, now_ms: i64) -> Option<ServeStatus> {
    let (state, heartbeat_age_s) = role_state(row, now_ms);
    Some(ServeStatus {
        state,
        since_ms: unix_ms(row.since),
        heartbeat_age_s,
        listen: field(row, "listen")?,
        access_mode: field(row, "access_mode")?,
        requests: field(row, "requests")?,
    })
}

/// The `fields` that a tick of serve writes: the address and the access mode of its listener, and the requests since
/// its start.
pub fn serve_fields(listen: &str, access: AccessMode, requests: u64) -> Map<String, Value> {
    let fields = json!({"listen": listen, "access_mode": access, "requests": requests});
    fields.as_object().cloned().unwrap_or_default()
}

fn maintain(row: &RoleStatus, now_ms: i64) -> MaintainStatus {
    let (state, heartbeat_age_s) = role_state(row, now_ms);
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
fn firing(rules: &[Rule], rows: &[Alert]) -> (Vec<AlertDoc>, Vec<AlertDoc>) {
    let mut firing: Vec<(&Rule, AlertDoc)> = rows
        .iter()
        .filter(|w| w.state == AlertState::Firing)
        .filter_map(|w| {
            let rule = rules.iter().find(|r| r.name == w.alert)?;
            let doc = AlertDoc {
                name: rule.name.to_owned(),
                severity: severity(rule),
                since_ms: w.since.map_or(0, unix_ms),
                value: w.value.clone().unwrap_or_default(),
                fix: rule.fix_of(w),
                doc: rule.doc.clone(),
            };
            Some((rule, doc))
        })
        .collect();
    firing.sort_by_key(|(_, a)| (a.severity != AlertSeverity::Critical, a.since_ms));
    let (warnings, alerts): (Vec<_>, Vec<_>) = firing
        .into_iter()
        .partition(|(rule, _)| rule.severity == Severity::Warning);
    let docs = |list: Vec<(&Rule, AlertDoc)>| list.into_iter().map(|(_, a)| a).collect();
    (docs(alerts), docs(warnings))
}

fn severity(rule: &Rule) -> AlertSeverity {
    match rule.severity {
        Severity::Critical => AlertSeverity::Critical,
        Severity::Warn | Severity::Warning => AlertSeverity::Warn,
    }
}

/// The alerts of `rows` that ended in the last 24 hours, in the order of their ends.
fn ended(rules: &[Rule], rows: &[Alert], now_ms: i64) -> Vec<EndedAlert> {
    let mut ended: Vec<EndedAlert> = rows
        .iter()
        .filter(|w| w.state == AlertState::Resolved)
        .filter_map(|w| {
            let rule = rules.iter().find(|r| r.name == w.alert)?;
            let ended_ms = unix_ms(w.resolved_at?);
            let shown =
                rule.severity != Severity::Warning && now_ms.saturating_sub(ended_ms) <= ENDED_MS;
            shown.then(|| EndedAlert {
                name: rule.name.to_owned(),
                severity: severity(rule),
                since_ms: w.since.map_or(ended_ms, unix_ms),
                ended_ms,
            })
        })
        .collect();
    ended.sort_by_key(|a| a.ended_ms);
    ended
}

/// The verdict of docs/spec/flow.md#alerts at the time of the read: a stale role, then a maintain that collect found
/// down, then the rules that maintain left firing. With no rule evaluated it judges the roles alone. The way forward
/// is that of `RoleDown`; for collect it is the start of the role, as its line has it, because nothing is archived
/// until then.
fn judged(
    rules: &[Rule],
    roles: &Roles,
    maintain_down: bool,
    rows: &[Alert],
    firing: &[&AlertDoc],
) -> Verdict {
    let down = |fix: Vec<String>| Verdict {
        state: VerdictState::Fail,
        reason: Some(ROLE_DOWN.to_owned()),
        fix,
    };
    let states = [
        ("collect", roles.collect.as_ref().map(|r| r.state)),
        ("census", roles.census.as_ref().map(|r| r.state)),
        ("serve", roles.serve.as_ref().map(|r| r.state)),
        ("maintain", roles.maintain.as_ref().map(|r| r.state)),
    ];
    let stale = states.iter().find(|(_, s)| *s == Some(RoleState::Stale));
    if let Some((role, _)) = stale {
        return down(match *role {
            "collect" => start(role).to_vec(),
            role => role_fix(rules, role),
        });
    }
    if maintain_down {
        return down(role_fix(rules, "maintain"));
    }
    let mut verdict = verdict(rules, &rows.iter().collect::<Vec<_>>());
    // The fix of its line under `alerts`, which names the role of a `RoleDown`.
    if let Some(alert) = firing
        .iter()
        .find(|a| Some(&a.name) == verdict.reason.as_ref())
    {
        verdict.fix.clone_from(&alert.fix);
    }
    verdict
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
pub struct View {
    pub doc: StatusDoc,
    /// The part of collect as read; `None` when the row has none.
    pub collect: Option<Collect>,
    pub governor: GovernorRow,
    /// The newest epoch of collect: its number is the millisecond of its seal (docs/spec/flow.md#epoch-number).
    pub epoch: Option<i64>,
    pub marked_days: u64,
    pub limits: Limits,
    /// The transfer of the month as of the reading; `None` when the row holds no count.
    pub transfer: Option<MonthCount>,
    pub growth_per_day: Option<u64>,
    pub backup: BackupStatus,
}

/// The columns of the `governor` row that the parts and the alert rules read.
#[derive(Clone, Debug, PartialEq)]
pub struct GovernorRow {
    pub at_ms: i64,
    pub credit: u64,
    pub cap: u64,
    pub epoch_ms: u64,
    pub parts: Option<f64>,
    pub merges: Option<f64>,
    pub chain: Option<f64>,
    /// Delayed inserts in the last governor tick, from `stages.store.delayed_inserts`; `None` when the key is absent:
    /// the first tick of a governor and a tick that could not read the counter measured nothing
    /// (docs/spec/flow.md#status).
    pub delayed: Option<u64>,
    /// Rejected inserts in the last governor tick, from `stages.store.rejected_inserts`; `None` when the key is absent,
    /// as for `delayed`.
    pub rejected: Option<u64>,
    /// The limit of the epoch transaction of the writer of collect, from `stages.store.commit_limit_ms`; `None` when
    /// the key is absent (no transaction yet, or a governor with no writer) or holds no whole number of ms
    /// (docs/spec/flow.md#commit-limit).
    pub commit_limit_ms: Option<u64>,
    pub disk_free: u64,
    pub wanted: u64,
    /// The bound on `wanted` of the last governor tick, from `stages.store.wanted_max`: collect takes it from its
    /// PostgreSQL share (docs/spec/flow.md#wanted-share). A row with no such key: `governor::WANTED_MAX`.
    pub wanted_max: u64,
    /// `none`, `history` or `collection`.
    pub guard: String,
    /// The reason of the governor's last change.
    pub reason: String,
    pub tables_bytes: u64,
    pub volume_bytes: u64,
    /// `disk_free_min` of the last governor tick, the one source of the disk thresholds (`guards`): the file gives
    /// `"auto"` only its floor.
    pub disk_free_min_bytes: u64,
    /// What the governor adds to the sizes when it knows it; each `None` when the row does not hold it.
    pub credit_zero_since_ms: Option<i64>,
    pub largest_partition: Option<PartitionBytes>,
    pub most_parts: Option<PartitionName>,
    pub months: Option<MonthsRow>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct PartitionName {
    pub table: String,
    /// The name of the partition.
    pub partition: String,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct PartitionBytes {
    pub table: String,
    /// The name of the partition.
    pub partition: String,
    /// The size of the partition on the disk, in bytes.
    pub bytes: u64,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct MonthBytes {
    /// `YYYY-MM`, or `before 2020`.
    pub month: String,
    /// The bytes of its events.
    pub events_bytes: u64,
    /// The bytes of its sightings.
    pub sightings_bytes: u64,
}

/// The months of the `store` part of the governor row, as the governor writes them.
#[derive(Clone, Debug, PartialEq, Eq, Deserialize)]
pub struct MonthsRow {
    pub count: u64,
    pub events_bytes: u64,
    pub sightings_bytes: u64,
    pub oldest: Vec<MonthBytes>,
}

/// What the file gives `status`: the limits that the rule and the text compare with, in bytes, and the alert rules.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Limits {
    /// Bytes a second; `None` for no limit.
    pub bandwidth: Option<u64>,
    pub live_pool: u64,
    pub cold_quota: u64,
    /// Bytes a calendar month; `None` for no limit.
    pub transfer_per_month: Option<u64>,
    /// The global pace of new connections, a second.
    pub new_connections_per_second: usize,
    pub collect_memory: u64,
    pub clickhouse_memory: u64,
    pub postgres_memory: u64,
    /// The file stores some kind, so a collect is to run.
    pub collects: bool,
    /// The alert rules of maintain, in the order in which one of two firing rules is the reason of the verdict.
    pub rules: &'static [Rule],
}

/// One line of the first screen of `bigbrotr status` (docs/spec/cli.md#status). The command writes the words once, for
/// itself and for the status page.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct ScreenLine {
    /// `collect`; empty for a line that goes on with the one before.
    pub label: String,
    /// The word of the state of a role.
    pub state: Option<String>,
    /// The facts, in groups that a terminal starts on a line of their own.
    pub groups: Vec<Vec<String>>,
    /// The commands that lead on.
    pub fix: Vec<String>,
}

// docs/spec/flow.md#alerts, "Severity and verdict".
/// How a rule wakes a person and sets the verdict.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Severity {
    /// The record or a role is at risk now: the verdict is `fail`.
    Critical,
    /// The installation works, and a person must act soon: the verdict is `warn`.
    Warn,
    /// A warning: it shows in `status` and on the status page, wakes nobody, and makes the verdict `warn`.
    Warning,
}

impl Severity {
    /// The word of `alert_state.severity` and of a notification: a warning is `warn`, as for the verdict.
    pub fn word(self) -> &'static str {
        match self {
            Severity::Critical => "critical",
            Severity::Warn | Severity::Warning => "warn",
        }
    }
}

/// What `status` says of an alert rule; its condition is of maintain, which writes the rows of `alert_state`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Rule {
    pub name: &'static str,
    pub severity: Severity,
    /// The commands of its fix; those of `RoleDown` hold `<role>`.
    pub fix: Vec<String>,
    /// The link to its section of the alerts page.
    pub doc: String,
}

impl Rule {
    /// The fix of its firing row: that of `RoleDown` names the role that its value names first.
    fn fix_of(&self, row: &Alert) -> Vec<String> {
        let role = row.value.as_deref().and_then(|v| v.split(' ').next());
        match role.filter(|_| self.name == ROLE_DOWN) {
            Some(role) => self.fix.iter().map(|c| c.replace("<role>", role)).collect(),
            None => self.fix.clone(),
        }
    }
}

/// The rule of a role that is down.
const ROLE_DOWN: &str = "RoleDown";

/// The commands of the fix of `RoleDown` for `role`.
fn role_fix(rules: &[Rule], role: &str) -> Vec<String> {
    let down = rules.iter().find(|r| r.name == ROLE_DOWN);
    let fix = down.map(|r| r.fix.as_slice()).unwrap_or_default();
    fix.iter().map(|c| c.replace("<role>", role)).collect()
}

/// The verdict of the firing rows (docs/spec/flow.md#alerts, "Severity and verdict"), in the order of `rules`.
pub fn verdict(rules: &[Rule], rows: &[&Alert]) -> Verdict {
    let fires = |r: &&Rule| {
        rows.iter()
            .any(|w| w.state == AlertState::Firing && w.alert == r.name)
    };
    let firing: Vec<&Rule> = rules.iter().filter(fires).collect();
    let first = firing
        .iter()
        .find(|r| r.severity == Severity::Critical)
        .or_else(|| firing.first());
    match first {
        None => Verdict {
            state: VerdictState::Ok,
            reason: None,
            fix: Vec::new(),
        },
        Some(r) => Verdict {
            state: if r.severity == Severity::Critical {
                VerdictState::Fail
            } else {
                VerdictState::Warn
            },
            reason: Some(r.name.to_owned()),
            fix: r.fix.clone(),
        },
    }
}

/// The commands that start `role`.
pub fn start(role: &str) -> [String; 1] {
    [format!("docker compose up -d {role}")]
}

/// Why no view: the rows hold no state of collect that a reader can trust.
#[derive(Debug, PartialEq)]
pub enum Unread {
    /// No governor has written its row yet.
    NoRow,
    /// `stages.collect` does not parse, or holds values that no collect gives.
    Collect(String),
    /// `stages.store` lacks a size that the governor writes with each row: an older build, a crashed or foreign writer.
    Store(&'static str),
}

/// The view of the rows of `c` at `now_ms`.
pub async fn view(c: &mut Coordination, limits: &Limits, now_ms: i64) -> Result<View, ReadError> {
    let rows = read(c, instant(now_ms)).await?;
    build(&rows, limits, now_ms).map_err(|why| ReadError::Status {
        why,
        writer: limits.writer(),
    })
}

impl Query {
    /// `bigbrotr.status/1` (docs/spec/api.md#res-status) from PostgreSQL alone, so it needs no `Query` and answers with
    /// ClickHouse down. The keys of the configuration are null: the caller that reads the install folder fills them.
    pub async fn status(
        c: &mut Coordination,
        limits: &Limits,
        now: SystemTime,
    ) -> Result<StatusDoc, ReadError> {
        Ok(view(c, limits, unix_ms(now)).await?.doc)
    }
}

impl Limits {
    /// The role that writes the `governor` row: collect, or maintain where the file runs no collect.
    pub fn writer(&self) -> &'static str {
        if self.collects { "collect" } else { "maintain" }
    }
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

/// The document and the view of `rows` at `now_ms`, with the `limits` of the file.
pub fn build(rows: &Rows, limits: &Limits, now_ms: i64) -> Result<View, Unread> {
    let g = rows.governor.as_ref().ok_or(Unread::NoRow)?;
    // Where collect does not run, a part in the row is of a collect that an earlier file ran.
    let part = g.stages.get("collect").filter(|_| limits.collects);
    let collect = match part {
        None => None,
        Some(part) => {
            let c: Collect =
                serde_json::from_value(part.clone()).map_err(|e| Unread::Collect(e.to_string()))?;
            if let Some(why) = c.contradiction() {
                return Err(Unread::Collect(why));
            }
            Some(c)
        }
    };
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
    let governor_doc = GovernorDoc {
        credit_share: governor.credit_share(),
        parts_max: governor
            .parts
            .map(|p| u32::try_from(whole(p)).unwrap_or(u32::MAX)),
        merge_pool_share: governor.merges,
        wanted: governor.wanted,
        delayed_inserts: governor.delayed,
    };
    let role = collect.as_ref().map(|c| {
        let age_ms = now_ms.saturating_sub(c.at_ms).max(0);
        // A collect that ended at the guard leaves `closed` in its row.
        let state = if age_ms > STALE_MS {
            RoleState::Stale
        } else if g.live == Live::Closed {
            RoleState::Paused
        } else {
            RoleState::Running
        };
        let left = work_left(&c.relays, &governor_doc);
        let bottleneck = inputs(c, state, &governor, limits, left).bottleneck();
        CollectStatus {
            state,
            since_ms: c.since_ms,
            heartbeat_age_s: unsigned(age_ms / 1000),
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
    let stale = role.as_ref().is_some_and(|r| r.state == RoleState::Stale);
    // What collect says of maintain is as old as its part: a stale collect says nothing of now.
    let maintain_down = !stale && collect.as_ref().is_some_and(|c| c.maintain.down.is_some());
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
        census: own(Role::Census).map(|r| census(r, now_ms)),
        serve: own(Role::Serve).and_then(|r| serve(r, now_ms)),
        maintain: maintain_row.map(|r| maintain(r, now_ms)),
    };
    // maintain writes the row of every rule at its first evaluation, so no row means that no rule was evaluated.
    let evaluated = rows.alerts.iter().any(|r| r.alert != HEARTBEAT);
    let (firing, warnings) = firing(limits.rules, &rows.alerts);
    let every: Vec<&AlertDoc> = firing.iter().chain(&warnings).collect();
    let verdict = judged(limits.rules, &roles, maintain_down, &rows.alerts, &every);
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
        collects: limits.collects,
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
                limit_bytes: limits.clickhouse_memory,
            },
            postgres: MemoryUse {
                used_bytes: None,
                limit_bytes: limits.postgres_memory,
            },
        },
        backup,
        notify,
        heartbeat,
        alerts: evaluated.then_some(firing),
        alerts_ended: evaluated.then(|| ended(limits.rules, &rows.alerts, now_ms)),
        warnings: evaluated.then_some(warnings),
    };
    Ok(View {
        doc,
        collect,
        epoch: rows.epochs.first().map(|b| b.epoch),
        marked_days: u64::try_from(rows.marked_days).unwrap_or(u64::MAX),
        governor,
        limits: *limits,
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
    pub fn credit_share(&self) -> Option<f64> {
        (self.cap > 0).then(|| (float(self.credit) / float(self.cap)).clamp(0.0, 1.0))
    }

    /// The four free-space thresholds of docs/spec/flow.md#disk, by the rule of the governor.
    pub fn guards(&self) -> Guards {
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
    pub fn inputs(&self) -> Option<Inputs> {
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
