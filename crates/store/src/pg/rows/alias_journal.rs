//! `alias_journal`: the rows of the alias tests that ClickHouse does not hold yet (docs/spec/census.md#alias-journal). The
//! transaction of a verdict writes its rows here, so no verdict is there without its evidence; the census epoch of the
//! next round sends all of them as one insert and deletes them (`CensusLock::take_tests`). Only the session of the
//! census lock writes here, so the ids are in the order of the commits.

use tokio_postgres::{GenericClient, Row};

use super::{get, json};
use crate::alias::TestRow;
use crate::{Error, pg_error};

/// Adds `tests`, in their order; nothing with none.
pub(crate) async fn add(c: &impl GenericClient, tests: &[TestRow]) -> Result<(), Error> {
    if tests.is_empty() {
        return Ok(());
    }
    let rows: Vec<String> = tests
        .iter()
        .map(|t| serde_json::json!(t).to_string())
        .collect();
    c.execute(
        "INSERT INTO alias_journal (test) SELECT row.test::jsonb \
         FROM unnest($1::text[]) WITH ORDINALITY AS row (test, n) ORDER BY row.n",
        &[&rows],
    )
    .await
    .map_err(pg_error("write the rows of the alias tests"))?;
    Ok(())
}

/// The oldest `most` rows, with their ids. One that this program cannot read stays where it is, with a line of the log.
pub(crate) async fn oldest(
    c: &impl GenericClient,
    most: i64,
) -> Result<Vec<(i64, TestRow)>, Error> {
    let at = "read the rows of the alias tests";
    c.query(
        "SELECT id, test FROM alias_journal ORDER BY id LIMIT $1",
        &[&most],
    )
    .await
    .map_err(pg_error(at))?
    .iter()
    .filter_map(|r| read(r, at).transpose())
    .collect()
}

fn read(r: &Row, at: &str) -> Result<Option<(i64, TestRow)>, Error> {
    let id = get(r, 0, at)?;
    let test = json(r, 1, at)?.unwrap_or_default();
    Ok(match serde_json::from_value(test) {
        Ok(test) => Some((id, test)),
        Err(e) => {
            tracing::warn!(id, error = %e, "a row of alias_journal is no alias test: it is not sent");
            None
        }
    })
}

/// Deletes the rows `ids`: a delete sent again finds none of them.
pub(crate) async fn delete(c: &impl GenericClient, ids: &[i64]) -> Result<(), Error> {
    c.execute("DELETE FROM alias_journal WHERE id = ANY($1)", &[&ids])
        .await
        .map_err(pg_error("delete the rows of the alias tests"))?;
    Ok(())
}
