//! The operations commands on the engines of compose.yaml (lane store-ops): `rebuild` and
//! the repair after an unclean stop. The faults are planted with SQL written here. The checks read the documents of the
//! commands, and for the repair and the rebuilds also SQL written here from the rules of docs/spec/data.md.
#![allow(clippy::unwrap_used, clippy::panic)]

mod bulk;
mod governor;
mod join;
mod large;
mod rebuild;
mod repair;

use std::time::Duration;

use bigbrotr_core::keep::Rule;
use bigbrotr_core::permit::{Permit, Pool, PoolKind};
use bigbrotr_core::reading::End;
use bigbrotr_core::url::canonical;
use bigbrotr_core::verify::{Admitted, admit};
use bigbrotr_core::{Access, Event, KindRuns, Method, Received, RelayId, Window};
use bigbrotr_store::Store;
use bigbrotr_store::dedupe::Seen;
use bigbrotr_store::disk::DiskFreeMin;
use bigbrotr_store::ops::OpsReport;
use bigbrotr_store::testkit::{self, TempDb};
use bigbrotr_store::writer::{Judged, Reading, ReadingRows, What};
use serde_json::Value;

/// `disk_free_min` of 1 byte: the history guard is 1 byte, so every partition of a test has room.
pub(crate) const ROOM: DiskFreeMin = DiskFreeMin::Bytes(1);

/// 2026-12-09 23:59:59.900 UTC: the seal of the epoch of `record`.
pub const SEAL_MS: i64 = 1_796_860_799_900;
/// The W of that epoch: 5 min before the seal.
pub const W_MS: i64 = SEAL_MS - 300_000;

/// The ClickHouse part of `memory` GB in bytes, by docs/spec/config.md#shares: its need, and 69% of what the needs of
/// all services leave.
const fn clickhouse_part(gb: u64) -> u64 {
    1_342_177_280 + (gb * 1_000_000_000 - 2_866_489_088) * 69 / 100
}
/// 3.50 GB.
pub const SHARE_6GB: u64 = clickhouse_part(6);
/// 4.88 GB.
pub const SHARE_8GB: u64 = clickhouse_part(8);
/// 21.44 GB.
pub const SHARE_32GB: u64 = clickhouse_part(32);

/// The columns of a copy that this installation saw appear without auth, for one planted with SQL: the others are 0.
pub const COPY: &str = "(created_at, id, relay_url_id, method, first, kind)";

/// The copy of `e` that `relay` served, through the one door to the writer.
pub fn copy(e: &Event, relay: RelayId, recv_ms: i64) -> Admitted {
    received(e, relay, recv_ms).0
}

/// `copy`, and the live permit of its received bytes, from a pool of that size: collect sends the two to the chain
/// together.
pub fn received(e: &Event, relay: RelayId, recv_ms: i64) -> (Admitted, Permit) {
    let raw = e.to_json();
    let len = u64::try_from(raw.len()).unwrap();
    let r = Received {
        relay,
        method: Method::Live,
        access: Access::Anon,
        raw: raw.into(),
        recv_ms,
        permit: Pool::new(len, 0, 0).try_take(PoolKind::Live, len).unwrap(),
    };
    (
        admit(&r, &Rule::all(), 1 << 20, |_| None).unwrap(),
        r.permit,
    )
}

/// `n` relays in the registry of `db`.
pub async fn relays(db: &TempDb, n: usize) -> Vec<RelayId> {
    let mut out = Vec::new();
    for i in 0..n {
        let url = canonical(&format!("wss://relay{i}.example.com")).unwrap();
        out.push(db.store().relay_id(&url, "operator").await.unwrap());
    }
    out
}

/// Live, which heard `relay` for the minute before `until_ms`.
pub fn live(relay: RelayId, until_ms: i64) -> ReadingRows {
    testkit::heard(relay, until_ms - 60_000, until_ms)
}

/// A reading of `relay` that began a minute before `until_ms` and read all of `window` by then.
pub fn read(relay: RelayId, window: Window, until_ms: i64) -> ReadingRows {
    let reading = Reading {
        relay,
        started_ms: until_ms - 60_000,
        ended_ms: until_ms,
        of: What::past(window, End::Complete, None, Judged::default()),
        access: Access::Anon,
        kinds: KindRuns::all(),
        received: 0,
        rejected: Vec::new(),
        bytes: 0,
    };
    ReadingRows::new(&reading, &[]).unwrap()
}

