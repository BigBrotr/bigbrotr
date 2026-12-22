//! Load test row 7 (docs/spec/code.md#load-row7): ClickHouse data on an 8 GiB volume (tests/load/row7.yaml), on a
//! stack of its own, with a written `disk_free_min`. The fed relays fill the volume with old events, one fed relay
//! floods events that only it gives, free disk falls past the history guard and the collection guard
//! (docs/spec/flow.md#disk), then `bigbrotr prune --before` drops the months of the fill and live resumes. The
//! harness reads the free disk, the governor row and the live subscriptions of the relays once a second.

use std::collections::HashMap;
use std::fmt::Write as _;
use std::io;
use std::path::Path;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::sync_channel;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use bigbrotr_core::doc::thousands;
use bigbrotr_core::{Event, Kind};
use secp256k1::Keypair;
use serde_json::{Value, json};

use super::ch::Ch;
use super::feed::{self, Copy, Skipped, Source};
use super::report::Measure;
use super::row0::Completeness;
use super::stack::{GOVERNOR, RELAY_STATUS, Shape, Stack};
use super::{
    Args, CORPUS_R, DURING, HARNESS, LIVE_BUDGET, NORMAL, RECORD, RELAYS, Relays, Run, civil,
    float, idle, now_ms, sample, watch,
};
use crate::fixtures::{self, splitmix64};

/// The size of the ClickHouse data volume (docs/EXIT.md#load-test, row 7).
pub const VOLUME_BYTES: u64 = 8 << 30;
/// `disk_free_min` of the row: a written size, because the 10 GB floor of `"auto"` is above the volume. The history
/// guard is at 5 GB of free disk, the collection guard at 4 GB, the engine refusal at 3 GB
/// (docs/spec/flow.md#disk); the ext4 file system of the volume leaves about 8.3 GB free.
pub const DISK_FREE_MIN: u64 = 3_000_000_000;
/// The governor tick (docs/spec/flow.md#credit).
const TICK_MS: u64 = 10_000;
/// A live subscription still open 2 ticks after its guard started is held: the time of "credit 0 within 2 ticks".
const GRACE_MS: u64 = 2 * TICK_MS;
/// The readings under the collection guard after its grace, before the prune.
const HOLD_MS: u64 = 3 * TICK_MS;
/// The seen-on-no-other value of docs/spec/flow.md#seen-on-no-other: the history guard closes the live subscriptions of
/// the relays above it.
const SEEN_ON_NO_OTHER_HIGH: f64 = 0.25;
/// One reading a second.
const READ_EVERY: Duration = Duration::from_secs(1);
/// The longest wait for the live subscriptions of the fed relays after `up`.
const LIVE_LIMIT_MS: u64 = 600_000;
/// The longest fill: free disk falls past both guards in it, or the row reports that it did not.
const FILL_LIMIT: Duration = Duration::from_secs(1800);
/// The longest wait for live to resume after the prune; a longer resume is reported as at least this.
const RESUME_LIMIT: Duration = Duration::from_secs(300);
/// The longest wait for the recovery of each gap after live resumed.
const GAPS_LIMIT_MS: u64 = 120_000;
/// The fill: events of this many bytes of content, at this rate, on the fed relays but the flood relay, one copy
/// each. Random characters of the base64 alphabet, so the volume fills by about 15 MB a second (estimate).
const FILL_CONTENT: usize = 96 * 1024;
const FILL_PER_S: f64 = 200.0;
/// The months of the fill: the 3 months before the month that the prune names, so the prune drops all of it.
const FILL_MONTHS: u32 = 3;
/// The flood relay: fed relay 0, with new events that no other relay gives, below its live token bucket of 500
/// events a second (docs/spec/collect.md#live), so its seen-on-no-other share is above `SEEN_ON_NO_OTHER_HIGH` from the
/// start. It holds them (`Relays::hold`): a copy that a guard or the pause limit leaves unread in its socket comes back
/// by the recovery of the gap, as from a relay of the network, and row 0 judges that.
const FLOOD: u16 = 0;
const FLOOD_PER_S: f64 = 450.0;
/// The events of one batch of a generated source; two batches wait ahead of the feed.
const BATCH: u64 = 50;
/// The key of the served lines of row 7 in the harness table `served`.
const SERVED_KEY: u32 = DURING + 7;

/// The free disk of each threshold of `disk_free_min` (docs/spec/flow.md#disk): a guard starts under its value and
/// ends above its value plus `above` (1/15 of `disk_free_min`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Guards {
    pub history: u64,
    pub collection: u64,
    pub above: u64,
}

pub fn guards(disk_free_min: u64) -> Guards {
    Guards {
        history: disk_free_min * 5 / 3,
        collection: disk_free_min * 4 / 3,
        above: disk_free_min / 15,
    }
}

/// One reading of the row.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Reading {
    pub ms: u64,
    /// Free bytes of the ClickHouse data volume: `free_space` of the disk `default` in `system.disks`.
    pub free: u64,
    /// The `at` of the governor row in Unix ms (its tick) and its `credit`; `None` before its first tick.
    pub tick_ms: Option<u64>,
    pub credit: Option<i64>,
    /// The fed relays that hold a live subscription on the replay side (`Handle::live_subscriptions`).
    pub open: u64,
    /// Of those, the relays whose `seen_on_no_other` in `relay_status` is above `SEEN_ON_NO_OTHER_HIGH`.
    pub no_other_open: u64,
}

/// The guards as the readings show them.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Judged {
    /// The first reading under each guard: its time and free bytes.
    pub history: Option<(u64, u64)>,
    pub collection: Option<(u64, u64)>,
    /// The first governor tick after the history guard started that shows credit 0.
    pub credit_zero_tick: Option<u64>,
    /// The governor ticks after the history guard started, up to and with `credit_zero_tick`: the most that fit
    /// between the ticks read (`ticks_in`), so a tick that no reading saw counts too. `None` with no history guard,
    /// and with no such tick: a count of the ticks read would be a lower bound, which passes "at most 2" when the
    /// governor wrote fewer than 2 ticks after the guard started, so the row gets no measure and does not pass.
    pub credit_zero_ticks: Option<u64>,
    /// The most relays that a guard closes and that held a live subscription at one reading, from `GRACE_MS` after
    /// the guard started to its end: under the collection guard every relay, under the history guard the relays
    /// above the seen-on-no-other value. `None` with no such reading.
    pub live_held_at_guard: Option<u64>,
    /// The relays with a live subscription at the last reading before the history guard.
    pub live_before: u64,
}

/// The shortest time between two ticks of the governor of one collect: it ticks every `TICK_MS`, later only after a
/// tick that took longer (`MissedTickBehavior::Delay`, crates/store/src/governor.rs); tokio fires a tick up to 5 ms
/// late and keeps the time of the next, and the harness reads `at` in whole ms.
const SPACING_MS: u64 = TICK_MS - 10;

