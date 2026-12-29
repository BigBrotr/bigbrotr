//! The repair after an unclean stop of ClickHouse or of the host (docs/spec/data.md#unclean-stop), and
//! the rebuild of each marked insert day of a locator from `events` (docs/spec/data.md#locators). maintain calls `run`
//! at each tick and rebuilds what it finds in two of its jobs (docs/spec/code.md#maintain-jobs).

use std::collections::{BTreeMap, BTreeSet};
use std::time::SystemTime;

use bigbrotr_core::unix_ms;
use serde::{Deserialize, Serialize};

use super::bulk::{self, Ids};
use super::rebuild::{self, Left, OF_PART, Rows, insert_in_parts};
use super::restore::lost;
use super::{Hooks, LOCATORS, REBUILT, open_postgres, view_tables};
use crate::calendar::day;
use crate::client::{Client, Query};
use crate::disk::{DiskFreeMin, OF_A_STEP};
use crate::disk_sync::EpochSync;
use crate::governor::{self, Bulk};
use crate::pg::Connection;
use crate::pg::rows::job;
use crate::pg::rows::marked_day::{self, Locator, Mark};
use crate::writer::in_order;
use crate::{Error, Store, ch_error, count, pg_error};

/// The job whose row holds the checkpoint of the check at a start.
const JOB: &str = "repair";

/// The host boot id: one value per kernel boot, the same in every container of the host.
pub const BOOT_ID: &str = "/proc/sys/kernel/random/boot_id";

const DAY_MS: i64 = 86_400_000;

/// Two reads of one boot second differ by less (`Seen::kernel_start`): the uptime is a second old at most, and a clock
/// moves slowly.
const CLOCK_S: i64 = 5;

/// The tables of the keys and the follows of the ranking, one partition a run. No rebuild gives them again, a new run
/// does. The keys go first: a run counts while they are there.
const OF_A_RUN: [&str; 2] = ["rank", "rank_edges"];

/// What maintain saw of the engine and of the host at its last check.
#[derive(Clone, Debug, PartialEq, Eq, Deserialize, Serialize)]
pub struct Seen {
    /// The start of the ClickHouse server, Unix seconds: now less its uptime, both whole seconds, so two reads of one
    /// start differ by at most 1.
    pub clickhouse_start: i64,
    /// Of the host of this process (`boot_id`).
    pub boot_id: String,
    /// The start of the kernel under ClickHouse, Unix seconds, by the uptime that it tells: ClickHouse can run on another
    /// host. `None`: it tells none.
    pub kernel_start: Option<i64>,
}

impl Seen {
    async fn now(ch: &Client, boot_id: &str) -> Result<Seen, Error> {
        let (now, uptime, kernel): (i64, i64, Option<i64>) = ch
            .query(
                "SELECT toInt64(toUnixTimestamp(now())), toInt64(uptime()), \
                   (SELECT toInt64(value) FROM system.asynchronous_metrics WHERE metric = 'OSUptime')",
            )
            .fetch_one()
            .await
            .map_err(ch_error("read the start of ClickHouse"))?;
        Ok(Seen {
            clickhouse_start: now - uptime,
            boot_id: boot_id.to_owned(),
            kernel_start: kernel.map(|uptime| now - uptime),
        })
    }

    /// ClickHouse started since `stored`: more than 1 s after the stored start, as two reads of one start differ by at
    /// most 1 s.
    fn has_started_since(&self, stored: &Seen) -> bool {
        self.boot_id != stored.boot_id || self.clickhouse_start > stored.clickhouse_start + 1
    }

    /// The kernel under ClickHouse is another one than at `stored`, so what no sync had put on the disk is gone. A stop
    /// of ClickHouse alone, also a kill, loses nothing that it wrote: the kernel keeps it. A clock that was set makes
    /// one boot look like two, never two like one.
    fn has_booted_since(&self, stored: &Seen) -> bool {
        let same = |a: i64, b: i64| (a - b).abs() <= CLOCK_S;
        let kernel = self.kernel_start.zip(stored.kernel_start);
        self.boot_id != stored.boot_id || !kernel.is_some_and(|(a, b)| same(a, b))
    }
}

