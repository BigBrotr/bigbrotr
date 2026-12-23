//! `event <ref> --absence` page after page (docs/spec/cli.md#event, #output).

use bigbrotr_store::testkit::TempDb;
use serde_json::Value;

use super::record::{self, DAY, Ev, HOUR};
use super::{bigbrotr, pages, problem, text};

/// A closed `ok` history session of each of the relays 1 to `n` that covered the seconds `[from, to)`.
async fn sessions_of_each(db: &TempDb, n: u32, (from, to): (u64, u64), ended: i64) {
    let filter = format!(
        "{{\"since\":{from},\"until\":{},\"skipped\":[],\"saturated\":[]}}",
        to - 1
    );
    record::ch(
        db,
        &format!(
            "INSERT INTO sessions (id, relay, access, method, filter, t_from, t_to, started, ended, found, missing, \
               status) \
             SELECT 1000 + number, toUInt32(number + 1), 'anon', 'req', {}, {from}, {to}, \
                    fromUnixTimestamp64Milli(toInt64({})), fromUnixTimestamp64Milli(toInt64({ended})), 12, 0, 'ok' \
             FROM numbers({n})",
            record::quote(&filter),
            ended - HOUR
        ),
    )
    .await;
}

// Property: `event <ref> --absence --all` gives each of the 250 relays whose session covered the event without it, and
// not the relay that served it: 250 rows, 3 page documents with `--json`. A cursor holds in the next command although
// the record grew between the two: with no `--at` each page is at the newest instant, and with a span as `--at` at the
// instant of page 1. A cursor of another event exits 2 as one of another list, never as a wrong reference. Source of truth: docs/spec/data.md#presence,
// docs/spec/api.md#pagination, and the rows written here.
#[tokio::test]
async fn absence_all() {
    let now = record::now_ms();
    let (db, env) = pages::installed(251, now).await;
    let created = u64::try_from((now - 2 * DAY) / 1000).unwrap();
    let events = [1, 2].map(|n| Ev {
        id: record::hex_of(1, n),
        pubkey: record::hex_of(2, 1),
        kind: 1,
        created_at: created,
        tags: Vec::new(),
        content: "first light".into(),
    });
    for e in &events {
        record::event(&db, e).await;
        record::sighting(&db, e, 251, now - 2 * DAY + 1_500).await;
    }
    let covered = (created - 3_600, created + 3_600);
    sessions_of_each(&db, 250, covered, now - DAY).await;

    let args = ["event", events[0].id.as_str(), "--absence"];
    let walk = pages::pages(&args, &env, "bigbrotr.sightings/1");
    assert_eq!(pages::sizes(&walk), [100, 100, 50]);
    let absent: Vec<Value> = pages::items(&walk)
        .iter()
        .map(|i| i["relay"].clone())
        .collect();
    let urls: Vec<String> = pages::relays(250).into_iter().map(|r| r.url).collect();
    assert_eq!(absent, urls);
    let rows = pages::printed(&[&args[..], &["--all"]].concat(), &env);
    assert_eq!(rows.lines().count(), 250, "{rows}");

    let spanned = [&args[..], &["--at", "12h"]].concat();
    let by_hand: Vec<Value> = pages::by_hand(&spanned, &env)
        .iter()
        .map(|i| i["relay"].clone())
        .collect();
    assert_eq!(by_hand, urls);

    let at = now - HOUR;
    record::pg(
        &db,
        &format!(
            "INSERT INTO batch (epoch, writer, w, ins, rows, chain_ms) \
             VALUES (1, 'collect', to_timestamp({at} / 1000.0), 0, 1, 0)"
        ),
    )
    .await;
    let next = walk[0]["next"].as_str().unwrap();
    let second = pages::printed(&[&args[..], &["--json", "--cursor", next]].concat(), &env);
    let second: Value = serde_json::from_str(&second).unwrap();
    assert_eq!(second["items"], walk[1]["items"]);
    assert_eq!(second["at_ms"], at);

    let other = [
        "event",
        &events[1].id,
        "--absence",
        "--json",
        "--cursor",
        next,
    ];
    let out = bigbrotr(&other, &env, "");
    assert_eq!(out.status.code(), Some(2), "{}", text(&out.stderr));
    assert_eq!(problem(&out), "/docs/problems#cursor-filter-mismatch");
}
