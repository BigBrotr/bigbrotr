//! The marks of a level raise (docs/spec/statistics.md#level-raise): a richer row of a stored event keeps its insert
//! day, so no step sees it, and a table of the day job that reads its tags or its level is rebuilt.

use std::time::{Duration, SystemTime, UNIX_EPOCH};

use bigbrotr_core::{Kind, KindPolicy, Level};
use bigbrotr_store::config_log::policy;
use bigbrotr_store::pg::rows::level_raise::{State, Table};

use super::run::{self, Job, Session, pg_failed};
use super::sql;
use crate::Error;

/// The tables that a raise can mark.
const TABLES: [Table; 10] = [
    Table::AuthorCounts,
    Table::CitedDay,
    Table::Deletion,
    Table::FacetDay,
    Table::FacetMonth,
    Table::ListSpan,
    Table::WriteRelaySpan,
    Table::ZapInvoice,
    Table::ZapMonth,
    Table::ZapSignerMonth,
];

/// Whether a raise of `kind` from the level `from` to `to` changes rows of `table`. None changes `current`: `meta` keeps
/// the `d` tag (docs/spec/data.md#levels).
fn changes(table: Table, kind: Kind, from: Level, to: Level) -> bool {
    match table {
        // It reads the tags of the two kinds, which only `meta` leaves out.
        Table::Deletion => matches!(kind, Kind(5 | 62)) && from == Level::Meta && to != Level::Meta,
        // It counts the events of each level.
        Table::FacetMonth => matches!(
            (from, to),
            (Level::Meta, Level::Lean | Level::Full) | (Level::Lean, Level::Full)
        ),
        // It reads the tags of every kind.
        Table::FacetDay => from == Level::Meta && to != Level::Meta,
        // They read the tags of these kinds, as `deletion` does.
        Table::AuthorCounts => {
            matches!(kind, Kind(1 | 7 | 1984)) && from == Level::Meta && to != Level::Meta
        }
        // It reads the references of these kinds.
        Table::CitedDay => {
            matches!(kind, Kind(1 | 6 | 7 | 16 | 1111 | 9735))
                && from == Level::Meta
                && to != Level::Meta
        }
        // They read the tags of the lists.
        Table::ListSpan => {
            matches!(kind, Kind(3 | 10_000)) && from == Level::Meta && to != Level::Meta
        }
        Table::WriteRelaySpan => kind == Kind(10_002) && from == Level::Meta && to != Level::Meta,
        // They read the tags of the zap receipts.
        Table::ZapInvoice | Table::ZapMonth | Table::ZapSignerMonth => {
            kind == Kind(9735) && from == Level::Meta && to != Level::Meta
        }
    }
}

/// The tables that maintain rebuilds after a raise of `kinds` from the level `from` to `to`.
pub fn rebuilt(
    kinds: impl Iterator<Item = Kind> + Clone,
    from: Level,
    to: Level,
) -> Vec<&'static str> {
    let read = |table: &Table| kinds.clone().any(|kind| changes(*table, kind, from, to));
    TABLES.into_iter().filter(read).map(Table::as_str).collect()
}

/// Marks each table for a rebuild for each kind that `config_log` raises and the table reads, once per raise. The rows of
/// `level_raise` say which raises have their mark, so a run that stops loses none. One statement per table: a raise of
/// `default` marks 55,000 kinds. It locks the marks in the order of `add_late`: an epoch of collect that adds to the same
/// ones waits for it, never in a cycle.
pub(super) async fn mark(job: Job<'_>, session: &Session) -> Result<(), Error> {
    const FILE: &str = "config_levels";
    let mut rows: Vec<(i64, String)> = run::rows(job, sql::load(FILE)?, &[], FILE).await?;
    // Each start of collect writes a row, most of them with the levels of the row before.
    rows.dedup_by(|row, before| row.1 == before.1);
    let policies: Vec<(SystemTime, KindPolicy)> = rows
        .iter()
        .filter_map(|(ms, levels)| Some((time(*ms), policy(levels)?)))
        .collect();
    for table in TABLES {
        let (kinds, raised): (Vec<i32>, Vec<SystemTime>) = (0..=u16::MAX)
            .filter_map(|kind| {
                let raised = last_raise(&policies, table, Kind(kind))?;
                Some((i32::from(kind), raised))
            })
            .unzip();
        session
            .pg
            .execute(
                "INSERT INTO level_raise (tbl, kind, raised, state) \
                 SELECT $1, kind, raised, $4 FROM unnest($2::integer[], $3::timestamptz[]) AS new (kind, raised) \
                 WHERE NOT EXISTS (SELECT 1 FROM level_raise AS old \
                                   WHERE old.tbl = $1 AND old.kind = new.kind AND old.raised >= new.raised) \
                 ORDER BY kind \
                 ON CONFLICT (tbl, kind) DO UPDATE SET raised = EXCLUDED.raised, state = EXCLUDED.state, late = 0",
                &[&table.as_str(), &kinds, &raised, &State::Waiting.as_str()],
            )
            .await
            .map_err(pg_failed("mark the level raises"))?;
    }
    Ok(())
}

