//! The cut of a folder: the last insert day that is closed and whose statistics have ended, the relay map that the
//! relay URLs follow, and the prune actions that end before its first read (docs/spec/data.md#export).

use bigbrotr_core::doc::FirstCount;
use bigbrotr_core::time::at_second;

use super::stats;
use crate::io::Error;
use crate::io::time::date;
use crate::stats::day;
use crate::stats::run::{self, Job};

/// The last insert day that a folder can hold: the last one that every table of the job of an insert day holds. Not
/// one of them: a locator, whose rebuild writes the day 0, `relay_health_day` and `relay_reach`, whose days are
/// those of the census, and a table of months. A table of the statistics files has to be there, and counts also
/// while its last step has failed: a later cut would lack its days. `after` is the last day of the folder before
/// this one: then a later day must be closed. Refused with the first day that can be exported when none is.
pub(super) async fn last_day(job: Job<'_>, after: Option<u16>) -> Result<u16, Error> {
    let closed: Vec<Option<u16>> = run::rows(
        job,
        "SELECT if(countIf(tbl IN {read:Array(String)}) < length({read:Array(String)}), NULL, \
                   minOrNullIf(done_ins, state = 'ok' OR state = 'failed' AND tbl IN {read:Array(String)})) \
         FROM derived_state FINAL WHERE tbl IN {tables:Array(String)}",
        &[
            ("tables", day::tables_of_insert_days().into()),
            ("read", stats::READ.to_vec().into()),
        ],
        "export.cut",
    )
    .await?;
    let first: Vec<Option<u16>> = run::rows(
        job,
        "SELECT minOrNull(ins) FROM events",
        &[],
        "export.first_day",
    )
    .await?;
    let Some(first) = first.into_iter().next().flatten() else {
        return Err(Error::Refused {
            reason: "the record holds no event yet, so there is nothing to export".to_owned(),
            fix: "start collect, or import a folder; an insert day can be exported when it is over and maintain has \
                  ended its statistics"
                .to_owned(),
        });
    };
    let first = after.map_or(first, |day| first.max(day.saturating_add(1)));
    match closed.into_iter().next().flatten() {
        Some(day) if day >= first => Ok(day),
        _ => {
            let day = date(first.into());
            let midnight = (i64::from(first) + 1) * 86_400_000;
            let counted =
                at_second(midnight + FirstCount::AFTER_MIDNIGHT_MS).replace(":00 UTC", " UTC");
            let what = match after {
                Some(after) => format!(
                    "no insert day after {} can be exported yet",
                    date(after.into())
                ),
                None => "no insert day can be exported yet".to_owned(),
            };
            Err(Error::Refused {
                reason: format!(
                    "{what}: the first, {day}, is counted from {counted} on"
                ),
                fix: "maintain closes an insert day when its statistics job ends: let maintain run, and export again \
                      after that time"
                    .to_owned(),
            })
        }
    }
}

/// The version of the relay map that every read applies now. The newest version in the record is not that one while
/// its load has failed, and then a folder would name a map that its URLs do not follow.
pub(super) async fn map(job: Job<'_>) -> Result<u32, Error> {
    let maps: Vec<(u32, u64)> =
        run::rows(job, include_str!("sql/map.sql"), &[], "export.map").await?;
    match maps.first() {
        Some((version, stale)) if *stale > 0 => Err(Error::Refused {
            reason: format!("version {version} of the relay map is written and not loaded yet"),
            fix: "maintain loads it at its next step: run export again then".to_owned(),
        }),
        Some((version, _)) => Ok(*version),
        None => Ok(0),
    }
}

/// The newest id of `prune_log`, and in words the first action after the id `last` or that has not ended. The row of an
/// action is written before its first change of the record and is `done` after its last one.
pub(super) async fn prunes(job: Job<'_>, last: u64) -> Result<(u64, Option<String>), Error> {
    let found: Vec<(u64, u64, String, String)> = run::rows(
        job,
        include_str!("sql/prunes.sql"),
        &[("last", last.into())],
        "export.prunes",
    )
    .await?;
    let Some((newest, id, what, arg)) = found.into_iter().next() else {
        return Ok((0, None));
    };
    let months: Vec<u32> = serde_json::from_str(&arg).unwrap_or_default();
    let name = |month: &u32| super::month(&month.to_string()).map_or(arg.clone(), |m| m.0);
    let arg = match &months[..] {
        [] => arg,
        [month] => name(month),
        [first, .., end] => format!("{} → {}", name(first), name(end)),
    };
    Ok((
        newest,
        (id > 0).then(|| format!("prune {id} ({what} {arg})")),
    ))
}
