//! What `reader_public`, the user of a request with no token, reads once the jobs have run
//! (docs/spec/security.md#public-mode).

use std::collections::BTreeSet;

use bigbrotr_core::policy::RESTRICTED;
use bigbrotr_jobs::stats::health;
use bigbrotr_jobs::stats::rebuild::{self, Removed};

use crate::month::answers;
use crate::rebuild::{every_table, months, prune_before, rig};
use crate::rig::{D, DAY, Ev, ONE, Rig, T, after};

/// The one author of the restricted events, whom they name and what they cite: no other event has these bytes.
const WRITER: &str = "c1a7d3e5f1c2b3a4d5e6f7a8b9cadbecfd1e2f3a4b5c6d7e8f9aabbccddeeff1";
const RECEIVER: &str = "c2b7d3e5f1c2b3a4d5e6f7a8b9cadbecfd1e2f3a4b5c6d7e8f9aabbccddeeff2";
const CITED: &str = "c3c7d3e5f1c2b3a4d5e6f7a8b9cadbecfd1e2f3a4b5c6d7e8f9aabbccddeeff3";
const WORD: &str = "lookword";

/// The names that a job gives to a copy of a table (docs/spec/statistics.md#in-place, #slice-cut, #parts).
const COPIES: [&str; 3] = ["next", "slice", "part"];

fn id(n: usize) -> String {
    format!("c4{n:02x}d3e5f1c2b3a4d5e6f7a8b9cadbecfd1e2f3a4b5c6d7e8f9aabbccddeeff4")
}

/// Three events of each restricted kind, one of them in a month that goes, each on two relays.
fn hidden() -> Vec<Ev> {
    let mut events = Vec::new();
    for kind in RESTRICTED {
        for (at, ins) in [(T, D), (T - 60 * DAY, D + 1), (T + DAY, D + 1)] {
            let ev = Ev::new(kind.0, WRITER, at, &id(events.len()), ins)
                .seen(2, "req", T + DAY + 60, D + 1)
                .tag(&["client", WORD])
                .tag(&["d", WORD])
                .tag(&["t", WORD])
                .tag(&["r", "wss://lookword.example"])
                .tag(&["p", RECEIVER])
                .tag(&["e", CITED])
                .text(WORD);
            events.push(ev);
        }
    }
    events
}

/// How many rows of `table` hold a trace of a restricted event, as `user` reads it, or the admin user with none. `None`:
/// the engine refuses this user the table.
async fn traces(rig: &Rig, user: Option<&str>, table: &str) -> Option<u64> {
    let ids = (0..hidden().len()).map(id);
    let names = [WRITER, RECEIVER, CITED].map(str::to_owned);
    let bytes = names.into_iter().chain(ids).flat_map(|hex| {
        // in hex, as a view gives it, and the first bytes, as each table has them
        let first = format!("unhex('{}')", &hex[..8]);
        [format!("'{hex}'"), first]
    });
    let any: Vec<String> = bytes
        .chain([format!("'{WORD}'")])
        .map(|trace| format!("position(r, {trace}) > 0"))
        .collect();
    let sql = format!(
        "SELECT count() FROM (SELECT formatRowNoNewline('TSV', *) AS r FROM `{table}`) WHERE {}",
        any.join(" OR ")
    );
    let engine = match user {
        Some(user) => rig.db.clickhouse_as(user),
        None => rig.db.clickhouse().clone(),
    };
    match engine.query(&sql).fetch_one().await {
        Ok(rows) => Some(rows),
        Err(e) if e.to_string().contains("ACCESS_DENIED") => None,
        Err(e) => panic!("{table}: {e}"),
    }
}

/// Each table and view of the database that a plain `SELECT` reads.
async fn tables(rig: &Rig) -> Vec<String> {
    rig.read(
        "SELECT name FROM system.tables WHERE database = currentDatabase() AND engine != 'Dictionary' \
         AND NOT match(create_table_query, '\\\\{[a-z_]+:') ORDER BY name",
    )
    .await
}

/// The tables and views that give `user` a trace, and those that the engine refuses it.
async fn look(rig: &Rig, user: &str) -> (Vec<String>, BTreeSet<String>) {
    let (mut read, mut refused) = (Vec::new(), BTreeSet::new());
    for table in tables(rig).await {
        match traces(rig, Some(user), &table).await {
            Some(0) => {}
            Some(rows) => read.push(format!("{table}: {rows}")),
            None => _ = refused.insert(table),
        }
    }
    (read, refused)
}

// Property: after the jobs of the days and of a month, and a removed month, `reader_public` reads no trace of a restricted
// event in any table or view of the database, though the admin user finds them in the copies that the jobs left; and it
// is refused each copy of a table with such a trace, by each of the names that a job gives one. The same after a rebuild
// of every table. Source of truth: the events written here, and the tables that the engine lists.
#[tokio::test]
async fn no_working_table_for_a_visitor() {
    let rig = rig().await;
    every_table(&rig).await;
    rig.write(&hidden()).await;
    answers(&rig).await;
    rig.run(D + 2).await;
    months(&rig).await;
    prune_before(&rig, "2026-11").await;

    let mut held = Vec::new();
    for table in tables(&rig).await {
        if traces(&rig, None, &table).await.unwrap() > 0 {
            held.push(table);
        }
    }
    let left: Vec<&String> = held
        .iter()
        .filter(|t| COPIES.iter().any(|copy| t.ends_with(&format!("_{copy}"))))
        .collect();
    assert!(left.len() > 4, "the jobs leave no copy: {held:?}");

    let views =
        "SELECT name FROM system.tables WHERE database = currentDatabase() AND engine = 'View'";
    let views = rig.read(views).await;
    let whole = held
        .iter()
        .filter(|t| !left.contains(t) && !views.contains(t));
    let mut copies = BTreeSet::new();
    for table in whole {
        for copy in COPIES {
            let name = format!("{table}_{copy}");
            rig.ch(&format!("CREATE TABLE IF NOT EXISTS {name} AS {table}"))
                .await;
            rig.ch(&format!("INSERT INTO {name} SELECT * FROM {table}"))
                .await;
            copies.insert(name);
        }
    }
    assert!(copies.len() > 20, "{copies:?}");

    let visitor = rig.db.reader_public().await;
    let (read, refused) = look(&rig, &visitor).await;
    assert_eq!(read, Vec::<String>::new());
    let open: Vec<&String> = copies.difference(&refused).collect();
    assert_eq!(open, Vec::<&String>::new());

    // A rebuild puts another table under each name and takes the copies away. The tables of the census need a day that a
    // later round ended.
    rig.ch(&format!(
        "INSERT INTO rounds (round, monitor, started, finished, canary, status) \
         VALUES (1, 1, {T}, {T} + 300, 'ok', 'ok'), (2, 1, {T} + {DAY}, {T} + {DAY} + 300, 'ok', 'ok')"
    ))
    .await;
    health::run(rig.job(), after(D + 2)).await.unwrap();
    let mut names = rebuild::names().unwrap();
    names.retain(|name| *name != "arrival_spread");
    let again = Box::pin(rebuild::run(
        rig.job(),
        &names,
        Removed::Keep,
        after(D + 2),
        ONE,
    ));
    let again = rig.beside_collect(again).await.unwrap().unwrap();
    assert!(again.failed.is_empty(), "{:?}", again.failed);
    assert!(traces(&rig, None, "author_kind").await > Some(0));
    let (read, _) = look(&rig, &visitor).await;
    assert_eq!(read, Vec::<String>::new());
}
