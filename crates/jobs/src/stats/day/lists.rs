//! The lists of the authors over time (docs/spec/statistics.md#lists): `list_span` for the kinds 3 and 10000, and
//! `write_relay_span` for kind 10002. A day reads every version of the authors with a new one, and writes what these
//! changed; a rebuild reads every author. The authors go in parts of the order of the `events` key.

use bigbrotr_core::url::canonical;
use clickhouse::Row;
use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::Error;
use crate::stats::run::place::{self, Target};
use crate::stats::run::{
    self, Cut, Fill, Job, Keys, Session, Statement, fill_in_parts, halves, in_parts, through,
};
use crate::stats::sql;

/// The versions of the lists of a step, in both states.
const VERSIONS: &str = "list_versions";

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

    /// Makes `list_versions` new, with the versions of `parts`.
    async fn versions(&self, parts: &[Keys]) -> Result<(), Error> {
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

/// One row of `write_relay_span.sql`: a version, with itself or with the relays that it names.
#[derive(Row, Serialize, Deserialize)]
struct Version {
    author: String,
    t_from: u64,
    t_to: u64,
    list: String,
    known: u8,
    /// Each URL with its marker. The url `''`: the row of the version itself.
    relays: Vec<(String, String)>,
}

/// Fills `write_relay_span_next` as `spans` does, with each URL in canonical form: its rows go through the process, one
/// version at a time.
pub(super) async fn relays(
    job: Job<'_>,
    session: &Session,
    days: (u16, u16),
    k: u64,
) -> Result<(), Error> {
    const TABLE: &str = "write_relay_span";
    let lists = &Lists::new(job, session, &[10_002], days);
    let parts = lists.parts(k).await?;
    lists.versions(&parts).await?;
    for part in parts {
        let fill = |part: Keys| -> Fill<'_> {
            Box::pin(async move {
                let params = [&lists.params[..], &part.bounds()].concat();
                let rule = |version: &mut Version| canonical_relays(&mut version.relays);
                let into = "write_relay_span_rows";
                through(job, session, (TABLE, &params), rule, into).await
            })
        };
        let cut = |part| -> Cut<'_, Keys> { Box::pin(lists.cut(part)) };
        fill_in_parts(job, session, Target::Next(TABLE), part, fill, cut).await?;
    }
    place::renew(job.store, VERSIONS).await
}

/// The marker of a relay whose tag has a text that is not `read` or `write`.
const OTHER: &str = "other";

/// Puts the URL of each of the `relays` of one version in canonical form, without those that the rules reject and without
/// the duplicates that the forms of one URL make. A relay that a list names with no marker too has no row with `OTHER`:
/// both stand for no marker in `relay_list`.
fn canonical_relays(relays: &mut Vec<(String, String)>) {
    relays.retain_mut(|(url, _)| {
        url.is_empty() || canonical(url).map(|known| *url = known.as_str().to_owned()).is_ok()
    });
    relays.sort_unstable();
    // The marker '' is the first one of a URL.
    relays.dedup_by(|next, last| {
        next.0 == last.0 && (next.1 == last.1 || (last.1.is_empty() && next.1 == OTHER))
    });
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
