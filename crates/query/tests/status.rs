//! The status of the installation (docs/spec/api.md#res-status) from the rows of PostgreSQL: no test here has a
//! ClickHouse client.
#![allow(clippy::unwrap_used, clippy::panic)]

use std::time::{Duration, SystemTime, UNIX_EPOCH};

use bigbrotr_core::doc::{AccessMode, RoleState, VerdictState};
use bigbrotr_core::service::Service;
use bigbrotr_query::status::{Limits, Unread, serve_fields};
use bigbrotr_query::{Query, ReadError};
use bigbrotr_store::coordination::Coordination;
use bigbrotr_store::lookup::Relays;
use bigbrotr_store::pg::rows::governor::{self, Bulk, Governor, Guard, Live};
use bigbrotr_store::pg::rows::role_status::{Role, RoleStatus, State};
use bigbrotr_store::testkit::TempDb;
use serde_json::json;

/// A time of the test, so that no case reads the clock.
fn now() -> SystemTime {
    UNIX_EPOCH + Duration::from_secs(1_810_112_043)
}

const LIMITS: Limits = Limits {
    bandwidth: None,
    live_pool: 16_000_000,
    cold_quota: 200_000_000,
    transfer_per_month: None,
    new_connections_per_second: 20,
    collect_memory: 2_000_000_000,
    clickhouse_memory: 5_000_000_000,
    postgres_memory: 300_000_000,
    collects: false,
    runs_census: true,
    asks_history: true,
    records_relays: true,
    rules: &[],
    disk: || None,
    relays: Relays::Discovered,
};

/// The row that the governor writes where no collect is to run.
fn row() -> Governor {
    Governor {
        at: now(),
        credit: 1 << 29,
        cap: 1 << 30,
        live: Live::Reading,
        bulk: Bulk::MayStart,
        guard: Guard::None,
        p: Some(7.0),
        m: None,
        l: None,
        delayed: 0,
        rejected: 0,
        disk_free: 212_118_002_176,
        wanted: 0,
        reason: "calm: credit up".to_owned(),
        stages: json!({ "store": { "tables_bytes": 312_004_118u64, "volume_bytes": 500_000_000_000u64,
                                   "disk_free_min_bytes": 10_000_000_000u64 } }),
    }
}

/// A tick of `role`, at which maintain has evaluated the rules.
async fn role(c: &Coordination, role: Role, ago_s: u64) {
    let at = now() - Duration::from_secs(ago_s);
    let evaluated_ms = bigbrotr_core::unix_ms(at);
    let fields = json!({ "evaluated_ms": evaluated_ms });
    c.upsert_role_status(&RoleStatus {
        role,
        at,
        state: State::Running,
        since: at,
        fields: fields.as_object().unwrap().clone(),
    })
    .await
    .unwrap();
}

// Property (`query::status_without_clickhouse`): a connection to PostgreSQL alone gives the status, with the state of
// each role from its heartbeat and `null` for what no row holds, also with no row of a role; an installation whose
// governor wrote no row is an error that names the role to start, not an empty status. Source of truth: the rows
// written here, docs/spec/api.md#res-status and the 3 ticks of docs/spec/flow.md#status.
#[tokio::test]
async fn status_without_clickhouse() {
    let db = TempDb::new().await;
    let mut c = Coordination::connect(&db.postgres_url()).await.unwrap();
    let old = "UPDATE schema_migrations SET applied = now() - interval '1 day'";
    db.postgres().batch_execute(old).await.unwrap();
    let none = Query::status(&mut c, &LIMITS, now()).await;
    let why = match none {
        Err(ReadError::Status { why, writer }) => (why, writer),
        other => panic!("{other:?}"),
    };
    assert_eq!(why, (Unread::NoRow, Service::Maintain));

    governor::upsert(db.postgres(), &row()).await.unwrap();
    let alone = Query::status(&mut c, &LIMITS, now()).await.unwrap();
    // no maintain has evaluated a rule, so nothing says that all is well
    assert_eq!(alone.verdict.state, VerdictState::Unknown);
    assert_eq!(
        alone.verdict.value.as_deref(),
        Some("maintain does not run")
    );
    assert!(alone.roles.census.is_none() && alone.roles.maintain.is_none());

    role(&c, Role::Census, 30).await;
    role(&c, Role::Maintain, 31).await;
    let doc = Query::status(&mut c, &LIMITS, now()).await.unwrap();
    assert_eq!(doc.roles.census.unwrap().state, RoleState::Running);
    assert_eq!(doc.roles.maintain.unwrap().state, RoleState::Stale);
    assert_eq!(doc.verdict.state, VerdictState::Fail);
    assert_eq!(doc.verdict.reason.as_deref(), Some("RoleDown"));
    assert_eq!(
        (doc.collects, doc.disk.unwrap().used_bytes),
        (false, 312_004_118)
    );
    let keys = (doc.config_hash, doc.config_applied, doc.generated_current);
    assert_eq!(keys, (None, None, None));

    // `status::serve_row`: serve has the fields of its last tick, and one that missed 3 ticks is the reason alone
    role(&c, Role::Maintain, 1).await;
    for (ago_s, state, verdict) in [
        (30, RoleState::Running, VerdictState::Ok),
        (31, RoleState::Stale, VerdictState::Fail),
    ] {
        let at = now() - Duration::from_secs(ago_s);
        c.upsert_role_status(&RoleStatus {
            role: Role::Serve,
            at,
            state: State::Running,
            since: at,
            fields: serve_fields("127.0.0.1:7070", AccessMode::Public, 7),
        })
        .await
        .unwrap();
        let doc = Query::status(&mut c, &LIMITS, now()).await.unwrap();
        let serve = doc.roles.serve.unwrap();
        assert_eq!((serve.state, doc.verdict.state), (state, verdict));
        assert_eq!(serve.listen, "127.0.0.1:7070");
        assert_eq!((serve.access_mode, serve.requests), (AccessMode::Public, 7));
    }
}
