//! The repair after an unclean stop of ClickHouse or of the host (docs/spec/data.md#unclean-stop), and
//! the rebuild of each marked insert day of a locator from `events` (docs/spec/data.md#locators). maintain calls `run`
//! at each tick and rebuilds what it finds in two of its jobs (docs/spec/code.md#maintain-jobs).

use std::collections::BTreeSet;
use std::time::SystemTime;

use bigbrotr_core::unix_ms;
use serde::Deserialize;

use super::bulk::{self, Ids};
use super::rebuild::{self, Left, OF_PART, Rows, insert_in_parts};
use super::restore::lost;
use super::{Hooks, LOCATORS, REBUILT, open_postgres, view_tables};
use crate::calendar::day;
use crate::client::{IN_TRANSACTION, Query};
use crate::disk::{DiskFreeMin, OF_A_STEP};
use crate::governor::{self, Bulk};
use crate::pg::Connection;
use crate::pg::rows::job;
use crate::pg::rows::marked_day::{self, Locator, Mark};
use crate::{Error, Store, ch_error, pg_error};

/// The job whose row holds the checkpoint of the check at a start.
const JOB: &str = "repair";

/// The host boot id: one value per kernel boot, the same in every container of the host.
pub const BOOT_ID: &str = "/proc/sys/kernel/random/boot_id";

const DAY_MS: i64 = 86_400_000;

/// The tables of the keys and the follows of the ranking, one partition a run. No rebuild gives them again, a new run
/// does. The keys go first: a run counts while they are there.
const OF_A_RUN: [&str; 2] = ["rank", "rank_edges"];

/// What maintain saw of the engine and of the host at its last check.
#[derive(Clone, Debug, PartialEq, Eq, Deserialize)]
pub struct Seen {
    /// The start of the ClickHouse server, Unix seconds: now less its uptime, both whole seconds, so two reads of one
    /// start differ by at most 1.
    pub clickhouse_start: i64,
    pub boot_id: String,
}

/// The checkpoint of the job row `repair` (docs/spec/data.md#unclean-stop).
#[derive(Deserialize)]
struct Checkpoint {
    #[serde(flatten)]
    seen: Seen,
    /// The broken parts of the derived tables at the last check, `<table>/<part>`. A check queues a rebuild only for a
    /// part that is not here, so a part that stays set aside does not rebuild its table again at every start.
    #[serde(default)]
    broken: Vec<String>,
}

/// The boot id of this host (`BOOT_ID`).
pub fn boot_id() -> std::io::Result<String> {
    std::fs::read_to_string(BOOT_ID).map(|s| s.trim().to_owned())
}

/// Step 1: the marks to write at `now_ms` after `stored` when the engine and the host are `now`. One mark per insert
/// day of the last 24 h per locator after a start of ClickHouse (a start more than 1 s after the stored one: the two
/// reads of one start differ by at most 1 s) or of the host (another boot id); none else. With nothing stored, no check
/// has run yet and nothing proves a clean stop, so the marks too: the rebuild of a day costs seconds.
pub fn check(stored: Option<&Seen>, now: &Seen, now_ms: i64) -> Vec<(Locator, i32)> {
    let restarted = stored
        .is_none_or(|s| s.boot_id != now.boot_id || now.clickhouse_start > s.clickhouse_start + 1);
    if !restarted {
        return Vec::new();
    }
    (i32::from(day(now_ms - DAY_MS))..=i32::from(day(now_ms)))
        .flat_map(|d| LOCATORS.map(|l| (l, d)))
        .collect()
}

/// What one check did.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Checked {
    /// The marks written; a day already marked keeps its mark.
    pub marked: u64,
    /// The `rebuild:<table>` jobs queued for broken parts of derived tables.
    pub queued: Vec<String>,
    /// The runs of the ranking that lost a part, dropped whole.
    pub runs: BTreeSet<String>,
}

