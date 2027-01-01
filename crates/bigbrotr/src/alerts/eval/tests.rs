#![allow(clippy::unwrap_used, clippy::panic)]

use bigbrotr_core::doc::VerdictState;
use bigbrotr_store::coordination::Coordination;
use bigbrotr_store::pg::rows::governor as row;
use bigbrotr_store::pg::rows::role_status::{self, Role, RoleStatus, Sessions};
use bigbrotr_store::testkit::TempDb;

use super::*;
use crate::alerts::tests::{among_others, calm, failed, whole_but};
use crate::alerts::{Backup, Beside, inputs};
use crate::config::Derived;
use crate::date::unix_ms;
use crate::status::tests::{
    NOW, at, auto_180, derived, governor, only_imports, part, rows, stopped, ticked,
};
use crate::status::{Rows, read};

const MIN: i64 = 60_000;

/// The names of the firing rules of `prev`, in the order of `RULES`.
fn firing(prev: &Previous) -> Vec<&str> {
    prev.rows()
        .into_iter()
        .filter(|r| r.state == State::Firing)
        .map(|r| r.alert.as_str())
        .collect()
}

/// The row of `name` in `prev`.
fn row<'a>(prev: &'a Previous, name: &str) -> &'a Alert {
    prev.rows().into_iter().find(|r| r.alert == name).unwrap()
}

/// One tick of the evaluation over the rows in PostgreSQL at `now_ms`, with `beside`. At each change its rows go
/// through `alert_state`, where they are as evaluated.
async fn tick(c: &mut Coordination, beside: &Beside, prev: &Previous, now_ms: i64) -> Evaluation {
    let rows = read(c, at(now_ms)).await.unwrap();
    let relays = c.relay_statuses().await.unwrap();
    let e = evaluate(
        &inputs(&rows, &relays, &derived(), beside, now_ms).unwrap(),
        prev,
        now_ms,
    );
    if !e.changes.is_empty() {
        let mut want: Vec<Alert> = e.next.rows().into_iter().cloned().collect();
        c.put_alerts(&want).await.unwrap();
        want.sort_by(|a, b| a.alert.cmp(&b.alert));
        assert_eq!(c.alerts().await.unwrap(), want);
    }
    e
}

/// The `governor` row of a collect that ticks at `ms`, with `credit` and the limit of the epoch transaction; the same
/// collect runs since an hour before `NOW`, so no tick is a restart.
fn ticking(ms: i64, credit: i64, limit_ms: u64) -> row::Governor {
    let mut p = part(ms);
    p["since_ms"] = (NOW - 3_600_000).into();
    let mut g = governor(ms, Some(p));
    g.credit = credit;
    g.stages["store"]["commit_limit_ms"] = limit_ms.into();
    g
}

// alerts::state_rows_follow_rules. Property: over 45 min of injected time at 10 s ticks, from the rows in PostgreSQL to
// the rows of `alert_state`:
// credit 0 for 29 min 50 s fires nothing, and at 30 min fires `HistoryCreditZero` with the verdict `warn`; an epoch
// transaction limit of 15 s fires `CommitSlow` after 10 min and not before; `since` of a firing rule never moves; each
// cleared condition makes its row `resolved` with `resolved_at` at the first tick it fails, and the verdict `ok` again;
// a collect status row 31 s old (a job's tick renews the `governor` row, not the part) fires `RoleDown` and the verdict
// `fail`, whose reason is `RoleDown` while a `warn` rule fires too; a backup target with the last backup 27 h old fires
// `BackupLate`; without a target the rule has no row. The rules fed by the `governor` row hold nothing on a row older
// than 3 ticks: the race of a collect that stopped with the limit high. Credit 0 in the rows of a job for 30 min 10 s
// after collect stopped is not collect's credit and fires no `HistoryCreditZero`. Source of truth:
// docs/spec/flow.md#alerts (the conditions with their hold times, "only while collect ticks", the alert state, severity
// and verdict) and #status (`at_ms` older than 30 s is stale), the rows written here.
#[tokio::test]
async fn state_rows_follow_rules() {
    let db = TempDb::new().await;
    let mut c = Coordination::connect(&db.postgres_url()).await.unwrap();
    stopped(&db, Role::Census).await;
    stopped(&db, Role::Maintain).await;
    stopped(&db, Role::Serve).await;
    let t0 = NOW;
    let none = Beside::default();
    let mut prev = Previous::default();
    let mut ms = t0;
    let mut since = None;
    while ms <= t0 + 30 * MIN {
        row::upsert(db.postgres(), &ticking(ms, 0, 15_000))
            .await
            .unwrap();
        let e = tick(&mut c, &none, &prev, ms).await;
        prev = e.next;
        let elapsed = ms - t0;
        let mut want = Vec::new();
        if elapsed >= 10 * MIN {
            want.push("CommitSlow");
        }
        if elapsed >= 30 * MIN {
            want.insert(0, "HistoryCreditZero");
        }
        assert_eq!(firing(&prev), want, "at +{} s", elapsed / 1000);
        let state = if want.is_empty() {
            VerdictState::Ok
        } else {
            VerdictState::Warn
        };
        assert_eq!(e.verdict.state, state, "at +{} s", elapsed / 1000);
        if elapsed >= 10 * MIN {
            let s = row(&prev, "CommitSlow").since;
            assert_eq!(
                *since.get_or_insert(s),
                s,
                "since moved at +{} s",
                elapsed / 1000
            );
        }
        ms += 10_000;
    }
    assert_eq!(since, Some(Some(at(t0 + 10 * MIN))));
    assert_eq!(
        row(&prev, "HistoryCreditZero").since,
        Some(at(t0 + 30 * MIN))
    );
    assert_eq!(
        row(&prev, "CommitSlow").value.as_deref(),
        Some("a commit gets up to 15.0 s, 5 s is usual")
    );

    // Credit back and the limit at its floor: both resolve at the first tick, the verdict is ok.
    row::upsert(db.postgres(), &ticking(ms, 1, 5_000))
        .await
        .unwrap();
    let e = tick(&mut c, &none, &prev, ms).await;
    prev = e.next;
    assert_eq!(firing(&prev), Vec::<&str>::new());
    assert_eq!(e.verdict.state, VerdictState::Ok);
    let names: Vec<&str> = e.changes.iter().map(|c| c.rule.name).collect();
    assert_eq!(names, ["HistoryCreditZero", "CommitSlow"]);
    for name in names {
        let r = row(&prev, name);
        assert_eq!(
            (r.state, r.resolved_at),
            (State::Resolved, Some(at(ms))),
            "{name}"
        );
    }

    // collect stops with the limit high; a job's tick renews the row and keeps the part.
    let stopped = ms + 10_000;
    row::upsert(db.postgres(), &ticking(stopped, 0, 15_000))
        .await
        .unwrap();
    for (now, down) in [(stopped + 30_000, false), (stopped + 31_000, true)] {
        let mut job = governor(now, None);
        job.credit = 0;
        row::upsert(db.postgres(), &job).await.unwrap();
        let e = tick(&mut c, &none, &prev, now).await;
        prev = e.next;
        assert_eq!(
            firing(&prev),
            if down { vec!["RoleDown"] } else { vec![] },
            "at +{} ms",
            now - stopped
        );
        if down {
            assert_eq!(
                (e.verdict.state, e.verdict.reason.as_deref()),
                (VerdictState::Fail, Some("RoleDown"))
            );
            assert_eq!(
                e.verdict.fix,
                [
                    "docker compose up -d --no-recreate collect",
                    "docker compose logs collect --tail 50"
                ]
            );
        }
    }
    // The job goes on alone past the 30 min of `HistoryCreditZero`: its credit 0 is not collect's.
    let mut now = stopped + 31_000;
    while now < stopped + 31_000 + 30 * MIN + 10_000 {
        now += 10_000;
        let mut job = governor(now, None);
        job.credit = 0;
        row::upsert(db.postgres(), &job).await.unwrap();
        prev = tick(&mut c, &none, &prev, now).await.next;
        assert_eq!(firing(&prev), ["RoleDown"], "at +{} ms", now - stopped);
    }
    // collect's last row, itself 31 s old, with credit 0 and the limit high: no rule of the row holds on it.
    let late = now + 100_000;
    row::upsert(db.postgres(), &ticking(late - 31_000, 0, 15_000))
        .await
        .unwrap();
    let i = inputs(
        &read(&mut c, at(late)).await.unwrap(),
        &[],
        &derived(),
        &none,
        late,
    )
    .unwrap();
    assert_eq!(
        (i.credit, i.commit_limit_ms, i.disk_free, i.parts),
        (None, None, None, None)
    );
    assert_eq!(firing(&evaluate(&i, &prev, late).next), ["RoleDown"]);

    // A backup target: no row before, `BackupLate` at 27 h, resolved at 1 h.
    row::upsert(db.postgres(), &ticking(late, 1, 0))
        .await
        .unwrap();
    let mut prev = Previous::default();
    let e = tick(&mut c, &none, &prev, late).await;
    assert!(
        e.next.rows().iter().all(|r| r.alert != "BackupLate"),
        "a rule with no target has a row"
    );
    for (age_h, fires) in [(27, true), (1, false)] {
        let target = Beside {
            backup: Some(Backup {
                age_ms: Some(age_h * 3_600_000),
                none_done: false,
                moves: false,
                chain_bad: None,
                record_bad: 0,
                late_proof: None,
            }),
            ..Beside::default()
        };
        let e = tick(&mut c, &target, &prev, late).await;
        prev = e.next;
        assert_eq!(firing(&prev).contains(&"BackupLate"), fires, "{age_h} h");
        assert_eq!(
            e.verdict.state,
            if fires {
                VerdictState::Warn
            } else {
                VerdictState::Ok
            }
        );
    }
    assert_eq!(row(&prev, "BackupLate").state, State::Resolved);
}

