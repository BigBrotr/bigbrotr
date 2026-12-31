//! The judgement of the roles from their status rows and their sessions (docs/spec/flow.md#alerts, #late-role): the one
//! that `status`, the page and the rules `RoleDown` and `RoleLate` of maintain share.

use std::time::SystemTime;

use bigbrotr_core::service::{self, Service};
use bigbrotr_core::time::age;
use bigbrotr_core::unix_ms;
use bigbrotr_store::applied::STALE_MS;
use bigbrotr_store::pg::rows::alert_state::{Alert, State as AlertState};
use bigbrotr_store::pg::rows::role_status::{
    PRUNE_PAUSE, RESTARTS_MS, Role, RoleStatus, Sessions, State,
};

use super::stages::Collect;
use super::{Rows, Runs, field};

/// `RoleDown`: more starts of one role after a run with no clean stop than this in `RESTARTS_MS` (start values).
pub const RESTARTS: usize = 3;
/// `RoleDown` for a role whose process lives and gives no tick for this long. A guard, not a measure (start value): a
/// healthy role ends a tick in seconds, and while an engine that holds it has its own alert (`EngineDown`) no time makes
/// it down, so after this time the process hangs and a restart costs less than more waiting.
pub const LATE_MS: i64 = 600_000;
/// `RoleDown` for a role with no row this long after the start of collect (start value): each role starts with it, and
/// its first tick is about 10 s after its start. The first `governor` row of its writer has the same time.
pub(crate) const FIRST_TICK_MS: i64 = 120_000;
/// The word of a value that names a role whose process lives: its fix follows from it.
const LATE: &str = " late ";
/// What holds a late collect when an epoch of it has been open for longer than 3 ticks.
const CHAIN: &str = "chain";
/// What a census that lives and ends no round is late with, and after how long (start value): it ends one every 5 min,
/// whatever its relays answer.
const STILL: &str = "still";
/// The end of its newest round, in its row.
pub const LAST_ROUND: &str = "last_round_ms";
const STILL_MS: i64 = 1_800_000;
/// What a person reads for the stage that holds a role: no word for a part of the program
/// (docs/spec/cli.md#first-screen, rule 5).
pub fn held(stage: Option<&str>) -> &'static str {
    match stage {
        Some(CHAIN) => "a write takes long",
        Some(STILL) => "it ends no round of checks",
        _ => "an engine or the disk is slow",
    }
}

/// The rule of a disk below the collection guard, which is the cause of most others.
pub const COLLECTION_PAUSED: &str = "CollectionPaused";
/// The rule of a ClickHouse that does not answer.
pub const ENGINE_DOWN: &str = "EngineDown";
/// The rules of an engine that starts again and again: each start ends the connections of every role.
pub const POSTGRES_RESTARTS: &str = "PostgresRestarts";
pub const CLICKHOUSE_RESTARTS: &str = "ClickHouseRestarts";
pub const CLICKHOUSE_BUSY: &str = "ClickHouseBusy";
/// The rules that explain a role that is down or late and a chain that stands still (docs/spec/flow.md#one-message): the
/// verdict names one of them first.
pub const CAUSES: [&str; 5] = [
    COLLECTION_PAUSED,
    ENGINE_DOWN,
    POSTGRES_RESTARTS,
    CLICKHOUSE_RESTARTS,
    CLICKHOUSE_BUSY,
];
/// The word of a `RoleDown` value that restarts fired: its fix follows from it.
pub const RESTARTED: &str = " restarted ";
/// The names of collect and of maintain in the rows of the roles.
pub const COLLECT: &str = "collect";
pub const MAINTAIN: &str = "maintain";
/// What holds a collect that stands still for a prune (docs/spec/collect.md#prune-pause).
pub const PRUNE: &str = "prune";
/// The name of the rule that judges a role as down, and of the one that judges it as late.
pub const ROLE_DOWN: &str = "RoleDown";
pub const ROLE_LATE: &str = "RoleLate";

/// What the row and the session of a role say of its process.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Life {
    /// It ticks, its operator stopped it, or a prune has it wait.
    Well,
    /// Its process lives, and its last tick is older than 3 ticks: slow is not down.
    Late,
    Down,
}

/// A role as `RoleDown`, `RoleLate` and `status` judge it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RoleRow {
    pub role: &'static str,
    /// The age of its last sign of life, ms: its heartbeat, or the start of its session when that is newer. Without a
    /// row, the time since the start of collect, and for collect since the tables of a new installation.
    pub age_ms: i64,
    /// A session of the role holds the schema lock, as each role does while it runs: its process lives.
    pub alive: bool,
    /// The role never gave a tick: it has no row.
    pub no_row: bool,
    /// Its session is young and its tick old: a start that has given no tick. It proves nothing yet: a role can end at
    /// each start, before its first tick.
    pub starts: bool,
    /// What holds a role that does not tick, when it is known: a stage, by a row, or `PRUNE`, by its lock.
    pub held_by: Option<&'static str>,
    /// `EngineDown` fires and the first tick of the role needs ClickHouse: it can be late for as long as that lasts, and
    /// its restart mends nothing.
    pub engine_down: bool,
    /// The row says the role stopped cleanly: its operator stopped it, so it is not down.
    pub stopped: bool,
    /// The starts of the role in the last 10 min after a run with no clean stop.
    pub restarts: usize,
}

