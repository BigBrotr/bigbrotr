//! The epochs of live that wait for no sync of the disk (docs/spec/flow.md#one-sync). The commit of its number writes an
//! epoch whole into `live_journal`: from there on it is safe, and its inserts are not synced. Its rows go with a later
//! epoch transaction, once a call has covered it. An epoch that a failed call or a stop can have taken rows of is sent
//! again from there, whole: each of its rows has the key of the first time.

use std::collections::HashMap;

use serde::de::Error as _;
use serde::{Deserialize, Deserializer, Serialize, Serializer};

use super::{ChangeKey, ChangeRow, Completed, Epoch, Found, Writer, Written};
use crate::disk_sync::{Ended, Rows};
use crate::pg::rows::epoch_journal::Journal;
use crate::pg::rows::{live_journal, open_epoch, repeats};
use crate::{Error, Store, count, pg_error};

/// The bytes that live keeps in `live_journal` before it waits for a call, as history does (start value): over ten
/// minutes at 0.75 MB for each epoch of 2 s.
pub(super) const MOST: u64 = 512_000_000;

/// The bytes that one transaction deletes from `live_journal`, but one epoch at least (start value). On a busy disk 300
/// epochs of 1 MB took 22 s: after a call that hung for 10 min no epoch transaction would end within its limit.
const FREED: u64 = 8_000_000;

/// The epoch of a `Written` in `live_journal`.
#[derive(Clone, Copy, Debug)]
pub(super) struct Kept {
    /// The number that its rows have there. A resend takes a new number and leaves them under this one.
    pub(super) epoch: u64,
    pub(super) bytes: u64,
}

/// An acknowledged epoch whose rows are in `live_journal`.
#[derive(Clone, Copy, Debug)]
pub(super) struct Unsynced {
    kept: Kept,
    ended: Ended,
    /// A call has covered it, and no later one takes that back: the transaction that deletes its rows can have committed
    /// and its answer be lost, so nothing may ask for them again.
    is_covered: bool,
}

impl Unsynced {
    pub(super) fn new(kept: Kept, ended: Ended) -> Unsynced {
        Unsynced {
            kept,
            ended,
            is_covered: false,
        }
    }

    pub(super) fn is_one_of(&self, epochs: &[u64]) -> bool {
        epochs.contains(&self.kept.epoch)
    }
}

/// What `live_journal` holds of an epoch.
#[derive(Serialize)]
struct Whole<'a> {
    epoch: &'a Epoch,
    found: Vec<&'a [u8; 32]>,
}

#[derive(Deserialize)]
struct Read {
    epoch: Epoch,
    found: Vec<[u8; 32]>,
}

impl Read {
    /// The epoch under `number`, as it was at its seal.
    fn under(self, number: u64) -> (Epoch, Found) {
        let mut epoch = self.epoch;
        epoch.number = number;
        let bodies = epoch.bodies.iter().enumerate();
        epoch.body_at = bodies.map(|(i, b)| (b.row.id, i)).collect();
        (epoch, self.found.into_iter().collect())
    }
}

impl Epoch {
    /// Its bytes in `live_journal`; `None` when it has no row.
    pub(super) fn whole(&self, found: &Found) -> Result<Option<Vec<u8>>, Error> {
        if self.rows(found) == 0 {
            return Ok(None);
        }
        let found = found.iter().collect();
        live_journal::pack(&Whole { epoch: self, found })
            .map(Some)
            .map_err(|e| Error::DiskSync {
                reason: format!("pack the epoch: {e}"),
            })
    }
}

/// The epochs of `live_journal` as `epoch_journal` holds those of history: what the next start of collect writes. One
/// that a running collect frees meanwhile is on the disk, and is left out.
pub(crate) async fn journals(
    pg: &tokio_postgres::Client,
    mut see: impl FnMut(Journal),
) -> Result<(), Error> {
    for held in live_journal::list(pg).await? {
        if let Some(read) = live_journal::read::<Read>(pg, held.epoch).await? {
            let (epoch, found) = read.under(held.epoch);
            epoch.journal(&found).map(&mut see);
        }
    }
    Ok(())
}

/// Refuses an engine whose `live_journal` holds an epoch that this build cannot read: a stop left it, and another version
/// wrote it. `migrate` asks this before it changes anything; the start of collect would fail at each such epoch.
pub async fn whole_journal(store: &Store) -> Result<(), Error> {
    let pg = store.postgres();
    let is_there = "SELECT to_regclass('live_journal') IS NOT NULL";
    let is_there = pg.query_one(is_there, &[]).await;
    if !is_there
        .map_err(pg_error("look for the journal of live"))?
        .get::<_, bool>(0)
    {
        return Ok(());
    }
    journals(pg, drop).await.map_err(|e| match e {
        Error::DiskSync { .. } => Error::MigrateRefused {
            reason: format!(
                "PostgreSQL holds events that ClickHouse may lack, written by another version, which alone can read \
                 them: {e}"
            ),
            fix: "put the compose.yaml of that version back (upgrade kept it as compose.yaml.<version>), then \
                  bigbrotr apply; docker compose stop collect; then upgrade again"
                .to_owned(),
        },
        e => e,
    })
}

