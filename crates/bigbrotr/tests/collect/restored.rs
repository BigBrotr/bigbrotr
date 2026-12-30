//! What collect does with a record that a damaged backup gave back (docs/spec/deploy.md#restore, "A damaged backup").

use std::collections::BTreeSet;
use std::path::PathBuf;
use std::time::Duration;

use bigbrotr_replay::Rate;
use bigbrotr_replay::fixtures::synthetic_at;
use bigbrotr_store::ops::backup::manifest::Manifest;
use bigbrotr_store::ops::backup::{ConfigFile, Run, run};
use bigbrotr_store::ops::restore::{self, Restore};
use bigbrotr_store::pg::rows::seen;
use bigbrotr_store::testkit::TempDb;

use super::common::role::{Collect, count, env, replay, urls, wait_until};
use super::common::s3;
use super::{assert_doctor_zero, copies, pairs, relay_ids};

const DAY: u64 = 86_400;

/// `env` with a history from the day `since` on, and a governor that ticks each 2 s: history opens a window after some
/// ticks (docs/spec/code.md#replay).
fn history(db: &TempDb, urls: &[String], since: &str) -> Vec<(&'static str, String)> {
    let mut env = env(db, urls);
    for (key, value) in &mut env {
        if *key == "BIGBROTR_CONFIG" {
            let file = std::fs::read_to_string(&*value).unwrap();
            let since = format!("[collect]\nsince = \"{since}\"\n");
            std::fs::write(&*value, file.replacen("[collect]\n", &since, 1)).unwrap();
        }
    }
    env.push(("BB_TEST_TICK", "2".to_owned()));
    env
}

/// Every (event, relay) pair of the sightings with the body beside it, by any method.
async fn stored(db: &TempDb) -> BTreeSet<(String, u32)> {
    let mut all = BTreeSet::new();
    for method in ["req", "neg", "live"] {
        all.extend(pairs(db, method).await);
    }
    all
}

// Property (docs/spec/deploy.md#restore, "A damaged backup"): a month that a damaged backup lost comes back from the
// relays by collect alone. A record of two relays, whose history reached the end, is backed up; the piece of `events` of
// the month before this one loses a file, and no older backup has that month. The restored record holds none of its events
// and names none of them in any table, so no id is taken as known without its body. collect, started on it with the same
// file, asks both relays for the month again, although their history was at its end: each event of it is there
// once more with its sighting at each relay, the other month did not change, the number of `status` is that of the
// record at each step, and every invariant of `doctor` is 0.
// Source of truth: the events that the replay relays hold, and the SQL of this file.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn damaged_month_is_asked_again() {
    let a = TempDb::new().await;
    // The first seconds of this month and of the month two before it, that one also as a day, and the month between them,
    // which is as hot as this one: its rows do not wait in a buffer of collect.
    let (this_month, since, day, month): (u64, u64, String, u32) = a
        .clickhouse()
        .query(
            "WITH toStartOfMonth(now('UTC')) AS m, addMonths(m, -2) AS s \
             SELECT toUInt64(toUnixTimestamp(toDateTime(m, 'UTC'))), toUInt64(toUnixTimestamp(toDateTime(s, 'UTC'))), \
                    toString(s), toYYYYMM(addMonths(m, -1))",
        )
        .fetch_one()
        .await
        .unwrap();
    let lost = synthetic_at(30, this_month - 10 * DAY);
    let mut corpus = lost.clone();
    corpus.extend(synthetic_at(20, since + DAY));
    let net = replay(2, corpus.clone(), Rate::off()).await;
    let urls = urls(&net);

    let c = Collect::spawn(
        &history(&a, &urls, &day),
        &["-v"],
        std::process::Stdio::null(),
    );
    let whole = 2 * corpus.len();
    // The end of a session is a line at `debug` (docs/spec/code.md#logs). The stop writes the rows of the oldest month,
    // which wait in a buffer until then.
    let asked = format!("\"status\":\"ok\",\"t_from\":{since},");
    wait_until(
        "both relays were asked down to the first day",
        &c,
        || async { c.count(&asked) == 2 },
    )
    .await;
    let (status, log) = c.term().await;
    assert_eq!(status.code(), Some(0), "log:\n{log}");
    let ids = relay_ids(&a, &net).await;
    assert_eq!(stored(&a).await, copies(&corpus, &ids));

    let target = s3::target(&s3::url(&format!("damaged-{}", a.name()))).await;
    let backup = Run {
        at: i64::try_from(this_month).unwrap(),
        tag: None,
        config: vec![ConfigFile {
            name: "bigbrotr.toml",
            bytes: b"[collect]\n".to_vec(),
        }],
        keep_days: None,
        take_over: false,
        lock_wait: Duration::from_secs(5),
        daily: false,
        s3_tries: 12,
    };
    let id = run(a.store(), &target, backup).await.unwrap().id;
    let bytes = target
        .get(&format!("backups/{id}/BACKUP.json"))
        .await
        .unwrap();
    let m: Manifest = serde_json::from_slice(&bytes.unwrap()).unwrap();
    let of_month = |e: &&bigbrotr_store::ops::backup::manifest::TableEntry| {
        e.table == "events" && e.partition == month.to_string()
    };
    let piece = &m.tables.iter().find(of_month).unwrap().piece;
    let file = target
        .files(piece)
        .await
        .unwrap()
        .into_keys()
        .next()
        .unwrap();
    target.delete(&file).await.unwrap();

    let b = TempDb::unmigrated().await;
    let out = PathBuf::from(env!("CARGO_TARGET_TMPDIR")).join(format!("{}.restored", b.name()));
    let r = Restore {
        id: &id,
        from: None,
        confirm: Some(&id),
        secrets: std::path::Path::new("/nonexistent"),
        users: &[],
        config_out: &out,
        lock_wait: Duration::from_secs(5),
        s3_tries: 12,
        sample: 100,
    };
    let doc = restore::run(b.store(), &target, &r).await.unwrap();
    let damaged: Vec<_> = doc
        .damaged
        .iter()
        .map(|d| (&*d.table, &*d.partition))
        .collect();
    assert_eq!(damaged, [("events", &*month.to_string())]);
    assert!(!doc.ok && doc.damaged[0].instead.is_none(), "{doc:?}");
    for folder in ["backups", "pieces"] {
        target.remove(folder).await.unwrap();
    }
    target.delete("INSTALLATION.json").await.unwrap();
    let left = copies(&corpus[lost.len()..], &ids);
    assert_eq!(stored(&b).await, left);
    let events = "SELECT uniqExact(id) FROM events";
    assert_eq!(count(&b, events).await, 20);
    assert_eq!(seen::stored(b.postgres()).await.unwrap(), Some(20));

    let c = Collect::spawn(&history(&b, &urls, &day), &[], std::process::Stdio::null());
    wait_until("the month is in the record again", &c, || async {
        stored(&b).await.len() == whole
    })
    .await;
    let (status, log) = c.term().await;
    assert_eq!(status.code(), Some(0), "log:\n{log}");
    assert_eq!(stored(&b).await, copies(&corpus, &ids));
    assert_eq!(count(&b, events).await, 50);
    assert_eq!(seen::stored(b.postgres()).await.unwrap(), Some(50));
    assert_doctor_zero(&b);
}
