//! The registry of the relays that collect reads, on the process (docs/spec/collect.md#relays): the rows of the census
//! and of the CLI change what a running collect holds. The placement and its order run in process
//! (`collect::history::tests::relays`).

use super::*;

/// The live sessions of the record, oldest first: (status, start and end in Unix ms; an open one ends at 0).
async fn live_rows(db: &TempDb) -> Vec<(String, i64, i64)> {
    db.clickhouse()
        .query(
            "SELECT toString(status), toUnixTimestamp64Milli(started), \
               if(status = 'open', 0, toUnixTimestamp64Milli(ended)) \
             FROM sessions FINAL WHERE method = 'live' ORDER BY id",
        )
        .fetch_all()
        .await
        .unwrap()
}

// Property: a collect with `relays = "discovered"` starts on an empty registry and follows it with no restart: a relay
// that `relay add` puts there gets its live socket, one that turns `dormant` loses its socket at the next read and its
// open session ends `interrupted`, one that turns `active` again gets a new live session, whose first request asks the
// time between from the end of the old one − 120 s, and one that `relay block` blocks loses its socket as well. Source of truth: docs/spec/collect.md#relays (the read of
// every 30 s) and #live ("Recovery after a gap"); the live subscriptions and the requests that the replay relay
// counted, and `sessions FINAL` by SQL. Race: the relay turns `dormant` while its live session runs.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn registry_change() {
    let db = TempDb::new().await;
    let net = replay(1, Vec::new(), Rate::off()).await;
    let listed = urls(&net);
    let env = env(&db, &listed);
    let file = &env.iter().find(|(k, _)| *k == "BIGBROTR_CONFIG").unwrap().1;
    let text = std::fs::read_to_string(file).unwrap();
    let list = format!("relays = [\"{}\"]", listed[0]);
    assert!(text.contains(&list), "{text}");
    std::fs::write(file, text.replace(&list, "relays = \"discovered\"")).unwrap();
    let c = Collect::spawn(&env, &[], std::process::Stdio::null());
    wait_until("an epoch with no relay", &c, || async {
        epochs(&db).await > 0
    })
    .await;
    assert_eq!(net.counters(0).upgrades.len(), 0);

    let cli = |args: &[&str]| {
        let out = Command::new(env!("CARGO_BIN_EXE_bigbrotr"))
            .args(args)
            .envs(env.iter().map(|(k, v)| (*k, v)))
            .output()
            .unwrap();
        let said = String::from_utf8_lossy(&out.stderr);
        assert_eq!(out.status.code(), Some(0), "{args:?}: {said}");
    };
    cli(&["relay", "add", &listed[0]]);
    live_open(&db, &c, 1).await;
    assert_eq!(net.live_subscriptions(0), 1);

    let state = |to: &'static str| {
        let db = &db;
        async move {
            let sql = format!("UPDATE relay SET state = '{to}'");
            assert_eq!(db.postgres().execute(&sql, &[]).await.unwrap(), 1);
        }
    };
    let left = || async {
        live_rows(&db).await.iter().all(|(s, ..)| s != "open") && net.live_subscriptions(0) == 0
    };
    state("dormant").await;
    wait_until("the live session ended", &c, left).await;
    let rows = live_rows(&db).await;
    assert_eq!(rows.len(), 1, "{rows:?}");
    assert_eq!(rows[0].0, "interrupted");
    let ended = rows[0].2;

    state("active").await;
    live_open(&db, &c, 1).await;
    let rows = live_rows(&db).await;
    assert_eq!(rows.len(), 2, "{rows:?}");
    assert!(rows[1].1 >= ended, "{rows:?}");
    let since = u64::try_from(ended / 1_000).unwrap() - 120;
    let asks_gap = |f: &Filter| f.ids.is_none() && f.since == Some(since);
    wait_until("the recovery from the gap", &c, || async {
        let reqs = net.counters(0).reqs;
        reqs.iter().flat_map(|r| &r.filters).any(asks_gap)
    })
    .await;

    let host = canonical(&listed[0]).unwrap().host().to_owned();
    cli(&["relay", "block", &listed[0], &format!("--confirm={host}")]);
    wait_until("the live session of the blocked relay ended", &c, left).await;
    let rows = live_rows(&db).await;
    assert_eq!(rows.len(), 2, "{rows:?}");
    assert_eq!(rows[1].0, "interrupted");
    let (status, log) = c.term().await;
    assert!(status.success(), "{log}");
}
