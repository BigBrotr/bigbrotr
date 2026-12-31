//! The fill of the two coverage tables (docs/spec/statistics.md#coverage). A row holds all that one relay covered, so a relay
//! can have more than a statement holds, and no cut makes it smaller. Such a relay is left out and the others go on: the
//! position of the job `left:<table>` has the first insert day that it lacks, and each later step asks it again from there.

use std::collections::BTreeMap;

use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::Error;
use crate::stats::failed::{self, Piece};
use crate::stats::run::place::Target;
use crate::stats::run::{self, Job, Session, Statement, in_one, is_over_memory};
use crate::stats::sql;

/// With more relays than these that do not fit (start value), the host is short of memory and no relay is too large: then the
/// step fails, as any other.
const MOST: usize = 16;

/// The canonical relays that were left out, each with the first insert day that it lacks.
type Left = BTreeMap<u32, u16>;

/// A part of a statement: the canonical relays `lo` to `hi`, for the sessions of these insert days.
#[derive(Clone, Copy, Debug)]
struct Relays {
    days: (u16, u16),
    lo: u32,
    hi: u32,
}

impl Relays {
    fn bounds(self) -> Vec<(&'static str, Value)> {
        vec![
            ("d1", self.days.0.into()),
            ("d2", self.days.1.into()),
            ("lo", self.lo.into()),
            ("hi", self.hi.into()),
        ]
    }
}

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
        table,
        statement: Statement {
            target: Target::Next(table),
            sql: sql::load(file)?,
            params: &[("every", is_rebuild.into()), ("since", since.into())],
        },
        k,
        parts: Parts::default(),
    };
    let mut position = position(session, table).await?;
    for (&relay, &day) in &position.table {
        // A day from `d1` on is of a run that ended before its checkpoint: its days are those of this one.
        if day < d1 {
            filling.days((day, d1 - 1), (relay, relay)).await?;
        }
    }
    filling.days((d1, d2), (0, u32::MAX)).await?;
    position.next = filling.parts.left;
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
    table: &'static str,
    statement: Statement<'a>,
    k: u64,
    parts: Parts,
}

impl Filling<'_> {
    /// The rows of the canonical relays `lo` to `hi` for these insert days, but of those that were left out before.
    async fn days(&mut self, days: (u16, u16), (lo, hi): (u32, u32)) -> Result<(), Error> {
        for days in session_days(self.job, days, self.k).await? {
            for (lo, hi) in around(&self.parts.left, (lo, hi)) {
                self.relays(Relays { days, lo, hi }).await?;
            }
        }
        Ok(())
    }

    /// The rows of `whole`, but of the relays that `parts` leaves out.
    async fn relays(&mut self, whole: Relays) -> Result<(), Error> {
        self.parts.waiting.push(whole);
        while let Some(part) = self.parts.next() {
            let made = in_one(self.job, self.session, self.statement, &part.bounds()).await;
            let Err(error) = made else { continue };
            if !is_over_memory(&error) {
                return Err(error);
            }
            let seen = seen(self.job, self.table, part).await?;
            if !self.parts.cut(part, seen) {
                return Err(error);
            }
        }
        Ok(())
    }
}

/// The parts of a step (docs/spec/statistics.md#left-out): each relay has each of its days in one of them, which is made, or is
/// left out from a day on, or the step fails.
#[derive(Debug, Default)]
struct Parts {
    /// Not made yet. The next one is the last, so the parts of a part go in its place.
    waiting: Vec<Relays>,
    left: Left,
}

impl Parts {
    fn next(&mut self) -> Option<Relays> {
        // the rows of the later days of a relay are made from those of the days that it lacks
        let is_left = |part: &Relays| part.lo == part.hi && self.left.contains_key(&part.lo);
        while self.waiting.pop_if(|part| is_left(part)).is_some() {}
        self.waiting.pop()
    }