// alerts::time_left_disk_low. Property: with free space above the alert floor, a 7-day growth that reaches the history
// guard in 13 days fires `DiskLow` at once, in 15 days it does not, and a growth that is not known fires nothing; free
// space below 2 × `disk_free_min` fires it after 10 min and not at 9 min 50 s. Source of truth: docs/spec/flow.md#alerts
// (`DiskLow`: "the 7-day growth reaches the history guard in less than 14 days, or free below 2 × `disk_free_min` for
// 10 min") and #disk (the history guard at 5/3 × `disk_free_min`), the numbers by hand.
#[test]
fn time_left_disk_low() {
    let base = calm();
    let guards = base.guards.unwrap();
    let (guard, alert) = (guards.history, guards.alert);
    assert_eq!(alert, 20_000_000_000);
    assert!(guard < alert);
    let free = 100_000_000_000_u64;
    let growth = |days: u64| (free - guard) / days;
    for (days, fires) in [(13, true), (15, false)] {
        let i = Inputs {
            disk_free: Some(free),
            growth_per_day: Some(growth(days)),
            ..base.clone()
        };
        let e = evaluate(&i, &Previous::default(), NOW);
        assert_eq!(
            firing(&e.next),
            if fires { vec!["DiskLow"] } else { vec![] },
            "{days} days"
        );
    }
    // Not known, and known with nothing added in 7 days: no days left to give.
    for growth_per_day in [None, Some(0)] {
        let i = Inputs {
            disk_free: Some(free),
            growth_per_day,
            ..base.clone()
        };
        assert_eq!(
            firing(&evaluate(&i, &Previous::default(), NOW).next),
            Vec::<&str>::new(),
            "{growth_per_day:?}"
        );
    }

    let low = Inputs {
        disk_free: Some(alert - 1),
        ..base
    };
    let mut prev = Previous::default();
    for k in 0..=60 {
        let e = evaluate(&low, &prev, NOW + k * 10_000);
        prev = e.next;
        assert_eq!(
            firing(&prev).contains(&"DiskLow"),
            k >= 60,
            "at +{} s",
            k * 10
        );
    }
}

// alerts::disk_low_follows_the_governor. Property: with `"auto"` in the file and a largest record partition of 150 GB,
// `DiskLow` fires after 10 min of free space 1 B below the alert threshold of the governor (360 GB), not at it, and at
// once when the growth reaches the history guard of the governor (300 GB) in 13 days, not in 15: the 10 GB floor of the
// file gives neither. A prune that writes every second row (no `largest_partition`, no part of collect) does not start
// the 10 min again. The free space of a row 31 s old is not that of now, and a row at 0 (no guard) gives no `DiskLow`
// at any free space. Source of truth: the table of docs/spec/flow.md#disk, read from the file, and
// docs/spec/flow.md#alerts (`DiskLow`).
#[tokio::test]
async fn disk_low_follows_the_governor() {
    let db = TempDb::new().await;
    let mut c = Coordination::connect(&db.postgres_url()).await.unwrap();
    stopped(&db, Role::Census).await;
    stopped(&db, Role::Maintain).await;
    stopped(&db, Role::Serve).await;
    #[allow(clippy::as_conversions)]
    let [.., history, alert] = crate::config::tests::disk_column(1).map(|gb| (gb * 1e9) as i64);
    let at_free = |ms: i64, free: i64| {
        let mut g = auto_180(ticking(ms, 1, 0));
        g.disk_free = free;
        g
    };
    let none = Beside::default();
    for (free, fires) in [(alert - 1, true), (alert, false)] {
        let mut prev = Previous::default();
        for k in 0..=60 {
            let now = NOW + k * 10_000;
            row::upsert(db.postgres(), &at_free(now - 5_000, free))
                .await
                .unwrap();
            if k % 2 == 1 {
                let mut prune = at_free(now, free);
                prune.stages.as_object_mut().unwrap().remove("collect");
                let store = prune.stages["store"].as_object_mut().unwrap();
                store.remove("largest_partition");
                row::upsert(db.postgres(), &prune).await.unwrap();
            }
            prev = tick(&mut c, &none, &prev, now).await.next;
            let want = if fires && k == 60 {
                vec!["DiskLow"]
            } else {
                vec![]
            };
            assert_eq!(firing(&prev), want, "{free} B free at +{} s", k * 10);
        }
        if fires {
            assert_eq!(
                row(&prev, "DiskLow").value.as_deref(),
                Some("free 360.00 GB below 360.00 GB")
            );
        }
    }

    let free = alert + 100_000_000_000;
    for (days, fires) in [(13, true), (15, false)] {
        row::upsert(db.postgres(), &at_free(NOW, free))
            .await
            .unwrap();
        let growing = Beside {
            growth_per_day: u64::try_from((free - history) / days).ok(),
            ..Beside::default()
        };
        let e = tick(&mut c, &growing, &Previous::default(), NOW).await;
        let want = if fires { vec!["DiskLow"] } else { vec![] };
        assert_eq!(firing(&e.next), want, "{days} days");
    }

    let mut open = at_free(NOW, 0);
    open.stages["store"]["disk_free_min_bytes"] = 0.into();
    for g in [at_free(NOW - 31_000, 0), open] {
        row::upsert(db.postgres(), &g).await.unwrap();
        let i = inputs(
            &read(&mut c, at(NOW)).await.unwrap(),
            &[],
            &derived(),
            &none,
            NOW,
        )
        .unwrap();
        assert_eq!((rule("DiskLow").unwrap().condition)(&i), None);
    }
}

