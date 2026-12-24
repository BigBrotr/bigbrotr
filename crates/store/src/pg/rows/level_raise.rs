//! The columns `tbl` and `state` of `level_raise`: a derived table to rebuild after a level raise of a kind. The jobs
//! write the rows and decide the rebuild, and each writer of bodies adds its richer rows to `late`;
//! docs/spec/statistics.md#level-raise says which raise marks which table.

use std::collections::BTreeMap;

use tokio_postgres::GenericClient;

use super::text_enum;
use crate::{Error, pg_error};

text_enum! {
    Table {
        AuthorCounts = "author_counts",
        CitedDay = "cited_day",
        Deletion = "deletion",
        FacetDay = "facet_day",
        FacetMonth = "facet_month",
        ListSpan = "list_span",
        WriteRelaySpan = "write_relay_span",
        ZapInvoice = "zap_invoice",
        ZapMonth = "zap_month",
        ZapSignerMonth = "zap_signer_month",
    }
}

text_enum! {
    State {
        Waiting = "waiting",
        Rebuilding = "rebuilding",
        Done = "done",
    }
}

/// Adds the richer rows of each kind of `rows` to `late` of the marks of that kind whose rebuild is `done`, in the
/// caller's transaction. A mark that waits takes none: of a kind that was raised before, a `late` above 0 would start
/// the rebuild at once, and not a day after the raise. The marks are locked in key order: a block of an import and an
/// epoch of collect can add to the same ones at once. The tables of lists read the versions of an author again only with
/// a new one, so they need a mark also where no raise made one, as after an import that left the kind at `meta`: it gets
/// one here, older than every raise, and its rebuild is due as that of any late row.
pub(crate) async fn add_late(
    c: &impl GenericClient,
    rows: &BTreeMap<u16, u64>,
) -> Result<(), Error> {
    if rows.is_empty() {
        return Ok(());
    }
    let kinds: Vec<i32> = rows.keys().map(|k| i32::from(*k)).collect();
    let late: Vec<i64> = rows
        .values()
        .map(|n| i64::try_from(*n).unwrap_or(i64::MAX))
        .collect();
    c.execute(
        "INSERT INTO level_raise (tbl, kind, raised, state, rebuilt_at) \
         SELECT tbl, kind, to_timestamp(0), 'done', now() \
         FROM (VALUES ('list_span', 3), ('list_span', 10000), ('write_relay_span', 10002)) AS lists (tbl, kind) \
         WHERE kind = ANY($1) ORDER BY tbl, kind ON CONFLICT (tbl, kind) DO NOTHING",
        &[&kinds],
    )
    .await
    .map_err(pg_error("mark the lists for their late rows"))?;
    c.execute(
        "WITH held AS (SELECT tbl, kind FROM level_raise WHERE kind = ANY($1) AND state = 'done' \
                       ORDER BY tbl, kind FOR UPDATE) \
         UPDATE level_raise AS l SET late = l.late + r.late \
         FROM held, unnest($1::integer[], $2::bigint[]) AS r (kind, late) \
         WHERE l.tbl = held.tbl AND l.kind = held.kind AND r.kind = l.kind",
        &[&kinds, &late],
    )
    .await
    .map_err(pg_error("add the late rows of a level raise"))?;
    Ok(())
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used)]

    use std::collections::BTreeMap;

    use tokio_postgres::NoTls;

    use super::add_late;
    use crate::testkit::TempDb;

    // Property: two transactions that each add 1 to one kind at once give 2: the second waits for the first and adds to
    // what it left, for each table of the kind; one that rolls back adds nothing. A mark that waits or is rebuilt now,
    // and a kind with no mark, take none, but for the kinds of the lists, which get a mark; no kind at all is no
    // statement. Source of truth: docs/spec/statistics.md#level-raise, rule 4, and the rows written here.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn add_late_rows() {
        let db = TempDb::postgres_only().await;
        db.postgres()
            .batch_execute(
                "INSERT INTO level_raise (tbl, kind, raised, state, late) VALUES \
                 ('deletion', 5, now(), 'done', 0), ('facet_month', 5, now(), 'done', 0), \
                 ('deletion', 62, now(), 'done', 40), ('facet_month', 62, now(), 'waiting', 0), \
                 ('facet_day', 5, now(), 'rebuilding', 0), ('facet_day', 1, now(), 'done', 0)",
            )
            .await
            .unwrap();
        let marks = async || -> Vec<String> {
            let sql = "SELECT concat_ws(' ', tbl, kind, late) FROM level_raise ORDER BY tbl, kind";
            let rows = db.postgres().query(sql, &[]).await.unwrap();
            rows.iter().map(|r| r.get(0)).collect()
        };
        let connect = async || {
            let url = db.postgres_url();
            let (client, connection) = tokio_postgres::connect(&url, NoTls).await.unwrap();
            tokio::spawn(connection);
            client
        };
        let (mut one, mut two) = (connect().await, connect().await);
        let rows = |kinds: &[(u16, u64)]| kinds.iter().copied().collect::<BTreeMap<_, _>>();

        let dropped = one.transaction().await.unwrap();
        add_late(&dropped, &rows(&[(5, 7)])).await.unwrap();
        dropped.rollback().await.unwrap();

        let first = one.transaction().await.unwrap();
        add_late(&first, &rows(&[(5, 1), (7, 1)])).await.unwrap();
        let second = tokio::spawn(async move {
            let tx = two.transaction().await.unwrap();
            add_late(&tx, &rows(&[(5, 1), (62, 2)])).await.unwrap();
            tx.commit().await.unwrap();
        });
        // the second transaction stands behind the marks that the first one holds
        let waits = "SELECT count(*) FROM pg_locks AS l JOIN pg_stat_activity AS a USING (pid) \
                     WHERE NOT l.granted AND a.datname = current_database()";
        loop {
            let n: i64 = db.postgres().query_one(waits, &[]).await.unwrap().get(0);
            if n > 0 {
                break;
            }
            tokio::task::yield_now().await;
        }
        assert!(!second.is_finished());
        first.commit().await.unwrap();
        second.await.unwrap();
        let want = [
            "deletion 5 2",
            "deletion 62 42",
            "facet_day 1 0",
            "facet_day 5 0",
            "facet_month 5 2",
            "facet_month 62 0",
        ];
        assert_eq!(marks().await, want);
        add_late(db.postgres(), &rows(&[])).await.unwrap();
        assert_eq!(marks().await, want);

        for _ in 0..2 {
            let lists = rows(&[(3, 1), (10_000, 2), (10_002, 3)]);
            add_late(db.postgres(), &lists).await.unwrap();
        }
        let lists = [
            "list_span 3 2",
            "list_span 10000 4",
            "write_relay_span 10002 6",
        ];
        assert_eq!(marks().await, [&want[..], &lists].concat());
    }
}
