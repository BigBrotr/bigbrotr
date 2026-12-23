//! The lists of the authors over time (docs/spec/statistics.md#lists): `list_span` for the kinds 3 and 10000, and
//! `write_relay_span` for kind 10002. A day reads every version of the authors with a new one, and writes what these
//! changed; a rebuild reads every author. The authors go in parts of the order of the `events` key.

use std::collections::HashSet;

use bigbrotr_core::url::canonical;
use clickhouse::Row;
use serde::{Deserialize, Serialize};
use serde_json::Value;

use super::step::insert;
use crate::Error;
use crate::stats::run::place::{self, Target};
use crate::stats::run::{self, Cut, Job, Session, Statement, halves, in_parts, is_over_memory};
use crate::stats::sql;

/// The versions of the lists of a step, in both states.
const VERSIONS: &str = "list_versions";

/// A part of the step of `write_relay_span` has this many times fewer rows than one of a statement that stays in the
/// engine: its rows come to the process, for the URL rules.
const TO_THE_PROCESS: u64 = 16;

/// The authors `p` to `q`, both in it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct Part {
    p: [u8; 32],
    q: [u8; 32],
}

impl Part {
    fn bounds(self) -> Vec<(&'static str, Value)> {
        vec![
            ("p", hex::encode(self.p).into()),
            ("q", hex::encode(self.q).into()),
        ]
    }
}

/// The authors in parts of at most `k` rows, from the rows by the first byte of their keys, in the order of the bytes.
/// A byte above `k` is a part of its own. The parts hold every author.
fn parts(weights: &[(u8, u64)], k: u64) -> Vec<Part> {
    let mut parts = Vec::new();
    let mut open = Part {
        p: [0; 32],
        q: [0xff; 32],
    };
    let mut sum = 0_u64;
    for &(byte, n) in weights {
        if sum > 0 && sum.saturating_add(n) > k {
            let mut last = [0xff; 32];
            last[0] = byte - 1;
            parts.push(Part { q: last, ..open });
            open.p[0] = byte;
            sum = 0;
        }
        sum = sum.saturating_add(n);
    }
    parts.push(open);
    parts
}

/// The lists that one fill reads: those of the kinds `kinds` up to the insert day `d2`, of the authors with a new
/// version in `day_new`, or from the insert day 0 on of every author.
struct Lists<'a> {
    job: Job<'a>,
    session: &'a Session,
    params: Vec<(&'static str, Value)>,
}

impl<'a> Lists<'a> {
    fn new(job: Job<'a>, session: &'a Session, kinds: &[u16], (d1, d2): (u16, u16)) -> Lists<'a> {
        let params = vec![
            ("kinds", kinds.into()),
            ("d1", d1.into()),
            ("d2", d2.into()),
            ("every", (d1 == 0).into()),
        ];
        Lists {
            job,
            session,
            params,
        }
    }

    /// The parts of at most `k` rows, a row for each version and each tag.
    async fn parts(&self, k: u64) -> Result<Vec<Part>, Error> {
        const FILE: &str = "list_weights";
        let weights: Vec<(u8, u64)> =
            run::rows(self.job, sql::load(FILE)?, &self.params, FILE).await?;
        Ok(if weights.is_empty() {
            Vec::new()
        } else {
            parts(&weights, k)
        })
    }

    /// `part` in two, between the lowest and the highest of its authors; none: it is one author.
    async fn cut(&self, part: Part) -> Result<Vec<Part>, Error> {
        const FILE: &str = "list_ends";
        let params = [&self.params[..], &part.bounds()].concat();
        let halves = halves(self.job, FILE, &params).await?;
        Ok(halves.map_or_else(Vec::new, |(q, p)| {
            vec![Part { q, ..part }, Part { p, ..part }]
        }))
    }

    /// Sends the file `file`, which fills `<table>_slice` of `target`, for each of `parts`, and for the halves of one
    /// that does not fit.
    async fn send(&self, file: &str, target: Target, parts: &[Part]) -> Result<(), Error> {
        let statement = Statement {
            target,
            sql: sql::load(file)?,
            params: &self.params,
        };
        for &part in parts {
            let cut = |part| -> Cut<'_, Part> { Box::pin(self.cut(part)) };
            in_parts(self.job, self.session, statement, part, Part::bounds, cut).await?;
        }
        Ok(())
    }

    /// Makes `list_versions` new, with the versions of `parts`.
    async fn versions(&self, parts: &[Part]) -> Result<(), Error> {
        self.session.prove().await?;
        place::renew(self.job.store, VERSIONS).await?;
        self.send(VERSIONS, Target::Working(VERSIONS), parts).await
    }
}

