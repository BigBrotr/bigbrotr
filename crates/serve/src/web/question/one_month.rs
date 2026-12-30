//! The month of a question that has a row for each relay: the relays of a year are thousands of rows, so its page is of one
//! month, the last closed one that has a number (docs/spec/web.md#stats-page, part 2). With `relay` in the request the same
//! page has the months of that relay.

use bigbrotr_core::doc::{
    ArrivalSpreadDoc, ArrivalSpreadItem, AuthorVolumeDoc, AuthorsDoc, CollectionOf,
    CollectionScope, DeletionComplianceDoc, DeletionComplianceItem, DeletionsDoc, MissingWord,
    NoHolderLeftDoc, NoHolderLeftItem, OneGroupDoc, OneGroupItem, OverlapDoc, Period,
    RelayCensusDoc, ReplicationDoc, SelectiveAbsenceDoc, SelectiveAbsenceItem, SpotChecksDoc,
    StatsDelayDoc, StatsEventsDoc, ZapsDoc,
};
use bigbrotr_query::ReadError;
use bigbrotr_query::stats::Range;

use super::newest::{Newest, Room, newest};
use super::over_time::Earlier;
use super::own::{Own, month_of, of_one};
use super::periods::State;
use super::table::Cell;
use crate::web::blocks::Choice;
use crate::web::fmt;
use crate::web::head::Visit;
use crate::web::home::{last_month, month_before, month_said};
use crate::web::html::Html;
use crate::web::{relay, state};

/// The rows of a list of relays on one page: so many fit with long names (docs/spec/web.md#speed).
pub(super) const RELAYS: u16 = 75;

/// The months that are tried for the answer, each a read: one is counted some days after its end.
const TRIES: usize = 3;
/// Those that are tried where the whole request has numbers and more rows than one page.
const MOST_TRIES: usize = 12;

/// A document that has rows for each month.
pub(super) trait ByMonth {
    fn as_of(&self) -> &str;
    fn goes_on(&self) -> bool;
    /// The months that have a number, one for each item; the first days of the periods in a document by day.
    fn months(&self) -> impl Iterator<Item = &str>;
    /// The word in the place of its numbers, also where each month of it is not recorded.
    fn silent(&self) -> Option<MissingWord>;
}

macro_rules! by_month {
    ($($doc:ident: $month:expr;)*) => {$(
        impl ByMonth for $doc {
            fn as_of(&self) -> &str {
                &self.citation.cut.as_of
            }

            fn goes_on(&self) -> bool {
                self.page.next.is_some()
            }

            fn months(&self) -> impl Iterator<Item = &str> {
                self.items.iter().flat_map(|items| items.iter()).filter_map($month)
            }

            fn silent(&self) -> Option<MissingWord> {
                let mut rows = self.items.iter().flat_map(|items| items.iter());
                let is_off = rows.next().is_some() && self.months().next().is_none();
                state::word("items", &self.missing).or(is_off.then_some(MissingWord::NotRecorded))
            }
        }
    )*};
}

by_month! {
    OverlapDoc: |item| Some(&*item.month);
    SpotChecksDoc: |item| Some(&*item.month);
    AuthorVolumeDoc: |item| Some(&*item.month);
    DeletionsDoc: |item| Some(&*item.month);
    ReplicationDoc: |item| Some(&*item.month);
    StatsDelayDoc: |item| Some(&*item.month);
    StatsEventsDoc: |item| Some(&*item.start);
    AuthorsDoc: |item| Some(&*item.start);
    ZapsDoc: |item| Some(&*item.month);
    RelayCensusDoc: |item| Some(&*item.day);
    DeletionComplianceDoc: |item| match item {
        DeletionComplianceItem::Counted(item) => Some(&*item.month),
        DeletionComplianceItem::NotRecorded(_) => None,
    };
    SelectiveAbsenceDoc: |item| match item {
        SelectiveAbsenceItem::Counted(item) => Some(&*item.month),
        SelectiveAbsenceItem::NotRecorded(_) => None,
    };
    NoHolderLeftDoc: |item| match item {
        NoHolderLeftItem::Counted(item) => Some(&*item.month),
        NoHolderLeftItem::NotRecorded(_) => None,
    };
    OneGroupDoc: |item| match item {
        OneGroupItem::Counted(item) => Some(&*item.month),
        OneGroupItem::NotRecorded(_) => None,
    };
    ArrivalSpreadDoc: |item| match item {
        ArrivalSpreadItem::Counted(item) => Some(&*item.month),
        ArrivalSpreadItem::NotRecorded(_) => None,
    };
}

