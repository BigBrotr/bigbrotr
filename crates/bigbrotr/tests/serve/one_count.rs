//! One count of sightings on every surface (docs/spec/statistics.md#sighting-count).

use serde_json::{Value, json};

use bigbrotr_store::testkit::TempDb;

use super::common::role::wait_until;
use super::record;
use super::{closed_port, installed, ops, page, serving, with};

/// The headline log of the insert day `day`: `events` events on `pairs` pairs of an event and a relay.
async fn shown(db: &TempDb, day: u16, events: u64, pairs: u64) {
    let sql = format!(
        "INSERT INTO headline_log SELECT {day}, name, toDate(0), value, 0, 0, 0, now64(3) \
         FROM values('name String, value Float64', ('events_total', {events}), ('events_on_relays_total', {pairs}))"
    );
    record::ch(db, &sql).await;
}

/// Property (`serve::sightings_are_one_count`, #2735, row 12): `status`, `/v1/status`, its page, `doctor` and `stats
/// summary` give one number of sightings with one day, whatever rows the table `sightings` has: the numbers here are none
/// of its counts. Before the first closed day each says `not_yet`; an
/// installation whose provenance was always off says `not_recorded`, never 0; a later day replaces the number and its
/// day together. Restricted: with ClickHouse out of reach the number is `not_read`, the rest of `status` is there and
/// the command ends in time. Source of truth: the rows of `headline_log` written here by hand.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn sightings_are_one_count() {
    let db = record::database().await;
    super::conformance::world(&db).await;
    let (folder, env) = installed(&db, "").await;
    let (role, addr, _) = serving(&env).await;
    wait_until("serve has its row", &role, || async {
        super::status_row(&db).await.is_some()
    })
    .await;
    let bearer = format!("Authorization: Bearer {}", ops());
    let run = |args: &[&str], env: &[(&'static str, String)]| {
        let env: Vec<(&str, &str)> = env.iter().map(|(k, v)| (*k, v.as_str())).collect();
        folder.run(args, &env)
    };
    let document = |args: &[&str]| -> Value {
        let (_, out, err) = run(&[args, &["--json"]].concat(), &env);
        serde_json::from_str(&out).unwrap_or_else(|e| panic!("{args:?}: {e}: {out}{err}"))
    };
    // The answer of each surface, and what its text says beside the number.
    let surfaces = || {
        let served: Value = serde_json::from_str(&page(addr, "/v1/status", &[&bearer]).2).unwrap();
        [
            ("status", document(&["status"])["sightings"].clone()),
            ("/v1/status", served["sightings"].clone()),
            ("doctor", document(&["doctor"])["data"]["sightings"].clone()),
        ]
    };
    let texts = || {
        [
            ("status", run(&["status"], &env).1),
            ("doctor", run(&["doctor"], &env).1),
            ("/status", page(addr, "/status", &[&bearer]).2),
        ]
    };
    let every = |want: Value, says: &str| {
        for (surface, found) in surfaces() {
            assert_eq!(found, want, "{surface}");
        }
        for (surface, text) in texts() {
            assert!(text.contains(says), "{surface} does not say {says}: {text}");
        }
    };
    let none = |word: &str| json!({ "count": null, "as_of": null, "missing": { "count": word } });

    // The record of the harness has a closed day.
    record::ch(&db, "TRUNCATE TABLE headline_log").await;
    every(
        none("not_yet"),
        "sightings not yet: after the next closed day",
    );

    shown(&db, 20_500, 4, 0).await;
    every(none("not_recorded"), "sightings not recorded");

    for (day, pairs, date) in [(20_501, 3, "2026-02-17"), (20_502, 131, "2026-02-18")] {
        shown(&db, day, 4, pairs).await;
        every(
            json!({ "count": pairs, "as_of": date, "missing": {} }),
            &format!("{pairs} sightings up to {date}"),
        );
        let summary = document(&["stats", "summary"]);
        let of = |v: &&Value| v["name"] == "events_on_relays_total";
        let shown = summary["items"].as_array().unwrap().iter().find(of);
        let value = shown.and_then(|v| v["last"]["value"].as_f64());
        assert_eq!(value, Some(f64::from(pairs)), "{summary}");
    }

    let dead = format!("http://nobody@127.0.0.1:{}", closed_port());
    let dead = with(&env, &[("BIGBROTR_CLICKHOUSE_URL", &dead)]);
    let alive = document(&["status"]);
    let (exit, out, err) = run(&["status", "--json"], &dead);
    assert_eq!(exit, Some(0), "{err}");
    let doc: Value = serde_json::from_str(&out).unwrap();
    assert_eq!(doc["sightings"], none("not_read"));
    for key in ["seen", "disk", "setup"] {
        assert_eq!(doc[key], alive[key], "{key}");
    }
    let text = run(&["status"], &dead).1;
    let line = "sightings unknown: ClickHouse gave no answer";
    assert!(text.contains(line), "{text}");
}
