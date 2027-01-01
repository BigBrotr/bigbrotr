//! What is saved next, what goes at the target, and what a restore loads: decided from the names of the copies, with no
//! engine and no target.
//!
//! A copy of a month of the record has its rows from before the day when it was begun; the copies of the days from that day
//! on have the rest. So everything comes back as long as each month has a whole copy and no day since it is missing, and a
//! day goes once every copy of a month is newer (`needed`). That day stands in the list of each state (`List::from`): the
//! names at the target do not tell a day that nobody needs from one that was never saved.

use std::collections::{BTreeMap, BTreeSet};

use bigbrotr_core::time::Date;

use super::Month;
use super::list::{Copy, Shelf, Stamp, What};

/// In so many nights each copy is made anew: so long a removed pubkey stays in them, and so old can the last look at a file
/// be.
const TURN: usize = 90;

/// The months and counts that are still to save on the day `today`, in this order: those that would not come back whole,
/// and then the oldest copies, until one night of `TURN` has made its share. `stored`: the months and the counts of the
/// record. `wrote`: the days before `today` on which the record got rows, but for those that the tray still has, as they
/// can be saved yet.
pub(super) fn due(
    shelf: &Shelf,
    stored: &BTreeSet<What>,
    wrote: &BTreeSet<Date>,
    today: Date,
) -> Vec<What> {
    let is_saved = |day: &Date| {
        let after = |at: Stamp, copy| copy == Copy::Whole && at.day > *day;
        shelf.newest(What::Day(*day), after).is_some()
    };
    let last_lost = wrote.iter().rev().find(|day| !is_saved(day));
    // A month that the record has no more is made anew too, so what was removed of it goes: its copy has no row then.
    let months = shelf.all().filter(|what| matches!(what, What::Month(_)));
    let all: BTreeSet<What> = stored.iter().copied().chain(months).collect();
    let (mut due, mut others) = (Vec::new(), Vec::new());
    for what in all {
        let Some(at) = shelf.whole(what) else {
            let is_damaged = shelf
                .newest(what, |_, copy| copy == Copy::Damaged)
                .is_some();
            if stored.contains(&what) || is_damaged {
                due.push(what);
            }
            continue;
        };
        if what.is_of_tray() && last_lost.is_some_and(|day| *day >= at.day) {
            due.push(what);
        } else {
            others.push((at, what));
        }
    }
    let share = (due.len() + others.len()).div_ceil(TURN);
    let made = others.iter().filter(|(at, _)| at.day >= today).count();
    others.sort_unstable();
    let rest = others.into_iter().take(share.saturating_sub(made));
    due.extend(rest.map(|(_, what)| what));
    due
}

/// The first day that a restore needs: every month was saved after the ones before it. `None` while a month has no whole
/// copy, as its rows can be in any of them: then it is the day of the state before.
pub(super) fn needed(shelf: &Shelf, stored: &BTreeSet<What>) -> Option<Date> {
    let all = stored.iter().copied().chain(shelf.all());
    let begun = all
        .filter(What::is_of_tray)
        .map(|month| shelf.whole(month).map(|at| at.day));
    begun.collect::<Option<BTreeSet<Date>>>()?.first().copied()
}

/// The copies that nobody needs any more, at the time `now`; so many `nights` can be brought back, and with `None` all of
/// them. Their days go before the next state is written, and never
/// after it, so its list is never of a day that is gone.
pub(super) fn goes(
    shelf: &Shelf,
    stored: &BTreeSet<What>,
    now: Stamp,
    nights: Option<u32>,
) -> Vec<(What, Stamp)> {
    let needed = needed(shelf, stored);
    let is_old = |(what, at, copy): &(What, Stamp, Copy)| {
        let newest = shelf.whole(*what);
        let is_replaced = newest.is_some_and(|newest| *at < newest);
        // Its writer stopped: none writes for a whole day.
        let is_left = *copy == Copy::Cut && at.day < now.day.days_ago(1);
        // One of the right time is there.
        let is_ahead = *copy == Copy::Ahead && newest.is_some();
        is_left
            || is_ahead
            || match what {
                What::State => {
                    is_replaced && nights.is_some_and(|nights| at.day < now.day.days_ago(nights))
                }
                What::Month(_) => is_replaced,
                // Joined with others to one.
                What::Count(_) => is_replaced || !stored.contains(what),
                What::Day(day) => is_replaced || needed.is_some_and(|needed| *day < needed),
            }
    };
    let copies = shelf.copies().filter(is_old);
    copies.map(|(what, at, _)| (what, at)).collect()
}

