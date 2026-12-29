//! What the removal of an author takes from the statistics (docs/spec/data.md#stays-removed): the rows of the key in each
//! table that has a column for an author, and the counts of its own events beside those of what others wrote about it.
//! They go at the end of the removal with no lock of the day job, so the action waits for no day and no rebuild. One that
//! read the record before cannot bring them back: around the statement that puts its rows in place it takes them out
//! again (`take_out`).

use bigbrotr_core::PubKey;

use super::{Lock, keys};
use crate::ops::bulk;
use crate::pg::rows::job;
use crate::{Error, Store, ch_error};

/// Each statistics table whose rows are of one author, with the column of the key; `pk8` is its first 8 bytes.
pub const OF_AUTHOR: [(&str, &str); 9] = [
    ("author_day", "pk8"),
    ("author_kind", "pubkey"),
    ("author_relay", "pk8"),
    ("current", "pubkey"),
    ("deletion", "author"),
    ("list_span", "author"),
    ("selective_absence_author", "author"),
    ("write_relay_span", "pubkey"),
    ("zap_signer_month", "signer"),
];

/// The tables whose row has the counts of the events of its key (`OWN`) beside what others wrote about it.
pub const BESIDE: [&str; 2] = ["author_counts", RANK];

/// The ranking: a key is in it because somebody follows it, because it is a seed, or because it follows somebody.
const RANK: &str = "rank";

/// Whether a row of `BESIDE` counts no event of its key. The time alone does not say it: an event can have the largest one.
const NO_EVENT: &str =
    "first_ca = 18446744073709551615 AND posts = 0 AND replies = 0 AND reports_sent = 0";

/// The columns of the events of the key in the tables of `BESIDE`, each with its value of a key with no event.
const OWN: &str = "18446744073709551615 AS first_ca, 0 AS posts, 0 AS replies, 0 AS reports_sent";

/// The kind of a zap receipt.
const RECEIPT: u16 = 9_735;

/// One table of the receipts: its rebuild makes all of them (docs/spec/statistics.md#zap-month).
const OF_RECEIPTS: &str = "rebuild:zap_month";

/// The column of the author in `table`, and how many bytes of the key it has.
fn column(table: &str) -> Option<(&'static str, usize)> {
    let (_, column) = OF_AUTHOR.iter().find(|(name, _)| *name == table)?;
    Some((column, if *column == "pk8" { 8 } else { 32 }))
}

/// The rows of `table` in a copy of removed months that no removal of an author took since, as SQL: `rows` gives them as
/// tuples `r` of `columns`, each with the time `at` of its copy.
pub(super) fn since_removal(table: &str, columns: &[(String, String)], rows: &str) -> String {
    let author = column(table)
        .and_then(|(name, bytes)| Some((columns.iter().position(|(of, _)| of == name)?, bytes)));
    let Some((place, bytes)) = author else {
        return format!("SELECT untuple(r) FROM ({rows})");
    };
    format!(
        "SELECT untuple(c.r) FROM ({rows}) AS c LEFT JOIN ( \
           SELECT substring(unhex(JSONExtractString(arg)), 1, {bytes}) AS author, \
                  max(toUnixTimestamp64Milli(updated)) AS ended \
           FROM prune_log FINAL WHERE what = 'author' GROUP BY author) AS gone \
         ON gone.author = substring(tupleElement(c.r, {}), 1, {bytes}) WHERE c.at > gone.ended",
        place + 1
    )
}