/// The `role_status` row of census at `at_ms`, or stopped.
fn census(at_ms: i64, stopped: bool) -> RoleStatus {
    let mut row = ticked(Role::Census, at_ms);
    if stopped {
        row.state = role_status::State::Stopped;
    }
    row
}

/// The inputs at `now_ms` of an installation whose other roles are well, with the row of `census` and `sessions`.
fn with_census(census: RoleStatus, sessions: Sessions, now_ms: i64) -> Inputs {
    let mut rows = rows(governor(now_ms, Some(part(now_ms))));
    rows.roles.retain(|r| r.role != Role::Census);
    rows.roles.push(census);
    rows.sessions = sessions;
    inputs(&rows, &[], &derived(), &Beside::default(), now_ms).unwrap()
}

/// The starts of census after a run with no clean stop, at `starts`.
fn unclean(starts: &[i64]) -> Sessions {
    let starts = starts.iter().map(|ms| at(*ms)).collect();
    Sessions {
        unclean: BTreeMap::from([("census".to_owned(), starts)]),
        ..Sessions::default()
    }
}

/// Whether an alert fires for `rows` of an installation with `keys`.
fn is_firing(rows: &Rows, keys: &Derived) -> bool {
    let inputs = inputs(rows, &[], keys, &Beside::default(), NOW).unwrap();
    !firing(&evaluate(&inputs, &Previous::default(), NOW).next).is_empty()
}

// alerts::role_down_stopped_and_restarts. Property: a `role_status` row 31 s old fires `RoleDown` and the verdict
// `fail`; a row that says `stopped` (a clean stop) does not, however old, so a role stopped on purpose is no alert,
// nor is one that the file does not run; a role with 4 starts after a run with no clean stop in the last 10 min fires
// it although each row is fresh, and 3 do not; a start more than 10 min ago no longer counts, and the alert ends with
// it, also for a maintain that started meanwhile. Source of truth: docs/spec/flow.md#alerts (`RoleDown`: older than 3
// ticks and not `stopped`, or more than 3 restarts in 10 min) and docs/spec/data.md#postgresql (`stopped` at a clean
// stop, `role_start`).
#[test]
fn role_down_stopped_and_restarts() {
    let first = |i: &Inputs| evaluate(i, &Previous::default(), NOW);
    let old = with_census(census(NOW - 31_000, false), Sessions::new(), NOW);
    let e = first(&old);
    assert_eq!(
        (firing(&e.next), e.verdict.state),
        (vec!["RoleDown"], VerdictState::Fail)
    );
    assert_eq!(
        row(&e.next, "RoleDown").value.as_deref(),
        Some("census status row 31 s old")
    );
    let old = with_census(census(NOW - 3_600_000, true), Sessions::new(), NOW);
    let e = first(&old);
    assert_eq!(
        (firing(&e.next), e.verdict.state),
        (vec![], VerdictState::Ok)
    );

    // The file names no relay to check and nothing to send, so no census is to run: the row of the last one is no alert.
    let keys = only_imports();
    let mut left = rows(governor(NOW, Some(part(NOW))));
    left.roles.retain(|r| r.role != Role::Census);
    assert!(!is_firing(&left, &keys));
    left.roles.push(census(NOW - 31_000, false));
    assert!(!is_firing(&left, &keys) && is_firing(&left, &derived()));

    let starts = [8, 6, 4, 2].map(|min| NOW - min * MIN);
    let fires = |starts: &[i64], now: i64| with_census(census(now, false), unclean(starts), now);
    let e = first(&fires(&starts[1..], NOW));
    assert_eq!(firing(&e.next), Vec::<&str>::new(), "3 starts");
    let e = first(&fires(&starts, NOW));
    assert_eq!(firing(&e.next), ["RoleDown"]);
    let value = row(&e.next, "RoleDown").value.as_deref();
    assert_eq!(value, Some("census restarted 4 times in 10 min"));
    // The oldest of them leaves the 10 min.
    let stored: Vec<Alert> = e.next.rows().into_iter().cloned().collect();
    for prev in [e.next, Previous::restore(stored)] {
        let (still, ends) = (NOW + 2 * MIN, NOW + 2 * MIN + 1);
        let e = evaluate(&fires(&starts, still), &prev, still);
        assert_eq!((firing(&e.next), e.changes.len()), (vec!["RoleDown"], 0));
        let e = evaluate(&fires(&starts, ends), &e.next, ends);
        assert_eq!(row(&e.next, "RoleDown").resolved_at, Some(at(ends)));
    }
}

