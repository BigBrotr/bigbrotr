//! What a removal takes from the statistics. A pubkey leaves each table whose rows are of one (`TABLES`), and the counts of its
//! own events leave the rows that hold them beside what others wrote about it. After an event or an import the tables that are
//! made from events are made again. One that read the record before cannot bring a pubkey back: around the statement that
//! puts its rows in place it takes them out again (`take_out`).

use bigbrotr_core::unix_ms;

use super::{Removal, What};
use crate::ops::{REBUILT, bulk, rebuild};
use crate::pg::Again;
use crate::pg::rows::{job, removal};
use crate::tables::TABLES;
use crate::upkeep::fit::{INDEXES, delete, first};
use crate::{Error, Store, ch_error};

/// Every table that the day job makes from events.
const MADE_OF_EVENTS: [&str; 6] = [
    "author_kind",
    "current",
    "deletion",
    "list_span",
    "author_counts",
    "write_relay_span",
];

/// The tables that an act leaves by steps of its own, before these here: the record with its tray, and its indexes.
const OF_THE_RECORD: [&str; 4] = ["events", "copy_changes", "tray_events", "tray_copy_changes"];

/// The tables whose row has the counts of the events of its key (`OWN`) beside what others wrote about it.
const BESIDE: [&str; 2] = ["author_counts", RANK];

/// The ranking: a key is in it because somebody follows it, because it is a seed, or because it follows somebody.
const RANK: &str = "rank";

/// Whether a row of `BESIDE` counts no event of its key. The time alone does not say it: an event can have the largest one.
const NO_EVENT: &str =
    "first_ca = 18446744073709551615 AND posts = 0 AND replies = 0 AND reports_sent = 0";

/// The columns of the events of the key in the tables of `BESIDE`, each with its value of a key with no event.
const OWN: &str = "18446744073709551615 AS first_ca, 0 AS posts, 0 AS replies, 0 AS reports_sent";

/// The rows of `table` that are of one of `pubkeys`, in hex; `None`: its rows are of no pubkey.
fn of_pubkeys(table: &str, pubkeys: &[String]) -> Option<String> {
    let column = TABLES.iter().find(|t| t.name == table)?.pubkey?;
    // A table of counts has the first 8 bytes.
    let digits = if column == "pubkey8" { 16 } else { 64 };
    let keys = (pubkeys.iter()).map(|pubkey| format!("unhex('{}')", &pubkey[..digits]));
    Some(format!("{column} IN ({})", Vec::from_iter(keys).join(", ")))
}

/// The jobs that make every table of `MADE_OF_EVENTS` again from the record.
pub(crate) fn made_again() -> Vec<String> {
    MADE_OF_EVENTS
        .map(|table| format!("rebuild:{table}"))
        .to_vec()
}

/// The jobs that make every index again.
pub(crate) fn indexes_again() -> Vec<String> {
    REBUILT.map(rebuild::job_name).to_vec()
}

/// Queues the tables that name the versions of a list one by one, of kinds that the rule can take: what goes stays in them
/// until they are made again. Before the first one goes, so a stop leaves the row.
pub(crate) async fn lists_again(store: &Store) -> Result<(), Error> {
    let names = ["list_span", "write_relay_span"].map(|table| format!("rebuild:{table}"));
    job::queue(store.postgres(), &names, &serde_json::json!({})).await
}

/// Takes what `removal` names out of every table.
pub(super) async fn leave(store: &Store, removal: &Removal) -> Result<(), Error> {
    let What::Pubkey(pubkey) = removal.what else {
        let args = serde_json::json!({ "removal": removal.id });
        return job::queue(store.postgres(), &made_again(), &args).await;
    };
    let pubkey = [hex::encode(pubkey.0)];
    let tables = TABLES.iter().filter(|t| t.pubkey.is_some()).map(|t| t.name);
    let is_left = |table: &&str| {
        OF_THE_RECORD.contains(table) || INDEXES.iter().any(|(index, ..)| index == table)
    };
    for table in tables.filter(|table| !is_left(table)) {
        out_of(store, table, table, &pubkey).await?;
    }
    Ok(())
}