/// The checkpoint of the job row `repair` (docs/spec/data.md#unclean-stop).
#[derive(Deserialize, Serialize)]
struct Checkpoint {
    #[serde(flatten)]
    seen: Seen,
    /// The broken parts of the derived tables at the last start, `<table>/<part>`. A check queues a rebuild only for a
    /// part that is not here, so a part that stays set aside does not rebuild its table again at every start.
    #[serde(default)]
    broken: Vec<String>,
    /// Of the last sync that ended well (`synced`); `None` before the first.
    #[serde(default)]
    on_disk: Option<Blocks>,
    /// `on_disk` as the last boot found it, while the ClickHouse of that boot runs: it reads the parts that a merge had
    /// replaced behind its start, and sets one that the stop cut aside after the check of the start.
    #[serde(default)]
    at_boot: Option<Blocks>,
    /// One call covers every table of an epoch, the locators too (`EpochSync::Once`), and `on_disk` is of such a call.
    #[serde(default)]
    one_call: bool,
    /// The parts that this repair took out of a table, `<table>/<part>` (`take_out`): ClickHouse gives no reason for them.
    #[serde(default)]
    taken: Vec<String>,
    #[serde(default)]
    looks: Looks,
}

/// What `take_out` keeps from one tick to the next.
#[derive(Clone, Default, Deserialize, Serialize)]
struct Looks {
    /// The time of the last error of ClickHouse that a tick read, Unix seconds.
    read_to: u32,
    /// The last look, Unix ms, and the wait after it: 0 after one that took a part.
    at_ms: i64,
    wait_ms: i64,
}

impl Looks {
    /// The wait after a look that took nothing, and the longest one: each such look in a row doubles it (start values). A
    /// damaged part that stays for a person gives an error at each read and each merge, and a look reads every part in
    /// doubt.
    const FIRST_MS: i64 = 10_000;
    const LONGEST_MS: i64 = 600_000;

    /// A clock that was set back ends the wait.
    fn waits(&self, now_ms: i64) -> bool {
        (0..self.wait_ms).contains(&(now_ms - self.at_ms))
    }

    fn done(&mut self, took: usize, now_ms: i64) {
        self.at_ms = now_ms;
        self.wait_ms = match took {
            0 => (2 * self.wait_ms).clamp(Looks::FIRST_MS, Looks::LONGEST_MS),
            _ => 0,
        };
    }
}

impl Checkpoint {
    /// What was on the disk when the host stopped, for the parts that ClickHouse sets aside in its run `now`; `None` when
    /// the host did not stop before that run.
    fn before_the_cut(&self, now: &Seen) -> Option<&Blocks> {
        if now.has_booted_since(&self.seen) {
            self.on_disk.as_ref()
        } else if now.has_started_since(&self.seen) {
            None
        } else {
            self.at_boot.as_ref()
        }
    }
}

/// By table, a block number: every part whose blocks are at or below it was on the disk when a sync ended.
#[derive(Clone, Debug, Default, PartialEq, Eq, Deserialize, Serialize)]
#[serde(transparent)]
pub struct Blocks(BTreeMap<String, i64>);

/// The boot id of this host (`BOOT_ID`).
pub fn boot_id() -> std::io::Result<String> {
    std::fs::read_to_string(BOOT_ID).map(|s| s.trim().to_owned())
}

/// The insert days of the last 24 h at `now_ms`, for each locator, in the order of `Writer`'s marks: an epoch of collect
/// that marks the same days waits for that transaction, never in a cycle with it.
fn last_day(now_ms: i64) -> Vec<(Locator, i32)> {
    let days = i32::from(day(now_ms - DAY_MS))..=i32::from(day(now_ms));
    in_order(days.flat_map(|d| LOCATORS.map(|l| (l, d))))
}

/// A part that ClickHouse found broken and set aside, of the table `table` in this database.
#[derive(Clone, Debug, clickhouse::Row, Deserialize)]
pub(super) struct Broken {
    pub(super) table: String,
    name: String,
    /// Empty for a folder whose name ClickHouse cannot read.
    partition: String,
    first: Option<i64>,
    /// Of the storage policy `record`: no rebuild gives its rows again.
    pub(super) record: bool,
    taken: bool,
}

