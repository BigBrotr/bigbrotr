//! A chart ends at the newest period (docs/spec/web.md#stats-page). A document has its oldest period first, so the first
//! page of one that goes on has those of long ago, and leaves out the month of the answer.

use bigbrotr_core::doc::Period;
use bigbrotr_core::time::Date;
use bigbrotr_query::ReadError;
use bigbrotr_query::stats::Range;

use super::one_month::ByMonth;
use super::over_time::{Earlier, MOST_DAYS, MOST_MONTHS};
use super::own::{Own, start_of, word};
use crate::web::fmt;

/// The reads of the newest periods, each of half as many as the one before, or of those that its page had.
const TRIES: usize = 3;

/// What the document of a chart has room for.
#[derive(Clone, Copy)]
pub(super) struct Room {
    pub period: Period,
    /// The items of one period at most.
    pub rows: usize,
    /// Those of one page of the document.
    pub page: u16,
}

impl Room {
    /// Of a document by month with the longest page.
    pub(super) fn of_months(rows: usize) -> Room {
        Room {
            period: Period::Month,
            rows,
            page: crate::web::home::all().limit,
        }
    }

    /// The periods that a page of the document has whole, and a chart has a place for.
    fn periods(self) -> usize {
        let most = match self.period {
            Period::Month => MOST_MONTHS,
            Period::Day | Period::Week => MOST_DAYS,
        };
        let of_page = usize::from(self.page) / self.rows.max(1);
        of_page.clamp(1, usize::from(most))
    }
}

/// The document of the chart of a page.
pub(super) struct Newest<D> {
    pub doc: D,
    /// The periods that it leaves out, all of them before its first one.
    pub earlier: Option<Earlier>,
}

/// The periods of `asked`. Where one page of the document does not have them all, the newest ones that it has room for, if
/// one of them has a number. A reader who asks for fewer rows, or for the page after a cursor, walks the document
/// from its first period on.
pub(super) async fn newest<D: ByMonth, F: Future<Output = Result<D, ReadError>>>(
    own: &Own,
    asked: Range,
    room: Room,
    read: impl Fn(Range) -> F,
) -> Result<Newest<D>, ReadError> {
    let doc = read(asked).await?;
    let is_walk = own.address.has("cursor") || own.limit(room.page) < room.page;
    if !doc.goes_on() || is_walk {
        return Ok(Newest { doc, earlier: None });
    }
    let counted_to = Date::parse_day(doc.as_of()).and_then(|day| u16::try_from(day.days()).ok());
    let mut most = room.periods();
    let mut found = None;
    let mut reads = 0;
    while reads < TRIES {
        let Some((start, range)) = own.newest_periods(asked, (room.period, most), counted_to)
        else {
            if most == 1 {
                break;
            }
            // the request has no more periods than that
            most = most.div_ceil(2);
            continue;
        };
        reads += 1;
        let late = read(range).await?;
        if late.months().next().is_none() {
            // an archive that ends long ago: its first page says more than a chart with no column
            break;
        }
        // a page can end before its rows do: one of the pairs of two relays has a year at most
        let is_whole = !late.goes_on() || most == 1;
        let mut held: Vec<&str> = late.months().collect();
        held.dedup();
        let next = most.div_ceil(2).min(held.len());
        found = Some((late, start, most));
        if is_whole {
            break;
        }
        most = next;
    }
    let Some((late, start, most)) = found else {
        return Ok(Newest { doc, earlier: None });
    };
    let name = |start: i64| match (room.period, fmt::civil(start)) {
        (Period::Month, (year, month, _)) => fmt::month_said(year, month),
        (Period::Day | Period::Week, _) => fmt::day_said(start),
    };
    let first = doc.months().next().and_then(fmt::first_of);
    let earlier = Earlier {
        most: fmt::counted(most, word(room.period)),
        first: first.map(name),
        until: start_of(room.period, start - 1),
        from: Some(start_of(room.period, start)),
    };
    Ok(Newest {
        doc: late,
        earlier: Some(earlier),
    })
}
