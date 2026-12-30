//! The reference screens of `doctor`, `backup`, `restore`, `prune`, `reconcile` and `scrub`, each in a calm state, on
//! its first run and at a bad moment, and what a screen cannot say. Their documents are written here as JSON.
#![allow(clippy::unwrap_used)]

use bigbrotr_core::doc::Sightings;
use bigbrotr_store::ops::backup::RunDoc;
use bigbrotr_store::ops::backup::verify::VerifyDoc;
use bigbrotr_store::ops::doctor::DoctorDoc;
use bigbrotr_store::ops::prune::PruneDoc;
use bigbrotr_store::ops::reconcile::ReconcileDoc;
use bigbrotr_store::ops::restore::RestoreDoc;
use bigbrotr_store::ops::scrub::ScrubDoc;
use serde::de::DeserializeOwned;
use serde_json::{Value, json};

use super::super::doctor::doctor;
use super::super::prune::prune;
use super::super::screens::{PIPE, Reference, TTY};
use super::{backup_run, backup_verify, reconcile, restore, scrub};
use crate::cli::Style;
use crate::machine::probe::{Measured, Need, Short};

/// The largest count of a screen: 13 digits.
const MOST: u64 = 9_999_999_999_999;
/// The name of a table of 40 characters.
const TABLE: &str = "a_table_with_a_name_of_forty_characters_";

fn read<T: DeserializeOwned>(doc: Value) -> T {
    serde_json::from_value(doc).unwrap()
}

/// The document of docs/spec/cli.md#doctor, with the keys that this release has.
fn healthy() -> Value {
    json!({
        "format": "bigbrotr.doctor/1", "ok": true,
        "engines": { "clickhouse": { "reachable": true, "version": "26.8.59.11" },
                     "postgres": { "reachable": true, "version": "18.1" } },
        "schema": { "clickhouse": { "applied": 14, "expected": 14, "hashes_match": true },
                    "postgres": { "applied": 9, "expected": 9, "hashes_match": true }, "statistics": true, "views": true },
        "config": { "path": "bigbrotr.toml", "hash": "5e1d07c2", "valid": true, "config_applied": true,
                    "generated_current": true },
        "census": { "last_round_ms": 1_810_625_700_000_i64 },
        "data": { "exact": true, "events": 857_204_118, "sightings":
                  { "count": 8_301_557_004_u64, "count_at_most": null, "relays": 1688, "first_seen_ms": 1_810_113_101_000_i64,
                    "last_seen_ms": 1_810_598_289_000_i64, "span_s": 485_188, "as_of": "2027-05-17", "so_far_ms": null,
                    "missing": {} } },
        "invariants": { "sightings_without_event": 0, "events_without_sighting": 0, "sessions_beyond_data": 0,
                        "cursors_beyond_acknowledged": 0, "relays_missing_in_clickhouse": 0,
                        "identity_sequences_behind_data": 0 },
        "invariants_checked_to": "2027-05-17", "detached_parts": 0,
        "parts": { "snapshot_ms": 1_810_609_200_000_i64, "uncovered": 0 },
        "disk": { "free_bytes": 3_190_000_000_000_u64, "free_ratio": 0.886, "refuse_bytes": 31_000_000_000_u64,
                  "collection_guard_bytes": 41_300_000_000_u64, "history_guard_bytes": 51_700_000_000_u64,
                  "epoch_sync": "once" },
        "backup": { "target": "s3", "last_ok_ms": 1_810_624_200_000_i64,
                    "verify": { "cycle_done": 41, "cycle_total": 112, "last_failure_ms": null,
                                "last_proven_ms": 1_809_587_400_000_i64, "unproven": 0 } },
        "setup": [], "findings": [],
        "summary": { "ok": 13, "warn": 0, "fail": 0 }
    })
}

/// `healthy` with the keys of `changed` in place of its own.
fn with(mut doc: Value, changed: Value) -> Value {
    for (key, value) in changed.as_object().unwrap() {
        doc[key] = value.clone();
    }
    doc
}

/// The second example of docs/spec/cli.md#doctor: a record that lost rows, and a prune that stopped.
fn problem() -> Value {
    let mut doc = with(
        healthy(),
        json!({
            "ok": false,
            "findings": [
                { "key": "invariants.cursors_beyond_acknowledged", "severity": "problem",
                  "detail": "41 cursors claim live events that the record does not hold: the record lost rows after they \
                             were acknowledged, or a restore was partial",
                  "fix": [ bigbrotr_store::ops::doctor::RECONCILE,
                           "bigbrotr doctor --report > report.json: if it comes back after reconcile, open an issue and attach the file" ] },
                { "key": "prune", "severity": "warning",
                  "detail": "prune in progress: months 2024-11 → 2024-12, step 2 of 3",
                  "fix": [ "the next start of maintain finishes it; bigbrotr prune finishes it before its own action" ] }
            ],
            "prune": { "id": 7, "what": "months", "months": [202_411, 202_412], "step": 2 },
            "summary": { "ok": 12, "warn": 1, "fail": 1 }
        }),
    );
    doc["invariants"]["cursors_beyond_acknowledged"] = 41.into();
    doc["invariants"]["events_without_sighting"] = 6.into();
    doc
}