/// The steps when ClickHouse or the host started since the last check (`check`): `view_tables` filled again, broken
/// parts or not, the marks of the last 24 h, and a `rebuild:<table>` job for each other derived table with a part that
/// the engine set aside as broken; a broken part of a
/// record table is `doctor`'s (`RecordPartBroken`), as no rebuild can give its rows. A broken part of a locator can hold
/// the rows of any insert day, so its state is `rebuilding` from here on (`rebuild::lost`), as is that of a statistics
/// table, whose numbers lack the rows of the part (`rebuild::statistics_lost`). A run of the ranking that lost a part
/// loses its other rows too, so that no surface shows a ranking with holes, and maintain computes a new one
/// (docs/spec/statistics.md#rank). The marks, the jobs, the
/// states and the new checkpoint are one transaction, so a run that stops before its end leaves the old checkpoint and
/// the next run does it all again. `boot_id`: `boot_id()`; `now`: the clock of the host, which seals the epochs (`ins`).
pub async fn run(store: &Store, boot_id: &str, now: SystemTime) -> Result<Checked, Error> {
    open_postgres(store).await?;
    let ch = store.clickhouse();
    let clickhouse_start: i64 = ch
        .query("SELECT toInt64(toUnixTimestamp(now())) - toInt64(uptime())")
        .fetch_one()
        .await
        .map_err(ch_error("read the start of ClickHouse"))?;
    let now_seen = Seen {
        clickhouse_start,
        boot_id: boot_id.to_owned(),
    };
    let stored = checkpoint(store).await?;
    let now_ms = unix_ms(now);
    let mut marks = check(stored.as_ref().map(|c| &c.seen), &now_seen, now_ms);
    // The order of `Writer::mark_days`: an epoch of collect that marks the same days waits for this transaction, never
    // in a cycle with it.
    marks.sort_unstable_by_key(|&(tbl, ins)| (ins, tbl.as_str()));
    if marks.is_empty() {
        return Ok(Checked::default());
    }
    view_tables::fill(ch, now).await?;
    // Nothing rebuilds `derived_state`: its inserts are synced, so a power loss breaks only the part of a merge, and the
    // engine still has the parts that it merged.
    let broken: Vec<(String, String, String)> = ch
        .query(
            "SELECT table, name, assumeNotNull(partition_id) FROM system.detached_parts WHERE database = currentDatabase() \
             AND (startsWith(reason, 'broken') OR startsWith(reason, 'unexpected')) \
             AND table IN (SELECT name FROM system.tables \
               WHERE database = currentDatabase() AND storage_policy = 'derived' AND name != 'derived_state' \
                 AND NOT has(?, name) \
                 AND NOT arrayExists(e -> endsWith(name, e), ?)) \
             ORDER BY table, name",
        )
        .bind(view_tables::TABLES.as_slice())
        // The next step makes them new (docs/spec/statistics.md#settle).
        .bind(OF_A_STEP.as_slice())
        .fetch_all()
        .await
        .map_err(ch_error("read the broken parts of the derived tables"))?;
    let parts: Vec<String> = broken.iter().map(|(t, n, _)| format!("{t}/{n}")).collect();
    let before = stored.map(|c| c.broken).unwrap_or_default();
    let new = broken
        .iter()
        .zip(&parts)
        .filter(|(_, part)| !before.contains(part))
        .map(|(broken, _)| broken);
    let (of_runs, of_tables): (Vec<_>, Vec<_>) =
        new.partition(|(table, ..)| OF_A_RUN.contains(&table.as_str()));
    let runs: BTreeSet<String> = of_runs
        .into_iter()
        .map(|(.., run)| run.clone())
        // the engine gives no partition for a folder whose name it cannot read
        .filter(|run| !run.is_empty())
        .collect();
    for run in &runs {
        for table in OF_A_RUN {
            lost::empty(ch, table, run).await?;
        }
    }
    let mut queued: Vec<String> = of_tables
        .iter()
        .map(|(table, ..)| format!("rebuild:{table}"))
        .collect();
    queued.dedup();
    let checkpoint = serde_json::json!({
        "clickhouse_start": now_seen.clickhouse_start,
        "boot_id": now_seen.boot_id,
        "broken": parts,
    });
    let at = "write the repair after a start";
    let mut connection = Connection::new(store.pg_config.clone(), None);
    let tx = connection
        .client()
        .await?
        .transaction()
        .await
        .map_err(pg_error(at))?;
    let mut marked = 0;
    for (tbl, ins) in marks {
        marked += u64::from(marked_day::mark(&tx, tbl, ins, now).await?);
    }
    job::queue(&tx, &queued, &serde_json::json!({ "cause": "broken part" })).await?;
    let locators: Vec<Locator> = REBUILT
        .into_iter()
        .filter(|&tbl| queued.contains(&rebuild::job_name(tbl)))
        .collect();
    let statistics: Vec<String> = queued
        .iter()
        .filter_map(|job| job.strip_prefix("rebuild:"))
        .filter(|&tbl| REBUILT.iter().all(|locator| locator.as_str() != tbl))
        .map(str::to_owned)
        .collect();
    let mut states = rebuild::lost(&tx, &locators).await?;
    states.extend(rebuild::statistics_lost(&tx, &statistics, Left::Rows).await?);
    for row in states {
        rebuild::copy_state(store, &row).await?;
    }
    job::set_position(&tx, JOB, &checkpoint, now).await?;
    tx.commit().await.map_err(pg_error(at))?;
    Ok(Checked {
        marked,
        queued,
        runs,
    })
}

