//! The level copy (docs/spec/code.md#level-copy): the one insert into `events` that is not an epoch. It copies stored
//! rows to a poorer level inside the engine, one partition at a time, so it takes no event. Two forms, both of typed
//! values: the rows of a kind (`Rewrite`, `prune --kinds <list> --to lean|meta`), and the rows of the keys of one prune
//! (`Lowering`, `prune --marked --to lean|meta`), which win over each other row of their events for good.

use super::PruneId;
use super::doubt::DOUBT;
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

/// Lowers the stored events `ids` to `to` by `Lowering`, as the prune `u64::MAX`, which is none of `prune_log`.
#[cfg(feature = "testkit")]
pub(crate) async fn lower_to(
    store: &Store,
    ids: &[bigbrotr_core::EventId],
    to: Poorer,
) -> Result<(), Error> {
    let (ch, at) = (store.clickhouse(), "lower the events of a test");
    let ids: Vec<String> = ids.iter().map(|id| hex::encode(id.0)).collect();
    let run = u64::MAX;
    ch.query(&format!(
        "INSERT INTO prune_keys (run, kind, pubkey, created_at, id) \
         SELECT DISTINCT {run}, kind, pubkey, created_at, id FROM events WHERE has(?, lower(hex(id)))"
    ))
    .bind(&ids)
    .execute()
    .await
    .map_err(ch_error(at))?;
    let partitions: Vec<u32> = ch
        .query("SELECT DISTINCT toUInt32(_partition_id) FROM events WHERE has(?, lower(hex(id)))")
        .bind(&ids)
        .fetch_all()
        .await
        .map_err(ch_error(at))?;
    for p in partitions {
        Lowering { run, to }.copy(store, p, true).await?;
    }
    ch.query(&format!("DELETE FROM prune_keys WHERE run = {run}"))
        .execute()
        .await
        .map_err(ch_error(at))
}

/// The kinds of the requests to delete and to vanish, as a list in SQL. They are never lowered: the marks of the other
/// events come from their tags (docs/spec/data.md#marked-level).
pub(crate) const REQUESTS: &str = "(5, 62)";

