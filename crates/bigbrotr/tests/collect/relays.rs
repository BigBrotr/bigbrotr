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
// time between from the end of the old one − 120 s, and one that `relay block` blocks loses its socket as well; after
// `relay unblock` it is active again and collect connects to it at its next read (`relay::unblock_goes_back`). The
// connections that it may open follow the relays, from none on the empty registry on, not the seed list of its start, and
// `status collect` says them (#2955). Source of truth: docs/spec/collect.md#relays (the read of every 30 s) and #live
// ("Recovery after a gap"), docs/spec/flow.md#sizes-follow; the live subscriptions and the requests that the replay relay
// counted, and `sessions FINAL` by SQL. Race: the relay turns `dormant` while its live session runs.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn registry_change() {
    let db = TempDb::with_views().await;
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

    let run = |args: &[&str]| {
        Command::new(env!("CARGO_BIN_EXE_bigbrotr"))
            .args(args)
            .envs(env.iter().map(|(k, v)| (*k, v)))
            .output()
            .unwrap()
    };
    let cli = |args: &[&str]| {
        let out = run(args);
        let said = String::from_utf8_lossy(&out.stderr);
        assert_eq!(out.status.code(), Some(0), "{args:?}: {said}");
    };
    // No row says a number before the first tick of collect.
    let open = |want: &'static str| {
        let run = &run;
        move || async move {
            let said = String::from_utf8(run(&["status", "collect"]).stdout).unwrap();
            said.lines().any(|l| l.starts_with(want))
        }
    };
    let none = "open\t0 of 0 connections for live\t0 of 0 for history";
    wait_until("no connection for no relay", &c, open(none)).await;
    cli(&["relay", "add", &listed[0]]);
    live_open(&db, &c, 1).await;
    let one = "open\t1 of 1 connections for live\t";
    wait_until("one connection for one relay", &c, open(one)).await;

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

    let upgrades = net.counters(0).upgrades.len();
    cli(&["relay", "unblock", &listed[0]]);
    let sql = "SELECT state, health FROM relay";
    let row = db.postgres().query_one(sql, &[]).await.unwrap();
    assert_eq!((row.get(0), row.get(1)), ("active", "unknown"));
    live_open(&db, &c, 1).await;
    assert!(net.counters(0).upgrades.len() > upgrades);
    let (status, log) = c.term().await;
    assert!(status.success(), "{log}");
}

