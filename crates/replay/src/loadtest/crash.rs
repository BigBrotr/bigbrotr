//! The crash drill (docs/spec/code.md#crash-drill): the load test stack with the ClickHouse data folder on LazyFS
//! (tests/load/crash.yaml), cycles of 10 × live, each ended by `kill -9` of collect and of ClickHouse and a drop of
//! every write that no fsync reached. After each cycle it checks, as v0.2 asks: every acknowledged epoch is present,
//! every locator gap is inside a marked insert day, and `doctor` shows 0 in every invariant. It writes the
//! `crash-drill/1` report and prints `acked_epochs_checked <n>` last.
//!
//! The sources of truth, all outside LazyFS:
//! - The acknowledged epochs: the line `epoch acknowledged` that collect logs after the PostgreSQL commit of an
//!   epoch (its number and rows; Docker keeps the log), and the `batch` rows of PostgreSQL (its data is not on
//!   LazyFS). An epoch of either is acknowledged; one logged without its `batch` row is lost.
//! - The rows of each epoch: before the drop, while every acknowledged write is still in the cache, the drill reads
//!   the live sightings of each window `(W before, W]` of the `batch` rows: their count and the xor of a hash of each
//!   key. By W, every live copy received up to W is in an epoch up to that one or waits in a cold buffer (a month
//!   that is not hot, docs/spec/flow.md#epoch), so the windows hold the live rows of the acknowledged epochs, and the
//!   cold rows that the epoch in flight wrote before the kill. After the drop, as soon as ClickHouse answers, the
//!   same read must give the same answer: nothing writes between the two reads. So, first, the drill stops the
//!   inserts that the killed collect left running (the server goes on with an insert after its client died,
//!   docs/spec/data.md#writer-stopped): one that landed between the reads would add its cold rows to a window. And
//!   collect starts only after the second read: its start repair writes the sightings of the `epoch_journal` row of
//!   the epoch in flight (docs/spec/collect.md#start-stop-crash, step 3.0) with their own `first_seen`, and a cold
//!   copy among them was received before the last W, so it lands in the window of an acknowledged epoch, of which it
//!   is no row. The log's rows bound the windows: more live rows in them than the epochs logged means they hold rows
//!   of no acknowledged epoch, and the drill stops.
//!
//! A cycle checks every epoch acknowledged since the drill began, so a later loss of an earlier epoch (a merge whose
//! part no fsync reached) is found too, and so are the rows that an earlier start repair wrote. A window holds the
//! cold rows of later epochs, so a lost part can change the window of an earlier epoch: the drill counts the windows
//! that changed, which is 0 only when no acknowledged row of a window was lost, but which can differ from the number
//! of epochs whose parts were lost. Not covered: the live rows that an epoch took after its W (copies of a faster
//! relay), when no later epoch was acknowledged before the drop; they are at most one epoch of rows.
//!
//! The rows judged are those of each relay received before its `pinned` time, every row of a relay with none. The
//! drill reads `pinned` of each cursor in PostgreSQL (not on LazyFS) right after the kill and the read of
//! `batch`, so no epoch moves it after the read, and each epoch read has its moves in it. With the test corpus every
//! copy of the drill is a cold row (its first files are older than the hot months, docs/spec/flow.md#epoch), and the
//! epoch transaction keeps a relay's `pinned` at its oldest unwritten cold row: a row at or after it can wait in RAM,
//! or in the page cache inside the window of an acknowledged epoch, and be dropped with no acknowledged epoch lost;
//! the start asks the relay again from `pinned`. What the rule leaves out:
//! the rows of a pinned relay from its `pinned` on. `judged_rows` counts the rows judged, so a check over no row
//! shows. During the load the drill reads `bb_store_cold_bytes` of collect every 10 s and keeps the largest: a cycle
//! with no cold byte held did not test the rule.
//!
//! The locator gaps and `doctor` are read after the start of collect, which ends the epoch in flight and marks the insert
//! days of its bodies. An event of the start repair counts as acknowledged there when its copy was received up to the last
//! W; a body that the epoch in flight wrote has its insert day, a marked one, so its gap is no failure. Each locator
//! insert that the writer skipped logs a line in the span of its epoch (`crates/store/src/writer.rs`); the skip of an
//! acknowledged epoch needs the `marked_day` row of its table and insert day, which the epoch transaction writes.
//!
//! The drill exits 1 when a cycle does not pass, after the report: the `tools/longrun` job `crash` then opens its
//! issue. The held-out script `tests/acceptance/v0.2-crash.sh` judges the values of the report itself.

use std::collections::{BTreeMap, BTreeSet};
use std::fmt::Write as _;
use std::io::{self, Write as _};
use std::path::{Path, PathBuf};
use std::time::Duration;

use bigbrotr_core::doc::thousands;
use serde_json::{Value, json};

use super::ch::Ch;
use super::feed::{self, Source};
use super::stack::{self, Stack};
use super::{CORPUS_R, LIVE_BUDGET, LIVE_EVENTS_PER_S, RECORD, RELAYS, Relays};
use super::{export, float, git, now_ms, utc_name};

/// The load of a cycle, in × live (docs/spec/code.md#crash-drill).
pub const X_LIVE: u32 = 10;
/// The memory of the container beside the ClickHouse share: the 2 GB cache of tests/load/lazyfs/lazyfs.toml, its
/// tables and the FUSE buffers. With `memory = "24GB"` the stack stays inside the 24,000,000 KB of the job.
const LAZYFS_BYTES: u64 = 3_000_000_000;
/// ClickHouse answers again after its start on what LazyFS kept within this time, or the drill stops.
const CLICKHOUSE_BACK: Duration = Duration::from_secs(600);
/// The reads of the cold bytes of collect during the load: one each governor tick (docs/spec/flow.md#governor).
const COLD_EVERY: Duration = Duration::from_secs(10);
/// The cold bytes of the chain on `/metrics` of collect.
const COLD_BYTES: &str = "bb_store_cold_bytes";
/// The line of the writer for a skipped locator insert, in the span of its epoch (`crates/store/src/writer.rs`).
const SKIP_LINE: &str = "locator insert skipped; its insert day is marked";

#[derive(clap::Args, Clone, Debug)]
pub struct Args {
    /// The cycles: each 10 × live, then a loss of the page cache.
    #[arg(long, default_value_t = 20)]
    pub cycles: u32,
    /// Minutes of load in each cycle.
    #[arg(long, default_value_t = 3)]
    pub minutes: u64,
    /// `memory` of the bigbrotr.toml of the stack.
    #[arg(long, default_value = "24GB")]
    pub memory: String,
    /// The Compose file of the load test stack.
    #[arg(long, default_value = "tests/load/compose.yaml")]
    pub compose: PathBuf,
    /// The drill's changes to it: ClickHouse on LazyFS, collect with -v.
    #[arg(long, default_value = "tests/load/crash.yaml")]
    pub crash: PathBuf,
    /// The test corpus: a folder with `events/*.parquet`, read only. Without it, generated events.
    #[arg(long)]
    pub corpus: Option<PathBuf>,
}