/// `doctor` right after `migrate` on a new installation.
fn first_doctor() -> Value {
    let mut doc = with(
        healthy(),
        json!({
            "census": { "last_round_ms": null },
            "data": { "exact": true, "events": 0, "sightings":
                      { "count": 0, "count_at_most": null, "relays": 0, "first_seen_ms": null, "last_seen_ms": null, "span_s": null, "as_of": null,
                        "so_far_ms": 1_810_625_990_000_i64, "missing": {} } },
            "setup": [ { "id": "backup", "state": "none", "fix": [] }, { "id": "notify", "state": "off", "fix": [] },
                       { "id": "heartbeat", "state": "off", "fix": [] },
                       { "id": "ranking", "state": "off", "fix": [] } ],
            "summary": { "ok": 11, "warn": 0, "fail": 0 }
        }),
    );
    for key in ["invariants_checked_to", "parts", "backup"] {
        doc.as_object_mut().unwrap().remove(key);
    }
    doc
}

/// `first_doctor` with more rows of sightings than a first read counts.
fn first_hours() -> Value {
    let mut doc = first_doctor();
    let of = Sightings::at_most(15_204_118, 1_810_625_990_000);
    doc["data"] = json!({ "exact": true, "events": 431_220, "sightings": of });
    doc
}

/// A record over the bound of a look, and a backup folder that Docker made (docs/spec/cli.md#doctor-bound).
fn sampled() -> Value {
    let folder = "/mnt/usb/bigbrotr-backups";
    with(
        healthy(),
        json!({
            "ok": false,
            "data": { "exact": false, "events": 857_204_118, "sightings":
                      { "count": 8_301_557_004_u64, "count_at_most": null, "relays": null, "first_seen_ms": null, "last_seen_ms": null,
                        "span_s": null, "as_of": "2027-05-17", "so_far_ms": null,
                        "missing": { "relays": "not_yet", "first_seen_ms": "not_yet", "last_seen_ms": "not_yet",
                                     "span_s": "not_yet" } } },
            "invariants_part": { "epochs": 4_012, "epochs_checked": 16, "events_checked": 512 },
            "wrong_folders": [ folder ],
            "findings": [
                { "key": "wrong_folders", "severity": "problem",
                  "detail": format!("the folder {folder} is owned by uid 0, not by BIGBROTR_UID 1000"),
                  "fix": [ "is its disk mounted? If not, mount it, then: docker compose restart --no-deps clickhouse maintain",
                           format!("sudo chown -R 1000:1000 {folder}") ] }
            ],
            "summary": { "ok": 13, "warn": 0, "fail": 1 }
        }),
    )
}

/// An edit of the file that no role runs yet (docs/spec/config.md#reload).
fn not_applied() -> Value {
    let mut doc = healthy();
    doc["config"]["config_applied"] = false.into();
    doc["config"]["generated_current"] = false.into();
    let left = "not applied: collect, census, serve, maintain · generated files stale";
    let fix = bigbrotr_store::ops::apply_steps();
    doc["findings"] =
        json!([{ "key": "config", "severity": "warning", "detail": left, "fix": fix }]);
    doc["summary"]["warn"] = 1.into();
    doc
}

/// `sampled` with its folder right.
fn sampled_well() -> Value {
    let mut doc = sampled();
    doc["ok"] = true.into();
    doc["findings"] = json!([]);
    doc["summary"]["fail"] = 0.into();
    doc.as_object_mut().unwrap().remove("wrong_folders");
    doc
}

fn largest_doctor() -> Value {
    let all = |doc: &Value| -> Value {
        let keys = doc.as_object().unwrap().keys();
        keys.map(|k| (k.clone(), Value::from(MOST))).collect()
    };
    let mut doc = with(
        problem(),
        json!({
            "events_kept_by_prune": MOST, "detached_parts": MOST,
            "invariants_not_checked": { "from": "2027-05-15", "to": "2027-05-17" },
            "schema": { "clickhouse": { "applied": 13, "expected": 14, "hashes_match": false },
                        "postgres": { "applied": 8, "expected": 9, "hashes_match": false }, "statistics": false,
                        "views": false },
            "data": { "exact": true, "events": MOST, "sightings":
                      { "count": MOST, "count_at_most": null, "relays": MOST, "first_seen_ms": 1_577_836_800_000_i64,
                        "last_seen_ms": 2_208_988_799_000_i64, "span_s": 631_151_999, "as_of": "2039-12-31",
                        "so_far_ms": null, "missing": {} } },
            "parts": { "snapshot_ms": 1_810_609_200_000_i64, "uncovered": MOST },
            "disk": { "free_bytes": MOST, "free_ratio": 0.999_999, "refuse_bytes": MOST,
                      "collection_guard_bytes": MOST, "history_guard_bytes": MOST,
                      "epoch_sync": "each_insert" },
            "backup": { "target": "file", "last_ok_ms": 1_810_624_200_000_i64,
                        "verify": { "cycle_done": 4000, "cycle_total": 4000, "last_proven_ms": null, "unproven": 4000,
                                    "last_failure_ms": 1_810_624_200_000_i64 } }
        }),
    );
    doc["invariants"] = all(&doc["invariants"]);
    let finding = |key: &str, fix: Value| json!({ "key": key, "severity": "problem", "detail": "d ".repeat(90), "fix": fix });
    doc["findings"] = json!([
        finding(
            "backup.verify",
            json!([format!("bigbrotr backup run: {}", "e ".repeat(60))])
        ),
        finding(
            "parts.uncovered",
            json!([format!(
                "rsync -aHAXn --itemize-changes /{}",
                "f".repeat(120)
            )])
        )
    ]);
    doc
}

