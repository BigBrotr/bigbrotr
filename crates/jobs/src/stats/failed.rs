//! The statistics tables whose last run failed (docs/spec/statistics.md#failed). A step writes its failure when it
//! happens, under the lock of its table, into the position of the job `failed:<table>`, and takes it away before it writes
//! that the table is made: a process that dies between the two leaves a table that is due, and no failure that is over.

use std::collections::BTreeMap;
use std::time::SystemTime;

use bigbrotr_core::doc::{FailedTable, FailedWhy};
use bigbrotr_core::unix_ms;
use bigbrotr_store::coordination::Coordination;
use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::Error;
use crate::graph;
use crate::stats::day::step::STEPS;
use crate::stats::monthly::whole;
use crate::stats::run::Session;
use crate::stats::{deletion_log, headline, health, rebuild};

/// What of a table failed: each is made, and tried again, by a job of its own.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Piece {
    /// The next insert day.
    Day,
    /// A month, as a partition value.
    Month(u32),
    /// The table whole, at the end of a month.
    MonthEnd,
    /// The table whole, from the record: nothing else of it is tried before that.
    Rebuild,
    /// What a new version of the relay map moves in it.
    Map,
    /// A run of the ranking, which is no table of rows by day.
    Run,
    /// The relays that a coverage table lacks days of, while the others have them (`day::coverage`).
    Relays,
}

impl Piece {
    fn key(self) -> String {
        match self {
            Piece::Day => "day".to_owned(),
            Piece::Month(month) => month.to_string(),
            Piece::MonthEnd => "month_end".to_owned(),
            Piece::Rebuild => "rebuild".to_owned(),
            Piece::Map => "map".to_owned(),
            Piece::Run => "run".to_owned(),
            Piece::Relays => "relays".to_owned(),
        }
    }

    fn of_key(key: &str) -> Option<Piece> {
        match key {
            "day" => Some(Piece::Day),
            "month_end" => Some(Piece::MonthEnd),
            "rebuild" => Some(Piece::Rebuild),
            "map" => Some(Piece::Map),
            "run" => Some(Piece::Run),
            "relays" => Some(Piece::Relays),
            month => month.parse().ok().map(Piece::Month),
        }
    }

    /// The job of maintain that tries it again (docs/spec/code.md#maintain-jobs).
    fn job(self) -> &'static str {
        match self {
            Piece::Day | Piece::Relays => "statistics",
            Piece::Month(_) | Piece::MonthEnd => "monthly",
            Piece::Rebuild | Piece::Map => "rebuilds",
            Piece::Run => "rank",
        }
    }
}

/// A failure as its position has it.
#[derive(Clone, Debug, Serialize, Deserialize)]
struct Noted {
    since_ms: i64,
    tries: u32,
    tried_ms: i64,
    why: FailedWhy,
    reason: String,
    /// The table that this one reads and that was not made.
    waits_for: Option<String>,
}

type Pieces = BTreeMap<String, Noted>;

/// The name of the job of a table, before the name of the table.
const PREFIX: &str = "failed:";

fn name_of(table: &str) -> String {
    format!("{PREFIX}{table}")
}

async fn pieces(session: &Session, table: &str) -> Result<Pieces, Error> {
    // a position that another version wrote holds back no run: the next failure writes its own
    let pieces = session.position(&name_of(table)).await?;
    Ok(pieces.map(read).unwrap_or_default())
}

fn read(pieces: Value) -> Pieces {
    serde_json::from_value(pieces).unwrap_or_default()
}

async fn put(session: &Session, table: &str, pieces: &Pieces) -> Result<(), Error> {
    let pieces = serde_json::to_value(pieces).map_err(Error::Json)?;
    session.set_position(&name_of(table), &pieces).await
}