/// The epochs of a log of collect: the number and rows of each line `epoch acknowledged`. A line that is no JSON,
/// or lacks a field, is not an epoch.
pub fn logged_epochs(log: &str) -> BTreeMap<u64, u64> {
    log.lines()
        .filter_map(|l| serde_json::from_str::<Value>(l.trim()).ok())
        .filter(|v| v["msg"] == "epoch acknowledged")
        .filter_map(|v| Some((v["epoch.id"].as_u64()?, v["rows"].as_u64()?)))
        .collect()
}

/// The bytes that `drill-crash` dropped: its line `unsynced_bytes <n>`.
pub fn unsynced_bytes(out: &str) -> Option<u64> {
    out.lines()
        .find_map(|l| l.strip_prefix("unsynced_bytes ")?.trim().parse().ok())
}

/// One acknowledged epoch: W of its `batch` row (none: the row is lost) and the rows its log line gave.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Acked {
    pub epoch: u64,
    pub w_ms: Option<i64>,
    pub logged_rows: Option<u64>,
}

/// The acknowledged epochs: those of the log and those of `batch` (`(epoch, W)`), by number.
pub fn acked(logged: &BTreeMap<u64, u64>, batch: &[(u64, i64)]) -> Vec<Acked> {
    let w: BTreeMap<u64, i64> = batch.iter().copied().collect();
    let numbers: BTreeSet<u64> = logged.keys().chain(w.keys()).copied().collect();
    numbers
        .into_iter()
        .map(|epoch| Acked {
            epoch,
            w_ms: w.get(&epoch).copied(),
            logged_rows: logged.get(&epoch).copied(),
        })
        .collect()
}

/// The live rows of a window: their count and the xor of the hash of each key.
pub type Print = (u64, u64);

/// The `pinned` time in Unix ms of each relay whose cursor has one.
pub type Pinned = BTreeMap<u32, i64>;

/// The print of each window `(W before, W]` of `windows` (W in ms) over the live sightings of this installation of
/// `db` that are judged: of a relay in `pinned`, those received before its time; of any other relay, all. A window
/// with no such row is absent. `FINAL` merges the copies of one key that a merge has not joined yet, so a merge
/// between two reads changes nothing; the `pinned` rule reads the merged `first_seen`, after `FINAL`.
pub fn prints(
    ch: &Ch,
    db: &str,
    windows: &BTreeSet<i64>,
    pinned: &Pinned,
) -> io::Result<BTreeMap<i64, Print>> {
    if windows.is_empty() {
        return Ok(BTreeMap::new());
    }
    let list: Vec<String> = windows.iter().map(i64::to_string).collect();
    let judged = if pinned.is_empty() {
        String::new()
    } else {
        let (relays, times): (Vec<String>, Vec<String>) = pinned
            .iter()
            .map(|(r, p)| (r.to_string(), p.to_string()))
            .unzip();
        format!(
            "WHERE fs < transform(relay, [{}]::Array(UInt32), [{}]::Array(Int64), toInt64({}))",
            relays.join(","),
            times.join(","),
            i64::MAX
        )
    };
    let text = ch.query(&format!(
        "SELECT w.w, count(), groupBitXor(sipHash64(s.created_at, s.id, s.relay)) FROM \
         (SELECT * FROM (SELECT 1 AS k, created_at, id, relay, toUnixTimestamp64Milli(first_seen) AS fs \
          FROM {db}.sightings FINAL WHERE src = 0 AND method = 'live') {judged}) AS s \
         ASOF JOIN (SELECT 1 AS k, arrayJoin([{}]::Array(Int64)) AS w) AS w ON s.k = w.k AND s.fs <= w.w \
         GROUP BY w.w ORDER BY w.w",
        list.join(",")
    ))?;
    text.lines()
        .map(|l| {
            let cells: Vec<&str> = l.split('\t').collect();
            match cells.as_slice() {
                [w, n, h] => Ok((
                    w.parse().map_err(|_| bad(l))?,
                    (
                        n.parse().map_err(|_| bad(l))?,
                        h.parse().map_err(|_| bad(l))?,
                    ),
                )),
                _ => Err(bad(l)),
            }
        })
        .collect()
}

fn bad(line: &str) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, format!("answer line: {line}"))
}

/// The windows of the acknowledged epochs with a `batch` row.
pub fn windows(acked: &[Acked]) -> BTreeSet<i64> {
    acked.iter().filter_map(|a| a.w_ms).collect()
}

/// What the reads around a drop found: the epochs present and the rows judged before the drop.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Judged {
    pub present_epochs: u64,
    pub judged_rows: u64,
}

/// The reads of a cycle around its drop, in the order that the module text gives: stop the inserts that the killed
/// collect left running, read the prints of the windows of `acked` over the rows that `pinned` judges (`before`),
/// run `lose` (the drop and the start of ClickHouse), read the prints again when ClickHouse answers (`after`), and
/// only then run `start`, the start of collect, whose repair writes rows into the windows. Returns what the reads
/// found and what `lose` returned.
pub async fn around_the_drop<T>(
    ch: &Ch,
    db: &str,
    acked: &[Acked],
    pinned: &Pinned,
    lose: impl Future<Output = io::Result<T>>,
    start: impl Future<Output = io::Result<()>>,
) -> io::Result<(Judged, T)> {
    stop_inserts(ch, db)?;
    let windows = windows(acked);
    let before = prints(ch, db, &windows, pinned)?;
    windows_hold_epochs(acked, &before)?;
    let lost = lose.await?;
    clickhouse_back(ch).await?;
    let after = prints(ch, db, &windows, pinned)?;
    start.await?;
    let judged = Judged {
        present_epochs: present(acked, &before, &after),
        judged_rows: before.values().map(|p| p.0).sum(),
    };
    Ok((judged, lost))
}

/// Stops each insert of the chain of collect into `db`, which carries a chain id `chain:<db>:<table>:<lane>:<token>`
/// (docs/spec/data.md#writer-stopped), and returns after each has ended. The answer would name the ids, which end in
/// the token of `chain_token`: `FORMAT Null` keeps it on the server.
fn stop_inserts(ch: &Ch, db: &str) -> io::Result<()> {
    ch.query(&format!(
        "KILL QUERY WHERE startsWith(query_id, 'chain:{db}:') SYNC FORMAT Null"
    ))
    .map(drop)
}

