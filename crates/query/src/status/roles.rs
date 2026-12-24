//! The judgement of the roles from their status rows and their sessions (docs/spec/flow.md#alerts, #late-role): the one
//! that `status`, the page and the rules `RoleDown` and `RoleLate` of maintain share.

use bigbrotr_core::time::age;
use bigbrotr_core::unix_ms;
use bigbrotr_store::applied::STALE_MS;
use bigbrotr_store::pg::rows::alert_state::{Alert, State as AlertState};
use bigbrotr_store::pg::rows::role_status::{PRUNE_PAUSE, Role, RoleStatus, Sessions, State};

use super::stages::Collect;
use super::{Rows, Rule};

/// `RoleDown`: more starts of one role than this in `RESTARTS_MS` (start values).
pub const RESTARTS: usize = 3;
pub const RESTARTS_MS: i64 = 600_000;
/// `RoleDown` for a role whose process lives and gives no tick for this long. A guard, not a measure (start value): a
/// healthy role ends a tick in seconds, and while an engine that holds it has its own alert (`EngineDown`) no time makes
/// it down, so after this time the process hangs and a restart costs less than more waiting.
pub const LATE_MS: i64 = 600_000;
/// `RoleDown` for a role with no row this long after the start of collect (start value): each role starts with it, and
/// its first tick is 10 s after its start.
const FIRST_TICK_MS: i64 = 120_000;
/// The word of a value that names a role whose process lives, and those of one that never gave a tick: the fix of the
/// role follows from them.
pub const LATE: &str = " late ";
pub const NO_ROW: &str = "has no status row";
/// What holds a late collect when an epoch of it has been open for longer than 3 ticks.
const CHAIN: &str = "chain";
/// What a person reads for the stage that holds a role: no word for a part of the program
/// (docs/spec/cli.md#first-screen, rule 5).
pub fn held(stage: Option<&str>) -> &'static str {
    match stage {
        Some(CHAIN) => "a write takes long",
        _ => "an engine or the disk is slow",
    }
}

/// The rule of a ClickHouse that does not answer.
pub const ENGINE_DOWN: &str = "EngineDown";
/// The word of a `RoleDown` value that restarts fired: the stored row of an earlier maintain tells its cause by it.
pub const RESTARTED: &str = "restarted";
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
    /// row, the time since the start of collect.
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
    /// The start of this run of the role, Unix ms: a new value is a start.
    pub since_ms: i64,
    /// The starts of the role in the last 10 min, as `Starts` counted them; those of maintain as collect did.
    pub restarts: usize,
    /// `restarts` misses no start: the counter ran for the last 10 min, or the role started before them.
    pub restarts_known: bool,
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
pub fn role_rows(
    rows: &[RoleStatus],
    sessions: &Sessions,
    started_ms: Option<i64>,
    now_ms: i64,
) -> Vec<RoleRow> {
    let of = |role: Role| {
        let name = role_name(role);
        let row = rows.iter().find(|r| r.role == role);
        // An installation can run with no serve: one that never ran is not down.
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
pub fn roles(rows: &Rows, collects: bool, collect: Option<&Collect>, now_ms: i64) -> Vec<RoleRow> {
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
pub fn restarted(role: &str, times: usize) -> String {
    format!("{role} {RESTARTED} {times} times in 10 min")
}

/// The value of `RoleDown`: the roles that are down or restart again and again.
pub fn roles_down(roles: &[RoleRow]) -> Option<String> {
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
pub fn roles_late(roles: &[RoleRow]) -> Option<String> {
    let late = roles.iter().filter(|r| r.life() == Life::Late);
    joined(late.map(RoleRow::late))
}

fn joined(values: impl Iterator<Item = String>) -> Option<String> {
    let values: Vec<String> = values.collect();
    (!values.is_empty()).then(|| values.join(", "))
}

/// The commands of the fix of `RoleDown` or `RoleLate` with the value `value`, for the role that it names first. A role
/// whose process lives and hangs needs a restart, and `up -d` starts only one that does not run.
pub fn role_fix(rules: &[Rule], name: &str, value: &str) -> Vec<String> {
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
    let rule = rules.iter().find(|r| r.name == name);
    let fix = rule.map(|r| r.fix.as_slice()).unwrap_or_default();
    fix.iter().map(|c| c.replace("<role>", role)).collect()
}