/// The healthy document with the probe of `doctor --probe` on `host`, for the default relays.
fn probed(host: &Measured, strict: bool) -> Value {
    let mut doc: DoctorDoc = read(healthy());
    let need = Need::of_the_network();
    let (probe, mut short) = host.judge(Some(&need));
    short.extend(host.memory_short(&need));
    doc.probed(
        probe,
        short.into_iter().map(Short::finding).collect(),
        strict,
    );
    serde_json::to_value(doc).unwrap()
}

fn doctors() -> Vec<Reference> {
    let of =
        |name, doc: Value| Reference::new(name, "bigbrotr doctor", &read::<DoctorDoc>(doc), doctor);
    let with_probe = |name, host: Measured| {
        let doc = read::<DoctorDoc>(probed(&host, false));
        Reference::new(name, "bigbrotr doctor --probe", &doc, doctor)
    };
    vec![
        of("doctor/doctor", healthy()),
        of("doctor/first", first_doctor()),
        of("doctor/first-hours", first_hours()),
        of("doctor/problem", problem()),
        of("doctor/sample", sampled_well()),
        of("doctor/not-applied", not_applied()),
        of("doctor/wrong-folder", sampled()),
        of("doctor/largest", largest_doctor()),
        with_probe("doctor/probe", Measured::fast("./data")),
        with_probe("doctor/slow-disk", Measured::hdd("./data")),
        with_probe("doctor/busy-disk", Measured::busy("./data")),
    ]
}

fn expired(backups: u64, incomplete: u64, pieces: u64) -> Value {
    json!({ "backups": backups, "incomplete": incomplete, "pieces": pieces })
}

/// The run of docs/spec/cli.md#backup.
fn run() -> Value {
    json!({
        "format": "bigbrotr.backup.run/1", "ok": true, "id": "2027-05-16T0911Z", "tag": null,
        "target": "file:///mnt/usb/bigbrotr-backups",
        "expiry_before": expired(0, 1, 1), "expiry_after": expired(2, 0, 9),
        "postgres": { "tables": 14, "rows": 41_204, "bytes": 1_204_118 },
        "tables": [
            { "table": "events", "partitions": 6, "bases": [], "increments": ["202705", "202704"] },
            { "table": "sightings", "partitions": 6, "bases": [], "increments": ["202705", "202704"] },
            { "table": "transitions", "partitions": 6, "bases": [], "increments": [] },
            { "table": "samples", "partitions": 2, "bases": ["202705"], "increments": ["202704"] }
        ],
        "config": ["bigbrotr.toml", ".env"], "pieces": 31, "pieces_shared": 4,
        "bytes_written": 612_004_118, "elapsed_s": 22, "unreadable": [],
        "room": { "used_bytes": 96_612_004_118_u64, "free_bytes": 903_387_995_882_u64,
                  "in_30_days_bytes": 114_900_000_000_u64, "kept_days": 35 }
    })
}

fn first_run() -> Value {
    let months: Vec<String> = (1..=12).rev().map(|m| format!("2026{m:02}")).collect();
    with(
        run(),
        json!({
            "expiry_before": expired(0, 0, 0), "expiry_after": expired(0, 0, 0), "tag": "pre-0.5.0",
            "tables": [ { "table": "events", "partitions": 12, "bases": months, "increments": [] } ],
            "config": [], "pieces": 12, "pieces_shared": 0, "bytes_written": 96_004_000_000_u64, "elapsed_s": 5_161,
            "room": { "used_bytes": 96_004_000_000_u64, "free_bytes": null, "in_30_days_bytes": null,
                      "kept_days": null }
        }),
    )
}

fn largest_run() -> Value {
    let months: Vec<String> = (1..=99).map(|n| format!("20{n:02}12")).collect();
    let expired = expired(MOST, MOST, MOST);
    with(
        run(),
        json!({
            "tag": "t".repeat(64), "target": format!("s3://{}/{}", "b".repeat(63), "p".repeat(200)),
            "expiry_before": expired, "expiry_after": expired,
            "postgres": { "tables": MOST, "rows": MOST, "bytes": MOST },
            "tables": [ { "table": TABLE, "partitions": MOST, "bases": months, "increments": months } ],
            "config": ["c".repeat(100), "bigbrotr.toml", ".env", "more"], "pieces": MOST, "pieces_shared": MOST,
            "bytes_written": MOST, "elapsed_s": 999_999,
            "unreadable": [ { "id": "2027-05-15T0911Z", "bigbrotr": null },
                            { "id": "2027-05-14T0911Z", "bigbrotr": "9".repeat(100) } ],
            "room": { "used_bytes": MOST, "free_bytes": 1, "in_30_days_bytes": u64::MAX,
                      "kept_days": 3_650 }
        }),
    )
}

/// The daily step of docs/spec/cli.md#backup.
fn verified() -> Value {
    json!({
        "format": "bigbrotr.backup.verify/1", "ok": true, "backup": "2027-05-16T0911Z",
        "partitions": [ proof("events", "202611", 74_118_904, 10_000), read_alone("events", "202403", 61_004_117),
                        read_alone("events", "202404", 60_971_230) ], "no_room": [],
        "postgres": [ { "table": "relay", "rows": 21_604, "loaded": 21_604, "ok": true, "detail": null },
                      { "table": "cursor", "rows": 3_604, "loaded": 3_604, "ok": true, "detail": null } ],
        "config_missing": [], "unwritten": null, "cycle": 3, "cycle_done": 42, "cycle_total": 112
    })
}