/// The checkpoint of the newest job row `repair`; `None` before the first check, and for a checkpoint that this binary
/// cannot read, which counts as no check.
async fn checkpoint(store: &Store) -> Result<Option<Checkpoint>, Error> {
    Ok(job::position(store.postgres(), JOB)
        .await?
        .and_then(|v| serde_json::from_value(v).ok()))
}

/// A point of the rebuild of one marked day where a test acts (`Hooks`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum DayStep {
    /// The rows of the day are in the locator; every reader still sees the mark.
    Inserted,
    /// The mark is deleted in the open transaction, before the rows of the parts of `events` that are new since the
    /// first read.
    Deleted,
}

/// Rebuilds each marked insert day of each locator from `events`, then deletes its mark (docs/spec/data.md#locators).
/// Returns the marks it removed, in the order of `marked_day::list`. A day that fails keeps its mark, the next ones
/// have their turn, and the first error is the answer. The marks of a locator that needs a whole rebuild stay: that
/// rebuild closes them at its start, and until then they are the sign that the table lacks rows (`rebuild::whole`).
///
/// With a `disk_free_min` it runs on the go-ahead of the governor (docs/spec/flow.md#give-up-order, step 3): it asks
/// before each day and ends at the first one that gets none, whose mark stays. `hooks` act at the first mark's
/// `DayStep`s; a `Kill` returns there as a kill of the role would: the transaction rolls back and the mark stays.
pub async fn rebuild_marked_with(
    store: &Store,
    disk_free_min: Option<DiskFreeMin>,
    mut hooks: Hooks<'_, DayStep>,
) -> Result<Vec<Mark>, Error> {
    open_postgres(store).await?;
    let marks = marked_day::list(store.postgres()).await?;
    if marks.is_empty() {
        return Ok(Vec::new());
    }
    let mut connection = Connection::new(store.pg_config.clone(), None);
    let ids = Ids::of(store.clickhouse()).await?;
    let (mut done, mut failed) = (Vec::new(), None);
    for mark in marks {
        // Read before each day: the tick of maintain can queue the rebuild of a locator while this run goes on.
        let waiting = rebuild::whole(connection.client().await?).await?;
        if waiting.contains(&mark.tbl) {
            continue;
        }
        if let Some(min) = disk_free_min
            && governor::go_ahead_beside_live(store, min).await != Bulk::MayStart
        {
            break;
        }
        match rebuild_day(store, &ids, &mut connection, &mark, &mut hooks).await {
            Ok(true) => done.push(mark),
            Ok(false) => break,
            Err(e) => {
                tracing::warn!(locator = mark.tbl.as_str(), ins = mark.ins, error = %e, "a marked day is not rebuilt");
                failed = failed.or(Some(e));
            }
        }
    }
    failed.map_or(Ok(done), Err)
}

