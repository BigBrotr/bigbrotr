//! Which tables a richer row of a stored event makes wrong (docs/spec/statistics.md#richer-rows). The row brings the tags
//! that its level left out and keeps its insert day, so no step sees it: a table that reads the tags of its kind is counted
//! again. A table remembers how many richer rows its last count found, so none is forgotten and none counted for twice.

use std::time::SystemTime;

use bigbrotr_core::time::unix_ms;
use bigbrotr_store::pg::rows::richer::{Brings, Richer};
use serde::{Deserialize, Serialize};

use super::day::step::{STEPS, Step, Tags};
use super::run::Session;
use crate::Error;

/// Richer rows that no job brought, which are live copies, wait until the last count of the table is this old: they come
/// one by one, and each count reads every event again. In milliseconds.
const WAIT: i64 = 7 * 86_400_000;

/// What a count of a table found, as the position `richer:<table>`.
#[derive(Clone, Copy, Debug, Default, Serialize, Deserialize)]
struct Counted {
    /// The richer rows of its kinds when it began.
    rows: i64,
    /// The newest job that had ended then, of those that bring such rows.
    job: i64,
    /// Its start, in Unix milliseconds.
    at: i64,
}

fn position_of(table: &str) -> String {
    format!("richer:{table}")
}

/// The tables that are counted again when stored events of `kinds` get their tags, by name.
pub fn counted_again(kinds: &[u16]) -> Vec<&'static str> {
    let reads = |step: &&Step| kinds.iter().any(|kind| step.tags.reads(*kind));
    let mut tables: Vec<_> = STEPS.iter().filter(reads).map(|step| step.table).collect();
    tables.sort_unstable();
    tables
}

fn rows(richer: &Richer, tags: Tags) -> i64 {
    let of = richer.rows.iter().filter(|(kind, _)| tags.reads(**kind));
    of.map(|(_, rows)| rows).sum()
}

/// The jobs that bring richer rows of the kinds of `tags`.
fn jobs(richer: &Richer, tags: Tags) -> impl Iterator<Item = &Brings> {
    let brings = move |job: &&Brings| job.kind.is_none_or(|kind| tags.reads(kind));
    richer.jobs.iter().filter(brings)
}

/// Whether `step` lacks a richer row at `now`: at once after the job that brought it, never while one can bring more. A
/// refetch that found nothing has the table counted too: only a count after it says that no tag is missing
/// (`store::periods`).
pub(super) async fn is_due(
    session: &Session,
    richer: &Richer,
    step: &Step,
    now: SystemTime,
) -> Result<bool, Error> {
    let position = session.position(&position_of(step.table)).await?;
    let last = position.map(serde_json::from_value::<Counted>).transpose();
    let last = last.map_err(Error::Json)?.unwrap_or_default();
    if jobs(richer, step.tags).any(|job| job.goes_on) {
        return Ok(false);
    }
    let lacks = rows(richer, step.tags) != last.rows;
    // With a clock that was set back the last count can lie ahead.
    let is_old = !(0..WAIT).contains(&(unix_ms(now) - last.at));
    let mut ended = jobs(richer, step.tags).filter(|job| job.ended > last.job);
    Ok(lacks && is_old || ended.any(|job| lacks || job.kind.is_some()))
}

/// Keeps what a count of `step` that began at `now` with `richer` found.
pub(super) async fn keep(
    session: &Session,
    richer: &Richer,
    step: &Step,
    now: SystemTime,
) -> Result<(), Error> {
    if matches!(step.tags, Tags::None) {
        return Ok(());
    }
    let counted = Counted {
        rows: rows(richer, step.tags),
        job: (jobs(richer, step.tags).map(|job| job.ended).max()).unwrap_or(0),
        at: unix_ms(now),
    };
    let counted = serde_json::to_value(counted).map_err(Error::Json)?;
    session
        .set_position(&position_of(step.table), &counted)
        .await
}
