//! `collect_stop`: the one row with the clean-stop mark of collect that the day closure reads
//! (docs/spec/statistics.md#clean-stop, docs/spec/data.md#postgresql). The first take of the collect lock by each writer
//! clears it; the chain of collect sets it when it ends normally, and `migrate` on a database where collect never ran.

use tokio_postgres::GenericClient;

use super::get;
use crate::pg::lock::Key;
use crate::{Error, pg_error};

/// Writes `clean`. A table with no row is an error: no writer may take the lock, or end, with a mark it did not write.
pub async fn write(c: &impl GenericClient, clean: bool) -> Result<(), Error> {
    let at = if clean {
        "set the clean-stop mark"
    } else {
        "clear the clean-stop mark"
    };
    c.query_one(
        "UPDATE collect_stop SET clean = $1 WHERE id = 1 RETURNING clean",
        &[&clean],
    )
    .await
    .map(drop)
    .map_err(pg_error(at))
}

/// Sets the mark when nothing of collect is in the database: no session holds the collect lock, and there is no `batch`
/// row of collect and no journal row. It writes a new fence token with it, so a writer that lost its lock session
/// before its first epoch ends at its next take and writes nothing under the mark. One transaction, which holds the
/// lock to its end: no take comes between the read and the mark. The lock comes in a statement of its own, so the
/// reads after it see what the last holder committed. A database with no table yet, or a mark that is set, stays as it is.
pub async fn set_if_never_ran(c: &impl GenericClient) -> Result<(), Error> {
    c.batch_execute(&format!(
        "DO $$ BEGIN \
           IF to_regclass('collect_stop') IS NULL OR NOT pg_try_advisory_xact_lock({}) THEN RETURN; END IF; \
           UPDATE collect_stop SET clean = true WHERE NOT clean \
             AND NOT EXISTS (SELECT FROM batch WHERE writer IN ('live', 'bulk')) AND NOT EXISTS (SELECT FROM epoch_journal) \
             AND NOT EXISTS (SELECT FROM live_journal); \
           IF FOUND THEN UPDATE collect_fence SET token = gen_random_uuid(); END IF; \
         END $$",
        Key::COLLECT.sql()
    ))
    .await
    .map_err(pg_error("set the clean-stop mark where collect never ran"))
}

/// The mark now; a table with no row is an error, as for `write`.
pub async fn read(c: &impl GenericClient) -> Result<bool, Error> {
    let at = "read the clean-stop mark";
    let row = c
        .query_one("SELECT clean FROM collect_stop WHERE id = 1", &[])
        .await
        .map_err(pg_error(at))?;
    get(&row, 0, at)
}