impl Broken {
    /// Whether rows of an acknowledged write are gone with it. Every such write was on the disk before its
    /// acknowledgement, or `collect` sends it again, and ClickHouse syncs a merged part before it takes the place of its
    /// sources: so a stop of the host breaks only parts that are newer than the last sync. `on_disk` is `None` when the
    /// host did not stop, so nothing that was written is lost, or when no sync is known.
    /// A run of the ranking is whole or gone, so each broken part of one counts.
    fn is_loss(&self, on_disk: Option<&Blocks>) -> bool {
        // Nobody can say what an unreadable part held.
        if self.taken || OF_A_RUN.contains(&self.table.as_str()) {
            return true;
        }
        let (Some(on_disk), Some(first)) = (on_disk, self.first) else {
            return true;
        };
        on_disk
            .0
            .get(&self.table)
            .is_some_and(|last| first <= *last)
    }
}

/// The parts that ClickHouse set aside as broken: the losses, then the others (`Broken::is_loss`), which the next check
/// removes. `on_disk`: `Checkpoint::before_the_cut`. Not those of a table that a step fills, as the next step makes it new
/// (docs/spec/statistics.md#settle), nor those of `derived_state`, which nothing rebuilds: its inserts are synced, so only
/// the part of a merge breaks there, and the engine still has the parts that it merged.
async fn set_aside(
    store: &Store,
    on_disk: Option<&Blocks>,
    taken: &[String],
) -> Result<(Vec<Broken>, Vec<Broken>), Error> {
    let broken: Vec<Broken> = store
        .clickhouse()
        .query(
            "SELECT table, name, ifNull(partition_id, '') AS partition, min_block_number AS first, \
               table IN (SELECT name FROM system.tables \
                 WHERE database = currentDatabase() AND storage_policy = 'record') AS record, \
               has(?, concat(table, '/', name)) AS taken \
             FROM system.detached_parts WHERE database = currentDatabase() \
               AND (startsWith(reason, 'broken') OR startsWith(reason, 'unexpected') OR taken) \
               AND table != 'derived_state' AND NOT arrayExists(e -> endsWith(table, e), ?) \
             ORDER BY table, name",
        )
        .bind(taken)
        .bind(OF_A_STEP.as_slice())
        .fetch_all()
        .await
        .map_err(ch_error("read the detached parts"))?;
    Ok(broken.into_iter().partition(|part| part.is_loss(on_disk)))
}

/// The parts of the record that ClickHouse set aside and that held acknowledged rows.
pub(super) async fn lost_of_record(store: &Store) -> Result<u64, Error> {
    let stored = checkpoint(store).await?;
    let on_disk = match (boot_id(), &stored) {
        (Ok(id), Some(stored)) => {
            let now = Seen::now(store.clickhouse(), &id).await?;
            stored.before_the_cut(&now)
        }
        _ => None,
    };
    let taken = stored.as_ref().map_or(&[][..], |c| &c.taken);
    let (lost, _) = set_aside(store, on_disk, taken).await?;
    Ok(count(lost.iter().filter(|part| part.record).count()))
}

/// The codes of ClickHouse for a file that it cannot read: too short, or with a wrong size, sum, codec or mark.
const UNREADABLE: [i32; 8] = [32, 33, 39, 40, 228, 246, 271, 432];

fn says_no_part(e: &clickhouse::error::Error) -> bool {
    matches!(e, clickhouse::error::Error::BadResponse(text) if text.starts_with("Code: 232"))
}

