//! The level copy of `prune --kinds <list> --to lean|meta` (docs/spec/code.md#level-copy, docs/spec/data.md#prune): the
//! one insert into `events` that is not an epoch. It copies stored rows to a poorer level inside the engine, one
//! partition at a time, so it takes no event: only a kind, a level, a partition and a month, as typed values.

use crate::calendar::Month;
use crate::ops::PER_PARTITION;
use crate::ops::prune::{Poorer, window};
use crate::{Error, Store, ch_error};

/// Writes the `meta` row of the stored event `id` with `lowered = 1` and its `ins`, as a mark leaves it
/// (docs/spec/data.md#marked-level): the rows that a test needs beside the code that respects them.
#[cfg(feature = "testkit")]
pub(crate) async fn lower(store: &Store, id: &bigbrotr_core::EventId) -> Result<(), Error> {
    store
        .clickhouse()
        .query(
            "INSERT INTO events (kind, pubkey, created_at, id, content_len, level, ins, lowered) \
             SELECT kind, pubkey, created_at, id, content_len, 'meta', ins, 1 FROM events FINAL WHERE id = unhex(?)",
        )
        .bind(hex::encode(id.0))
        .execute()
        .await
        .map_err(ch_error("lower an event"))
}

/// The rows of a kind above a level, and the level they are written at.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct Rewrite {
    pub(crate) kind: u16,
    pub(crate) to: Poorer,
    /// Only the rows whose `created_at` is before this month.
    pub(crate) before: Option<Month>,
}

impl Rewrite {
    /// The levels richer than the target, richest first.
    pub(crate) fn richer(self) -> &'static [&'static str] {
        match self.to {
            Poorer::Lean => &["full"],
            Poorer::Meta => &["full", "lean"],
        }
    }

    /// The rows of the kind at `levels`, before the month of `--before`.
    pub(crate) fn rows(self, levels: &[&str]) -> String {
        let levels: Vec<String> = levels.iter().map(|l| format!("'{l}'")).collect();
        let before = self.before.map_or(String::new(), |m| {
            format!(" AND created_at < {}", m.start_s())
        });
        format!(
            "kind = {} AND level IN ({}){before}",
            self.kind,
            levels.join(", ")
        )
    }

    /// The columns that the poorer copy writes in place of the stored ones, as `Epoch::body` strips a new row
    /// (docs/spec/data.md#levels): `lean` has no content; `meta` has no content, a signature of zeros, and the tags of
    /// `Level::tags`.
    fn poorer_columns(self) -> &'static str {
        match self.to {
            Poorer::Lean => "sig, tags, ''",
            Poorer::Meta => {
                "toFixedString('', 64), \
                 arrayMap(n -> arraySlice(arrayFirst(t -> t[1] = n, tags), 1, 2), \
                          arrayFilter(n -> has(arrayMap(t -> t[1], tags), n), \
                                      if(kind BETWEEN 30000 AND 39999, ['d', 'expiration'], ['expiration']))), \
                 ''"
            }
        }
    }

    /// The rows above the target in `window` that have no poorer copy yet: what `copy` writes there.
    pub(crate) fn uncopied(self, window: &str) -> String {
        format!(
            "{window} AND {} AND (created_at, id) NOT IN (SELECT created_at, id FROM events WHERE {window} AND {})",
            self.rows(self.richer()),
            self.rows(&[self.to.as_str()])
        )
    }

    /// Writes the poorer copy of each row of `partition` above the target that has none yet, with its `ins`: one
    /// `INSERT` into one partition, below the engine's limit of partitions per insert. The caller has checked the room
    /// of the partition and proved its lock.
    pub(crate) async fn copy(self, store: &Store, partition: u32) -> Result<(), Error> {
        store
            .clickhouse()
            .query(&format!(
                "INSERT INTO events (kind, pubkey, created_at, id, sig, tags, content, content_len, level, ins) \
                 SELECT kind, pubkey, created_at, id, {}, content_len, '{}', ins FROM events FINAL \
                 WHERE {} {PER_PARTITION}",
                self.poorer_columns(),
                self.to.as_str(),
                self.uncopied(&window(partition))
            ))
            .execute()
            .await
            .map_err(ch_error(format!(
                "write the {} rows of kind {}",
                self.to.as_str(),
                self.kind
            )))
    }
}