/// The epochs present after the drop: each has its `batch` row, and its window has the print it had before.
pub fn present(
    acked: &[Acked],
    before: &BTreeMap<i64, Print>,
    after: &BTreeMap<i64, Print>,
) -> u64 {
    let none = (0, 0);
    let n = acked
        .iter()
        .filter(|a| {
            a.w_ms
                .is_some_and(|w| before.get(&w).unwrap_or(&none) == after.get(&w).unwrap_or(&none))
        })
        .count();
    u64::try_from(n).unwrap_or(u64::MAX)
}

/// An error when the windows hold more live rows than the epochs logged: then they hold rows of no acknowledged
/// epoch, and a comparison by window proves nothing. Over all windows, not per window: an epoch takes the copies
/// received between its W and its seal, which fall into the next window, so one window can hold more than its own
/// epoch. Not judged when an epoch has no log line (the kill can cut the last one).
pub fn windows_hold_epochs(acked: &[Acked], before: &BTreeMap<i64, Print>) -> io::Result<()> {
    let Some(logged) = acked.iter().map(|a| a.logged_rows).sum::<Option<u64>>() else {
        return Ok(());
    };
    let live: u64 = before.values().map(|p| p.0).sum();
    if live > logged {
        return Err(io::Error::other(format!(
            "the windows of the acknowledged epochs hold {live} live rows, the epochs logged {logged} rows"
        )));
    }
    Ok(())
}

/// The locator gaps: each acknowledged event (a body with a live sighting of this installation received up to
/// `w_ms`, the W of the last acknowledged epoch) with no `id_index` row, counted by the insert day of its first body
/// row, the day whose locator insert wrote it.
pub fn gaps(ch: &Ch, db: &str, w_ms: i64) -> io::Result<BTreeMap<u32, u64>> {
    let text = ch.query(&format!(
        "SELECT e.ins, count() FROM \
         (SELECT id, created_at, kind, pubkey, min(ins) AS ins FROM {db}.events \
          WHERE id IN (SELECT id FROM {db}.sightings WHERE src = 0 AND method = 'live' \
                       AND first_seen <= fromUnixTimestamp64Milli({w_ms})) \
          GROUP BY id, created_at, kind, pubkey) AS e \
         LEFT ANTI JOIN {db}.id_index AS x ON x.id8 = toFixedString(substring(e.id, 1, 8), 8) \
           AND x.created_at = e.created_at AND x.kind = e.kind AND x.pk4 = toFixedString(substring(e.pubkey, 1, 4), 4) \
         GROUP BY e.ins ORDER BY e.ins"
    ))?;
    text.lines()
        .map(|l| match l.split_once('\t') {
            Some((d, n)) => Ok((
                d.parse().map_err(|_| bad(l))?,
                n.parse().map_err(|_| bad(l))?,
            )),
            None => Err(bad(l)),
        })
        .collect()
}

/// The gaps on a day that `marked` does not hold.
pub fn outside(gaps: &BTreeMap<u32, u64>, marked: &BTreeSet<u32>) -> u64 {
    gaps.iter()
        .filter(|(d, _)| !marked.contains(d))
        .map(|(_, n)| n)
        .sum()
}

/// The `pinned` time of each cursor that has one, in PostgreSQL.
pub const PINNED_SQL: &str = "SELECT relay, pinned FROM cursor WHERE pinned IS NOT NULL";
/// The marked insert days of every locator, in PostgreSQL.
pub const MARKED_SQL: &str = "SELECT tbl, ins FROM marked_day";

/// The rows of `PINNED_SQL` (`relay TAB pinned`).
pub fn pinned_of(rows: &str) -> io::Result<Pinned> {
    rows.lines()
        .map(|l| match l.split_once('\t') {
            Some((r, p)) => Ok((
                r.parse().map_err(|_| bad(l))?,
                p.parse().map_err(|_| bad(l))?,
            )),
            None => Err(bad(l)),
        })
        .collect()
}

/// The rows of `MARKED_SQL` (`table TAB insert day`).
pub fn marked_of(rows: &str) -> io::Result<BTreeSet<(String, u32)>> {
    rows.lines()
        .map(|l| match l.split_once('\t') {
            Some((t, d)) => Ok((t.to_owned(), d.parse().map_err(|_| bad(l))?)),
            None => Err(bad(l)),
        })
        .collect()
}

/// The locator inserts that the writer skipped for an acknowledged epoch, and those of them whose table and insert
/// day have no `marked_day` row.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Skipped {
    pub inserts: u64,
    pub outside_marked: u64,
}

/// The skip lines (`SKIP_LINE`) of a log of collect whose `epoch.id` is an epoch of `acked`, each skip
/// `(epoch, table, insert day)` once: a retry of the ClickHouse steps of an epoch logs its skip again. A skip whose
/// `(table, day)` is not in `marked` counts in `outside_marked`. The skip of an epoch that was not acknowledged counts
/// in neither: its transaction, which marks the day, never committed. A line that is no JSON or lacks a field (a
/// line cut by the kill) is no skip.
pub fn skipped(log: &str, acked: &[Acked], marked: &BTreeSet<(String, u32)>) -> Skipped {
    let epochs: BTreeSet<u64> = acked.iter().map(|a| a.epoch).collect();
    let skips: BTreeSet<(u64, String, u32)> = log
        .lines()
        .filter_map(|l| serde_json::from_str::<Value>(l.trim()).ok())
        .filter(|v| v["msg"] == SKIP_LINE)
        .filter_map(|v| {
            let ins = u32::try_from(v["ins"].as_u64()?).ok()?;
            Some((
                v["epoch.id"].as_u64()?,
                v["table"].as_str()?.to_owned(),
                ins,
            ))
        })
        .filter(|(epoch, _, _)| epochs.contains(epoch))
        .collect();
    let outside = skips
        .iter()
        .filter(|(_, table, ins)| !marked.contains(&(table.clone(), *ins)))
        .count();
    Skipped {
        inserts: u64::try_from(skips.len()).unwrap_or(u64::MAX),
        outside_marked: u64::try_from(outside).unwrap_or(u64::MAX),
    }
}

/// Runs `load` to its end and calls `read` at its start and then every `every` while it runs; returns what `load`
/// gave and the largest value read, `None` when no read gave one.
pub async fn peak_while<T>(
    load: impl Future<Output = T>,
    every: Duration,
    mut read: impl FnMut() -> Option<f64>,
) -> (T, Option<f64>) {
    let mut tick = tokio::time::interval(every);
    tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
    let mut peak: Option<f64> = None;
    let mut load = std::pin::pin!(load);
    loop {
        tokio::select! {
            out = &mut load => return (out, peak),
            _ = tick.tick() => {
                if let Some(v) = read() {
                    peak = Some(peak.map_or(v, |p| p.max(v)));
                }
            }
        }
    }
}