impl Writer {
    /// Sends again each epoch that a failed call can have taken rows of, then waits while the epochs that no call has
    /// covered hold more than `most` bytes of `live_journal`.
    pub(super) async fn settle(&mut self, most: u64) -> Result<(), Error> {
        loop {
            self.cover();
            let lost: Vec<Kept> = self.kept(Rows::Lost).collect();
            if lost.is_empty() {
                let waiting: u64 = self.kept(Rows::Waiting).map(|kept| kept.bytes).sum();
                if waiting <= most {
                    return Ok(());
                }
                self.disk.sync(self.disk.since()).await?;
                continue;
            }
            tracing::warn!(epochs = ?lost.iter().map(|k| k.epoch).collect::<Vec<_>>(), "the disk did not take every row; the epochs are sent again");
            self.forget_copies();
            for kept in lost {
                let ended = self.send_again(kept).await?;
                let sent = self.unsynced.iter_mut();
                for u in sent.filter(|u| u.kept.epoch == kept.epoch) {
                    u.ended = ended;
                }
            }
        }
    }

    /// Every acknowledged epoch is on the disk, and `live_journal` is empty: the end of a run.
    pub(crate) async fn settle_all(&mut self) -> Result<(), Error> {
        while !self.unsynced.is_empty() {
            self.settle(0).await?;
            let some = self.on_disk();
            live_journal::delete(self.pg.lock().await.client().await?, &some).await?;
            self.unsynced.retain(|u| !u.is_one_of(&some));
            self.count_unsynced();
        }
        Ok(())
    }

    /// Shows the bytes that `unsynced` holds.
    pub(super) fn count_unsynced(&self) {
        let bytes: u64 = self.unsynced.iter().map(|u| u.kept.bytes).sum();
        let bytes = i64::try_from(bytes).unwrap_or(i64::MAX);
        self.metrics.unsynced_bytes.set(bytes);
    }

    fn cover(&mut self) {
        for u in &mut self.unsynced {
            u.is_covered |= self.disk.rows(u.ended) == Rows::OnDisk;
        }
    }

    /// The epochs with no cover whose rows are `rows`.
    fn kept(&self, rows: Rows) -> impl Iterator<Item = Kept> {
        let open = self.unsynced.iter().filter(|u| !u.is_covered);
        open.filter(move |u| self.disk.rows(u.ended) == rows)
            .map(|u| u.kept)
    }

    /// The oldest epochs that a call has covered, as many as the next transaction deletes.
    pub(super) fn on_disk(&mut self) -> Vec<u64> {
        self.cover();
        freed(
            self.unsynced
                .iter()
                .filter(|u| u.is_covered)
                .map(|u| u.kept),
        )
    }

    /// Writes every row of an acknowledged epoch again, under a new number: a walk by arrival has passed its own.
    async fn send_again(&mut self, kept: Kept) -> Result<Ended, Error> {
        let now_ms = self.inputs.clock.now_ms();
        let number = {
            let mut connection = self.pg.lock().await;
            open_epoch::take_again(connection.client().await?, now_ms).await?
        };
        let (epoch, mut w) = self.read(kept, number).await?;
        let m = self.metrics.clone();
        Box::pin(self.ch_steps(&epoch, &mut w, &m)).await?;
        let at = "close an epoch that was sent again";
        let mut connection = self.pg.lock().await;
        let pg = connection.client().await?;
        let tx = pg.transaction().await.map_err(pg_error(at))?;
        open_epoch::acknowledged(&tx, number).await?;
        for (table, part, rows) in w.repeated(&epoch) {
            repeats::add(&tx, table, part, rows).await?;
        }
        tx.commit().await.map_err(pg_error(at))?;
        w.ended.ok_or(Error::CollectLocked)
    }

    /// The epoch `kept` under `number`, with no step sent. ClickHouse can hold its rows already, so they count as those
    /// of failed steps.
    async fn read(&mut self, kept: Kept, number: u64) -> Result<(Epoch, Written), Error> {
        let mut connection = self.pg.lock().await;
        // Only the holder of the collect lock frees an epoch.
        let read = live_journal::read::<Read>(connection.client().await?, kept.epoch).await?;
        let read = read.ok_or(Error::CollectLocked)?;
        let (mut epoch, found) = read.under(number);
        // Its first journey can have been under an older rule.
        drop(connection);
        self.obey(&mut epoch).await?;
        let w = Written {
            kept: Some(kept),
            found,
            asked: true,
            failed: ["events", "copy_changes"].into(),
            ..Written::new(number, self.disk.since())
        };
        Ok((epoch, w))
    }

