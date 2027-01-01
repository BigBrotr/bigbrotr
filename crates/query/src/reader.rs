//! What each question to the record for a place shares: the statements in the time of one request, and the pages of the lists
//! of an answer.

use bigbrotr_core::doc::{ProblemField, Sought};
use bigbrotr_pages::list::List;
use bigbrotr_pages::shape::{Count, Counts, Thing, Value};
use bigbrotr_store::lookup::LookupError;
use clickhouse::{RowOwned, RowRead};

use crate::doors::{Rest, USE_SQL, refused};
use crate::error::invalid;
use crate::{Budget, Query, ReadError};

/// The record, for the time that is left of one request about `what`.
#[derive(Clone, Copy)]
pub(crate) struct Reader<'q> {
    pub(crate) query: &'q Query,
    pub(crate) rest: Rest,
    what: Sought,
}

impl<'q> Reader<'q> {
    pub(crate) fn new(query: &'q Query, what: Sought, budget: Budget) -> Reader<'q> {
        Reader::within(query, what, Rest::of(budget))
    }

    pub(crate) fn within(query: &'q Query, what: Sought, rest: Rest) -> Reader<'q> {
        Reader { query, rest, what }
    }

    /// What `reads` gives in a share of the time that is left. A fault takes no other part with it.
    pub(crate) async fn part<T, F>(self, reads: impl FnOnce(Reader<'q>) -> F) -> Option<T>
    where
        F: Future<Output = Result<T, ReadError>>,
    {
        let read = self
            .rest
            .extra(async |rest| reads(Reader { rest, ..self }).await);
        match read.await {
            Ok(read) => read.ok(),
            Err(error) => {
                tracing::warn!(%error, "a part of an answer is not read; the answer says so");
                None
            }
        }
    }

    pub(crate) async fn rows<T: RowOwned + RowRead>(
        self,
        what: &str,
        sql: &str,
    ) -> Result<Vec<T>, ReadError> {
        let rows = self.query.read(sql, what, self.rest).await;
        rows.map_err(|e| self.refused(e))
    }

    /// A read of PostgreSQL.
    pub(crate) async fn registry<T>(
        self,
        read: impl Future<Output = Result<T, bigbrotr_store::Error>>,
    ) -> Result<T, ReadError> {
        let read = async { read.await.map_err(LookupError::Store) };
        let read = self.rest.within(read).await;
        read.map_err(|e| self.refused(e))
    }

    pub(crate) fn refused(self, e: LookupError) -> ReadError {
        let fix = vec![USE_SQL.to_owned()];
        refused(e, self.what, Some(self.rest.budget), fix)
    }
}

/// Which rows of its lists a reader gets.
#[derive(Clone, Debug)]
pub(crate) struct Pages {
    after: Option<(String, usize)>,
    limit: usize,
}

impl Pages {
    /// `after`: the `next` of one of `lists`, its name and the number of the rows before: `checks-50`.
    pub(crate) fn of(after: Option<&str>, limit: u16, lists: &[&str]) -> Result<Pages, ReadError> {
        let place = |after: &str| {
            let (list, n) = after.rsplit_once('-')?;
            let n: u32 = n.parse().ok()?;
            lists
                .contains(&list)
                .then_some((list.to_owned(), usize::try_from(n).ok()?))
        };
        let after = after.map(|after| {
            let reason = "it is no `next` of a list of this answer".to_owned();
            place(after).ok_or_else(|| invalid(vec![ProblemField::new("after", reason)]))
        });
        Ok(Pages {
            after: after.transpose()?,
            limit: limit.max(1).into(),
        })
    }

    /// The rows of `list` before the ones that this reader gets, and how many these are.
    pub(crate) fn part(&self, list: &str) -> (usize, usize) {
        let before = self.after.as_ref().filter(|(name, _)| name == list);
        (before.map_or(0, |(_, n)| *n), self.limit)
    }

    /// The rows of `all` that this reader gets.
    pub(crate) fn cut<T>(&self, list: &str, all: Vec<T>) -> List<T> {
        let (before, limit) = self.part(list);
        let total = all.len();
        let rows = all.into_iter().skip(before).take(limit).collect();
        self.list(list, rows, whole(total))
    }

    /// The rows of `all` that this reader gets, each with the numbers of `columns`.
    pub(crate) fn counts(
        &self,
        list: &str,
        columns: Vec<Count>,
        all: Vec<(Thing, Vec<Value>)>,
    ) -> Counts {
        let total = whole(all.len());
        let List {
            first, rows, next, ..
        } = self.cut(list, all);
        Counts {
            first,
            next,
            ..Counts::first(columns, rows, total)
        }
    }

    /// The list whose `part` is `rows`.
    pub(crate) fn list<T>(&self, list: &str, rows: Vec<T>, total: u64) -> List<T> {
        let before = whole(self.part(list).0);
        let end = before + whole(rows.len());
        List {
            approximate: false,
            total: Some(total),
            first: before + 1,
            next: (end < total && !rows.is_empty()).then(|| format!("{list}-{end}")),
            rows,
        }
    }
}

pub(crate) fn whole(n: usize) -> u64 {
    u64::try_from(n).unwrap_or(u64::MAX)
}