/// The sum of the invariants of a `doctor --json` document; `None` when it is none.
pub fn invariants(doctor: &str) -> Option<u64> {
    let doc: Value = serde_json::from_str(doctor).ok()?;
    let map = doc["invariants"].as_object()?;
    map.values().map(Value::as_u64).sum()
}

/// What one cycle measured.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Cycle {
    pub cycle: u32,
    pub load_s: u64,
    pub acked_epochs: u64,
    pub present_epochs: u64,
    /// The live rows of the windows that the drill judged before the drop (`Judged`).
    pub judged_rows: u64,
    pub lost_unsynced_bytes: u64,
    /// The largest `bb_store_cold_bytes` of collect during the load; `None`: no read gave one.
    pub cold_bytes_max: Option<u64>,
    /// The relays whose cursor had a `pinned` time at the kill.
    pub pinned_relays: u64,
    pub locator_gaps: u64,
    pub locator_gaps_outside_marked: u64,
    pub skipped_inserts: u64,
    pub skipped_outside_marked: u64,
    pub marked_days: Vec<u32>,
    /// `None`: no `doctor/1` document; `why` says why.
    pub invariants: Option<u64>,
    pub why: Option<String>,
}

impl Cycle {
    /// The values of v0.2 row 3 of docs/EXIT.md for one cycle, for the marks of report.md. The pinned relays pass
    /// over all cycles (`all_pass`).
    fn passes(&self) -> bool {
        self.lost_unsynced_bytes > 0
            && self.cold_bytes_max.is_some_and(|b| b > 0)
            && self.present_epochs == self.acked_epochs
            && self.locator_gaps_outside_marked == 0
            && self.skipped_outside_marked == 0
            && self.invariants == Some(0)
    }

    fn to_json(&self) -> Value {
        json!({
            "cycle": self.cycle,
            "load_s": self.load_s,
            "acked_epochs": self.acked_epochs,
            "present_epochs": self.present_epochs,
            "judged_rows": self.judged_rows,
            "lost_unsynced_bytes": self.lost_unsynced_bytes,
            "cold_bytes_max": self.cold_bytes_max,
            "pinned_relays": self.pinned_relays,
            "locator_gaps": self.locator_gaps,
            "locator_gaps_outside_marked": self.locator_gaps_outside_marked,
            "skipped_inserts": self.skipped_inserts,
            "skipped_outside_marked": self.skipped_outside_marked,
            "marked_days": self.marked_days,
            // v0.3 (maintain's repair) and v0.4 (by_arrival, the statistics): null before their stage.
            "repaired_days": null,
            "by_arrival_gaps": null,
            "statistics_differences": null,
            "invariants": self.invariants,
        })
    }
}

/// report.md and the summary line, from the cycles.
pub fn render(build: &str, cycles_asked: u32, cycles: &[Cycle]) -> String {
    let mut md = String::new();
    let _ = writeln!(
        md,
        "crash drill · bigbrotr {build} · {cycles_asked} cycles at {X_LIVE}× live · lazyfs on /var/lib/clickhouse"
    );
    let _ = writeln!(
        md,
        "cycle  load        acked epochs  lost unsynced  cold held  pinned  present after restart  \
         id_index                         invariants"
    );
    let mark = |ok: bool| if ok { "✓" } else { "✗" };
    for c in cycles {
        let id_index = if c.locator_gaps_outside_marked == 0 && c.skipped_outside_marked == 0 {
            "gaps and skips in marked days ✓".to_owned()
        } else {
            format!(
                "{} gaps · {} skips outside marked ✗",
                thousands(c.locator_gaps_outside_marked),
                thousands(c.skipped_outside_marked)
            )
        };
        let cold = c.cold_bytes_max.map_or_else(
            || "none ✗".to_owned(),
            |b| format!("{} {}", megabytes(b), mark(b > 0)),
        );
        let invariants = c.invariants.map_or_else(
            || {
                format!(
                    "none ✗ ({})",
                    c.why.as_deref().unwrap_or("no doctor document")
                )
            },
            |n| format!("{n} {}", mark(n == 0)),
        );
        let _ = writeln!(
            md,
            "{:<6} {:<11} {:>12}  {:>13}  {:>9}  {:>6}  {:>21}  {:<31}  {invariants}",
            c.cycle,
            format!("{} min {:02}", c.load_s / 60, c.load_s % 60),
            thousands(c.acked_epochs),
            format!(
                "{} {}",
                megabytes(c.lost_unsynced_bytes),
                mark(c.lost_unsynced_bytes > 0)
            ),
            cold,
            thousands(c.pinned_relays),
            format!(
                "{} / {} {}",
                thousands(c.present_epochs),
                thousands(c.acked_epochs),
                mark(c.present_epochs == c.acked_epochs)
            ),
            id_index,
        );
    }
    let passed = cycles.iter().filter(|c| c.passes()).count();
    let all = all_pass(cycles_asked, cycles);
    let lost: u64 = cycles
        .iter()
        .map(|c| c.acked_epochs - c.present_epochs)
        .sum();
    let outside: u64 = cycles.iter().map(|c| c.locator_gaps_outside_marked).sum();
    let skips: u64 = cycles.iter().map(|c| c.skipped_outside_marked).sum();
    // A cycle with no doctor document counts as one: no check that did not run passes.
    let violations: u64 = cycles.iter().map(|c| c.invariants.unwrap_or(1)).sum();
    let _ = writeln!(
        md,
        "{} {passed} of {cycles_asked} cycles · {} acknowledged epochs · {} lost · {} pinned relays at the kills · \
         {} locator gaps outside marked days · {} skipped locator inserts outside marked days · {} invariant \
         violations",
        mark(all),
        thousands(checked(cycles)),
        thousands(lost),
        thousands(pinned(cycles)),
        thousands(outside),
        thousands(skips),
        thousands(violations),
    );
    md
}

/// The relays with a `pinned` time at the kills, over the cycles: v0.2 row 3 of docs/EXIT.md asks above 0, so the
/// `pinned` rule judged no cycle on its rows alone.
fn pinned(cycles: &[Cycle]) -> u64 {
    cycles.iter().map(|c| c.pinned_relays).sum()
}

/// The acknowledged epochs of the drill: those of its last cycle, which checks every epoch since the start.
pub fn checked(cycles: &[Cycle]) -> u64 {
    cycles.last().map_or(0, |c| c.acked_epochs)
}

fn megabytes(bytes: u64) -> String {
    format!("{:.1} MB", float(bytes) / 1e6)
}

