//! The document of `bigbrotr status backup` (docs/spec/cli.md#status, "Parts"): the target, the last backup and its
//! error, the verify cycle and its failures, and the commands to go on, from the rows of PostgreSQL alone.

use bigbrotr_core::doc::{SetupId, Verdict, every_key_required};
use bigbrotr_core::service::Service;
use bigbrotr_query::status::View;
use bigbrotr_store::ops::backup::verify;
use bigbrotr_store::pg::rows::job::{self, BACKUP_RUN, BackupRun, State, TargetRoom};
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

use crate::alerts::BACKUP_LATE_MS;
use crate::date::unix_ms;

/// The word of the target of an installation that has none, as in its setup gap.
pub(crate) const NO_TARGET: &str = "none";

/// `bigbrotr.status.backup/1`: the backups of this installation as their runs left them.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[schemars(transform = every_key_required)]
pub(crate) struct BackupDoc {
    pub(crate) format: BackupFormat,
    pub(crate) ok: bool,
    pub(crate) as_of_ms: i64,
    /// `verdict` of `bigbrotr.status/1`: a part does not see the faults of the others.
    pub(crate) verdict: Verdict,
    /// `s3`, `file`, `unknown` (`BIGBROTR_BACKUP_URL` names no target) or `none`; null before maintain has run, the role
    /// that reads the target.
    pub(crate) target: Option<String>,
    /// The end of the last backup that is complete, and its id.
    pub(crate) last_ok_ms: Option<i64>,
    /// The id of that backup.
    pub(crate) last_ok: Option<String>,
    /// The start of the last proven backup: every partition and PostgreSQL file of the newest one was proven on it or on
    /// a later one. Null while a partition has no passed proof.
    pub(crate) last_proven_ms: Option<i64>,
    /// Since when a partition or a PostgreSQL file has no passed proof, once that is so long that the alert `BackupLate`
    /// says it; null while no proof is late.
    pub(crate) late_proof_ms: Option<i64>,
    /// The run that holds the target now; its row stays after its process died, until the next run starts.
    pub(crate) running: Option<Running>,
    /// The last `backup run` that ended, of maintain or of a person; null before the first.
    pub(crate) run: Option<RunRow>,
    /// The last `backup verify` that ended.
    pub(crate) verify_run: Option<RunRow>,
    /// The last of the two commands, when a check refused it before its first write and no run of it ended since: it is
    /// no failed backup.
    pub(crate) refused: Option<RefusedRun>,
    /// What the target holds, and has room for, after the last run that read it; null before one.
    pub(crate) room: Option<TargetRoom>,
    /// The verify cycle on the newest backup; null before a backup is complete.
    pub(crate) cycle: Option<Cycle>,
    /// The time of the newest failed proof, until the next backup starts that partition or file again; null with none.
    pub(crate) last_failure_ms: Option<i64>,
    /// How many partitions and files have a failed proof, and the newest of them.
    pub(crate) failures: u64,
    /// The newest failed proofs.
    pub(crate) failed: Vec<FailedProof>,
    /// The commands to go on; empty when there is nothing to do.
    pub(crate) fix: Vec<String>,
}
format_word!(BackupFormat, "bigbrotr.status.backup/1");