/// Takes the parts out of their tables that ClickHouse can no longer read, but only those that an insert made and that no
/// call may have covered: on a disk that refused a write such a part is gone, and each read and each merge that meets it
/// fails for ever. A new error of ClickHouse starts the look: one of `UNREADABLE`, or one that names such a part. Then
/// `CHECK TABLE` reads all of them, as ClickHouse keeps the message of most errors with no name of a file (a wrong size, a
/// file cut short), and a disk that refused one write refused more. The names go into the checkpoint first, so a part
/// that is out is always counted. A damaged part that was on the disk stays for a person: it is a fault of the disk. After
/// a look that takes nothing no error is read for a while (`Looks`), so one that comes meanwhile is read then.
async fn take_out(
    store: &Store,
    stored: &mut Checkpoint,
    now: SystemTime,
) -> Result<Vec<String>, Error> {
    #[derive(clickhouse::Row, Deserialize)]
    struct Said {
        at: u32,
        is_unreadable: bool,
        message: String,
    }
    #[derive(clickhouse::Row, Deserialize)]
    struct Doubted {
        table: String,
        name: String,
        path: String,
    }
    const OF_A_FILE: &str = "/store/";
    if stored.looks.waits(unix_ms(now)) {
        return Ok(Vec::new());
    }
    let ch = store.clickhouse();
    let said: Vec<Said> = ch
        .query(
            "SELECT toUnixTimestamp(last_error_time) AS at, has(?, code) AS is_unreadable, last_error_message AS message \
             FROM system.errors WHERE at > ? AND (is_unreadable OR position(message, ?) > 0)",
        )
        .bind(UNREADABLE.as_slice())
        .bind(stored.looks.read_to)
        .bind(OF_A_FILE)
        .fetch_all()
        .await
        .map_err(ch_error("read the last errors of ClickHouse"))?;
    let Some(last) = said.iter().map(|e| e.at).max() else {
        return Ok(Vec::new());
    };
    stored.looks.read_to = last;
    // Not a statistics table, whose inserts ClickHouse syncs, nor a table of a step, also of a prune: what went out of it
    // would be missing in the table that takes its rows.
    let doubted: Vec<Doubted> = ch
        .query(
            "SELECT table, name, path FROM system.parts \
             WHERE database = currentDatabase() AND active AND min_block_number = max_block_number AND level <= 1 \
               AND (has(?, table) OR table IN (SELECT name FROM system.tables \
                 WHERE database = currentDatabase() AND storage_policy = 'record')) \
               AND NOT arrayExists(e -> endsWith(table, e), ?) ORDER BY table, name",
        )
        .bind(
            REBUILT
                .iter()
                .map(|l| l.as_str())
                .chain(view_tables::TABLES)
                .collect::<Vec<_>>(),
        )
        .bind(OF_A_STEP.as_slice())
        .fetch_all()
        .await
        .map_err(ch_error("read the parts in doubt"))?;
    let is_of_them = |e: &Said| match e.message.contains(OF_A_FILE) {
        true => doubted.iter().any(|p| e.message.contains(&p.path)),
        false => e.is_unreadable,
    };
    if !said.iter().any(is_of_them) {
        return Ok(Vec::new());
    }
    let mut damaged = Vec::new();
    for part in &doubted {
        let good = ch
            .query(&format!("CHECK TABLE `{}` PART ?", part.table))
            .bind(&part.name)
            .with_setting("check_query_single_value_result", "1")
            .fetch_one::<u8>()
            .await;
        match good {
            Ok(1) => {}
            Ok(_) => damaged.push(part),
            // A merge took it, which had to read it whole.
            Err(e) if says_no_part(&e) => {}
            Err(e) => return Err(ch_error("check a part in doubt")(e)),
        }
    }
    let took: Vec<String> = damaged
        .iter()
        .map(|p| format!("{}/{}", p.table, p.name))
        .collect();
    stored.looks.done(took.len(), unix_ms(now));
    for part in &took {
        // A run that stopped before it took the part out has it there already.
        if !stored.taken.contains(part) {
            stored.taken.push(part.clone());
        }
    }
    job::set_position(store.postgres(), JOB, &json(stored), now).await?;
    for part in damaged {
        ch.query(&format!("ALTER TABLE `{}` DETACH PART ?", part.table))
            .bind(&part.name)
            .execute()
            .await
            .map_err(ch_error("take a damaged part out of its table"))?;
    }
    Ok(took)
}

/// The blocks of now, once they are on the disk: after a power cut they tell a damaged part from one that the cut took
/// (`Broken::is_loss`). It borrows nothing: a slow disk holds this future and no tick.
pub fn synced(store: &Store) -> impl Future<Output = Result<Blocks, Error>> + Send + use<> {
    let (ch, disk) = (store.clickhouse().clone(), store.disk().clone());
    async move {
        let since = disk.since();
        let rows: Vec<(String, i64)> = ch
            .query(
                "SELECT table, max(max_block_number) FROM system.parts \
                 WHERE database = currentDatabase() AND active GROUP BY table",
            )
            .fetch_all()
            .await
            .map_err(ch_error("read the parts"))?;
        disk.sync(since).await?;
        Ok(Blocks(rows.into_iter().collect()))
    }
}