fn read_alone(table: &str, partition: &str, rows: u64) -> Value {
    with(
        proof(table, partition, rows, 0),
        json!({ "way": "read", "restored": null, "bytes": 0 }),
    )
}

fn proof(table: &str, partition: &str, rows: u64, sampled: u64) -> Value {
    json!({ "table": table, "partition": partition, "piece": "2027-04-01T0910Z", "chain": 15, "way": "restore",
            "rows": rows,
            "restored": rows, "bytes": 26_400_000_000_u64, "sampled": sampled, "ok": true, "detail": null })
}

fn failed_proof() -> Value {
    let bad = |mut proof: Value, restored: Option<u64>, detail: &str| {
        proof["ok"] = false.into();
        proof["restored"] = restored.into();
        proof["detail"] = detail.into();
        proof
    };
    let mut postgres = verified()["postgres"].clone();
    postgres[1]["ok"] = false.into();
    postgres[1]["loaded"] = Value::Null;
    postgres[1]["detail"] = "blake3: the file is not the one of the manifest".into();
    with(
        verified(),
        json!({
            "ok": false,
            "stop": { "state": "safe", "detail": "the next run proves first what this one had not reached" },
            "partitions": [
                proof("events", "202611", 74_118_904, 10_000),
                proof("events", "202612", 71_204_118, 10_000),
                bad(proof("events", "202701", 80_410_771, 0), Some(80_410_769), "count: 2 rows are missing"),
                bad(proof("sightings", "202611", 640_118_904, 0), None,
                    "file: pieces/sightings/202611/2027-04-01T0910Z/data/bigbrotr/sightings/202611_1_9_2/data.bin is \
                     not at the target"),
            ],
            "no_room": [ { "table": "sightings", "partition": "202612", "bytes": 96_000_000_000_u64 } ],
            "postgres": postgres,
            "config_missing": ["config/bigbrotr.toml"], "cycle_done": 44
        }),
    )
}

/// A target that a person made read-only.
fn unwritten_proof() -> Value {
    with(
        verified(),
        json!({ "ok": false, "unwritten": "the backup target: PUT backups/2027-05-16T0911Z/PROOF.json: HTTP 403" }),
    )
}

fn largest_proof() -> Value {
    let mut whole = proof(TABLE, "202611", MOST, MOST);
    whole["bytes"] = MOST.into();
    whole["chain"] = MOST.into();
    let mut bad = whole.clone();
    bad["ok"] = false.into();
    bad["detail"] = "e".repeat(200).into();
    let table = json!({ "table": TABLE, "rows": MOST, "loaded": MOST, "ok": true, "detail": null });
    let mut not_loaded = table.clone();
    not_loaded["ok"] = false.into();
    not_loaded["detail"] = "load ".repeat(30).into();
    with(
        failed_proof(),
        json!({
            "backup": "b".repeat(100), "partitions": [whole, bad], "postgres": [table, not_loaded],
            "no_room": [ { "table": TABLE, "partition": "202611", "bytes": MOST } ],
            "config_missing": ["c".repeat(100)], "cycle": u32::MAX, "cycle_done": MOST, "cycle_total": MOST
        }),
    )
}

fn backups() -> Vec<Reference> {
    let run_of = |name, doc: Value| {
        Reference::new(
            name,
            "bigbrotr backup run",
            &read::<RunDoc>(doc),
            backup_run,
        )
    };
    let verify = |name, typed: &str, doc: Value| {
        Reference::new(name, typed, &read::<VerifyDoc>(doc), backup_verify)
    };
    let (step, all) = (
        "bigbrotr backup verify",
        "bigbrotr backup verify 2027-05-16T0911Z --all",
    );
    vec![
        run_of("backup/run", run()),
        run_of("backup/run-first", first_run()),
        run_of("backup/run-largest", largest_run()),
        verify("backup/verify", step, verified()),
        verify("backup/verify-failed", all, failed_proof()),
        verify("backup/verify-unwritten", step, unwritten_proof()),
        verify("backup/verify-largest", all, largest_proof()),
    ]
}

fn reconciled() -> Value {
    json!({
        "format": "bigbrotr.reconcile/1", "ok": true, "cursors": { "checked": 3_604, "moved_back": 41 },
        "relays": { "to_clickhouse": 2, "to_postgres": 0, "conflicts": [] },
        "sequences": [ { "name": "relay", "from": 19_410, "to": 19_413 } ]
    })
}

fn nothing_reconciled() -> Value {
    with(
        reconciled(),
        json!({
            "cursors": { "checked": 3_604, "moved_back": 0 },
            "relays": { "to_clickhouse": 0, "to_postgres": 0, "conflicts": [] }, "sequences": []
        }),
    )
}

fn largest_reconcile() -> Value {
    let most = i64::try_from(MOST).unwrap();
    let ids: Vec<u32> = (0..40).map(|n| u32::MAX - n).collect();
    with(
        reconciled(),
        json!({
            "cursors": { "checked": MOST, "moved_back": MOST },
            "relays": { "to_clickhouse": MOST, "to_postgres": MOST, "conflicts": ids },
            "sequences": [ { "name": "session", "from": most, "to": most } ]
        }),
    )
}