/// The smallest time that holds `events`.
pub fn around(events: &[Event]) -> Window {
    let times = || events.iter().map(|e| e.created_at);
    Window {
        t_from: times().min().unwrap(),
        t_to: times().max().unwrap() + 1,
    }
}

/// A record with no fault, as collect writes it and then stops cleanly: one epoch in which two relays serve every event
/// of `events` and are heard live until W; then the clean-stop mark (`clean_stop`). Returns
/// the relays.
pub async fn record(db: &TempDb, events: &[Event]) -> Vec<RelayId> {
    let relays = relays(db, 2).await;
    let mut epoch = testkit::epoch(1);
    for (i, e) in events.iter().enumerate() {
        for &r in &relays {
            let recv = W_MS - 1_000 + i64::try_from(i).unwrap();
            epoch.push(copy(e, r, recv), Seen::New);
        }
    }
    for &r in &relays {
        epoch.push_reading(live(r, W_MS));
    }
    testkit::seal(&mut epoch, SEAL_MS, W_MS);
    db.writer().await.commit(&epoch).await.unwrap();
    clean_stop(db).await;
    relays
}

/// Sets the clean-stop mark, as the chain of collect does when it ends normally after its last acknowledged epoch
/// (docs/spec/statistics.md#clean-stop); the next take of the collect lock clears it.
pub async fn clean_stop(db: &TempDb) {
    db.postgres()
        .execute("UPDATE collect_stop SET clean = true", &[])
        .await
        .unwrap();
}

/// Ends the PostgreSQL session of the store of `db` from inside it, as a restart of PostgreSQL ends it: the server
/// answers with the end of the session (57P01) and closes it.
pub async fn end_session(db: &TempDb) {
    let e = db
        .postgres()
        .batch_execute("SELECT pg_terminate_backend(pg_backend_pid())")
        .await
        .unwrap_err();
    assert_eq!(
        e.code(),
        Some(&tokio_postgres::error::SqlState::ADMIN_SHUTDOWN),
        "{e}"
    );
}

/// A second store on the database pair of `db`, with a PostgreSQL connection of its own.
pub async fn another_store(db: &TempDb) -> Store {
    let ch = std::env::var("BB_TEST_CLICKHOUSE")
        .unwrap_or_else(|_| "http://bigbrotr:bigbrotr@127.0.0.1:18123".to_owned());
    let pg = std::env::var("BB_TEST_POSTGRES")
        .unwrap_or_else(|_| "postgres://bigbrotr:bigbrotr@127.0.0.1:15432/postgres".to_owned());
    Store::connect(
        &format!("{}/{}", ch.trim_end_matches('/'), db.name()),
        &format!("{}/{}", pg.rsplit_once('/').unwrap().0, db.name()),
    )
    .await
    .unwrap()
}

/// Writes 3 rows of `generateRandom` with a fixed seed into `table`. `is_void` of `list_span` is the mark of a deleted row,
/// which the engine takes as 0 or 1 alone. A row of `readings` is one of live that is whole, and a copy is none of an import:
/// with any other the constraints of the tables bind the random numbers to each other.
pub async fn random_rows(db: &TempDb, table: &str) {
    let structure: String = db
        .clickhouse()
        .query(
            "SELECT arrayStringConcat(groupArray(concat('`', name, '` ', if(name = 'is_void', 'Bool', type))), ', ') FROM system.columns \
             WHERE database = currentDatabase() AND table = ? AND default_kind NOT IN ('MATERIALIZED', 'ALIAS')",
        )
        .bind(table)
        .fetch_one()
        .await
        .unwrap();
    let row = match table {
        "readings" | "tray_readings" => {
            "* REPLACE ('live' AS looks_at, 'complete' AS outcome, '' AS reason)"
        }
        "tray_copy_changes" => "* REPLACE ('req' AS method, 0 AS import_id)",
        _ => "*",
    };
    db.clickhouse()
        .query(&format!(
            "INSERT INTO `{table}` SELECT {row} FROM generateRandom('{}', 618, 8, 2) LIMIT 3",
            structure.replace('\'', "\\'")
        ))
        .execute()
        .await
        .unwrap();
}

