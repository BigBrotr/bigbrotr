//! The files of the follow graph for graph tools (docs/spec/data.md#export): the edges, and the newest converged run of
//! the ranking with its keys. They are of the whole installation and whole in each folder, whatever the filter and
//! `--after`: a list of a later day changes the spans of the days before it.

use clickhouse::Row;
use serde::Deserialize;

use super::rows::{Key, Select, Source};
use crate::io::folder::GRAPH;
use crate::io::time::date;
use crate::io::{Error, Stop};
use crate::stats::run::{self, Job};

/// The sources, in the order of `GRAPH`.
const SOURCES: [Source; 4] = {
    use Key::{Bytes, Number};
    let [follows, follow_span, rank, rank_runs] = &GRAPH;
    [
        Source {
            table: follows,
            rows: include_str!("sql/follows.sql"),
            key: &[Bytes, Bytes],
            twice: false,
        },
        Source {
            table: follow_span,
            rows: include_str!("sql/follow_span.sql"),
            key: &[Bytes, Bytes, Number("UInt64"), Bytes],
            twice: false,
        },
        Source {
            table: rank,
            rows: include_str!("sql/rank.sql"),
            key: &[Number("UInt32")],
            twice: false,
        },
        Source {
            table: rank_runs,
            rows: include_str!("sql/rank_runs.sql"),
            key: &[Number("UInt32")],
            twice: false,
        },
    ]
};

/// What the installation has of the graph at a cut.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Row, Deserialize)]
struct Found {
    lists: Lists,
    has_lists: u64,
    /// 0: no run converged.
    run: u32,
    last_run: u32,
}

/// The table of the follow lists: its last insert day, its rebuilds so far, and whether it is whole.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Deserialize)]
#[serde(from = "(u16, u32, u64)")]
struct Lists {
    day: u16,
    rebuilds: u32,
    is_ok: bool,
}

impl From<(u16, u32, u64)> for Lists {
    fn from((day, rebuilds, ok): (u16, u32, u64)) -> Lists {
        let is_ok = ok > 0;
        Lists {
            day,
            rebuilds,
            is_ok,
        }
    }
}

/// The graph files of one export.
#[derive(Clone, Debug)]
pub(super) struct Graph {
    found: Found,
    select: Select,
    /// The installation ranks.
    ranks: bool,
}

impl Graph {
    /// What the folder of the cut `as_of` holds; `ranks`: `[rank] seeds` holds a key.
    pub(super) async fn at(
        job: Job<'_>,
        as_of: u16,
        public: bool,
        ranks: bool,
    ) -> Result<Graph, Error> {
        let found = found(job, as_of).await?;
        let select = Select {
            kinds: Vec::new(),
            from: 0,
            to: u64::MAX,
            relay: 0,
            first_ins: 0,
            as_of,
            public,
            own: vec![
                ("run", found.run.into()),
                ("last_run", found.last_run.into()),
            ],
        };
        Ok(Graph {
            found,
            select,
            ranks,
        })
    }

    /// The tables that the installation can fill, each with what its files hold.
    pub(super) fn sources(&self) -> impl Iterator<Item = (&'static Source, &Select)> {
        const ALL: &[Source; 4] = &SOURCES;
        let [follows, follow_span, rank, rank_runs] = ALL;
        let edges = [follows, follow_span].into_iter();
        let edges = edges.filter(|_| self.found.has_lists > 0 && self.ahead().is_none());
        let ranks = [rank, rank_runs].into_iter();
        let ranks = ranks.filter(|_| self.ranks && self.found.run > 0);
        edges.chain(ranks).map(|source| (source, &self.select))
    }

    /// The day of the follow lists when it is not the cut: the statistics of a later day have begun, or a rebuild
    /// runs. The spans of the cut are nowhere then.
    pub(super) fn ahead(&self) -> Option<String> {
        let lists = self.found.lists;
        let is_there = self.found.has_lists > 0;
        let is_of_the_cut = lists.day == self.select.as_of && lists.is_ok;
        (is_there && !is_of_the_cut).then(|| date(lists.day.into()))
    }

    /// Stops the export when the follow lists moved on since the plan: a file could hold a part of two days.
    pub(super) async fn is_unchanged(&self, job: Job<'_>) -> Result<(), Stop> {
        let now = found(job, self.select.as_of).await?;
        if self.found.has_lists == 0 || self.ahead().is_some() || now.lists == self.found.lists {
            return Ok(());
        }
        Err(Stop::Text(
            "the statistics of the follow lists were written while export read them, so its files could hold a part of \
             two versions"
                .to_owned(),
        ))
    }
}

async fn found(job: Job<'_>, as_of: u16) -> Result<Found, Error> {
    let sql = include_str!("sql/graph.sql");
    let found: Vec<Found> = run::rows(job, sql, &[("as_of", as_of.into())], "export.graph").await?;
    found.into_iter().next().ok_or_else(|| Error::Failed {
        reason: "the engine gave no state of the follow lists".to_owned(),
        fix: "run export again".to_owned(),
    })
}
