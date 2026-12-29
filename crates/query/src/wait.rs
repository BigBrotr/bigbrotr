//! The time of the reads that stand beside the rows of a page, as the number of the events of its filter
//! (docs/spec/api.md#beside). They start with the rows and not after them, and the page never waits long for them.

use std::time::Duration;

use bigbrotr_core::doc::EventsDoc;
use tokio::sync::watch;
use tokio::time::Instant;

use crate::{Budget, Filter, ReadError};

/// The part of the time of a request that its page waits for a number after its rows, at most: 0.5 s of 10 s (start value).
const MOST: u32 = 20;
/// The part that a number gets after rows that took less: those of a small page are there before the engine has planned a
/// count (start value).
const LEAST: u32 = 100;

/// What the rows of one page say to the reads beside them.
pub struct Wait {
    began: Instant,
    /// The time of the request.
    budget: Duration,
    rows: watch::Sender<Rows>,
}

#[derive(Default)]
struct Rows {
    /// The filter that they are read with: with the end of the list, and from the time on that a search can read.
    filter: Option<Filter>,
    ended: Option<Ended>,
}

#[derive(Clone, Copy)]
struct Ended {
    /// Up to when the reads beside them can go on.
    until: Instant,
    /// The page shows some of the events and not all.
    goes_on: bool,
}

impl Wait {
    /// Of a request that begins now.
    pub fn of(budget: Budget) -> Wait {
        Wait {
            began: Instant::now(),
            budget: budget.max_time,
            rows: watch::Sender::default(),
        }
    }

    pub(crate) fn reads(&self, filter: Filter) {
        self.rows.send_modify(|rows| rows.filter = Some(filter));
    }

    /// The page of `read`. From its end on the reads beside it have as much time as it took, inside the two bounds, and
    /// none where it is refused.
    pub(crate) async fn page(
        &self,
        read: impl Future<Output = Result<EventsDoc, ReadError>>,
    ) -> Result<EventsDoc, ReadError> {
        let page = read.await;
        self.end(page.as_ref().ok().map(|doc| {
            let shows = doc.items.as_ref().is_some_and(|items| !items.is_empty());
            shows && doc.page.next.is_some()
        }));
        page
    }

    /// The end of the rows now. `goes_on`: as in `Ended`; `None` for a page that is refused.
    fn end(&self, goes_on: Option<bool>) {
        let now = Instant::now();
        let took = now.saturating_duration_since(self.began);
        let more = took.clamp(self.budget / LEAST, self.budget / MOST);
        let ended = Ended {
            until: goes_on.map_or(now, |_| now + more),
            goes_on: goes_on.unwrap_or(false),
        };
        self.rows.send_modify(|rows| rows.ended = Some(ended));
    }

    /// The filter of the page; `None` where it reads no event.
    pub async fn filter(&self) -> Option<Filter> {
        let mut rows = self.rows.subscribe();
        let known = rows.wait_for(|rows| rows.filter.is_some() || rows.ended.is_some());
        // the sender lives as long as this
        known.await.ok()?.filter.clone()
    }

    /// Whether the page shows some of the events and not all, once it has ended.
    pub async fn goes_on(&self) -> bool {
        self.ended().await.goes_on
    }

    /// `read`, while the page can wait for it; `None`: it did not end in this time, and is dropped, which ends its
    /// statement too.
    pub async fn within<T>(&self, read: impl Future<Output = T>) -> Option<T> {
        let over = async {
            let until = self.ended().await.until;
            tokio::time::sleep_until(until).await;
        };
        tokio::select! {
            biased;
            out = read => Some(out),
            () = over => None,
        }
    }

    /// The same of a number that nobody needs where the page shows every event: it then ends with the page.
    pub async fn of_more<T>(&self, read: impl Future<Output = T>) -> Option<T> {
        let whole = async {
            if self.goes_on().await {
                std::future::pending::<()>().await;
            }
        };
        tokio::select! {
            biased;
            () = whole => None,
            out = self.within(read) => out,
        }
    }

    async fn ended(&self) -> Ended {
        let mut rows = self.rows.subscribe();
        let ended = rows.wait_for(|rows| rows.ended.is_some()).await;
        // the sender lives as long as this
        let ended = ended.ok().and_then(|rows| rows.ended);
        ended.unwrap_or(Ended {
            until: self.began,
            goes_on: false,
        })
    }
}

#[cfg(test)]
mod tests {
    use std::future::{pending, ready};
    use std::time::Duration;

    use tokio::time::{Instant, sleep};

    use super::Wait;
    use crate::Budget;

    const fn ms(ms: u64) -> Duration {
        Duration::from_millis(ms)
    }

    /// The wait of a request of 10 s whose rows took `rows` ms, after them.
    async fn after(rows: u64, goes_on: Option<bool>) -> Wait {
        let wait = Wait::of(Budget::OPERATOR);
        sleep(ms(rows)).await;
        wait.end(goes_on);
        wait
    }

    // Property: a read beside the rows that does not end gives nothing after as much time as the rows took, at least
    // 0.1 s and at most 0.5 s after them, and at once where they are refused; one that nobody needs beside a whole list
    // ends with it; one that has ended keeps its answer. Source of truth: docs/spec/api.md#beside. The clock is paused.
    #[tokio::test(start_paused = true)]
    async fn the_page_never_waits_long() {
        assert_eq!(Budget::OPERATOR.max_time, ms(10_000));
        for (rows, goes_on, more) in [
            (0, Some(true), 100),
            (300, Some(true), 300),
            (500, Some(false), 500),
            (4_000, Some(true), 500),
            (4_000, None, 0),
        ] {
            let wait = after(rows, goes_on).await;
            let from = Instant::now();
            assert_eq!(wait.within(pending::<()>()).await, None);
            assert_eq!(from.elapsed().as_millis(), more, "{rows} {goes_on:?}");
        }
        let wait = after(300, Some(false)).await;
        let from = Instant::now();
        assert_eq!(wait.of_more(pending::<()>()).await, None);
        assert_eq!(from.elapsed(), Duration::ZERO);
        assert_eq!(wait.filter().await, None);
        let wait = after(300, Some(true)).await;
        assert_eq!(wait.of_more(ready(7)).await, Some(7));
        assert!(wait.goes_on().await);
    }

    // Property: a read beside the rows runs while they do, also longer than the time that it has after them. Source of
    // truth: docs/spec/api.md#beside. The clock is paused.
    #[tokio::test(start_paused = true)]
    async fn beside_the_rows() {
        let wait = Wait::of(Budget::OPERATOR);
        let rows = async {
            sleep(ms(4_000)).await;
            wait.end(Some(true));
        };
        let number = async {
            sleep(ms(4_200)).await;
            7
        };
        let ((), n) = tokio::join!(rows, wait.of_more(number));
        assert_eq!(n, Some(7));
        assert_eq!(wait.began.elapsed(), ms(4_200));
    }
}