// alerts::clean_restarts_are_no_fault. Property: 6 starts of census and of collect inside 10 min, each after a clean
// stop (a person's `stop` and `start`, or `restart`), fire nothing, and the verdict stays `ok`; the same starts with no
// stop between them, as after a crash, fire `RoleDown` for that role from the fourth, with its log and no start as the
// fix. Restricted: the very first start of an installation is no restart. Race: a start whose statement is sent twice,
// as after a lost connection, counts once. Source of truth: docs/spec/flow.md#alerts (`RoleDown`: "restarts" are the
// starts after a run with no clean stop), the rows that the start and the stop of each role write in PostgreSQL.
#[tokio::test]
async fn clean_restarts_are_no_fault() {
    let db = TempDb::postgres_only().await;
    let pg = db.postgres();
    let mut c = Coordination::connect(&db.postgres_url()).await.unwrap();
    for role in [Role::Maintain, Role::Serve] {
        role_status::upsert(pg, &ticked(role, NOW)).await.unwrap();
    }
    let mut now = NOW;
    let mut last = Previous::default();
    let mut said = Vec::new();
    for (clean, name, runs) in [
        (true, "census", 6),
        (true, "collect", 6),
        (false, "census", 5),
        (false, "collect", 5),
    ] {
        // The starts before are out of the 10 min.
        now += 11 * MIN;
        // The first start of each case comes after a clean stop.
        row::stop_collect(pg).await.unwrap();
        role_status::upsert(pg, &census(now, true)).await.unwrap();
        for run in 0..runs {
            now += MIN;
            let write = async |now: i64| {
                let mut collect = part(now);
                collect["since_ms"] = (now - 1_000).into();
                row::upsert(pg, &governor(now, Some(collect)))
                    .await
                    .unwrap();
                for role in [Role::Census, Role::Maintain, Role::Serve] {
                    role_status::upsert(pg, &ticked(role, now)).await.unwrap();
                }
            };
            for _ in 0..2 {
                match name {
                    "census" => role_status::start(pg, Role::Census, at(now), &[], true).await,
                    _ => row::start_collect(pg, now, true).await,
                }
                .unwrap();
            }
            write(now + 10_000).await;
            let e = tick(&mut c, &Beside::default(), &last, now + 10_000).await;
            said.extend(
                e.changes
                    .iter()
                    .map(|c| (run, c.row.value.clone().unwrap(), c.row.state)),
            );
            assert!(
                e.verdict.state == VerdictState::Ok || !clean,
                "{name} {run}"
            );
            last = e.next;
            if clean {
                match name {
                    "census" => role_status::upsert(pg, &census(now + 11_000, true)).await,
                    _ => row::stop_collect(pg).await,
                }
                .unwrap();
            }
        }
    }
    let down = |name: &str| format!("{name} restarted 4 times in 10 min");
    let fired: Vec<&(i32, String, State)> = said
        .iter()
        .filter(|(_, _, s)| *s == State::Firing)
        .collect();
    assert_eq!(
        fired,
        [
            &(4, down("census"), State::Firing),
            &(4, down("collect"), State::Firing)
        ]
    );
    let fix = row(&last, "RoleDown");
    assert_eq!(
        crate::alerts::fix(rule("RoleDown").unwrap(), fix),
        ["docker compose logs collect --tail 50"]
    );
}

// alerts::nothing_live_through_a_restart. Property: `NothingLive` fires 10 min after collect asks relays and none is
// live, and a restart of collect neither ends it nor says that it ended while the new process asks none yet (`0 of 0`)
// or gives no fresh part; it ends at the first tick with one live relay, or once a collect that runs for longer than 10
// min asks none. Such a collect fires nothing. Source of truth: docs/spec/flow.md#alerts (`NothingLive`: "collect asks relays and none has
// a live subscription for 10 min"; a value that was not read ends no alert), the parts of collect written here.
#[test]
fn nothing_live_through_a_restart() {
    /// The ticks of collect, 10 s each: the live relays and those that wait; `None` for no fresh part.
    fn at_tick(k: i64) -> Option<(u64, u64)> {
        match k {
            0..=70 => Some((0, 5)),
            71..=74 => None,
            75..=78 => Some((0, 0)),
            79..=90 => Some((0, 5)),
            _ => Some((1, 4)),
        }
    }
    // `began`: the start of the run of collect.
    let of = |now: i64, began: i64, relays: Option<(u64, u64)>| {
        let mut p = part(if relays.is_some() { now } else { now - 31_000 });
        p["since_ms"] = began.into();
        let (live, connecting) = relays.unwrap_or((0, 0));
        for key in [
            "live",
            "beyond_live_budget",
            "beyond_traffic",
            "connecting",
            "backoff",
            "paused",
            "refusing",
        ] {
            p["relays"][key] = 0.into();
        }
        p["relays"]["live"] = live.into();
        p["relays"]["connecting"] = connecting.into();
        let mut rows = rows(governor(now, Some(p)));
        // Its process lives: the start is no `RoleDown`.
        let live = &mut rows.sessions.live;
        live.insert("collect".to_owned(), Some(at(now - 5_000)));
        inputs(&rows, &[], &derived(), &Beside::default(), now).unwrap()
    };
    let mut prev = Previous::default();
    let mut said = Vec::new();
    for k in 0..=95 {
        let now = NOW + k * 10_000;
        let began = if k < 71 { NOW } else { NOW + 740_000 };
        let e = evaluate(&of(now, began, at_tick(k)), &prev, now);
        said.extend(e.changes.iter().map(|c| (k, c.rule.name, c.row.state)));
        prev = e.next;
    }
    assert_eq!(
        said,
        [
            (60, "NothingLive", State::Firing),
            (91, "NothingLive", State::Resolved)
        ]
    );
    let mut prev = Previous::default();
    for k in 0..=70 {
        let now = NOW + k * 10_000;
        prev = evaluate(&of(now, NOW, Some((0, 0))), &prev, now).next;
        assert!(firing(&prev).is_empty(), "tick {k}");
    }
    // The person blocks the relays that do not answer: collect asks none from its restart on.
    let mut prev = Previous::default();
    for k in 0..=130 {
        let now = NOW + k * 10_000;
        let (began, relays) = match k {
            0..=65 => (NOW, (0, 5)),
            _ => (NOW + 660_000, (0, 0)),
        };
        prev = evaluate(&of(now, began, Some(relays)), &prev, now).next;
        let fires = (60..=126).contains(&k);
        assert_eq!(firing(&prev) == ["NothingLive"], fires, "tick {k}");
    }
}