/// What a restore loads.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) struct Needs {
    /// The last day that was saved, also when its copy is damaged: no row of a later one comes back.
    pub(super) last: Date,
    /// What is not loaded yet: the counts, the months, and then every day that is there, the oldest first. A month with no
    /// copy has its rows in the days alone, and the night has taken away the days that nobody needs.
    pub(super) load: Vec<(What, Stamp)>,
    /// The days that are loaded, now or before.
    days: BTreeSet<Date>,
    /// The first day that had to be there.
    from: Date,
}

/// The night that comes back: the newest, or the newest up to the day `to`. `None`: there is none.
pub(super) fn night(shelf: &Shelf, to: Option<Date>) -> Option<Stamp> {
    shelf.newest(What::State, |at, copy| {
        copy == Copy::Whole && to.is_none_or(|to| at.day <= to)
    })
}

/// What is to load for the night `state`, after the copies of `loaded`. `from`: that of the newest state, also for an earlier
/// night. The target can change meanwhile, as the machine that saved it can still run.
pub(super) fn needs(
    shelf: &Shelf,
    state: Stamp,
    from: Date,
    loaded: &BTreeMap<What, Stamp>,
) -> Needs {
    let all: BTreeSet<What> = shelf.all().chain(loaded.keys().copied()).collect();
    let (mut load, mut days, mut from) = (Vec::new(), BTreeSet::new(), from);
    let mut last = None;
    for what in all {
        let here = loaded.get(&what).copied();
        let Some(at) = here.or_else(|| shelf.best(what)) else {
            continue;
        };
        match what {
            What::State => continue,
            // A day that went on when the state was written comes back only as it was then: later rows name relays that
            // the state does not have. One of the same second is a later one: `out::state` begins in a second of its own.
            What::Day(day) if day > state.day || day == state.day && at >= state => continue,
            What::Day(day) => {
                last = Some(day);
                // What is good of a damaged month is better than nothing. Of a day it is not: copies without their events.
                if here.is_none() && shelf.is_damaged(what, at) {
                    continue;
                }
                days.insert(day);
            }
            What::Month(_) if what.is_of_tray() => from = from.min(at.day),
            What::Month(_) | What::Count(_) => {}
        }
        if !loaded.contains_key(&what) {
            load.push((what, at));
        }
    }
    Needs {
        last: last.unwrap_or(state.day.days_ago(1)),
        load,
        days,
        from,
    }
}

/// The months of `had`, which the newest state names as saved, that have no copy any more and are not in `loaded`: somebody
/// took them from the target.
pub(super) fn gone(shelf: &Shelf, had: &[String], loaded: &BTreeMap<What, Stamp>) -> Vec<What> {
    let had = had.iter().filter_map(|name| What::named(name));
    had.filter(|what| shelf.best(*what).is_none() && !loaded.contains_key(what))
        .collect()
}

impl Needs {
    /// The days of `wrote` that should be at the target and are not: their rows come back only in the months that were saved
    /// later.
    pub(super) fn lost(&self, wrote: &BTreeSet<Date>) -> Vec<Date> {
        let days = wrote.range(self.from..).filter(|day| **day <= self.last);
        days.filter(|day| !self.days.contains(day))
            .copied()
            .collect()
    }
}

/// How many of the events the copies hold, and the time before which they hold all that was stored. `stored`: how many events
/// came on which day into which partition. `wrote`: the days on which the record got rows of any kind. `all`: its months.
/// `open`: the time of the copy of the day `today`, which is not over, and how many of its events are in it. An event that was
/// on its way at midnight is in the copy of the day after, and counts here with the day before.
pub(super) fn held(
    shelf: &Shelf,
    all: &BTreeSet<What>,
    stored: &[(u32, Date, u64)],
    wrote: &BTreeSet<Date>,
    today: Date,
    open: Option<(Stamp, u64)>,
) -> (u64, Stamp) {
    let is_over = |day: Date| {
        let after = |at: Stamp, copy| copy == Copy::Whole && at.day > day;
        shelf.newest(What::Day(day), after).is_some()
    };
    let of_month = |partition| {
        let month = Month {
            table: "events",
            partition,
        };
        shelf.whole(What::Month(month))
    };
    let (mut events, mut of_today) = (0, 0);
    for &(partition, day, n) in stored {
        if day >= today {
            of_today += n;
        } else if is_over(day) || of_month(partition).is_some_and(|at| at.day > day) {
            events += n;
        }
    }
    let begun = needed(shelf, all);
    let first = wrote.range(..today).find(|day| {
        let is_in_months = begun.is_some_and(|begun| begun > **day);
        !is_in_months && !is_over(**day)
    });
    let to = match (first, open) {
        (Some(day), _) => Stamp::begin(*day),
        (None, Some((at, _))) => at,
        (None, None) => Stamp::begin(today),
    };
    let of_today = open.map_or(0, |(_, n)| n.min(of_today));
    (events + of_today, to)
}

#[cfg(test)]
mod tests;
