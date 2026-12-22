//! `job`: the runs and the positions of the jobs, by name (docs/spec/data.md#postgresql). A name has at most one
//! `queued` row (the index `job_queued`), so two writers at once queue one row and neither fails.
//!
//! The facts of the backup rules are here too, as doors of `Coordination`: maintain reads them at each tick
//! (docs/spec/flow.md#alerts), and `crates/bigbrotr` holds no PostgreSQL client (docs/spec/code.md#dependency-rules,
//! rule 7).

use std::time::SystemTime;

use tokio_postgres::GenericClient;

use super::get;
use crate::coordination::Coordination;
use crate::pg::Again;
use crate::{Error, pg_error};

/// The job of the commands that hold the job lock `backup` (docs/spec/deploy.md#backup, "One writer at the target").
pub const BACKUP: &str = "backup";
/// `args.by` of the row of a backup run. `backup verify` writes a row `backup` too, and its end is no backup.
pub const BACKUP_RUN: &str = "backup run";

/// What `BackupLate` and `BackupVerifyFailed` read (docs/spec/flow.md#alerts), from one committed state.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct BackupFacts {
    /// The end of the newest backup run that is `done`; `None` before the first.
    pub done_at: Option<SystemTime>,
    /// When maintain first saw a backup target with no backup yet (`Coordination::backup_target_seen`).
    pub target_at: Option<SystemTime>,
    /// The backed-up partitions whose chain a failed verify marked bad, until the next backup writes a new base.
    pub bad_chains: u64,
}

/// Writes the `queued` row of `Coordination::backup_target_seen`.
pub async fn backup_target_seen(c: &impl GenericClient, at: SystemTime) -> Result<bool, Error> {
    let written = c
        .execute(
            "INSERT INTO job (name, state, started) SELECT $1, 'queued', $3 \
             WHERE NOT EXISTS (SELECT 1 FROM job WHERE name = $1 \
               AND (state = 'queued' OR (state = 'done' AND args ->> 'by' = $2))) \
             ON CONFLICT (name) WHERE state = 'queued' DO NOTHING",
            &[&BACKUP, &BACKUP_RUN, &at],
        )
        .await
        .map_err(pg_error("write the first sight of a backup target"))?;
    Ok(written == 1)
}

/// The facts of `Coordination::backup_facts`, in one statement.
pub async fn backup_facts(c: &impl GenericClient) -> Result<BackupFacts, Error> {
    let at = "read the backup facts";
    let row = c
        .query_one(
            "SELECT max(ended) FILTER (WHERE state = 'done' AND args ->> 'by' = $2), \
                    max(started) FILTER (WHERE state = 'queued'), \
                    (SELECT count(*) FROM backup_proof WHERE chain_bad) \
             FROM job WHERE name = $1",
            &[&BACKUP, &BACKUP_RUN],
        )
        .await
        .map_err(pg_error(at))?;
    Ok(BackupFacts {
        done_at: get(&row, 0, at)?,
        target_at: get(&row, 1, at)?,
        // A count is never below 0.
        bad_chains: u64::try_from(get::<i64>(&row, 2, at)?).unwrap_or(0),
    })
}

impl Coordination {
    /// The facts of the backup rules. Without a backup target the rules do not exist and maintain does not ask.
    pub async fn backup_facts(&self) -> Result<BackupFacts, Error> {
        self.run(Again::Always, |c| async move {
            let facts = backup_facts(&c).await;
            (c, facts)
        })
        .await
    }

    /// maintain sees a backup target at `at`: writes the job row `backup` in state `queued` with `started` = `at`,
    /// unless one is there or a backup run is `done` (docs/spec/data.md#postgresql, "Backup runs"), so `BackupLate`
    /// counts from the first sight, also after a restart. maintain calls it at each tick with a target: `true` for the
    /// call that wrote the row. A call whose answer was lost runs again and then answers `false`.
    pub async fn backup_target_seen(&self, at: SystemTime) -> Result<bool, Error> {
        self.run(Again::Always, |c| async move {
            let written = backup_target_seen(&c, at).await;
            (c, written)
        })
        .await
    }
}