/// The day `mark.ins` of `mark.tbl`, in two inserts. The chain marks a skipped day in its epoch transaction, after the
/// `events` step, with `ON CONFLICT DO NOTHING`: while this mark is there, the skip of an epoch whose bodies land after
/// the first insert read `events` leaves no trace. So the second insert runs after the delete of the mark, in its
/// transaction: a skip that marks the day before the delete had its bodies in `events` before it, and this insert reads
/// them; a skip after it waits for the commit and then writes a new mark. The second insert reads only the parts of
/// `events` made since the first read (new bodies, merges), so the epoch transaction of a skip waits seconds at most.
/// Each insert goes in parts where one does not fit (`insert_in_parts`).
/// Returns false where a `Kill` of `hooks` stopped it.
async fn rebuild_day(
    store: &Store,
    ids: &Ids,
    connection: &mut Connection,
    mark: &Mark,
    hooks: &mut Hooks<'_, DayStep>,
) -> Result<bool, Error> {
    let (tbl, ins) = (mark.tbl, mark.ins);
    let ch = bulk::limited(store.clickhouse());
    let rows = Rows::of(connection.client().await?, tbl).await?;
    let at = format!("rebuild the insert day {ins} of {}", tbl.as_str());
    let before: Vec<String> = ch
        .query(
            "SELECT name FROM system.parts WHERE database = currentDatabase() AND table = 'events' AND active",
        )
        .fetch_all()
        .await
        .map_err(ch_error("read the parts of events"))?;
    let of_day = rows.insert(&format!("ins = ? AND {OF_PART}"));
    let bind = |query: Query| query.bind(ins);
    insert_in_parts(&ch, ids, "repair", &of_day, bind, &at).await?;
    if hooks.halted(|s| *s == DayStep::Inserted).await {
        return Ok(false);
    }
    let pg_at = "delete a rebuilt mark";
    let tx = connection
        .client()
        .await?
        .transaction()
        .await
        .map_err(pg_error(pg_at))?;
    let deleted = tx
        .execute(
            "DELETE FROM marked_day WHERE tbl = $1 AND ins = $2",
            &[&tbl.as_str(), &ins],
        )
        .await
        .map_err(pg_error(pg_at))?;
    if hooks.halted(|s| *s == DayStep::Deleted).await {
        return Ok(false);
    }
    // With no row, another process rebuilt the day and deleted the mark since the list was read.
    if deleted > 0 {
        let ch = ch.with_patience(IN_TRANSACTION);
        let new = rows.insert_of_parts(&format!("ins = ? AND NOT has(?, _part) AND {OF_PART}"));
        let bind = |query: Query| query.bind(ins).bind(&before);
        insert_in_parts(&ch, ids, "repair", &new, bind, &at).await?;
    }
    tx.commit().await.map_err(pg_error(pg_at))?;
    Ok(true)
}

#[cfg(test)]
mod tests {
    use super::{LOCATORS, Seen, check};

    /// 2026-12-10 12:00:00 UTC, in insert day 20797.
    const NOON_MS: i64 = 1_796_904_000_000;

    fn seen(start: i64, boot: &str) -> Seen {
        Seen {
            clickhouse_start: start,
            boot_id: boot.to_owned(),
        }
    }

    // Property: a start of ClickHouse more than 1 s after the stored one, another boot id, or no stored check gives one
    // mark per locator for each insert day that the last 24 h touch; the same start (to 1 s, the error of two reads)
    // and boot id, or an earlier start, give none. Source of truth: docs/spec/data.md#unclean-stop, step 1, and the
    // days counted here by hand (20797 is 2026-12-10).
    #[test]
    fn marks_the_days_of_the_last_24_h() {
        let stored = seen(1_000, "a");
        let both: Vec<_> = [20_796, 20_797]
            .into_iter()
            .flat_map(|d| LOCATORS.map(|l| (l, d)))
            .collect();
        assert_eq!(check(Some(&stored), &seen(1_002, "a"), NOON_MS), both);
        assert_eq!(check(Some(&stored), &seen(1_000, "b"), NOON_MS), both);
        assert_eq!(check(None, &seen(1_000, "a"), NOON_MS), both);
        for same in [
            seen(1_000, "a"),
            seen(1_001, "a"),
            seen(999, "a"),
            seen(10, "a"),
        ] {
            assert_eq!(check(Some(&stored), &same, NOON_MS), Vec::new(), "{same:?}");
        }
        // At the first and the last millisecond of a day the 24 h still touch two days.
        let midnight = NOON_MS - 43_200_000;
        assert_eq!(check(None, &stored, midnight)[0].1, 20_796);
        assert_eq!(check(None, &stored, midnight).last().unwrap().1, 20_797);
        assert_eq!(check(None, &stored, midnight - 1)[0].1, 20_795);
        assert_eq!(check(None, &stored, midnight - 1).last().unwrap().1, 20_796);
    }

    // Property: the boot id of this host reads as one line with no space around it. Source of truth: the kernel file
    // `BOOT_ID`, a UUID of 36 characters (proc(5), random).
    #[test]
    fn boot_id_is_the_kernel_uuid() {
        let id = super::boot_id().unwrap();
        assert_eq!(id.len(), 36, "{id}");
        assert_eq!(id.matches('-').count(), 4, "{id}");
    }
}
