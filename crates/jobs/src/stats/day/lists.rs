//! The lists of the authors over time (docs/spec/statistics.md#lists): `list_span` for the kinds 3 and 10000, and
//! `write_relay_span` for kind 10002. A day reads every version of the authors with a new one, and writes what these
//! changed; a rebuild reads every author. The authors go in parts of the order of the `events` key.

use clickhouse::Row;
use serde::Deserialize;
use serde_json::Value;

use super::urls;
use crate::Error;
use crate::stats::run::place::{self, Target};
use crate::stats::run::{self, Cut, Job, Keys, Session, Statement, halves, in_parts};
use crate::stats::sql;

/// The versions of the lists of a step, in both states.
const VERSIONS: &str = "list_versions";

/// The kind of the relay lists.
pub(super) const RELAYS: &[u16] = &[10_002];

/// The authors in parts of at most `k` rows, from the rows by the first byte of their keys, in the order of the bytes.
/// A byte above `k` is a part of its own. The parts hold every author.
fn parts(weights: &[(u8, u64)], k: u64) -> Vec<Keys> {
    let mut parts = Vec::new();
    let mut open = Keys::ALL;
    let mut sum = 0_u64;
    for &(byte, n) in weights {
        if sum > 0 && sum.saturating_add(n) > k {
            let mut last = [0xff; 32];
            last[0] = byte - 1;
            parts.push(Keys { q: last, ..open });
            open.p[0] = byte;
            sum = 0;
        }
        sum = sum.saturating_add(n);
    }
    parts.push(open);
    parts
}

/// A list in the order of a cut: the row of `list_halves.sql`.
#[derive(Clone, Copy, Debug, Row, Deserialize)]
struct Version {
    created_at: u64,
    id: [u8; 32],
}

/// The lists of one statement of `write_relay_span`: those of `authors` from `first` to `last`, both in it.
#[derive(Clone, Copy, Debug)]
struct Written {
    authors: Keys,
    first: Version,
    last: Version,
}

impl Written {
    /// Every list of `authors`.
    fn of(authors: Keys) -> Written {
        let at = |created_at, byte| Version {
            created_at,
            id: [byte; 32],
        };
        Written {
            authors,
            first: at(0, 0),
            last: at(u64::MAX, 0xff),
        }
    }

    fn bounds(self) -> Vec<(&'static str, Value)> {
        let mut bounds = self.authors.bounds();
        bounds.extend([
            ("a", self.first.created_at.into()),
            ("i", hex::encode(self.first.id).into()),
            ("b", self.last.created_at.into()),
            ("j", hex::encode(self.last.id).into()),
        ]);
        bounds
    }
}

/// The spans of one statement of `list_span`: those of the keys `named` in the lists of `authors`.
#[derive(Clone, Copy, Debug)]
struct Spans {
    authors: Keys,
    named: Keys,
}

impl Spans {
    fn bounds(self) -> Vec<(&'static str, Value)> {
        let mut bounds = self.authors.bounds();
        bounds.extend([
            ("s", hex::encode(self.named.p).into()),
            ("t", hex::encode(self.named.q).into()),
        ]);
        bounds
    }
}

/// The lists that one fill reads: those of the kinds `kinds` up to the insert day `d2`, of the authors with a new
/// version in `day_new`, or from the insert day 0 on of every author.
///
/// The day of `write_relay_span` reads only its new versions in the record: those before are in the table itself, also
/// the ones of a removed month. So its rebuild finds these in `write_relay_span_next`, where it put them first.
struct Lists<'a> {
    job: Job<'a>,
    session: &'a Session,
    params: Vec<(&'static str, Value)>,
    /// The lists of every author, for a rebuild.
    every: bool,
}