/// The columns that a copy at `to` writes in place of the stored `sig`, `tags` and `content`, as `Epoch::body` strips a
/// new row (docs/spec/data.md#levels): `lean` has no content; `meta` has no content, a signature of zeros, and the tags
/// of
/// `Level::tags`. A row that is at `to` or below it already keeps what it has.
fn poorer_columns(to: Poorer) -> &'static str {
    match to {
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

/// Copies the stored rows that `filter` keeps to `to`, with their `ins`: one `INSERT` into the one partition that the
/// filter names, below the engine's limit of partitions per insert. It has the id by which the next prune finds it when
/// this one has died (`PruneId`). `level` and `lowered` are the values of the copy as expressions over the stored row.
async fn copy_rows(
    store: &Store,
    to: Poorer,
    level: &str,
    lowered: &str,
    filter: &str,
    at: String,
) -> Result<(), Error> {
    let id = PruneId::read(store).await?;
    store
        .clickhouse()
        .query(&format!(
            "INSERT INTO events (kind, pubkey, created_at, id, sig, tags, content, content_len, level, ins, lowered) \
             SELECT kind, pubkey, created_at, id, {}, content_len, {level}, ins, {lowered} FROM events FINAL \
             WHERE {filter} {PER_PARTITION}",
            poorer_columns(to)
        ))
        .with_setting("query_id", id.next())
        .execute()
        .await
        .map_err(|e| id.error(&at, e))
}

/// The end of a filter of copies: none where those in doubt count too (docs/spec/flow.md#doubt).
fn in_doubt_too(trusts: bool) -> String {
    match trusts {
        true => String::new(),
        false => format!(" AND NOT {DOUBT}"),
    }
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

    /// The keys in `window` with a copy, each with the `lowered` of the rows that it stands for
    /// (docs/spec/data.md#marked-level, "A prune by kind keeps it"): a row at the target, or a lowered row below it,
    /// which wins over one at the target. A lowered row stands for both, any other only for a row that is not lowered:
    /// else the copy of a marked event could lose its mark. `trusts`: also a copy that can be missing on the disk.
    fn copies(self, window: &str, trusts: bool) -> String {
        let to = self.to.as_str();
        let below: &[&str] = match self.to {
            Poorer::Lean => &["lean", "meta"],
            Poorer::Meta => &["meta"],
        };
        format!(
            "(SELECT created_at, id, arrayJoin(range(toUInt8(lowered + 1))) FROM events \
             WHERE {window} AND {} AND (level = '{to}' OR lowered = 1){})",
            self.rows(below),
            in_doubt_too(trusts)
        )
    }

    /// The rows above the target in `window` that have no poorer copy yet: what `copy` writes there.
    pub(crate) fn uncopied(self, window: &str, trusts: bool) -> String {
        format!(
            "{window} AND {} AND (created_at, id, lowered) NOT IN {}",
            self.rows(self.richer()),
            self.copies(window, trusts)
        )
    }

    /// The rows above the target in `window` whose poorer copy is there: what the prune deletes after the copy.
    pub(crate) fn copied(self, window: &str) -> String {
        format!(
            "{window} AND {} AND (created_at, id, lowered) IN {}",
            self.rows(self.richer()),
            self.copies(window, true)
        )
    }

    /// Writes the poorer copy of each row of `partition` above the target that has none yet (`uncopied`); a lowered row
    /// stays lowered. The caller has checked the room of the partition and proved its lock.
    pub(crate) async fn copy(
        self,
        store: &Store,
        partition: u32,
        trusts: bool,
    ) -> Result<(), Error> {
        let to = self.to.as_str();
        let level = format!("'{to}'");
        let filter = self.uncopied(&window(partition), trusts);
        let at = format!("write the {to} rows of kind {}", self.kind);
        copy_rows(store, self.to, &level, "lowered", &filter, at).await
    }
}

/// The events of the keys that the prune `run` wrote into `prune_keys`, and the level that they are lowered to for good
/// (docs/spec/data.md#marked-level).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct Lowering {
    pub(crate) run: u64,
    pub(crate) to: Poorer,
}

impl Lowering {
    /// The rows of `partition` that `copy` writes there: those of the keys that are not lowered that far yet; `trusts` as
    /// in `Rewrite::uncopied`. The requests never are, whatever the keys name.
    pub(crate) fn missing(self, partition: u32, trusts: bool) -> String {
        let window = window(partition);
        let keys = format!(
            "(SELECT kind, pubkey, created_at, id FROM prune_keys WHERE run = {} AND {window})",
            self.run
        );
        let lowered = format!("lowered = 1 AND level <= '{}'", self.to.as_str());
        let is_lowered = match trusts {
            true => lowered,
            false => format!(
                "(kind, pubkey, created_at, id) IN (SELECT kind, pubkey, created_at, id FROM events \
                 WHERE {window} AND {lowered} AND (kind, pubkey, created_at, id) IN {keys}{})",
                in_doubt_too(false)
            ),
        };
        format!(
            "{window} AND kind NOT IN {REQUESTS} AND NOT ({is_lowered}) \
             AND (kind, pubkey, created_at, id) IN {keys}"
        )
    }

    /// Writes the lowered row of each event of `missing`, at the lower of its level and the target: also of one that is
    /// at the target or below it, so that no later copy raises it. The caller has checked the room and proved its lock.
    pub(crate) async fn copy(
        self,
        store: &Store,
        partition: u32,
        trusts: bool,
    ) -> Result<(), Error> {
        let level = format!("if(level = 'meta', 'meta', '{}')", self.to.as_str());
        let at = "lower the marked events".to_owned();
        let missing = self.missing(partition, trusts);
        copy_rows(store, self.to, &level, "1", &missing, at).await
    }
}