// alerts::live_ends_with_its_collect. Property: `LiveStopped` goes on over a clean stop of collect and a start within 10
// min; 10 min after a stop with no start it ends, and the verdict is `fail` no more; it ends at the first tick with no
// copy that waits, also when no relay is live. Refused inserts explain it: an hour of them with live as far behind
// starts one rule that sends, and when they have ended it starts. `ChainSlow`, which reads the chain of collect, ends 10
// min after the stop too. Source of truth: docs/spec/flow.md#who-watches ("After
// a clean stop of collect no rule fires") and #one-message, the parts written here.
#[test]
fn live_ends_with_its_collect() {
    // The part of a collect that ticked last at `k` and runs since long, and how far live is behind.
    let of = |k: i64, last: i64, lag: f64, stopped: bool, live: u64| {
        let mut p = part(NOW + last * 10_000);
        p["since_ms"] = (NOW - 3_600_000).into();
        p["lag"]["live_p95_s"] = lag.into();
        p["relays"]["live"] = live.into();
        p["stopped"] = stopped.into();
        let now = NOW + k * 10_000;
        let rows = rows(governor(now, Some(p)));
        inputs(&rows, &[], &derived(), &Beside::default(), now).unwrap()
    };
    let run = |ticks: i64, at: &dyn Fn(i64) -> Inputs| {
        let mut prev = Previous::default();
        let mut said = Vec::new();
        for k in 0..=ticks {
            let e = evaluate(&at(k), &prev, NOW + k * 10_000);
            let sent = e.changes.iter().filter(|c| c.rule.sends);
            said.extend(sent.map(|c| (k, c.rule.name, c.row.state, e.verdict.state)));
            prev = e.next;
        }
        said
    };
    let (fires, ends) = (State::Firing, State::Resolved);
    let (fail, ok) = (VerdictState::Fail, VerdictState::Ok);
    let began = (30, "LiveStopped", fires, fail);

    // collect stands still from the start, and its operator stops it at tick 40
    let stops = |k| of(k, k.min(40), 2_000.0, k > 40, 1_642);
    assert_eq!(run(100, &stops), [began]);
    assert_eq!(run(101, &stops), [began, (101, "LiveStopped", ends, ok)]);
    // it starts again 9 min later
    let starts = |k| match k {
        0..=94 => stops(k),
        _ => of(k, k, 2_000.0, false, 1_642),
    };
    assert_eq!(run(300, &starts), [began]);
    // the writes go again when no relay is live
    let said = run(60, &|k| match k {
        0..=50 => of(k, k, 2_000.0, false, 0),
        _ => of(k, k, 0.0, false, 0),
    });
    let said: Vec<_> = said
        .iter()
        .filter(|(_, name, ..)| *name == "LiveStopped")
        .collect();
    assert_eq!(said.len(), 2, "{said:?}");
    assert_eq!((said[1].0, said[1].2), (51, ends));

    let mut prev = Previous::default();
    for k in 0..=142 {
        let mut i = of(k, k.min(80), 0.0, k > 80, 1_642);
        i.chain = Some(0.9);
        prev = evaluate(&i, &prev, NOW + k * 10_000).next;
        let fires = (60..=140).contains(&k);
        assert_eq!(firing(&prev).contains(&"ChainSlow"), fires, "tick {k}");
    }

    // an insert is refused each 5 min for an hour, and live stands still for longer
    let said = run(480, &|k| {
        let mut i = of(k, k, 2_000.0, false, 1_642);
        i.rejected_total = u64::try_from(k.min(360) / 30).ok();
        i
    });
    let said: Vec<_> = said
        .iter()
        .map(|(k, name, state, _)| (*k, *name, *state))
        .collect();
    assert_eq!(
        said,
        [
            (30, "InsertRejected", fires),
            (420, "InsertRejected", ends),
            (450, "LiveStopped", fires),
        ]
    );
}

// alerts::a_cause_speaks_alone. Property: while a rule holds that explains another one, that one does not start, and
// one that fired before goes on to its own end: a disk below the collection guard gives one message,
// `CollectionPaused`, a ClickHouse that does not answer `EngineDown` alone, one that takes no statement `ClickHouseBusy`
// alone, and an engine that starts again and again its own rule alone, although each rule that they explain holds for an hour. Each cause stands before what it explains in the list. Source of truth: docs/spec/flow.md#alerts
// ("One fault, one message"), the inputs written here.
#[test]
fn a_cause_speaks_alone() {
    for r in RULES {
        for cause in r.because {
            let at = |name: &str| RULES.iter().position(|r| r.name == name);
            assert!(at(cause) < at(r.name), "{cause} after {}", r.name);
        }
    }
    let all = |i: &mut Inputs| {
        (i.live, i.live_lag_p95_s) = (Some((0, 3)), Some(9_000.0));
        (i.credit, i.rejected_total) = (Some(0), Some(9));
        (i.parts, i.chain) = (Some(400.0), Some(0.9));
        i.commit_limit_ms = Some(15_000);
        i.behind = whole_but(&[("tags", 90_000_000)]);
        i.roles = vec![crate::alerts::tests::role("collect", 60_000)];
    };
    for (cause, alone) in [
        ("CollectionPaused", vec!["CollectionPaused"]),
        // The rules that no dead ClickHouse explains.
        (
            "EngineDown",
            vec![
                "EngineDown",
                "NothingLive",
                "InsertRejected",
                "DiskLow",
                "CommitSlow",
            ],
        ),
        (
            "PostgresRestarts",
            vec![
                "PostgresRestarts",
                "NothingLive",
                "InsertRejected",
                "CommitSlow",
            ],
        ),
        (
            "ClickHouseRestarts",
            vec![
                "ClickHouseRestarts",
                "NothingLive",
                "InsertRejected",
                "CommitSlow",
            ],
        ),
        (
            "ClickHouseBusy",
            vec![
                "ClickHouseBusy",
                "NothingLive",
                "InsertRejected",
                "CommitSlow",
            ],
        ),
    ] {
        let mut i = calm();
        match cause {
            "CollectionPaused" => i.disk_free = Some(0),
            "EngineDown" => {
                i.engine_silent_ms = 61_000;
                i.disk_free = Some(19_000_000_000);
            }
            "ClickHouseBusy" => i.busy.waits = vec![("collect".into(), 61_000)],
            _ => {}
        }
        let start = Previous::restore(vec![Alert {
            last_count: Some(1),
            ..stored("InsertRejected", None, None, None)
        }]);
        let mut prev = start;
        // The conditions hold from k = 2 for an hour, the longest hold time of the rules that a cause explains.
        for k in 0..=362 {
            // An engine that starts again at each tick: the second start is the one that says it.
            let start = Some(NOW + k * 10_000);
            match cause {
                "PostgresRestarts" => i.postgres_started_ms = start,
                "ClickHouseRestarts" => i.clickhouse_started_ms = start,
                _ => {}
            }
            if k == 2 {
                all(&mut i);
            }
            prev = evaluate(&i, &prev, NOW + k * 10_000).next;
        }
        assert!(
            firing(&prev).iter().all(|name| alone.contains(name)),
            "{cause}: {:?}",
            firing(&prev)
        );
        assert_eq!(firing(&prev)[0], cause);
    }

    // The lag fires for a while before the disk is full: it goes on beside the cause, and its own value ends it.
    let mut i = calm();
    i.live_lag_p95_s = Some(9.0);
    let mut prev = Previous::default();
    let mut said = Vec::new();
    for k in 0..=240 {
        match k {
            90 => i.disk_free = Some(0),
            180 => i.live_lag_p95_s = Some(0.3),
            _ => {}
        }
        prev = evaluate(&i, &prev, NOW + k * 10_000).next;
        if matches!(k, 89 | 179 | 240) {
            said.push(firing(&prev).join(" "));
        }
    }
    let both = "CollectionPaused LiveLagHigh";
    assert_eq!(said, ["LiveLagHigh", both, "CollectionPaused"]);
}

// alerts::refusals_of_a_cause_end_with_it. Property: the inserts that the engine refuses while the disk is full start
// no message of their own when the disk has room again, whether each tick read their counter or none did; the first
// refusal after that fires. Source of truth: docs/spec/flow.md#one-message, the counters written here.
#[test]
fn refusals_of_a_cause_end_with_it() {
    for read in [true, false] {
        let mut prev = Previous::default();
        let mut said = Vec::new();
        for k in 0_u64..=80 {
            let mut i = calm();
            if (1..=70).contains(&k) {
                i.disk_free = Some(0);
            }
            let refused = match k {
                0..=70 => k,
                71..80 => 70,
                _ => 71,
            };
            i.rejected_total = (read || !(1..=70).contains(&k)).then_some(refused);
            let now = NOW + i64::try_from(k).unwrap() * 10_000;
            let e = evaluate(&i, &prev, now);
            said.extend(e.changes.iter().map(|c| (k, c.rule.name, c.row.state)));
            prev = e.next;
        }
        assert_eq!(
            said,
            [
                (1, "CollectionPaused", State::Firing),
                (71, "CollectionPaused", State::Resolved),
                (80, "InsertRejected", State::Firing),
            ],
            "read: {read}"
        );
    }
}