fn sample(checked: u64, bad_ids: &[String], bad_sig: u64) -> Value {
    let bad_id = u64::try_from(bad_ids.len()).unwrap();
    json!({ "format": "bigbrotr.scrub/1", "ok": bad_id + bad_sig == 0, "checked": checked, "bad": bad_id + bad_sig,
            "bad_id": bad_id, "bad_sig": bad_sig, "bad_ids": bad_ids })
}

/// The restore of docs/spec/cli.md#backup.
fn restored() -> Value {
    json!({
        "format": "bigbrotr.restore/1", "ok": true,
        "stop": { "state": "not_safe", "detail": "a restore starts again at zero: run it in tmux" },
        "id": "2027-05-16T0911Z", "tag": "pre-0.5.0", "schema_clickhouse": 12, "schema_postgres": 8,
        "postgres_tables": 14, "postgres_rows": 41_204,
        "tables": [ { "table": "events", "partitions": 88, "rows": 857_204_118 },
                    { "table": "sightings", "partitions": 88, "rows": 8_301_557_004_u64 },
                    { "table": "sessions", "partitions": 1, "rows": 88_120_411 } ],
        "damaged": [],
        "reconcile": reconciled(), "scrub": sample(100_000, &[], 0), "orphans_removed": 1_204, "days_marked": 2,
        "statistics_queued": ["kind_day", "relay_day", "author_day", "tag_day"], "statistics_unknown": [],
        "config": "bigbrotr.toml.restored",
        "publication_off": [ { "name": "NIP-66", "table": "[census.publish]" },
                             { "name": "NIP-85", "table": "[rank.publish]" } ]
    })
}

fn badly_restored() -> Value {
    with(
        restored(),
        json!({
            "ok": false, "tag": null, "scrub": sample(100_000, &["5d1e40aa".repeat(8)], 2),
            "statistics_queued": [], "statistics_unknown": ["old_day"], "config": null,
            "publication_off": []
        }),
    )
}

/// What a proof says of a file with a changed byte.
const BAD_FILE: &str = "file: pieces/events/202603/2027-05-16T0911Z/data/bigbrotr/events/202603_1_9_2/skp_idx.packed has \
                        other bytes than ClickHouse wrote";

/// One month that comes from the backup of the day before.
fn damaged_restore() -> Value {
    with(
        restored(),
        json!({
            "ok": false, "tag": null,
            "damaged": [ { "table": "events", "partition": "202603", "name": "March 2026",
                           "detail": BAD_FILE, "instead": "2027-05-15T0911Z" } ]
        }),
    )
}

/// Two months that no backup has whole, and events beside them that are bad.
fn lost_restore() -> Value {
    let damaged = |table: &str, partition: &str, name: &str| {
        json!({ "table": table, "partition": partition, "name": name, "instead": null,
                "detail": format!("pieces/{table}/{partition}/2027-04-01T0910Z is not at the target") })
    };
    with(
        badly_restored(),
        json!({ "damaged": [ damaged("sightings", "202603", "March 2026"), damaged("events", "202603", "March 2026"),
                             damaged("events", "0", "before 2020") ] }),
    )
}

fn largest_restore() -> Value {
    with(
        restored(),
        json!({
            "tag": "t".repeat(64), "schema_clickhouse": 9999, "schema_postgres": 9999, "postgres_tables": MOST,
            "postgres_rows": MOST, "tables": [ { "table": TABLE, "partitions": MOST, "rows": MOST } ],
            "damaged": [ { "table": TABLE, "partition": "p".repeat(64), "name": "p".repeat(64),
                           "detail": "e".repeat(200), "instead": "b".repeat(64) } ],
            "reconcile": largest_reconcile(), "scrub": sample(MOST, &[], MOST), "orphans_removed": MOST,
            "days_marked": MOST, "statistics_queued": [TABLE, TABLE, TABLE, TABLE],
            "statistics_unknown": [TABLE, TABLE, TABLE, TABLE], "config": "c".repeat(120)
        }),
    )
}

fn repairs() -> Vec<Reference> {
    let of = |name, doc: Value| {
        Reference::new(
            name,
            "bigbrotr reconcile",
            &read::<ReconcileDoc>(doc),
            reconcile,
        )
    };
    let back = |name, doc: Value| {
        Reference::new(
            name,
            "bigbrotr restore pre-0.5.0",
            &read::<RestoreDoc>(doc),
            restore,
        )
    };
    let check = |name, doc: Value| {
        Reference::new(
            name,
            "bigbrotr scrub --sample 100000",
            &read::<ScrubDoc>(doc),
            scrub,
        )
    };
    vec![
        back("restore/restore", restored()),
        back("restore/bad-events", badly_restored()),
        back("restore/damaged", damaged_restore()),
        back("restore/lost", lost_restore()),
        back("restore/largest", largest_restore()),
        of("reconcile/reconcile", reconciled()),
        of("reconcile/nothing", nothing_reconciled()),
        of("reconcile/largest", largest_reconcile()),
        check("scrub/scrub", sample(100_000, &[], 0)),
        check("scrub/bad", sample(100_000, &["5d1e40aa".repeat(8)], 2)),
        check("scrub/largest", sample(MOST, &["ff".repeat(32)], MOST)),
    ]
}

