//! The months of the analytics questions (docs/spec/statistics.md#v08, #zap-month): the number of a month that is not
//! recorded, or not measured, is not known, so one item stands for the month in its place among the counted ones.

use std::collections::BTreeSet;

use bigbrotr_core::doc::{
    AnalyticsError, Citation, Denominator, Items, MonthRow, NotRecorded, PageItem, params_slot,
};
use serde::Serialize;

use super::frame::Frame;
use crate::ReadError;
use crate::denominator::month_name;

/// A row of a page.
pub(super) enum Row<T> {
    Counted(T),
    /// A month with no number, YYYYMM.
    Unknown(u32),
}

impl<const N: usize> Frame<N> {
    /// The page of the rows `counted` with the months `unknown`, which have no row in it, in the order of their keys, which
    /// begin with the month, and the cursor of the next page. `counted` are the rows after the cursor, at least one more
    /// than the page when there are so many; the page holds the first `fit` of them at most.
    pub(super) fn with_unknown<T>(
        &self,
        unknown: &BTreeSet<u32>,
        counted: Vec<T>,
        fit: usize,
        key: impl Fn(&T) -> [u64; N],
    ) -> (Vec<Row<T>>, Option<String>) {
        let month = |key: &[u64; N]| key.first().copied().unwrap_or_default();
        let after = self.key.as_ref().map(month);
        let left = |m: &&u32| after.is_none_or(|after| u64::from(**m) > after);
        let mut months = unknown.iter().filter(left).peekable();
        let of_month = |m: &u32| {
            let mut key = [0; N];
            if let Some(first) = key.first_mut() {
                *first = u64::from(*m);
            }
            (key, Row::Unknown(*m))
        };
        let mut rows = Vec::new();
        let mut has_next = counted.len() > fit;
        for row in counted.into_iter().take(fit) {
            let key = key(&row);
            while let Some(m) = months.next_if(|m| u64::from(**m) < month(&key)) {
                rows.push(of_month(m));
            }
            rows.push((key, Row::Counted(row)));
        }
        // the months after a row that did not fit are of the pages after it
        if !has_next {
            rows.extend(months.map(of_month));
        }
        has_next |= rows.len() > self.limit;
        rows.truncate(self.limit);
        let next = rows.last().filter(|_| has_next);
        let next = next.map(|(key, _)| self.next(*key));
        (rows.into_iter().map(|(_, row)| row).collect(), next)
    }

    /// The citation of an answer whose numbers stand beside their denominators: it names the `params` of the answer.
    pub(super) fn citation_with(self, params: &impl Serialize) -> Result<Citation, ReadError> {
        let slot = params_slot(params).map_err(|e| ReadError::Row {
            view: "params",
            detail: e.to_string(),
        })?;
        Ok(self.citation(Denominator::Params(&slot)))
    }
}

/// The item of a month that is not recorded.
pub(super) fn not_recorded<R: MonthRow>(month: u32) -> NotRecorded<R> {
    NotRecorded::new(month_name(month))
}

/// The list of a document. An item that its type refuses is a row of the tables that breaks a rule of `view`.
pub(super) fn list<I: PageItem>(
    view: &'static str,
    items: Option<Vec<I>>,
) -> Result<Option<Items<I>>, ReadError> {
    let items = items.map(Items::try_from).transpose();
    items.map_err(broken(view))
}

/// The error of a row of `view` whose numbers do not fit together.
pub(super) fn broken(view: &'static str) -> impl Fn(AnalyticsError) -> ReadError {
    move |e| ReadError::Row {
        view,
        detail: e.to_string(),
    }
}