/// The flags of the run as the report keeps them, so a held-out script finds the report of its test: `--cycles`
/// with its value, given or not, then every other argument after `crash-drill` but those that name places.
fn flags(cycles: u32) -> String {
    let args: Vec<String> = std::env::args()
        .skip_while(|a| a != "crash-drill")
        .skip(1)
        .collect();
    let mut kept = vec!["--cycles".to_owned(), cycles.to_string()];
    let mut skip_value = false;
    for a in args {
        let named = |flag: &str| a == flag || a.starts_with(&format!("{flag}="));
        if skip_value {
            skip_value = false;
        } else if ["--compose", "--crash", "--corpus", "--cycles"]
            .iter()
            .any(|f| named(f))
        {
            skip_value = !a.contains('=');
        } else {
            kept.push(a);
        }
    }
    kept.join(" ")
}

/// Runs the drill and prints its report; Ok(true) when every cycle passes.
pub async fn run(args: Args) -> io::Result<bool> {
    let started_ms = now_ms();
    let common = PathBuf::from(git(&[
        "rev-parse",
        "--path-format=absolute",
        "--git-common-dir",
    ])?);
    let folder = common.join("crash-drill").join(utc_name(started_ms));
    let work = folder.join("work");
    std::fs::create_dir_all(&work)?;
    let result = run_in(&args, started_ms, &folder, &work).await;
    let images = stack::remove_images(&stack::run_project());
    let removed = std::fs::remove_dir_all(&work);
    let passed = result?;
    images?;
    removed?;
    Ok(passed)
}

async fn run_in(args: &Args, started_ms: u64, folder: &Path, work: &Path) -> io::Result<bool> {
    let step_s = args.minutes * 60;
    let needed =
        f64::from(X_LIVE) * LIVE_EVENTS_PER_S * float(step_s) * f64::from(args.cycles) * 1.05;
    let needed_events = format!("{needed:.0}").parse::<u64>().unwrap_or(0);
    let net = Relays::spawn(RELAYS, &work.join("served.log"), None, LIVE_BUDGET).await?;
    let urls: Vec<String> = (0..RELAYS).map(|i| net.registry_url(i)).collect();
    let ips: Vec<_> = (0..RELAYS).map(|i| net.ip(i)).collect();
    let share = CORPUS_R / float(u64::try_from(RELAYS).unwrap_or(1));
    let compose = std::fs::canonicalize(&args.compose)?;
    let stack = Stack::prepare(&compose, work, &urls, &ips, &args.memory, share)?;
    // The shares first, on the load test stack alone: the drill's file needs the limit that they give.
    let shape = stack.shape()?;
    let mut stack = stack.and_file(&std::fs::canonicalize(&args.crash)?);
    stack.set_env(
        "BB_CRASH_CH_MEM",
        (shape.clickhouse_bytes + LAZYFS_BYTES).to_string(),
    );
    stack.run(&["build", "clickhouse"])?;
    let max_event_size = usize::try_from(shape.max_event_size).unwrap_or(usize::MAX);
    let mut source = match &args.corpus {
        Some(dir) => {
            let (file, _) = export(dir, work, needed_events, RELAYS)?;
            Source::file(&file, RELAYS, max_event_size, 6)?
        }
        None => Source::synthetic(
            usize::try_from(needed_events).unwrap_or(usize::MAX),
            started_ms / 1000,
            RELAYS,
        ),
    };
    if let Err(e) = stack.up(&shape).and_then(|()| checkpoint(&stack)) {
        let _ = stack.down();
        return Err(e);
    }
    let result = cycles(args, &stack, &net, &mut source, folder).await;
    let down = stack.down();
    let cycles = result?;
    down?;
    let build = format!(
        "dev-{}",
        git(&["rev-parse", "--short=7", "HEAD"]).unwrap_or_default()
    );
    let md = render(&build, args.cycles, &cycles);
    let doc = json!({
        "format": "crash-drill/1",
        "commit": git(&["rev-parse", "HEAD"]).unwrap_or_default(),
        "build": build,
        "flags": flags(args.cycles),
        "cycles": cycles.iter().map(Cycle::to_json).collect::<Vec<Value>>(),
        "statistics_tables": null,
    });
    let text = serde_json::to_string_pretty(&doc).map_err(io::Error::other)?;
    std::fs::write(folder.join("report.json"), text)?;
    std::fs::write(folder.join("report.md"), &md)?;
    let mut out = io::stdout().lock();
    out.write_all(md.as_bytes())?;
    writeln!(out, "acked_epochs_checked {}", checked(&cycles))?;
    Ok(all_pass(args.cycles, &cycles))
}

/// Writes the setup of `Stack::up` to disk before the first cycle, as on a host whose kernel wrote it back long before
/// the crash: ClickHouse writes the files of the SQL users of `migrate` with no fsync, so the first drop would lose
/// them and collect could not log in again (#1962, docs/spec/code.md#crash-drill). First the wait until ClickHouse has
/// written the lists of its access folder, which it does 60 s after the last change and then removes the mark of that
/// change: a list written after the checkpoint is lost at the drop with the mark already gone, so no start rebuilds
/// it (measured on ClickHouse 26.8). Then every byte that LazyFS holds goes to the folder below it, with no fsync.
fn checkpoint(stack: &Stack) -> io::Result<()> {
    stack.run(&["exec", "-T", "clickhouse", "sh", "-c", LISTS_WRITTEN])?;
    stack
        .run(&[
            "exec",
            "-T",
            "clickhouse",
            "drill-lazyfs",
            "lazyfs::cache-checkpoint",
            "checkpoint is done",
        ])
        .map(drop)
}

/// Waits until the access folder of ClickHouse holds no `need_rebuild_lists.mark`; fails after 300 s, five times the
/// delay of the lists.
const LISTS_WRITTEN: &str = "i=0; while [ -e /var/lib/clickhouse/access/need_rebuild_lists.mark ]; do \
    i=$((i + 1)); [ $i -lt 300 ] || { echo 'ClickHouse did not write its access lists in 300 s' >&2; exit 1; }; \
    sleep 1; done";

/// Every cycle asked ran and passed, and a relay had a `pinned` time at a kill.
fn all_pass(cycles_asked: u32, cycles: &[Cycle]) -> bool {
    cycles.len() == usize::try_from(cycles_asked).unwrap_or(0)
        && cycles.iter().all(Cycle::passes)
        && pinned(cycles) > 0
}

/// PostgreSQL of the stack: the rows of `sql`, tab-separated.
fn psql(stack: &Stack, sql: &str) -> io::Result<String> {
    stack.run(&[
        "exec",
        "-T",
        "postgres",
        "psql",
        "-v",
        "ON_ERROR_STOP=1",
        "-AtF",
        "\t",
        "-U",
        "bigbrotr",
        "-d",
        "bigbrotr",
        "-c",
        sql,
    ])
}

