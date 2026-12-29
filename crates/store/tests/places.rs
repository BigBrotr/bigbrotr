//! The places of each part of the program in ClickHouse, and the wait after a refusal (docs/spec/deploy.md#places).
#![allow(clippy::unwrap_used, clippy::panic, clippy::as_conversions)]

use std::path::Path;
use std::pin::pin;

use bigbrotr_core::doc::Provenance;
use bigbrotr_core::url::Network;
use bigbrotr_store::Store;
use bigbrotr_store::client::Places;
use bigbrotr_store::config_log::ConfigStart;
use bigbrotr_store::metrics::StoreMetrics;
use bigbrotr_store::migrations::{Machine, most_statements};
use bigbrotr_store::ops::Hooks;
use bigbrotr_store::ops::repair::{self, DayStep};
use bigbrotr_store::testkit::{Running, TempDb};

/// `n` statements of `store` that run until they are dropped, each with its place.
async fn running(store: &Store, n: usize) -> Vec<Running> {
    let mut held = Vec::new();
    for _ in 0..n {
        held.push(Running::on(store).await);
    }
    held
}

/// How many statements of `role` run in this pair.
async fn runs(db: &TempDb, role: &str) -> u64 {
    db.clickhouse()
        .query("SELECT count() FROM system.processes WHERE user = ?")
        .bind(db.user(role))
        .fetch_one()
        .await
        .unwrap()
}

/// `role` runs at most `most` statements at one time in this pair, as in a ClickHouse with that many places left.
async fn takes(db: &TempDb, role: &str, most: u64) {
    let sql = format!(
        "ALTER USER {} MODIFY SETTINGS max_concurrent_queries_for_user = {most}",
        db.user(role)
    );
    db.clickhouse().query(&sql).execute().await.unwrap();
}

// Property: the table of the specification is the program: each part with its places, for a small and a large part of
// ClickHouse, and the limit of the server, which is their sum, so no part needs a place of another one. Source of truth:
// the table of docs/spec/deploy.md#places, added up here; the numbers of the two reader users by the formulas of
// docs/spec/flow.md#reader-limits; the shares of `"3GB"` and `"24GB"` of docs/spec/config.md#shares.
#[test]
fn the_table_is_the_program() {
    let path = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../docs/spec/deploy.md");
    let text = std::fs::read_to_string(path).unwrap();
    let (_, text) = text.split_once("<a id=\"places\"></a>").unwrap();
    let rows = text.lines().skip_while(|l| !l.starts_with("|---"));
    let rows = rows.skip(1).take_while(|l| l.starts_with('|'));
    let mut table: Vec<(String, [u64; 2])> = rows
        .map(|line| {
            let cells: Vec<&str> = line.trim_matches('|').split('|').map(str::trim).collect();
            let [part, small, large] = cells[..] else {
                panic!("{line}")
            };
            let n = |cell: &str| {
                cell.parse::<u64>()
                    .unwrap_or_else(|e| panic!("{line}: {e}"))
            };
            (part.to_owned(), [n(small), n(large)])
        })
        .collect();
    let (name, sums) = table.pop().unwrap();
    assert_eq!(name, "the sum: `max_concurrent_queries`");

    for (column, clickhouse_share, cores) in [(0, 1_434_299_808, 4), (1, 15_924_299_808, 28)] {
        let written: Vec<(&str, u64)> = table.iter().map(|(p, n)| (&**p, n[column])).collect();
        let small_reads = |bytes: u64, of: u64| bytes / (of * 1024 * 1024);
        let reader = small_reads(clickhouse_share / 2, 256).clamp(4, 16);
        let public = small_reads(clickhouse_share / 8, 128).clamp(2, 8);
        let of = |login: u64| usize::try_from(login).unwrap();
        let serve = [Places::operator(of(reader)), Places::visitors(of(public))];
        let people = reader - serve[0].most as u64;
        let mut parts: Vec<(&str, u64)> = Places::FIXED.map(|p| (p.part, p.most as u64)).into();
        parts.extend(serve.map(|p| (p.part, p.most as u64)));
        parts.push(("people who read as `reader` beside serve", people));
        parts.sort_unstable();
        let mut sorted = written.clone();
        sorted.sort_unstable();
        assert_eq!(sorted, parts);
        let sum: u64 = written.iter().map(|(_, n)| n).sum();
        let machine = Machine {
            clickhouse_share,
            cores,
        };
        assert_eq!(sum, sums[column]);
        assert_eq!(sum, most_statements(machine));
    }
}