/// What one check did.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Checked {
    /// The marks written; a day already marked keeps its mark.
    pub marked: u64,
    /// The parts that ClickHouse set aside and that held nothing acknowledged, `<table>/<part>`, removed.
    pub cut: Vec<String>,
    /// The parts that ClickHouse could not read any more, `<table>/<part>`, taken out of their tables.
    pub took: Vec<String>,
    /// The `rebuild:<table>` jobs queued for broken parts of derived tables.
    pub queued: Vec<String>,
    /// The runs of the ranking that lost a part, dropped whole.
    pub runs: BTreeSet<String>,
}

/// The check of each tick. It keeps `on_disk`, what the last `synced` gave, `None` while none ended.
///
/// When ClickHouse or the host started since the last check (`Seen::has_started_since`), and when no check has run yet:
/// - the last 24 h of each locator are marked, but only after a new boot (`Seen::has_booted_since`), and only where no
///   call covers the locators, as no insert into them is synced then;
/// - `view_tables` is filled again, as a stop can come between a row and what its view writes.
///
/// At each tick, as ClickHouse reads old parts behind its start:
/// - the broken parts that held nothing acknowledged are removed (`Broken::is_loss`);
/// - each derived table with another broken part gets a `rebuild:<table>` job. Such a part of a locator can hold the rows
///   of any insert day, so the state of the table is `rebuilding` from here on (`rebuild::lost`), as is that of a
///   statistics table, whose numbers lack the rows of the part (`rebuild::statistics_lost`). A lost part of a record
///   table is `doctor`'s (`RecordPartBroken`), as no rebuild gives its rows;
/// - a run of the ranking that lost a part loses its other rows too, so that no surface shows a ranking with holes, and
///   maintain computes a new one (docs/spec/statistics.md#rank).
///
/// The jobs, the states and the new checkpoint are one transaction, so a run that stops before its end leaves the old
/// checkpoint and the next run does it all again. A tick with nothing new writes nothing. `boot_id`: `boot_id()`; `now`: the clock of the host.
pub async fn run(
    store: &Store,
    boot_id: &str,
    on_disk: Option<Blocks>,
    now: SystemTime,
) -> Result<Checked, Error> {
    open_postgres(store).await?;
    let ch = store.clickhouse();
    let now_seen = Seen::now(ch, boot_id).await?;
    let mut stored = checkpoint(store).await?;
    let took = match &mut stored {
        Some(c) => take_out(store, c, now).await?,
        None => Vec::new(),
    };
    let is_start = stored
        .as_ref()
        .is_none_or(|c| now_seen.has_started_since(&c.seen));
    let of_a_view = |part: &String| {
        view_tables::TABLES
            .iter()
            .any(|t| part.starts_with(&format!("{t}/")))
    };
    if is_start || took.iter().any(of_a_view) {
        view_tables::fill(ch, now).await?;
    }
    let is_whole = match &stored {
        // The form of now too: with synced inserts since the last tick, no call covered the locators of that time.
        Some(c) => !now_seen.has_booted_since(&c.seen) || (c.one_call && one_call(store).await?),
        None => one_call(store).await?,
    };
    let marks = if is_whole {
        Vec::new()
    } else {
        last_day(unix_ms(now))
    };
    let at_boot = stored.as_ref().and_then(|c| c.before_the_cut(&now_seen));
    let at_boot = at_boot.cloned();
    let (taken, looks) = stored
        .as_ref()
        .map(|c| (c.taken.clone(), c.looks.clone()))
        .unwrap_or_default();
    let (lost, cut) = set_aside(store, at_boot.as_ref(), &taken).await?;
    for part in &cut {
        ch.query(&format!(
            "ALTER TABLE `{}` DROP DETACHED PART ? SETTINGS allow_drop_detached = 1",
            part.table
        ))
        .bind(&part.name)
        .execute()
        .await
        .map_err(ch_error("remove a part that a stop cut"))?;
    }
    let broken: Vec<&Broken> = lost
        .iter()
        .filter(|p| !p.record && !view_tables::TABLES.contains(&p.table.as_str()))
        .collect();
    let named = |p: &Broken| format!("{}/{}", p.table, p.name);
    let parts: Vec<String> = broken.iter().map(|p| named(p)).collect();
    let is_known = stored.as_ref().is_some_and(|c| c.broken == parts);
    if !is_start && is_known {
        if let (Some(mut kept), Some(_)) = (stored, &on_disk) {
            kept.on_disk = on_disk;
            kept.one_call = one_call(store).await?;
            job::set_position(store.postgres(), JOB, &json(&kept), now).await?;
        }
        return Ok(Checked {
            cut: cut.iter().map(named).collect(),
            took,
            ..Checked::default()
        });
    }
    let (before, kept, was_one_call) = stored
        .map(|c| (c.broken, c.on_disk, c.one_call))
        .unwrap_or_default();
    let new = broken
        .iter()
        .zip(&parts)
        .filter(|(_, part)| !before.contains(part))
        .map(|(broken, _)| *broken);
    let (of_runs, of_tables): (Vec<&Broken>, Vec<&Broken>) =
        new.partition(|p| OF_A_RUN.contains(&p.table.as_str()));
    let runs: BTreeSet<String> = of_runs
        .iter()
        .map(|p| p.partition.clone())
        .filter(|run| !run.is_empty())
        .collect();
    for run in &runs {
        for table in OF_A_RUN {
            lost::empty(ch, table, run).await?;
        }
    }
    let mut queued: Vec<String> = of_tables
        .iter()
        .map(|p| format!("rebuild:{}", p.table))
        .collect();
    queued.dedup();
    let checkpoint = Checkpoint {
        seen: now_seen,
        broken: parts,
        one_call: match on_disk {
            Some(_) => one_call(store).await?,
            None => was_one_call,
        },
        on_disk: on_disk.or(kept),
        at_boot,
        taken,
        looks,
    };
    let checkpoint = json(&checkpoint);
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
        cut: cut.iter().map(named).collect(),
        took,
        queued,
        runs,
    })
}

