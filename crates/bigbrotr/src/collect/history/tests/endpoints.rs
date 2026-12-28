//! One walk per catch-all endpoint (docs/spec/collect.md#one-walk): the paths of one replay relay that answers on every
//! path, each a relay of the registry, and the `endpoint` row that step 1 of the census leaves for them.

use bigbrotr_census::alias::Tester;
use bigbrotr_store::coordination::Coordination;

use super::asks::{steps_on, write_class};
use super::*;
use crate::census::tests::Skip;

/// The relays of one paged `CatchAll` replay relay with events in 2023-10 and 2023-11, one for each of `paths`, with
/// their class probed.
async fn catch_all_host(
    db: &TempDb,
    paths: &[&str],
) -> (bigbrotr_replay::Handle, Vec<(RelayId, RelayUrl)>) {
    let net = bigbrotr_replay::Server::spawn(Config {
        corpus: synthetic_at(5, OCT_15)
            .into_iter()
            .chain(synthetic(5))
            .collect(),
        relays: 0,
        rate: Rate::off(),
        hostile: vec![Hostile::CatchAll {
            nip11_root_only: false,
            volatile_limit: false,
        }],
        classes: vec![ReplayClass::Paged],
        served_log: None,
    })
    .await
    .unwrap();
    let mut relays = Vec::new();
    for path in paths {
        let url = canonical(&format!("ws://h.replay.test:{}{path}", net.addr(0).port())).unwrap();
        let id = db.store().relay_id(&url, "operator").await.unwrap();
        write_class(db, id, Class::Paged).await;
        relays.push((id, url));
    }
    (net, relays)
}

/// Step 1 of the alias test as the census runs it, on the replay relays of `db`. Their own tests are not due yet: these
/// paths give one answer, and a verdict would make them aliases. The wait for a host's next minute of requests ends at
/// once (`Skip`).
async fn step_1(db: &TempDb) {
    let later = "UPDATE relay SET recheck_at = now() + interval '30 days'";
    db.postgres().execute(later, &[]).await.unwrap();
    let clock: Arc<dyn NetClock> = Arc::new(Skip::default());
    let net = bigbrotr_census::checks::Net::new(
        Guard::default(),
        Loopback {
            down: BTreeSet::new(),
        },
        Table::new(Arc::clone(&clock), &NetMetrics::default()),
        clock,
        Coordination::connect(&db.postgres_url()).await.unwrap(),
        Duration::from_millis(200),
    );
    let census = db.store_as("census").await;
    let lock = census.census_lock().await.unwrap();
    let tester = Tester::new(&net);
    tester.pass(&census, &lock, &chain::Wall).await.unwrap();
    assert_eq!(catch_all(db).await, [Some(true)]);
}

/// `catch_all` of each row of `endpoint`.
async fn catch_all(db: &TempDb) -> Vec<Option<bool>> {
    let rows = db.postgres().query("SELECT catch_all FROM endpoint", &[]);
    rows.await.unwrap().iter().map(|r| r.get(0)).collect()
}

/// Whether history goes on with each relay, by the rows of the last tick.
async fn history_words(db: &TempDb) -> Vec<(u32, String)> {
    let sql = "SELECT relay, history FROM relay_status WHERE history IS NOT NULL ORDER BY relay";
    let rows = db.postgres().query(sql, &[]).await.unwrap();
    let relay = |id: i32| u32::try_from(id).unwrap();
    rows.iter().map(|r| (relay(r.get(0)), r.get(1))).collect()
}

/// The rows of `relay` in `sessions FINAL`, the open ones too: its history sessions and its live sessions.
async fn session_rows(db: &TempDb, relay: RelayId) -> (u64, u64) {
    db.clickhouse()
        .query(
            "SELECT countIf(method IN ('req', 'neg')), countIf(method = 'live') FROM sessions FINAL WHERE relay = ?",
        )
        .bind(relay.0)
        .fetch_one()
        .await
        .unwrap()
}

/// Waits until history covered `[2023-10-01, SETTLED)` on `relay`.
async fn walked(role: &mut Role, db: &TempDb, relay: RelayId) {
    role.until(&format!("{relay:?} walked"), || async {
        let written = written(db).await;
        written
            .get(&relay.0)
            .is_some_and(|w| holds(w, OCT_1, SETTLED))
    })
    .await;
}

// history::catch_all_reference_walks. Property: with `relays = "discovered"`, after step 1 of the census found the host
// catch-all, only the reference of the endpoint, its root, has history `sessions` rows, each path keeps its live
// session, and `relays.history` counts no path, whose past nobody asks of it: the row of the root says `done`, that of a
// path `not_asked`. The root set `dormant`: the older of the two paths walks what its own sessions do not cover, the
// other still not. The row turned to "routes by path": the other path walks too. Sources of truth:
// docs/spec/collect.md#one-walk, docs/spec/census.md#alias-test ("The reference of an endpoint"); `sessions FINAL` and
// the `endpoint` row by SQL.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn catch_all_reference_walks() {
    let db = TempDb::new().await;
    let (_net, relays) = catch_all_host(&db, &["/a", "/b", ""]).await;
    let [a, b, root] = [relays[0].0, relays[1].0, relays[2].0];
    step_1(&db).await;
    let wiring = Wiring {
        discovered: true,
        ..Wiring::default()
    };
    let mut role = Role::start_with(&db, &relays, OCT_1, wiring).await;
    walked(&mut role, &db, root).await;
    role.until("a live session of each path", || async {
        session_rows(&db, a).await.1 > 0 && session_rows(&db, b).await.1 > 0
    })
    .await;
    steps_on(&mut role, 3).await;
    assert_eq!(session_rows(&db, a).await, (0, 1));
    assert_eq!(session_rows(&db, b).await, (0, 1));
    let (history, done, _) = stages::summary(&role);
    assert_eq!((history, done), (1, 1));
    role.tick_rows(&db).await;
    let words = [a, b, root].map(|relay| (relay, if relay == root { "done" } else { "not_asked" }));
    assert_eq!(
        history_words(&db).await,
        words.map(|(relay, word)| (relay.0, word.to_owned()))
    );

    let state = "UPDATE relay SET state = 'dormant' WHERE id = $1";
    let id = i32::try_from(root.0).unwrap();
    db.postgres().execute(state, &[&id]).await.unwrap();
    walked(&mut role, &db, a).await;
    steps_on(&mut role, 3).await;
    assert_eq!(session_rows(&db, b).await, (0, 1));

    let by_path =
        "UPDATE endpoint SET catch_all = false, random_access = NULL, random_event = NULL";
    db.postgres().execute(by_path, &[]).await.unwrap();
    walked(&mut role, &db, b).await;
    role.stop().await;
}

// Property (restricted: a list): with a `[collect] relays` list every listed path walks, also beside an `endpoint` row
// that an earlier `"discovered"` run left: the census tests no endpoint of a list, so the row stays, and its reference,
// `active` in the registry, is not listed and has no actor. Source of truth: docs/spec/collect.md#one-walk ("every
// listed path walks"); `sessions FINAL`.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn listed_path_walks() {
    let db = TempDb::new().await;
    let (_net, relays) = catch_all_host(&db, &["", "/x"]).await;
    step_1(&db).await;
    let mut role = Role::start(&db, &relays[1..], OCT_1).await;
    walked(&mut role, &db, relays[1].0).await;
    role.stop().await;
    assert_eq!(session_rows(&db, relays[0].0).await, (0, 0));
}