impl RoleRow {
    /// The one judgement of a role from its row and its session (docs/spec/flow.md#alerts); its restarts are apart.
    pub fn life(&self) -> Life {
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
    pub fn waits(&self) -> bool {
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

/// Whether the role of `row` runs, by its row alone: nobody stopped it, and its last tick is no older than that of a
/// process which hangs.
pub(crate) fn runs(row: &RoleStatus, now_ms: i64) -> bool {
    row.state != State::Stopped && now_ms.saturating_sub(unix_ms(row.at)) <= LATE_MS
}

/// The name of a role of `role_status`.
pub fn role_name(role: Role) -> &'static str {
    match role {
        Role::Census => "census",
        Role::Serve => "serve",
        Role::Maintain => MAINTAIN,
    }
}

/// The `role_status` rows as the rules of the roles read them at `now_ms`, with the sessions of the roles that live. A
/// role with no row counts from the start of collect, `started_ms`; with no start known it is left out.
fn role_rows(rows: &Rows, runs: Runs, started_ms: Option<i64>, now_ms: i64) -> Vec<RoleRow> {
    let sessions = &rows.sessions;
    // A dead engine, one that takes no statement and a full disk hold the round of the census: its time counts from the
    // end of each.
    let held = rows
        .alerts
        .iter()
        .filter(|a| [COLLECTION_PAUSED, ENGINE_DOWN, CLICKHOUSE_BUSY].contains(&a.alert.as_str()));
    let held_ms = held.map(|a| match a.state {
        AlertState::Firing => now_ms,
        AlertState::Resolved => a.resolved_at.map_or(0, unix_ms),
    });
    let held_ms = held_ms.max().unwrap_or(0);
    let of = |role: Role| {
        let name = role_name(role);
        let row = rows.roles.iter().find(|r| r.role == role);
        let at_ms = row.map(|r| unix_ms(r.at)).or(started_ms)?;
        let age_ms = last_sign(sessions, name, at_ms, now_ms);
        let alive = sessions.live.contains_key(name);
        let rounds = runs.measures && alive && role == Role::Census;
        let still = row.filter(|_| rounds).map(|r| {
            let ended = field(r, LAST_ROUND).unwrap_or(0).max(held_ms);
            last_sign(sessions, name, unix_ms(r.since).max(ended), now_ms)
        });
        let still = still.filter(|still_ms| *still_ms > STILL_MS);
        Some(RoleRow {
            age_ms: still.unwrap_or(age_ms),
            alive,
            no_row: row.is_none(),
            starts: starts(sessions, name, row.map(|r| unix_ms(r.at)), now_ms),
            held_by: still.map(|_| STILL),
            engine_down: false,
            stopped: row.is_some_and(|r| r.state == State::Stopped),
            restarts: restarts(sessions, name, now_ms),
            role: name,
        })
    };
    [Role::Census, Role::Maintain, Role::Serve]
        .into_iter()
        .filter(|role| runs.census || *role != Role::Census)
        .filter_map(of)
        .collect()
}

/// The starts of `role` in the last 10 min after a run with no clean stop.
fn restarts(sessions: &Sessions, role: &str, now_ms: i64) -> usize {
    // A start of a time to come is of a clock that was set back since.
    let recent =
        |t: &&SystemTime| (-STALE_MS..=RESTARTS_MS).contains(&now_ms.saturating_sub(unix_ms(**t)));
    let starts = sessions.unclean.get(role);
    starts.map_or(0, |starts| starts.iter().filter(recent).count())
}

/// The age of the last sign of life of `role`: its tick `at_ms`, or the start of its session when that is newer, so a
/// role that has just started is not late for the time that it was off.
fn last_sign(sessions: &Sessions, role: &str, at_ms: i64, now_ms: i64) -> i64 {
    let session = sessions.live.get(role).copied().flatten().map(unix_ms);
    now_ms.saturating_sub(session.map_or(at_ms, |s| s.max(at_ms)))
}

/// `RoleRow::starts` of `role`, whose last tick is `at_ms`.
fn starts(sessions: &Sessions, role: &str, at_ms: Option<i64>, now_ms: i64) -> bool {
    let session = sessions.live.get(role).copied().flatten().map(unix_ms);
    let recent = |at: i64| now_ms.saturating_sub(at) <= STALE_MS;
    session.is_some_and(recent) && !at_ms.is_some_and(recent)
}

/// `at_ms` is a start of the last `FIRST_TICK_MS`. One further ahead is of a clock that was set back since.
fn first_moments(at_ms: i64, now_ms: i64) -> bool {
    (-STALE_MS..=FIRST_TICK_MS).contains(&now_ms.saturating_sub(at_ms))
}

/// When the tables of a new installation were made, in their first moments: its roles start after them, and have no
/// session yet.
fn made_now(rows: &Rows, now_ms: i64) -> Option<i64> {
    let made = rows.ledger.made.map(unix_ms);
    made.filter(|at_ms| first_moments(*at_ms, now_ms))
}

/// The first `governor` row is on its way: the process of its `writer` lives, and started in the last `FIRST_TICK_MS`; or
/// the installation is that new. A collect that waits for a prune has a new session at each look, so its session is no
/// start.
pub(super) fn first_row_comes(rows: &Rows, writer: Service, now_ms: i64) -> bool {
    let live = &rows.sessions.live;
    let started = live.get(writer.name()).copied().flatten().map(unix_ms);
    let starts = started.is_some_and(|at_ms| first_moments(at_ms, now_ms));
    let waits = writer == Service::Collect && live.contains_key(PRUNE_PAUSE);
    !waits && (starts || made_now(rows, now_ms).is_some())
}

/// Every role that the file runs as the rules and `status` judge it at `now_ms`: collect from its
/// part of the `governor` row, the others from `role_status`. A collect with no part and no session never started, but on
/// tables that are new it is on its way.
pub fn roles(rows: &Rows, runs: Runs, collect: Option<&Collect>, now_ms: i64) -> Vec<RoleRow> {
    // The number of an epoch is the ms of its seal.
    let old = |e: &Option<i64>| e.is_some_and(|e| now_ms.saturating_sub(e) > STALE_MS);
    let held = rows.open_epoch.both().into_iter().any(old);
    let made_ms = made_now(rows, now_ms).unwrap_or(0);
    let at_ms = collect.map_or(made_ms, |c| {
        c.started_ms.map_or(c.at_ms, |s| s.max(c.at_ms))
    });
    let age_ms = last_sign(&rows.sessions, COLLECT, at_ms, now_ms);
    // A collect that waits holds a session of its own, a new one at each look, and one that died in the wait has none
    // (docs/spec/collect.md#prune-pause). With an old one it hangs, and the prune is no excuse for it.
    let alive = rows.sessions.live.contains_key(COLLECT);
    let prunes = alive && age_ms <= LATE_MS && rows.sessions.live.contains_key(PRUNE_PAUSE);
    let holds = [ENGINE_DOWN, CLICKHOUSE_BUSY];
    let fires = |a: &Alert| holds.contains(&a.alert.as_str()) && a.state == AlertState::Firing;
    let mut roles: Vec<RoleRow> = runs
        .collect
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
            restarts: restarts(&rows.sessions, COLLECT, now_ms),
        })
        .into_iter()
        .collect();
    let maintain = rows.roles.iter().find(|r| r.role == Role::Maintain);
    let started_ms = match collect {
        Some(c) => Some(c.since_ms),
        None => maintain.map(|r| unix_ms(r.since)),
    };
    roles.extend(role_rows(rows, runs, started_ms, now_ms));
    roles
}

