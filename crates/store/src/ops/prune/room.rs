//! The room of a rewrite (docs/spec/flow.md#disk, "Freeing space under the guards"). A prune by kind,
//! author, id or import deletes rows with a lightweight delete or writes poorer copies; it frees space only when maintain
//! compacts the partition, and needs room for one partition until then. So it runs under the history guard, never under
//! the collection guard, one partition at a time, smallest first, and only while free space minus the partition stays
//! above the engine refusal. A drop runs under every guard, and reads only whether one holds (`guarded`).
//!
//! The refusal is the one that maintain writes into the record tables from `disk_free_min` of the file
//! (`disk::apply_engine_setting`), so this reads the engine and needs no file: the collection guard is 4/3 of it
//! (`disk::thresholds`). The go-ahead `stop` of the governor is the collection guard too: while collect runs it is the
//! one of collect's row, and with collect stopped it is the one of a tick under this refusal (`governor::go_ahead`).
//!
//! `--marked` writes the lowered rows beside the partition and rewrites nothing, so its room is that of these rows
//! (docs/spec/data.md#marked-level).
//!
//! One rule before step 0, before a start finishes a row, and before each partition: the room of the next partition
//! that the steps rewrite. With none, the prune exits 1 (not enough disk: a retry with room goes on,
//! docs/spec/cli.md#exit-codes), and a start leaves the row `running` and takes no pause for it.

use super::{Copied, Form, Run, Stop, import, keys, level, marked, partition_name};
use crate::disk::DiskFreeMin;
use crate::governor::{self, Bulk};
use crate::ops::gigabytes;
use crate::writer::Lowering;
use crate::{Error, Store, ch_error, disk};

/// The disk now, as a rewrite of one partition reads it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct Room {
    free: u64,
    /// The engine refusal of the table: below this free space ClickHouse refuses inserts.
    refuse: u64,
    /// The governor holds the collection guard (its go-ahead is `stop`).
    stopped: bool,
}

impl Room {
    async fn read(store: &Store, table: &str) -> Result<Room, Error> {
        let volume = disk::volume(store).await?;
        let refuse = refusal_of(store, table, volume.total).await?;
        Ok(Room {
            free: volume.free,
            refuse,
            stopped: governor::go_ahead(store, DiskFreeMin::Refusal(refuse)).await == Bulk::Stop,
        })
    }

    /// `None` when a write of `bytes` may start now, those of the partition for a rewrite; else why not.
    fn refuses(self, bytes: u64) -> Option<String> {
        if self.stopped {
            return Some("the governor holds the collection guard".to_owned());
        }
        let collection = disk::thresholds(self.refuse).collection;
        if self.free < collection {
            return Some(format!(
                "free space {} is under the collection guard {}",
                gigabytes(self.free),
                gigabytes(collection)
            ));
        }
        if self.free.saturating_sub(bytes) <= self.refuse {
            return Some(format!(
                "free space {} less what it writes ({}) is not above the engine refusal {}",
                gigabytes(self.free),
                gigabytes(bytes),
                gigabytes(self.refuse)
            ));
        }
        None
    }
}

/// The engine refusal of `table`, on a disk of `total` bytes.
async fn refusal_of(store: &Store, table: &str, total: u64) -> Result<u64, Error> {
    // A table setting shows only in `engine_full`; the engine refuses below the larger of the two.
    store
        .clickhouse()
        .query(
            "SELECT greatest( \
               toUInt64OrZero(extract(engine_full, 'min_free_disk_bytes_to_perform_insert = ([0-9]+)')), \
               toUInt64(toFloat64OrZero(extract(engine_full, 'min_free_disk_ratio_to_perform_insert = ([0-9.e+-]+)')) * ?)) \
             FROM system.tables WHERE database = currentDatabase() AND name = ?",
        )
        .bind(total)
        .bind(table)
        .fetch_one()
        .await
        .map_err(ch_error("read the engine refusal"))
}

/// The engine refusal of `events` as the floor of the disk guards.
pub(super) async fn floor(store: &Store) -> Result<DiskFreeMin, Error> {
    let total = disk::volume(store).await?.total;
    Ok(DiskFreeMin::Refusal(
        refusal_of(store, "events", total).await?,
    ))
}

