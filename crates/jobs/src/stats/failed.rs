//! The tables whose last run failed (docs/spec/statistics.md#failed). A step writes its failure when it happens, under the
//! lock of its table, into the position of the job `failed:<table>`, and takes it away before it writes that the table is
//! made: a process that dies between the two leaves a table that is due, and no failure that is over.

use std::collections::BTreeMap;

use bigbrotr_core::clock;
use bigbrotr_core::doc::{DISCOVERY, FailedTable, FailedWhy};
use bigbrotr_store::coordination::Coordination;
use bigbrotr_store::pg::rows::job::{FAILED, Failure};
use serde_json::Value;

use crate::Error;
use crate::graph;
use crate::stats::day::step::STEPS;
use crate::stats::health;
use crate::stats::run::Session;

/// What of a table failed: each is made, and tried again, by a job of its own.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Piece {
    /// The next insert day.
    Day,
    /// The table whole, from the record: nothing else of it is tried before that.
    Rebuild,
    /// A run of the ranking, which is no table of rows by day.
    Run,
    /// A pass of the discovery of relays, which is a job of the census.
    Pass,
}

impl Piece {
    const ALL: [Piece; 4] = [Piece::Day, Piece::Rebuild, Piece::Run, Piece::Pass];

    /// Its name in a position.
    fn key(self) -> &'static str {
        match self {
            Piece::Day => "day",
            Piece::Rebuild => "rebuild",
            Piece::Run => "run",
            Piece::Pass => "pass",
        }
    }

    /// The line of the worker of maintain that tries it again, and for `Pass` the job of the census.
    fn job(self) -> &'static str {
        match self {
            Piece::Day => "days",
            Piece::Rebuild => "tables",
            Piece::Run => "rank",
            Piece::Pass => DISCOVERY,
        }
    }
}

type Pieces = BTreeMap<String, Failure>;

fn name_of(table: &str) -> String {
    format!("{FAILED}{table}")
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
    let now_ms = clock::now_ms();
    let _ = async {
        let mut pieces = pieces(session, table).await?;
        let mut failure = Failure::after(pieces.get(piece.key()), now_ms, error.cause());
        if piece == Piece::Rebuild {
            // It makes every other piece again.
            let since_ms = pieces.values().map(|failure| failure.since_ms).min();
            failure.since_ms = since_ms.unwrap_or(now_ms);
            pieces.clear();
        }
        pieces.insert(piece.key().to_owned(), failure);
        put(session, table, &pieces).await
    }
    .await;
}

/// `table` is made.
pub(crate) async fn settle(session: &Session, table: &str) -> Result<(), Error> {
    if is_failed(session, table).await? {
        put(session, table, &Pieces::new()).await?;
    }
    Ok(())
}

/// Whether the last run of `table` failed.
pub(super) async fn is_failed(session: &Session, table: &str) -> Result<bool, Error> {
    Ok(!pieces(session, table).await?.is_empty())
}

/// A failed table with the job that tries it again.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Standing {
    pub job: &'static str,
    /// Its `next_ms` is null for a job of maintain, which knows when it is due.
    pub table: FailedTable,
}

/// The tables that failed, the oldest failure first, and with them the ranking when it waits for one of them.
pub async fn standing(coordination: &Coordination) -> Result<Vec<Standing>, Error> {
    let known = |table: &str| {
        let others = [health::TABLE, graph::RANK, DISCOVERY];
        others.contains(&table) || STEPS.iter().any(|step| step.table == table)
    };
    let rows = coordination.positions(FAILED).await?;
    let failed = (rows.into_iter())
        .filter(|(table, _)| known(table))
        .filter_map(|(table, pieces)| of_pieces(table, &read(pieces)));
    Ok(with_ranking(failed.collect()))
}

