//! The `backup` section of `doctor` (docs/spec/cli.md#doctor): the kind of the target, the newest complete manifest,
//! and the `backup verify` cycle and failures from `backup_proof` (docs/spec/deploy.md#backup-verify).

use std::time::SystemTime;

use bigbrotr_core::unix_ms;

use super::{BackupState, Finding, Severity, VerifyState};
use crate::ops::backup::Backups;
use crate::ops::backup::list::Unreadable;
use crate::ops::backup::owner::Own;
use crate::ops::backup::piece::Pieces;
use crate::ops::backup::target::Target;
use crate::ops::backup::verify::{cycle_of, late};
use crate::pg::rows::job::Cycle;
use crate::{Error, Store, pg_error};

/// What `doctor` read of the backup: the section, and the first of these: the target cannot be read, it is of another
/// installation (a warning: every record is in that state after a restore, until a person chooses), the newest backup
/// lacks a file there, a proof failed, a proof is late, the manifest of a backup does not read (a warning: every command
/// goes on without it).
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
    let mut damaged = None;
    let filled = match target {
        Ok(target) => fill(store, &target, &mut state, &mut damaged).await,
        Err(e) => Err(e),
    };
    let finding = match filled {
        Ok((Some((key, detail, fix)), _)) => Some(Finding {
            key: key.to_owned(),
            severity: match key {
                NOT_OURS => Severity::Warning,
                _ => Severity::Problem,
            },
            detail,
            fix,
        }),
        Ok((None, cycle)) => cycle
            .and_then(|cycle| late(&cycle, unix_ms(SystemTime::now())))
            .map(|detail| Finding {
                key: "backup.proven".to_owned(),
                severity: Severity::Problem,
                detail,
                fix: vec![
                    "bigbrotr status backup: what the last verify waited for, or why it failed"
                        .to_owned(),
                    "then bigbrotr backup verify proves it".to_owned(),
                ],
            })
            .or(damaged),
        Err(e) => Some(Finding {
            key: "backup".to_owned(),
            severity: Severity::Problem,
            detail: format!("the backup target cannot be read: {e}"),
            fix: vec![
                "check BIGBROTR_BACKUP_URL in .env and secrets/backup_credentials".to_owned(),
            ],
        }),
    };
    Read { state, finding }
}

const NOT_OURS: &str = "backup.installation";

/// The key, the detail and the fix of a finding.
type Problem = (&'static str, String, Vec<String>);

/// The warning of the backups whose manifest does not read, of which `newest` is the newest one; `others`: how many read.
fn unreadable(newest: &Unreadable, all: usize, others: usize) -> Finding {
    let more = match all {
        1 => String::new(),
        n => format!(" ({} more backups are so)", n - 1),
    };
    let rest = match others {
        0 => "No other backup is complete there, so the target restores nothing",
        _ => "Every command goes on with the others",
    };
    let next = "bigbrotr backup run: makes a whole one now".to_owned();
    Finding {
        key: "backup.manifest".to_owned(),
        severity: Severity::Warning,
        detail: format!(
            "{}{more}. {rest}. While the target keeps this one, no older piece there is deleted",
            newest.what()
        ),
        fix: (others == 0)
            .then_some(next)
            .into_iter()
            .chain([newest.fix()])
            .collect(),
    }
}

/// Fills `state`, and `damaged` with the finding of a manifest that does not read; returns the first problem of the target
/// or of the newest backup, if any, and what the proofs say of it.
async fn fill(
    store: &Store,
    target: &Target,
    state: &mut BackupState,
    damaged: &mut Option<Finding>,
) -> Result<(Option<Problem>, Option<Cycle>), Error> {
    let pg = store.postgres();
    state.verify.last_failure_ms = pg
        .query_one(
            "SELECT (extract(epoch FROM max(proven_at)) * 1000)::bigint FROM backup_proof WHERE result = 'fail'",
            &[],
        )
        .await
        .map_err(pg_error("read backup_proof"))?
        .get(0);
    let owner = Own::read(pg).await?.at(target).await?;
    let not_ours = owner.refusal().map(|(what, fix)| {
        let detail = format!("{what}: this one makes no backup until you choose");
        (NOT_OURS, detail, vec![fix])
    });
    // Read through this process alone: no write of the named collection, which only a holder of the job lock writes.
    let Backups {
        all,
        unreadable: bad,
        ..
    } = Backups::read(target).await?;
    *damaged = bad
        .values()
        .last()
        .map(|e| unreadable(e, bad.len(), all.len()));
    let Some(m) = all.last().filter(|_| not_ours.is_none()) else {
        return Ok((not_ours, None));
    };
    state.last_ok_ms = m.started_ms();
    let now = cycle_of(pg, &all).await?;
    if let Some(now) = &now {
        state.verify.cycle_done = now.done;
        state.verify.cycle_total = now.total;
        state.verify.last_proven_ms = now.proven_ms();
        state.verify.unproven = now.unproven;
    }
    let again = || {
        vec![
            "bigbrotr backup run: the next backup starts a new base for that partition now"
                .to_owned(),
            "bigbrotr backup verify: proves it again".to_owned(),
        ]
    };
    let there = Pieces::read(target).await?;
    let gone: Vec<String> = m
        .tables
        .iter()
        .filter_map(|e| there.missing(m, e))
        .collect();
    if let Some(first) = gone.first() {
        let more = match gone.len() - 1 {
            0 => String::new(),
            n => format!(", and {n} more"),
        };
        let detail = format!("backup {} does not restore as a whole: {first}{more}", m.id);
        return Ok((Some(("backup.files", detail, again())), now));
    }
    // A failed proof of a piece or a file that the newest backup still names: a restore of it would fail there.
    let named: Vec<((String, String), String)> = m.pieces().collect();
    let failed: Vec<(String, bool)> = pg
        .query(
            "SELECT tbl, partition, piece, coalesce(detail, ''), record_bad FROM backup_proof WHERE result = 'fail' \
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
            (format!("{name} ({})", r.get::<_, String>(3)), r.get(4))
        })
        .collect();
    let failed = (!failed.is_empty()).then(|| {
        let names: Vec<&str> = failed.iter().map(|(name, _)| name.as_str()).collect();
        let detail = format!(
            "backup {} does not restore: the proof of {} failed: {}",
            m.id,
            failed.len(),
            names.join(", ")
        );
        let fix = match failed.iter().any(|(_, record_bad)| *record_bad) {
            true => vec![
                "delete nothing: a new backup copies the damaged part of the record again".to_owned(),
                "bigbrotr backup list: an older backup with that partition whole is its last good copy; restore it into \
                 a new data folder, on another disk"
                    .to_owned(),
            ],
            false => again(),
        };
        ("backup.verify", detail, fix)
    });
    Ok((failed, now))
}