/// `(epoch, W in ms)` of every `batch` row of the live lane of collect.
fn batch(stack: &Stack) -> io::Result<Vec<(u64, i64)>> {
    psql(
        stack,
        "SELECT epoch, (extract(epoch FROM w) * 1000)::bigint FROM batch WHERE writer = 'live' ORDER BY epoch",
    )?
    .lines()
    .map(|l| match l.split_once('\t') {
        Some((e, w)) => Ok((e.parse().map_err(|_| bad(l))?, w.parse().map_err(|_| bad(l))?)),
        None => Err(bad(l)),
    })
    .collect()
}

/// Waits until ClickHouse answers, or fails at `CLICKHOUSE_BACK`.
async fn clickhouse_back(ch: &Ch) -> io::Result<()> {
    let deadline = tokio::time::Instant::now() + CLICKHOUSE_BACK;
    loop {
        match ch.query("SELECT 1") {
            Ok(_) => return Ok(()),
            Err(e) if tokio::time::Instant::now() >= deadline => {
                return Err(io::Error::other(format!(
                    "ClickHouse did not answer after the drop: {e}"
                )));
            }
            Err(_) => tokio::time::sleep(Duration::from_secs(1)).await,
        }
    }
}

async fn cycles(
    args: &Args,
    stack: &Stack,
    net: &Relays,
    source: &mut Source,
    folder: &Path,
) -> io::Result<Vec<Cycle>> {
    let ch = Ch::parse(&stack.ch_url())?;
    let per_s = f64::from(X_LIVE) * LIVE_EVENTS_PER_S;
    let mut done = Vec::new();
    for cycle in 1..=args.cycles {
        // The first cycle starts on the collect of `Stack::up`; each later one after the clean stop of the checks.
        // `start` waits until collect is healthy: its first epoch after the start repair is acknowledged.
        if cycle > 1 {
            stack.start(&["collect"])?;
        }
        let t0 = now_ms();
        let load = feed::feed(net, source, per_s, Duration::from_secs(args.minutes * 60));
        let metrics = stack.metrics_addr();
        // A scrape on loopback, every 10 s: the feed waits for it at most the 5 s of its timeout and then catches up
        // on its schedule.
        let (_, cold) = peak_while(load, COLD_EVERY, || {
            stack::metric(&stack::scrape(&metrics)?, COLD_BYTES)
        })
        .await;
        let load_s = (now_ms() - t0) / 1000;

        // The crash: collect first, so no epoch is acknowledged after the epochs are read. `pinned` is read after
        // `batch`: an epoch transaction that commits from the socket of the killed collect writes its `batch` row and
        // its `pinned` moves at once, so every epoch read has its `pinned` moves in the read.
        stack.run(&["kill", "-s", "KILL", "collect"])?;
        let log = stack.run(&["logs", "--no-color", "--no-log-prefix", "collect"])?;
        std::fs::write(folder.join("collect.log"), &log)?;
        let acked = acked(&logged_epochs(&log), &batch(stack)?);
        let pinned = pinned_of(&psql(stack, PINNED_SQL)?)?;
        let lose = async {
            let dropped = stack.run(&["exec", "-T", "clickhouse", "drill-crash"])?;
            let bytes = unsynced_bytes(&dropped).ok_or_else(|| {
                io::Error::other(format!("drill-crash printed no unsynced_bytes: {dropped}"))
            })?;
            stack.run(&[
                "exec",
                "-T",
                "clickhouse",
                "sh",
                "-c",
                "echo > /run/drill/restart",
            ])?;
            Ok(bytes)
        };
        // The next start of collect runs the repair of an unclean stop; a clean stop then empties the journal, so
        // doctor reads no epoch in flight.
        let (judged, lost_unsynced_bytes) =
            around_the_drop(&ch, RECORD, &acked, &pinned, lose, async {
                stack.start(&["collect"])
            })
            .await?;
        stack.run(&["stop", "--timeout", "40", "collect"])?;
        let journal = psql(
            stack,
            "SELECT (SELECT count(*) FROM epoch_journal) + (SELECT count(*) FROM live_journal)",
        )?;
        let w_last = windows(&acked).last().copied().unwrap_or(0);
        let gaps = gaps(&ch, RECORD, w_last)?;
        let marked = marked_of(&psql(stack, MARKED_SQL)?)?;
        let skipped = skipped(&log, &acked, &marked);
        let marked: BTreeSet<u32> = marked
            .into_iter()
            .filter_map(|(table, ins)| (table == "id_index").then_some(ins))
            .collect();
        let (invariants, why) = if journal.trim() == "0" {
            let doctor = stack
                .command(&[
                    "run",
                    "--rm",
                    "--no-deps",
                    "-T",
                    "migrate",
                    "doctor",
                    "--json",
                ])
                .output()?;
            let text = String::from_utf8_lossy(&doctor.stdout);
            let n = invariants(&text);
            let why = n.is_none().then(|| {
                format!(
                    "doctor exited {}: {}",
                    doctor.status,
                    String::from_utf8_lossy(&doctor.stderr).trim()
                )
            });
            (n, why)
        } else {
            (
                None,
                Some(format!(
                    "the journals of collect hold {} rows after a clean stop",
                    journal.trim()
                )),
            )
        };
        let c = Cycle {
            cycle,
            load_s,
            acked_epochs: u64::try_from(acked.len()).unwrap_or(u64::MAX),
            present_epochs: judged.present_epochs,
            judged_rows: judged.judged_rows,
            lost_unsynced_bytes,
            // A gauge of bytes: a whole number, never negative.
            cold_bytes_max: cold.map(|b| format!("{b:.0}").parse().unwrap_or(0)),
            pinned_relays: u64::try_from(pinned.len()).unwrap_or(u64::MAX),
            locator_gaps: gaps.values().sum(),
            locator_gaps_outside_marked: outside(&gaps, &marked),
            skipped_inserts: skipped.inserts,
            skipped_outside_marked: skipped.outside_marked,
            marked_days: marked.into_iter().collect(),
            invariants,
            why,
        };
        eprintln!(
            "crash drill cycle {cycle}: {} acknowledged, {} present, {} unsynced bytes dropped",
            c.acked_epochs, c.present_epochs, c.lost_unsynced_bytes
        );
        done.push(c);
    }
    Ok(done)
}

#[cfg(test)]
mod tests {
    use super::*;