/// Eight replay relays of which the seed list names three (relays 5, 2 and 7 in this order), and the environment of a
/// collect that opens one connection each 667 ms and tells its state each 2 s.
async fn eight_in_the_list(db: &TempDb) -> (bigbrotr_replay::Handle, Vec<(&'static str, String)>) {
    let net = replay(8, Vec::new(), Rate::off()).await;
    let listed = urls(&net);
    let mut env = env(db, &listed);
    let of = |env: &[(&str, String)], key: &str| {
        let (_, value) = env.iter().find(|(k, _)| *k == key).unwrap();
        value.clone()
    };
    let (file, seeds) = (of(&env, "BIGBROTR_CONFIG"), of(&env, "BIGBROTR_SEEDS"));
    let text = std::fs::read_to_string(&file).unwrap() + "new_connections_per_second = 2\n";
    std::fs::write(&file, text).unwrap();
    let mut list = std::fs::read_to_string(seeds).unwrap();
    for (line, relay) in [(1, 5), (2, 2), (3, 7)] {
        let url = format!("\n{} ", common::seed_list::seed_url(line));
        assert!(list.contains(&url), "{url}");
        list = list.replacen(&url, &format!("\n{} ", listed[relay]), 1);
    }
    let own = file.replace(".toml", "-seeds.txt");
    std::fs::write(&own, list).unwrap();
    env.retain(|(k, _)| *k != "BIGBROTR_SEEDS");
    env.push(("BIGBROTR_SEEDS", own));
    env.push(("BB_TEST_TICK", "2".to_owned()));
    (net, env)
}

/// The relays of `net` in the order of their first connection after `from`, once each has one.
async fn connected(
    net: &bigbrotr_replay::Handle,
    c: &Collect,
    from: tokio::time::Instant,
) -> Vec<usize> {
    let first = |r: &usize| net.counters(*r).upgrades.into_iter().find(|at| *at > from);
    let all = || async { (0..8).all(|r| first(&r).is_some()) };
    wait_until("a connection of every relay", c, all).await;
    let mut relays: Vec<usize> = (0..8).collect();
    relays.sort_by_key(first);
    relays
}

/// `got` is the order `want`. The relay that took the first turn is left out: the pace gives it at once, to the first
/// that asks, before the others have come.
fn assert_order(got: &[usize], want: [usize; 8]) {
    let left: Vec<usize> = want.into_iter().filter(|r| *r != got[0]).collect();
    assert_eq!(got[1..], left, "{got:?}");
}

// Property: the relays that give the most connect first, by the process. A first start, with no number of a day, goes in
// the order of the seed list, then of the registry, the relays outside the list last; a restart after a closed day goes in
// the order of the events that each relay gave on it, two equal ones in the order of the registry, then as the first
// start. A history that came on that day, dated earlier, and the number of an earlier day move nobody. Source of truth:
// the instants of the upgrades on the replay relays; docs/spec/collect.md#limits, "The order of the turns"; the numbers
// of `relay_day` of this test and the orders by hand.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn the_relays_that_give_most_connect_first() {
    let db = TempDb::with_views().await;
    let (net, env) = eight_in_the_list(&db).await;
    let from = tokio::time::Instant::now();
    let c = Collect::spawn(&env, &[], std::process::Stdio::null());
    assert_order(&connected(&net, &c, from).await, [5, 2, 7, 0, 1, 3, 4, 6]);
    let ids = relay_ids(&db, &net).await;
    assert!(ids.is_sorted(), "{ids:?}");
    let (status, log) = c.term().await;
    assert!(status.success(), "{log}");

    let now = SystemTime::now().duration_since(UNIX_EPOCH).unwrap();
    let day = now.as_secs() / 86_400 - 1;
    let mut rows = Vec::new();
    for (relay, dated, ins, n) in [
        (3, day, day, 500),
        (6, day, day, 90),
        (1, day, day, 90),
        (2, day, day, 5),
        (0, day - 400, day, 1_000_000),
        (4, day - 1, day - 1, 10_000),
    ] {
        rows.push(format!("({}, toDate({dated}), {ins}, {n}, 0)", ids[relay]));
    }
    let ch = db.clickhouse();
    let sql = format!("INSERT INTO relay_day VALUES {}", rows.join(", "));
    ch.query(&sql).execute().await.unwrap();
    let sql = format!(
        "INSERT INTO derived_state (tbl, done_ins, epoch, canon, kept_months, state, updated) \
         VALUES ('relay_day', {day}, 1, 0, [], 'ok', now64(3))"
    );
    ch.query(&sql).execute().await.unwrap();
    let from = tokio::time::Instant::now();
    let c = Collect::spawn(&env, &[], std::process::Stdio::null());
    assert_order(&connected(&net, &c, from).await, [3, 1, 6, 2, 5, 7, 0, 4]);
    let (status, log) = c.term().await;
    assert!(status.success(), "{log}");
}

// Property: while relays wait for their first connection, `status` says how many answer of how many, how many wait, and
// about how long, and gives no live lag; in the first seconds, before collect reads a relay, it gives no count of 0
// relays; once each had its connection it gives the lag again. Source of truth: docs/spec/cli.md#status, the line
// `collect`; the texts that the process prints while the eight relays connect one each 667 ms and the first of them
// sends events, and 8 of 8 at the end.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn status_says_the_first_connections() {
    let db = TempDb::with_views().await;
    let (net, env) = eight_in_the_list(&db).await;
    let c = Collect::spawn(&env, &[], std::process::Stdio::null());
    let (mut seen, mut events) = (Vec::new(), recent(3_000).into_iter());
    wait_until("8 of 8 relays answer, and the lag", &c, || {
        net.publish(5, events.next().unwrap());
        let out = Command::new(env!("CARGO_BIN_EXE_bigbrotr"))
            .arg("status")
            .envs(env.iter().map(|(k, v)| (*k, v)))
            .output()
            .unwrap();
        let text = String::from_utf8(out.stdout).unwrap();
        let done = text.contains("8 of 8 relays answer") && text.contains("s behind");
        seen.push(text);
        async move { done }
    })
    .await;
    let all = seen.join("\n");
    assert!(!all.contains("0 of 0"), "{all}");
    let waits = |t: &&String| t.contains("first connection");
    let waiting: Vec<&String> = seen.iter().filter(waits).collect();
    assert!(!waiting.is_empty(), "{all}");
    for text in waiting {
        assert!(text.contains(" of 8 relays answer"), "{text}");
        assert!(text.contains("first connection, about "), "{text}");
        assert!(!text.contains("s behind"), "{text}");
    }
    let (status, log) = c.term().await;
    assert!(status.success(), "{log}");
}
