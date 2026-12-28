//! The month of a question that has a row for each relay: the relays of a year are thousands of rows, so its page is of one
//! month, the last closed one that has a number (docs/spec/web.md#stats-page, part 2). With `relay` in the request the same
//! page has the months of that relay.

use bigbrotr_core::doc::{
    CollectionOf, CollectionScope, DeletionComplianceDoc, DeletionComplianceItem, MissingWord,
    OverlapDoc, Period, SelectiveAbsenceDoc, SelectiveAbsenceItem, SpotChecksDoc,
};
use bigbrotr_query::ReadError;
use bigbrotr_query::stats::Range;

use super::own::{Own, month_of};
use super::periods::State;
use super::table::Cell;
use crate::web::blocks::Choice;
use crate::web::fmt;
use crate::web::home::{last_month, month_before, month_said};
use crate::web::html::Html;
use crate::web::{relay, state};

/// The rows of a list of relays on one page: so many fit with long names (docs/spec/web.md#speed).
pub(super) const RELAYS: u16 = 75;

/// A document that has a row for each relay and month.
pub(super) trait ByMonth {
    fn as_of(&self) -> &str;
    fn goes_on(&self) -> bool;
    /// The months that have a number, one for each item.
    fn months(&self) -> impl Iterator<Item = &str>;
    /// The word in the place of its items.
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
                state::word("items", &self.missing)
            }
        }
    )*};
}

by_month! {
    OverlapDoc: |item| Some(&*item.month);
    SpotChecksDoc: |item| Some(&*item.month);
    DeletionComplianceDoc: |item| match item {
        DeletionComplianceItem::Counted(item) => Some(&*item.month),
        DeletionComplianceItem::NotRecorded(_) => None,
    };
    SelectiveAbsenceDoc: |item| match item {
        SelectiveAbsenceItem::Counted(item) => Some(&*item.month),
        SelectiveAbsenceItem::NotRecorded(_) => None,
    };
}

/// The document of the page.
pub(super) struct Found<D> {
    /// Its month; none for that of the whole request, which has no number.
    pub month: Option<String>,
    pub doc: D,
}

/// The document of the month of the page. `read` gives that of a range, `true`: a range of one month. The last closed
/// month is tried first: mostly it has a number, and the whole request can be many pages.
pub(super) async fn found<D: ByMonth, F: Future<Output = Result<D, ReadError>>>(
    own: &Own,
    asked: Range,
    read: impl Fn(Range, bool) -> F,
) -> Result<Found<D>, ReadError> {
    let closed = own.last_month(&own.newest_day());
    let mut tried = None;
    if let Some((month, range)) = closed {
        let doc = read(range, true).await?;
        let is_closed = last_month(doc.as_of()).is_some_and(|last| month <= last);
        // each other word is of the whole installation
        let is_silent = doc
            .silent()
            .is_some_and(|word| word != MissingWord::NotRecorded);
        if is_silent || is_closed && doc.months().next().is_some() {
            let month = Some(month);
            return Ok(Found { month, doc });
        }
        tried = Some((month, doc));
    }
    let every = read(asked, false).await?;
    let of = own.month_of_answer(every.as_of(), every.months(), every.goes_on());
    let has_one = every.goes_on() || every.months().next().is_some();
    let Some((month, range)) = of.filter(|_| has_one) else {
        return Ok(Found {
            month: None,
            doc: every,
        });
    };
    let doc = match tried {
        Some((of, doc)) if of == month => doc,
        _ => read(range, true).await?,
    };
    let month = Some(month);
    Ok(Found { month, doc })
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

    /// The document `doc` of one relay, with the month of the answer.
    pub(super) fn of_its_months<D: ByMonth>(&self, doc: D) -> Found<D> {
        let of = self.month_of_answer(doc.as_of(), doc.months(), doc.goes_on());
        let month = of.map(|(month, _)| month);
        Found { month, doc }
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
    let relays = scope.relays.filter(|_| scope.scope == CollectionOf::List)?;
    let relays = fmt::counted(relays, "relay");
    Some(fmt::said(&format!(
        "Among the {relays} that this installation collects"
    )))
}
