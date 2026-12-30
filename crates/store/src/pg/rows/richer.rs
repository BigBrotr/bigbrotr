//! `richer_rows`: how many richer rows of stored events each kind got, from an import, a refetch or a live copy
//! (docs/spec/statistics.md#richer-rows). Each writer of bodies adds its own; the jobs decide what is counted again.

use std::collections::BTreeMap;

use tokio_postgres::GenericClient;

use super::get;
use crate::pg::lock::held_sql;
use crate::{Error, pg_error};

/// Adds the richer rows of each kind of `rows`, in the transaction of the caller, whose rows are on the disk of ClickHouse
/// by then. In the order of the kinds: a block of an import and an epoch of collect can add to the same ones at once.
pub(crate) async fn add(c: &impl GenericClient, rows: &BTreeMap<u16, u64>) -> Result<(), Error> {
    if rows.is_empty() {
        return Ok(());
    }
    let kinds: Vec<i32> = rows.keys().map(|kind| i32::from(*kind)).collect();
    let added = rows.values().map(|n| i64::try_from(*n).unwrap_or(i64::MAX));
    c.execute(
        "INSERT INTO richer_rows AS r (kind, rows) SELECT * FROM unnest($1::integer[], $2::bigint[]) AS n (kind, rows) \
         ORDER BY kind ON CONFLICT (kind) DO UPDATE SET rows = r.rows + EXCLUDED.rows",
        &[&kinds, &added.collect::<Vec<_>>()],
    )
    .await
    .map_err(pg_error("add the richer rows"))?;
    Ok(())
}

/// The richer rows of each kind so far, and the jobs that bring them.
#[derive(Debug, Default)]
pub struct Richer {
    pub rows: BTreeMap<u16, i64>,
    pub jobs: Vec<Brings>,
}

/// The refetches of a kind, or the runs of an import.
#[derive(Clone, Copy, Debug)]
pub struct Brings {
    /// `None`: an import, which can bring every kind.
    pub kind: Option<u16>,
    /// One waits or runs.
    pub goes_on: bool,
    /// The job row of the newest one that ended, also by a failure or a cancel; 0: none did.
    pub ended: i64,
}

pub async fn read(c: &impl GenericClient) -> Result<Richer, Error> {
    let at = "read the richer rows";
    let rows = c
        .query("SELECT kind, rows FROM richer_rows", &[])
        .await
        .map_err(pg_error(at))?;
    // A refetch goes on after a restart of collect; an import whose process is gone waits for a person.
    let sql = format!(
        "SELECT name, bool_or(state IN ('queued', 'running') AND (starts_with(name, 'refetch:') OR {})), \
                coalesce(max(id) FILTER (WHERE ended IS NOT NULL), 0) \
         FROM job AS j WHERE starts_with(name, 'refetch:') OR starts_with(name, 'import:') GROUP BY name",
        held_sql("hashtext(j.name)::bigint")
    );
    let jobs = c.query(&sql, &[]).await.map_err(pg_error(at))?;
    let mut richer = Richer::default();
    for row in &rows {
        let kind: i32 = get(row, 0, at)?;
        (richer.rows).extend(u16::try_from(kind).ok().zip(get(row, 1, at)?));
    }
    for row in &jobs {
        let name: String = get(row, 0, at)?;
        richer.jobs.push(Brings {
            kind: name
                .strip_prefix("refetch:")
                .and_then(|kind| kind.parse().ok()),
            goes_on: get(row, 1, at)?,
            ended: get(row, 2, at)?,
        });
    }
    Ok(richer)
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used)]

    use std::collections::BTreeMap;

    use tokio_postgres::NoTls;

    use super::{add, read};
    use crate::testkit::TempDb;

    // Property (race): two transactions that add to one kind at once both count, in no deadlock though each has a kind that
    // the other one has, and one that rolls back adds nothing. Source of truth: the rows added here.
    #[tokio::test]
    async fn two_writers_both_count() {
        let db = TempDb::postgres_only().await;
        let connect = async || {
            let url = db.postgres_url();
            let (client, connection) = tokio_postgres::connect(&url, NoTls).await.unwrap();
            tokio::spawn(connection);
            client
        };
        let (mut one, mut two) = (connect().await, connect().await);
        let rows = |kinds: &[(u16, u64)]| kinds.iter().copied().collect::<BTreeMap<_, _>>();
        let dropped = one.transaction().await.unwrap();
        add(&dropped, &rows(&[(5, 7)])).await.unwrap();
        dropped.rollback().await.unwrap();

        let first = one.transaction().await.unwrap();
        add(&first, &rows(&[(5, 1), (62, 1)])).await.unwrap();
        let second = async {
            let tx = two.transaction().await.unwrap();
            add(&tx, &rows(&[(62, 2), (5, 1), (7, 3)])).await.unwrap();
            tx.commit().await.unwrap();
        };
        let waits = "SELECT count(*) FROM pg_locks AS l JOIN pg_stat_activity AS a USING (pid) \
                     WHERE NOT l.granted AND a.datname = current_database()";
        let commit = async {
            while (db.postgres().query_one(waits, &[]).await.unwrap()).get::<_, i64>(0) == 0 {
                tokio::task::yield_now().await;
            }
            first.commit().await.unwrap();
        };
        tokio::join!(second, commit);
        let richer = read(db.postgres()).await.unwrap();
        assert_eq!(richer.rows, BTreeMap::from([(5, 2), (7, 3), (62, 3)]));
    }
}
