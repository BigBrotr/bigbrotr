//! The fill of the two coverage tables (docs/spec/statistics.md#coverage). A row holds all that one relay covered, so a relay
//! can have more than a statement holds, and no cut makes it smaller. Such a relay is left out and the others go on: the
//! position of the job `left:<table>` has the first insert day that it lacks, and each later step asks it again from there.

use std::collections::BTreeMap;
use std::sync::{Mutex, PoisonError};

use serde::{Deserialize, Serialize};

use super::step::Relays;
use crate::Error;
use crate::stats::failed::{self, Piece};
use crate::stats::run::place::Target;
use crate::stats::run::{self, Cut, Job, Session, Statement, in_parts};
use crate::stats::sql;

/// With more relays than these that do not fit (start value), the host is short of memory and no relay is too large: then the
/// step fails, as any other.
const MOST: usize = 16;

/// The canonical relays that were left out, each with the first insert day that it lacks.
type Left = BTreeMap<u32, u16>;

/// The position of the job `left:<table>`.
#[derive(Debug, Default, Serialize, Deserialize)]
#[serde(default)]
struct Position {
    /// Of the rows in place.
    table: Left,
    /// Of `<table>_next`, once it is filled.
    next: Left,
}

fn name_of(table: &str) -> String {
    format!("left:{table}")
}

async fn position(session: &Session, table: &str) -> Result<Position, Error> {
    let position = session.position(&name_of(table)).await?;
    let position = position.map(serde_json::from_value).transpose();
    Ok(position.map_err(Error::Json)?.unwrap_or_default())
}

async fn put(session: &Session, table: &str, position: &Position) -> Result<(), Error> {
    let position = serde_json::to_value(position).map_err(Error::Json)?;
    session.set_position(&name_of(table), &position).await
}

/// Writes the coverage of the insert days `d1` to `d2` by `file` into `<table>_next`, a slice of at most `k` sessions a
/// statement. The relays that lack earlier days get these first.
pub(super) async fn fill(
    job: Job<'_>,
    session: &Session,
    (table, file): (&'static str, &'static str),
    (d1, d2): (u16, u16),
    k: u64,
) -> Result<(), Error> {
    let asked = job.store.asked_at(d2).await?;
    let since = asked.map_or(u64::MAX, |asked| asked.since);
    // a rebuild makes every row, so no relay lacks a day before it
    let is_rebuild = d1 == 0;
    let mut filling = Filling {
        job,
        session,
        statement: Statement {
            target: Target::Next(table),
            sql: sql::load(file)?,
            params: &[("every", is_rebuild.into()), ("since", since.into())],
        },
        k,
        left: Left::new(),
    };
    let mut position = position(session, table).await?;
    for (&relay, &day) in &position.table {
        // A day from `d1` on is of a run that ended before its checkpoint: its days are those of this one.
        if day < d1 {
            filling.days((day, d1 - 1), (relay, relay)).await?;
        }
    }
    filling.days((d1, d2), (0, u32::MAX)).await?;
    position.next = filling.left;
    put(session, table, &position).await
}

/// The rows of `<table>_next` are in place: the relays that they lack are those that the table lacks, and the status says it
/// (docs/spec/statistics.md#failed). Before the checkpoint: a run that ends between the two is made again, which asks a
/// relay for the same days once more and counts nothing twice.
pub(in crate::stats) async fn settle(session: &Session, table: &str) -> Result<(), Error> {
    let mut position = position(session, table).await?;
    position.table = std::mem::take(&mut position.next);
    put(session, table, &position).await?;
    if position.table.is_empty() {
        failed::settle(session, table, Piece::Relays).await?;
    } else {
        let relays = position.table.into_keys().collect();
        failed::note(session, table, Piece::Relays, &Error::LeftOut { relays }).await;
    }
    Ok(())
}

struct Filling<'a> {
    job: Job<'a>,
    session: &'a Session,
    statement: Statement<'a>,
    k: u64,
    left: Left,
}

impl Filling<'_> {
    /// The rows of the canonical relays `lo` to `hi` for these insert days, but of those that were left out before.
    async fn days(&mut self, days: (u16, u16), (lo, hi): (u32, u32)) -> Result<(), Error> {
        for days in session_days(self.job, days, self.k).await? {
            for (lo, hi) in around(&self.left, (lo, hi)) {
                self.relays(Relays { days, lo, hi }).await?;
            }
        }
        Ok(())
    }

    /// The rows of `part`. A relay that does not fit alone for one insert day is left out from that day on, and the ones after
    /// it follow.
    async fn relays(&mut self, mut part: Relays) -> Result<(), Error> {
        let (job, session, statement) = (self.job, self.session, self.statement);
        loop {
            let too_large: Mutex<Option<TooLarge>> = Mutex::new(None);
            let of = &too_large;
            let cut = |part| -> Cut<'_, Relays> {
                Box::pin(async move {
                    let (halves, one) = cut_relays(job, part).await?;
                    if one.is_some() {
                        *of.lock().unwrap_or_else(PoisonError::into_inner) = one;
                    }
                    Ok(halves)
                })
            };
            let ran = in_parts(job, session, statement, part, Relays::bounds, cut).await;
            let Err(error) = ran else { return Ok(()) };
            let too_large = too_large
                .into_inner()
                .unwrap_or_else(PoisonError::into_inner);
            let Some(TooLarge { relay, day, hi }) = too_large else {
                return Err(error);
            };
            self.left.insert(relay, day);
            if self.left.len() > MOST {
                return Err(error);
            }
            match hi.checked_add(1).filter(|&next| next <= part.hi) {
                Some(next) => part.lo = next,
                None => return Ok(()),
            }
        }
    }
}

