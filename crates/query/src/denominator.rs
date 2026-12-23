//! The denominators of the counts by month (docs/spec/api.md#denominators). `coverage::denominators` of the store
//! computes them; the functions here give them as the documents print them. Every count of a month has those of its
//! month and kind, or, when it has no kind, those of its month, `low_coverage` with them, so no reader takes a month in
//! which many relays gave no history for a month with fewer events.

use bigbrotr_core::doc::{MonthCoverage, MonthKindCoverage, Sought};
use bigbrotr_store::coverage::{self, Count};

use crate::doors::{Rest, USE_SQL, refused};
use crate::error::date;
use crate::{Query, ReadError};

/// The denominators of the counts of one answer.
#[derive(Clone, Debug, PartialEq)]
pub struct Denominators<T> {
    /// The insert day (days since 1970-01-01) that the numbers are of: the first of the cut of the answer and the last
    /// closed days of `coverage_month` and `relay_day`, which do not wait for each other; 0 while `relay_day` has none.
    /// An answer that says another day beside them gives other numbers when it is asked again.
    pub as_of: u16,
    /// One for each count, in the order of the request.
    pub of: Vec<Denominator<T>>,
}

#[derive(Clone, Debug, PartialEq)]
pub enum Denominator<T> {
    Of(T),
    /// History did not ask for the month at `as_of`, so a count of it has no denominator.
    NotAsked,
    /// The month begins after `as_of`: its denominator is not known yet.
    NotYet,
}

/// The denominators of counts with a kind, each of a month of `created_at` (YYYYMM) and a kind, at the end of the
/// insert day `cut`: at most a page of 1,000 counts. They take what is left of the request, whatever their number.
pub async fn month(
    q: &Query,
    counts: &[(u32, u16)],
    cut: u16,
    rest: Rest,
) -> Result<Denominators<MonthKindCoverage>, ReadError> {
    let counts: Vec<Count> = counts.iter().map(|&(m, kind)| (m, Some(kind))).collect();
    read(q, &counts, cut, rest, |month, kind, d| MonthKindCoverage {
        month,
        kind: kind.unwrap_or_default(),
        relays_covered: d.relays_covered,
        relays_collected: d.relays_collected,
        weighted_share: d.weighted_share,
        low_coverage: d.low_coverage,
    })
    .await
}

/// `month` for the counts with no kind (events per day, active authors, "on no other relay"): a relay covered a month
/// when it did for every kind that history asks for.
pub async fn month_kindless(
    q: &Query,
    months: &[u32],
    cut: u16,
    rest: Rest,
) -> Result<Denominators<MonthCoverage>, ReadError> {
    let counts: Vec<Count> = months.iter().map(|&m| (m, None)).collect();
    read(q, &counts, cut, rest, |month, _, d| MonthCoverage {
        month,
        relays_covered: d.relays_covered,
        relays_collected: d.relays_collected,
        weighted_share: d.weighted_share,
        low_coverage: d.low_coverage,
    })
    .await
}

/// Each of `counts` with what `print` makes of the name of its month, `YYYY-MM`, its kind and its denominators.
async fn read<T>(
    q: &Query,
    counts: &[Count],
    cut: u16,
    rest: Rest,
    print: impl Fn(String, Option<u16>, &coverage::Denominators) -> T,
) -> Result<Denominators<T>, ReadError> {
    let refused = |e| {
        refused(
            e,
            Sought::Event,
            Some(rest.budget),
            vec![USE_SQL.to_owned()],
        )
    };
    let done = "SELECT maxIf(done_ins, tbl = 'coverage_month'), maxIf(done_ins, tbl = 'relay_day') \
                FROM bigbrotr.derived_state FINAL WHERE tbl IN ('coverage_month', 'relay_day')";
    let done: Vec<(u16, u16)> = rest
        .within(q.read(done, "last days of the denominators", rest))
        .await
        .map_err(refused)?;
    let (of_coverage, of_relays) = done.first().copied().unwrap_or_default();
    // While `coverage_month` has no day the store reads the sessions, up to any cut; nothing stands in for `relay_day`.
    let of_coverage = if of_coverage == 0 { cut } else { of_coverage };
    let as_of = cut.min(of_coverage).min(of_relays);
    let found = coverage::denominators(q.door(rest), counts, as_of)
        .await
        .map_err(refused)?;
    let last = month_of(as_of);
    let of = counts
        .iter()
        .map(|&(month, kind)| match found.get(&(month, kind)) {
            Some(d) => Denominator::Of(print(month_name(month), kind, d)),
            None if (1..=12).contains(&(month % 100)) && month > last => Denominator::NotYet,
            None => Denominator::NotAsked,
        })
        .collect();
    Ok(Denominators { as_of, of })
}

/// The month (YYYYMM) of the insert day `day`.
pub(crate) fn month_of(day: u16) -> u32 {
    let digits: String = date(day.into()).split('-').take(2).collect();
    digits.parse().unwrap_or(0)
}

/// `YYYY-MM` of YYYYMM.
pub(crate) fn month_name(month: u32) -> String {
    format!("{:04}-{:02}", month / 100, month % 100)
}
