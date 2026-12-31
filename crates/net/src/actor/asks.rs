//! The filter of the history of one relay: what the policy says, or a list of the known kinds on a relay that refuses a
//! filter with no kinds. The probe finds which one the relay takes,
//! and every history request has it until the next probe.

use std::sync::Arc;

use bigbrotr_core::Kind;
use bigbrotr_core::policy::{EPHEMERAL, Kinds, LiveLists};
use tokio::sync::watch;

use super::Part;
use super::status::ReqFilter;

/// The filter that the relay takes now, and the lists that it can name.
pub(super) struct HistoryFilter {
    now: watch::Sender<ReqFilter>,
    /// The kinds of the policy (`Kinds::history`).
    own: Arc<Kinds>,
    lists: Option<watch::Receiver<Arc<LiveLists>>>,
}

impl HistoryFilter {
    pub(super) fn new(
        now: ReqFilter,
        own: Arc<Kinds>,
        lists: Option<watch::Receiver<Arc<LiveLists>>>,
    ) -> Self {
        Self {
            now: watch::Sender::new(now),
            own,
            lists,
        }
    }

    pub(super) fn set(&self, filter: ReqFilter) {
        self.now.send_replace(filter);
    }

    /// The kinds that a reading of `part` asks now; `None`: every kind.
    pub(super) fn part(&self, part: Part) -> Option<Arc<[Kind]>> {
        let kinds = self.kinds(*self.now.borrow());
        match part {
            Part::All => kinds.asked(),
            Part::Present => kinds.below_since().asked(),
        }
    }

    /// The kinds that `filter` asks; `None`: every kind.
    pub(super) fn of(&self, filter: ReqFilter) -> Option<Arc<[Kind]>> {
        self.kinds(filter).asked()
    }

    /// A list has no ephemeral kind here, as history finds none of those; with a policy that lists nothing now, it is the
    /// filter of the policy.
    fn kinds(&self, filter: ReqFilter) -> Arc<Kinds> {
        let list = self.lists.as_ref().and_then(|lists| {
            let lists = lists.borrow();
            match filter {
                ReqFilter::Known => Some(lists.known.clone()),
                ReqFilter::Public => Some(lists.public.clone()),
                ReqFilter::Kept | ReqFilter::All => None,
            }
        });
        let Some(list) = list else {
            return Arc::clone(&self.own);
        };
        let is_stored = |k: &Kind| !EPHEMERAL.contains(&k.0);
        let stored = list.kinds().iter().copied().filter(is_stored);
        Arc::new(Kinds::Kept(stored.collect()))
    }

    /// The filters of the probe, in the order in which it tries them: one with no kinds, as the policy wants every kind
    /// and most relays take it, then each that names kinds.
    pub(super) fn tries(&self) -> &'static [ReqFilter] {
        if self.lists.is_some() {
            &[ReqFilter::All, ReqFilter::Known, ReqFilter::Public]
        } else if self.own.asked().is_some_and(|kinds| !kinds.is_empty()) {
            &[ReqFilter::All, ReqFilter::Kept]
        } else {
            &[ReqFilter::All]
        }
    }
}