/// Takes each pubkey that a person removed out of `into`, a table with the columns of the statistics table `table` whose
/// rows count the insert days up to `day`: those of a removal that goes on, and of one that ended after `day`. So a job that
/// calls this once its rows are in `table` leaves none, whenever the removal begins; one that calls it before that too
/// shows none. Returns whether it wrote rows of its own into `into`, the counts of others (`BESIDE`): an insert, which is on
/// the disk only when `into` syncs its inserts.
pub async fn take_out(store: &Store, table: &str, into: &str, day: i32) -> Result<bool, Error> {
    let after = (i64::from(day) + 1) * 86_400_000;
    let is_new = |r: &Removal| r.done_at.is_none_or(|at| unix_ms(at) >= after);
    let removals = store.postgres_run(Again::Always, removal::all).await?;
    let of = |r: Removal| match r.what {
        What::Pubkey(pubkey) if is_new(&r) => Some(hex::encode(pubkey.0)),
        _ => None,
    };
    let pubkeys: Vec<String> = removals.into_iter().filter_map(of).collect();
    if pubkeys.is_empty() {
        return Ok(false);
    }
    out_of(store, table, into, &pubkeys).await
}

/// Takes `pubkeys`, in hex, out of `into`, which has the columns of `table`. The answer: that of `take_out`.
async fn out_of(store: &Store, table: &str, into: &str, pubkeys: &[String]) -> Result<bool, Error> {
    let Some(of_keys) = of_pubkeys(table, pubkeys) else {
        return Ok(false);
    };
    // Whether others name the key. Of one that nobody follows only a seed has a score.
    let others = BESIDE.contains(&table).then_some(match table {
        RANK => "(followers > 0 OR score > 0)",
        _ => "(reactions_recd > 0 OR reports_recd > 0)",
    });
    let filter = others.map_or_else(
        || of_keys.clone(),
        |others| format!("{of_keys} AND NOT ({others} AND {NO_EVENT})"),
    );
    if table == RANK {
        follows_out(store, &of_keys).await?;
    }
    if first(store, into, &filter).await?.is_none() {
        return Ok(false);
    }
    let ch = bulk::limited(store.clickhouse());
    if let Some(others) = others {
        // Before the delete: a run that stops between the two does both again, and a count of others is never lost.
        let rows = match table {
            RANK => format!(
                "SELECT * FROM {into} WHERE {filter} AND {others} AND (run, pubkey) NOT IN \
                   (SELECT run, pubkey FROM {into} WHERE {of_keys} AND {NO_EVENT})"
            ),
            _ => format!("SELECT * FROM {into} FINAL WHERE {filter} AND {others}"),
        };
        ch.query(&format!(
            "INSERT INTO {into} SELECT * REPLACE ({OWN}) FROM ({rows})"
        ))
        .execute()
        .await
        .map_err(ch_error(format!("write the counts of others in {into}")))?;
    }
    delete(store, into, None, &filter).await?;
    Ok(others.is_some())
}

/// Takes the follows of the keys `of_keys`, a condition on the ranking, out of the graphs of the ranking, and writes the number of the edges that
/// each graph has left into the row of its run: a reader compares the two, and serve reads a graph anew whose number is
/// another. It writes that number also after a run that stopped between the two.
async fn follows_out(store: &Store, of_keys: &str) -> Result<(), Error> {
    let ch = bulk::limited(store.clickhouse());
    let nodes: Vec<(u32, u32)> = ch
        .query(&format!("SELECT run, node FROM {RANK} WHERE {of_keys}"))
        .fetch_all()
        .await
        .map_err(ch_error("read the nodes of the removed pubkeys"))?;
    let nodes: Vec<String> = (nodes.iter())
        .map(|(run, node)| format!("({run}, {node})"))
        .collect();
    let of_them = format!("(run, source) IN ({})", nodes.join(", "));
    if !nodes.is_empty() {
        delete(store, "rank_edges", None, &of_them).await?;
    }
    ch.query(&format!(
        "INSERT INTO rank_runs \
         SELECT r.* REPLACE (r.ended + toIntervalMillisecond(1) AS ended, e.n AS edges) \
         FROM (SELECT * FROM rank_runs FINAL WHERE converged = 1 AND run IN (SELECT run FROM {RANK} GROUP BY run) \
               ORDER BY run DESC LIMIT 2) AS r \
         LEFT JOIN (SELECT run, count() AS n FROM rank_edges GROUP BY run) AS e ON e.run = r.run \
         WHERE r.edges != e.n"
    ))
    .execute()
    .await
    .map_err(ch_error("write the number of the follows of a ranking"))
}
