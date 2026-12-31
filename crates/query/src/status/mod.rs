//! The status of the installation (docs/spec/flow.md#status, docs/spec/api.md#res-status): what the roles do now, read
//! from the status rows in PostgreSQL alone, so it answers with ClickHouse down and shows the last state after collect
//! stops. `read` takes the rows, `build` judges them with the free space of now, and the `View` holds the document
//! `bigbrotr.status/1` and what the parts of `bigbrotr status` and the alert rules read beside it.

mod hours;
pub mod roles;
pub mod stages;

use std::time::{Duration, SystemTime, UNIX_EPOCH};

use bigbrotr_core::doc::{
    AccessMode, Alert as AlertDoc, AlertSeverity, BackupStatus as BackupStatusDoc, CensusStatus,
    CollectRelays, CollectStatus, Delivery, EndedAlert, FailedTable, FailedWhy,
    Governor as GovernorDoc, HistoryLeft, Imported, IndexStep, Lag, Link, MaintainStatus, Memory,
    MemoryLimit, MemoryUse, MissingWord, NetworkPace, RoleState, Roles, SchemaVersions, Seen,
    ServeStatus, SetupGap, SetupId, SetupState, Sightings, StatusDoc, StatusFormat, TextIndexStop,
    Traffic, Verdict, VerdictState, VerifyCycle, failed_first,
};
use bigbrotr_core::num::{disk_sizes, float, whole};
use bigbrotr_core::path::Kept;
use bigbrotr_core::service::{self, Service};
use bigbrotr_core::time::age;
use bigbrotr_core::unix_ms;
use bigbrotr_core::url;
use bigbrotr_store::Error;
pub use bigbrotr_store::applied::STALE_MS;
use bigbrotr_store::applied::{Applied, File};
use bigbrotr_store::coordination::{Coordination, Ledger};
use bigbrotr_store::disk::{self, Guards, TableSize, Volume};
use bigbrotr_store::lookup::Relays;
use bigbrotr_store::ops::apply_steps;
use bigbrotr_store::pg::rows::alert_state::{self, Alert, State as AlertState};
use bigbrotr_store::pg::rows::batch::Batch;
use bigbrotr_store::pg::rows::governor::{Governor, Live};
use bigbrotr_store::pg::rows::job::{self, BackupStatus};
use bigbrotr_store::pg::rows::role_status::{REMOVAL, Role, RoleStatus, Sessions, State};
use bigbrotr_store::pg::rows::seen;
use bigbrotr_store::transfer::MonthCount;
use bigbrotr_store::writer::{Lane, Lanes};
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value, json};

use crate::search::TEXT_INDEX;
use crate::{Query, ReadError};
pub use roles::PRUNE;
pub(crate) use roles::runs;
use roles::{
    CAUSES, COLLECT, COLLECTION_PAUSED, Life, MAINTAIN, ROLE_DOWN, ROLE_LATE, RoleRow, down_fix,
    of_part,
};
use stages::{Collect, Cut, Inputs, LIVE_LAG_S, Limit, at_bandwidth};

/// The roles that the file of an installation runs (`runs`) and whose process does not live, by the sessions of one read.
/// While a `migrate` lives they wait for it.
pub fn not_running(rows: &Rows, runs: Runs) -> Vec<Service> {
    let lives = |name: &str| rows.sessions.live.contains_key(name);
    let roles = [
        Service::Collect,
        Service::Census,
        Service::Maintain,
        Service::Serve,
    ];
    roles
        .into_iter()
        .filter(|role| runs.collect || *role != Service::Collect)
        .filter(|role| runs.census || *role != Service::Census)
        .filter(|role| !lives(role.name()) && !lives("migrate"))
        .collect()
}

/// The epochs whose chain times give `lag.chain_s`.
const CHAIN_EPOCHS: u32 = 30;
/// `alerts_ended` holds the alerts that ended in this time.
const ENDED_MS: i64 = 86_400_000;

/// The rows that `status` reads, from one snapshot.
pub struct Rows {
    pub governor: Option<Governor>,
    /// The newest batch rows of collect, the highest epoch first.
    pub epochs: Vec<Batch>,
    /// What the PostgreSQL ledger says; nothing when the user may not read it.
    pub ledger: Ledger,
    /// The `role_status` row of each role but collect that ever ran.
    pub roles: Vec<RoleStatus>,
    /// The roles whose process lives.
    pub sessions: Sessions,
    /// The oldest epoch of each lane of collect that is not acknowledged: its number is the ms of its seal.
    pub open_epoch: Lanes<Option<i64>>,
    /// The `alert_state` rows as the last tick of maintain left them.
    pub alerts: Vec<Alert>,
    /// The growth of the ClickHouse tables in the last 7 days, bytes a day (docs/spec/flow.md#growth).
    pub growth_per_day: Option<u64>,
    pub backup: BackupStatus,
    /// What collect has written since its first epoch.
    pub seen: Option<seen::Seen>,
    /// The events that the record has got: those of `seen` and of the imports.
    pub stored: Option<u64>,
    /// What the census learned of the path of the network.
    pub path: Kept,
}

/// SQLSTATE `insufficient_privilege`.
const NO_GRANT: &str = "42501";

/// Reads the rows from one committed state, so a document never mixes two ticks of collect. The ledger is read
/// apart: only `migrate` changes it, never a tick. `now` bounds the readings of the growth and the ends of the backups:
/// a later one comes from a clock that was ahead.
pub async fn read(c: &mut Coordination, now: SystemTime) -> Result<Rows, Error> {
    let s = c.snapshot(CHAIN_EPOCHS).await?;
    let ledger = match c.postgres_ledger().await {
        Ok(v) => v,
        // A user without the grant on the ledger reads the rows of the roles: the version is not read, never 0.
        Err(Error::Postgres { source, .. })
            if source
                .as_db_error()
                .is_some_and(|d| d.code().code() == NO_GRANT) =>
        {
            Ledger::default()
        }
        Err(e) => return Err(e),
    };
    Ok(Rows {
        governor: s.governor,
        epochs: s.epochs,
        ledger,
        roles: s.roles,
        sessions: s.sessions,
        open_epoch: s.open_epoch,
        alerts: c.alerts().await?,
        growth_per_day: c.growth_per_day(now).await?,
        backup: c.backup_status(now).await?,
        seen: s.seen,
        stored: s.stored,
        path: Kept::at(s.path, unix_ms(now)),
    })
}