    // Property: an epoch is acknowledged when collect logged it or `batch` holds it; one logged without its batch row
    // has no window, so it is not present; a log line that is no JSON, of another message, or without its number or
    // rows is no epoch (the log of collect also holds lines of other kinds, and a line cut by the kill). Source of
    // truth: the lines written here in the form of crates/bigbrotr/src/logs.rs.
    #[test]
    fn epochs_come_from_the_log_and_batch() {
        let log = concat!(
            "{\"ts\":\"t\",\"level\":\"DEBUG\",\"msg\":\"epoch acknowledged\",\"rows\":12,\"chain_ms\":3,\"epoch.id\":1}\n",
            "{\"msg\":\"epoch acknowledged\",\"rows\":7,\"epoch.id\":2}\n",
            "{\"msg\":\"session open\",\"epoch.id\":9,\"rows\":1}\n",
            "{\"msg\":\"epoch acknowledged\",\"epoch.id\":5}\n",
            "{\"msg\":\"epoch acknowledged\",\"rows\":4,\"epoch.id\":3}\n",
            "{\"msg\":\"epoch ackn\n",
            "not json at all\n",
        );
        let logged = logged_epochs(log);
        assert_eq!(logged, BTreeMap::from([(1, 12), (2, 7), (3, 4)]));
        let acked = acked(&logged, &[(1, 1000), (2, 2000), (4, 4000)]);
        let numbers: Vec<u64> = acked.iter().map(|a| a.epoch).collect();
        assert_eq!(numbers, [1, 2, 3, 4]);
        assert_eq!(acked[2].w_ms, None, "epoch 3 lost its batch row");
        assert_eq!(
            acked[3].logged_rows, None,
            "epoch 4 was cut before its log line"
        );
        let prints = BTreeMap::from([(1000, (5, 1)), (2000, (3, 2))]);
        assert_eq!(present(&acked, &prints, &prints), 3);
        assert_eq!(windows(&acked), BTreeSet::from([1000, 2000, 4000]));
    }

    // Property: windows that hold more live rows than all the epochs logged stop the drill; as many or fewer do not,
    // also when one window holds more than its own epoch (the next one takes the copies an epoch got after its W);
    // an epoch without its log line skips the check. Source of truth: the counts written here.
    #[test]
    fn windows_over_the_logged_rows_stop_the_drill() {
        let a = |epoch, w, rows| Acked {
            epoch,
            w_ms: Some(w),
            logged_rows: rows,
        };
        let acked = [
            a(1, 1000, Some(5)),
            a(2, 2000, Some(3)),
            a(3, 2000, Some(4)),
        ];
        let ok = BTreeMap::from([(1000, (2, 0)), (2000, (10, 0))]);
        windows_hold_epochs(&acked, &ok).unwrap();
        let over = BTreeMap::from([(1000, (6, 0)), (2000, (7, 0))]);
        assert!(windows_hold_epochs(&acked, &over).is_err());
        let cut = [a(1, 1000, Some(5)), a(2, 2000, None)];
        windows_hold_epochs(&cut, &over).unwrap();
    }

    // Property: a cycle object of report.json has the fields of `crash-drill/1` in docs/spec/code.md#load-report,
    // no other, and the later stages' fields are null. Source of truth: the field list of the spec, read here by
    // a parser of its own: the names in backticks at the top level of the parentheses after "one object per cycle".
    #[test]
    fn cycle_fields_match_code_md() {
        let spec = include_str!("../../../../docs/spec/code.md");
        let list = spec
            .split("`cycles` (one object per cycle: ")
            .nth(1)
            .expect("code.md names the cycle object");
        let (mut depth, mut inside, mut name, mut names) =
            (0, false, String::new(), BTreeSet::new());
        for c in list.chars() {
            match c {
                '(' if !inside => depth += 1,
                ')' if !inside && depth == 0 => break,
                ')' if !inside => depth -= 1,
                '`' if inside => {
                    if depth == 0 {
                        names.insert(std::mem::take(&mut name));
                    }
                    name.clear();
                    inside = false;
                }
                '`' => inside = true,
                c if inside => name.push(c),
                _ => {}
            }
        }
        let doc = Cycle::default().to_json();
        let keys: BTreeSet<String> = doc.as_object().unwrap().keys().cloned().collect();
        assert_eq!(keys, names);
        for later in ["repaired_days", "by_arrival_gaps", "statistics_differences"] {
            assert_eq!(doc[later], Value::Null, "{later}");
        }
    }

    // Property: the bytes dropped are those of the line of drill-crash, 0 when LazyFS held none, and no line is no
    // number. Source of truth: the lines that tests/load/lazyfs/drill-crash prints.
    #[test]
    fn unsynced_bytes_from_drill_crash() {
        assert_eq!(unsynced_bytes("unsynced_bytes 2097152\n"), Some(2_097_152));
        assert_eq!(unsynced_bytes("unsynced_bytes 0\n"), Some(0));
        assert_eq!(unsynced_bytes("kill: no such process\n"), None);
    }

