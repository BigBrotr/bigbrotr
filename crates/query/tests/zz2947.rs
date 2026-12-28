//! Throwaway measure of #2947: never committed.
#![allow(clippy::unwrap_used, clippy::panic, dead_code)]
mod common;
use bigbrotr_query::{Budget, Newest};
use bigbrotr_store::writer::Lane;
use common::{Reads, acknowledge_of, database, filter, next_of, query, run};
use std::time::{Duration, Instant};
const E0: u64 = 1_796_100_000_000;
fn env(name: &str, or: &str) -> String {
    std::env::var(name).unwrap_or_else(|_| or.to_owned())
}
#[tokio::test(flavor = "multi_thread")]
#[ignore]
async fn measure() {
    let db = database().await;
    let q = query(&db).await;
    let start = q.arrivals_end(Lane::Live).await.unwrap();
    let epochs: u64 = env("EPOCHS", "8").parse().unwrap();
    let limit = env("LIMIT", "500");
    let pages: usize = env("PAGES", "10").parse().unwrap();
    let block = env("BLOCK", "500");
    run(&db, "SYSTEM STOP MERGES events").await;
    let parts: Vec<String> = db.clickhouse().query("SELECT DISTINCT partition FROM system.parts WHERE database = 'bigbrotr' AND table = 'events' AND active").fetch_all().await.unwrap();
    for p in parts {
        run(
            &db,
            &format!("ALTER TABLE events ATTACH PARTITION {p} FROM bigbrotr.events"),
        )
        .await;
    }
    // epochs of 20,000 events, in blocks of BLOCK neighbours in time from anywhere in the record
    let n: Vec<u64> = db
        .clickhouse()
        .query("SELECT count() FROM events")
        .fetch_all()
        .await
        .unwrap();
    let all = (n[0] / 20_000).max(epochs);
    run(&db, &format!(
        "INSERT INTO by_arrival SELECT {E0} + e * 10000, substring(id, 1, 8), kind, created_at, substring(pubkey, 1, 4) FROM \
         (SELECT *, cityHash64(intDiv(row_number() OVER (ORDER BY created_at, id), {block}), {}) % {all} AS e FROM \
         (SELECT kind, pubkey, created_at, id FROM events)) WHERE e < {epochs}", env("SEED", "1"))).await;
    // NEWEST: the events of one day of the record as they came live, an epoch a minute
    if env("NEWEST", "") != "" {
        run(&db, "TRUNCATE TABLE by_arrival").await;
        let from: u64 = env("NEWEST", "0").parse().unwrap();
        run(&db, &format!(
            "INSERT INTO by_arrival SELECT (intDiv(created_at, 60) + 1) * 60000, substring(id, 1, 8), kind, created_at, substring(pubkey, 1, 4) FROM events \
             WHERE created_at >= {from} AND created_at < {from} + 86400")).await;
    }
    let numbers: Vec<u64> = db
        .clickhouse()
        .query("SELECT DISTINCT epoch FROM by_arrival ORDER BY epoch")
        .fetch_all()
        .await
        .unwrap();
    acknowledge_of(&db, "live", &numbers).await;
    let load = || {
        std::fs::read_to_string("/proc/loadavg")
            .unwrap()
            .split(' ')
            .next()
            .unwrap()
            .to_owned()
    };
    let before = load();
    let budget = Budget {
        max_time: Duration::from_secs(600),
        ..Budget::OPERATOR
    };
    let from = Reads::from_now(&db).await;
    let (mut took, mut got) = (Vec::new(), Vec::new());
    if env("MODE", "walk") == "walk" {
        let f = filter(&format!(r#"{{"sort": "arrived_ms", "limit": {limit}}}"#));
        let mut after = None;
        for _ in 0..pages {
            let at = Instant::now();
            let page = q
                .events(&f, Newest::OfAnyDate, after.as_ref(), budget)
                .await
                .unwrap();
            took.push(at.elapsed());
            got.push(page.items.as_ref().unwrap().len());
            after = next_of(&page);
        }
    } else {
        let mut at = start;
        for _ in 0..pages {
            let t = Instant::now();
            let page = q
                .arrived(Lane::Live, || None, at, 1 << 20, budget)
                .await
                .unwrap();
            took.push(t.elapsed());
            got.push(page.events.len());
            at = page.at;
        }
    }
    let sum: f64 = took.iter().map(Duration::as_secs_f64).sum();
    let n: usize = got.iter().sum();
    let mut ms: Vec<u128> = took.iter().map(Duration::as_millis).collect();
    ms.sort_unstable();
    println!(
        "MEASURE pages {pages} events {n} in {sum:.1} s = {:.0}/s, page median {} ms max {} ms, load {before} to {}, items {got:?}",
        n as f64 / sum,
        ms[ms.len() / 2],
        ms[ms.len() - 1],
        load()
    );
    let _ = from.all_so_far(&db).await;
    let rows: Vec<String> = db.query_log(&format!(
        "SELECT concat(log_comment, ' ', arrayStringConcat(arraySort(arrayFilter(t -> t LIKE '%.%', tables)), ','), ': n ', toString(count()), ', ms ', toString(round(quantile(0.5)(query_duration_ms))), \
         ', cpu ms ', toString(round(quantile(0.5)(ProfileEvents['OSCPUVirtualTimeMicroseconds'] / 1e3))), ', rows ', toString(round(avg(read_rows))), ', marks ', toString(round(avg(ProfileEvents['SelectedMarks']))), \
         ', MB ', toString(round(avg(read_bytes) / 1e6, 1)), ', gives ', toString(round(avg(result_rows))), ', mem MB ', toString(round(max(memory_usage) / 1e6)), ', arms ', toString(round(avg(1 + countSubstrings(query, 'UNION ALL'))))) \
         FROM system.query_log WHERE current_database = ? AND type = 'QueryFinish' AND startsWith(log_comment, 'query ') AND query_start_time_microseconds >= '{}' GROUP BY log_comment, arraySort(arrayFilter(t -> t LIKE '%.%', tables)) ORDER BY min(query_start_time_microseconds)", from.0), 1).await;
    for r in rows {
        println!("MEASURE   {r}");
    }
}