/// `piece` of `table` failed with `error`. The end of a run at the history guard is no failure. With PostgreSQL gone this
/// write fails too, and the first error says what happened.
pub(crate) async fn note(session: &Session, table: &str, piece: Piece, error: &Error) {
    if matches!(error, Error::HistoryGuard) {
        return;
    }
    let now_ms = unix_ms(SystemTime::now());
    let (why, reason, waits_for) = error.cause();
    let _ = async {
        let mut pieces = pieces(session, table).await?;
        let last = pieces.get(&piece.key());
        let tries = last.map_or(0, |last| last.tries).saturating_add(1);
        let since_ms = match piece {
            // It makes every other piece again.
            Piece::Rebuild => pieces.values().map(|noted| noted.since_ms).min(),
            _ => last.map(|last| last.since_ms),
        };
        if piece == Piece::Rebuild {
            pieces.clear();
        }
        let noted = Noted {
            since_ms: since_ms.unwrap_or(now_ms),
            tries,
            tried_ms: now_ms,
            why,
            reason,
            waits_for,
        };
        pieces.insert(piece.key(), noted);
        put(session, table, &pieces).await
    }
    .await;
}

/// `piece` of `table` is made, or waits for no run any more. Returns whether none of the months of the table is failed now:
/// the map or a rebuild of it that failed says nothing of a month, and has an end of its own.
pub(super) async fn settle(session: &Session, table: &str, piece: Piece) -> Result<bool, Error> {
    let mut pieces = pieces(session, table).await?;
    if pieces.remove(&piece.key()).is_some() {
        put(session, table, &pieces).await?;
    }
    let is_month = |key: &String| matches!(Piece::of_key(key), Some(Piece::Month(_)));
    Ok(!pieces.keys().any(is_month))
}

/// Every piece of `table` is made. Whether a relay still lacks days of it is known when its rows are in place: then
/// `day::coverage::settle` says it.
pub(crate) async fn settle_all(session: &Session, table: &str) -> Result<(), Error> {
    let mut pieces = pieces(session, table).await?;
    let before = pieces.len();
    pieces.retain(|key, _| Piece::of_key(key) == Some(Piece::Relays));
    if pieces.len() < before {
        put(session, table, &pieces).await?;
    }
    Ok(())
}

/// Whether the last run of a piece of `table` failed.
pub(super) async fn is_failed(session: &Session, table: &str) -> Result<bool, Error> {
    Ok(!pieces(session, table).await?.is_empty())
}

/// The failed months of `table`.
pub(super) async fn months(session: &Session, table: &str) -> Result<Vec<u32>, Error> {
    let pieces = pieces(session, table).await?;
    let month = |key: &String| match Piece::of_key(key) {
        Some(Piece::Month(month)) => Some(month),
        _ => None,
    };
    Ok(pieces.keys().filter_map(month).collect())
}

/// A failed table with the job of maintain that tries it again.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Standing {
    pub job: &'static str,
    /// Its `next_ms` is null: maintain knows when the job is due.
    pub table: FailedTable,
}

/// The tables that failed at `now`, the oldest failure first, and with them those that wait: a table that reads one of
/// them has no day after the last one of it.
pub async fn standing(
    coordination: &Coordination,
    now: SystemTime,
) -> Result<Vec<Standing>, Error> {
    let rows = coordination.positions(PREFIX).await?;
    if rows.is_empty() {
        return Ok(Vec::new());
    }
    let mut known = rebuild::names()?;
    known.extend([
        health::TABLE,
        deletion_log::TABLE,
        headline::TABLE,
        graph::RANK,
    ]);
    let mut failed = Vec::new();
    for (table, pieces) in rows {
        if known.contains(&table.as_str()) {
            failed.extend(of_pieces(table, &read(pieces)));
        }
    }
    let mut all = causes(&failed);
    for table in known {
        if all.iter().any(|standing| standing.table.table == table) {
            continue;
        }
        let Some(cause) = behind(table, &failed) else {
            continue;
        };
        let of_month_end = whole::TABLES.into_iter().find(|whole| whole.name == table);
        if let Some(whole) = of_month_end
            && !whole::waits(coordination, whole, now).await?
        {
            continue;
        }
        all.push(Standing {
            job: cause.job,
            table: FailedTable {
                table: table.to_owned(),
                waits_for: Some(cause.table.table.clone()),
                months: Vec::new(),
                ..cause.table.clone()
            },
        });
    }
    all.sort_by(|a, b| {
        let key = |s: &Standing| (s.table.waits_for.is_some(), s.table.since_ms);
        (key(a), &a.table.table).cmp(&(key(b), &b.table.table))
    });
    Ok(all)
}

