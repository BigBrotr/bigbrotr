//! The `backup` section of `doctor` (docs/spec/cli.md#doctor): the kind of the target, the newest complete manifest,
//! and the `backup verify` cycle and failures from `backup_proof` (docs/spec/deploy.md#backup-verify).

use super::{BackupState, Finding, Severity, VerifyState};
use crate::ops::backup::manifests;
use crate::ops::backup::target::Target;
use crate::ops::backup::verify::cycle_of;
use crate::{Error, Store, pg_error};

/// What `doctor` read of the backup: the section, and a problem when a proof failed or the target cannot be read.
pub(super) struct Read {
    pub(super) state: BackupState,
    pub(super) finding: Option<Finding>,
}

/// A target that cannot be parsed, or whose credentials cannot be read, is a problem of the section, never an error of
/// `doctor`: the rest of the document still comes.
pub(super) async fn read(store: &Store, target: Result<Target, Error>) -> Read {
    let kind = match &target {
        Ok(Target::File { .. }) => "file",
        Ok(Target::S3(_)) => "s3",
        Err(_) => "unknown",
    };
    let mut state = BackupState {
        target: kind.to_owned(),
        last_ok_at: None,
        verify: VerifyState {
            cycle_done: 0,
            cycle_total: 0,
            last_failure_at: None,
        },
    };
    let filled = match target {
        Ok(target) => fill(store, &target, &mut state).await,
        Err(e) => Err(e),
    };
    let finding = match filled {
        Ok(failed) => failed.map(|detail| Finding {
            key: "backup.verify".to_owned(),
            severity: Severity::Problem,
            detail,
            fix: vec![
                "bigbrotr backup run: the next backup starts a new base for that partition now".to_owned(),
                "then bigbrotr backup verify proves it again".to_owned(),
            ],
        }),
        Err(e) => Some(Finding {
            key: "backup".to_owned(),
            severity: Severity::Problem,
            detail: format!("the backup target cannot be read: {e}"),
            fix: vec![
                "check BIGBROTR_BACKUP_URL in .env and secrets/backup_credentials (docs/spec/deploy.md#backup)"
                    .to_owned(),
            ],
        }),
    };
    Read { state, finding }
}

/// Fills `state`; returns the detail of the failed proofs of the newest backup, if any.
async fn fill(
    store: &Store,
    target: &Target,
    state: &mut BackupState,
) -> Result<Option<String>, Error> {
    let pg = store.postgres();
    state.verify.last_failure_at = pg
        .query_one(
            "SELECT to_char(max(proven_at) AT TIME ZONE 'UTC', 'YYYY-MM-DD\"T\"HH24:MI:SS\"Z\"') FROM backup_proof \
             WHERE result = 'fail'",
            &[],
        )
        .await
        .map_err(pg_error("read backup_proof"))?
        .get(0);
    // Read through this process alone: no write of the named collection, which only a holder of the job lock writes.
    let (all, _) = manifests(target).await?;
    let Some(m) = all.last() else {
        return Ok(None);
    };
    // `2027-05-16T0911Z`: the start minute. An id of another form is shown as it is.
    state.last_ok_at = Some(match (m.id.get(..13), m.id.get(13..15)) {
        (Some(hour), Some(minute)) if m.id.len() == 16 => format!("{hour}:{minute}:00Z"),
        _ => m.id.clone(),
    });
    let (_, done) = cycle_of(pg, m).await?;
    state.verify.cycle_done = done;
    state.verify.cycle_total = u64::try_from(m.tables.len()).unwrap_or(u64::MAX);
    // A failed proof of a piece or a file that the newest backup still names: a restore of it would fail there.
    let named: Vec<(String, String, String)> = m
        .tables
        .iter()
        .map(|e| (e.table.clone(), e.partition.clone(), e.piece.clone()))
        .chain(m.postgres.iter().map(|f| {
            (
                format!("pg:{}", f.table),
                String::new(),
                format!("backups/{}/{}", m.id, f.file),
            )
        }))
        .collect();
    let failed: Vec<String> = pg
        .query(
            "SELECT tbl, partition, piece, coalesce(detail, '') FROM backup_proof WHERE result = 'fail' \
             ORDER BY tbl, partition",
            &[],
        )
        .await
        .map_err(pg_error("read backup_proof"))?
        .iter()
        .filter(|r| {
            let key = (r.get::<_, String>(0), r.get::<_, String>(1), r.get::<_, String>(2));
            named.contains(&key)
        })
        .map(|r| {
            let partition: String = r.get(1);
            let name = if partition.is_empty() {
                r.get::<_, String>(0)
            } else {
                format!("{}/{partition}", r.get::<_, String>(0))
            };
            format!("{name} ({})", r.get::<_, String>(3))
        })
        .collect();
    Ok((!failed.is_empty()).then(|| {
        format!(
            "backup {} does not restore: the proof of {} failed: {}",
            m.id,
            failed.len(),
            failed.join(", ")
        )
    }))
}