/// The document of the page.
pub(super) struct Found<D> {
    /// Its month; none for that of the whole request, which has no number.
    pub month: Option<String>,
    pub doc: D,
    /// Of one relay, the document of that month where `doc` has a next page and does not go so far.
    newest: Option<D>,
    /// Of one relay, the months before those of `doc`.
    pub earlier: Option<Earlier>,
}

impl<D> Found<D> {
    /// The document that has the month of the answer.
    pub(super) fn of_answer(&self) -> &D {
        self.newest.as_ref().unwrap_or(&self.doc)
    }
}

/// The document of one month; none while the month waits for its count.
pub(super) async fn if_counted<D>(
    read: impl Future<Output = Result<D, ReadError>>,
) -> Result<Option<D>, ReadError> {
    match read.await {
        Err(ReadError::NoStatistics(_)) => Ok(None),
        doc => doc.map(Some),
    }
}

/// Both documents of one month; none while the month waits for its count. A table with a month after its end alone is then
/// counted to the last day of that month.
pub(super) async fn both_if_counted<D>(
    visit: &Visit,
    total: impl Future<Output = Result<D, ReadError>>,
    parts: impl Future<Output = Result<D, ReadError>>,
) -> Option<(Result<D, ReadError>, Result<D, ReadError>)> {
    let (total, parts) = visit.both(if_counted(total), if_counted(parts)).await;
    total.transpose().zip(parts.transpose())
}

/// The document of the month of the page. `read` gives that of a range, `true`: a range of one month. The last month that
/// ended in the days of the statistics is tried first, then those before it: a month is counted some days after its end, and
/// a relay or a kind that is not collected now can have numbers of an earlier one. The whole request can be many pages, so
/// it is read when none of the first has a number.
pub(super) async fn found<D: ByMonth, F: Future<Output = Result<D, ReadError>>>(
    visit: &Visit,
    own: &Own,
    asked: Range,
    read: impl Fn(Range, bool) -> F,
) -> Result<Found<D>, ReadError> {
    let counted_to = visit.query().counted_to(visit.budget()).await?;
    let day = counted_to.map_or(own.newest(), |day| own.newest().min(day.into()));
    let mut tried = own.last_month(&fmt::day(day));
    let mut every = None;
    for n in 0..MOST_TRIES {
        let Some((month, range)) = tried else {
            break;
        };
        if n == TRIES {
            let doc = read(asked, false).await?;
            let goes_on = doc.goes_on();
            every = Some(doc);
            if !goes_on {
                break;
            }
        }
        if let Some(doc) = if_counted(read(range, true)).await? {
            let is_closed = last_month(doc.as_of()).is_some_and(|last| month <= last);
            if is_closed && doc.months().next().is_some() {
                return Ok(Found {
                    month: Some(month),
                    doc,
                    newest: None,
                    earlier: None,
                });
            }
        }
        tried = own.month_before(&month);
    }
    let every = match every {
        Some(doc) => doc,
        None => read(asked, false).await?,
    };
    // the last one that has a number, also while it runs
    let newest = every.months().max().and_then(of_one);
    let (month, doc) = match newest {
        Some((month, range)) => (Some(month), read(range, true).await?),
        None => (None, every),
    };
    Ok(Found {
        month,
        doc,
        newest: None,
        earlier: None,
    })
}

/// The document of the months of one relay, or of one pair, and the month of its answer. `rows`: the items of a month at
/// most.
pub(super) async fn months_of<D: ByMonth, F: Future<Output = Result<D, ReadError>>>(
    own: &Own,
    asked: Range,
    rows: usize,
    read: impl Fn(Range, bool) -> F,
) -> Result<Found<D>, ReadError> {
    let Newest { doc, earlier } = newest(own, asked, Room::of_months(rows), |range| {
        read(range, false)
    })
    .await?;
    if !doc.goes_on() {
        let counted = |doc: &D| doc.months().map(str::to_owned).collect();
        let of = own.month_of_answer(doc.as_of(), (&doc, None), counted);
        let month = of.map(|(month, _)| month);
        return Ok(Found {
            month,
            doc,
            newest: None,
            earlier,
        });
    }
    let mut tried = own.last_month(doc.as_of());
    for _ in 0..TRIES {
        let Some((month, range)) = tried else {
            break;
        };
        let is_here = doc.months().any(|has| has == month);
        let alone = match is_here {
            true => None,
            false => if_counted(read(range, true)).await?,
        };
        if is_here
            || alone
                .as_ref()
                .is_some_and(|doc| doc.months().next().is_some())
        {
            return Ok(Found {
                month: Some(month),
                doc,
                newest: alone,
                earlier,
            });
        }
        tried = own.month_before(&month);
    }
    // a relay that gave nothing for months: the last month of this page
    let month = doc.months().last().map(str::to_owned);
    Ok(Found {
        month,
        doc,
        newest: None,
        earlier,
    })
}