/// Takes `author`, whom the run `id` removes, out of every table, and queues the rebuild of the tables of the zap receipts
/// when the author signed one that went: what a receipt was the first for, another one counts for now. Returns that job.
pub(super) async fn leave(
    store: &Store,
    lock: &Lock,
    id: u64,
    author: PubKey,
) -> Result<Vec<String>, Error> {
    let mut rebuilds = Vec::new();
    let receipts = format!("run = {id} AND kind = {RECEIPT}");
    if keys::any(store, "prune_keys", &receipts).await? {
        rebuilds.push(OF_RECEIPTS.to_owned());
        lock.prove().await?;
        let args = serde_json::json!({ "prune": id });
        job::queue(store.postgres(), &rebuilds, &args).await?;
    }
    let author = [hex::encode(author.0)];
    for table in OF_AUTHOR.map(|(table, _)| table).into_iter().chain(BESIDE) {
        lock.prove().await?;
        out_of(store, table, table, &author).await?;
    }
    Ok(rebuilds)
}

/// Takes each author whom a person removed out of `into`, a table with the columns of the statistics table `table` whose
/// rows count the insert days up to `day`: those of a removal that runs now, and of one that ended after `day`, for no
/// event of such an author of these days is in the record any more. The row of a removal is there before its first
/// delete, and the tables come last. So a job that calls this once its rows are in `table` leaves none, whenever the
/// removal begins; one that calls it before that too shows none. Returns whether it wrote rows of its own into `into`, the
/// counts of others (`BESIDE`): an insert, which is on the disk only when `into` syncs its inserts.
pub async fn take_out(store: &Store, table: &str, into: &str, day: i32) -> Result<bool, Error> {
    if column(table).is_none() && !BESIDE.contains(&table) {
        return Ok(false);
    }
    let authors: Vec<String> = store
        .clickhouse()
        .query(
            "SELECT DISTINCT JSONExtractString(arg) FROM prune_log FINAL \
             WHERE what = 'author' AND (state = 'running' OR toInt32(toDate(updated, 'UTC')) > ?)",
        )
        .bind(day)
        .fetch_all()
        .await
        .map_err(ch_error("read the removed authors"))?;
    if authors.is_empty() {
        return Ok(false);
    }
    out_of(store, table, into, &authors).await
}

/// Takes `authors`, keys in hex, out of `into`, which has the columns of `table`. The answer: that of `take_out`.
async fn out_of(store: &Store, table: &str, into: &str, authors: &[String]) -> Result<bool, Error> {
    let (key, bytes) = column(table).unwrap_or(("pubkey", 32));
    let keys: Vec<String> = authors
        .iter()
        .filter_map(|author| author.get(..2 * bytes))
        .map(|author| format!("unhex('{author}')"))
        .collect();
    let of_keys = format!("{key} IN ({})", keys.join(", "));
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
        follows_out(store, &keys.join(", ")).await?;
    }
    if !keys::any(store, into, &filter).await? {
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
    ch.query(&format!("DELETE FROM {into} WHERE {filter}"))
        .execute()
        .await
        .map_err(ch_error(format!("take a removed author out of {into}")))?;
    Ok(others.is_some())
}

/// Takes the follows of `keys`, a list in SQL, out of the graphs of the ranking, and writes the number of the edges that
/// each graph has left into the row of its run: a reader compares the two, and serve reads a graph anew whose number is
/// another. It writes that number also after a run that stopped between the two.
async fn follows_out(store: &Store, keys: &str) -> Result<(), Error> {
    let ch = bulk::limited(store.clickhouse());
    let nodes: Vec<(u32, u32)> = ch
        .query(&format!(
            "SELECT run, node FROM {RANK} WHERE pubkey IN ({keys})"
        ))
        .fetch_all()
        .await
        .map_err(ch_error("read the nodes of the removed authors"))?;
    let nodes: Vec<String> = (nodes.iter())
        .map(|(run, node)| format!("({run}, {node})"))
        .collect();
    let of_them = format!("(run, source) IN ({})", nodes.join(", "));
    if !nodes.is_empty() && keys::any(store, "rank_edges", &of_them).await? {
        ch.query(&format!("DELETE FROM rank_edges WHERE {of_them}"))
            .execute()
            .await
            .map_err(ch_error(
                "take the follows of a removed author out of the ranking",
            ))?;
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
