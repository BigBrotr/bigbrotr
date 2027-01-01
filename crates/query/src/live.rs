//! What arrives, for the live tail of the relay: the events of each batch of the two lanes of collect that a relay serves,
//! read once when the batch has ended, and the filters that each event is held against in memory.

use std::sync::OnceLock;

use bigbrotr_core::doc::Sought;
use bigbrotr_core::filter::Filter;
use bigbrotr_core::{Event, EventId};
use bigbrotr_store::chain::{Clock, Wall};
use bigbrotr_store::locator::Locator;
pub use bigbrotr_store::writer::{Lane, Lanes};

use crate::follow::Batches;
pub use crate::follow::Came;
use crate::reader::Reader;
use crate::search::{Question, Words};
use crate::stored::Kept;
use crate::{Budget, Query, ReadError};

/// The most batches of one read: a tail that was behind takes the next ones in its next read.
const BATCHES: i64 = 64;
/// The most rows of one read.
const ROWS: usize = 500;

/// An event that arrived and that a relay serves.
#[derive(Debug)]
pub struct Arrived {
    event: Event,
    /// The JSON object of NIP-01.
    pub json: String,
    /// The text index holds events of its kind.
    is_searched: bool,
    words: OnceLock<Words>,
}

impl Arrived {
    pub fn id(&self) -> EventId {
        self.event.id
    }

    pub fn created_at(&self) -> u64 {
        self.event.created_at
    }
}

/// The events that arrived after a position, in the order of their epochs, and the position that the walk reached.
#[derive(Debug)]
pub struct Arrivals {
    pub events: Vec<Arrived>,
    pub at: Came,
    /// With these the walk has given every event that the lane stored up to this millisecond. After the last epoch it moves
    /// on with the time.
    pub whole_ms: u64,
}

/// A filter whose events are taken as they arrive.
#[derive(Debug)]
pub struct Watch {
    filter: Filter,
    words: Option<Question>,
}

impl Watch {
    /// `Err`: the `search` of `filter` has no word.
    pub fn new(filter: Filter) -> Result<Watch, ReadError> {
        let words = filter.words.as_deref().map(Question::parse).transpose()?;
        Ok(Watch { filter, words })
    }

    /// From when on its filter wants events; `None`: it does not say.
    pub fn since(&self) -> Option<u64> {
        self.filter.since
    }

    /// Whether a read of the filter would give `arrived`, whatever its `limit`.
    pub fn takes(&self, arrived: &Arrived) -> bool {
        self.filter.takes(&arrived.event)
            && self.words.as_ref().is_none_or(|question| {
                let words = arrived
                    .words
                    .get_or_init(|| Words::of(&arrived.event.content));
                arrived.is_searched && question.is_in(words)
            })
    }
}

impl Query {
    /// The last batch of `lane` now.
    pub async fn arrivals_end(&self, lane: Lane) -> Result<Came, ReadError> {
        let end = self.coordination.lock().await.last_epoch(lane).await?;
        // no batch yet: the start of the data
        Ok(end.map_or(
            Came {
                batch: 0,
                id8: [0; 8],
            },
            Came::whole,
        ))
    }

    /// The next events behind `after` that a relay serves, of the batches of `lane`; `since`: only those written then or
    /// later. Behind the last batch there is none, and `at` is `after`. A batch that another writer still fills does not end
    /// them. One that comes back as a newer version has replaced it is left out.
    pub async fn arrived(
        &self,
        lane: Lane,
        since: impl FnOnce() -> Option<u64>,
        after: Came,
        bytes: u64,
        budget: Budget,
    ) -> Result<Arrivals, ReadError> {
        let reader = Reader::new(self, Sought::Event, budget);
        // the batch of the place too: a page can end inside it
        let coordination = self.coordination.lock().await;
        let now_ms = u64::try_from(Wall.now_ms()).unwrap_or(0);
        let batches = coordination.epochs(lane, after.batch, BATCHES).await?;
        drop(coordination);
        // After the batches: a subscription that begins later and wants older events finds those of these batches in its
        // stored part, and one that began before is asked here.
        let f = Filter {
            since: since(),
            ..Filter::default()
        };
        let before = self.look(Locator::ByArrival).await?;
        before.complete()?;
        let kept = before.first_kept().unwrap_or(0);
        if after.batch < kept {
            // nothing arrived in the lane for longer than the table keeps an arrival
            return Ok(Arrivals {
                events: Vec::new(),
                at: Came {
                    batch: kept,
                    id8: [0; 8],
                },
                whole_ms: kept.saturating_sub(1),
            });
        }
        let these = Batches::These(batches.acknowledged);
        let came = Box::pin(reader.came(&f, Kept::Whole, after, &these, ROWS, bytes)).await?;
        self.missed(&before).await?;
        let mut stored: Vec<_> = came.events.into_iter().map(|(_, event)| event).collect();
        let replaced = Box::pin(reader.replaced(&stored)).await?;
        stored.retain(|event| !replaced.contains(&event.id));

        let index = self.text_index().await?;
        let mut events = Vec::with_capacity(stored.len());
        for stored in stored {
            let wrong = |detail: &str| ReadError::Row {
                view: "events",
                detail: detail.to_owned(),
            };
            let event = stored
                .event()
                .ok_or_else(|| wrong("a whole event that lacks a field"))?;
            let is_searched = index.as_ref().is_some_and(|i| i.kinds.contains(event.kind));
            let json = serde_json::to_string(&stored.signed());
            events.push(Arrived {
                event,
                json: json.map_err(|_| wrong("an event that is no JSON"))?,
                is_searched,
                words: OnceLock::new(),
            });
        }
        let whole_ms = match batches.open {
            _ if came.at != after => came.at.whole_to(),
            // a writer takes the number before it sends a row
            Some(open) => open.saturating_sub(1),
            None => now_ms,
        };
        Ok(Arrivals {
            events,
            at: came.at,
            whole_ms,
        })
    }
}