/// The value of `RoleDown`: the roles that are down or restart again and again.
pub fn roles_down(roles: &[RoleRow]) -> Option<String> {
    let down = |r: &RoleRow| {
        if r.restarts > RESTARTS {
            return Some(format!(
                "{}{RESTARTED}{} times in 10 min",
                r.role, r.restarts
            ));
        }
        (r.life() == Life::Down).then(|| {
            if r.alive {
                r.late()
            } else if r.no_row {
                format!("{} has no status row", r.role)
            } else {
                format!("{} status row {} s old", r.role, r.age_ms / 1000)
            }
        })
    };
    joined(roles.iter().filter_map(down))
}

/// The value of `RoleLate`: the roles that live and do not tick.
pub fn roles_late(roles: &[RoleRow]) -> Option<String> {
    let late = roles.iter().filter(|r| r.life() == Life::Late);
    joined(late.map(RoleRow::late))
}

fn joined(values: impl Iterator<Item = String>) -> Option<String> {
    let values: Vec<String> = values.collect();
    (!values.is_empty()).then(|| values.join(", "))
}

/// The commands of the fix of `RoleDown` with the value `value`: a start for all the roles that do not run, a restart
/// for each that hangs, which a start leaves as it is, and the log of the first one. A role that ends again and again
/// has its reason in its log alone.
pub(super) fn down_fix(value: &str) -> Vec<String> {
    let parts: Vec<(Service, &str)> = value.split(", ").filter_map(of_part).collect();
    let restarted = |part: &str| part.contains(RESTARTED);
    let hangs = |part: &str| part.contains(LATE);
    let gone: Vec<Service> = parts
        .iter()
        .filter(|(_, part)| !restarted(part) && !hangs(part))
        .map(|(role, _)| *role)
        .collect();
    let mut fix = Vec::new();
    if !gone.is_empty() {
        fix.push(service::start(&gone));
    }
    let hung = parts.iter().filter(|(_, part)| hangs(part));
    fix.extend(hung.map(|(role, _)| role.restart()));
    fix.extend(parts.first().map(|(role, _)| role.log()));
    fix
}

/// The service that a part of a value names first, and the part. The value is of a row: a word that names no service is
/// in no command.
pub(super) fn of_part(part: &str) -> Option<(Service, &str)> {
    let name = part.split(' ').next()?;
    let service = Service::ALL.into_iter().find(|s| s.name() == name)?;
    Some((service, part))
}