/// The JSON of a report, as `--json` prints it.
pub fn json(report: &OpsReport) -> String {
    serde_json::to_string(report).unwrap()
}

/// The places where `value` breaks `schema`, as JSON Schema 2020-12 reads the keywords that schemars writes:
/// `$ref`, `anyOf`, `type`, `enum`, `const`, `properties`, `additionalProperties`, `required`, `items`, `minimum`. A key
/// that neither of the two names is an error too: every printed key must be in the committed schema.
pub fn schema_errors(root: &Value, schema: &Value, value: &Value, at: &str) -> Vec<String> {
    if let Some(r) = schema.get("$ref").and_then(Value::as_str) {
        let target = root.pointer(r.trim_start_matches('#')).unwrap();
        return schema_errors(root, target, value, at);
    }
    if let Some(any) = schema.get("anyOf").and_then(Value::as_array) {
        return if any
            .iter()
            .any(|s| schema_errors(root, s, value, at).is_empty())
        {
            Vec::new()
        } else {
            vec![format!("{at}: matches no anyOf branch")]
        };
    }
    let mut errors = Vec::new();
    if let Some(t) = schema.get("type") {
        let types: Vec<&str> = match t {
            Value::String(s) => vec![s.as_str()],
            Value::Array(a) => a.iter().filter_map(Value::as_str).collect(),
            _ => Vec::new(),
        };
        if !types.iter().any(|t| is_type(value, t)) {
            errors.push(format!("{at}: {value} is not {types:?}"));
        }
    }
    if let Some(list) = schema.get("enum").and_then(Value::as_array)
        && !list.contains(value)
    {
        errors.push(format!("{at}: {value} is not one of {list:?}"));
    }
    if let Some(c) = schema.get("const")
        && c != value
    {
        errors.push(format!("{at}: {value} is not {c}"));
    }
    if let (Some(min), Some(n)) = (
        schema.get("minimum").and_then(Value::as_f64),
        value.as_f64(),
    ) && n < min
    {
        errors.push(format!("{at}: {n} is below {min}"));
    }
    if let Some(object) = value.as_object() {
        let properties = schema.get("properties").and_then(Value::as_object);
        for key in schema
            .get("required")
            .and_then(Value::as_array)
            .into_iter()
            .flatten()
            .filter_map(Value::as_str)
        {
            if !object.contains_key(key) {
                errors.push(format!("{at}.{key}: required and missing"));
            }
        }
        for (key, v) in object {
            // The schema of the values, for a map with keys of any name.
            let any = schema.get("additionalProperties").filter(|s| s.is_object());
            match properties.and_then(|p| p.get(key)).or(any) {
                Some(sub) => errors.extend(schema_errors(root, sub, v, &format!("{at}.{key}"))),
                None => errors.push(format!("{at}.{key}: not in the schema")),
            }
        }
    }
    if let (Some(items), Some(list)) = (schema.get("items"), value.as_array()) {
        for (i, v) in list.iter().enumerate() {
            errors.extend(schema_errors(root, items, v, &format!("{at}[{i}]")));
        }
    }
    errors
}

fn is_type(value: &Value, t: &str) -> bool {
    match t {
        "null" => value.is_null(),
        "boolean" => value.is_boolean(),
        "integer" => value.is_u64() || value.is_i64(),
        "number" => value.is_number(),
        "string" => value.is_string(),
        "array" => value.is_array(),
        "object" => value.is_object(),
        _ => false,
    }
}

/// The end of each wait of a test. Without it a wait for something that does not come hangs the run and never turns it red; the
/// worst stall of the dev disk seen is 120 s, and this is far above it.
const TEST_WAIT_MAX: Duration = Duration::from_secs(1_800);

/// The output of `wait`, or a panic that says `what` did not happen when `TEST_WAIT_MAX` ends first.
pub(crate) async fn within<T>(what: &str, wait: impl Future<Output = T>) -> T {
    tokio::time::timeout(TEST_WAIT_MAX, wait)
        .await
        .unwrap_or_else(|_| panic!("{what}: not in {TEST_WAIT_MAX:?}"))
}
