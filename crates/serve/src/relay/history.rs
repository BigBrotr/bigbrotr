//! The stored events of a `REQ`: each filter goes through the core page after page, to its own `limit`, and the filters
//! are merged into one list, newest first, each event once. One page of each filter is in memory at a time.

use std::cmp::Reverse;
use std::collections::VecDeque;

use bigbrotr_core::EventId;
use bigbrotr_query::filter::MAX_LIMIT;
use bigbrotr_query::{Cursor, Filter, ServedEvent};
use tokio::time::Instant;

use super::Reader;
use super::floor_sets::Place;
use super::frame::{Hint, Reason, reason};
use crate::http::Open;

/// The most bytes of the pages that one `REQ` holds; each has one event at least (start value).
const PAGES_BYTES: u64 = 1 << 20;

pub(super) struct History {
    sources: Vec<Source>,
    /// Every filter has `limit` 0.
    asks_none: bool,
    is_admitted: bool,
    /// While a filter gets a whole floor set.
    floor_set: Option<Place>,
}

/// One filter on its way down.
struct Source {
    filter: Filter,
    /// The events that its `limit` leaves.
    left: usize,
    page: VecDeque<ServedEvent>,
    after: Option<Cursor>,
    /// It gets a whole floor set.
    is_whole: bool,
    /// The date of its first event, which is its newest.
    newest: Option<u64>,
    /// It has events behind its `limit`.
    has_more: bool,
    is_read: bool,
}

/// What one step gives.
pub(super) struct Events {
    pub(super) events: Vec<ServedEvent>,
    /// Those of them that `History::whole` does not know.
    pub(super) ids: Vec<EventId>,
    /// The place of the read among those of its address, which the answer keeps.
    pub(super) open: Option<Open>,
    /// The answer is whole.
    pub(super) end: Option<Hint>,
}

/// The place of an event in the answer.
fn order(event: &ServedEvent) -> (Reverse<u64>, EventId) {
    (Reverse(event.created_at), event.id)
}

impl Source {
    fn new(filter: Filter) -> Source {
        Source {
            left: usize::from(filter.limit),
            is_read: filter.limit == 0,
            filter,
            page: VecDeque::new(),
            after: None,
            is_whole: false,
            newest: None,
            has_more: false,
        }
    }

    /// Reads on until there is an event, or none is left: a page can be short and have a next one.
    async fn fill(&mut self, reader: &Reader, bytes: u64) -> Result<Option<Open>, Reason> {
        let mut place = None;
        while self.page.is_empty() && !self.is_read {
            // each read is a request of its address, and one `REQ` is no more than one of those at once
            drop(place.take());
            let filter = Filter {
                limit: u16::try_from(self.left).unwrap_or(u16::MAX).min(MAX_LIMIT),
                ..self.filter.clone()
            };
            let after = self.after.take();
            let read = reader.ask(async |core, budget| {
                core.served(&filter, &reader.party, after.as_ref(), bytes, budget)
                    .await
            });
            let (page, open) = read.await.map_err(|e| reason(&e))?;
            place = open;
            self.page = page.events.into();
            self.newest = self.newest.or(self.page.front().map(|e| e.created_at));
            self.left = self.left.saturating_sub(self.page.len());
            self.is_read = page.next.is_none() || self.left == 0;
            self.has_more = page.next.is_some() && self.left == 0;
            self.after = page.next;
        }
        Ok(place)
    }
}

impl History {
    pub(super) fn new(filters: Vec<Filter>) -> History {
        History {
            asks_none: filters.iter().all(|f| f.limit == 0),
            is_admitted: false,
            floor_set: None,
            sources: filters.into_iter().map(Source::new).collect(),
        }
    }

    /// The next events of the answer: those that no filter can still precede.
    pub(super) async fn step(&mut self, reader: &Reader) -> Result<Events, Reason> {
        if !self.is_admitted {
            reader.admit(self.sources.iter().map(|s| &s.filter)).await?;
            self.floor_set = self.whole_sets(reader).await?;
            // an event that is stored behind this read comes with the tail
            reader.app.relay().tail.started().await?;
            self.is_admitted = true;
        }
        let bytes = PAGES_BYTES / u64::try_from(self.sources.len()).unwrap_or(u64::MAX).max(1);
        let mut open = None;
        for source in &mut self.sources {
            if source.page.is_empty() && !source.is_read {
                drop(open.take());
                open = source.fill(reader, bytes).await?;
            }
        }
        let mut events: Vec<ServedEvent> = Vec::new();
        let mut ids = Vec::new();
        while self.sources.iter().all(|s| s.is_read || !s.page.is_empty()) {
            let heads = self.sources.iter().enumerate();
            let heads = heads.filter_map(|(i, s)| Some((order(s.page.front()?), i)));
            let Some(first) = heads.min().map(|(_, i)| i) else {
                return Ok(Events {
                    events,
                    ids,
                    open,
                    end: Some(self.hint()),
                });
            };
            let Some(event) = self.sources[first].page.pop_front() else {
                break;
            };
            for source in &mut self.sources {
                if source.page.front().is_some_and(|e| e.id == event.id) {
                    source.page.pop_front();
                }
            }
            if !self.sources[first].is_whole {
                ids.push(event.id);
            }
            events.push(event);
        }
        Ok(Events {
            events,
            ids,
            open,
            end: None,
        })
    }

    /// A filter of service keys alone gets their whole floor set when it has no `limit`: many of its events have one time,
    /// so no client can page them with `until` (docs/spec/nip85.md#serve).
    async fn whole_sets(&mut self, reader: &Reader) -> Result<Option<Place>, Reason> {
        for source in &mut self.sources {
            if source.filter.is_unlimited {
                let is_whole = reader.app.is_of_floor_set(&source.filter).await;
                source.is_whole = is_whole.map_err(|e| reason(&e))?;
                if source.is_whole {
                    source.left = usize::MAX;
                }
            }
        }
        match self.sources.iter().any(|source| source.is_whole) {
            true => reader.floor_set().await.map(Some),
            false => Ok(None),
        }
    }

    /// The end of the time of an answer that holds one of the places of the floor sets.
    pub(super) fn ends_by(&self) -> Option<Instant> {
        self.floor_set.as_ref().map(|place| place.by)
    }

    /// The filters that got a whole floor set, by their place in the `REQ`, each with the date of its newest event: an event
    /// of the filter up to that date is in the answer, or is a version that a newer one has replaced.
    pub(super) fn whole(&self) -> Vec<(usize, u64)> {
        let whole = self.sources.iter().enumerate().filter(|(_, s)| s.is_whole);
        whole.filter_map(|(i, s)| Some((i, s.newest?))).collect()
    }

    fn hint(&self) -> Hint {
        if self.asks_none {
            Hint::None
        } else if self.sources.iter().any(|s| s.has_more) {
            Hint::More
        } else {
            Hint::Finish
        }
    }
}
