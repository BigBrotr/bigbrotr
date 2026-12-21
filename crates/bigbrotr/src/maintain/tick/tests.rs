#![allow(clippy::unwrap_used, clippy::panic)]

use bigbrotr_store::pg::rows::alert_state;
use bigbrotr_store::pg::rows::governor as row;
use bigbrotr_store::pg::rows::role_status::{Role, State};
use bigbrotr_store::testkit::TempDb;

use super::*;
use crate::alerts::notify::Targets;
use crate::status::tests::{NOW, at, derived, governor, part};

/// The `governor` row at `row_ms` with the part of a collect that ticked at `part_ms` and runs since before `NOW`.
fn collect(row_ms: i64, part_ms: i64) -> row::Governor {
    let mut p = part(part_ms);
    p["since_ms"] = (NOW - 3_600_000).into();
    governor(row_ms, Some(p))
}

// maintain::tick_writes_its_row (part of #625). Property: on the engines of compose.yaml, each tick of injected time
// takes the shared schema lock, writes the status row of maintain (`running`, its heartbeat at the tick, its start
// `since`), and evaluates the rules on the rows: a collect whose part is 31 s old fires `RoleDown`, and a fresh part
// resolves it. A clean stop writes `stopped`, which `RoleDown` (collect's judgement of maintain) does not take as down
// however old, while a `running` row 31 s old is down. A tick never writes `alert_state`: the rows wait for #2042.
// Source of truth: docs/spec/code.md#roles (the 10 s tick), docs/spec/data.md#postgresql (`role_status`, `stopped` at
// a clean stop), docs/spec/flow.md#alerts, the rows read back here.
#[tokio::test]
async fn tick_writes_its_row() {
    let db = TempDb::new().await;
    let mut m = Maintain {
        store: db.store(),
        coordination: Coordination::connect(&db.postgres_url()).await.unwrap(),
        derived: derived(),
        listed: None,
        target: false,
        disk_free_min: DiskFreeMin::Auto,
        boot_id: None,
        since: at(NOW - 60_000),
        previous: Previous::default(),
        courier: Courier::new(
            Targets::default(),
            "attic".into(),
            Duration::from_secs(86_400),
        )
        .unwrap(),
        lock: None,
        // The test waits for the lock, never for a time (docs/spec/code.md#flaky).
        lock_wait: Duration::from_secs(86_400),
    };
    let firing = |m: &Maintain<'_>| -> Vec<String> {
        m.previous
            .rows()
            .into_iter()
            .filter(|r| r.state == alert_state::State::Firing)
            .map(|r| r.alert.clone())
            .collect()
    };
    let mut reader = Coordination::connect(&db.postgres_url()).await.unwrap();
    for (now, part_ms, down) in [
        (NOW, NOW - 1_000, false),
        (NOW + 40_000, NOW + 9_000, true),
        (NOW + 50_000, NOW + 49_000, false),
    ] {
        row::upsert(db.postgres(), &collect(now, part_ms))
            .await
            .unwrap();
        m.tick(at(now)).await;
        assert!(m.lock.is_some(), "no schema lock at {now}");
        let roles = reader.snapshot(0).await.unwrap().roles;
        assert_eq!(roles.len(), 1);
        assert_eq!(
            (roles[0].role, roles[0].state, roles[0].at, roles[0].since),
            (Role::Maintain, State::Running, at(now), at(NOW - 60_000))
        );
        assert_eq!(
            firing(&m),
            if down {
                vec!["RoleDown".to_owned()]
            } else {
                Vec::new()
            },
            "at {now}"
        );
    }
    let written: i64 = db
        .postgres()
        .query_one("SELECT count(*) FROM alert_state", &[])
        .await
        .unwrap()
        .get(0);
    assert_eq!(written, 0);

    m.status(at(NOW + 60_000), State::Stopped).await;
    let roles = reader.snapshot(0).await.unwrap().roles;
    assert_eq!(roles[0].state, State::Stopped);
    assert_eq!(alerts::maintain_down(&roles, NOW + 86_400_000), None);
    m.status(at(NOW + 70_000), State::Running).await;
    let roles = reader.snapshot(0).await.unwrap().roles;
    assert_eq!(
        alerts::maintain_down(&roles, NOW + 101_000).as_deref(),
        Some("maintain status row 31 s old")
    );
    if let Some(lock) = m.lock.take() {
        lock.release().await.unwrap();
    }
}