/// The failure of `table` over all its `pieces`: the reason is that of the last try.
fn of_pieces(table: String, pieces: &Pieces) -> Option<Standing> {
    let (key, last) = pieces.iter().max_by_key(|(_, noted)| noted.tried_ms)?;
    let months = pieces.keys().filter_map(|key| match Piece::of_key(key)? {
        Piece::Month(0) => Some("before 2020".to_owned()),
        Piece::Month(1) => Some("from 2040".to_owned()),
        Piece::Month(month) => Some(format!("{:04}-{:02}", month / 100, month % 100)),
        _ => None,
    });
    Some(Standing {
        job: Piece::of_key(key)?.job(),
        table: FailedTable {
            table,
            waits_for: last.waits_for.clone(),
            why: last.why,
            reason: last.reason.clone(),
            months: months.collect(),
            since_ms: pieces.values().map(|noted| noted.since_ms).min()?,
            tries: pieces.values().map(|noted| noted.tries).max()?,
            tried_ms: last.tried_ms,
            next_ms: None,
        },
    })
}

/// `failed`, each one that waited for another table with the cause of that one. When that one is made since, the table
/// has only its own next try before it.
fn causes(failed: &[Standing]) -> Vec<Standing> {
    let with_cause = |standing: &Standing| {
        let mut own = standing.clone();
        let mut of = own.table.waits_for.take();
        // A chain is no longer than the tables.
        for _ in failed {
            let Some(name) = &of else { break };
            let Some(next) = failed.iter().find(|other| other.table.table == *name) else {
                break;
            };
            if next.table.waits_for.is_none() {
                own.job = next.job;
                (own.table.why, own.table.reason) = (next.table.why, next.table.reason.clone());
                own.table.waits_for = of;
                break;
            }
            of.clone_from(&next.table.waits_for);
        }
        own
    };
    failed.iter().map(with_cause).collect()
}

/// The failed table that `table` waits for: one that it reads, or that one of those reads.
fn behind<'a>(table: &str, failed: &'a [Standing]) -> Option<&'a Standing> {
    let mut reads: Vec<&str> = reads(table);
    let mut at = 0;
    while let Some(&read) = reads.get(at) {
        let cause = failed
            .iter()
            .find(|standing| standing.table.table == read && standing.table.waits_for.is_none());
        if cause.is_some() {
            return cause;
        }
        for before in self::reads(read) {
            if !reads.contains(&before) {
                reads.push(before);
            }
        }
        at += 1;
    }
    None
}

/// The tables whose next day `table` waits for. A table of the months waits for none: its run takes the days that are
/// there, and says itself when the groups of `overlap` are not.
fn reads(table: &str) -> Vec<&'static str> {
    if let Some(step) = STEPS.iter().find(|step| step.table == table) {
        let health = step.reads_health().then_some(health::TABLE);
        return step.after.iter().copied().chain(health).collect();
    }
    if let Some(whole) = whole::TABLES.iter().find(|whole| whole.name == table) {
        return whole.reads.to_vec();
    }
    match table {
        deletion_log::TABLE => vec![deletion_log::REQUESTS],
        graph::RANK => graph::READS.to_vec(),
        _ => Vec::new(),
    }
}

