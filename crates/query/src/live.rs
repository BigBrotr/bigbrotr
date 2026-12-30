//! What arrives, for the live tail of the archive relay (docs/spec/api.md#archive-relay): the events of each epoch of
//! the two lanes of collect that a relay serves, read once when the epoch is acknowledged, and the filters that each
//! event is held against in memory.

use std::sync::OnceLock;

use bigbrotr_core::doc::EventBody;
use bigbrotr_core::{Event, EventId, Kind, PubKey};
use bigbrotr_store::chain::{Clock, Wall};
pub use bigbrotr_store::writer::{Lane, Lanes};

use crate::cursor::Key;
use crate::filter::Filter;
use crate::party::Party;
use crate::plan::Plan;
use crate::search::{Question, Words};
use crate::{Budget, Query, ReadError, walk};

/// The most epochs of one read: a tail that was behind takes the next ones in its next read.
const EPOCHS: i64 = 64;
/// The most rows of one read.
pub(crate) const ROWS: usize = 500;

/// A place in the epochs of a lane: each one up to it was read.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Position {
    pub(crate) key: Key,
    /// The most rows of the page after it: fewer after one that had no room for its rows.
    pub(crate) rows: usize,
}

impl Position {
    pub(crate) fn new(key: Key) -> Position {
        Position { key, rows: ROWS }
    }

    /// The number of its epoch, the millisecond of the seal.
    pub fn epoch(&self) -> u64 {
        self.key.at
    }

    /// The number up to which every epoch was read whole.
    fn whole(&self) -> u64 {
        let is_end = self.key.id == EventId([0xff; 32]);
        self.key.at.saturating_sub(u64::from(!is_end))
    }
}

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
    pub at: Position,
    /// With these the walk has given every event of the lane whose epoch was sealed up to this millisecond. After the last
    /// epoch it moves on with the time.
    pub whole_ms: u64,
}

/// A filter whose events are taken as they arrive, for the keys that were proven when it was made.
#[derive(Debug)]
pub struct Watch {
    filter: Filter,
    party: Party,
    question: Option<Question>,
}

impl Watch {
    /// `Err`: the `search` of `filter` has no word.
    pub fn new(filter: Filter, party: Party) -> Result<Watch, ReadError> {
        let question = filter.search.as_deref().map(Question::parse).transpose()?;
        Ok(Watch {
            filter,
            party,
            question,
        })
    }

    /// From when on its filter wants events; `None`: it does not say.
    pub fn since(&self) -> Option<u64> {
        self.filter.since
    }

    /// Whether a read of the filter would give `arrived`, whatever its `limit`.
    pub fn takes(&self, arrived: &Arrived) -> bool {
        self.filter.matches(&arrived.event)
            && self.party.may_read(&arrived.event)
            && self.question.as_ref().is_none_or(|question| {
                let words = arrived
                    .words
                    .get_or_init(|| Words::of(&arrived.event.content));
                arrived.is_searched && question.is_in(words)
            })
    }
}

/// The event of a body that is stored `full`; `None` for one that is not.
pub(crate) fn signed(body: &EventBody) -> Option<Event> {
    let bytes = |hex: &str| hex::decode(hex).ok()?.try_into().ok();
    Some(Event {
        id: EventId(bytes(&body.id)?),
        pubkey: PubKey(bytes(&body.pubkey)?),
        created_at: body.created_at,
        kind: Kind(body.kind),
        tags: body.tags.clone()?,
        content: body.content.clone()?,
        sig: hex::decode(body.sig.as_deref()?).ok()?.try_into().ok()?,
    })
}

impl Query {
    /// The last epoch of `lane` now.
    pub async fn arrivals_end(&self, lane: Lane) -> Result<Position, ReadError> {
        let end = self.coordination.lock().await.last_epoch(lane).await?;
        // no epoch yet: the start of the data
        Ok(Position::new(end.map_or(
            Key {
                at: 0,
                id: EventId([0; 32]),
            },
            |at| Key {
                at,
                id: EventId([0xff; 32]),
            },
        )))
    }

    /// The next events after `after` that a relay serves: a page of the arrivals of the epochs of `lane`, without those
    /// that are not stored `full` and the versions that another one has replaced; `since`: only those created then or
    /// later. After the last epoch it has none, and `at` is `after`. An epoch that another writer holds open does not end
    /// them, unlike the walk of `events`. A page with more than one event has at most `bytes`.
    pub async fn arrived(
        &self,
        lane: Lane,
        since: impl FnOnce() -> Option<u64>,
        after: Position,
        bytes: u64,
        budget: Budget,
    ) -> Result<Arrivals, ReadError> {
        // the epoch of the position too: a page can end inside it
        let coordination = self.coordination.lock().await;
        let now_ms = u64::try_from(Wall.now_ms()).unwrap_or(0);
        let epochs = coordination.epochs(lane, after.key.at, EPOCHS).await?;
        drop(coordination);
        // After the epochs: a subscription that begins later and wants older events finds those of these epochs in its
        // stored part, and one that began before is asked here.
        let since = since();
        let reads = walk::Reads::new(self, Plan::Arrival, budget, None).of_bytes(bytes);
        let (bodies, at) = match reads.tail(since, &epochs.acknowledged, after).await {
            // nothing arrived in the lane for longer than the table keeps an arrival
            Err(ReadError::ArrivalNotKept { from }) => {
                let id = EventId([0; 32]);
                (Vec::new(), Position::new(Key { at: from, id }))
            }
            page => page?,
        };
        let index = self.text_index().await?;
        let mut events = Vec::with_capacity(bodies.len());
        for body in bodies {
            let body = body.whole();
            let json = walk::json(&body)?;
            let Some(event) = signed(&body) else {
                return Err(ReadError::Row {
                    view: "events",
                    detail: "a full event that lacks a field".to_owned(),
                });
            };
            let is_searched = index.as_ref().is_some_and(|i| i.kinds.contains(event.kind));
            events.push(Arrived {
                event,
                json,
                is_searched,
                words: OnceLock::new(),
            });
        }
        let whole_ms = match epochs.open {
            _ if at != after => at.whole(),
            // a writer takes the number before it sends a row
            Some(open) => open.saturating_sub(1),
            None => now_ms,
        };
        Ok(Arrivals {
            events,
            at,
            whole_ms,
        })
    }
}
