//! `alias_journal`: the rows of the alias tests that ClickHouse does not hold yet (docs/spec/census.md#alias-journal). The
//! transaction of a verdict writes its rows here, so no verdict is there without its evidence; the census epoch of the
//! next round sends all of them as one insert and deletes them (`CensusLock::take_tests`). Only the session of the
//! census lock writes here, so the ids are in the order of the commits.

use tokio_postgres::GenericClient;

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

/// The oldest `most` tests, with the ids of their rows. A row that is no test for this program, as another version could
/// leave it, stays and takes no place of another.
pub(crate) async fn oldest(
    c: &impl GenericClient,
    most: usize,
) -> Result<Vec<(i64, TestRow)>, Error> {
    let at = "read the rows of the alias tests";
    let (mut tests, mut after, mut strange) = (Vec::new(), i64::MIN, 0_u64);
    loop {
        let limit = most.saturating_sub(tests.len());
        let rows = c
            .query(
                "SELECT id, test FROM alias_journal WHERE id > $1 ORDER BY id LIMIT $2",
                &[&after, &i64::try_from(limit).unwrap_or(i64::MAX)],
            )
            .await
            .map_err(pg_error(at))?;
        for r in &rows {
            after = get(r, 0, at)?;
            match serde_json::from_value(json(r, 1, at)?.unwrap_or_default()) {
                Ok(test) => tests.push((after, test)),
                Err(_) => strange += 1,
            }
        }
        if rows.len() < limit || tests.len() == most {
            break;
        }
    }
    if strange > 0 {
        tracing::warn!(
            rows = strange,
            "rows of alias_journal are no alias tests: they stay there"
        );
    }
    Ok(tests)
}

/// Deletes the rows `ids`: a delete sent again finds none of them.
pub(crate) async fn delete(c: &impl GenericClient, ids: &[i64]) -> Result<(), Error> {
    c.execute("DELETE FROM alias_journal WHERE id = ANY($1)", &[&ids])
        .await
        .map_err(pg_error("delete the rows of the alias tests"))?;
    Ok(())
}