impl Error {
    /// Why a table was not made on this error, in words with no byte of a row, no path and no size of the host, and the
    /// table that it waited for.
    fn cause(&self) -> (FailedWhy, String, Option<String>) {
        let waits = |table: &str| {
            let reason = format!("{table} was not made before it");
            (FailedWhy::Other, reason, Some(table.to_owned()))
        };
        match self {
            Error::Store(error) => {
                let (why, reason) = error.why_failed();
                (why, reason, None)
            }
            Error::NoRoom(_) => {
                let why = FailedWhy::Space;
                (why, why.reason().unwrap_or_default().to_owned(), None)
            }
            Error::LeftOut { .. } => (FailedWhy::Memory, self.to_string(), None),
            Error::NotBuilt { table } => waits(table),
            Error::NoOverlap { .. } => waits("overlap"),
            Error::Json(_) => (
                FailedWhy::Other,
                "a row or a position of the job could not be read".to_owned(),
                None,
            ),
            // The other ones are words of ours, with names of tables and numbers of months.
            error => (FailedWhy::Other, error.to_string(), None),
        }
    }
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used)]

    use super::*;

    fn noted(since_ms: i64, tried_ms: i64, waits_for: Option<&str>) -> Noted {
        Noted {
            since_ms,
            tries: 2,
            tried_ms,
            why: FailedWhy::Memory,
            reason: format!("reason of {tried_ms}"),
            waits_for: waits_for.map(str::to_owned),
        }
    }

    fn of(table: &str, pieces: &[(Piece, Noted)]) -> Standing {
        let pieces = pieces
            .iter()
            .map(|(piece, noted)| (piece.key(), noted.clone()));
        of_pieces(table.to_owned(), &pieces.collect()).unwrap()
    }

    // Property: the failure of a table is that of all its months: since the first one, with the reason of the last try;
    // each piece has the job that tries it. Source of truth: docs/spec/statistics.md#failed.
    #[test]
    fn a_table_with_two_failed_months() {
        let two = [
            (Piece::Month(0), noted(10, 50, None)),
            (Piece::Month(201_912), noted(20, 60, None)),
        ];
        let standing = of("overlap", &two);
        assert_eq!(standing.job, "monthly");
        let table = standing.table;
        assert_eq!(table.months, ["before 2020", "2019-12"]);
        assert_eq!((table.since_ms, table.tried_ms), (10, 60));
        assert_eq!(table.reason, "reason of 60");
        for (piece, job) in [
            (Piece::Day, "statistics"),
            (Piece::MonthEnd, "monthly"),
            (Piece::Rebuild, "rebuilds"),
            (Piece::Map, "rebuilds"),
        ] {
            let standing = of("relay_day", &[(piece, noted(1, 1, None))]);
            assert_eq!(standing.job, job);
            assert_eq!(standing.table.months, [""; 0]);
        }
    }

    // Property: a table that waited for one that failed has the reason of that one, over a chain too; once that one is
    // made it is a failure of its own; a table that reads a failed one waits for it, and a monthly table does not. Source
    // of truth: docs/spec/statistics.md#failed and the dependencies of #day-job.
    #[test]
    fn a_table_waits_for_the_cause() {
        let waits = |of_table| [(Piece::Month(202_001), noted(5, 40, of_table))];
        let cause = of("overlap", &waits(None));
        let behind_it = of("replication_month", &waits(Some("overlap")));
        let last = of("no_holder_left", &waits(Some("replication_month")));
        let all = causes(&[behind_it.clone(), last, cause.clone()]);
        for standing in &all[..2] {
            assert_eq!(standing.table.waits_for.as_deref(), Some("overlap"));
            assert_eq!(standing.table.reason, cause.table.reason);
        }
        assert_eq!(all[2], cause);
        assert_eq!(causes(&[behind_it])[0].table.waits_for, None);

        let day = [of("author_day", &[(Piece::Day, noted(1, 1, None))])];
        let cause = |table| behind(table, &day).map(|cause| cause.table.table.as_str());
        assert_eq!(cause("active_authors"), Some("author_day"));
        assert_eq!(cause("author_cohort"), Some("author_day"));
        assert_eq!(cause("overlap"), None);
        assert_eq!(cause("author_day"), None);
    }

    // Property: each key of a position gives its piece again. Source of truth: `Piece`.
    #[test]
    fn each_piece_has_its_key() {
        for piece in [
            Piece::Day,
            Piece::Month(0),
            Piece::Month(202_612),
            Piece::MonthEnd,
            Piece::Rebuild,
            Piece::Map,
            Piece::Run,
            Piece::Relays,
        ] {
            assert_eq!(Piece::of_key(&piece.key()), Some(piece));
        }
        assert_eq!(Piece::of_key("another"), None);
    }
}