/// The ranges of `lo` to `hi` with no relay of `left`.
fn around(left: &Left, (lo, hi): (u32, u32)) -> Vec<(u32, u32)> {
    let mut ranges = Vec::new();
    let mut next = Some(lo);
    for &relay in left.range(lo..=hi).map(|(relay, _)| relay) {
        ranges.extend(next.filter(|&lo| lo < relay).map(|lo| (lo, relay - 1)));
        next = relay.checked_add(1);
    }
    ranges.extend(next.filter(|&lo| lo <= hi).map(|lo| (lo, hi)));
    ranges
}

/// One relay that does not fit on one insert day.
struct TooLarge {
    relay: u32,
    /// The first day of its part: the relay lacks no day before it.
    day: u16,
    /// The last relay of its part.
    hi: u32,
}

/// The two halves of `part` where it does not fit: its relays, and for one relay its insert days, between the first and the
/// last one with a session, the earlier ones first, because the rows of the later ones are made from theirs. None: there is
/// no relay, or one relay with a session on one day at most, which cannot be cut.
async fn cut_relays(job: Job<'_>, part: Relays) -> Result<(Vec<Relays>, Option<TooLarge>), Error> {
    const FILE: &str = "coverage_relays";
    let found = run::rows(job, sql::load(FILE)?, &part.bounds(), FILE).await?;
    Ok(halves(part, found.first().copied().unwrap_or_default()))
}

/// `cut_relays` at what its statement found: the relay in the middle, the last one, and the first and the last day with a
/// session. The halves have each day of `part`, also one with no session: a removal of months on it makes the row again.
fn halves(
    part: Relays,
    (middle, relay, first, last): (u32, u32, u16, u16),
) -> (Vec<Relays>, Option<TooLarge>) {
    if middle < relay {
        let lo = middle + 1;
        return (
            vec![Relays { hi: middle, ..part }, Relays { lo, ..part }],
            None,
        );
    }
    let (d1, d2) = part.days;
    if first < last {
        let middle = first.midpoint(last);
        let of = |days| Relays { days, ..part };
        return (vec![of((d1, middle)), of((middle + 1, d2))], None);
    }
    let one = (relay > 0).then_some(TooLarge {
        relay,
        day: d1,
        hi: part.hi,
    });
    (Vec::new(), one)
}

/// The ranges of the insert days `d1` to `d2`, each with at most `k` history sessions or of one day; one range when
/// there is no session.
async fn session_days(
    job: Job<'_>,
    (d1, d2): (u16, u16),
    k: u64,
) -> Result<Vec<(u16, u16)>, Error> {
    const FILE: &str = "session_days";
    let params = [("d1", d1.into()), ("d2", d2.into())];
    let days: Vec<(u16, u64)> = run::rows(job, sql::load(FILE)?, &params, FILE).await?;
    let mut ranges = Vec::new();
    let (mut first, mut sum) = (d1, 0);
    for (day, n) in days {
        if sum > 0 && sum + n > k {
            ranges.push((first, day - 1));
            (first, sum) = (day, 0);
        }
        sum += n;
    }
    ranges.push((first, d2));
    Ok(ranges)
}

#[cfg(test)]
mod tests {
    use super::*;

    // Property: the ranges hold every relay of `lo` to `hi` but those left out, each once, also at both ends of the ids.
    // Source of truth: the relays written here.
    #[test]
    fn the_others_go_on() {
        let left = |relays: &[u32]| relays.iter().map(|&relay| (relay, 7)).collect::<Left>();
        let all = (0, u32::MAX);
        assert_eq!(around(&left(&[]), all), [all]);
        assert_eq!(
            around(&left(&[5, 6, 9]), all),
            [(0, 4), (7, 8), (10, u32::MAX)]
        );
        assert_eq!(around(&left(&[0, u32::MAX]), all), [(1, u32::MAX - 1)]);
        assert_eq!(around(&left(&[5]), (5, 5)), []);
        assert_eq!(around(&left(&[5]), (6, 6)), [(6, 6)]);
    }

    // Property: the halves of a part hold each of its relays and each of its days, also the days before the first session and
    // after the last one, and a relay that cannot be cut lacks its days from the first one of the part on: a removal of months
    // can be on a day with no session. Source of truth: the parts written here; docs/spec/statistics.md#left-out.
    #[test]
    fn a_cut_leaves_out_no_day() {
        let part = Relays {
            days: (10, 20),
            lo: 5,
            hi: 9,
        };
        let cut = |found| {
            let (halves, one) = halves(part, found);
            let halves = halves.iter().map(|of| (of.days, of.lo, of.hi)).collect();
            (halves, one.map(|one| (one.relay, one.day, one.hi)))
        };
        let of = |halves: &[((u16, u16), u32, u32)], one| (halves.to_vec(), one);
        let by_relay = [((10, 20), 5, 7), ((10, 20), 8, 9)];
        assert_eq!(cut((7, 8, 12, 15)), of(&by_relay, None));
        let by_day = [((10, 13), 5, 9), ((14, 20), 5, 9)];
        assert_eq!(cut((8, 8, 12, 15)), of(&by_day, None));
        assert_eq!(cut((8, 8, 12, 12)), of(&[], Some((8, 10, 9))));
        assert_eq!(cut((8, 8, 0, 0)), of(&[], Some((8, 10, 9))));
        assert_eq!(cut((0, 0, 0, 0)), of(&[], None));
    }
}
