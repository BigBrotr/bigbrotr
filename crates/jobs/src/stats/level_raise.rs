//! The marks of a level raise (docs/spec/statistics.md#level-raise): a richer row of a stored event keeps its insert
//! day, so no step sees it, and a table of the day job that reads its tags is rebuilt.

use std::time::{Duration, SystemTime, UNIX_EPOCH};

use bigbrotr_core::{Kind, KindPolicy, Level};
use bigbrotr_store::config_log::policy;
use bigbrotr_store::pg::rows::level_raise::{self as row, LevelRaise, State, Table};

use super::run::{self, Job, Session, pg_failed};
use super::sql;
use crate::Error;

/// The kinds whose tags `deletion` reads. No raise changes `current`: `meta` keeps the `d` tag
/// (docs/spec/data.md#levels).
const DELETION: [Kind; 2] = [Kind(5), Kind(62)];

/// Marks `deletion` for a rebuild for each of its kinds that `config_log` raises from `meta`, once per raise. The rows
/// of `level_raise` say which raises have their mark, so a run that stops loses none.
pub(super) async fn mark(job: Job<'_>, session: &Session) -> Result<(), Error> {
    const FILE: &str = "config_levels";
    let rows: Vec<(i64, String)> = run::rows(job, sql::load(FILE)?, &[], FILE).await?;
    let policies: Vec<(SystemTime, KindPolicy)> = rows
        .iter()
        .filter_map(|(ms, levels)| Some((time(*ms), policy(levels)?)))
        .collect();
    for kind in DELETION {
        let Some(raised) = last_raise(&policies, kind) else {
            continue;
        };
        let number = i32::from(kind.0);
        let old = session
            .pg
            .query_opt(
                "SELECT raised, rebuilt_at FROM level_raise WHERE tbl = $1 AND kind = $2",
                &[&Table::Deletion.as_str(), &number],
            )
            .await
            .map_err(pg_failed("read a level raise"))?;
        let (marked, rebuilt_at) = match &old {
            Some(old) => (Some(old.get::<_, SystemTime>(0)), old.get(1)),
            None => (None, None),
        };
        if marked >= Some(raised) {
            continue;
        }
        let mark = LevelRaise {
            tbl: Table::Deletion,
            kind: number,
            raised,
            state: State::Waiting,
            late: 0,
            rebuilt_at,
        };
        row::put(&session.pg, &mark).await?;
    }
    Ok(())
}

/// A mark waits this long for the import that brings the richer rows (docs/spec/statistics.md#level-raise).
const WAIT: Duration = Duration::from_secs(86_400);
/// Richer rows that came after a rebuild wait until the last one is this old.
const LATE_WAIT: Duration = Duration::from_secs(7 * 86_400);

/// A mark whose rebuild is due: its kind, and its `late` at the start of the rebuild.
pub(super) type Mark = (i32, i64);

/// The marks of `table` whose rebuild is due at `now`.
pub(super) async fn due(
    session: &Session,
    table: &str,
    now: SystemTime,
) -> Result<Vec<Mark>, Error> {
    let rows = session
        .pg
        .query(
            "SELECT kind, late FROM level_raise WHERE tbl = $1 \
               AND (state = 'waiting' AND raised <= $2 OR late > 0 AND rebuilt_at <= $3)",
            &[&table, &(now - WAIT), &(now - LATE_WAIT)],
        )
        .await
        .map_err(pg_failed("read the level raises"))?;
    Ok(rows.iter().map(|row| (row.get(0), row.get(1))).collect())
}

/// Ends `marks` of `table`, which was rebuilt at `now`. A richer row written since the rebuild began stays in `late`.
pub(super) async fn end(
    session: &Session,
    table: &str,
    marks: &[Mark],
    now: SystemTime,
) -> Result<(), Error> {
    for (kind, late) in marks {
        session
            .pg
            .execute(
                "UPDATE level_raise SET state = 'done', late = late - $3, rebuilt_at = $4 WHERE tbl = $1 AND kind = $2",
                &[&table, kind, late, &now],
            )
            .await
            .map_err(pg_failed("end a level raise"))?;
    }
    Ok(())
}

/// The last time that the level of `kind` went from `meta` to `lean` or `full`. A `skip` between the two is no level of
/// a stored row, so it is passed over.
fn last_raise(policies: &[(SystemTime, KindPolicy)], kind: Kind) -> Option<SystemTime> {
    let mut stored = None;
    let mut raised = None;
    for (at, policy) in policies {
        let level = policy.level(kind);
        if level == Level::Skip {
            continue;
        }
        if stored == Some(Level::Meta) && level != Level::Meta {
            raised = Some(*at);
        }
        stored = Some(level);
    }
    raised
}

fn time(ms: i64) -> SystemTime {
    UNIX_EPOCH + Duration::from_millis(u64::try_from(ms).unwrap_or(0))
}
