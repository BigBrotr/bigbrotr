//! Which month is the first that stays. The record goes by whole months, so that one month says it all: of an earlier one
//! no event is kept, whoever brings it. Two doubts keep a month: a clock that is ahead of the record, and a date that an
//! author made up.

use bigbrotr_core::keep::{Events, Keep, Since};
use bigbrotr_core::time::{Date, Partition};
use serde::{Deserialize, Serialize};

const DAY_MS: i64 = 86_400_000;
/// So long after it was said that a month goes for the size of the record, it goes: a person can still change the rule.
const SAID_MS: i64 = DAY_MS;
/// What was said longer ago counts no more: the worker did not run, or the clock was wrong.
const FORGOTTEN_MS: i64 = 7 * DAY_MS;
/// The newest months, which never go for the size.
pub(super) const NEWEST: usize = 3;
/// The part of the size that one day takes, and always one month. So the many small months at the beginning of a record go
/// together, and who floods the record with new events pushes out no more than one large month a day.
const A_DAY: u64 = 50;

/// The oldest `created_at` that is kept, and that keeps its text, as `keep_rule` has them: who writes or asks reads no
/// clock.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Floors {
    pub events: u64,
    pub text: u64,
}

impl Floors {
    /// These floors of `keep` once a time counts back from `day` (`counts_from`). `New` and a size do not move with it.
    pub fn on(self, keep: &Keep, day: Date) -> Floors {
        Floors {
            events: match keep.events {
                Events::Since(since) => since.oldest(day),
                Events::New | Events::Size(_) => self.events,
            },
            text: keep.text.oldest(day),
        }
    }
}

/// The day from which a time counts back: today, and no later than the end of the newest month that the record reached.
/// `reached`: the newest month of which an event came in while it ran or later, so no date that an author made up. Without
/// it a clock that is years ahead would empty the record, and a record that stands still would shrink to nothing.
pub fn counts_from(today: Date, reached: Option<Partition>) -> Date {
    let last = |p: Partition| Date::from_days((p.seconds().end() / 86_400).cast_signed());
    reached.map_or(today, |reached| last(reached).min(today))
}

/// The months of a record that may go for its size, by time: not its `NEWEST` ones, by the calendar and by what came in.
/// `held`: its months by time, with their bytes; `reached`: the newest ones as in `counts_from`, the newest first.
pub fn may_go<'m>(
    held: &'m [(Partition, u64)],
    reached: &[Partition],
    today: Date,
) -> &'m [(Partition, u64)] {
    let calendar = (1..NEWEST).fold(today.month_start(), |month, _| month.months_ago(1));
    let Some(third) = reached.iter().take(NEWEST).next_back() else {
        return &[];
    };
    let calendar = u64::try_from(calendar.start_ms() / 1_000).unwrap_or(0);
    let first = third.start().min(calendar);
    let old = held.iter().take_while(|(month, _)| month.start() < first);
    &held[..old.count()]
}

/// The last of the months `old` (`may_go`) that go so that a record of `used` bytes fits `size`; `None`: none has to. A
/// person who says yes to a size sees them all, so they go without a day between them.
pub fn to_fit(size: u64, used: u64, old: &[(Partition, u64)]) -> Option<Partition> {
    let (mut above, mut to) = (used.saturating_sub(size), None);
    for &(month, bytes) in old {
        if above == 0 {
            break;
        }
        (to, above) = (Some(month), above.saturating_sub(bytes));
    }
    to
}

/// That every month up to `to` goes, and when it was said.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Said {
    pub to: Partition,
    pub at_ms: i64,
}

/// What the size of the record asks for now.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Falls {
    /// It is within the size.
    Nothing,
    /// To be said, or said already: the months go at `goes_ms`.
    Later(Said),
    /// Every month up to this one goes now.
    Now(Partition),
    /// It is so many bytes above the size, and nothing that may go is left.
    Stays(u64),
}

impl Said {
    pub fn goes_ms(self) -> i64 {
        self.at_ms + SAID_MS
    }
}

/// The day on which the rule takes `month`, the oldest one that it still keeps; `None`: no time takes it.
pub fn goes_on(events: Events, month: Partition) -> Option<Date> {
    let Events::Since(Since::Months(n)) = events else {
        return None;
    };
    let after = Date::from_days((month.seconds().end() / 86_400).cast_signed()).next_month();
    after.months_ahead(n)
}

/// What a record of `used` bytes, which comes in day by day, gives up for `size` of the months `old` (`may_go`), after
/// `said`.
pub fn by_size(
    size: u64,
    used: u64,
    old: &[(Partition, u64)],
    said: Option<Said>,
    now_ms: i64,
) -> Falls {
    let above = used.saturating_sub(size);
    if above == 0 {
        return Falls::Nothing;
    }
    let Some(&(mut to, mut taken)) = old.first() else {
        return Falls::Stays(above);
    };
    for &(month, bytes) in &old[1..] {
        if taken >= above || taken.saturating_add(bytes) > size / A_DAY {
            break;
        }
        (to, taken) = (month, taken + bytes);
    }
    // What was said of months that are gone says nothing of the next ones.
    let said = said.filter(|s| {
        s.to.start() >= old[0].0.start() && (0..FORGOTTEN_MS).contains(&(now_ms - s.at_ms))
    });
    match said {
        None => Falls::Later(Said { to, at_ms: now_ms }),
        Some(said) if now_ms < said.goes_ms() => Falls::Later(said),
        // No more than was said, and no more than is needed now.
        Some(said) if said.to.start() < to.start() => Falls::Now(said.to),
        Some(_) => Falls::Now(to),
    }
}

#[cfg(test)]
mod tests;