    /// `part` does not fit: it is cut, or its one relay is left out. Whether the step goes on.
    fn cut(&mut self, part: Relays, seen: Seen) -> bool {
        let smaller = smaller(part, seen);
        if smaller.is_empty() {
            if part.lo != part.hi || seen.last == 0 || self.left.len() == MOST {
                return false;
            }
            self.left.insert(part.lo, part.days.0);
        }
        self.waiting.extend(smaller.into_iter().rev());
        true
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

/// The relays of a part with a row or a history session, and its days with such a session, 0 with none.
#[derive(Clone, Copy, Debug, Default)]
struct Seen {
    middle: u32,
    last: u32,
    from: u16,
    to: u16,
}

async fn seen(job: Job<'_>, table: &str, part: Relays) -> Result<Seen, Error> {
    const FILE: &str = "coverage_relays";
    let next = format!("{table}_next");
    let tables = [("tbl", table.into()), ("next", next.as_str().into())];
    let params = [&part.bounds()[..], &tables].concat();
    let found = run::rows(job, sql::load(FILE)?, &params, FILE).await?;
    let (middle, last, from, to) = found.first().copied().unwrap_or_default();
    Ok(Seen {
        middle,
        last,
        from,
        to,
    })
}

/// The parts that `part` is cut into where it does not fit. Together they hold each of its relays on each of its days once,
/// whatever was `seen`, which says only where to cut: first between its relays, and one relay between its days with a
/// session, the earlier ones first, because the rows of the later ones are made from theirs. None: it cannot be cut, as one
/// relay with sessions on one day, or no relay is there.
fn smaller(part: Relays, seen: Seen) -> Vec<Relays> {
    let Relays {
        days: (d1, d2),
        lo,
        hi,
    } = part;
    if lo == hi {
        let at = seen.from.midpoint(seen.to);
        if seen.from < seen.to && (d1..d2).contains(&at) {
            return vec![
                Relays {
                    days: (d1, at),
                    ..part
                },
                Relays {
                    days: (at + 1, d2),
                    ..part
                },
            ];
        }
        return Vec::new();
    }
    // a relay that is the only one seen stands alone, between the ids before it and those after it
    let ends = if seen.middle < seen.last {
        [Some(seen.middle), None]
    } else {
        [seen.last.checked_sub(1), Some(seen.last)]
    };
    let mut parts = Vec::new();
    let mut from = lo;
    for end in ends.into_iter().flatten().filter(|_| seen.last > 0) {
        if (from..hi).contains(&end) {
            parts.push(Relays {
                lo: from,
                hi: end,
                ..part
            });
            from = end + 1;
        }
    }
    if from > lo {
        parts.push(Relays { lo: from, ..part });
    }
    parts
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
    use std::collections::BTreeSet;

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

    /// Numbers that are the same at each run (xorshift).
    struct Dice(u64);

    impl Dice {
        fn below(&mut self, n: u32) -> u32 {
            for (left, by) in [(true, 13), (false, 7), (true, 17)] {
                self.0 ^= if left { self.0 << by } else { self.0 >> by };
            }
            u32::try_from(self.0 % u64::from(n)).unwrap()
        }
    }

    fn holds(part: Relays, (relay, day): (u32, u16)) -> bool {
        (part.lo..=part.hi).contains(&relay) && (part.days.0..=part.days.1).contains(&day)
    }

    /// A step over made relays and days: how large each relay is on each day, and what the cut sees of it.
    struct World {
        size: BTreeMap<(u32, u16), u32>,
        /// With a row, in place or made by this run.
        rows: BTreeSet<u32>,
        sessions: BTreeSet<(u32, u16)>,
        limit: u32,
    }

    impl World {
        fn fits(&self, part: Relays) -> bool {
            let size = self.size.iter().filter(|(at, _)| holds(part, **at));
            size.map(|(_, n)| n).sum::<u32>() <= self.limit
        }

        fn seen(&self, part: Relays) -> Seen {
            let sessions = self.sessions.iter().filter(|at| holds(part, **at));
            let rows = self.rows.iter().copied();
            let mut relays: BTreeSet<u32> =
                rows.filter(|r| (part.lo..=part.hi).contains(r)).collect();
            relays.extend(sessions.clone().map(|(relay, _)| *relay));
            let relays = Vec::from_iter(relays);
            let days = sessions.map(|(_, day)| *day);
            Seen {
                middle: relays
                    .get(relays.len().saturating_sub(1) / 2)
                    .copied()
                    .unwrap_or(0),
                last: relays.last().copied().unwrap_or(0),
                from: days.clone().min().unwrap_or(0),
                to: days.max().unwrap_or(0),
            }
        }

        /// The parts that were made and the relays that were left out, each from a day on; `None`: the step fails whole.
        fn step(&self, whole: Relays) -> Option<(Vec<Relays>, Left)> {
            let mut made = Vec::new();
            let mut parts = Parts::default();
            parts.waiting.push(whole);
            while let Some(part) = parts.next() {
                if self.fits(part) {
                    made.push(part);
                } else if !parts.cut(part, self.seen(part)) {
                    return None;
                }
            }
            Some((made, parts.left))
        }
    }

    // Property: every relay and every day of a step stands in one part, which is made, or is one relay that is left out from
    // that day on and named, or the step fails whole. So it is also where the cut does not see each relay. Where it sees them
    // all, by a row or by a session, no step fails, whatever is on a day with no session. Source of truth: the relays and the
    // days of each made step, counted one by one; docs/spec/statistics.md#left-out.
    #[test]
    fn a_step_accounts_for_each_relay_and_day() {
        let mut dice = Dice(0x2545_f491_4f6c_dd1d);
        let (mut failed, mut left_out) = (0, 0);
        for n in 0..20_000 {
            let sees_all = n % 2 == 0;
            let lo = dice.below(3);
            let whole = Relays {
                days: (10, 10 + u16::try_from(dice.below(6)).unwrap()),
                lo,
                hi: lo + dice.below(12),
            };
            let mut world = World {
                size: BTreeMap::new(),
                rows: BTreeSet::new(),
                sessions: BTreeSet::new(),
                limit: 6 + dice.below(20),
            };
            let days = whole.days.0..=whole.days.1;
            let every = || (whole.lo..=whole.hi).flat_map(|r| days.clone().map(move |d| (r, d)));
            for at in every().filter(|(relay, _)| *relay > 0) {
                if dice.below(3) > 0 {
                    world.size.insert(at, 1 + dice.below(10));
                    // a removal of months makes a row again on a day with no session
                    match dice.below(3) {
                        0 if sees_all || dice.below(2) > 0 => drop(world.rows.insert(at.0)),
                        0 => {}
                        _ => drop(world.sessions.insert(at)),
                    }
                }
            }
            let Some((made, left)) = world.step(whole) else {
                assert!(!sees_all, "{whole:?} {:?}", world.size);
                failed += 1;
                continue;
            };
            left_out += left.len();
            for at in every() {
                let made = made.iter().filter(|part| holds(**part, at)).count();
                let is_left = left.get(&at.0).is_some_and(|&from| from <= at.1);
                assert_eq!(
                    made + usize::from(is_left),
                    1,
                    "{at:?} of {whole:?}: {left:?}"
                );
            }
        }
        assert!(failed > 100 && left_out > 100, "{failed} {left_out}");
    }

    // Property: 16 relays that do not fit are left out, and with one more the step fails whole. Source of truth: the number of
    // docs/spec/statistics.md#left-out.
    #[test]
    fn more_than_sixteen_stop_the_step() {
        let of = |n: u32| {
            let world = World {
                size: (1..=n).map(|relay| ((relay, 10), 2)).collect(),
                rows: (1..=n).collect(),
                sessions: BTreeSet::new(),
                limit: 1,
            };
            let whole = Relays {
                days: (10, 10),
                lo: 0,
                hi: u32::MAX,
            };
            world.step(whole).map(|(_, left)| left.len())
        };
        assert_eq!(of(16), Some(16));
        assert_eq!(of(17), None);
    }

    // Property: the ends of the ids and of the days are cut as any other, and nothing is cut that has one relay with a
    // session on one day, or no relay. Source of truth: the parts written here.
    #[test]
    fn the_ends_are_cut_too() {
        let cut = |(d1, d2), (lo, hi), (middle, last, from, to)| -> Vec<((u16, u16), u32, u32)> {
            let part = Relays {
                days: (d1, d2),
                lo,
                hi,
            };
            let parts = smaller(
                part,
                Seen {
                    middle,
                    last,
                    from,
                    to,
                },
            );
            parts.iter().map(|of| (of.days, of.lo, of.hi)).collect()
        };
        let d = (10, 20);
        let max = u32::MAX;
        assert_eq!(cut(d, (0, max), (7, 9, 12, 15)), [(d, 0, 7), (d, 8, max)]);
        assert_eq!(
            cut(d, (0, max), (8, 8, 12, 15)),
            [(d, 0, 7), (d, 8, 8), (d, 9, max)]
        );
        assert_eq!(cut(d, (8, max), (8, 8, 0, 0)), [(d, 8, 8), (d, 9, max)]);
        assert_eq!(
            cut(d, (0, max), (max, max, 0, 0)),
            [(d, 0, max - 1), (d, max, max)]
        );
        assert_eq!(
            cut(d, (8, 8), (8, 8, 12, 15)),
            [((10, 13), 8, 8), ((14, 20), 8, 8)]
        );
        assert_eq!(cut(d, (8, 8), (8, 8, 12, 12)), []);
        assert_eq!(cut(d, (8, 8), (8, 8, 0, 0)), []);
        assert_eq!(cut(d, (0, max), (0, 0, 0, 0)), []);
    }
}