/// The bytes on disk of each active partition of `table`.
async fn sizes(store: &Store, table: &str) -> Result<Vec<(u32, u64)>, Error> {
    let parts = super::parts(store, &[table]).await?;
    Ok(parts.iter().map(|p| (p.value, p.bytes)).collect())
}

/// The bytes that `rows` rows of the average size in a partition of `held` rows and `bytes` take.
fn bytes_of(rows: u64, held: u64, bytes: u64) -> u64 {
    let taken = (u128::from(rows) * u128::from(bytes)).div_ceil(u128::from(held.max(1)));
    u64::try_from(taken).unwrap_or(u64::MAX)
}

/// `partitions` smallest first by `sizes`, then oldest first: each rewrite holds room until maintain compacts it, so
/// the most partitions fit first. A partition with no active part sorts as 0 bytes.
fn order(mut partitions: Vec<u32>, sizes: &[(u32, u64)]) -> Vec<u32> {
    let size = |p: u32| sizes.iter().find(|s| s.0 == p).map_or(0, |s| s.1);
    partitions.sort_by_key(|&p| (size(p), p));
    partitions.dedup();
    partitions
}

/// The partitions of `table` that a rewrite touches, in the order it takes them.
pub(super) async fn smallest_first(
    store: &Store,
    table: &str,
    partitions: Vec<u32>,
) -> Result<Vec<u32>, Error> {
    Ok(order(partitions, &sizes(store, table).await?))
}

/// Why the write into partition `p` of `table` may not start now; `None` when it may. `rows`: it writes these rows
/// beside those of the partition; `None`: it writes the partition again.
async fn refusal(
    store: &Store,
    table: &str,
    p: u32,
    rows: Option<u64>,
) -> Result<Option<String>, Error> {
    let parts = super::parts(store, &[table]).await?;
    let bytes = parts.iter().find(|part| part.value == p).map_or(0, |part| {
        rows.map_or(part.bytes, |rows| bytes_of(rows, part.rows, part.bytes))
    });
    Ok(Room::read(store, table)
        .await?
        .refuses(bytes)
        .map(|why| format!("{why}: partition {} of {table}", partition_name(p))))
}

/// Before the write into partition `p` of `table`, of `rows` as in `refusal`: `Err(NoRoom)` unless it may start now.
pub(super) async fn check(
    store: &Store,
    table: &str,
    p: u32,
    rows: Option<u64>,
) -> Result<(), Stop> {
    match refusal(store, table, p, rows).await? {
        None => Ok(()),
        Some(why) => Err(Stop::NoRoom(why)),
    }
}

/// Why a rewrite at `step` may not go on now: the room of the next partition that its steps rewrite, with the keys of
/// the run `id` and the copies `copied` that it has. `None` for a drop and for a run with no partition left.
async fn next_refusal(
    store: &Store,
    form: &Form,
    id: u64,
    step: u8,
    copied: &Copied,
) -> Result<Option<String>, Error> {
    let next = match form {
        Form::Keys(select) => keys::next(store, id, *select, step).await?,
        Form::Import(undo) => import::next(store, id, undo, step).await?,
        Form::Level(rewrite) => level::next(store, *rewrite, step, copied)
            .await?
            .map(|p| ("events", p)),
        Form::Marked(to) => {
            let next = marked::next(store, Lowering { run: id, to: *to }, step, copied).await?;
            return match next {
                Some((p, rows)) => refusal(store, "events", p, Some(rows)).await,
                None => Ok(None),
            };
        }
        Form::Months(_) | Form::Keep(_) | Form::Provenance(_) => None,
    };
    match next {
        Some((table, p)) => refusal(store, table, p, None).await,
        None => Ok(None),
    }
}

/// Before step 0 of a new rewrite, which has no row and no key yet: why its first partition may not start now. The rows
/// that `--marked` writes in each partition are known from its keys only, so here it needs the guards to be open.
pub(super) async fn refuses(store: &Store, form: &Form) -> Result<Option<String>, Error> {
    if let Form::Marked(_) = form {
        return Ok(Room::read(store, "events").await?.refuses(0));
    }
    next_refusal(store, form, 0, 0, &Copied::All).await
}

/// The detail of a rewrite refused for `why` before its step 0.
pub(super) fn refused(why: &str) -> String {
    format!(
        "{why}; a prune by kind, author, id or import, or --to, needs room for one partition until maintain compacts it, \
         and --marked for the rows that it writes"
    )
}