/// `prune --before 2025-01` of docs/spec/cli.md#prune.
fn before() -> Value {
    let months: Vec<u32> = (2021..=2024)
        .flat_map(|y| (1..=12).map(move |m| y * 100 + m))
        .collect();
    json!({
        "format": "bigbrotr.prune/1", "ok": true, "what": "months", "before": "2025-01", "since": "2025-01-01", "kinds": [], "to": null,
        "import": null, "author": null, "event": null, "dry_run": false, "months": months, "samples_months": [],
        "held": { "id": "2027-05-16T0911Z", "kept_days": 35, "until_ms": 1_813_655_460_000_i64,
                  "partitions": 112, "unproven": 0,
                  "damaged": 0 },
        "not_counted_by": [],
        "events": null, "rows": 3_120_904_771_u64, "bytes": 412_000_000_000_u64, "id": 8, "finished": [],
        "rebuilds": ["rebuild:id_index"], "free_bytes": 598_000_000_000_u64
    })
}

/// A prune with nothing to do, after one that had stopped.
fn nothing_before() -> Value {
    with(
        before(),
        json!({ "months": [], "rows": 0, "bytes": 0, "id": null, "finished": [7], "rebuilds": [] }),
    )
}

fn of_an_author() -> Value {
    let npub = "npub1sg6plzptd64u62a878hep2kev88swjh3tw00gjsfl8f237lmu63q0uf63m";
    with(
        before(),
        json!({ "held": { "id": "2027-05-16T0911Z", "kept_days": 35, "until_ms": 1_813_655_460_000_i64,
                  "partitions": 112,
                            "unproven": 70, "damaged": 0 },
                "what": "author", "before": null, "since": null, "author": npub, "months": [202_611, 202_612, 202_704],
                "events": 1_204, "rows": 41_118, "bytes": 2_100_000 }),
    )
}

/// A prune of an author with no stored event.
fn of_no_event() -> Value {
    with(
        of_an_author(),
        json!({ "months": [], "events": 0, "rows": 0, "bytes": 0, "rebuilds": [] }),
    )
}

fn largest_prune() -> Value {
    let months: Vec<u32> = (2020..2040).map(|y| y * 100 + 6).chain([0, 1]).collect();
    let kind = |kind| {
        json!({ "kind": kind, "stores": "skip", "from": [], "months": months, "events": MOST, "rows": MOST,
                "bytes": MOST, "id": 9 })
    };
    with(
        before(),
        json!({ "what": "kind", "before": null, "since": null, "kinds": [kind(65_535), kind(65_534)], "months": months,
                "events": MOST, "rows": MOST, "bytes": MOST, "finished": [MOST], "free_bytes": MOST }),
    )
}

fn prunes() -> Vec<Reference> {
    let of =
        |name, typed: &str, doc: Value| Reference::new(name, typed, &read::<PruneDoc>(doc), prune);
    let month = "bigbrotr prune --before 2025-01";
    let dry = with(
        before(),
        json!({ "dry_run": true, "id": null, "free_bytes": null, "rebuilds": [] }),
    );
    let samples =
        json!({ "months": [], "samples_months": [202_412], "bytes": 41_000_000, "rows": 9_412 });
    let mut bad = dry.clone();
    bad["held"]["damaged"] = json!(1);
    let not_built = with(
        dry.clone(),
        json!({ "not_counted_by": ["kind_day", "relay_day", "author_day"] }),
    );
    // 2027-05-20 12:00:00 UTC
    let before_that = json!({ "removed_at_ms": 1_810_814_400_000_i64 });
    vec![
        of(
            "prune/before",
            &format!("{month} --confirm=2025-01"),
            before(),
        ),
        of("prune/before-dry-run", &format!("{month} --dry-run"), dry),
        of("prune/before-damaged", &format!("{month} --dry-run"), bad),
        of(
            "prune/before-not-counted",
            &format!("{month} --dry-run"),
            not_built,
        ),
        of(
            "prune/before-none",
            &format!("{month} --confirm=2025-01"),
            nothing_before(),
        ),
        of(
            "prune/before-samples",
            &format!("{month} --confirm=2025-01"),
            with(before(), samples),
        ),
        of(
            "prune/provenance",
            &format!(
                "{} --confirm=2025-01",
                month.replace("prune", "prune --provenance")
            ),
            with(before(), json!({ "what": "provenance" })),
        ),
        of(
            "prune/author",
            "bigbrotr prune --author npub1sg6…63m",
            of_an_author(),
        ),
        of(
            "prune/author-not-stored",
            "bigbrotr prune --author npub1sg6…63m",
            of_no_event(),
        ),
        of(
            "prune/author-again",
            "bigbrotr prune --author npub1sg6…63m",
            with(of_no_event(), before_that.clone()),
        ),
        of(
            "prune/author-again-stored",
            "bigbrotr prune --author npub1sg6…63m",
            with(of_an_author(), before_that),
        ),
        of(
            "prune/id",
            "bigbrotr prune --id 5d1e40aa…40aa",
            with(
                of_an_author(),
                json!({ "what": "id", "author": null, "event": "5d1e40aa".repeat(8), "months": [202_704],
                        "events": 1, "rows": 34, "bytes": 1_800 }),
            ),
        ),
        of(
            "prune/largest",
            "bigbrotr prune --kinds 65534-65535",
            largest_prune(),
        ),
    ]
}

