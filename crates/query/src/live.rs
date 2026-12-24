//! What arrives, for the live tail of the archive relay (docs/spec/api.md#archive-relay): the walk by arrival of every
//! event that a relay serves, read once, and the filters that each event is held against in memory.

use std::sync::OnceLock;

use bigbrotr_core::doc::{EventBody, Stored};
use bigbrotr_core::{Event, EventId, Kind, PubKey};

use crate::cursor::Key;
use crate::filter::{EventSort, Filter, MAX_LIMIT};
use crate::party::Party;
use crate::plan::Plan;
use crate::search::{Question, Words};
use crate::{Budget, Query, ReadError, walk};

/// A place in the walk by arrival: every epoch up to it was read.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Position(Key);

impl Position {
    /// The number of its epoch, the millisecond of the seal.
    pub fn epoch(&self) -> u64 {
        self.0.at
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
}

/// The events that arrived after a position, in the order of their epochs, and the position that the walk reached.
#[derive(Debug)]
pub struct Arrivals {
    pub events: Vec<Arrived>,
    pub at: Position,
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
    /// The end of the walk by arrival now.
    pub async fn arrivals_end(&self) -> Result<Position, ReadError> {
        let end = self.end_of_walk().await?;
        // no epoch yet: the start of the data
        Ok(Position(end.map_or(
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

    /// The next events after `after` that a relay serves: a page of the walk of every arrival, without those that are not
    /// stored `full` and the versions that another one has replaced. At the end of the walk it has none, and `at` is
    /// `after`. A page with more than one event has at most `bytes`.
    pub async fn arrived(
        &self,
        after: Position,
        bytes: u64,
        budget: Budget,
    ) -> Result<Arrivals, ReadError> {
        let every = Filter {
            sort: EventSort::ArrivedMs,
            limit: MAX_LIMIT,
            ..Filter::default()
        };
        let reads = walk::Reads::new(self, Plan::Arrival, budget, None).of_bytes(bytes);
        let page = reads.by_arrival(&every, Some(after.0)).await?;
        let index = self.text_index().await?;
        let mut events = Vec::with_capacity(page.items.len());
        for item in page.items {
            if item.level != Stored::Full || item.marks.replaced {
                continue;
            }
            let json = walk::json(&item.event)?;
            let Some(event) = signed(&item.event) else {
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
        let at = page.next.map_or(after, Position);
        Ok(Arrivals { events, at })
    }
}