fn with_ranking(mut all: Vec<Standing>) -> Vec<Standing> {
    let has_own = all
        .iter()
        .any(|standing| standing.table.table == graph::RANK);
    let waits_for = (all.iter())
        .find(|standing| graph::READS.contains(&standing.table.table.as_str()))
        .filter(|_| !has_own);
    if let Some(cause) = waits_for {
        let mut ranking = cause.clone();
        ranking.table.waits_for = Some(cause.table.table.clone());
        graph::RANK.clone_into(&mut ranking.table.table);
        all.push(ranking);
    }
    all.sort_by(|a, b| {
        let key = |s: &Standing| (s.table.waits_for.is_some(), s.table.since_ms);
        (key(a), &a.table.table).cmp(&(key(b), &b.table.table))
    });
    all
}

/// The failure of `table` over all its `pieces`: the reason is that of the last try.
fn of_pieces(table: String, pieces: &Pieces) -> Option<Standing> {
    let (key, last) = pieces.iter().max_by_key(|(_, noted)| noted.tried_ms)?;
    let piece = Piece::ALL.into_iter().find(|piece| piece.key() == key)?;
    Some(Standing {
        job: piece.job(),
        table: FailedTable {
            table,
            waits_for: None,
            why: last.why,
            reason: last.reason.clone(),
            months: Vec::new(),
            since_ms: pieces.values().map(|noted| noted.since_ms).min()?,
            tries: pieces.values().map(|noted| noted.tries).max()?,
            tried_ms: last.tried_ms,
            next_ms: last.next_ms,
        },
    })
}

impl Error {
    /// Why a table was not made on this error, in words with no byte of a row, no path and no size of the host.
    fn cause(&self) -> (FailedWhy, String) {
        match self {
            Error::Store(error) => error.why_failed(),
            Error::Json(_) => (
                FailedWhy::Other,
                "a row or a position of the job could not be read".to_owned(),
            ),
            // The other ones are words of ours, with names of tables and numbers of months.
            error => (FailedWhy::Other, error.to_string()),
        }
    }
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used)]

    use super::*;

    fn noted(since_ms: i64, tried_ms: i64) -> Failure {
        Failure {
            since_ms,
            tries: 2,
            tried_ms,
            why: FailedWhy::Memory,
            reason: format!("reason of {tried_ms}"),
            waits_for: None,
            next_ms: None,
        }
    }

    fn of(table: &str, pieces: &[(Piece, Failure)]) -> Standing {
        let pieces = pieces
            .iter()
            .map(|(piece, noted)| (piece.key().to_owned(), noted.clone()));
        of_pieces(table.to_owned(), &pieces.collect()).unwrap()
    }

    // Property: the failure of a table is that of all its pieces: since the first one, with the reason and the job of the
    // last try. Source of truth: the times written here.
    #[test]
    fn a_table_with_two_failures() {
        let two = [(Piece::Day, noted(10, 50)), (Piece::Rebuild, noted(20, 60))];
        let Standing { job, table } = of("current", &two);
        assert_eq!(job, "tables");
        assert_eq!((table.since_ms, table.tried_ms), (10, 60));
        assert_eq!(table.reason, "reason of 60");
    }

    // Property: the ranking waits for a table that it reads and that failed, with its reason; it waits for no other one,
    // and with a failure of its own it has that. Source of truth: the tables that a run of the ranking reads.
    #[test]
    fn the_ranking_waits_for_its_tables() {
        let day = |table| of(table, &[(Piece::Day, noted(1, 1))]);
        let all = with_ranking(vec![day("list_span"), day("current")]);
        let [.., last] = &all[..] else { panic!() };
        assert_eq!(all.len(), 3);
        assert_eq!(last.table.table, graph::RANK);
        assert_eq!(last.table.waits_for.as_deref(), Some("list_span"));
        assert_eq!(last.table.reason, "reason of 1");
        assert_eq!(with_ranking(vec![day("current")]).len(), 1);
        let own = of(graph::RANK, &[(Piece::Run, noted(1, 1))]);
        assert_eq!(with_ranking(vec![own, day("list_span")]).len(), 2);
    }
}
