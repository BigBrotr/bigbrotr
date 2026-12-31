//! The filter of the history of one relay (docs/spec/collect.md#class, "The second filter"): what the policy says, or
//! a list of the known kinds on a relay that refuses a filter with no kinds. The probe finds which one the relay takes,
//! and every history request has it until the next probe.

use std::sync::Arc;

use bigbrotr_core::Kind;
use bigbrotr_core::policy::{EPHEMERAL, KindList, Kinds, LiveLists};
use tokio::sync::watch;

use super::Part;
use super::status::ReqFilter;

/// The kinds that a history session asks, and the note of its row.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) struct HistoryAsks {
    pub(super) kinds: Arc<Kinds>,
    /// The list that `kinds` comes from: the row names it.
    pub(super) listed: Option<KindList>,
}

impl HistoryAsks {
    /// The `kinds` of the requests; `None` asks for all kinds.
    pub(super) fn kinds(&self) -> Option<Arc<[Kind]>> {
        self.kinds.asked()
    }
}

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

    fn now(&self) -> HistoryAsks {
        self.of(*self.now.borrow())
    }

    pub(super) fn part(&self, part: Part) -> HistoryAsks {
        match part {
            Part::All => self.now(),
            Part::Present => self.present(),
        }
    }

    /// The kinds of the present state of people alone, which are read below the oldest second that the installation wants.
    fn present(&self) -> HistoryAsks {
        HistoryAsks {
            kinds: Arc::new(self.now().kinds.below_since()),
            listed: None,
        }
    }

    /// What `filter` asks. A list has no ephemeral kind here, as history finds none of those; with a policy that lists
    /// nothing now, it is the filter of the policy.
    pub(super) fn of(&self, filter: ReqFilter) -> HistoryAsks {
        let list = self.lists.as_ref().and_then(|lists| {
            let lists = lists.borrow();
            match filter {
                ReqFilter::Known => Some(lists.known.clone()),
                ReqFilter::Public => Some(lists.public.clone()),
                ReqFilter::Kept | ReqFilter::All => None,
            }
        });
        let Some(list) = list else {
            return HistoryAsks {
                kinds: Arc::clone(&self.own),
                listed: None,
            };
        };
        let stored = list
            .kinds()
            .iter()
            .copied()
            .filter(|k| !EPHEMERAL.contains(&k.0));
        HistoryAsks {
            kinds: Arc::new(Kinds::Kept(stored.collect())),
            listed: Some(list),
        }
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