    // Property: the invariants of a doctor/1 document are their sum; a document without them, or no document (the
    // `epoch-in-flight` problem prints none), is no number, so a cycle never passes on a check that did not run.
    // Source of truth: the example of docs/spec/cli.md#doctor.
    #[test]
    fn invariants_of_doctor() {
        let doc = r#"{ "format": "bigbrotr.doctor/1", "invariants": { "sightings_without_event": 0,
            "events_without_sighting": 2, "sessions_beyond_data": 0, "cursors_beyond_acknowledged": 1 } }"#;
        assert_eq!(invariants(doc), Some(3));
        assert_eq!(invariants(r#"{ "format": "bigbrotr.doctor/1" }"#), None);
        assert_eq!(invariants(""), None);
    }

    // Property: report.md has the table of docs/spec/code.md#crash-drill with the v0.2 id_index column, the cold
    // bytes held and the pinned relays, and the summary line; a cycle with no dropped byte, no cold byte held (or no
    // reading), a lost epoch, a gap or a skipped insert outside a marked day, or no doctor document fails, and the
    // summary counts it; a drill with no pinned relay at any kill fails though each cycle passes. Source of truth:
    // the lines of the spec.
    #[test]
    fn render_has_the_summary_line() {
        let good = Cycle {
            cycle: 1,
            load_s: 192,
            acked_epochs: 96,
            present_epochs: 96,
            judged_rows: 41_000,
            lost_unsynced_bytes: 2_100_000,
            cold_bytes_max: Some(48_000_000),
            pinned_relays: 12,
            locator_gaps: 4,
            locator_gaps_outside_marked: 0,
            skipped_inserts: 1,
            skipped_outside_marked: 0,
            marked_days: vec![20_804],
            invariants: Some(0),
            why: None,
        };
        let two = |a: &Cycle, b: &Cycle| render("dev-91c07ab", 2, &[a.clone(), b.clone()]);
        let second = Cycle {
            cycle: 2,
            acked_epochs: 190,
            present_epochs: 190,
            ..good.clone()
        };
        let md = two(&good, &second);
        assert!(md.starts_with("crash drill · bigbrotr dev-91c07ab · 2 cycles at 10× live · lazyfs on /var/lib/clickhouse\n"), "{md}");
        assert!(md.contains("3 min 12"), "{md}");
        assert!(md.contains("48.0 MB ✓"), "{md}");
        assert!(md.contains("gaps and skips in marked days ✓"), "{md}");
        assert!(md.ends_with(
            "✓ 2 of 2 cycles · 190 acknowledged epochs · 0 lost · 24 pinned relays at the kills · 0 locator gaps \
             outside marked days · 0 skipped locator inserts outside marked days · 0 invariant violations\n"
        ), "{md}");

        let bad = Cycle {
            cycle: 2,
            acked_epochs: 190,
            present_epochs: 189,
            locator_gaps_outside_marked: 1,
            skipped_outside_marked: 2,
            lost_unsynced_bytes: 0,
            invariants: None,
            why: Some("doctor exited 1".into()),
            ..good.clone()
        };
        let md = two(&good, &bad);
        assert!(md.ends_with(
            "✗ 1 of 2 cycles · 190 acknowledged epochs · 1 lost · 24 pinned relays at the kills · 1 locator gaps \
             outside marked days · 2 skipped locator inserts outside marked days · 1 invariant violations\n"
        ), "{md}");
        assert!(md.contains("189 / 190 ✗"), "{md}");
        assert!(md.contains("1 gaps · 2 skips outside marked ✗"), "{md}");
        assert!(md.contains("none ✗ (doctor exited 1)"), "{md}");
        // A skipped insert outside a marked day alone fails its cycle.
        let skip = Cycle {
            skipped_outside_marked: 1,
            ..second.clone()
        };
        assert!(two(&good, &skip).contains("✗ 1 of 2 cycles"));
        // No cold byte held, or no reading of the cold bytes: the cycle did not test the pinned rule.
        for cold in [Some(0), None] {
            let md = two(
                &good,
                &Cycle {
                    cold_bytes_max: cold,
                    ..second.clone()
                },
            );
            assert!(md.contains("✗ 1 of 2 cycles"), "{md}");
            assert!(
                md.contains(if cold.is_some() {
                    "0.0 MB ✗"
                } else {
                    "none ✗"
                }),
                "{md}"
            );
        }
        // Each cycle passes, but no relay had a pinned time at a kill: the drill does not pass.
        let unpinned = |c: &Cycle| Cycle {
            pinned_relays: 0,
            ..c.clone()
        };
        let md = two(&unpinned(&good), &unpinned(&second));
        assert!(
            md.starts_with("crash drill") && md.contains("✗ 2 of 2 cycles"),
            "{md}"
        );
        assert!(md.contains("0 pinned relays at the kills"), "{md}");
        // A drill stopped before its last cycle does not pass, whatever its cycles show.
        let md = render("dev-91c07ab", 20, &[good]);
        assert!(md.contains("✗ 1 of 20 cycles"), "{md}");
    }

    // Property: a skip line of the writer counts when its epoch is acknowledged (logged or with its batch row), once
    // per epoch, table and day; in `outside_marked` when that table and day have no `marked_day` row; a skip of an
    // epoch that was not acknowledged counts in neither; a line cut by the kill, of another message or without a
    // field is no skip. Source of truth: the lines written here in the form of crates/bigbrotr/src/logs.rs, the
    // fields of the `tracing::warn!` of crates/store/src/writer.rs in the span `epoch`.
    #[test]
    fn skip_lines_count_by_acknowledged_epoch() {
        let line = |epoch: u64, table: &str, ins: u32| {
            format!(
                "{{\"ts\":\"t\",\"level\":\"WARN\",\"msg\":\"{SKIP_LINE}\",\"table\":\"{table}\",\"ins\":{ins},\
                 \"epoch.id\":{epoch}}}\n"
            )
        };
        let log = [
            line(1, "id_index", 20_800),
            line(1, "id_index", 20_800),
            line(1, "tags", 20_800),
            line(2, "id_index", 20_801),
            line(9, "id_index", 20_801),
            "{\"msg\":\"locator insert skipped; its insert day is marked\",\"table\":\"tags\",\"epoch.id\":2}\n".into(),
            "{\"msg\":\"locator insert skipped; its ins".into(),
        ]
        .concat();
        let acked = acked(&BTreeMap::from([(1, 5)]), &[(1, 1000), (2, 2000)]);
        let marked = BTreeSet::from([("id_index".to_owned(), 20_800), ("tags".to_owned(), 20_801)]);
        let s = skipped(&log, &acked, &marked);
        assert_eq!(
            s,
            Skipped {
                inserts: 3,
                outside_marked: 2
            },
            "tags 20800 and id_index 20801 unmarked"
        );
        let all = BTreeSet::from([
            ("id_index".to_owned(), 20_800),
            ("id_index".to_owned(), 20_801),
            ("tags".to_owned(), 20_800),
        ]);
        assert_eq!(skipped(&log, &acked, &all).outside_marked, 0);
        assert_eq!(skipped(&log, &[], &BTreeSet::new()), Skipped::default());
    }

    // Property: the rows of PostgreSQL parse to the pinned time of each relay and to the marked days by table; a row
    // that is no pair of numbers (or of a name and a number) is an error, never a value left out. Source of truth: the
    // `psql -AtF TAB` lines written here.
    #[test]
    fn pinned_and_marked_rows_parse() {
        assert_eq!(
            pinned_of("7\t1796811422000\n12\t1796811423001\n").unwrap(),
            BTreeMap::from([(7, 1_796_811_422_000), (12, 1_796_811_423_001)])
        );
        assert_eq!(pinned_of("").unwrap(), BTreeMap::new());
        assert!(pinned_of("7\t\n").is_err());
        assert!(pinned_of("7 1796811422000\n").is_err());
        assert_eq!(
            marked_of("id_index\t20800\ntags\t20801\n").unwrap(),
            BTreeSet::from([("id_index".to_owned(), 20_800), ("tags".to_owned(), 20_801)])
        );
        assert!(marked_of("id_index\tday\n").is_err());
    }

    // Property: the peak is the largest value read while the load runs, a read that gave none left out; the reads
    // run at the start and once per period until the load ends, and none after it; with no value read the peak is
    // none. Source of truth: the values handed out here, on the paused clock of tokio, so no wall time passes.
    #[tokio::test(start_paused = true)]
    async fn peak_while_keeps_the_largest_read() {
        let mut values = vec![Some(3.0), None, Some(9.0), Some(4.0), Some(100.0)].into_iter();
        let mut reads = 0;
        let load = async {
            tokio::time::sleep(Duration::from_secs(35)).await;
            "fed"
        };
        let (out, peak) = peak_while(load, Duration::from_secs(10), || {
            reads += 1;
            values.next().flatten()
        })
        .await;
        assert_eq!(
            (out, peak, reads),
            ("fed", Some(9.0), 4),
            "reads at 0, 10, 20 and 30 s"
        );
        let (_, none) = peak_while(async {}, Duration::from_secs(10), || None).await;
        assert_eq!(none, None);
    }
}