// Property: the verdict names the first firing `critical` rule even when a `warn` rule comes first in the list, with
// the commands of its `fix`; a rule whose input stops existing (the backup target removed) ends with its row
// `resolved` at that tick. Source of truth: docs/spec/flow.md#alerts ("Severity and verdict"; the backup rules exist
// only with a target).
#[test]
fn verdict_and_a_rule_that_goes() {
    let mut i = calm();
    i.live_lag_p95_s = Some(9.0);
    i.record_parts_broken = Some(2);
    i.backup = Some(Backup {
        age_ms: Some(30 * 3_600_000),
        none_done: false,
        moves: false,
        chain_bad: None,
        record_bad: 0,
        late_proof: None,
    });
    let mut prev = Previous::default();
    for k in 0..=30 {
        prev = evaluate(&i, &prev, NOW + k * 10_000).next;
    }
    let e = evaluate(&i, &prev, NOW + 31 * 10_000);
    assert_eq!(
        firing(&e.next),
        ["LiveLagHigh", "BackupLate", "RecordPartBroken"]
    );
    assert_eq!(
        (
            e.verdict.state,
            e.verdict.reason.as_deref(),
            e.verdict.fix.clone()
        ),
        (
            VerdictState::Fail,
            Some("RecordPartBroken"),
            vec!["bigbrotr doctor --report".to_owned()]
        )
    );
    i.backup = None;
    let gone = NOW + 32 * 10_000;
    let e = evaluate(&i, &e.next, gone);
    let r = row(&e.next, "BackupLate");
    assert_eq!((r.state, r.resolved_at), (State::Resolved, Some(at(gone))));
    assert!(e.changes.iter().any(|c| c.rule.name == "BackupLate"));
    assert_eq!(unix_ms(r.since.unwrap()), NOW);
}

/// A stored row of `alert`: `since` and the rest from the instants in ms, `state` from `resolved`.
fn stored(
    alert: &str,
    since: Option<i64>,
    resolved: Option<i64>,
    sent: Option<(i64, Option<&str>)>,
) -> Alert {
    Alert {
        alert: alert.to_owned(),
        severity: alert_state::Severity::Warn,
        state: if since.is_some() && resolved.is_none() {
            State::Firing
        } else {
            State::Resolved
        },
        since: since.map(at),
        value: Some("v".to_owned()),
        resolved_at: resolved.map(at),
        notified_at: sent.map(|(t, _)| at(t)),
        notify_error: sent.and_then(|(_, e)| e.map(str::to_owned)),
        last_count: None,
    }
}

// alerts::undelivered_changes. Property: after a start, the changes to post are the rule that fires and was never
// posted (`notify_url` was off, or the process died first) or whose last post failed, and the rule that ended when its
// start was posted, or tried, and its end was not. A change that was delivered, a rule that never fired, and a rule
// that started and ended with no post are none. Source of truth: docs/spec/flow.md#alerts (one post when an alert
// starts and when it ends), the rows written here.
#[test]
fn undelivered_changes() {
    let (t1, t2, t3) = (NOW, NOW + MIN, NOW + 2 * MIN);
    let failed = Some("HTTP 503");
    for (since, resolved, sent, posts) in [
        (None, None, None, false),
        (Some(t1), None, None, true),
        (Some(t1), None, Some((t1, None)), false),
        (Some(t1), None, Some((t1, failed)), true),
        // The delivery is that of an earlier firing of the rule.
        (Some(t2), None, Some((t1, None)), true),
        (Some(t1), Some(t2), None, false),
        (Some(t1), Some(t2), Some((t1, None)), true),
        (Some(t1), Some(t2), Some((t1, failed)), true),
        (Some(t1), Some(t2), Some((t2, None)), false),
        (Some(t1), Some(t2), Some((t3, failed)), true),
        // The rule fired again with `notify_url` off: the last delivery is older than its start.
        (Some(t2), Some(t3), Some((t1, None)), false),
    ] {
        let row = stored("DiskLow", since, resolved, sent);
        let changes = Previous::restore(vec![row.clone()]).undelivered();
        let rows: Vec<Alert> = changes.into_iter().map(|c| c.row).collect();
        let want = if posts { vec![row] } else { Vec::new() };
        assert_eq!(rows, want, "{since:?} {resolved:?} {sent:?}");
    }
}

// alerts::restore_takes_only_rules. Property: of the rows of `alert_state` a start takes those of the rules of this
// build, whatever else is there: a rule of another build, the row `heartbeat`, and a name with control characters give
// no rule, no verdict and no post. The reading of `InsertRejected` counts from the stored one; a reading below 0, or on
// the row of another rule, counts nothing. A rule that fires through the start keeps its `since`, and one that no
// longer holds ends. Source of truth: docs/spec/flow.md#alerts (the alert state) and #status (`InsertRejected`), the
// rows written here.
#[test]
fn restore_takes_only_rules() {
    let odd = ["RelayGone", "heartbeat", "\u{1b}[31mDiskLow", ""];
    let mut rows: Vec<Alert> = odd
        .iter()
        .map(|name| stored(name, Some(NOW - MIN), None, None))
        .collect();
    rows.push(stored("ClockOffset", Some(NOW - MIN), None, None));
    rows.push(stored("SeenOnNoOtherHigh", Some(NOW - MIN), None, None));
    let with = |reading: Option<i64>, on: &str| {
        let mut rows = rows.clone();
        rows.push(Alert {
            last_count: reading,
            ..stored(on, None, None, None)
        });
        Previous::restore(rows)
    };
    let i = Inputs {
        rejected_total: Some(7),
        clock_offset_s: Some(120),
        ..calm()
    };
    for (reading, on, rejected) in [
        (Some(5), "InsertRejected", Some("2 inserts refused")),
        (Some(7), "InsertRejected", None),
        // The engine started again: its counter is below the reading.
        (Some(9), "InsertRejected", Some("7 inserts refused")),
        (Some(-1), "InsertRejected", None),
        (None, "InsertRejected", None),
        (Some(5), "DiskLow", None),
    ] {
        let prev = with(reading, on);
        assert_eq!(firing(&prev), ["ClockOffset", "SeenOnNoOtherHigh"]);
        let e = evaluate(&i, &prev, NOW);
        let mut want = vec!["ClockOffset"];
        if rejected.is_some() {
            want.insert(0, "InsertRejected");
        }
        assert_eq!(firing(&e.next), want, "{reading:?} on {on}");
        let kept = row(&e.next, "ClockOffset");
        assert_eq!(kept.since, Some(at(NOW - MIN)));
        assert_eq!(
            row(&e.next, "SeenOnNoOtherHigh").resolved_at,
            Some(at(NOW)),
            "{reading:?} on {on}"
        );
        let r = row(&e.next, "InsertRejected");
        assert_eq!(
            r.value,
            rejected
                .map(str::to_owned)
                .or_else(|| (on == "InsertRejected").then(|| "v".to_owned()))
        );
        assert_eq!(r.last_count, Some(7), "{reading:?} on {on}");
        // An old `governor` row gives no reading: the row keeps the last one, for the start after this tick.
        let stale = Inputs {
            rejected_total: None,
            ..i.clone()
        };
        let e = evaluate(&stale, &with(reading, on), NOW);
        assert_eq!(
            row(&e.next, "InsertRejected").last_count,
            reading.filter(|n| *n >= 0 && on == "InsertRejected"),
            "{reading:?} on {on}"
        );
    }
}