async fn one_call(store: &Store) -> Result<bool, Error> {
    Ok(EpochSync::read(store.clickhouse()).await? == Some(EpochSync::Once))
}

/// A struct of strings and numbers always serializes.
fn json(checkpoint: &Checkpoint) -> serde_json::Value {
    serde_json::to_value(checkpoint).unwrap_or_default()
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
    /// The rebuild has the mark, and has read nothing yet.
    Taken,
    /// The rows of the day are in the locator; every reader still sees the mark.
    Inserted,
}

/// Rebuilds each marked insert day of each locator from `events`, then deletes its mark (docs/spec/data.md#locators).
/// Returns the marks it removed, in the order of `marked_day::list`. A day that fails keeps its mark, the next ones
/// have their turn, and the first error is the answer. The marks of a locator that needs a whole rebuild stay: that
/// rebuild closes them at its start, and until then they are the sign that the table lacks rows (`rebuild::whole`).
///
/// With a `disk_free_min` it runs on the go-ahead of the governor (docs/spec/flow.md#give-up-order, step 3): it asks
/// before each day and ends at the first one that gets none, whose mark stays. `hooks` act at the first mark's
/// `DayStep`s; a `Kill` returns there as a kill of the role would: the mark stays.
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

/// The day `mark.ins` of `mark.tbl`. The chain marks a skipped day in its epoch transaction, after the `events` step. So
/// the rebuild first takes the mark (`marked_day::take`), then reads: the bodies of each skip before that are in
/// `events`, and a skip after it leaves a mark of its own, which the next run takes. No transaction is open while the
/// rebuild writes or waits for the disk, so no epoch of live waits for it.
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
    let since = store.disk().since();
    let ch = bulk::limited(store.clickhouse());
    let pg = connection.client().await?;
    let rows = Rows::of(pg, tbl).await?;
    marked_day::take(pg, tbl, ins).await?;
    if hooks.halted(|s| *s == DayStep::Taken).await {
        return Ok(false);
    }
    let at = format!("rebuild the insert day {ins} of {}", tbl.as_str());
    let of_day = rows.insert(&format!("ins = ? AND {OF_PART}"));
    let bind = |query: Query| query.bind(ins);
    insert_in_parts(&ch, ids, "repair", &of_day, bind, &at).await?;
    store.disk().sync(since).await?;
    if hooks.halted(|s| *s == DayStep::Inserted).await {
        return Ok(false);
    }
    marked_day::close(connection.client().await?, tbl, ins).await?;
    Ok(true)
}