/// With no refetch, a mark waits this long for the import that brings the richer rows
/// (docs/spec/statistics.md#level-raise).
const WAIT: Duration = Duration::from_secs(86_400);
/// Richer rows that came after a rebuild wait until the last one is this old.
const LATE_WAIT: Duration = Duration::from_secs(7 * 86_400);

/// A mark whose rebuild is due: its kind, and its `late` at the start of the rebuild.
pub(super) type Mark = (i32, i64);

/// The marks of `table` whose rebuild is due at `now`. None is due while a refetch of its kind waits or runs. One that
/// started after the raise and ended brought its rows, and one cancelled after it brings none, so the mark waits no
/// longer.
pub(super) async fn due(
    session: &Session,
    table: &str,
    now: SystemTime,
) -> Result<Vec<Mark>, Error> {
    let rows = session
        .pg
        .query(
            "SELECT kind, late FROM level_raise AS l WHERE tbl = $1 \
               AND (late > 0 AND rebuilt_at <= $3 OR state = 'waiting' \
                    AND (raised <= $2 OR EXISTS (SELECT 1 FROM job \
                                                 WHERE name = 'refetch:' || l.kind AND ended IS NOT NULL \
                                                   AND coalesce(started, ended) >= l.raised))) \
               AND NOT EXISTS (SELECT 1 FROM job \
                               WHERE name = 'refetch:' || l.kind AND state IN ('queued', 'running'))",
            &[&table, &(now - WAIT), &(now - LATE_WAIT)],
        )
        .await
        .map_err(pg_failed("read the level raises"))?;
    Ok(rows.iter().map(|row| (row.get(0), row.get(1))).collect())
}

/// Ends `marks` of `table`, which was rebuilt at `now`. A richer row written since the rebuild began stays in `late`. The
/// marks are locked in the order of `add_late`, as in `mark`.
pub(super) async fn end(
    session: &Session,
    table: &str,
    marks: &[Mark],
    now: SystemTime,
) -> Result<(), Error> {
    let (kinds, late): (Vec<i32>, Vec<i64>) = marks.iter().copied().unzip();
    session
        .pg
        .execute(
            "WITH held AS (SELECT kind FROM level_raise WHERE tbl = $1 AND kind = ANY($2) ORDER BY kind FOR UPDATE) \
             UPDATE level_raise AS l SET state = 'done', late = l.late - ended.late, rebuilt_at = $4 \
             FROM held, unnest($2::integer[], $3::bigint[]) AS ended (kind, late) \
             WHERE l.tbl = $1 AND l.kind = held.kind AND ended.kind = l.kind",
            &[&table, &kinds, &late, &now],
        )
        .await
        .map_err(pg_failed("end the level raises"))?;
    Ok(())
}

/// The last raise of `kind` that marks `table`. A `skip` between two levels is no level of a stored row, so it is passed
/// over.
fn last_raise(
    policies: &[(SystemTime, KindPolicy)],
    table: Table,
    kind: Kind,
) -> Option<SystemTime> {
    // The most content that an event keeps at `full`: a higher limit brings back that of the events above the old one,
    // which are at `lean`.
    let most = |policy: &KindPolicy| policy.content_max(kind).unwrap_or(u32::MAX);
    let mut stored: Option<&KindPolicy> = None;
    let mut raised = None;
    for (at, policy) in policies {
        let level = policy.level(kind);
        if level == Level::Skip {
            continue;
        }
        if stored.is_some_and(|stored| {
            let from = match stored.level(kind) {
                Level::Full if most(policy) > most(stored) => Level::Lean,
                level => level,
            };
            changes(table, kind, from, level)
        }) {
            raised = Some(*at);
        }
        stored = Some(policy);
    }
    raised
}

fn time(ms: i64) -> SystemTime {
    UNIX_EPOCH + Duration::from_millis(u64::try_from(ms).unwrap_or(0))
}