/// The most governor ticks in `(from, to]`, Unix ms, with a tick at `to` and each tick `SPACING_MS` after the one
/// before, so never fewer than the governor wrote there. `judge` passes as `from` the later of the start of the guard
/// and `SPACING_MS` - 1 after the tick read before `to`, and that start with no such tick. So each tick read that is
/// after the start of the guard counts one for each whole 9.99 s since the later of the tick read before it and
/// 9.989 s before that start (with no tick read before it, since 9.989 s before that start), and at least 1, so 2
/// from 19.98 s after that time and 3 from 29.97 s, also with every reading present. Counted from `SPACING_MS` - 1
/// after a tick of a governor on time, it is exact; counted from the tick itself it is one too many. It is too high
/// when the ticks leave room for more (a late governor); and from the start of the guard it is one too many, also on
/// time, when the last tick before that start came less than 10 ms times the ticks up to `to` before it.
fn ticks_in(from: u64, to: u64) -> u64 {
    to.saturating_sub(from + 1) / SPACING_MS + 1
}

/// The spans of the readings under a guard of `limit`: from the first reading under `limit` to the first reading
/// above `limit + above` after it, as times; an open span ends at `u64::MAX`.
pub fn spans(readings: &[Reading], limit: u64, above: u64) -> Vec<(u64, u64)> {
    let mut out = Vec::new();
    let mut from = None;
    for r in readings {
        match from {
            None if r.free < limit => from = Some(r.ms),
            Some(f) if r.free > limit + above => {
                out.push((f, r.ms));
                from = None;
            }
            _ => {}
        }
    }
    if let Some(f) = from {
        out.push((f, u64::MAX));
    }
    out
}

/// `Judged` of `readings` (in their order) against the guards `g`.
pub fn judge(readings: &[Reading], g: &Guards) -> Judged {
    let history = spans(readings, g.history, g.above);
    let collection = spans(readings, g.collection, g.above);
    let first = |spans: &[(u64, u64)]| {
        spans.first().and_then(|(from, _)| {
            readings
                .iter()
                .find(|r| r.ms == *from)
                .map(|r| (r.ms, r.free))
        })
    };
    let mut judged = Judged {
        history: first(&history),
        collection: first(&collection),
        ..Judged::default()
    };
    if let Some((at, _)) = judged.history {
        judged.live_before = readings
            .iter()
            .take_while(|r| r.ms < at)
            .last()
            .map_or(0, |r| r.open);
        // A reading that the engines did not answer leaves a tick unread, so each tick read after the start of the
        // guard counts the most ticks that fit since the tick read before it (a tick of before the guard too, also
        // one read after the start), or since the start.
        let (mut last, mut ticks) = (None, 0);
        for r in readings {
            let Some(tick) = r.tick_ms.filter(|t| Some(*t) > last) else {
                continue;
            };
            if tick > at {
                let from = last.map_or(at, |l| at.max(l + SPACING_MS - 1));
                ticks += ticks_in(from, tick);
                if r.credit == Some(0) {
                    judged.credit_zero_tick = Some(tick);
                    break;
                }
            }
            last = Some(tick);
        }
        judged.credit_zero_ticks = judged.credit_zero_tick.map(|_| ticks);
    }
    let inside = |spans: &[(u64, u64)], ms: u64| {
        spans
            .iter()
            .any(|(from, to)| ms >= from + GRACE_MS && ms < *to)
    };
    judged.live_held_at_guard = readings
        .iter()
        .filter_map(|r| {
            if inside(&collection, r.ms) {
                Some(r.open)
            } else if inside(&history, r.ms) {
                Some(r.no_other_open)
            } else {
                None
            }
        })
        .max();
    judged
}

/// The seconds from the end of the prune at `prune_end` to the first reading with `live_before` relays or more
/// holding a live subscription, and whether it came; with none, the seconds to the last reading.
pub fn resume_s(readings: &[Reading], prune_end: u64, live_before: u64) -> (f64, bool) {
    let since = |r: &Reading| float(r.ms - prune_end) / 1000.0;
    let mut after = readings.iter().filter(|r| r.ms >= prune_end);
    match after.find(|r| r.open >= live_before) {
        Some(r) => (since(r), true),
        None => (
            readings
                .last()
                .filter(|r| r.ms >= prune_end)
                .map_or(0.0, since),
            false,
        ),
    }
}

/// The bytes on disk of the active parts of `events` and `sightings` in `database` whose partition is a month
/// (`YYYYMM`) before `month`: what `prune --before` drops. The free disk is no measure of it: it also grows when
/// ClickHouse removes the parts that merges replaced, 8 min later (`old_parts_lifetime`), and a prune that removed
/// nothing showed 2.26 GB so.
pub fn month_bytes(ch: &Ch, database: &str, month: u32) -> io::Result<u64> {
    Ok(super::whole(ch.number(&format!(
        "SELECT sum(bytes_on_disk) FROM system.parts WHERE active AND database = '{database}' \
         AND table IN ('events', 'sightings') AND match(partition_id, '^[0-9]{{6}}$') \
         AND toUInt32(partition_id) < {month}"
    ))?))
}

/// What the row measured, as its measures take it.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Facts {
    pub volume_bytes: u64,
    pub judged: Judged,
    pub inserts_rejected: u64,
    pub prune_freed_bytes: u64,
    pub resume_s: f64,
    pub gaps_not_req: u64,
}

/// The measures of row 7 in the order of docs/spec/code.md#load-report; a measure that the readings could not give
/// is left out, so the row is not run.
pub fn measures(f: &Facts) -> Vec<(&'static str, f64)> {
    let j = &f.judged;
    let mut out = vec![
        ("volume_bytes", float(f.volume_bytes)),
        (
            "history_guard_reached",
            f64::from(u8::from(j.history.is_some())),
        ),
        (
            "collection_guard_reached",
            f64::from(u8::from(j.collection.is_some())),
        ),
    ];
    if let Some(n) = j.credit_zero_ticks {
        out.push(("credit_zero_ticks", float(n)));
    }
    if let Some(n) = j.live_held_at_guard {
        out.push(("live_held_at_guard", float(n)));
    }
    out.push(("inserts_rejected", float(f.inserts_rejected)));
    out.push(("prune_freed_bytes", float(f.prune_freed_bytes)));
    out.push(("resume_s", f.resume_s));
    out.push(("gaps_not_req", float(f.gaps_not_req)));
    out
}