    /// Sends again each epoch that an earlier process left in `live_journal`, whatever of it landed. One that it did not
    /// acknowledge ends as its chain would have, with its transaction.
    pub(super) async fn finish_live(&mut self) -> Result<Vec<Completed>, Error> {
        let held = live_journal::list(self.pg.lock().await.client().await?).await?;
        let mut done = Vec::with_capacity(held.len());
        for held in held {
            let kept = Kept {
                epoch: held.epoch,
                bytes: held.bytes,
            };
            let copies = if held.is_acked {
                let ended = self.send_again(kept).await?;
                self.unsynced.push(Unsynced::new(kept, ended));
                0
            } else {
                let now_ms = self.inputs.clock.now_ms();
                let number = {
                    let mut connection = self.pg.lock().await;
                    let pg = connection.client().await?;
                    match open_epoch::is_open(pg, held.epoch).await? {
                        true => held.epoch,
                        false => open_epoch::take_again(pg, now_ms).await?,
                    }
                };
                let (epoch, w) = self.read(kept, number).await?;
                self.written = Some(w);
                self.commit(&epoch).await?;
                count(epoch.changes.len())
            };
            done.push(Completed {
                epoch: held.epoch,
                copies,
                not_found: 0,
            });
        }
        self.settle_all().await?;
        Ok(done)
    }
}

fn freed(kept: impl Iterator<Item = Kept>) -> Vec<u64> {
    let mut bytes = 0;
    let fits = |kept: &Kept| {
        let is_first = bytes == 0;
        bytes += kept.bytes;
        is_first || bytes <= FREED
    };
    kept.take_while(fits).map(|kept| kept.epoch).collect()
}

/// `Epoch::changes` without its keys, which the rows hold.
pub(super) mod changes {
    use super::*;

    pub(crate) fn serialize<S: Serializer>(
        rows: &HashMap<ChangeKey, ChangeRow>,
        s: S,
    ) -> Result<S::Ok, S::Error> {
        s.collect_seq(rows.values())
    }

    pub(crate) fn deserialize<'de, D: Deserializer<'de>>(
        d: D,
    ) -> Result<HashMap<ChangeKey, ChangeRow>, D::Error> {
        let rows = Vec::<ChangeRow>::deserialize(d)?;
        Ok(rows.into_iter().map(|r| (r.key(), r)).collect())
    }
}

/// The reader of `super::fixed`.
pub(super) fn fixed<'de, D: Deserializer<'de>, const N: usize>(d: D) -> Result<[u8; N], D::Error> {
    let bytes = Vec::<u8>::deserialize(d)?;
    let n = bytes.len();
    bytes
        .try_into()
        .map_err(|_| D::Error::invalid_length(n, &"the bytes of a FixedString"))
}

#[cfg(test)]
mod tests {
    use bigbrotr_core::RelayId;
    use bigbrotr_core::relay_fact::FactName;

    use super::{Epoch, FREED, Found, Kept, Read, freed, live_journal};
    use crate::pg::rows::relay_fact::Fact;

    /// An epoch that is written and cannot be read stops each start of collect, and its events stay in it. So whatever
    /// a relay nested in a value, more than any reader of JSON takes too, the epoch comes back from the journal as it was.
    #[test]
    fn the_journal_gives_back_what_a_relay_nested() {
        let fact = Fact {
            relay: RelayId(1),
            name: FactName::Document,
            value: format!(r#"{{"doc":{}{}}}"#, "[".repeat(500), "]".repeat(500)),
            seen_ms: 1,
            is_new: true,
        };
        let mut epoch = Epoch::new(1);
        epoch.push_relay_fact(fact.clone());
        let whole = epoch.whole(&Found::new()).unwrap().unwrap();
        let read: Read = live_journal::unpack(&whole).unwrap();
        assert_eq!(read.epoch.relay_facts(), [fact]);
    }

    #[test]
    fn long_documents_fill_an_epoch() {
        let mut epoch = Epoch::new(1);
        for _ in 0..3 {
            assert!(!epoch.is_over(3_000, 100));
            epoch.push_relay_fact(Fact {
                relay: RelayId(1),
                name: FactName::Document,
                value: "x".repeat(1_000),
                seen_ms: 1,
                is_new: true,
            });
        }
        assert!(epoch.is_over(3_000, 100));
    }

    // Property: one transaction deletes the oldest epochs up to `FREED` bytes, one that is larger alone, and none of
    // none. Source of truth: docs/spec/flow.md#one-sync, the cases by hand.
    #[test]
    fn a_transaction_deletes_a_bounded_part_of_the_journal() {
        let of = |sizes: &[u64]| {
            let sizes = (1..).zip(sizes);
            freed(sizes.map(|(epoch, &bytes)| Kept { epoch, bytes }))
        };
        assert_eq!(of(&[]), Vec::<u64>::new());
        assert_eq!(of(&[FREED - 1, 1, 1]), [1, 2]);
        assert_eq!(of(&[FREED, 1]), [1]);
        assert_eq!(of(&[FREED + 1, 1]), [1]);
        assert_eq!(of(&[1, FREED, 1]), [1]);
    }
}
