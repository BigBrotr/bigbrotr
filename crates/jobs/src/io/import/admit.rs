//! The admission of the rows of an import (docs/spec/cli.md#import): the one of collect, on the threads that it leaves.

use std::sync::Arc;

use bigbrotr_core::Access;
use bigbrotr_core::permit::{Pool, PoolKind};
use bigbrotr_core::policy::Removed;
use bigbrotr_core::verify::{self, Admitted, Reject, admit};
use bigbrotr_core::{
    Event, EventId, Kind, KindPolicy, Level, Method, PubKey, Received, RelayId, parse,
};
use bigbrotr_store::ops::prune::Poorer;
use bigbrotr_store::writer::{Block, PresenceChange};

use super::Stop;
use super::report::Tally;

/// The most threads that verify rows; half of the machine at most, so collect keeps the other half.
const THREADS: usize = 8;

/// What a row of a source must pass.
#[derive(Clone)]
pub(super) struct Admission {
    policy: Arc<KindPolicy>,
    max_event_size: u32,
    /// `admit` takes a row as a relay sends it, with its permit; the memory of an import is bound by its blocks.
    pool: Pool,
}

/// A row through the admission; a rejected one with its text for the file of rejects, when it has one.
pub(super) type Read = Result<Row, (Reject, Option<Vec<u8>>)>;

/// A row that is in no reject file.
pub(super) enum Row {
    /// Verified, at the level of its kind here.
    Admitted(Box<Admitted>),
    /// Without its content: as the source states it, with the length of the content that the source received.
    Stated(Box<Event>, Poorer, u32),
}

impl Row {
    fn event(&self) -> &Event {
        match self {
            Row::Admitted(a) => a.event(),
            Row::Stated(e, ..) => e,
        }
    }

    /// Gives the body to `block`, and the event for its copy.
    pub(super) fn push(&self, block: &mut Block, tally: &mut Tally) -> &Event {
        tally.admitted += 1;
        match self {
            Row::Admitted(a) => {
                let has_content = !a.event().content.is_empty();
                tally.without_content += u64::from(has_content && a.level() != Level::Full);
                block.push_body(a);
            }
            Row::Stated(e, level, content_len) => {
                tally.not_verifiable += 1;
                block.push_stated(e, *level, *content_len);
            }
        }
        self.event()
    }
}

/// Gives `block` a copy of an event on `relay`, the placeholder relay of its source.
pub(super) fn push_placeholder(
    block: &mut Block,
    (id, created_at, kind, pubkey): (EventId, u64, Kind, PubKey),
    relay: RelayId,
    noticed_ms: i64,
) {
    let appeared = PresenceChange {
        created_at,
        id,
        kind,
        pubkey: Some(pubkey),
        seq: 0,
        method: Method::Import,
        noticed_ms,
    };
    block.push_change(appeared, relay, Access::Anon);
}

impl Admission {
    pub(super) fn new(policy: &KindPolicy, max_event_size: u32) -> Admission {
        Admission {
            policy: Arc::new(policy.clone()),
            max_event_size,
            pool: Pool::new(u64::MAX, 0, 0),
        }
    }

    /// From here on, no event of `removed` comes in.
    pub(super) fn leaves_out(&mut self, removed: Removed) {
        self.policy = Arc::new(KindPolicy::clone(&self.policy).with_removed(removed));
    }

    pub(super) fn max_event_size(&self) -> u32 {
        self.max_event_size
    }

    /// The chain of docs/spec/collect.md#verification on a signed event.
    pub(super) fn signed(&self, raw: &[u8]) -> Result<Row, Reject> {
        // The pool has room for every length of a row.
        let Some(permit) = self.pool.try_take(PoolKind::Live, 0) else {
            return Err(Reject::BadJson);
        };
        let received = Received {
            relay: RelayId(0),
            method: Method::Import,
            access: Access::Anon,
            raw: raw.to_vec().into(),
            recv_ms: 0,
            permit,
        };
        admit(&received, &self.policy, self.max_event_size, |_| None)
            .map(|a| Row::Admitted(Box::new(a)))
    }

    /// A row that a folder states at `level`, without its content: its form, its level here and its size. A request to
    /// delete or to vanish acts on the events of its author, so its tags count only when its id proves them: with an
    /// empty content the id and the signature are checked, else the row comes in at `meta`, which has no such tag.
    pub(super) fn stated(
        &self,
        raw: &[u8],
        level: Poorer,
        content_len: u32,
    ) -> Result<Row, Reject> {
        let event = parse(raw)?.event;
        let content = usize::try_from(content_len).unwrap_or(usize::MAX);
        let request = matches!(event.kind.0, 5 | 62) && matches!(level, Poorer::Lean);
        let level = match (self.policy.level_for(&event, content), level) {
            (Level::Skip, _) => {
                return Err(Reject::Skipped {
                    id: event.id,
                    created_at: event.created_at,
                });
            }
            (Level::Meta, _) | (_, Poorer::Meta) => Poorer::Meta,
            (_, Poorer::Lean) if request && content_len > 0 => Poorer::Meta,
            (_, Poorer::Lean) => Poorer::Lean,
        };
        let size = event.canonical_size().saturating_add(content);
        if u32::try_from(size).map_or(true, |size| size > self.max_event_size) {
            return Err(Reject::TooLarge(event.kind));
        }
        if request && content_len == 0 {
            verify::stored(&event)?;
        }
        Ok(Row::Stated(Box::new(event), level, content_len))
    }
}

/// `f` of each item, in their order, on up to `THREADS` threads.
pub(super) async fn each<T: Send + 'static, R: Send + 'static>(
    items: Vec<T>,
    f: impl Fn(T) -> R + Send + Sync + 'static,
) -> Result<Vec<R>, Stop> {
    let done = tokio::task::spawn_blocking(move || {
        let cores = std::thread::available_parallelism().map_or(1, usize::from);
        let threads = (cores / 2).clamp(1, THREADS);
        let size = items.len().div_ceil(threads).max(1);
        let mut items = items.into_iter();
        let mut parts: Vec<Vec<T>> = Vec::new();
        while items.len() > 0 {
            parts.push(items.by_ref().take(size).collect());
        }
        let f = &f;
        std::thread::scope(|scope| {
            let threads: Vec<_> = parts
                .into_iter()
                .map(|part| scope.spawn(move || part.into_iter().map(f).collect::<Vec<R>>()))
                .collect();
            let mut out = Vec::new();
            for thread in threads {
                out.extend(thread.join().ok()?);
            }
            Some(out)
        })
    });
    match done.await {
        Ok(Some(out)) => Ok(out),
        Ok(None) | Err(_) => Err(Stop::Text(
            "a thread that verifies rows ended early".to_owned(),
        )),
    }
}