/// Before a start finishes a row that stopped: why it waits, by the room of its next partition. The start then leaves
/// the row `running` and takes no pause for it.
pub(super) async fn waits(store: &Store, run: &Run) -> Result<Option<String>, Error> {
    next_refusal(store, &run.form, run.id, run.step, &run.copied).await
}

/// The detail of a run that stopped between two partitions for `why`: its row stays `running` at its last step.
pub(super) fn stopped(run: &Run, why: &str) -> String {
    format!(
        "prune {} stopped for room: {why}; the partitions before it are done, and its prune_log row {} stays running \
         at step {} of 3",
        run.form.describe(),
        run.id,
        run.step
    )
}

/// The way out of a rewrite with no room: a drop, then the same prune, `flags`, which goes on where it stopped.
pub(super) fn fix(flags: &str) -> String {
    format!(
        "free space first: bigbrotr prune --before YYYY-MM drops whole months under every guard (bigbrotr status \
         disk lists them), then run the same prune again, which goes on where it stopped: bigbrotr prune {flags}"
    )
}

#[cfg(test)]
mod tests {
    use super::{Room, bytes_of, order};

    // Property: a rewrite starts only at or above the collection guard (4/3 of the refusal) and while free space minus
    // the partition stays strictly above the refusal; the governor's `stop` refuses at any free space. Source of truth:
    // docs/spec/flow.md#disk ("never under the collection guard"; "free space minus the partition's size stays above
    // the engine refusal threshold") and the thresholds × 1 and × 4/3 of the same section.
    #[test]
    fn room_rule() {
        let room = |free, refuse, stopped| Room {
            free,
            refuse,
            stopped,
        };
        // Refusal 300, collection guard 400.
        assert!(room(400, 300, false).refuses(99).is_none());
        assert!(
            room(400, 300, false).refuses(100).is_some(),
            "400 - 100 is not above 300"
        );
        assert!(
            room(399, 300, false)
                .refuses(0)
                .unwrap()
                .contains("collection guard")
        );
        assert!(
            room(1_000, 300, true)
                .refuses(0)
                .unwrap()
                .contains("governor")
        );
        // No refusal in the engine: any partition that fits the disk.
        assert!(room(10, 0, false).refuses(9).is_none());
        assert!(room(10, 0, false).refuses(10).is_some());
        // A row whose next partition is 150 waits with free space at the collection guard: the room of the partition
        // decides, not the guard alone.
        assert!(room(400, 300, false).refuses(0).is_none());
        assert!(
            room(400, 300, false)
                .refuses(150)
                .unwrap()
                .contains("not above the engine refusal")
        );
        // A refusal near the top of u64: 4/3 of it saturates at u64::MAX, above any free space.
        assert!(
            room(u64::MAX - 1, u64::MAX - 10, false)
                .refuses(0)
                .is_some()
        );
    }

    // Property: the rows that a prune adds to a partition take its bytes per row, rounded up, at the largest sizes too;
    // a partition with no row counts as one of a row. Source of truth: docs/spec/data.md#marked-level ("times its bytes
    // per row").
    #[test]
    fn rows_take_the_bytes_of_the_partition() {
        assert_eq!(bytes_of(3, 10, 1_000), 300);
        assert_eq!(bytes_of(1, 3, 10), 4);
        assert_eq!(bytes_of(0, 10, 1_000), 0);
        assert_eq!(bytes_of(2, 0, 7), 14);
        assert_eq!(bytes_of(u64::MAX, u64::MAX, u64::MAX), u64::MAX);
        assert_eq!(bytes_of(u64::MAX, 1, u64::MAX), u64::MAX);
    }

    // Property: the partitions go smallest first, a tie oldest first, a partition with no part first, and each once.
    // Source of truth: docs/spec/flow.md#disk ("one partition at a time, smallest first").
    #[test]
    fn smallest_first() {
        let sizes = [(202_411, 30), (202_412, 10), (202_501, 10), (0, 50)];
        assert_eq!(
            order(vec![0, 202_501, 202_411, 202_412, 202_502, 202_411], &sizes),
            vec![202_502, 202_412, 202_501, 202_411, 0]
        );
    }
}