type Edit = fn(&mut Inputs);

/// The backup facts of a backup of `age_ms`, with `chain_bad` bad chains.
fn backup(age_ms: Option<i64>, chain_bad: Option<u64>) -> Option<Backup> {
    Some(Backup {
        age_ms,
        none_done: false,
        moves: false,
        chain_bad,
        record_bad: 0,
        late_proof: None,
    })
}

/// Each rule whose value can be missing at a tick that evaluates: the input that fires it, that input not read, and
/// read with nothing wrong. `DiskLow` has two inputs, one for each clause.
const INPUTS: [(&str, Edit, Edit, Edit); 21] = [
    (
        "LiveLagHigh",
        |i| i.live_lag_p95_s = Some(9.0),
        |i| i.live_lag_p95_s = None,
        |i| i.live_lag_p95_s = Some(1.0),
    ),
    // collect is down, or holds its subscriptions closed at the collection guard.
    (
        "NothingLive",
        |i| i.live = Some((0, 3)),
        |i| i.live = None,
        |i| i.live = Some((1, 3)),
    ),
    (
        "HistoryCreditZero",
        |i| i.credit = Some(0),
        |i| i.credit = None,
        |i| i.credit = Some(1),
    ),
    (
        "InsertRejected",
        |i| i.rejected_total = Some(2),
        |i| i.rejected_total = None,
        |i| i.rejected_total = Some(2),
    ),
    (
        "CollectionPaused",
        |i| i.paused = Some(true),
        |i| i.paused = None,
        |i| i.paused = Some(false),
    ),
    (
        "DiskLow",
        |i| i.disk_free = Some(19_000_000_000),
        |i| i.disk_free = None,
        |i| i.disk_free = Some(3_000_000_000_000),
    ),
    (
        "DiskLow",
        |i| i.growth_per_day = Some(1_000_000_000_000),
        |i| i.growth_per_day = None,
        |i| i.growth_per_day = Some(1),
    ),
    (
        "DiskSyncLate",
        |i| i.unsynced = Some((20 * MIN, 1)),
        |i| i.unsynced = None,
        |i| i.unsynced = Some((0, 0)),
    ),
    (
        "ClockOffset",
        |i| i.clock_offset_s = Some(500),
        |i| i.clock_offset_s = None,
        |i| i.clock_offset_s = Some(0),
    ),
    (
        "SeenOnNoOtherHigh",
        |i| i.shares = among_others([(8, Some(0.0)), (9, Some(0.5))]),
        |i| i.shares = among_others([(8, Some(0.0)), (9, None)]),
        |i| i.shares = among_others([(8, Some(0.0)), (9, Some(0.25))]),
    ),
    // collect asks its relay no more: `relay block`.
    (
        "SeenOnNoOtherHigh",
        |i| i.shares = among_others([(8, None), (9, Some(0.5))]),
        |i| i.shares = among_others([(8, None), (9, None)]),
        |i| i.shares = among_others([(8, None)]),
    ),
    (
        "BackupLate",
        |i| i.backup = backup(Some(27 * 3_600_000), Some(0)),
        |i| i.backup = backup(None, Some(0)),
        |i| i.backup = backup(Some(0), Some(0)),
    ),
    (
        "BackupVerifyFailed",
        |i| i.backup = backup(Some(0), Some(1)),
        |i| i.backup = backup(Some(0), None),
        |i| i.backup = backup(Some(0), Some(0)),
    ),
    (
        "RecordPartBroken",
        |i| i.record_parts_broken = Some(2),
        |i| i.record_parts_broken = None,
        |i| i.record_parts_broken = Some(0),
    ),
    (
        "DerivedLag",
        |i| i.behind = whole_but(&[("tags", 90_000_000)]),
        |i| i.behind = None,
        |i| i.behind = whole_but(&[]),
    ),
    (
        "ScrubFailed",
        |i| i.scrub_failed = Some(1),
        |i| i.scrub_failed = None,
        |i| i.scrub_failed = Some(0),
    ),
    // A fresh row with no key is a reading: no writer uses a limit.
    (
        "CommitSlow",
        |i| i.commit_limit_ms = Some(15_000),
        |i| (i.fresh, i.commit_limit_ms) = (false, None),
        |i| (i.fresh, i.commit_limit_ms) = (true, None),
    ),
    (
        "PartsHigh",
        |i| i.parts = Some(400.0),
        |i| i.parts = None,
        |i| i.parts = Some(87.0),
    ),
    (
        "ChainSlow",
        |i| i.chain = Some(0.6),
        |i| i.chain = None,
        |i| i.chain = Some(0.1),
    ),
    (
        "StatisticFailed",
        |i| i.failed = Some(vec![(failed("overlap", None), 7_200_000)]),
        |i| i.failed = None,
        |i| i.failed = Some(Vec::new()),
    ),
    (
        "DiscoveryFailed",
        |i| i.failed = Some(vec![(failed("discovery", None), 7_200_000)]),
        |i| i.failed = None,
        |i| i.failed = Some(Vec::new()),
    ),
];