pub(crate) fn references() -> Vec<Reference> {
    let mut all = doctors();
    all.extend(backups());
    all.extend(repairs());
    all.extend(prunes());
    all
}

// doctor::probe_warns. Property: `doctor --probe` holds the numbers and one warning for each part of the host that does
// not carry the relays; the exit code stays 0, and 3 with `--strict`; each part that does is one more check. Source of
// truth: docs/spec/deploy.md#host-probe, on the document of docs/spec/cli.md#doctor with its 13 checks.
#[test]
fn probe_warns() {
    let fast = Measured::fast("./data");
    let of = |doc: &Value| {
        let findings = doc["findings"].as_array().unwrap();
        let of = |f: &Value| (f["key"].clone(), f["severity"].clone());
        let findings: Vec<_> = findings.iter().map(of).collect();
        (findings, doc["summary"].clone(), doc["ok"].clone())
    };
    let whole = json!({ "ok": 16, "warn": 0, "fail": 0 });
    assert_eq!(of(&probed(&fast, true)), (Vec::new(), whole, true.into()));
    let hdd = Measured::hdd("./data");
    for strict in [false, true] {
        let doc = probed(&hdd, strict);
        let warning = vec![("probe.disk".into(), "warning".into())];
        let one = json!({ "ok": 15, "warn": 1, "fail": 0 });
        assert_eq!(of(&doc), (warning, one, (!strict).into()));
        assert_eq!(doc["probe"]["disk"]["synced_writes_per_s"], 59);
        assert_eq!(doc["probe"]["disk"]["state"], "too_slow");
    }
    assert!(healthy().get("probe").is_none());
    let text = doctor(&read(probed(&hdd, false)), &PIPE);
    let lines: Vec<&str> = text.lines().filter(|l| l.contains("host\t")).collect();
    assert_eq!(
        lines,
        [
            "host\tdisk\t59\t200",
            "ok\thost\tprocessor\t53250\t2035",
            "ok\thost\tmemory\t64000000000\t8600000000",
            "host\tnot_measured\tthe network: see bigbrotr status while collect runs",
        ]
    );
}

// restore::says_what_is_back. Property: a restore, whatever it repaired, ends with the line that what a later prune
// took is back and that each must run again, `prune --marked` by its name. With a month of an older backup in place of a
// damaged one, and only then, the prunes after that older one are named too. Source of truth: docs/spec/deploy.md#restore
// ("A restore brings back what was removed after the backup").
#[test]
fn restore_says_what_is_back() {
    use crate::render::screens::TTY;

    for doc in [restored(), badly_restored(), largest_restore()] {
        let doc = read::<RestoreDoc>(doc);
        let text = restore(&doc, &TTY);
        let with_older = doc.damaged.iter().any(|d| d.instead.is_some());
        let end: Vec<&str> = text
            .lines()
            .rev()
            .take(2 + usize::from(with_older))
            .flat_map(str::split_whitespace)
            .collect();
        let said = |words: &str| words.split(' ').all(|word| end.contains(&word));
        assert!(said("pruned removed lowered after backup again"), "{text}");
        assert!(text.contains("bigbrotr prune --marked"), "{text}");
    }
    let mut doc = read::<RestoreDoc>(restored());
    let mut says = |instead: Option<&str>| {
        doc.damaged = vec![bigbrotr_store::ops::restore::Damaged {
            table: "events".to_owned(),
            partition: "202603".to_owned(),
            name: "March 2026".to_owned(),
            detail: "checksum: part 202603_1_9_2: Checksum doesn't match".to_owned(),
            instead: instead.map(str::to_owned),
        }];
        restore(&doc, &TTY).contains("each prune after that one too")
    };
    assert!(says(Some("2027-05-15T0911Z")) && !says(None));
}