/// Fills `list_span_next` with the spans that the insert days `days` changed, or with every span from the insert day 0
/// on.
pub(super) async fn spans(
    job: Job<'_>,
    session: &Session,
    kinds: &[u16],
    days: (u16, u16),
    k: u64,
) -> Result<(), Error> {
    const TABLE: &str = "list_span";
    let lists = Lists::new(job, session, kinds, days);
    let parts = lists.parts(k).await?;
    lists.versions(&parts).await?;
    lists.send(TABLE, Target::Next(TABLE), &parts).await?;
    place::renew(job.store, VERSIONS).await
}

/// One row of `write_relay_span.sql`: a version, or one of its relays.
#[derive(Row, Serialize, Deserialize, PartialEq, Eq, PartialOrd, Ord)]
struct Written {
    author: String,
    /// `''`: the row of the version itself.
    url: String,
    marker: String,
    t_from: u64,
    t_to: u64,
    list: String,
    known: u8,
}

/// Fills `write_relay_span_next` as `spans` does, with each URL in canonical form.
pub(super) async fn relays(
    job: Job<'_>,
    session: &Session,
    days: (u16, u16),
    k: u64,
) -> Result<(), Error> {
    const FILE: &str = "write_relay_span";
    let lists = Lists::new(job, session, &[10_002], days);
    let mut parts = lists.parts((k / TO_THE_PROCESS).max(1)).await?;
    lists.versions(&parts).await?;
    parts.reverse();
    while let Some(part) = parts.pop() {
        let params = [&lists.params[..], &part.bounds()].concat();
        let written: Vec<Written> = match run::rows(job, sql::load(FILE)?, &params, FILE).await {
            Ok(written) => written,
            Err(error) => {
                let halves = if is_over_memory(&error) {
                    lists.cut(part).await?
                } else {
                    Vec::new()
                };
                if halves.is_empty() {
                    return Err(error);
                }
                parts.extend(halves.into_iter().rev());
                continue;
            }
        };
        insert(
            job,
            session,
            "write_relay_span_rows",
            &canonical_rows(written),
        )
        .await?;
    }
    place::renew(job.store, VERSIONS).await
}

/// The marker of a relay whose tag has a text that is not `read` or `write`.
const OTHER: &str = "other";

/// `rows` with the URL of each one in canonical form, without the rows whose URL the rules reject and without the
/// duplicates that the forms of one URL make. A relay that a list names with no marker too has no row with `OTHER`:
/// both stand for no marker in `relay_list`.
fn canonical_rows(rows: Vec<Written>) -> Vec<Written> {
    let mut rows: Vec<Written> = rows
        .into_iter()
        .filter_map(|mut row| {
            if !row.url.is_empty() {
                row.url = canonical(&row.url).ok()?.as_str().to_owned();
            }
            Some(row)
        })
        .collect();
    rows.sort_unstable();
    rows.dedup();
    let of = |row: &Written| (row.author.clone(), row.url.clone(), row.list.clone());
    let unmarked: HashSet<_> = (rows.iter().filter(|row| row.marker.is_empty()))
        .map(of)
        .collect();
    rows.retain(|row| row.marker != OTHER || !unmarked.contains(&of(row)));
    rows
}

#[cfg(test)]
mod tests {
    use super::{Part, parts};

    // Property: the parts follow each other over every author, each with at most K rows, but a byte above K, which is
    // alone. Source of truth: the counts written here.
    #[test]
    fn parts_of_at_most_k_rows() {
        let part = |first: u8, last: u8| {
            let (mut p, mut q) = ([0; 32], [0xff; 32]);
            (p[0], q[0]) = (first, last);
            Part { p, q }
        };
        assert_eq!(parts(&[(7, 3)], 5), [part(0, 255)]);
        assert_eq!(parts(&[(0, 3), (9, 2)], 5), [part(0, 255)]);
        let weights = [(0, 3), (1, 9), (4, 1), (200, 4), (255, 1)];
        let expected = [part(0, 0), part(1, 3), part(4, 254), part(255, 255)];
        assert_eq!(parts(&weights, 5), expected);
    }
}