// alerts::a_reading_that_fails_ends_no_alert. Property: while a rule fires, a tick that did not read its input leaves
// its row as it was, `since` and value included, with no change to post and the verdict as it was, also when that tick
// is the first of a new maintain; the first tick that reads the input with nothing wrong ends it. A rule that does not
// fire starts at no such tick. Every rule is in the table but these: the rows of `RefusedHigh`, `ListedRelayDown`,
// `RelayMapCycle`, `RoleLate` and `TextIndexStopped` (maintain keeps the stop in its row while ClickHouse is silent and
// over a restart), the waits of `ClickHouseBusy` and the prune of `PruneStands` always hold a value, maintain counts that of `EngineDown` itself, and
// `RoleDown` has `a_start_ends_no_role_down`, and `LiveStopped` has `live_that_stands_still_is_told`. `InsertRejected` ends 10 min after the last refusal (`one_refusal_one_message`), and the
// restarts of an engine have `an_engine_that_starts_again`. Source of truth: docs/spec/flow.md#alerts (the alert state:
// "a value that was not read ends no alert").
#[test]
fn a_reading_that_fails_ends_no_alert() {
    let mut names: Vec<&str> = INPUTS.iter().map(|r| r.0).collect();
    names.extend([
        "RefusedHigh",
        "ListedRelayDown",
        "RelayMapCycle",
        "EngineDown",
        "PostgresRestarts",
        "ClickHouseRestarts",
        "ClickHouseBusy",
        "PruneStands",
        "RoleDown",
        "RoleLate",
        "TextIndexStopped",
        "LiveStopped",
    ]);
    names.sort_unstable();
    names.dedup();
    let mut all: Vec<&str> = RULES.iter().map(|r| r.name).collect();
    all.sort_unstable();
    assert_eq!(names, all, "a rule that says nothing of its input");

    for (name, fire, unread, fine) in INPUTS {
        let mut i = calm();
        unread(&mut i);
        let blank = evaluate(&i, &Previous::default(), NOW);
        assert_eq!(firing(&blank.next), Vec::<&str>::new(), "{name}");
        let mut i = calm();
        let mut fired = evaluate(&i, &Previous::default(), NOW);
        fire(&mut i);
        let hold_ms = i64::try_from(rule(name).unwrap().hold_s).unwrap() * 1_000;
        let mut now = NOW + 10_000;
        fired = evaluate(&i, &fired.next, now);
        if firing(&fired.next).is_empty() {
            now += hold_ms;
            fired = evaluate(&i, &fired.next, now);
        }
        assert_eq!(firing(&fired.next), [name]);
        let before = row(&fired.next, name).clone();

        unread(&mut i);
        let rows = fired.next.rows().into_iter().cloned().collect();
        for start in [fired.next.clone(), Previous::restore(rows)] {
            let mut prev = start;
            for k in 1..=3 {
                let e = evaluate(&i, &prev, now + k * 10_000);
                assert_eq!(row(&e.next, name), &before, "{name}, tick {k}");
                assert!(e.changes.is_empty(), "{name}, tick {k}");
                assert_eq!(e.verdict, fired.verdict, "{name}, tick {k}");
                prev = e.next;
            }
            let mut i = i.clone();
            fine(&mut i);
            // It ends 10 min after the last refusal, or after the start of a maintain that saw none.
            let refusals = i64::from(name == "InsertRejected");
            let end = now + 40_000 + refusals * 10 * MIN;
            let e = evaluate(&i, &prev, end);
            assert_eq!(row(&e.next, name).resolved_at, Some(at(end)), "{name}");
            assert_eq!(e.changes.len(), 1, "{name}");
        }
    }
}

// alerts::a_start_ends_no_role_down. Property: a census that ends at each start, before its first tick, is down from
// its first tick missed: one post, through every session of a few seconds between; its first tick ends the alert, and
// so does a session of more than 30 s with no tick, which is `RoleLate` after 1 min more and then never both. Source of
// truth: docs/spec/flow.md#late-role; the rows and the sessions written here.
#[test]
fn a_start_ends_no_role_down() {
    let of = |now: i64, tick: i64, session: Option<i64>| {
        let live = session.map(|s| ("census".to_owned(), Some(at(s))));
        let sessions = Sessions {
            live: live.into_iter().collect(),
            ..Sessions::default()
        };
        with_census(census(tick, false), sessions, now)
    };
    let mut prev = Previous::default();
    let mut posts = Vec::new();
    let mut go = |now: i64, tick: i64, session: Option<i64>| {
        let e = evaluate(&of(now, tick, session), &prev, now);
        posts.extend(e.changes.iter().map(|c| (c.rule.name, c.row.state, now)));
        prev = e.next;
        (prev.firing(), std::mem::take(&mut posts))
    };
    let t = |s: i64| NOW + s * 1_000;
    assert_eq!(go(t(30), NOW, None), (vec![], vec![]));
    let fired = vec![("RoleDown", State::Firing, t(40))];
    assert_eq!(go(t(40), NOW, None), (vec!["RoleDown"], fired));
    for k in 5..60 {
        let session = (k % 3 == 0).then(|| t(k * 10 - 2));
        let still = (vec!["RoleDown"], vec![]);
        assert_eq!(go(t(k * 10), NOW, session), still, "{k}");
    }
    let session = Some(t(600));
    assert_eq!(go(t(630), NOW, session), (vec!["RoleDown"], vec![]));
    let ended = vec![("RoleDown", State::Resolved, t(640))];
    assert_eq!(go(t(640), NOW, session), (vec![], ended));
    let late = vec![("RoleLate", State::Firing, t(700))];
    assert_eq!(go(t(700), NOW, session), (vec!["RoleLate"], late));
    let well = vec![("RoleLate", State::Resolved, t(710))];
    assert_eq!(go(t(710), t(705), session), (vec![], well));
}

// alerts::an_engine_that_starts_again. Property (#2774): one new start of an engine is no alert, two in 10 min are one,
// which names the engine and the key of its memory; it ends when 10 min pass with fewer, not at a tick that could not
// read the start, and not because maintain itself is new. A second of rounding in the uptime of ClickHouse is no start.
// Source of truth: docs/spec/flow.md#alerts (`PostgresRestarts`, `ClickHouseRestarts`); the times by hand.
#[test]
fn an_engine_that_starts_again() {
    const START: i64 = NOW - 60 * MIN;
    let tick = |prev: &Previous, now: i64, postgres: Option<i64>, clickhouse: Option<i64>| {
        let i = Inputs {
            postgres_started_ms: postgres,
            clickhouse_started_ms: clickhouse,
            ..calm()
        };
        evaluate(&i, prev, now)
    };
    let none: [&str; 0] = [];
    let mut now = NOW;
    let mut e = tick(&Previous::default(), now, Some(START), Some(START));
    // The kernel ends a backend: PostgreSQL starts again, one time and a second one.
    now += MIN;
    e = tick(&e.next, now, Some(now), Some(START + 1_000));
    assert_eq!(firing(&e.next), none);
    let (first, second) = (now, now + 4 * MIN);
    e = tick(&e.next, second, Some(second), Some(START));
    assert_eq!(firing(&e.next), ["PostgresRestarts"]);
    assert_eq!(e.verdict.state, VerdictState::Fail);
    let change = &e.changes[0];
    assert_eq!(
        change.row.value.as_deref(),
        Some(
            "postgres started again 2 times in 10 min, most often for lack of memory: raise postgres in \
             [resources.memory_parts]"
        )
    );
    assert!(
        change
            .rule
            .fix
            .contains("postgres in [resources.memory_parts]")
    );
    assert_eq!(
        change.rule.commands(),
        [
            "docker compose logs postgres --tail 50",
            "bigbrotr config env && docker compose up -d"
        ]
    );
    // Not read, and then a maintain of its own start that knows no earlier one: the alert goes on.
    e = tick(&e.next, second + MIN, None, Some(START));
    assert_eq!(firing(&e.next), ["PostgresRestarts"]);
    let stored = row(&e.next, "PostgresRestarts").clone();
    let new = tick(
        &Previous::restore(vec![stored]),
        second + MIN,
        Some(second),
        Some(START),
    );
    assert_eq!(firing(&new.next), ["PostgresRestarts"]);
    // The first of the two is more than 10 min old.
    e = tick(&e.next, first + 10 * MIN, Some(second), Some(START));
    assert_eq!(firing(&e.next), ["PostgresRestarts"]);
    e = tick(&e.next, first + 10 * MIN + 1, Some(second), Some(START));
    assert_eq!(firing(&e.next), none);
}