// Property: a part whose places are all taken sends nothing more: its next statement waits in the process, and goes out
// when one of its statements ends. Another part of the same login goes on meanwhile: live never waits for history. No
// statement is refused. Source of truth: `system.processes` as the admin user.
#[tokio::test]
async fn a_full_part_waits_alone() {
    let db = TempDb::new().await;
    let metrics = StoreMetrics::default();
    let store = async || db.store_as("collect").await.with_metrics(&metrics);
    let history = store().await.with_places(Places::HISTORY);
    let live = store().await.with_places(Places::LIVE);
    let full = Places::HISTORY.most;
    let mut held = running(&history, full).await;
    assert_eq!(runs(&db, "collect").await, full as u64);

    let mut next = pin!(history.clickhouse().query("SELECT 5").fetch_one::<u8>());
    for _ in 0..20 {
        let beside = async {
            let read = live.clickhouse().query("SELECT 6").fetch_one::<u8>();
            assert_eq!(read.await.unwrap(), 6);
            runs(&db, "collect").await
        };
        tokio::select! {
            biased;
            _ = &mut next => panic!("a statement over the places of its part"),
            running = beside => assert!(running >= full as u64, "{running}: a held one ended"),
        }
    }
    drop(held.pop());
    assert_eq!(next.await.unwrap(), 5);
    assert_eq!(metrics.refusals.total(), 0);
}

// Property: a ClickHouse that takes no statement of a role holds it and ends nothing: the store of the role opens, and
// its read and its insert go out again until they pass, each once. Meanwhile the store says since when it waits, the
// server says whose statements run, and the metric counts each refusal. Source of truth: `max_concurrent_queries_for_user`
// of the user, at which ClickHouse answers with code 202, the one of `max_concurrent_queries`; the row of `config_log`
// and the text of the metrics.
#[tokio::test]
async fn a_refused_statement_goes_out_again() {
    let db = TempDb::new().await;
    let beside = db.store_as("collect").await;
    takes(&db, "collect", 2).await;
    let held = running(&beside, 2).await;

    let metrics = StoreMetrics::default();
    let store = db.store_as("collect").await.with_metrics(&metrics);
    let start = ConfigStart {
        at_ms: 1_765_000_000_123,
        config_hash: [0xab; 32],
        provenance: Provenance::All,
        levels: serde_json::json!({ "default": "full" }),
        since: 0,
        networks: vec![Network::Clearnet],
    };
    let mut work = pin!(async {
        tokio::join!(
            store.clickhouse().query("SELECT 7").fetch_one::<u8>(),
            store.log_config(&start),
        )
    });
    let refused = async {
        while metrics.refusals.total() < 6 {
            let (_, runs) = db.store().clickhouse_statements().await.unwrap();
            let of_role = runs.iter().find(|(user, _)| *user == db.user("collect"));
            assert_eq!(of_role.map(|(_, n)| *n), Some(2), "{runs:?}");
        }
    };
    tokio::select! {
        done = &mut work => panic!("over the limit of its user: {done:?}"),
        () = refused => {}
    }
    assert!(store.refused_since_ms().is_some());

    drop(held);
    let (read, logged) = work.await;
    assert_eq!(read.unwrap(), 7);
    logged.unwrap();
    let rows: u64 = db
        .clickhouse()
        .query("SELECT count() FROM config_log")
        .fetch_one()
        .await
        .unwrap();
    assert_eq!(rows, 1);
    assert_eq!(store.refused_since_ms(), None);
    assert!(metrics.refusals.total() >= 6);
}

// Property: a ClickHouse statement inside a transaction of PostgreSQL waits for a place only so long: then it is an error
// that says busy, whether ClickHouse refuses it or its own part is full, and the transaction leaves nothing. Here it is
// the second insert of the repair of a marked day: the places go while the delete of the mark is open, and the mark is
// there again. With the places back the repair passes. Source of truth: docs/spec/deploy.md#places (5 s), and the row of
// `marked_day`.
#[tokio::test]
async fn a_transaction_waits_five_seconds() {
    let db = TempDb::new().await;
    db.postgres()
        .execute(
            "INSERT INTO marked_day VALUES ('id_index', 20797, now())",
            &[],
        )
        .await
        .unwrap();
    let marks = async || -> i64 {
        let marks = db
            .postgres()
            .query_one("SELECT count(*) FROM marked_day", &[]);
        marks.await.unwrap().get(0)
    };
    let metrics = StoreMetrics::default();
    let full = db.store_as("collect").await.with_places(Places::JOBS);
    let refused = db.store_as("collect").await.with_metrics(&metrics);
    let beside = db.store_as("collect").await;

    let mut held = Vec::new();
    let part = async { held = running(&full, Places::JOBS.most).await };
    let hooks = Hooks::awaiting(DayStep::Deleted, part);
    let e = repair::rebuild_marked_with(&full, None, hooks)
        .await
        .unwrap_err();
    assert!(e.is_busy(), "{e}");
    assert_eq!(marks().await, 1);
    held.clear();

    let part = async {
        held = running(&beside, 1).await;
        takes(&db, "collect", 1).await;
    };
    let hooks = Hooks::awaiting(DayStep::Deleted, part);
    let e = repair::rebuild_marked_with(&refused, None, hooks)
        .await
        .unwrap_err();
    assert!(e.is_busy(), "{e}");
    assert!(metrics.refusals.total() > 1);
    assert_eq!(marks().await, 1);
    held.clear();

    takes(&db, "collect", 16).await;
    let done = repair::rebuild_marked_with(&refused, None, Hooks::default())
        .await
        .unwrap();
    assert_eq!((done.len(), marks().await), (1, 0));
}
