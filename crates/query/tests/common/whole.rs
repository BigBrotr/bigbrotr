//! One event as a door gives it. The core has its parts, because a door with a free slot reads two of them at once: here
//! they come one after the other.

use bigbrotr_core::EventId;
use bigbrotr_core::doc::{EventDoc, EventRelaysDoc};
use bigbrotr_core::nip19::Input;
use bigbrotr_core::time::Time;
use bigbrotr_query::{Budget, EventRelayFilter, Query, ReadError};

pub(crate) trait Whole {
    /// The document of the event that `input` names.
    async fn event_doc(
        &self,
        input: &Input,
        at_ms: Option<i64>,
        budget: Budget,
    ) -> Result<EventDoc, ReadError>;

    /// The page of the relays of the event `id`.
    async fn relays_of(
        &self,
        id: &EventId,
        at: Option<Time>,
        filter: &EventRelayFilter,
        limit: u16,
        after: Option<&str>,
        budget: Budget,
    ) -> Result<EventRelaysDoc, ReadError>;
}

impl Whole for Query {
    async fn event_doc(
        &self,
        input: &Input,
        at_ms: Option<i64>,
        budget: Budget,
    ) -> Result<EventDoc, ReadError> {
        let found = self.event_found(input, at_ms, budget).await?;
        let seen = self.event_seen(&found, None).await?;
        Ok(seen.complete(self.event_marked(&found).await?).0)
    }

    async fn relays_of(
        &self,
        id: &EventId,
        at: Option<Time>,
        filter: &EventRelayFilter,
        limit: u16,
        after: Option<&str>,
        budget: Budget,
    ) -> Result<EventRelaysDoc, ReadError> {
        let found = self.event_found(&Input::Event(*id), None, budget).await?;
        self.event_relays(&found, at, filter, limit, after).await
    }
}