/// The inserts into the database `database` that ClickHouse refused from `from_ms` on: an `INSERT` that ended with
/// the exception 243 (`NOT_ENOUGH_SPACE`: free disk under `min_free_disk_bytes_to_perform_insert`) or 252
/// (`TOO_MANY_PARTS`), from `system.query_log` once its buffer is written (`SYSTEM FLUSH LOGS`). Not
/// `RejectedInserts` of `system.events`: it counts only the refusals for too many parts; a refusal for free disk
/// left it unchanged (measured on ClickHouse 26.8).
pub fn rejected_inserts(ch: &Ch, database: &str, from_ms: u64) -> io::Result<u64> {
    ch.query("SYSTEM FLUSH LOGS")?;
    let n = ch.number(&format!(
        "SELECT count() FROM system.query_log WHERE event_time_microseconds >= fromUnixTimestamp64Milli({from_ms}) \
         AND type IN ('ExceptionBeforeStart', 'ExceptionWhileProcessing') AND query_kind = 'Insert' \
         AND exception_code IN (243, 252) AND has(databases, '{database}')"
    ))?;
    Ok(super::whole(n))
}

/// The live sessions of fed relays that ended `interrupted` in `[from_ms, to_ms)` with no recovery after them: a
/// `req` session of the relay that started at or after the end of the live session, with no `limit` in its filter,
/// and whose `since` and `until` hold that end (docs/spec/collect.md#live, "Recovery after a gap").
pub fn gaps_not_req(ch: &Ch, record: &str, from_ms: u64, to_ms: u64) -> io::Result<u64> {
    let n = ch.number(&format!(
        "SELECT count() FROM (SELECT l.relay, l.ended, \
          max(r.started >= l.ended AND NOT JSONHas(r.filter, 'limit') \
              AND JSONExtractUInt(r.filter, 'since') <= toUnixTimestamp(l.ended) \
              AND JSONExtractUInt(r.filter, 'until') >= toUnixTimestamp(l.ended)) AS recovered \
         FROM (SELECT relay, ended FROM {record}.sessions FINAL WHERE method = 'live' AND status = 'interrupted' \
               AND ended >= fromUnixTimestamp64Milli({from_ms}) AND ended < fromUnixTimestamp64Milli({to_ms})) AS l \
         LEFT JOIN (SELECT relay, started, filter FROM {record}.sessions FINAL WHERE method = 'req') AS r \
           ON l.relay = r.relay \
         GROUP BY l.relay, l.ended) WHERE recovered = 0"
    ))?;
    Ok(super::whole(n))
}

/// The first second (UTC) of the month `k` months before the month of `now_s`, and the month as `YYYY-MM`.
pub fn month_before(now_s: u64, k: u32) -> (u64, String) {
    let (date, _) = civil(now_s * 1000);
    let year: i64 = date[..4].parse().unwrap_or(1970);
    let month: i64 = date[5..7].parse().unwrap_or(1);
    let index = year * 12 + (month - 1) - i64::from(k);
    let (y, m) = (index.div_euclid(12), index.rem_euclid(12) + 1);
    // Days from 1970-01-01 to the first of the month (H. Hinnant's days_from_civil).
    let yy = if m <= 2 { y - 1 } else { y };
    let era = yy.div_euclid(400);
    let yoe = yy - era * 400;
    let doy = (153 * ((m + 9) % 12) + 2) / 5;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    let days = era * 146_097 + doe - 719_468;
    (
        u64::try_from(days * 86_400).unwrap_or(0),
        format!("{y:04}-{m:02}"),
    )
}

