//! What a folder of an export holds.

#![allow(clippy::unwrap_used, clippy::panic)]

use std::collections::BTreeMap;
use std::path::PathBuf;

use bigbrotr_jobs::io::export::{Done, ExportCmd, Run};
use bigbrotr_jobs::stats::day;
use bigbrotr_jobs::stats::run::Job;
use bigbrotr_store::disk::DiskFreeMin;
use bigbrotr_store::governor::Full;
use bigbrotr_store::testkit::TempDb;

/// The insert day 2026-12-09.
const D: u16 = 20_796;

// Property: a folder has every event and every copy, each in the folder of its month, also those of a month of which the
// record has only a profile, a list or a request, whose kinds have a partition of their own. Source of truth: the rows
// written here, each with its month by `date -u`.
#[tokio::test]
async fn every_event_is_in_its_month() {
    let db = TempDb::new().await;
    let run = async |sql: &str| {
        let done = db.clickhouse().query_raw(sql).execute().await;
        done.unwrap_or_else(|e| panic!("{sql}: {e}"));
    };
    let record = [
        (1, 1_764_000_000, "2025-11"),
        (0, 1_764_000_001, "2025-11"),
        (10_002, 1_700_000_000, "2023-11"),
        (5, 1_500_000_000, "1970-01"),
        (62, 2_300_000_000_u64, "2040-01"),
        (1, 1_733_011_200, "2024-12"),
        (3, 1_733_011_199, "2024-11"),
    ];
    run("INSERT INTO relay_urls (id, url, network, host) VALUES (1, 'wss://a.example', 'clearnet', 1)").await;
    let mut want = BTreeMap::new();
    for (n, (kind, at, month)) in record.into_iter().enumerate() {
        let id = format!("unhex(repeat('{n:02x}', 32))");
        run(&format!(
            "INSERT INTO events (kind, pubkey, created_at, id, level, insert_day) \
             VALUES ({kind}, unhex(repeat('aa', 32)), {at}, {id}, 'full', {D})"
        ))
        .await;
        run(&format!(
            "INSERT INTO copy_changes (kind, created_at, id, relay_url_id, method, first) \
             VALUES ({kind}, {at}, {id}, 1, 'live', ({D}, toDateTime64({D} * 86400, 3), ''))"
        ))
        .await;
        for table in ["events", "copy_changes"] {
            *want.entry(format!("{table}/month={month}")).or_insert(0) += 1_u64;
        }
    }
    for table in day::tables_of_insert_days() {
        run(&format!(
            "INSERT INTO derived_state (tbl, done_insert_day, state) VALUES ('{table}', {D}, 'ok')"
        ))
        .await;
    }

    let out = PathBuf::from(env!("CARGO_TARGET_TMPDIR")).join(format!("export_{}", db.name()));
    let export = ExportCmd {
        out: out.clone(),
        kinds: Vec::new(),
        since: None,
        until: None,
        month: None,
        relay: None,
        format: Default::default(),
        after: None,
        graph: false,
        public: false,
        dry_run: false,
    };
    let job = Job {
        store: db.store(),
        postgres_url: &db.postgres_url(),
        disk_free_min: DiskFreeMin::Bytes(1),
        full: Full::Waits,
    };
    let of = Run {
        job,
        version: "0",
        commit: "0",
        site: "",
        name: None,
        signer: None,
        licence: None,
        networks: &[],
        ranks: false,
        now_ms: i64::from(D + 1) * 86_400_000,
    };
    let Done::Folder(doc) = export.run(of, &mut |_| ()).await.unwrap() else {
        panic!("a plan")
    };
    let mut rows = BTreeMap::new();
    for file in &doc.manifest.files {
        if let Some((folder, _)) = file.path.split_once("/part-")
            && folder.contains("/month=")
        {
            *rows.entry(folder.to_owned()).or_insert(0) += file.rows.unwrap();
        }
    }
    assert_eq!(rows, want);
    std::fs::remove_dir_all(out).unwrap();
}