/// Whether the last good backup, which ended at `last_ok_ms`, is older than the alert `BackupLate` allows.
pub(crate) fn late(last_ok_ms: i64, now_ms: i64) -> bool {
    now_ms.saturating_sub(last_ok_ms) > BACKUP_LATE_MS
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[schemars(transform = every_key_required)]
pub(crate) struct Running {
    /// `backup run` or `backup verify`.
    pub(crate) command: String,
    /// The id of the backup that it works on; null before it has one.
    pub(crate) backup: Option<String>,
    pub(crate) started_ms: i64,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[schemars(transform = every_key_required)]
pub(crate) struct RunRow {
    pub(crate) state: RunState,
    /// The backup that it worked on.
    pub(crate) backup: Option<String>,
    pub(crate) started_ms: i64,
    /// The time of the end, in Unix milliseconds; null when the process died.
    pub(crate) ended_ms: Option<i64>,
    /// Why it failed; null when it did not, and when its process died.
    pub(crate) error: Option<String>,
    /// What a verify waits for with a partition of its turn left: the room for it, or the governor. Null with none left.
    pub(crate) waits: Option<String>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub(crate) struct RefusedRun {
    /// `backup run` or `backup verify`.
    pub(crate) command: String,
    pub(crate) at_ms: i64,
    /// Why it was refused.
    pub(crate) error: String,
}

/// How a run that ended came out. A closed list.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub(crate) enum RunState {
    Done,
    Failed,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub(crate) struct Cycle {
    /// The number of the cycle.
    pub(crate) cycle: u32,
    /// The partitions that this cycle proved.
    pub(crate) done: u64,
    /// The partitions of the backup.
    pub(crate) total: u64,
    /// The partitions with no passed proof at all.
    pub(crate) unproven: u64,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[schemars(transform = every_key_required)]
pub(crate) struct FailedProof {
    /// A ClickHouse table, or `pg:<table>`.
    pub(crate) table: String,
    /// `""` for a table without partitions.
    pub(crate) partition: String,
    /// The id of the backup.
    pub(crate) backup: String,
    /// When the proof failed, in Unix milliseconds.
    pub(crate) at_ms: i64,
    /// The step that failed.
    pub(crate) detail: Option<String>,
}

impl From<&BackupRun> for RunRow {
    fn from(r: &BackupRun) -> RunRow {
        RunRow {
            state: match r.state {
                State::Failed => RunState::Failed,
                _ => RunState::Done,
            },
            backup: r.id.clone(),
            started_ms: unix_ms(r.started),
            ended_ms: r.ended.map(unix_ms),
            error: r.error.clone(),
            waits: r.waits.clone(),
        }
    }
}

impl BackupDoc {
    pub(super) fn of(v: &View) -> BackupDoc {
        let b = &v.backup;
        let ended = |own: bool| {
            let mut runs = b.runs.iter().filter(|r| r.ended.is_some());
            runs.find(|r| (r.by == BACKUP_RUN) == own)
        };
        let (run, verify) = (ended(true), ended(false));
        let running = b.runs.iter().find(|r| r.ended.is_none());
        let target = v
            .doc
            .backup
            .as_ref()
            .map(|b| b.target.clone().unwrap_or_else(|| NO_TARGET.to_owned()));
        let failed = |run: Option<&BackupRun>| run.is_some_and(|r| r.state == State::Failed);
        let cycle = b.cycle.as_ref();
        let late_proof = cycle.filter(|c| verify::late(c, v.doc.as_of_ms).is_some());
        let command = |c: &str| c.to_owned();
        let fix = || match target.as_deref() {
            None => vec![Service::Maintain.start()],
            Some(NO_TARGET) => v
                .doc
                .setup
                .iter()
                .flatten()
                .find(|g| g.id == SetupId::Backup)
                .map(|g| g.fix.clone())
                .unwrap_or_default(),
            // Both commands take the one job lock, so another one only waits for the one that runs.
            Some(_) if running.is_some() => Vec::new(),
            Some(_) => {
                let late = b
                    .last_ok
                    .as_ref()
                    .is_none_or(|(at, _)| late(unix_ms(*at), v.doc.as_of_ms));
                let again = failed(run) || late || b.failures > 0;
                let prove = failed(verify) || b.failures > 0 || late_proof.is_some();
                let waits = verify.is_some_and(|r| r.waits.is_some());
                // A refused run stops at the same check again: its own ways on come first.
                if let Some(refused) = b.refused.as_ref().filter(|r| !r.fix.is_empty()) {
                    return refused.fix.clone();
                }
                [
                    again.then(|| command("bigbrotr backup run")),
                    waits.then(|| command("bigbrotr status disk")),
                    prove.then(|| command("bigbrotr backup verify")),
                ]
                .into_iter()
                .flatten()
                .collect()
            }
        };
        let fix = fix();
        BackupDoc {
            format: BackupFormat::V1,
            ok: true,
            as_of_ms: v.doc.as_of_ms,
            verdict: v.doc.verdict.clone(),
            target,
            last_ok_ms: b.last_ok.as_ref().map(|(at, _)| unix_ms(*at)),
            last_ok: b.last_ok.as_ref().and_then(|(_, id)| id.clone()),
            last_proven_ms: cycle.and_then(job::Cycle::proven_ms),
            late_proof_ms: late_proof.map(|c| c.oldest_ms),
            running: running.map(|r| Running {
                command: r.by.clone(),
                backup: r.id.clone(),
                started_ms: unix_ms(r.started),
            }),
            run: run.map(RunRow::from),
            verify_run: verify.map(RunRow::from),
            refused: b.refused.as_ref().map(|r| RefusedRun {
                command: r.by.clone(),
                at_ms: unix_ms(r.at),
                error: r.error.clone(),
            }),
            room: b.room,
            cycle: cycle.map(|c| Cycle {
                cycle: c.cycle,
                done: c.done,
                total: c.total,
                unproven: c.unproven,
            }),
            last_failure_ms: b.last_failure.map(unix_ms),
            failures: b.failures,
            failed: b
                .failed
                .iter()
                .map(|f| FailedProof {
                    table: f.tbl.clone(),
                    partition: f.partition.clone(),
                    backup: f.backup.clone(),
                    at_ms: unix_ms(f.at),
                    detail: f.detail.clone(),
                })
                .collect(),
            fix,
        }
    }
}