/// One day.
const DAY_MS: i64 = 86_400_000;

/// `seen` of the first screen at `now_ms`: the days are those of the reader. `has_relays`: the installation records which
/// relay gave an event.
fn seen_doc(s: &seen::Seen, has_relays: bool, now_ms: i64) -> Seen {
    let today = now_ms.div_euclid(DAY_MS);
    // each new event came from a relay, so none beside events is a relay that nobody wrote down
    let is_known = has_relays && (s.relays > 0 || s.events == 0);
    Seen {
        events: unsigned(s.events),
        relays: is_known.then(|| u32::try_from(s.relays).unwrap_or(0)),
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
/// The key of `roles.maintain.waiting` in the fields of the status row of maintain.
pub const WAITING: &str = "waiting";
/// The key of `roles.maintain.waits_for_space` in the fields of the status row of maintain.
pub const WAITS_FOR_SPACE: &str = "waits_for_space";
/// The key of `roles.maintain.counting` in the fields of the status row of maintain.
pub const COUNTING: &str = "counting";
/// The key of `roles.maintain.failed` in the fields of the status row of maintain.
pub const FAILED: &str = "failed";
/// The field with the refetches.
pub const REFETCH: &str = "refetch";
/// The key of the removal that `keep` has announced, in the same `fields`.
pub const KEEP: &str = "keep";
/// The key of the state of the ranking, in the same `fields`: null with no seeds.
pub const RANK: &str = "rank";
/// The key of the last tick that evaluated the rules, Unix ms, and of the conditions that hold and have not fired their
/// rule, in the same `fields`.
pub const EVALUATED: &str = "evaluated_ms";
pub const PENDING: &str = "pending";
/// Whether maintain waits for the schema lock with no `migrate` announced, so it evaluates nothing, in the same `fields`.
pub const WAITS: &str = "waits_for_lock";
/// The `alert_state` row of the last heartbeat request.
pub const HEARTBEAT: &str = "heartbeat";

/// The parts of the installation that are not set up, from those that are (docs/spec/deploy.md#setup-gaps): the one
/// list of `config check`, of the status row of maintain and of `status`. A gap never sets the verdict.
pub fn setup_gaps(backup: bool, notify: bool, heartbeat: bool, ranking: bool) -> Vec<SetupGap> {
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
        (!ranking).then(|| {
            let fix = [
                "set [rank] seeds in bigbrotr.toml, for example your own key: the ranking takes 1/8 of memory",
                "bigbrotr config check",
                "bigbrotr config env",
                "docker compose up -d",
            ];
            gap(
                SetupId::Ranking,
                SetupState::Off,
                fix.map(str::to_owned).to_vec(),
            )
        }),
    ]
    .into_iter()
    .flatten()
    .collect()
}

/// The key `key` of the `fields` of a role; `None` when the role wrote none, or another shape (an older build).
pub fn field<T: serde::de::DeserializeOwned>(row: &RoleStatus, key: &str) -> Option<T> {
    serde_json::from_value(row.fields.get(key)?.clone()).ok()
}

/// The words of a stop of the text index, for `status`, for its page and for the alert.
pub fn index_stopped(stop: &TextIndexStop) -> String {
    let step = match stop.step {
        IndexStep::Insert => "an insert",
        IndexStep::Merge => "a merge",
        IndexStep::Build => "its build",
    };
    format!("text index stopped: not enough memory for {step}")
}

/// The state of `role`: `own` is the one that it wrote. One that does not tick is late for as long as its process
/// lives, also when that is long enough to be down: a start does nothing for it.
fn state_of(role: Option<&RoleRow>, own: RoleState) -> RoleState {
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
    (state_of(role, own), unsigned(age_ms / 1000))
}

/// The part of the census in the document; `role`: the census as the rules judge it.
pub fn census(row: &RoleStatus, role: Option<&RoleRow>, now_ms: i64) -> CensusStatus {
    let (state, heartbeat_age_s) = role_state(row, role, now_ms);
    CensusStatus {
        state,
        config_applied: None,
        since_ms: unix_ms(row.since),
        heartbeat_age_s,
        last_check_ms: field(row, "last_check_ms"),
        last_round_ms: field(row, roles::LAST_ROUND),
        clock_offset_s: field(row, "clock_offset_s"),
        relays: field(row, "relays").unwrap_or_default(),
    }
}

/// `None` for a row without the fields that every tick of serve writes.
fn serve(row: &RoleStatus, role: Option<&RoleRow>, now_ms: i64) -> Option<ServeStatus> {
    let (state, heartbeat_age_s) = role_state(row, role, now_ms);
    Some(ServeStatus {
        state,
        config_applied: None,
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

fn maintain(
    row: &RoleStatus,
    role: Option<&RoleRow>,
    sessions: &Sessions,
    now_ms: i64,
) -> MaintainStatus {
    let (state, heartbeat_age_s) = role_state(row, role, now_ms);
    MaintainStatus {
        state,
        config_applied: None,
        since_ms: unix_ms(row.since),
        heartbeat_age_s,
        next: field(row, "next").unwrap_or_default(),
        keep: field(row, KEEP),
        text_index: field(row, TEXT_INDEX),
        rank: field(row, RANK),
        migration: field(row, MIGRATION),
        waiting: field(row, WAITING).unwrap_or_default(),
        waits_for_space: field(row, WAITS_FOR_SPACE),
        counting: field(row, COUNTING).unwrap_or_default(),
        failed: field(row, FAILED),
        statistics_held_by: sessions
            .live
            .contains_key(REMOVAL)
            .then(|| PRUNE.to_owned()),
        refetch: field(row, REFETCH),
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
                severity: severity(w),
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

fn severity(row: &Alert) -> AlertSeverity {
    match row.severity {
        alert_state::Severity::Critical => AlertSeverity::Critical,
        alert_state::Severity::Warn => AlertSeverity::Warn,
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

/// maintain started in the last 3 ticks, and has evaluated no rule since.
fn starts(maintain: &RoleStatus, now_ms: i64) -> bool {
    let since = unix_ms(maintain.since);
    (0..=STALE_MS).contains(&now_ms.saturating_sub(since))
        && field::<i64>(maintain, EVALUATED).is_none_or(|at| at < since)
}

/// The roles have just started: `value` says what comes.
fn starting(value: String) -> Verdict {
    Verdict {
        state: VerdictState::Starting,
        reason: None,
        value: Some(value),
        fix: Vec::new(),
    }
}

/// maintain has just started, and the first rules come.
fn first_check() -> Verdict {
    starting("the first check comes in the first 30 s".to_owned())
}

/// `4.1 GB free, live stops below 41 GB`: the value of `CollectionPaused`. `left`: the free space above which the guard
/// is left.
pub fn paused_value(free: u64, guards: Guards) -> String {
    let (what, limit) = if free < guards.collection {
        ("stops below", guards.collection)
    } else {
        let left = guards.collection.saturating_add(guards.resume);
        ("starts again above", left)
    };
    let [free, limit] = disk_sizes(free, limit);
    format!("{free} free, live {what} {limit}")
}

/// The verdict of docs/spec/flow.md#alerts at the time of the read, on the roles `lives`: a disk below the collection
/// guard (`full`), then a rule of an engine that maintain left firing, which are the cause of the rest (`CAUSES`); a
/// role that is down; another critical rule that maintain left firing; `starting` while the first `governor` row of
/// `comes` is on its way, as nothing says yet that all is well; a role that is late; `unknown` when no rule was
/// evaluated in the last 3 ticks, because no rule that fires then means nothing, and `starting` when the roles have
/// just started; the other rules. `migrates`: a `migrate` lives.
fn judged(
    rules: &[Rule],
    (full, comes): (Option<String>, Option<Service>),
    lives: &[RoleRow],
    maintain: Option<&RoleStatus>,
    (rows, migrates): (&[Alert], bool),
    now_ms: i64,
) -> Verdict {
    if let Some(value) = full {
        let rule = rules.iter().find(|r| r.name == COLLECTION_PAUSED);
        return Verdict {
            state: VerdictState::Fail,
            reason: Some(COLLECTION_PAUSED.to_owned()),
            value: Some(value),
            fix: rule.map(|r| r.fix.clone()).unwrap_or_default(),
        };
    }
    let fired = verdict(rules, &rows.iter().collect::<Vec<_>>());
    let maintain = maintain.filter(|r| r.state != State::Stopped);
    if maintain.is_some_and(|r| judged_now(r, now_ms))
        && fired.reason.as_deref().is_some_and(|r| CAUSES.contains(&r))
    {
        return fired;
    }
    if let Some(value) = roles::roles_down(lives) {
        // The roles wait for a `migrate` that lives, and a start of one waits too.
        if migrates {
            return Verdict {
                state: VerdictState::Fail,
                reason: Some(ROLE_DOWN.to_owned()),
                value: Some(format!("{value}: the roles wait for migrate")),
                fix: vec![Service::Migrate.log()],
            };
        }
        let mut fix = down_fix(&value);
        // An `up` that was cut short: beside the role that is down the others are stopped, and a start of that one alone
        // could take the release before (docs/spec/deploy.md#cut-short).
        let ended = |r: &RoleRow| r.stopped || (r.life() == Life::Down && !r.alive);
        let gone = |s: &Service| lives.iter().any(|r| r.role == s.name() && ended(r));
        let gone: Vec<Service> = Service::ALL.into_iter().filter(gone).collect();
        if gone.len() == lives.len() {
            fix.retain(|f| service::only_reads(f));
            fix.insert(0, service::start(&gone));
        }
        return Verdict {
            state: VerdictState::Fail,
            reason: Some(ROLE_DOWN.to_owned()),
            fix,
            value: Some(value),
        };
    }
    if maintain.is_some() && fired.state == VerdictState::Fail {
        return fired;
    }
    if let Some(writer) = comes {
        let most = age(unsigned(roles::FIRST_TICK_MS));
        let name = writer.name();
        return starting(format!(
            "the first numbers of {name} come in the first {most}"
        ));
    }
    if let Some(value) = roles::roles_late(lives) {
        return Verdict {
            state: VerdictState::Warn,
            reason: Some(ROLE_LATE.to_owned()),
            fix: late_fix(rules, &value),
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
                fix: vec![Service::Collect.start()],
            };
        }
        Some(r) if judged_now(r, now_ms) => {
            let failed: Vec<FailedTable> = field(r, FAILED).unwrap_or_default();
            return match failed_first(&failed) {
                // The rule comes only when it lasts: until then a try can end it, but all is not well.
                Some((named, first)) if fired.state == VerdictState::Ok => Verdict {
                    value: Some(format!(
                        "{named} failed: {}; {}",
                        first.reason,
                        first.next_try(now_ms)
                    )),
                    ..fired
                },
                _ => fired,
            };
        }
        Some(r) if field(r, WAITS) == Some(true) => (
            "maintain waits for the schema lock, which PostgreSQL has not given".to_owned(),
            Service::Postgres.log(),
        ),
        Some(r) if starts(r, now_ms) => return first_check(),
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
            Service::Maintain.log(),
        ),
        // It has no row yet, and collect started in the last 3 ticks: Compose starts both at once.
        None if lives
            .iter()
            .any(|r| r.role == MAINTAIN && r.no_row && r.age_ms <= STALE_MS) =>
        {
            return first_check();
        }
        // Each other role that is stopped too: one command starts them all.
        None => {
            let stopped = |s: &Service| lives.iter().any(|r| r.stopped && r.role == s.name());
            let gone = Service::ALL.into_iter();
            let gone = gone.filter(|s| *s == Service::Maintain || stopped(s));
            let gone: Vec<Service> = gone.collect();
            (do_not_run(&gone), service::start(&gone))
        }
    };
    Verdict {
        state: VerdictState::Unknown,
        reason: None,
        value: Some(value),
        fix: vec![fix],
    }
}

/// `maintain does not run`, `collect, census and maintain do not run`.
fn do_not_run(services: &[Service]) -> String {
    let names: Vec<&str> = services.iter().map(|s| s.name()).collect();
    match names.split_last() {
        Some((last, rest)) if !rest.is_empty() => {
            format!("{} and {last} do not run", rest.join(", "))
        }
        _ => format!("{} does not run", names.join("")),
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
#[derive(Clone, Debug)]
pub struct View {
    pub doc: StatusDoc,
    /// The part of collect as read; `None` when the row has none.
    pub collect: Option<Collect>,
    /// `None` while the first row is on its way.
    pub governor: Option<GovernorRow>,
    /// The newest epoch of collect: its number is the millisecond of its seal (docs/spec/flow.md#epoch-number).
    pub epoch: Option<i64>,
    pub limits: Limits,
    /// The transfer of the month as of the reading; `None` when the row holds no count.
    pub transfer: Option<MonthCount>,
    pub growth_per_day: Option<u64>,
    pub backup: BackupStatus,
}

impl View {
    /// Adds whether each role of `rows` runs `file` (docs/spec/config.md#reload). `None`: outside an install folder.
    pub fn compare(mut self, file: Option<File>, rows: &Rows) -> View {
        let doc = &mut self.doc;
        let Some(file) = file else { return self };
        doc.config_hash = file.hash;
        if file.error.is_some() {
            doc.config_error = file.error;
            doc.config_fix = Some(vec!["bigbrotr config check".to_owned()]);
            return self;
        }
        let Some(now) = file.installed else {
            return self;
        };
        let applied = Applied::of(&now, rows.governor.as_ref(), &rows.roles, doc.as_of_ms);
        if let Some(role) = &mut doc.roles.collect {
            role.config_applied = applied.collect;
        }
        if let Some(role) = &mut doc.roles.census {
            role.config_applied = applied.census;
        }
        if let Some(role) = &mut doc.roles.serve {
            role.config_applied = applied.serve;
        }
        if let Some(role) = &mut doc.roles.maintain {
            role.config_applied = applied.maintain;
        }
        doc.config_applied = applied.all();
        let left = applied
            .not_applied()
            .into_iter()
            .map(str::to_owned)
            .collect();
        doc.not_applied = doc.config_applied.map(|_| left);
        doc.generated_current = Some(now.current);
        let left = doc.config_applied == Some(false) || !now.current;
        doc.config_fix = Some(if left { apply_steps() } else { Vec::new() });
        self
    }
}

/// The columns of the `governor` row that the parts and the alert rules read.
#[derive(Clone, Debug, PartialEq)]
pub struct GovernorRow {
    pub at_ms: i64,
    pub credit: u64,
    pub cap: u64,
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
    pub disk: Volume,
    /// When `disk` was read, Unix ms: now, or the last governor tick.
    pub disk_ms: i64,
    /// The ids that wait for a body: those in the memory of collect and the rows of `refetch`.
    pub wanted: u64,
    /// The most that this memory held at the last governor tick, from `stages.store.wanted_max`, with the rows of
    /// `refetch` (docs/spec/flow.md#history-memory); 0 when the row does not say.
    pub wanted_max: u64,
    /// `none`, `history` or `collection`.
    pub guard: String,
    /// The reason of the governor's last change.
    pub reason: String,
    pub tables_bytes: u64,
    /// `disk_free_min` of the last governor tick, the one source of the disk thresholds (`guards`): the file gives
    /// `"auto"` only its floor.
    pub disk_free_min_bytes: u64,
    /// The engine refusal is off on a disk under `disk_free_min` (docs/spec/flow.md#disk).
    pub refusal_off: bool,
    /// What the governor adds to the sizes when it knows it; each `None` when the row does not hold it.
    pub credit_zero_since_ms: Option<i64>,
    /// What lowered the credit last, while it is below its cap (docs/spec/flow.md#credit-cut).
    pub credit_cut: Option<Cut>,
    pub largest_partition: Option<PartitionBytes>,
    pub most_parts: Option<PartitionName>,
    pub months: Option<MonthsRow>,
    /// The largest first.
    pub tables: Option<Vec<TableSize>>,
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
#[derive(Clone, Debug)]
pub struct Limits {
    /// Bytes a second; `None` for no limit.
    pub bandwidth: Option<u64>,
    /// Bytes a calendar month; `None` for no limit.
    pub transfer_per_month: Option<u64>,
    /// The global pace of new connections, a second.
    pub new_connections_per_second: u32,
    pub collect_memory: u64,
    pub clickhouse_memory: u64,
    pub postgres_memory: u64,
    /// The file names a relay and stores some kind, so a collect is to run.
    pub collects: bool,
    /// The file names a relay to check, or one to send the ranking to, so a census is to run.
    pub runs_census: bool,
    /// The file stores a kind that history asks for: an ephemeral one comes live only.
    pub asks_history: bool,
    /// The file has a sighting written for each event (`provenance`).
    pub records_relays: bool,
    /// The relays that the census measures.
    pub relays: Relays,
    /// The networks that it dials.
    pub networks: Vec<url::Network>,
    /// Reads the file system of the data folder: a row on a full disk is of the time before. `None` in a process that
    /// does not see it.
    pub disk: fn() -> Option<Volume>,
    /// The alert rules of maintain, in the order in which one of two firing rules is the reason of the verdict.
    pub rules: &'static [Rule],
}

/// The roles that the file of an installation runs; `maintain` and `serve` always do.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Runs {
    pub collect: bool,
    pub census: bool,
    /// The census has a relay to check.
    pub measures: bool,
}

impl Runs {
    pub const EVERY: Runs = Runs {
        collect: true,
        census: true,
        measures: true,
    };
}

impl Limits {
    pub fn runs(&self) -> Runs {
        let none = matches!(&self.relays, Relays::List(list) if list.is_empty());
        Runs {
            collect: self.collects,
            census: self.runs_census,
            measures: !none,
        }
    }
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
    /// The commands of its fix; those of `RoleDown` and `RoleLate` hold `<role>`.
    pub fix: Vec<String>,
    /// The link to its section of the alerts page.
    pub doc: String,
}

impl Rule {
    /// The fix of its firing row: that of a rule of the roles names the role that its value names first, that of a rule on
    /// relays the relay, a `BackupLate` of a proof has its own one, since a new backup does not prove one, and a
    /// `StatisticFailed` or a `DiscoveryFailed` names the disk only when it has no room.
    pub fn fix_of(&self, row: &Alert) -> Vec<String> {
        match &row.value {
            Some(value) if self.name == ROLE_DOWN => down_fix(value),
            Some(value) if self.name == ROLE_LATE => late_fix(std::slice::from_ref(self), value),
            Some(value) if self.name == "BackupLate" && value.contains("proof") => {
                vec!["bigbrotr status backup".to_owned()]
            }
            // more space helps a run that lacks space alone
            Some(value)
                if ["StatisticFailed", "DiscoveryFailed"].contains(&self.name)
                    && !is_of_space(value) =>
            {
                let fix = self.fix.iter().filter(|c| !c.contains("status disk"));
                fix.cloned().collect()
            }
            Some(value) => match relay_of(value) {
                Some(relay) => {
                    let named = |c: &String| c.replace("<url>", &relay.to_string());
                    self.fix.iter().map(named).collect()
                }
                None => self.fix.clone(),
            },
            None => self.fix.clone(),
        }
    }
}

/// Whether the failure that the value of such an alert gives is for want of space.
fn is_of_space(value: &str) -> bool {
    (FailedWhy::Space.reason()).is_some_and(|reason| value.contains(reason))
}

/// The number of the relay that the value of an alert names first, 45 of `relay.example.com (relay 45) down`; the
/// commands take it in place of a URL.
pub fn relay_of(value: &str) -> Option<u32> {
    let (_, number) = value.split_once("relay ")?;
    let number = number.split(|c: char| !c.is_ascii_digit()).next()?;
    number.parse().ok()
}

/// The verdict of the firing rows (docs/spec/flow.md#alerts, "Severity and verdict"), in the order of `rules`.
pub fn verdict(rules: &[Rule], rows: &[&Alert]) -> Verdict {
    let fires = |r| {
        let is_of = |w: &&&Alert, r: &Rule| w.state == AlertState::Firing && w.alert == r.name;
        Some((r, *rows.iter().find(|w| is_of(w, r))?))
    };
    let firing: Vec<(&Rule, &Alert)> = rules.iter().filter_map(fires).collect();
    let critical = |w: &Alert| w.severity == alert_state::Severity::Critical;
    let first = firing
        .iter()
        .find(|(_, w)| critical(w))
        .or_else(|| firing.first());
    match first {
        None => Verdict::ok(),
        Some((r, w)) => Verdict {
            state: if critical(w) {
                VerdictState::Fail
            } else {
                VerdictState::Warn
            },
            reason: Some(r.name.to_owned()),
            value: w.value.clone(),
            fix: r.fix_of(w),
        },
    }
}

/// The fix of `RoleLate` with the value `value`: the log is that of the role that it names first.
fn late_fix(rules: &[Rule], value: &str) -> Vec<String> {
    let first = value.split(", ").next().and_then(of_part);
    let role = first.map_or("<role>", |(role, _)| role.name());
    let rule = rules.iter().find(|r| r.name == ROLE_LATE);
    let fix = rule.map(|r| r.fix.as_slice()).unwrap_or_default();
    fix.iter().map(|c| c.replace("<role>", role)).collect()
}

/// Why no view: the rows hold no state of collect that a reader can trust.
#[derive(Debug, PartialEq)]
pub enum Unread {
    /// No governor has written its row, and the first one is not on its way (`roles::first_row_comes`).
    NoRow,
    /// `stages.collect` does not parse.
    Collect(String),
    /// `stages.store` lacks a size that the governor writes with each row: an older build, a crashed or foreign writer.
    Store(&'static str),
}

/// The rows of `c` at `now_ms` and their view, with the relays counted by their word of this time.
pub async fn view(
    c: &mut Coordination,
    limits: &Limits,
    now_ms: i64,
) -> Result<(View, Rows), ReadError> {
    let rows = read(c, instant(now_ms)).await?;
    let mut view = build(&rows, limits, now_ms).map_err(|why| ReadError::Status {
        why,
        writer: limits.writer(),
    })?;
    if let Some(census) = &mut view.doc.roles.census
        && let Some(words) = c
            .relay_words(&limits.relays, &limits.networks, instant(now_ms))
            .await?
    {
        let whole = |n: u64| Some(u32::try_from(n).unwrap_or(u32::MAX));
        let of = &mut census.relays;
        (of.up, of.down) = (whole(words.up), whole(words.down));
        (of.unknown, of.refusing) = (whole(words.unknown), whole(words.refusing));
    }
    view.doc.imported = c.last_import().await?.map(|i| Imported {
        import_id: i.run,
        source: i.source,
        started_ms: i.started_ms,
        ended_ms: i.ended.map(unix_ms),
        events: i.events,
        ok: i.ok,
    });
    Ok((view, rows))
}

impl Query {
    /// `bigbrotr.status/1` (docs/spec/api.md#res-status) from PostgreSQL alone, so it needs no `Query` and answers with
    /// ClickHouse down. The keys of the configuration are null: the caller that reads the install folder fills them.
    pub async fn status(
        c: &mut Coordination,
        limits: &Limits,
        now: SystemTime,
    ) -> Result<StatusDoc, ReadError> {
        Ok(view(c, limits, unix_ms(now)).await?.0.doc)
    }
}

impl Limits {
    /// The role that writes the `governor` row: collect, or maintain where the file runs no collect.
    pub fn writer(&self) -> Service {
        if self.collects {
            Service::Collect
        } else {
            Service::Maintain
        }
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

/// The longer of two times, of those that are known.
fn longer(a: Option<f64>, b: Option<f64>) -> Option<f64> {
    a.into_iter().chain(b).reduce(f64::max)
}

/// What collect wrote of itself into the `governor` row.
pub fn collect_part(g: &Governor) -> Result<Option<Collect>, Unread> {
    let part = g.stages.get("collect").cloned();
    part.map(|part| serde_json::from_value(part).map_err(|e| Unread::Collect(e.to_string())))
        .transpose()
}

/// The state of collect, the age of its last tick, and what holds it: a stage while it is late, or `PRUNE`. And
/// `CollectStatus::auth_clock_off_s`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct CollectNow {
    pub state: RoleState,
    pub heartbeat_age_s: u64,
    pub held_by: Option<String>,
    pub auth_clock_off_s: Option<i64>,
}

/// `role`: collect as the rules judge it; `live`: whether the row lets it read live.
pub fn collect_now(c: &Collect, role: Option<&RoleRow>, live: Live, now_ms: i64) -> CollectNow {
    // A collect that ended at the guard leaves `closed` in its row.
    let own = if c.stopped {
        RoleState::Stopped
    } else if live == Live::Closed || role.is_some_and(RoleRow::waits) {
        RoleState::Paused
    } else {
        RoleState::Running
    };
    CollectNow {
        state: state_of(role, own),
        heartbeat_age_s: unsigned(now_ms.saturating_sub(c.at_ms) / 1000),
        held_by: role.and_then(|r| r.held_by).map(str::to_owned),
        auth_clock_off_s: c.auth_clock_off_s,
    }
}

/// The columns of the row `g` at `now_ms`, with the disk of now where this process sees it.
fn governor_row(g: &Governor, limits: &Limits, now_ms: i64) -> Result<GovernorRow, Unread> {
    let store = |key: &str| {
        g.stages
            .get("store")
            .and_then(|s| s.get(key))
            .and_then(serde_json::Value::as_u64)
    };
    let size = |key: &'static str| store(key).ok_or(Unread::Store(key));
    let row = Volume {
        free: unsigned(g.disk_free),
        total: size("volume_bytes")?,
    };
    let at_ms = unix_ms(g.at);
    let old = now_ms.saturating_sub(at_ms) > STALE_MS;
    // The row is of the disk of ClickHouse, which can be another one: the fuller of the two, but not one of an old row.
    let (disk, disk_ms) = match (limits.disk)() {
        Some(own) if old || own.free <= row.free => (own, now_ms),
        _ => (row, at_ms),
    };
    Ok(GovernorRow {
        at_ms,
        credit: unsigned(g.credit),
        cap: unsigned(g.cap),
        parts: g.p.map(f64::from),
        merges: g.m.map(f64::from),
        chain: g.l.map(f64::from),
        delayed: store("delayed_inserts"),
        rejected: store("rejected_inserts"),
        commit_limit_ms: store("commit_limit_ms"),
        disk,
        disk_ms,
        wanted: unsigned(g.wanted),
        wanted_max: store("wanted_max").unwrap_or(0),
        guard: g.guard.as_str().to_owned(),
        reason: g.reason.clone(),
        tables_bytes: size("tables_bytes")?,
        disk_free_min_bytes: size("disk_free_min_bytes")?,
        refusal_off: read_part(&g.stages, "store", "refusal_off").unwrap_or(false),
        credit_zero_since_ms: read_part(&g.stages, "store", "credit_zero_since_ms"),
        credit_cut: read_part(&g.stages, "store", "credit_cut"),
        largest_partition: read_part(&g.stages, "store", "largest_partition"),
        most_parts: read_part(&g.stages, "store", "most_parts"),
        months: read_part(&g.stages, "store", "months"),
        tables: read_part(&g.stages, "store", "tables"),
    })
}

/// The document and the view of `rows` at `now_ms`, with the `limits` of the file. Before the first `governor` row there
/// is one only while that row is on its way.
pub fn build(rows: &Rows, limits: &Limits, now_ms: i64) -> Result<View, Unread> {
    let g = rows.governor.as_ref();
    let first = Some(limits.writer()).filter(|w| roles::first_row_comes(rows, *w, now_ms));
    if g.is_none() && first.is_none() {
        return Err(Unread::NoRow);
    }
    // Where collect does not run, a part in the row is of a collect that an earlier file ran.
    let part = g.filter(|_| limits.collects).map(collect_part);
    let mut collect = part.transpose()?.flatten();
    // A job of maintain writes the row too, with no part of a collect that has not ticked yet.
    let comes = first.filter(|_| g.is_none() || limits.collects && collect.is_none());
    let wrong_values = collect.as_mut().map(Collect::mend);
    let governor = g.map(|g| governor_row(g, limits, now_ms)).transpose()?;
    let transfer = g
        .and_then(|g| g.stages.get("transfer"))
        .and_then(|t| serde_json::from_value::<MonthCount>(t.clone()).ok())
        .map(|count| count.at(instant(now_ms)));
    let lives = roles::roles(rows, limits.runs(), collect.as_ref(), now_ms);
    let judge = |name: &str| lives.iter().find(|r| r.role == name);
    // A chain that stands still ends no epoch, so the times of the epochs before it say nothing of now: the age of its
    // own epoch does. The epoch of a process that is gone has nothing to tell: its role is down, or the next process is
    // about to end it, before its first tick.
    let session = rows.sessions.live.get(COLLECT).copied().flatten();
    let starts_ms = session
        .map(unix_ms)
        .filter(|s| collect.as_ref().is_none_or(|c| c.at_ms < *s));
    let stands = rows
        .open_epoch
        .live
        .filter(|_| judge(COLLECT).is_some_and(|r| r.alive))
        .filter(|epoch| starts_ms.is_none_or(|start| *epoch >= start))
        .map(|epoch| float(unsigned(now_ms.saturating_sub(epoch))) / 1000.0)
        .filter(|age_s| *age_s > LIVE_LAG_S);
    let measured = collect.as_ref().map(Collect::measured);
    let lag = Lag {
        admit_s: measured.and_then(|lag| lag.admit_s),
        epoch_s: Some(Lane::Live.epoch().as_secs_f64()),
        chain_s: longer(chain_p95(&rows.epochs), stands),
        derived_s: measured.and_then(|lag| lag.derived_s),
        live_p95_s: measured.and_then(|lag| longer(lag.live_p95_s, stands)),
    };
    let row = g.zip(governor.as_ref()).zip(collect.as_ref());
    let role = row.map(|((g, governor), c)| {
        let CollectNow {
            state,
            heartbeat_age_s,
            held_by,
            auth_clock_off_s,
        } = collect_now(c, judge("collect"), g.live, now_ms);
        let governor_doc = GovernorDoc {
            credit_share: governor.credit_share(),
            parts_max: governor
                .parts
                .map(|p| u32::try_from(whole(p)).unwrap_or(u32::MAX)),
            merge_pool_share: governor.merges,
            wanted: governor.wanted,
            delayed_inserts: governor.delayed,
        };
        let left = work_left(&c.relays, &governor_doc);
        let of_file = (limits, transfer, now_ms);
        let rule = inputs(c, state, governor, &lag, of_file, left);
        CollectStatus {
            state,
            config_applied: None,
            since_ms: c.since_ms,
            heartbeat_age_s,
            held_by,
            relays: c.relays,
            ingest: c.ingest,
            governor: governor_doc,
            history: history(&c.history, &rule),
            bottleneck: rule.bottleneck().as_str().to_owned(),
            auth_clock_off_s,
        }
    });
    let own = |role: Role| rows.roles.iter().find(|r| r.role == role);
    let maintain_row = own(Role::Maintain);
    let mut setup: Option<Vec<SetupGap>> = maintain_row.and_then(|r| field(r, SETUP));
    let refused = rows.backup.refused.as_ref();
    if let (Some(gaps), Some(refused)) = (&mut setup, refused.filter(|r| r.by == job::BACKUP_RUN))
        && gaps.iter().all(|g| g.id != SetupId::Backup)
    {
        // Each daily backup is refused until a person acts, so this installation makes none.
        let fix = refused.fix.clone();
        let (id, state) = (SetupId::Backup, SetupState::Off);
        gaps.insert(0, SetupGap { id, state, fix });
    }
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
        census: own(Role::Census)
            .filter(|_| limits.runs_census || rows.sessions.live.contains_key("census"))
            .map(|r| census(r, judge("census"), now_ms)),
        serve: own(Role::Serve).and_then(|r| serve(r, judge("serve"), now_ms)),
        maintain: maintain_row.map(|r| maintain(r, judge("maintain"), &rows.sessions, now_ms)),
    };
    // maintain writes the row of every rule at its first evaluation, so no row means that no rule was evaluated.
    let evaluated = rows.alerts.iter().any(|r| r.alert != HEARTBEAT);
    let (firing, warnings) = firing(limits.rules, &rows.alerts);
    let migrates = rows.sessions.live.contains_key("migrate");
    let fired = (rows.alerts.as_slice(), migrates);
    let full = governor
        .as_ref()
        .filter(|_| limits.collects)
        .and_then(|governor| {
            let guards = governor.guards();
            let free = governor.free_now(now_ms)?;
            (free < guards.collection).then(|| paused_value(free, guards))
        });
    let verdict = judged(
        limits.rules,
        (full, comes),
        &lives,
        maintain_row,
        fired,
        now_ms,
    );
    let cycle = rows.backup.cycle.as_ref();
    let part = |n: Option<u64>| u32::try_from(n.unwrap_or(0)).unwrap_or(u32::MAX);
    let backup = maintain_row.and_then(|r| field::<Option<String>>(r, BACKUP_TARGET));
    let backup = backup.map(|target| BackupStatusDoc {
        target,
        last_ok_ms: rows.backup.last_ok.as_ref().map(|(at, _)| unix_ms(*at)),
        verify: VerifyCycle {
            cycle_done: part(cycle.map(|c| c.done)),
            cycle_total: part(cycle.map(|c| c.total)),
            last_failure_ms: rows.backup.last_failure.map(unix_ms),
            last_proven_ms: cycle.and_then(job::Cycle::proven_ms),
            unproven: part(cycle.map(|c| c.unproven)),
        },
    });
    let doc = StatusDoc {
        format: StatusFormat::V1,
        bigbrotr: env!("CARGO_PKG_VERSION").to_owned(),
        as_of_ms: now_ms,
        verdict,
        setup,
        // `View::compare` fills them.
        config_hash: None,
        config_error: None,
        config_applied: None,
        not_applied: None,
        generated_current: None,
        config_fix: None,
        schema: SchemaVersions {
            postgres: rows.ledger.version.and_then(|v| u32::try_from(v).ok()),
        },
        collects: limits.collects,
        runs_census: limits.runs_census,
        roles,
        stored: rows.stored,
        seen: rows
            .seen
            .as_ref()
            .map(|s| seen_doc(s, limits.records_relays, now_ms)),
        // It is in ClickHouse, which the rows are not: the surface that prints it reads it.
        sightings: Sightings::none(MissingWord::NotRead),
        // `view` fills it: no rule judges it.
        imported: None,
        // In ClickHouse too.
        prune: None,
        traffic: limits.transfer_per_month.map(|cap| traffic(transfer, cap)),
        network: NetworkPace::of(rows.path, limits.new_connections_per_second),
        lag,
        disk: governor.as_ref().map(|governor| {
            let (guards, tables) = (governor.guards(), governor.tables_bytes);
            guards.status(tables, governor.disk, rows.growth_per_day)
        }),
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
            clickhouse: MemoryLimit {
                limit_bytes: limits.clickhouse_memory,
            },
            postgres: MemoryLimit {
                limit_bytes: limits.postgres_memory,
            },
        },
        backup,
        notify,
        heartbeat,
        alerts: evaluated.then_some(firing),
        alerts_ended: evaluated.then(|| ended(limits.rules, &rows.alerts, now_ms)),
        warnings: evaluated.then_some(warnings),
        pending: maintain_row
            .filter(|r| judged_now(r, now_ms))
            .and_then(|r| field(r, PENDING)),
        wrong_values,
        links: Link::to("/v1/status").into(),
    };
    Ok(View {
        doc,
        collect,
        epoch: rows.epochs.first().map(|b| b.epoch),
        governor,
        limits: limits.clone(),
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

/// The bytes of the month of `count` against `cap` (docs/spec/flow.md#transfer).
fn traffic(count: Option<MonthCount>, cap: u64) -> Traffic {
    Traffic {
        month_bytes: count.map(|c| c.used),
        cap_bytes: cap,
        cap_reached: count.is_some_and(|c| c.is_used(cap)),
    }
}

impl GovernorRow {
    /// The credit as a share of the cap; `None` when the cap is 0, so no share exists.
    pub fn credit_share(&self) -> Option<f64> {
        (self.cap > 0).then(|| (float(self.credit) / float(self.cap)).clamp(0.0, 1.0))
    }

    /// The free space at `now_ms`; `None` when nobody read it in the last 3 ticks.
    pub fn free_now(&self, now_ms: i64) -> Option<u64> {
        (now_ms.saturating_sub(self.disk_ms) <= STALE_MS).then_some(self.disk.free)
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
    lag: &Lag,
    (limits, transfer, now_ms): (&Limits, Option<MonthCount>, i64),
    work_left: bool,
) -> Inputs {
    let waits = transfer
        .zip(limits.transfer_per_month)
        .is_some_and(|(count, cap)| count.waits(cap, instant(now_ms)));
    let stops = [
        (Limit::Disk, g.guard != "none"),
        (Limit::Transfer, waits),
        (Limit::Memory, c.history.memory_hold),
    ];
    Inputs {
        work_left,
        history_bytes_60s: c.stages.sockets.history_bytes_60s,
        bandwidth: limits.bandwidth,
        parts: g.parts,
        merges: g.merges,
        delayed: g.delayed,
        chain: g.chain,
        live_chain_s: lag.chain_s,
        live_late: stages::above(lag.live_p95_s, LIVE_LAG_S),
        cold_holds: c.stages.writer.cold_holds,
        waiting: u64::from(c.stages.dedupe.waiting),
        verify_busy: c.stages.admission.verify_busy_share,
        wanted: g.wanted,
        wanted_max: g.wanted_max,
        live_bytes: c.stages.permits.live_bytes,
        live_pool: c.sizes.live_pool_bytes,
        history_bytes: c.stages.permits.history_bytes,
        credit: (state != RoleState::Stale).then_some(g.credit),
        credit_cap: g.cap,
        credit_cut: g.credit_cut,
        stopped: stops
            .into_iter()
            .find_map(|(limit, holds)| holds.then_some(limit)),
        waits: c.history.waits,
    }
}

/// What the document says of history: the part of collect, what holds it, and the end that this limit gives.
fn history(h: &stages::History, rule: &Inputs) -> HistoryLeft {
    let held_by = rule.held_by();
    // The pace of the last 24 h says nothing of the time that a full disk takes.
    let limit = held_by.filter(|l| *l != Limit::Disk).map(|l| {
        // One slow minute in an hour at `bandwidth` changes no end.
        let at_bandwidth = at_bandwidth(whole(h.bytes_per_s_1h * 60.0), rule.bandwidth);
        if at_bandwidth { Limit::Bandwidth } else { l }
    });
    let (days, end) = limit
        .zip(h.ends.as_ref())
        .and_then(|(limit, ends)| {
            if limit.is_shared() {
                return Some((ends.all_days, limit.as_str().to_owned()));
            }
            ends.slowest.as_ref().map(|s| (s.days, s.host.clone()))
        })
        .unzip();
    HistoryLeft {
        received_events: h.received.map(|r| r.events),
        received_bytes: h.received.map(|r| r.bytes),
        bytes_per_s_1h: h.bytes_per_s_1h,
        reached: h.reached.clone(),
        held_by: held_by.map(|l| l.as_str().to_owned()),
        waits: h.waits,
        days_left: days.map(|d| u32::try_from(whole(d)).unwrap_or(u32::MAX)),
        end,
        present: h.present.clone(),
    }
}

impl View {
    /// The row of the governor, for what is made of it alone; while the first one comes, the error that says so.
    pub fn row(&self) -> Result<&GovernorRow, ReadError> {
        let (why, writer) = (Unread::NoRow, self.limits.writer());
        let row = self.governor.as_ref();
        row.ok_or(ReadError::Status { why, writer })
    }

    /// The inputs of the rule, when collect has a part.
    pub fn inputs(&self) -> Option<Inputs> {
        let c = self.collect.as_ref()?;
        let role = self.doc.roles.collect.as_ref()?;
        Some(inputs(
            c,
            role.state,
            self.governor.as_ref()?,
            &self.doc.lag,
            (&self.limits, self.transfer, self.doc.as_of_ms),
            work_left(&role.relays, &role.governor),
        ))
    }
}