impl<'a> Lists<'a> {
    fn new(job: Job<'a>, session: &'a Session, kinds: &[u16], (d1, d2): (u16, u16)) -> Lists<'a> {
        let every = d1 == 0;
        let since = if kinds == RELAYS { d1 } else { 0 };
        // A rebuild of the other lists alone has no such table.
        let from = if every && kinds == RELAYS {
            "write_relay_span_next"
        } else {
            "write_relay_span"
        };
        let params = vec![
            ("kinds", kinds.into()),
            ("d1", d1.into()),
            ("d2", d2.into()),
            ("every", every.into()),
            ("since", since.into()),
            ("from", from.into()),
        ];
        Lists {
            job,
            session,
            params,
            every,
        }
    }

    /// The parts of at most `k` rows, a row for each version and each tag.
    async fn parts(&self, k: u64) -> Result<Vec<Keys>, Error> {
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
    async fn cut(&self, part: Keys) -> Result<Vec<Keys>, Error> {
        const FILE: &str = "list_ends";
        let params = [&self.params[..], &part.bounds()].concat();
        let halves = halves(self.job, FILE, &params).await?;
        Ok(halves.map_or_else(Vec::new, |(q, p)| {
            vec![Keys { q, ..part }, Keys { p, ..part }]
        }))
    }

    /// `part` in two, between two of its authors or, for one author, between two of its lists: a stranger writes as many as
    /// they like, each as long as an event. None: it is one list.
    async fn cut_lists(&self, part: Written) -> Result<Vec<Written>, Error> {
        const FILE: &str = "list_halves";
        let authors = self.cut(part.authors).await?;
        if !authors.is_empty() {
            let of = |authors| Written { authors, ..part };
            return Ok(authors.into_iter().map(of).collect());
        }
        let ends: Vec<Version> =
            run::rows(self.job, sql::load(FILE)?, &part.bounds(), FILE).await?;
        Ok(match ends[..] {
            [last, first] => vec![Written { last, ..part }, Written { first, ..part }],
            _ => Vec::new(),
        })
    }

    /// Fills `write_relay_span_slice` for each of `parts`, and for the halves of one that does not fit.
    async fn write(&self, target: Target, parts: &[Keys]) -> Result<(), Error> {
        let statement = Statement {
            target,
            sql: sql::load("write_relay_span")?,
            params: &self.params,
        };
        for &authors in parts {
            let cut = |part| -> Cut<'_, Written> { Box::pin(self.cut_lists(part)) };
            let whole = Written::of(authors);
            in_parts(
                self.job,
                self.session,
                statement,
                whole,
                Written::bounds,
                cut,
            )
            .await?;
        }
        Ok(())
    }

    /// Fills `list_span_slice` for each of `parts`, and for the halves of one that does not fit: between two of its authors
    /// or, for one author, between two of the keys that the lists name. A span is of one key, so no half cuts one.
    async fn write_spans(&self, target: Target, parts: &[Keys]) -> Result<(), Error> {
        let statement = Statement {
            target,
            sql: sql::load("list_span")?,
            params: &self.params,
        };
        for &authors in parts {
            let cut = |part: Spans| -> Cut<'_, Spans> {
                Box::pin(async move {
                    let authors = self.cut(part.authors).await?;
                    if !authors.is_empty() {
                        let of = |authors| Spans { authors, ..part };
                        return Ok(authors.into_iter().map(of).collect());
                    }
                    let of = |named| Spans { named, ..part };
                    Ok(part.named.halves().into_iter().map(of).collect())
                })
            };
            let whole = Spans {
                authors,
                named: Keys::ALL,
            };
            in_parts(self.job, self.session, statement, whole, Spans::bounds, cut).await?;
        }
        Ok(())
    }

    /// Sends the file `file`, which fills `<table>_slice` of `target`, for each of `parts`, and for the halves of one
    /// that does not fit.
    async fn send(&self, file: &str, target: Target, parts: &[Keys]) -> Result<(), Error> {
        let statement = Statement {
            target,
            sql: sql::load(file)?,
            params: &self.params,
        };
        for &part in parts {
            let cut = |part| -> Cut<'_, Keys> { Box::pin(self.cut(part)) };
            in_parts(self.job, self.session, statement, part, Keys::bounds, cut).await?;
        }
        Ok(())
    }

    /// Makes `list_versions` new, with the versions of `parts`. Only a rebuild asks the record which of them competed,
    /// and `list_early_part` holds the few events for which it has to.
    async fn versions(&self, parts: &[Keys]) -> Result<(), Error> {
        const EARLY: &str = "list_early";
        const FORM: &str =
            "(created_at UInt64, id FixedString(32)) ENGINE = MergeTree ORDER BY (created_at, id)";
        self.session.prove().await?;
        place::renew(self.job.store, VERSIONS).await?;
        place::part(self.job.store, EARLY, FORM).await?;
        if self.every {
            let sql = sql::load(EARLY)?;
            run::statement(self.job, self.session, sql, &self.params, EARLY).await?;
        }
        self.send(VERSIONS, Target::Working(VERSIONS), parts)
            .await?;
        place::drop_part(self.job.store, EARLY).await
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
    // A key that a list names is a group of its own, of twice the bytes that K counts for a row: at K the statement writes
    // to the disk.
    let parts = lists.parts((k / 2).max(1)).await?;
    lists.versions(&parts).await?;
    lists.write_spans(Target::Next(TABLE), &parts).await?;
    place::renew(job.store, VERSIONS).await
}

/// Fills `write_relay_span_next` as `spans` does, with each URL in canonical form.
pub(super) async fn relays(
    job: Job<'_>,
    session: &Session,
    days: (u16, u16),
    k: u64,
) -> Result<(), Error> {
    const TABLE: &str = "write_relay_span";
    let lists = Lists::new(job, session, RELAYS, days);
    let parts = lists.parts(k).await?;
    lists.versions(&parts).await?;
    urls::renew(job, session).await?;
    (lists.send("write_relay_span_urls", urls::URLS, &parts)).await?;
    urls::forms(job, session).await?;
    lists.write(Target::Next(TABLE), &parts).await?;
    urls::drop_urls(job).await?;
    place::renew(job.store, VERSIONS).await
}

#[cfg(test)]
mod tests {
    use super::{Keys, parts};

    // Property: the parts follow each other over every author, each with at most K rows, but a byte above K, which is
    // alone. Source of truth: the counts written here.
    #[test]
    fn parts_of_at_most_k_rows() {
        let part = |first: u8, last: u8| {
            let (mut p, mut q) = ([0; 32], [0xff; 32]);
            (p[0], q[0]) = (first, last);
            Keys { p, q }
        };
        assert_eq!(parts(&[(7, 3)], 5), [part(0, 255)]);
        assert_eq!(parts(&[(0, 3), (9, 2)], 5), [part(0, 255)]);
        let weights = [(0, 3), (1, 9), (4, 1), (200, 4), (255, 1)];
        let expected = [part(0, 0), part(1, 3), part(4, 254), part(255, 255)];
        assert_eq!(parts(&weights, 5), expected);
    }
}
