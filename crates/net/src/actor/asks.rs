//! The filter of the history of one relay (docs/spec/collect.md#class, "The second filter"): what the policy says, or
//! a list of the known kinds on a relay that refuses a filter with no kinds. The probe finds which one the relay takes,
//! and every history request has it until the next probe.

use std::sync::Arc;

use bigbrotr_core::Kind;
use bigbrotr_core::policy::{EPHEMERAL, KindList, Kinds, LiveLists};
use tokio::sync::watch;

use super::status::ReqFilter;

/// The kinds that a history session asks, and the note of its row.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct HistoryAsks {
    pub(super) kinds: Arc<Kinds>,
    /// The list that `kinds` comes from: the row names it.
    pub(super) listed: Option<KindList>,
}

impl HistoryAsks {
    /// The `kinds` of the requests; `None` asks for all kinds.
    pub fn kinds(&self) -> Option<Arc<[Kind]>> {
        self.kinds.asked()
    }

    /// The list that the kinds come from; `None`: the policy alone says them.
    pub fn list(&self) -> Option<&KindList> {
        self.listed.as_ref()
    }

    /// The stored kinds of `list` that are not in `asked`, ascending, alone; `None`: there is none.
    pub fn joined(list: &KindList, asked: &[Kind]) -> Option<Self> {
        let new = stored(list).filter(|k| asked.binary_search(k).is_err());
        let new: Arc<[Kind]> = new.collect();
        (!new.is_empty()).then(|| Self {
            kinds: Arc::new(Kinds::Kept(new)),
            listed: Some(list.clone()),
        })
    }
}

/// A list has no ephemeral kind for a history request, which finds none of those.
fn stored(list: &KindList) -> impl Iterator<Item = Kind> + '_ {
    let kinds = list.kinds().iter().copied();
    kinds.filter(|k| !EPHEMERAL.contains(&k.0))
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

    pub(super) fn own(&self) -> Arc<Kinds> {
        Arc::clone(&self.own)
    }

    /// `Handle::known`.
    pub(super) fn known(&self) -> Option<KindList> {
        self.lists.as_ref().map(|l| l.borrow().known.clone())
    }

    /// What the next session asks.
    pub(super) fn now(&self) -> HistoryAsks {
        self.of(*self.now.borrow())
    }

    /// What the next session asks below the bottom of history (docs/spec/collect.md#present-state): it names its few kinds,
    /// so its row needs no list.
    pub(super) fn present(&self) -> HistoryAsks {
        HistoryAsks {
            kinds: Arc::new(self.now().kinds.below_since()),
            listed: None,
        }
    }

    /// What `filter` asks; with a policy that lists nothing now, it is the filter of the policy.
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
        HistoryAsks {
            kinds: Arc::new(Kinds::Kept(stored(&list).collect())),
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