/// What row 7 gave on its stack.
pub struct Ran {
    /// The measures, or why the row did not run.
    pub measures: Result<Vec<(&'static str, f64)>, String>,
    /// Row 0 `during` 7: the copies of the flood relay from the start of the fill.
    pub completeness: Completeness,
    pub facts: Facts,
    /// The month that the prune named, how the prune ended, and how long it took.
    pub prune: String,
    pub resumed: bool,
    /// The collect of its stack after `up`, and its idle reading.
    pub start: idle::Reading,
    pub idle: idle::Idle,
    /// The OOM kills of collect and ClickHouse on its stack.
    pub oom: (u64, u64),
    /// Its samples, for `metrics.parquet`.
    pub(super) samples: Vec<sample::Sample>,
}

/// Row 7 on a stack of its own in `work/row7`, with the stack `shape` of the run. The volume file and the stack are
/// removed at the end.
pub async fn run(args: &Args, work: &Path, compose: &Path, shape: &Shape) -> io::Result<Ran> {
    let dir = work.join("row7");
    std::fs::create_dir_all(&dir)?;
    let result = run_in(args, &dir, compose, shape).await;
    let removed = std::fs::remove_dir_all(&dir);
    let ran = result?;
    removed?;
    Ok(ran)
}

async fn run_in(args: &Args, dir: &Path, compose: &Path, shape: &Shape) -> io::Result<Ran> {
    // A sparse file: it takes the disk that ClickHouse writes, at most the size of the volume.
    let volume = dir.join("volume");
    std::fs::create_dir_all(&volume)?;
    std::fs::File::create(volume.join("volume.img"))?.set_len(VOLUME_BYTES)?;
    let mut net = Relays::spawn(NORMAL, &dir.join("served.log"), None, LIVE_BUDGET).await?;
    net.hold(usize::from(FLOOD));
    let urls: Vec<String> = (0..NORMAL).map(|i| net.registry_url(i)).collect();
    let ips: Vec<_> = (0..NORMAL).map(|i| net.ip(i)).collect();
    let share = CORPUS_R / float(u64::try_from(RELAYS).unwrap_or(1));
    let overlay = compose
        .parent()
        .unwrap_or_else(|| Path::new("."))
        .join("row7.yaml");
    let mut stack =
        Stack::prepare(compose, dir, &urls, &ips, args.memory(), share)?.and_file(&overlay);
    stack.set_env("BB_LOAD_VOLUME_DIR", volume.display().to_string());
    let now_s = now_ms() / 1000;
    let (cut_s, month) = month_before(now_s, 2);
    let (fill_s, _) = month_before(now_s, 2 + FILL_MONTHS);
    // History asks from the month of the prune on, so the prune may drop the months before it
    // (docs/spec/config.md#prune); the live copies of the fill, older than that, are kept.
    stack.add_keys(
        &format!("since = \"{month}-01\""),
        &format!("disk_free_min = \"{}GB\"", DISK_FREE_MIN / 1_000_000_000),
    )?;
    if let Err(e) = stack.up(shape) {
        let logs = stack
            .run(&["logs", "--no-color", "--tail", "5", "clickhouse"])
            .unwrap_or_default();
        let _ = stack.down();
        return Err(io::Error::other(format!(
            "row 7: {e}; clickhouse: {}",
            logs.trim()
        )));
    }
    let started_ms = now_ms();
    let ready = engine_refusal(&stack)
        .and_then(|()| volume_size(&stack))
        .and_then(|bytes| {
            Ok((
                bytes,
                idle::reading(&stack, "collect")?,
                watch(&stack, started_ms)?,
            ))
        });
    let (volume_bytes, start, watches) = match ready {
        Ok(v) => v,
        Err(e) => {
            let _ = stack.down();
            return Err(e);
        }
    };
    let result = measure(&stack, &net, (fill_s, cut_s), &month, volume_bytes).await;
    let ended_ms = now_ms();
    let [collect, clickhouse] = watches;
    let oom = collect
        .end(ended_ms, &[])
        .and_then(|c| Ok((c, clickhouse.end(ended_ms, &[])?)));
    let down = stack.down();
    let m = result?;
    let oom = oom?;
    down?;
    Ok(Ran {
        measures: m.measures,
        completeness: m.completeness,
        facts: m.facts,
        prune: m.prune,
        resumed: m.resumed,
        start,
        idle: m.idle,
        oom,
        samples: m.samples,
    })
}

/// What `measure` gave: `Ran` but the start reading and the OOM kills, which are of the stack.
struct Measured {
    measures: Result<Vec<(&'static str, f64)>, String>,
    completeness: Completeness,
    facts: Facts,
    prune: String,
    resumed: bool,
    idle: idle::Idle,
    samples: Vec<sample::Sample>,
}

/// The engine refusal at `DISK_FREE_MIN` on each record table, as maintain writes it from `disk_free_min`
/// (docs/spec/flow.md#disk): `migrate` leaves it at 0, and the maintain jobs that write it are not in this build.
fn engine_refusal(stack: &Stack) -> io::Result<()> {
    let ch = Ch::parse(&stack.ch_url())?;
    let tables = ch.query(&format!(
        "SELECT name FROM system.tables WHERE database = '{RECORD}' AND storage_policy = 'record' FORMAT TSV"
    ))?;
    if tables.trim().is_empty() {
        return Err(io::Error::other("row 7: no record table in the database"));
    }
    for table in tables.lines() {
        ch.query(&format!(
            "ALTER TABLE {RECORD}.`{table}` MODIFY SETTING min_free_disk_bytes_to_perform_insert = {DISK_FREE_MIN}"
        ))?;
    }
    Ok(())
}

/// The bytes of the block device under the data folder of ClickHouse: the loop device of tests/load/row7.yaml. The
/// image declares the folder a volume, so Docker mounts one there first and the loop device sits on top of it: `df`
/// names the mount in force, `findmnt` both.
fn volume_size(stack: &Stack) -> io::Result<u64> {
    let out = stack.run(&[
        "exec",
        "-T",
        "clickhouse",
        "sh",
        "-c",
        "blockdev --getsize64 \"$(df --output=source /var/lib/clickhouse | tail -n 1)\"",
    ])?;
    out.trim()
        .parse()
        .map_err(|e| io::Error::other(format!("row 7: the size of the volume: {e}: {out}")))
}

/// The row on the running stack: the live subscriptions first, then the fill and the flood until the collection
/// guard held, the prune, the resume, the recovery of each gap, row 0 of the copies of the flood relay, then the idle
/// reading once no relay can send.
async fn measure(
    stack: &Stack,
    net: &Relays,
    (fill_s, cut_s): (u64, u64),
    month: &str,
    volume_bytes: u64,
) -> io::Result<Measured> {
    let mut run = Run::start(stack, net, None)?;
    let ch = run.ch.clone();
    let t0 = now_ms();
    let all = u64::try_from(net.len()).unwrap_or(0);
    while open(net) < all && now_ms() < t0 + LIVE_LIMIT_MS {
        tokio::time::sleep(READ_EVERY).await;
    }
    let from_ms = now_ms();
    let index: HashMap<String, usize> = (0..net.len()).map(|i| (net.served_url(i), i)).collect();
    let readings = Mutex::new(Vec::new());
    let done = AtomicBool::new(false);
    let g = guards(DISK_FREE_MIN);
    let script = async {
        let mut fill = generated(move |i, keys| fill_event(i, keys, fill_s, cut_s));
        let mut flood = generated(flood_event);
        tokio::select! {
            _ = async {
                tokio::join!(
                    feed::feed(net, &mut fill, FILL_PER_S, FILL_LIMIT),
                    feed::feed(net, &mut flood, FLOOD_PER_S, FILL_LIMIT)
                )
            } => {}
            () = until(&readings, |rs| {
                let last = rs.last().map_or(0, |r| r.ms);
                judge(rs, &g).collection.is_some_and(|(at, _)| last >= at + GRACE_MS + HOLD_MS)
            }) => {}
        }
        drop(fill);
        let yyyymm: u32 = month.replace('-', "").parse().map_err(io::Error::other)?;
        let held = month_bytes(&ch, RECORD, yyyymm)?;
        let prune_start = now_ms();
        let pruned = {
            let (stack, m) = (stack.clone(), month.to_owned());
            tokio::task::spawn_blocking(move || {
                stack.run(&[
                    "run",
                    "--rm",
                    "--no-deps",
                    "-T",
                    "migrate",
                    "prune",
                    "--before",
                    &m,
                    &format!("--confirm={m}"),
                ])
            })
            .await
            .map_err(io::Error::other)?
        };
        let prune_end = now_ms();
        let freed = match pruned {
            Ok(_) => held.saturating_sub(month_bytes(&ch, RECORD, yyyymm)?),
            Err(_) => 0,
        };
        let live_before = judge(&crate::lock(&readings), &g).live_before;
        tokio::select! {
            _ = feed::feed(net, &mut flood, FLOOD_PER_S, RESUME_LIMIT) => {}
            () = until(&readings, |rs| rs.last().is_some_and(|r| r.ms >= prune_end && r.open >= live_before)) => {}
        }
        let gaps_end = now_ms() + GAPS_LIMIT_MS;
        let gaps = loop {
            let gaps = gaps_not_req(&ch, RECORD, from_ms, prune_end)?;
            if gaps == 0 || now_ms() >= gaps_end {
                break gaps;
            }
            feed::feed(net, &mut flood, FLOOD_PER_S, TICK).await;
        };
        drop(flood);
        // Row 0 of the flood relay alone: the fill is older than the window of any recovery (`since` = the start
        // of the gap less 120 s, docs/spec/collect.md#live), so a copy of it that a guard closes unread comes back
        // by no path of collect, and the prune drops its months.
        let flood = format!(
            "relay = (SELECT relay FROM {HARNESS}.relay_map WHERE url = '{}')",
            net.served_url(usize::from(FLOOD))
        );
        let (complete, _, _) = run.settle(SERVED_KEY, from_ms, &flood).await?;
        let prune = match &pruned {
            Ok(_) => format!(
                "prune --before {month}: exit 0 in {:.1} s",
                float(prune_end - prune_start) / 1000.0
            ),
            Err(e) => format!("prune --before {month} failed: {e}"),
        };
        Ok::<_, io::Error>((complete, prune_end, freed, prune, gaps))
    };
    let ((), scripted) = tokio::join!(read_loop(&ch, net, &index, &readings, &done), async {
        let r = script.await;
        done.store(true, Ordering::Relaxed);
        r
    });
    let (completeness, prune_end, freed, prune, gaps) = scripted?;
    let readings = crate::lock(&readings).clone();
    let judged = judge(&readings, &g);
    let (resume, resumed) = resume_s(&readings, prune_end, judged.live_before);
    let facts = Facts {
        volume_bytes,
        inserts_rejected: rejected_inserts(&ch, RECORD, t0)?,
        prune_freed_bytes: freed,
        resume_s: resume,
        gaps_not_req: gaps,
        judged,
    };
    let measures = if facts.judged.history.is_some() {
        Ok(measures(&facts))
    } else {
        Err(format!(
            "free disk did not fall under the history guard ({} B) in the fill; its low {} B",
            g.history,
            readings.iter().map(|r| r.free).min().unwrap_or(0)
        ))
    };
    net.stop().await;
    let idle = idle::read(stack).await?;
    Ok(Measured {
        measures,
        completeness,
        facts,
        prune,
        resumed,
        idle,
        samples: run
            .sampler
            .finish()
            .into_iter()
            .chain(series(&readings))
            .collect(),
    })
}

/// The readings as samples for `metrics.parquet`, so a run shows the guards and the live subscriptions in time.
fn series(readings: &[Reading]) -> impl Iterator<Item = sample::Sample> + '_ {
    readings.iter().flat_map(|r| {
        [
            ("row7_free_bytes", Some(float(r.free))),
            ("row7_live_open", Some(float(r.open))),
            ("row7_live_no_other_open", Some(float(r.no_other_open))),
            (
                "row7_credit",
                r.credit.and_then(|c| u64::try_from(c).ok()).map(float),
            ),
        ]
        .into_iter()
        .filter_map(move |(series, value)| {
            value.map(|value| sample::Sample {
                ms: r.ms,
                series,
                value,
            })
        })
    })
}

/// One governor tick: the feed between two reads of the recoveries.
const TICK: Duration = Duration::from_millis(TICK_MS);

/// The fed relays that hold a live subscription now.
fn open(net: &Relays) -> u64 {
    let n = (0..net.len())
        .filter(|i| {
            let (server, r) = net.at(*i);
            server.live_subscriptions(r) > 0
        })
        .count();
    u64::try_from(n).unwrap_or(u64::MAX)
}

/// Waits until `ready` holds for the readings so far, looking once a reading.
async fn until(readings: &Mutex<Vec<Reading>>, ready: impl Fn(&[Reading]) -> bool) {
    while !ready(&crate::lock(readings)) {
        tokio::time::sleep(READ_EVERY).await;
    }
}

/// One reading a second until `done`: the engines on a thread of their own, so the feed beside it goes on; a reading
/// that an engine did not answer is left out.
async fn read_loop(
    ch: &Ch,
    net: &Relays,
    index: &HashMap<String, usize>,
    readings: &Mutex<Vec<Reading>>,
    done: &AtomicBool,
) {
    let mut every = tokio::time::interval(READ_EVERY);
    while !done.load(Ordering::Relaxed) {
        every.tick().await;
        let ms = now_ms();
        let c = ch.clone();
        let Ok(Ok((free, governor, above))) =
            tokio::task::spawn_blocking(move || engines(&c)).await
        else {
            continue;
        };
        let no_other_open = above
            .iter()
            .filter_map(|url| index.get(url))
            .filter(|i| {
                let (server, r) = net.at(**i);
                server.live_subscriptions(r) > 0
            })
            .count();
        crate::lock(readings).push(Reading {
            ms,
            free,
            tick_ms: governor.map(|(t, _)| t),
            credit: governor.map(|(_, c)| c),
            open: open(net),
            no_other_open: u64::try_from(no_other_open).unwrap_or(u64::MAX),
        });
    }
}

/// The free disk of the volume, the tick and credit of the governor row, and the served URLs of the relays above
/// the seen-on-no-other value.
#[allow(clippy::type_complexity)]
fn engines(ch: &Ch) -> io::Result<(u64, Option<(u64, i64)>, Vec<String>)> {
    let free =
        super::whole(ch.number("SELECT free_space FROM system.disks WHERE name = 'default'")?);
    let row = ch.query(&format!(
        "SELECT toUnixTimestamp64Milli(toDateTime64(at, 3)), credit FROM {GOVERNOR} FORMAT TSV"
    ))?;
    let governor = row.lines().next().and_then(|l| {
        let (t, c) = l.split_once('\t')?;
        Some((t.parse().ok()?, c.trim().parse().ok()?))
    });
    let above = ch.query(&format!(
        "SELECT m.url FROM {RELAY_STATUS} AS s INNER JOIN {HARNESS}.relay_map AS m ON m.relay = s.relay \
         WHERE s.seen_on_no_other > {SEEN_ON_NO_OTHER_HIGH} FORMAT TSV"
    ))?;
    Ok((free, governor, above.lines().map(str::to_owned).collect()))
}

/// A source of the events `make(i)` for `i` from 0, each with its one relay, made and signed `BATCH` at a time on a
/// thread of its own as the feed takes them; the thread ends when the source is dropped.
fn generated(make: impl Fn(u64, &[Keypair]) -> (Event, u16) + Send + 'static) -> Source {
    let (tx, rx) = sync_channel(2);
    std::thread::spawn(move || {
        let keys = fixtures::keys();
        for first in (0u64..).step_by(usize::try_from(BATCH).unwrap_or(1)) {
            let batch = (first..first + BATCH)
                .map(|i| {
                    let (event, relay) = make(i, &keys);
                    Copy {
                        event,
                        relays: vec![relay],
                    }
                })
                .collect();
            if tx.send(batch).is_err() {
                return;
            }
        }
    });
    Source::of(rx, Arc::new(Skipped::default()))
}

/// The base64 alphabet: random content of it compresses little.
const ALPHABET: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";

/// Event `i` of the fill: `FILL_CONTENT` random characters of `ALPHABET`, a `created_at` in `from_s .. to_s`, on fed
/// relay `1 + i mod (NORMAL − 1)`: one copy each, so no relay of the fill holds a seen-on-no-other share near
/// `SEEN_ON_NO_OTHER_HIGH`.
fn fill_event(i: u64, keys: &[Keypair], from_s: u64, to_s: u64) -> (Event, u16) {
    let mut seed = i ^ 0x0066_696c_6c00; // "fill"
    let mut content = String::with_capacity(FILL_CONTENT);
    while content.len() < FILL_CONTENT {
        let mut draw = splitmix64(&mut seed);
        for _ in 0..10 {
            content.push(char::from(
                ALPHABET[usize::try_from(draw % 64).unwrap_or(0)],
            ));
            draw >>= 6;
        }
    }
    content.truncate(FILL_CONTENT);
    // A step prime to the span spreads the events over the months of the fill from the start.
    let span = to_s.saturating_sub(from_s).max(1);
    let at = from_s + i.wrapping_mul(7919) % span;
    let key = &keys[usize::try_from(i % 8).unwrap_or(0) % keys.len()];
    let others = u64::try_from(NORMAL - 1).unwrap_or(1);
    let relay = u16::try_from(1 + i % others).unwrap_or(1);
    (
        fixtures::signed(key, at, Kind(1), Vec::new(), content),
        relay,
    )
}

/// Event `i` of the flood relay: new, now, on `FLOOD` alone.
fn flood_event(i: u64, keys: &[Keypair]) -> (Event, u16) {
    let key = &keys[usize::try_from(i % 8).unwrap_or(0) % keys.len()];
    let event = fixtures::signed(
        key,
        now_ms() / 1000,
        Kind(1),
        Vec::new(),
        format!("flood {i}"),
    );
    (event, FLOOD)
}

/// The measures of row 7 for the report, with row 0 `during` 7 and the row `idle` of its stack.
pub fn report_measures(ran: &Ran) -> Vec<Measure> {
    let mut out = Vec::new();
    for (name, v) in [
        ("missing", ran.completeness.missing),
        ("extra", ran.completeness.extra),
    ] {
        out.push(Measure::new(0, None, name, json!(v)).during(7));
    }
    if let Ok(m) = &ran.measures {
        for (name, v) in m {
            out.push(Measure::new(7, None, name, json!(super::round(*v, 3))));
        }
    }
    out.extend(super::idle_measures(&ran.start, &ran.idle, Some(7)));
    out
}

/// `setup.row7` of the report: the thresholds of the row and the times its readings gave.
pub fn setup(ran: &Ran) -> Value {
    let g = guards(DISK_FREE_MIN);
    let j = &ran.facts.judged;
    json!({
        "volume_bytes": ran.facts.volume_bytes,
        "disk_free_min": DISK_FREE_MIN,
        "history_guard_bytes": g.history,
        "collection_guard_bytes": g.collection,
        "history_guard_ms": j.history.map(|(ms, _)| ms),
        "collection_guard_ms": j.collection.map(|(ms, _)| ms),
        "credit_zero_tick_ms": j.credit_zero_tick,
        "live_before": j.live_before,
        "prune": ran.prune,
    })
}

/// The line of row 7 in `report.md` beside its verdict: the tick of each guard, credit 0, the live subscriptions,
/// the rejected inserts, the bytes freed and the resume.
pub fn report_line(ran: &Ran) -> String {
    let f = &ran.facts;
    let j = &f.judged;
    let at = |guard: Option<(u64, u64)>| {
        guard.map_or("not reached".to_owned(), |(ms, free)| {
            format!("at {ms} ms, free {:.2} GB", float(free) / 1e9)
        })
    };
    let mut s = format!(
        "volume {} B · history guard {} · collection guard {}",
        thousands(f.volume_bytes),
        at(j.history),
        at(j.collection)
    );
    let _ = write!(
        s,
        " · credit 0 {} · live subscriptions {} before, {} held at a guard · {} inserts rejected · {} · freed {:.2} GB · resume {}",
        j.credit_zero_tick.map_or("never".to_owned(), |t| format!(
            "at tick {t} ms ({} ticks)",
            j.credit_zero_ticks.unwrap_or(0)
        )),
        j.live_before,
        j.live_held_at_guard
            .map_or("—".to_owned(), |n| n.to_string()),
        f.inserts_rejected,
        ran.prune,
        float(f.prune_freed_bytes) / 1e9,
        if ran.resumed {
            format!("{:.1} s", f.resume_s)
        } else {
            format!("not within {:.0} s", f.resume_s)
        },
    );
    let _ = write!(s, " · gaps not req {}", f.gaps_not_req);
    s
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

    use super::super::pass;
    use super::*;

    // Property: the thresholds of `disk_free_min` are those of docs/spec/flow.md#disk (× 5/3, × 4/3, resume 1/15
    // above), and the first second of a month counts back across a year. Source of truth: the spec table, and
    // the Unix times of those months from Python's calendar.timegm.
    #[test]
    fn guards_and_months() {
        assert_eq!(
            guards(180_000_000_000),
            Guards {
                history: 300_000_000_000,
                collection: 240_000_000_000,
                above: 12_000_000_000
            }
        );
        let now = 1_797_760_800; // 2026-12-20T10:00Z
        assert_eq!(month_before(now, 2), (1_790_812_800, "2026-10".to_owned()));
        assert_eq!(month_before(now, 4), (1_785_542_400, "2026-08".to_owned()));
        assert_eq!(month_before(now, 0).1, "2026-12");
        assert_eq!(
            month_before(1_798_761_600, 1),
            (1_796_083_200, "2026-12".to_owned())
        );
        assert_eq!(month_before(1_798_761_600, 13).1, "2025-12");
    }

    fn r(ms: u64, free: u64, tick: u64, credit: i64, open: u64, no_other_open: u64) -> Reading {
        Reading {
            ms,
            free,
            tick_ms: (tick > 0).then_some(tick),
            credit: (tick > 0).then_some(credit),
            open,
            no_other_open,
        }
    }

    // Property: the readings give each guard its first reading under it; credit 0 at the first governor tick after
    // the history guard started that shows it, each tick counted once, a tick of before the guard not at all, and
    // no count when credit 0 never came, so row 7 does not pass, also with 0 or 1 tick read after the guard (a
    // governor that stops writing its row); a guard ends only above its value plus 1/15; a relay counts
    // as held only after the grace of 2 ticks, and only for the guard in force: the seen-on-no-other relays under the
    // history guard (one that opens again counts), every relay under the collection guard. Source of truth: the
    // readings written here, with `disk_free_min` 3 GB, and the thresholds of docs/spec/flow.md#disk.
    #[test]
    fn readings_judge_the_guards() {
        let g = guards(3_000_000_000);
        let readings = [
            r(0, 6_000_000_000, 0, 0, 10, 1),
            r(1_000, 5_500_000_000, 0, 0, 10, 1),
            // The history guard starts; the governor row of before it shows credit 0 and does not count.
            r(2_000, 4_900_000_000, 1_500, 0, 10, 1),
            r(5_000, 4_900_000_000, 4_000, 50, 10, 1),
            r(6_000, 4_900_000_000, 4_000, 50, 10, 1),
            r(15_000, 4_900_000_000, 14_000, 0, 10, 1),
            r(22_000, 4_800_000_000, 14_000, 0, 9, 0),
            r(23_000, 4_100_000_000, 24_000, 0, 9, 1),
            // The collection guard starts; inside its grace the history guard still judges.
            r(24_000, 3_900_000_000, 24_000, 0, 9, 0),
            r(30_000, 3_900_000_000, 24_000, 0, 9, 0),
            r(44_000, 3_900_000_000, 44_000, 0, 0, 0),
            // Above 4 GB, not above 4.2 GB: the collection guard holds.
            r(50_000, 4_100_000_000, 44_000, 0, 2, 0),
            r(60_000, 4_300_000_000, 54_000, 0, 3, 0),
            r(70_000, 6_000_000_000, 64_000, 9, 10, 1),
        ];
        assert_eq!(spans(&readings, g.history, g.above), [(2_000, 70_000)]);
        assert_eq!(spans(&readings, g.collection, g.above), [(24_000, 60_000)]);
        assert_eq!(
            judge(&readings, &g),
            Judged {
                history: Some((2_000, 4_900_000_000)),
                collection: Some((24_000, 3_900_000_000)),
                credit_zero_tick: Some(14_000),
                credit_zero_ticks: Some(2),
                live_held_at_guard: Some(2),
                live_before: 10,
            }
        );
        // Credit 0 never came: in no tick (the governor row stopped at a tick of before the guard), in 1, in 2.
        let two: Vec<Reading> = readings[..5]
            .iter()
            .chain([&r(15_000, 4_900_000_000, 14_000, 7, 10, 1)])
            .copied()
            .collect();
        let none = [
            r(0, 6_000_000_000, 500, 7, 10, 1),
            r(1_000, 4_900_000_000, 500, 7, 10, 1),
            r(30_000, 4_900_000_000, 500, 7, 0, 0),
        ];
        let one = [
            none.as_slice(),
            &[r(40_000, 4_900_000_000, 35_000, 7, 0, 0)],
        ]
        .concat();
        let row = pass::ROWS.iter().find(|r| r.row == 7).unwrap();
        let verdict = |j: Judged| {
            let facts = Facts {
                volume_bytes: VOLUME_BYTES,
                judged: Judged {
                    collection: Some((2_000, 3_900_000_000)),
                    live_held_at_guard: Some(0),
                    ..j
                },
                inserts_rejected: 0,
                prune_freed_bytes: 1,
                resume_s: 1.0,
                gaps_not_req: 0,
            };
            let m: Vec<Measure> = measures(&facts)
                .into_iter()
                .map(|(name, v)| Measure::new(7, None, name, json!(v)))
                .collect();
            pass::judge(row, &m, None)
        };
        for never in [none.as_slice(), &one, &two] {
            let j = judge(never, &g);
            assert!(j.history.is_some());
            assert_eq!((j.credit_zero_tick, j.credit_zero_ticks), (None, None));
            assert_eq!(
                verdict(j),
                pass::Verdict::NotRun("no measure credit_zero_ticks".to_owned())
            );
        }
        // The same facts with credit 0 at the second tick pass: only the missing count fails the row.
        let mut seen = judge(&two, &g);
        (seen.credit_zero_tick, seen.credit_zero_ticks) = (Some(14_000), Some(2));
        assert_eq!(verdict(seen), pass::Verdict::Pass);
        // No guard: nothing to judge.
        assert_eq!(judge(&readings[..2], &g), Judged::default());
        // A guard that flaps: two spans, the first reading of the first one.
        let flap = [
            r(0, 4_900_000_000, 0, 0, 1, 0),
            r(1_000, 5_300_000_000, 0, 0, 1, 0),
            r(2_000, 4_950_000_000, 0, 0, 1, 0),
        ];
        assert_eq!(
            spans(&flap, g.history, g.above),
            [(0, 1_000), (2_000, u64::MAX)]
        );
        assert_eq!(judge(&flap, &g).history, Some((0, 4_900_000_000)));
    }

    // Property: the ticks to credit 0 count the ticks that the governor wrote, not the ticks that the readings saw: a
    // tick that no reading saw (the engines answered nothing for 20 s) counts, so row 7 fails "within 2 ticks"; a
    // governor on time counts exactly, also 3 ms early a tick; a governor late by 2 s a tick counts one per tick; a
    // late governor and an unseen tick count too high, never too low, and so does a late tick with every reading
    // present: one for each whole 9.99 s since the later of the tick read before it and 9.989 s before the start of
    // the guard (2 after 20 s and 3 after 30 s from a tick at most 9.989 s before the guard; 2 for a tick 30 s after
    // the one before it and 15.5 s after the start of the guard); a tick of before the guard read after its start
    // does not count; with no tick read before the guard the count runs from its start, one too many when the
    // governor ticked unread 5 ms before it. Source of truth: the tick times written here, the 10 s tick with
    // `MissedTickBehavior::Delay` of crates/store/src/governor.rs, the failing input of the finding on #669, and the
    // three inputs of the reviews of #2145 with their counts by hand.
    #[test]
    fn a_tick_that_no_reading_saw_counts() {
        let g = guards(3_000_000_000);
        let ticks = |rs: &[Reading]| {
            let j = judge(rs, &g);
            (j.credit_zero_tick, j.credit_zero_ticks)
        };
        // The finding on #669: the readings from 6 s to 24 s are missing; the governor wrote 4 s, 14 s and 24 s.
        let finding = [
            r(0, 6_000_000_000, 0, 0, 10, 1),
            r(1_000, 4_900_000_000, 500, 7, 10, 1),
            r(5_000, 4_900_000_000, 4_000, 50, 10, 1),
            r(25_000, 4_900_000_000, 24_000, 0, 10, 1),
        ];
        assert_eq!(ticks(&finding), (Some(24_000), Some(3)));
        // A governor at 0.5 s and every `step` ms after it; the guard starts at 1 s; the readings of the ticks in
        // `read`, each 0.5 s after its tick, credit 0 at the last.
        let governor = |step: u64, read: &[u64]| {
            let mut rs = vec![
                r(0, 6_000_000_000, 500, 7, 10, 1),
                r(1_000, 4_900_000_000, 500, 7, 10, 1),
            ];
            for (k, n) in read.iter().enumerate() {
                let credit = if k + 1 == read.len() { 0 } else { 50 };
                let tick = 500 + n * step;
                rs.push(r(tick + 500, 4_900_000_000, tick, credit, 10, 1));
            }
            rs
        };
        // On time, the tick at 20.5 s not read: 3 ticks, and row 7 fails on them alone.
        let unseen = governor(10_000, &[1, 3]);
        assert_eq!(ticks(&unseen), (Some(30_500), Some(3)));
        let row = pass::ROWS.iter().find(|r| r.row == 7).unwrap();
        let facts = Facts {
            volume_bytes: VOLUME_BYTES,
            judged: Judged {
                collection: Some((2_000, 3_900_000_000)),
                live_held_at_guard: Some(0),
                ..judge(&unseen, &g)
            },
            inserts_rejected: 0,
            prune_freed_bytes: 1,
            resume_s: 1.0,
            gaps_not_req: 0,
        };
        let m: Vec<Measure> = measures(&facts)
            .into_iter()
            .map(|(name, v)| Measure::new(7, None, name, json!(v)))
            .collect();
        assert!(matches!(
            pass::judge(row, &m, None),
            pass::Verdict::Fail(f) if f.len() == 1 && f[0].starts_with("credit_zero_ticks 3")
        ));
        // On time with every reading, and 3 ms early a tick, read or not: exact.
        assert_eq!(ticks(&governor(10_000, &[1, 2])), (Some(20_500), Some(2)));
        assert_eq!(ticks(&governor(9_997, &[1, 2])), (Some(20_494), Some(2)));
        assert_eq!(ticks(&governor(9_997, &[2])), (Some(20_494), Some(2)));
        assert_eq!(ticks(&governor(9_997, &[1, 3])), (Some(30_491), Some(3)));
        // Ticks that take 12 s: one each, read or not read.
        assert_eq!(ticks(&governor(12_000, &[1, 2])), (Some(24_500), Some(2)));
        assert_eq!(ticks(&governor(12_000, &[1, 3])), (Some(36_500), Some(3)));
        // Ticks that take 16 s, the one at 32.5 s not read: 4 counted for 3, too high.
        assert_eq!(ticks(&governor(16_000, &[1, 3])), (Some(48_500), Some(4)));
        // One reading a second, none missing, to 1 s after the last tick of `at`, which shows credit 0; the guard
        // starts at `guard_s`.
        let every_second = |guard_s: u64, at: &[u64]| -> Vec<Reading> {
            let end = at[at.len() - 1];
            (0..=end / 1_000 + 1)
                .map(|s| {
                    let ms = s * 1_000;
                    let tick = at.iter().copied().rfind(|t| *t <= ms);
                    let free = if s < guard_s {
                        6_000_000_000
                    } else {
                        4_900_000_000
                    };
                    let credit = if tick == Some(end) { 0 } else { 50 };
                    r(ms, free, tick.unwrap_or(0), credit, 10, 1)
                })
                .collect()
        };
        // The inputs of the first two reviews of #2145: the guard starts at 1 s; the governor ticks at 0.5 s and at
        // 10.5 s, that tick takes 20 s or 30 s, so the next fires at once, at `third`, with credit 0. It wrote 2
        // ticks after the guard; the count by hand is 1 for the 10 s from 0.5 s, and for the gap from 10.5 s one for
        // each whole 9.99 s: 2 for 20 s and 3 for 30 s. So 3 and 4, too high with every reading present.
        let stalled = |third: u64| every_second(1, &[500, 10_500, third]);
        assert_eq!(ticks(&stalled(30_500)), (Some(30_500), Some(3)));
        assert_eq!(ticks(&stalled(40_500)), (Some(40_500), Some(4)));
        // The limits of a gap: 2 from 19.98 s, 3 from 29.97 s.
        assert_eq!(ticks(&stalled(30_479)), (Some(30_479), Some(2)));
        assert_eq!(ticks(&stalled(30_480)), (Some(30_480), Some(3)));
        assert_eq!(ticks(&stalled(40_469)), (Some(40_469), Some(3)));
        assert_eq!(ticks(&stalled(40_470)), (Some(40_470), Some(4)));
        // The input of the third review of #2145: the guard starts at 15 s, more than 9.989 s after the tick at
        // 0.5 s, which takes 30 s, so the next tick is at 30.5 s. The governor wrote 1 tick after the guard; the
        // count by hand runs from 9.989 s before the start of the guard, 5.011 s: 25.489 s hold 2 whole 9.99 s. So
        // 2, not the 3 of the 30 s since the tick at 0.5 s.
        let late_start = |guard_s: u64, tick: u64| every_second(guard_s, &[500, tick]);
        assert_eq!(ticks(&late_start(15, 30_500)), (Some(30_500), Some(2)));
        // The limit of that count: 2 from 19.98 s after 5.011 s.
        assert_eq!(ticks(&late_start(15, 24_990)), (Some(24_990), Some(1)));
        assert_eq!(ticks(&late_start(15, 24_991)), (Some(24_991), Some(2)));
        // The other inputs of that review: a tick 5.5 s and a tick 1.5 s after the start of the guard count 1.
        assert_eq!(ticks(&late_start(15, 20_500)), (Some(20_500), Some(1)));
        assert_eq!(ticks(&late_start(29, 30_500)), (Some(30_500), Some(1)));
        // A tick of before the guard read after its start (at 0.8 s, read at 2 s), credit 0 on it: no count.
        let late_read = [
            &governor(10_000, &[])[..],
            &[
                r(2_000, 4_900_000_000, 800, 0, 10, 1),
                r(11_000, 4_900_000_000, 10_800, 0, 10, 1),
            ],
        ]
        .concat();
        assert_eq!(ticks(&late_read), (Some(10_800), Some(1)));
        // No tick read before the guard: the ticks that fit from its start.
        let no_start = |tick: u64| {
            [
                r(0, 6_000_000_000, 0, 0, 10, 1),
                r(1_000, 4_900_000_000, 0, 0, 10, 1),
                r(tick + 500, 4_900_000_000, tick, 0, 10, 1),
            ]
        };
        assert_eq!(ticks(&no_start(10_500)), (Some(10_500), Some(1)));
        assert_eq!(ticks(&no_start(20_500)), (Some(20_500), Some(2)));
        // A governor on time at 0.995 s, 5 ms before the guard, and at 10.995 s: 1 tick after the guard, counted 2,
        // as 9.995 s from the start of the guard leaves room for a tick 9.99 s before the one read.
        assert_eq!(ticks(&no_start(10_995)), (Some(10_995), Some(2)));
    }

    // Property: the resume runs from the end of the prune to the first reading with as many live subscriptions as
    // before the guard, and with none it is the time to the last reading, marked as not resumed. Source of truth:
    // the readings written here.
    #[test]
    fn resume_after_the_prune() {
        let readings = [
            r(90_000, 4_000_000_000, 0, 0, 0, 0),
            r(99_000, 3_950_000_000, 0, 0, 0, 0),
            r(101_000, 6_400_000_000, 0, 0, 5, 0),
            r(103_500, 6_500_000_000, 0, 0, 10, 0),
            r(104_500, 6_450_000_000, 0, 0, 10, 0),
        ];
        assert_eq!(resume_s(&readings, 100_000, 10), (3.5, true));
        assert_eq!(resume_s(&readings, 100_000, 11), (4.5, false));
    }
}