impl Own {
    /// The last day that the numbers can have, `2026-12-08`.
    fn newest_day(&self) -> String {
        fmt::day(self.newest())
    }

    /// The last three closed months, and the one of the page where it is another. `here`: none while no number says it.
    pub(super) fn months(&self, here: Option<&str>) -> Vec<Choice> {
        let day = self.newest_day();
        let closed = last_month(&day).and_then(|month| fmt::first_of(&month));
        let closed = closed.map_or_else(Vec::new, |first| {
            [0, 1, 2]
                .map(|back| month_of(month_before(first, back)))
                .into()
        });
        let here = here.or(self.given("month"));
        let here = here
            .map(str::to_owned)
            .or_else(|| self.last_month(&day).map(|(month, _)| month));
        let other = here.clone().filter(|here| !closed.contains(here));
        let of = |month: String| Choice {
            text: month_said(&month),
            href: self.to(
                &["since", "until", "month", "cursor"],
                &[("month", &*month)],
            ),
            is_here: Some(&month) == here.as_ref(),
        };
        closed.iter().cloned().chain(other).map(of).collect()
    }

    /// Over the chart: the months of the list, or the periods of the one relay and the way back to every one.
    pub(super) fn of_relay(&self, here: Option<&str>) -> Vec<(&'static str, Vec<Choice>)> {
        let Some(url) = self.given("relay") else {
            return vec![("Month", self.months(here))];
        };
        let every = Choice {
            text: "every relay".to_owned(),
            href: self.to(&["relay", "cursor", "since", "until"], &[]),
            is_here: false,
        };
        let one = Choice {
            text: fmt::visible(url),
            href: self.to(&["cursor"], &[]),
            is_here: true,
        };
        vec![
            ("Period", self.spans(Period::Month)),
            ("Relays", vec![every, one]),
        ]
    }

    /// The relay `url` as a cell, with the way to its months. A URL whose secret path a document hides leads nowhere.
    pub(super) fn relay_cell(&self, url: &str) -> Cell {
        let without = ["since", "until", "month", "cursor", "relay", "sort"];
        relay::to(url, || self.to(&without, &[("relay", url)])).into()
    }

    /// The month `month` of the page of one relay as a cell, with the way to it.
    pub(super) fn month_cell(&self, month: &str, state: State) -> Cell {
        let href = self.to(&["since", "until", "cursor"], &[("month", month)]);
        Cell::name(&format!("{month}{}", state.words()), Some(href))
    }

    /// The month before `month`, where the request has it.
    fn month_before(&self, month: &str) -> Option<(String, Range)> {
        let first = month_before(fmt::first_of(month)?, 1);
        let since = self.given("since").and_then(fmt::first_of);
        let is_in = self.given("month").is_none() && since.is_none_or(|since| since <= first);
        is_in.then(|| of_one(&month_of(first)))?
    }

    /// The rows after those of this page.
    pub(super) fn next_of(&self, month: Option<&str>, next: Option<&str>) -> Option<String> {
        let next = next?;
        Some(match month {
            // the month of a page that names none can be another one tomorrow
            Some(month) => self.to(&["since", "until"], &[("month", month), ("cursor", next)]),
            None => self.to(&[], &[("cursor", next)]),
        })
    }
}

/// The row of a month that is not recorded, in a table of so many columns.
pub(super) fn not_recorded(month: &str, columns: usize) -> Vec<Cell> {
    let words = state::unknown(MissingWord::NotRecorded.label());
    let mut cells = vec![Cell::name(month, None), words.into()];
    cells.resize_with(columns, || Cell::from(Html::default()));
    cells
}

/// The relays that the numbers are among, where a list says which ones this installation collects
/// (docs/spec/web.md#states, "A relay list in place of the registry").
pub(super) fn of_list(scope: &CollectionScope) -> Option<Html> {
    // an installation with imported data alone has an empty list, and its numbers are among no list
    let is_list = |relays: &_| *relays > 0 && scope.scope == CollectionOf::List;
    let relays = scope.relays.filter(is_list)?;
    let relays = fmt::counted(relays, "relay");
    Some(fmt::said(&format!(
        "Of the {relays} this installation collects"
    )))
}