#[cfg(test)]
mod tests {
    use super::{Blocks, Broken, Looks, Seen};

    // Property: the wait after a look that takes nothing is 10 s, doubles with each such look in a row up to 10 min, and
    // is gone after one that takes a part; a clock that was set back does not make it longer. Source of truth:
    // docs/spec/data.md#unclean-stop, the seconds by hand.
    #[test]
    fn a_look_that_takes_nothing_doubles_the_wait() {
        let mut looks = Looks::default();
        assert!(!looks.waits(0));
        let mut now_ms = 1_000_000;
        for wait_s in [10, 20, 40, 80, 160, 320, 600, 600] {
            looks.done(0, now_ms);
            let end = now_ms + wait_s * 1_000;
            let of = |ms| looks.waits(ms);
            assert_eq!(
                [now_ms - 1, now_ms, end - 1, end].map(of),
                [false, true, true, false]
            );
            now_ms = end;
        }
        looks.done(1, now_ms);
        assert!(!looks.waits(now_ms));
        looks.done(0, now_ms);
        assert!(looks.waits(now_ms + 9_999) && !looks.waits(now_ms + 10_000));
    }

    // Property: ClickHouse started again when its start is more than 1 s after the stored one (the error of two reads)
    // or the kernel booted; the kernel booted when the boot id of this host is another one, when the kernel under
    // ClickHouse started more than 5 s away, or when nothing tells that start. Source of truth:
    // docs/spec/data.md#unclean-stop, the cases by hand.
    #[test]
    fn a_start_and_a_boot_are_told_apart() {
        let seen = |start, boot: &str, kernel| Seen {
            clickhouse_start: start,
            boot_id: boot.to_owned(),
            kernel_start: kernel,
        };
        let stored = seen(1_000, "a", Some(500));
        for (now, started, booted) in [
            (seen(1_000, "a", Some(500)), false, false),
            (seen(1_001, "a", Some(505)), false, false),
            (seen(999, "a", Some(495)), false, false),
            (seen(10, "a", Some(500)), false, false),
            (seen(1_002, "a", Some(500)), true, false),
            (seen(1_002, "a", Some(506)), true, true),
            (seen(1_002, "a", None), true, true),
            (seen(1_000, "b", Some(500)), true, true),
            (seen(10, "b", Some(500)), true, true),
        ] {
            assert_eq!(now.has_started_since(&stored), started, "{now:?}");
            assert_eq!(now.has_booted_since(&stored), booted, "{now:?}");
        }
    }

    // Property: a broken part is a loss when its first block is at or below the highest one that was on the disk;
    // also when nothing says what was on the disk, its name gives no block, it is of a run, or the repair took it out
    // itself. Source of truth:
    // docs/spec/data.md#unclean-stop, the cases by hand.
    #[test]
    fn a_broken_part_is_a_loss_by_its_blocks() {
        let part = |first| Broken {
            table: "events".to_owned(),
            name: String::new(),
            partition: "202612".to_owned(),
            first,
            record: true,
            taken: false,
        };
        let on_disk = Blocks([("events".to_owned(), 7)].into());
        for (first, is_loss) in [(Some(7), true), (Some(8), false), (None, true)] {
            let part = part(first);
            assert_eq!(part.is_loss(Some(&on_disk)), is_loss, "{part:?}");
            assert!(part.is_loss(None), "{part:?}");
        }
        let of_a_run = Broken {
            table: "rank".to_owned(),
            ..part(Some(8))
        };
        assert!(of_a_run.is_loss(Some(&on_disk)));
        let taken = Broken {
            taken: true,
            ..part(Some(8))
        };
        assert!(taken.is_loss(Some(&on_disk)));
        // The table had no part at all when its last sync ended.
        assert!(!part(Some(1)).is_loss(Some(&Blocks([("tags".to_owned(), 7)].into()))));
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
