//! The `backup` section of `doctor` (docs/spec/cli.md#doctor): the kind of the target, the newest complete manifest,
//! and the `backup verify` cycle and failures from `backup_proof` (docs/spec/deploy.md#backup-verify).

use std::time::SystemTime;

use bigbrotr_core::unix_ms;

use super::{BackupState, Finding, Severity, VerifyState};
use crate::ops::backup::manifests;
use crate::ops::backup::target::Target;
use crate::ops::backup::verify::{cycle_of, late};
use crate::{Error, Store, pg_error};

/// What `doctor` read of the backup: the section, and a problem when a proof failed or the target cannot be read, or
/// else a warning when a proof is late.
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
        last_ok_ms: None,
        verify: VerifyState {
            cycle_done: 0,
            cycle_total: 0,
            last_failure_ms: None,
            last_proven_ms: None,
            unproven: 0,
        },
    };
    let filled = match target {
        Ok(target) => fill(store, &target, &mut state).await,
        Err(e) => Err(e),
    };
    let finding = match filled {
        Ok((Some(detail), _)) => Some(Finding {
            key: "backup.verify".to_owned(),
            severity: Severity::Problem,
            detail,
            fix: vec![
                "bigbrotr backup run: the next backup starts a new base for that partition now".to_owned(),
                "then bigbrotr backup verify proves it again".to_owned(),
            ],
        }),
        Ok((None, oldest_ms)) => oldest_ms
            .and_then(|at| late(unix_ms(SystemTime::now()).saturating_sub(at)))
            .map(|detail| Finding {
                key: "backup.proven".to_owned(),
                severity: Severity::Warning,
                detail,
                fix: vec![
                    "bigbrotr status backup says what the last verify waited for, or why it failed"
                        .to_owned(),
                    "then bigbrotr backup verify proves it".to_owned(),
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

/// Fills `state`; returns the detail of the failed proofs of the newest backup, if any, and `Cycle::oldest_ms`.
async fn fill(
    store: &Store,
    target: &Target,
    state: &mut BackupState,
) -> Result<(Option<String>, Option<i64>), Error> {
    let pg = store.postgres();
    state.verify.last_failure_ms = pg
        .query_one(
            "SELECT (extract(epoch FROM max(proven_at)) * 1000)::bigint FROM backup_proof WHERE result = 'fail'",
            &[],
        )
        .await
        .map_err(pg_error("read backup_proof"))?
        .get(0);
    // Read through this process alone: no write of the named collection, which only a holder of the job lock writes.
    let (all, _) = manifests(target).await?;
    let Some(m) = all.last() else {
        return Ok((None, None));
    };
    state.last_ok_ms = m.started_ms();
    let now = cycle_of(pg, &all).await?;
    if let Some(now) = &now {
        state.verify.cycle_done = now.done;
        state.verify.cycle_total = now.total;
        state.verify.last_proven_ms = now.proven_ms();
        state.verify.unproven = now.unproven;
    }
    // A failed proof of a piece or a file that the newest backup still names: a restore of it would fail there.
    let named: Vec<((String, String), String)> = m.pieces().collect();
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
            named.contains(&((r.get(0), r.get(1)), r.get(2)))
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
    let failed = (!failed.is_empty()).then(|| {
        format!(
            "backup {} does not restore: the proof of {} failed: {}",
            m.id,
            failed.len(),
            failed.join(", ")
        )
    });
    Ok((failed, now.map(|now| now.oldest_ms)))
}