// render::doctor_in_a_pipe. Property: in a pipe each check is one line that starts with `ok` or `error:`, a warning
// starts with `warning:`, a fact starts with its group, a number has no separator, and no mark is left. Source of truth:
// the "Pipe or file" row of docs/spec/cli.md#output and the values of the document.
#[test]
fn doctor_in_a_pipe() {
    let text = doctor(&read(problem()), &PIPE);
    let want = "\
answer\t1 of 13 checks found a problem, with 1 warning.
error:\tinvariants.cursors_beyond_acknowledged\t41 cursors claim live events that the record does not hold: the record \
lost rows after they were acknowledged, or a restore was partial
fix\tinvariants.cursors_beyond_acknowledged\tbigbrotr reconcile: repairs this from the record and deletes nothing; \
then bigbrotr doctor shows 0
more\tinvariants.cursors_beyond_acknowledged\tbigbrotr doctor --report > report.json: if it comes \
back after reconcile, open an issue and attach the file
warning:\tprune\tprune in progress: months 2024-11 → 2024-12, step 2 of 3
fix\tprune\tthe next start of maintain finishes it; bigbrotr prune finishes it before its own action
ok\tengines\tclickhouse\t26.8.59.11
ok\tengines\tpostgres\t18.1
ok\tschema\tclickhouse\t14\t14
ok\tschema\tpostgres\t9\t9
ok\tschema\thashes_match\ttrue
ok\tschema\tstatistics\ttrue
ok\tschema\tviews\ttrue
ok\tconfig\tvalid\ttrue
ok\tconfig\tapplied\ttrue
ok\tconfig\tgenerated\ttrue
census\tlast_round\t1810625700000
data\tevents\t857204118
data\tsightings\t8301557004 sightings up to 2027-05-17
data\trelays_with_sightings\t1688
data\tfirst_seen\t2027-05-12 09:11:41 UTC\t2027-05-17 23:58:09 UTC\t485188
invariants\tchecked_to\t2027-05-17
invariants\tsightings_without_event\t0\tprune in progress
invariants\tevents_without_sighting\t6\tprune in progress
ok\tinvariants\tsessions_beyond_data\t0
error:\tinvariants\tcursors_beyond_acknowledged\t41
ok\tinvariants\trelays_missing_in_clickhouse\t0
ok\tinvariants\tidentity_sequences_behind_data\t0
ok\tdetached\tdetached_parts\t0
parts\tsnapshot\t1810609200000
ok\tparts\tuncovered\t0
disk\tfree_bytes\t3190000000000
disk\tfree_ratio\t0.886
disk\thistory_guard_bytes\t51700000000
disk\tcollection_guard_bytes\t41300000000
disk\trefuse_bytes\t31000000000
disk\tinsert_sync\tonce
ok\tbackup\ttarget\ts3
backup\tlast_ok\t1810624200000
backup\tlast_proven\t1809587400000
";
    assert_eq!(text, want);
    // `-q`: the answer and the findings, in both forms.
    for style in [PIPE, TTY] {
        let whole = doctor(&read(problem()), &style);
        let quiet = doctor(
            &read(problem()),
            &Style {
                quiet: true,
                ..style
            },
        );
        assert!(
            whole.starts_with(&quiet) && quiet.contains("step 2 of 3"),
            "{quiet}"
        );
        assert!(!quiet.contains("engines"), "{quiet}");
    }
    // The same values with no prune that runs are judged.
    let mut judged = problem();
    judged.as_object_mut().unwrap().remove("prune");
    let judged = doctor(&read(judged), &PIPE);
    assert!(
        judged.contains("error:\tinvariants\tevents_without_sighting\t6\n"),
        "{judged}"
    );
}

// Property: the closed insert days that no pass has checked are named beside the counts, with no mark, one day and a
// range, for people and in a pipe; the answer then says no record whole, and with no stored day the screen says that the
// open days alone were checked. Source of truth: docs/spec/cli.md#doctor ("not checked").
#[test]
fn doctor_names_the_days_not_checked() {
    let of = |from: &str, to: &str| {
        let days = json!({ "invariants_not_checked": { "from": from, "to": to } });
        with(healthy(), days)
    };
    let one = of("2027-05-17", "2027-05-17");
    let text = doctor(&read(one.clone()), &TTY);
    assert!(
        text.contains("not checked insert day 2027-05-17\n"),
        "{text}"
    );
    assert!(
        text.contains("Not checked yet: insert day 2027-05-17.") && !text.contains("whole"),
        "{text}"
    );
    let text = doctor(&read(of("2027-05-15", "2027-05-17")), &TTY);
    assert!(
        text.contains("not checked insert days 2027-05-15 to 2027-05-17\n"),
        "{text}"
    );
    let pipe = doctor(&read(one.clone()), &PIPE);
    let row = "\ninvariants\tnot_checked\t2027-05-17\t2027-05-17\n";
    assert!(pipe.contains(row), "{pipe}");
    let mut none_stored = one;
    none_stored
        .as_object_mut()
        .unwrap()
        .remove("invariants_checked_to");
    let text = doctor(&read(none_stored), &TTY);
    assert!(
        text.contains("the open insert days checked now") && !text.contains("every insert day"),
        "{text}"
    );
}

// Property: a `scrub` in a pipe is one record of the numbers, then the bad ids; `-q` prints the same result. Source of
// truth: docs/spec/cli.md#short-commands and #output.
#[test]
fn scrub_in_a_pipe() {
    let id = "5d1e40aa".repeat(8);
    let bad: ScrubDoc = read(sample(100_000, std::slice::from_ref(&id), 2));
    assert_eq!(scrub(&bad, &PIPE), format!("error:\t100000\t1\t2\n{id}\n"));
    for style in [PIPE, TTY] {
        let quiet = Style {
            quiet: true,
            ..style
        };
        let lines = |style| scrub(&bad, &style).replace("\n  ", "\n");
        assert_eq!(lines(quiet), lines(style));
    }
}

// ops::a_damaged_file_is_named. Property: what a proof says of a damaged file is whole on a terminal of 80 columns, its
// path to the end, in `restore` and in `backup verify`: the path is wider than a line. Source of truth:
// docs/spec/deploy.md#files-first, "A failed proof names the file".
#[test]
fn a_damaged_file_is_named() {
    let of_a_restore = restore(&read::<RestoreDoc>(damaged_restore()), &TTY);
    let mut proof = failed_proof();
    proof["partitions"][2]["detail"] = BAD_FILE.into();
    let of_a_verify = backup_verify(&read::<VerifyDoc>(proof), &TTY);
    for text in [of_a_restore, of_a_verify] {
        assert!(
            text.lines().all(|line| line.chars().count() <= 80),
            "{text}"
        );
        let said: String = text.split_whitespace().collect();
        let detail: String = BAD_FILE.split_whitespace().collect();
        assert!(said.contains(&detail), "{text}");
    }
}
