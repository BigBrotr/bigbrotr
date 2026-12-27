//! Load test row 3 (docs/spec/code.md#load-row3): 1 × live and history for an hour, first, on a stack of its own.
//! The 1,984 fed relays hold the history export in a store on disk (docs/spec/code.md#history-store): the relay of
//! rank r is a NIP-77 relay for an even r and a `paged` relay for an odd r. They push the newest events of the export
//! at 1 × live; the store holds the older ones until the least bytes that collect can take from them reach twice the
//! row at the `bandwidth` of the stack. The harness checks that the layout can carry the `bandwidth` before `up`.
//! The row starts at the first history request that a fed relay receives and lasts `ROW_S`; then row 0 `during` 3
//! (the served log and every `ok` history session against the store), the idle reading of its collect, and `down`.

use std::fmt::Write as _;
use std::fs::File;
use std::io::{self, BufWriter, Write as _};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::Arc;
use std::time::Duration;

use bigbrotr_core::Kind;
use bigbrotr_core::doc::thousands;
use serde_json::json;

use super::machine::Machine;
use super::report::Measure;
use super::row0::Completeness;
use super::stack::{BANDWIDTH_BYTES_S, Shape, Stack};
use super::{
    Args, CORPUS_R, DURING, EXPORT_MEMORY_GB, EXPORT_THREAD_MEMORY_GB, HARNESS, LIVE_BUDGET,
    LIVE_EVENTS_PER_S, NORMAL, RECORD, RELAYS, RELAYS_PER_ADDRESS, Relays, Run, feed, float, idle,
    now_ms, row0, row5, sample, watch, whole,
};
use crate::fixtures::{keys, signed};
use crate::{Store, store};

/// The length of the row: an hour, 4 minutes with `--quick`.
pub const ROW_S: u64 = 3600;
pub const QUICK_ROW_S: u64 = 240;
/// The settle time of the credit (docs/spec/flow.md#credit-settles) is this part of the row: 300 s of the hour, and
/// the same part, 20 s, of the 4 minutes of `--quick`, so its row has every measure.
const SETTLE_PART: u64 = 12;
/// The requests a minute at which collect starts with a host (`net::addr::REQUESTS_PER_MINUTE`): replay depends on core
/// only, so the number is written here.
const REQUESTS_PER_MINUTE: f64 = 18.0;
/// The history, audit and body fetch sockets that collect holds on one address (docs/spec/collect.md#limits).
const SOCKETS_PER_ADDRESS: usize = 12;
/// The events of one `REQ` page and of one body fetch.
const PAGE_EVENTS: f64 = 500.0;
/// The layout must carry this many times the `bandwidth`.
const CAPACITY_MARGIN: f64 = 1.05;
/// The longest wait for the first history request after `up`: a hang guard.
const CLOCK_LIMIT: Duration = Duration::from_secs(1800);
/// The credit gauge moves at the 10 s tick of the governor: one sample of each tick counts.
const TICK_MS: u64 = 10_000;
/// A window of docs/spec/flow.md#credit-settles.
const WINDOW_MS: u64 = 3_600_000;
/// The parts of the row whose mean collector memory the row compares: 10 minutes, or half of a shorter row.
const MEMORY_PART_MS: u64 = 600_000;
/// `--quick`: the history spans the 90 days before the live events, each event padded to the mean JSON of the test
/// corpus (1,167 B, docs/spec/code.md#history-store), on 1 to 19 relays.
const QUICK_SPAN_S: u64 = 90 * 86_400;
const QUICK_JSON: usize = 1167;
/// The events that the threads of `generate` sign at once, in order.
const QUICK_BLOCK: u64 = 65_536;
/// The least bytes that one event of the corpus gives at the least: the export reads enough files for the target at
/// this rate. Measured on one file (#1372 study): 17.9 pairs per event of 1,167 B, about 11 kB when half the pairs
/// are on `paged` relays, so this leaves a margin of more than 2.
const LEAST_BYTES_PER_EVENT: u64 = 4000;
/// Events of the test corpus in one Parquet file (`super::EVENTS_PER_FILE`).
const EVENTS_PER_FILE: u64 = 2_500_000;

/// The class of the fed relay of rank `rank`: NIP-77 for an even rank, `paged` for an odd one.
pub fn paged(rank: usize) -> bool {
    rank % 2 == 1
}

/// The settle time of a row of `row_s` seconds, in ms.
pub fn settle_ms(row_s: u64) -> u64 {
    row_s * 1000 / SETTLE_PART
}

/// The least bytes that the store must hold: twice the row at `bandwidth` bytes a second.
pub fn least_bytes_target(row_s: u64, bandwidth: u64) -> u64 {
    2 * row_s * bandwidth
}

/// The history range in bytes a second that the layout gives (docs/spec/code.md#load-row3): collect starts at
/// `REQUESTS_PER_MINUTE` with each host and holds at most `SOCKETS_PER_ADDRESS` history sockets on one address, its first
/// pages carry `PAGE_EVENTS` events of `mean_json` bytes, and the NIP-77 rounds take no request, so their
/// `nip77_id_bytes` come over the `seconds` of the measure on top.
pub fn capacity(
    relays: usize,
    addresses: usize,
    mean_json: f64,
    nip77_id_bytes: u64,
    seconds: u64,
) -> f64 {
    let sockets = relays.min(SOCKETS_PER_ADDRESS.saturating_mul(addresses));
    float(u64::try_from(sockets).unwrap_or(u64::MAX)) * REQUESTS_PER_MINUTE / 60.0
        * PAGE_EVENTS
        * mean_json
        + float(nip77_id_bytes) / float(seconds.max(1))
}

/// Refuses a layout whose `capacity` is below `CAPACITY_MARGIN` × `bandwidth` (bytes a second), with both in MB/s.
pub fn check_capacity(capacity: f64, bandwidth: u64) -> io::Result<()> {
    let need = CAPACITY_MARGIN * float(bandwidth);
    if capacity >= need {
        return Ok(());
    }
    Err(io::Error::new(
        io::ErrorKind::InvalidInput,
        format!(
            "row 3: the layout gives at most {:.1} MB/s of history, below {:.2} MB/s ({CAPACITY_MARGIN} x the bandwidth \
             of {:.1} MB/s)",
            capacity / 1e6,
            need / 1e6,
            float(bandwidth) / 1e6
        ),
    ))
}

/// The series and readings that the measures of row 3 come from: the row runs from `start_ms` to `end_ms`.
#[derive(Clone, Debug, Default)]
pub struct Facts {
    pub start_ms: u64,
    pub end_ms: u64,
    /// The settle time at the start of each window (`settle_ms`).
    pub settle_ms: u64,
    /// `bb_store_governor_credit_ratio`.
    pub credit: Vec<(u64, f64)>,
    /// `bb_net_received_bytes_total` of every method but `live` (`stack::metric_without`).
    pub history_bytes: Vec<(u64, f64)>,
    /// cgroup `memory.current` of collect.
    pub collect_memory: Vec<(u64, f64)>,
    pub live_p95_s: Option<f64>,
    pub parts_max: Option<f64>,
    /// `DelayedInserts` and `RejectedInserts` of ClickHouse `system.events` at the start and at the end.
    pub inserts_before: [f64; 2],
    pub inserts_after: [f64; 2],
}

/// The seven measures of row 3 in the order of docs/spec/code.md#load-report; a measure with nothing to measure is
/// left out, so the row is `not run`, never passed.
pub fn measures(f: &Facts) -> Vec<(&'static str, f64)> {
    let mut out = Vec::new();
    if let Some(v) = f.live_p95_s {
        out.push(("live_p95_s", v));
    }
    if let Some(v) = credit_spread(&f.credit, f.start_ms, f.end_ms, f.settle_ms) {
        out.push(("credit_spread", v));
    }
    let part = MEMORY_PART_MS.min((f.end_ms - f.start_ms) / 2);
    let mean = |from: u64, to: u64| mean(&f.collect_memory, from, to);
    if let (Some(first), Some(last)) = (
        mean(f.start_ms, f.start_ms + part),
        mean(f.end_ms - part, f.end_ms),
    ) && first > 0.0
    {
        out.push(("collector_memory_last_first", last / first));
    }
    if let Some(v) = rise_per_s(&f.history_bytes, f.start_ms + f.settle_ms, f.end_ms) {
        out.push(("history_mb_s", v / 1e6));
    }
    if let Some(v) = f.parts_max {
        out.push(("parts_max", v));
    }
    out.push(("inserts_delayed", f.inserts_after[0] - f.inserts_before[0]));
    out.push(("inserts_rejected", f.inserts_after[1] - f.inserts_before[1]));
    out
}

/// docs/spec/flow.md#credit-settles: in each window of `WINDOW_MS` from `start`, the samples of the 10 s tick after
/// its first `settle` ms; per window the largest |sample − median| ÷ median; the largest over the windows. `None`
/// with no sample, or a median of 0.
pub fn credit_spread(samples: &[(u64, f64)], start: u64, end: u64, settle: u64) -> Option<f64> {
    let mut spread: Option<f64> = None;
    let mut w = start;
    while w < end {
        let to = end.min(w + WINDOW_MS);
        // One sample per tick: the first of each 10 s from the end of the settle time.
        let mut ticks: Vec<f64> = Vec::new();
        let mut last_tick = None;
        for (ms, v) in samples
            .iter()
            .filter(|(ms, _)| *ms >= w + settle && *ms < to)
        {
            let tick = (ms - w - settle) / TICK_MS;
            if last_tick != Some(tick) {
                last_tick = Some(tick);
                ticks.push(*v);
            }
        }
        if !ticks.is_empty() {
            ticks.sort_by(f64::total_cmp);
            let n = ticks.len();
            let median = if n % 2 == 1 {
                ticks[n / 2]
            } else {
                f64::midpoint(ticks[n / 2 - 1], ticks[n / 2])
            };
            if median <= 0.0 {
                return None;
            }
            let worst = ticks
                .iter()
                .map(|v| (v - median).abs() / median)
                .fold(0.0, f64::max);
            spread = Some(spread.map_or(worst, |s| s.max(worst)));
        }
        w = to;
    }
    spread
}

/// The rise of a counter from its first sample at or after `from` to its last before `to`, over the seconds between
/// those two samples. `None` with fewer than two samples.
pub fn rise_per_s(samples: &[(u64, f64)], from: u64, to: u64) -> Option<f64> {
    let mut inside = samples.iter().filter(|(ms, _)| *ms >= from && *ms < to);
    let first = inside.next()?;
    let last = inside.next_back()?;
    (last.0 > first.0).then(|| (last.1 - first.1) / (float(last.0 - first.0) / 1000.0))
}

fn mean(samples: &[(u64, f64)], from: u64, to: u64) -> Option<f64> {
    let v: Vec<f64> = samples
        .iter()
        .filter(|(ms, _)| *ms >= from && *ms < to)
        .map(|s| s.1)
        .collect();
    (!v.is_empty()).then(|| v.iter().sum::<f64>() / float(u64::try_from(v.len()).unwrap_or(1)))
}

/// The history export of a run: the newest events go live, the older ones into the store.
#[derive(Clone, Debug)]
pub struct Export {
    /// `relays TAB event JSON` lines of the live events.
    pub live: PathBuf,
    /// The same lines of the history, sorted by `created_at`, then `id`, in parts: each part holds whole hours, and
    /// the parts follow in this order.
    pub history: Vec<PathBuf>,
    /// The least bytes of the history lines, as the export counts them.
    pub least_bytes: u64,
    /// The corpus line of the report.
    pub line: String,
}

/// The line bytes of one part of the sorted history: a quarter of the memory of the export. DuckDB 2.0 runs out of
/// memory on one sort of more lines than its memory, while the export of those lines unsorted streams (#1963,
/// measured on 1 to 4 corpus files: 12 GB of lines sorted at once ran out of 4 GB on 4 threads, and 3 GB ran out of
/// 2 GB; a part of a quarter of the memory sorted in it each time).
pub const HISTORY_PART_BYTES: u64 = (EXPORT_MEMORY_GB << 30) / 4;

/// The files that the export reads for `live` events and `target` least bytes.
pub fn files_for(live: u64, target: u64) -> usize {
    usize::try_from((live + target / LEAST_BYTES_PER_EVENT).div_ceil(EVENTS_PER_FILE))
        .unwrap_or(usize::MAX)
}

/// The history export (docs/spec/code.md#history-store) of the first `files` Parquet files of `dir/events`, by
/// DuckDB, into `work`: each event (an ephemeral kind, and a JSON over `max_event_size`, left out: the build would
/// skip them) with its relays among the
/// `relays` relays with the most sightings on the events of those files, as `ranks TAB event JSON`. In the order
/// newest first (`created_at`, then `id`, both falling), the first `live` events go to the live file, and the events
/// after them to the history files, down to the first whose least bytes, added to those after the live ones, reach
/// `target`: per relay of an even rank 64 B (`store::ID_BYTES`), per relay of an odd rank (`paged`) the JSON, and
/// the JSON once when no relay of the event is `paged`. The cuts come from counts per day, then per second of one
/// day, then per event of one second, so no step holds a table per event. Fewer events than `live`, or fewer least
/// bytes than `target` after them, is an error that names the bytes held and needed.
///
/// The history goes unsorted into `history.parquet` with the number of its part: whole hours, oldest first, a new
/// part where the lines of the hours before reach a multiple of `part_bytes`. A second run of DuckDB then sorts one
/// part at a time into `history-<part>.tsv`, so no sort holds more than a part and its hours.
#[allow(clippy::too_many_arguments)]
pub fn export(
    dir: &Path,
    work: &Path,
    live: u64,
    target: u64,
    relays: usize,
    max_event_size: usize,
    files: usize,
    part_bytes: u64,
) -> io::Result<Export> {
    let mut all: Vec<PathBuf> = std::fs::read_dir(dir.join("events"))?
        .filter_map(Result::ok)
        .map(|e| e.path())
        .filter(|p| p.extension().is_some_and(|x| x == "parquet"))
        .collect();
    all.sort();
    let count = all.len();
    let take = files.clamp(1, count.max(1));
    all.truncate(take);
    let list: Vec<String> = all.iter().map(|p| format!("'{}'", p.display())).collect();
    let live_file = work.join("live.tsv");
    let stage = work.join("history.parquet");
    let numbers = work.join("history.numbers");
    let part = |k: u64| work.join(format!("history-{k}.tsv"));
    let id_bytes = store::ID_BYTES;
    let files = format!("read_parquet([{}])", list.join(", "));
    let settings = format!(
        "SET memory_limit = '{EXPORT_MEMORY_GB}GB'; SET threads = {threads}; SET preserve_insertion_order = false;
SET temp_directory = '{spill}';",
        threads = (EXPORT_MEMORY_GB / EXPORT_THREAD_MEMORY_GB).max(1),
        spill = work.join("duckdb.tmp").display(),
    );
    // `ev`: per event its relays (ranks), its JSON and its least bytes. A cut: the day, then the second, then the
    // event at which a running sum, newest first, reaches its threshold (`cut_sql`). `hours` gives the days and the
    // parts in one pass over `ev`; `t // 3600 // 24 = t // 86400`, and both rise with `t`. Each other read of `ev`
    // names its `t` as a range: DuckDB moves only a range on `t` into the Parquet scan, so the JSON is built only for
    // the events in it. Without one, each cut built the JSON of every event of the files: the second of a cut took
    // 68 s on one corpus file, 4 s with its range.
    let sql = format!(
        "{settings}
CREATE TEMP VIEW src AS SELECT * FROM {files} WHERE created_at IS NOT NULL AND NOT (kind BETWEEN 20000 AND 29999);
SET VARIABLE top = (SELECT map(list(relay), list(r)) FROM
  (SELECT relay, (row_number() OVER (ORDER BY n DESC, relay) - 1)::INTEGER AS r FROM
    (SELECT s.relay AS relay, count(*) AS n FROM (SELECT unnest(seen_on) AS s FROM src) GROUP BY 1)
    QUALIFY r < {relays}));
CREATE TEMP VIEW ev AS SELECT t, id, array_to_string(rl, ',') AS rs, event,
  {id_bytes} * len(list_filter(rl, lambda r: r % 2 = 0)) + strlen(event) * len(list_filter(rl, lambda r: r % 2 = 1))
  + CASE WHEN len(list_filter(rl, lambda r: r % 2 = 1)) = 0 THEN strlen(event) ELSE 0 END AS lb
  FROM (SELECT f.created_at AS t, f.id AS id,
    list_sort(list_distinct(list_filter(list_transform(f.seen_on, lambda s: getvariable('top')[s.relay]),
      lambda r: r IS NOT NULL))) AS rl,
    to_json(struct_pack(id := lower(hex(f.id)), pubkey := lower(hex(f.pubkey)), created_at := f.created_at,
      kind := f.kind, tags := json(f.tags), content := f.content, sig := lower(hex(f.sig))))::VARCHAR AS event
  FROM src f) WHERE len(rl) > 0 AND strlen(event) <= {max_event_size};
CREATE TEMP TABLE hours AS SELECT t // 3600 AS h, count(*) AS n, sum(lb)::HUGEINT AS b,
  sum(strlen(rs) + strlen(event) + 2)::HUGEINT AS s FROM ev GROUP BY 1;
CREATE TEMP TABLE days AS SELECT h // 24 AS d, sum(n)::BIGINT AS n, sum(b)::HUGEINT AS b FROM hours GROUP BY 1;
SET VARIABLE totals = (SELECT {{'n': coalesce(sum(n), 0), 'b': coalesce(sum(b), 0)}} FROM days);
SELECT CASE WHEN getvariable('totals').n < {live} THEN error(format(
  'history export: the {take} files hold {{}} events with a relay, the live feed needs {live}',
  getvariable('totals').n)) END;
{live_cut}
SET VARIABLE goal = getvariable('live').b + {target};
SELECT CASE WHEN getvariable('totals').b < getvariable('goal') THEN error(format(
  'history export: the {take} files hold {{}} B of least bytes below the live events, the row needs {target} B',
  getvariable('totals').b - getvariable('live').b)) END;
{store_cut}
CREATE TEMP TABLE parts AS SELECT h, (dense_rank() OVER (ORDER BY before // {part_bytes}) - 1)::BIGINT AS k FROM
  (SELECT h, sum(s) OVER (ORDER BY h) - s AS before FROM hours
    WHERE h BETWEEN getvariable('cut').t // 3600 AND getvariable('live').t // 3600);
COPY (SELECT concat(rs, chr(9), event) FROM ev WHERE t >= getvariable('live').t
  AND (t > getvariable('live').t OR id >= getvariable('live').id))
  TO '{live_out}' (FORMAT csv, HEADER false, QUOTE '', ESCAPE '', DELIMITER '\\x01');
COPY (SELECT p.k AS k, e.t AS t, e.id AS id, concat(e.rs, chr(9), e.event) AS line FROM ev e JOIN parts p
  ON e.t // 3600 = p.h WHERE e.t BETWEEN getvariable('cut').t AND getvariable('live').t
  AND (e.t < getvariable('live').t OR e.id < getvariable('live').id) AND (e.t > getvariable('cut').t OR e.id >= getvariable('cut').id))
  TO '{stage_out}' (FORMAT parquet, ROW_GROUP_SIZE {STAGE_ROW_GROUP});
COPY (SELECT getvariable('cut').b - getvariable('live').b, (SELECT count(DISTINCT k) FROM parts) AS parts)
  TO '{numbers_out}' (FORMAT csv, HEADER false);",
        live_cut = cut_sql("live", "n", &live.to_string()),
        store_cut = cut_sql("cut", "b", "getvariable('goal')"),
        part_bytes = part_bytes.max(1),
        live_out = live_file.display(),
        stage_out = stage.display(),
        numbers_out = numbers.display(),
    );
    let mut parts = 0;
    let done = duckdb(&sql, dir).and_then(|()| {
        let text = std::fs::read_to_string(&numbers)?;
        let bad = || io::Error::other(format!("{}: {:?}", numbers.display(), text.trim()));
        let (least, n) = text.trim().split_once(',').ok_or_else(bad)?;
        let least: u64 = least.parse().map_err(|_| bad())?;
        parts = n.parse().map_err(|_| bad())?;
        let mut sorts = settings.clone();
        for k in 0..parts {
            write!(
                sorts,
                "\nCOPY (SELECT line FROM read_parquet('{}') WHERE k = {k} ORDER BY t, id)
  TO '{}' (FORMAT csv, HEADER false, QUOTE '', ESCAPE '', DELIMITER '\\x01');",
                stage.display(),
                part(k).display()
            )
            .map_err(io::Error::other)?;
        }
        duckdb(&sorts, dir)?;
        Ok(least)
    });
    let removed = [&stage, &numbers]
        .into_iter()
        .filter(|f| f.exists())
        .try_for_each(std::fs::remove_file);
    let least_bytes = match done {
        Ok(least) => least,
        Err(e) => {
            for f in [live_file.clone()].into_iter().chain((0..parts).map(part)) {
                let _ = std::fs::remove_file(f);
            }
            return Err(e);
        }
    };
    removed?;
    let line = format!(
        "{} (Parquet, {take} of {count} files: {} live events, then history of {} least bytes)",
        dir.display(),
        thousands(live),
        thousands(least_bytes)
    );
    Ok(Export {
        live: live_file,
        history: (0..parts).map(part).collect(),
        least_bytes,
        line,
    })
}

/// Rows of a row group of `history.parquet`: the writer of each thread holds one in memory. Measured (#1963) on one
/// corpus file at 2 GB and 4 threads: the default of 122,880 rows ran out of memory, 8,192 did not.
const STAGE_ROW_GROUP: u64 = 8192;

/// Runs `sql` in DuckDB; a failure names the corpus `dir` and the output of DuckDB.
fn duckdb(sql: &str, dir: &Path) -> io::Result<()> {
    let out = Command::new("duckdb")
        .arg("-c")
        .arg(sql)
        .stdin(Stdio::null())
        .output()?;
    if out.status.success() {
        return Ok(());
    }
    let text = [out.stdout, out.stderr].concat();
    Err(io::Error::other(format!(
        "duckdb history export of {} failed: {}",
        dir.display(),
        String::from_utf8_lossy(&text).trim()
    )))
}

/// DuckDB statements that set the variable `name` to `{t, id, n, b}`: the event, newest first, at which the running
/// sum of `metric` (`n` the events, `b` the least bytes) over `ev` reaches `threshold`, with both sums up to it. Per
/// day (the table `days`), then per second of that day, then per event of that second. The range on `t` holds the
/// day `d` at any sign (`//` rounds toward 0, so day 0 also holds the 86,399 seconds before 0) and goes into the
/// Parquet scan.
fn cut_sql(name: &str, metric: &str, threshold: &str) -> String {
    format!(
        "SET VARIABLE {name}_d = (SELECT {{'d': d, 'n': cn - n, 'b': cb - b}} FROM (SELECT d, n, b,
  sum(n) OVER w AS cn, sum(b) OVER w AS cb FROM days WINDOW w AS (ORDER BY d DESC))
  WHERE c{metric} >= {threshold} ORDER BY d DESC LIMIT 1);
SET VARIABLE {name}_s = (SELECT {{'t': t, 'n': getvariable('{name}_d').n + cn - n, 'b': getvariable('{name}_d').b + cb - b}}
  FROM (SELECT t, n, b, sum(n) OVER w AS cn, sum(b) OVER w AS cb FROM
    (SELECT t, count(*) AS n, sum(lb)::HUGEINT AS b FROM ev WHERE t // 86400 = getvariable('{name}_d').d
      AND t BETWEEN getvariable('{name}_d').d * 86400 - 86399 AND getvariable('{name}_d').d * 86400 + 86399 GROUP BY 1)
    WINDOW w AS (ORDER BY t DESC))
  WHERE getvariable('{name}_d').{metric} + c{metric} >= {threshold} ORDER BY t DESC LIMIT 1);
SET VARIABLE {name} = (SELECT {{'t': t, 'id': id, 'n': getvariable('{name}_s').n + cn, 'b': getvariable('{name}_s').b + cb}}
  FROM (SELECT t, id, count(*) OVER w AS cn, sum(lb::HUGEINT) OVER w AS cb FROM ev
    WHERE t = getvariable('{name}_s').t WINDOW w AS (ORDER BY id DESC))
  WHERE getvariable('{name}_s').{metric} + c{metric} >= {threshold} ORDER BY id DESC LIMIT 1);
SELECT CASE WHEN getvariable('{name}') IS NULL THEN error('history export: no event reaches the cut {name}') END;
"
    )
}

/// The `--quick` history: generated events, newest first, until their least bytes reach `target`, with `created_at`
/// spread over the `QUICK_SPAN_S` before `base` (the first second of the live events), one event a second at most,
/// so the lines are in the order of `created_at` by construction; each on 1 to 19 of `relays` relays drawn from its
/// number, its JSON `QUICK_JSON` bytes. Writes `work/history.tsv`, oldest first; returns it and the least bytes.
pub fn generate(work: &Path, base: u64, relays: usize, target: u64) -> io::Result<(PathBuf, u64)> {
    let draw = |i: u64| {
        let mut seed = i ^ 0x6869_7374_6f72_7900; // "history"
        let k = 1 + crate::fixtures::splitmix64(&mut seed) % 19;
        let n = u64::try_from(relays.max(1)).unwrap_or(1);
        let mut on: Vec<u16> = (0..k)
            .filter_map(|_| u16::try_from(crate::fixtures::splitmix64(&mut seed) % n).ok())
            .collect();
        on.sort_unstable();
        on.dedup();
        on
    };
    let json = u64::try_from(QUICK_JSON).unwrap_or(u64::MAX);
    let least = |on: &[u16]| {
        let paged_on = on.iter().filter(|r| paged(usize::from(**r))).count();
        let ids = on.len() - paged_on;
        let body = if paged_on == 0 { json } else { 0 };
        store::ID_BYTES * u64::try_from(ids).unwrap_or(0)
            + json * u64::try_from(paged_on).unwrap_or(0)
            + body
    };
    let mut n = 0u64;
    let mut total = 0u64;
    while total < target {
        if n >= QUICK_SPAN_S {
            return Err(io::Error::other(format!(
                "quick history: {QUICK_SPAN_S} events of one second each hold {total} B, the row needs {target} B"
            )));
        }
        total += least(&draw(n));
        n += 1;
    }
    let path = work.join("history.tsv");
    let mut out = BufWriter::new(File::create(&path)?);
    let keys = keys();
    let threads = std::thread::available_parallelism()
        .map_or(1, usize::from)
        .min(8);
    // Event i (0 the newest) is at `base - 1 - i * SPAN / n`: n at most SPAN gives each its own second.
    let at = |i: u64| {
        base.saturating_sub(1).saturating_sub(
            u64::try_from(u128::from(i) * u128::from(QUICK_SPAN_S) / u128::from(n)).unwrap_or(0),
        )
    };
    // The JSON of an event is the bytes of its content and of the rest, which every event of the file shares: a
    // `created_at` of the same digits, kind 1, no tag.
    let rest = signed(&keys[0], at(0), Kind(1), Vec::new(), String::new())
        .to_json()
        .len();
    let content_len = QUICK_JSON.saturating_sub(rest);
    let mut hi = n;
    while hi > 0 {
        let lo = hi.saturating_sub(QUICK_BLOCK);
        let span: Vec<u64> = (lo..hi).rev().collect();
        let chunk = span.len().div_ceil(threads).max(1);
        let lines: Vec<Vec<u8>> = std::thread::scope(|s| {
            let handles: Vec<_> = span
                .chunks(chunk)
                .map(|part| {
                    let keys = &keys;
                    s.spawn(move || {
                        let mut bytes = Vec::new();
                        for &i in part {
                            let key = &keys[usize::try_from(i % 8).unwrap_or(0) % keys.len()];
                            let content = format!("{:h<content_len$}", format!("history {i} "));
                            let e = signed(key, at(i), Kind(1), Vec::new(), content);
                            let on: Vec<String> = draw(i).iter().map(u16::to_string).collect();
                            bytes.extend_from_slice(on.join(",").as_bytes());
                            bytes.push(b'\t');
                            bytes.extend_from_slice(&e.to_json());
                            bytes.push(b'\n');
                        }
                        bytes
                    })
                })
                .collect();
            handles
                .into_iter()
                .map(|h| h.join().unwrap_or_default())
                .collect()
        });
        for l in lines {
            out.write_all(&l)?;
        }
        hi = lo;
    }
    out.into_inner()
        .map_err(io::IntoInnerError::into_error)?
        .sync_all()?;
    Ok((path, total))
}

/// `setup.history` of the report: the store of the row.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Held {
    pub events: u64,
    pub pairs: u64,
    pub least_bytes: u64,
}

/// What row 3 gave on its stack.
pub struct Ran {
    /// The seven measures, or the reason the row did not run.
    pub measures: Result<Vec<(&'static str, f64)>, String>,
    /// Row 0 `during` 3.
    pub completeness: Completeness,
    /// The part of its `missing` that the served log gave; the rest are pairs of `ok` sessions (`row0::held`).
    pub served_missing: u64,
    pub held: Held,
    /// The capacity of the layout, bytes a second.
    pub capacity: f64,
    pub corpus_line: String,
    pub skipped: Vec<(&'static str, u64)>,
    /// The collect of its stack after `up`, and its idle reading.
    pub start: idle::Reading,
    pub idle: idle::Idle,
    /// The OOM kills of collect and ClickHouse on its stack.
    pub oom: (u64, u64),
    /// Its samples, for `metrics.parquet`.
    pub(super) samples: Vec<sample::Sample>,
}

/// Row 3 on a stack of its own in `work/row3`, beside the stopped `hostiles` (`dormant`), with the stack `shape` of
/// the run. The store and the stack are removed at the end.
pub async fn run(
    args: &Args,
    started_ms: u64,
    work: &Path,
    compose: &Path,
    shape: &Shape,
    hostiles: &row5::Hostiles,
    machine: Option<&(Machine, String)>,
) -> io::Result<Ran> {
    let dir = work.join("row3");
    std::fs::create_dir_all(&dir)?;
    let result = run_in(args, started_ms, &dir, compose, shape, hostiles, machine).await;
    let removed = std::fs::remove_dir_all(&dir);
    let ran = result?;
    removed?;
    Ok(ran)
}

async fn run_in(
    args: &Args,
    started_ms: u64,
    dir: &Path,
    compose: &Path,
    shape: &Shape,
    hostiles: &row5::Hostiles,
    machine: Option<&(Machine, String)>,
) -> io::Result<Ran> {
    let row_s = if args.quick { QUICK_ROW_S } else { ROW_S };
    let target = least_bytes_target(row_s, BANDWIDTH_BYTES_S);
    // The live feed starts with the row, at its first history request.
    let live = whole(float(row_s) * LIVE_EVENTS_PER_S * 1.05);
    let max_event_size = usize::try_from(shape.max_event_size).unwrap_or(usize::MAX);
    let now_s = started_ms / 1000;
    let (history, mut source, corpus_line) = match &args.corpus {
        Some(corpus) if !args.quick => {
            // The build skips a line whose signature fails, which DuckDB cannot check: 0.1 % more covers them.
            let goal = target + target / 1000;
            let files = files_for(live, goal);
            let e = export(
                corpus,
                dir,
                live,
                goal,
                NORMAL,
                max_event_size,
                files,
                HISTORY_PART_BYTES,
            )?;
            let source = feed::Source::file(&e.live, NORMAL, max_event_size, 6)?;
            (e.history, source, e.line)
        }
        _ => {
            let (file, bytes) = generate(dir, now_s, NORMAL, target)?;
            let n = usize::try_from(live).unwrap_or(usize::MAX);
            let line = format!(
                "synthetic ({} live events; history of {} least bytes over the 90 days before them)",
                thousands(live),
                thousands(bytes)
            );
            (vec![file], feed::Source::synthetic(n, now_s, NORMAL), line)
        }
    };
    let workers = std::thread::available_parallelism()
        .map_or(1, usize::from)
        .min(8);
    let (store, built) = Store::build(
        &history,
        &dir.join("store"),
        NORMAL,
        max_event_size,
        workers,
        &paged,
    )?;
    history.iter().try_for_each(std::fs::remove_file)?;
    let held = Held {
        events: built.events,
        pairs: built.pairs,
        least_bytes: built.least_bytes,
    };
    if held.least_bytes < target {
        return Err(io::Error::other(format!(
            "row 3: the store holds {} B of least bytes, the row needs {target} B",
            held.least_bytes
        )));
    }
    let nip77_pairs: u64 = (0..NORMAL)
        .filter(|r| !paged(*r))
        .map(|r| store.pairs_of(r))
        .sum();
    let mean_json = float(store.json_bytes()) / float(store.events().max(1));
    let measured_s = row_s - settle_ms(row_s) / 1000;
    let capacity = capacity(
        NORMAL,
        NORMAL.div_ceil(RELAYS_PER_ADDRESS),
        mean_json,
        nip77_pairs * store::ID_BYTES,
        measured_s,
    );
    check_capacity(capacity, BANDWIDTH_BYTES_S)?;
    let store = Arc::new(store);

    let net = Relays::spawn_history(
        NORMAL,
        &dir.join("served.log"),
        Arc::clone(&store),
        LIVE_BUDGET,
    )
    .await?;
    let mut urls: Vec<String> = (0..NORMAL).map(|i| net.registry_url(i)).collect();
    let mut ips: Vec<_> = (0..NORMAL).map(|i| net.ip(i)).collect();
    for j in 0..row5::HOSTILE {
        urls.push(super::hostile_registry_url(hostiles, j));
        ips.push(hostiles.handle.addr(j).ip());
    }
    let share = CORPUS_R / float(u64::try_from(RELAYS).unwrap_or(1));
    let mut stack = Stack::prepare(compose, dir, &urls, &ips, args.memory(), share)?;
    if let Some((m, containers)) = machine {
        stack = super::machine::apply(stack, compose, *m, containers)?.0;
    }
    if let Err(e) = stack.up(shape) {
        let _ = stack.down();
        return Err(e);
    }
    let (start, watches) = match idle::reading(&stack, "collect")
        .and_then(|start| Ok((start, watch(&stack, now_ms())?)))
    {
        Ok(v) => v,
        Err(e) => {
            let _ = stack.down();
            return Err(e);
        }
    };
    let result = measure(&stack, &net, hostiles, &store, &mut source, row_s).await;
    let ended_ms = now_ms();
    let [collect, clickhouse] = watches;
    let oom = collect
        .end(ended_ms, &[])
        .and_then(|c| Ok((c, clickhouse.end(ended_ms, &[])?)));
    let down = stack.down();
    let (measures, (completeness, served_missing), idle, samples) = result?;
    let oom = oom?;
    down?;
    Ok(Ran {
        measures,
        completeness,
        served_missing,
        held,
        capacity,
        corpus_line,
        skipped: source.skipped.counts(),
        start,
        idle,
        oom,
        samples,
    })
}

type Measured = (
    Result<Vec<(&'static str, f64)>, String>,
    (Completeness, u64),
    idle::Idle,
    Vec<sample::Sample>,
);

/// The row on the running stack: the clock at the first history request, the feed at 1 × live for `row_s`, the
/// measures, row 0, then the idle reading once no relay can send.
async fn measure(
    stack: &Stack,
    net: &Relays,
    hostiles: &row5::Hostiles,
    store: &Store,
    source: &mut feed::Source,
    row_s: u64,
) -> io::Result<Measured> {
    let mut run = Run::start(stack, net, Some(hostiles))?;
    let up_ms = now_ms();
    let deadline = tokio::time::Instant::now() + CLOCK_LIMIT;
    let clock = loop {
        if let Some(at) = net.history_started() {
            break Some(
                now_ms().saturating_sub(u64::try_from(at.elapsed().as_millis()).unwrap_or(0)),
            );
        }
        if tokio::time::Instant::now() >= deadline {
            break None;
        }
        tokio::time::sleep(Duration::from_secs(1)).await;
    };
    let measures = match clock {
        None => Err(format!(
            "no fed relay got a history request within {} s of up",
            CLOCK_LIMIT.as_secs()
        )),
        Some(start_ms) => {
            let inserts_before = inserts(&run.ch)?;
            let left = (start_ms + row_s * 1000).saturating_sub(now_ms());
            feed::feed(net, source, LIVE_EVENTS_PER_S, Duration::from_millis(left)).await;
            let end_ms = start_ms + row_s * 1000;
            let inserts_after = inserts(&run.ch)?;
            let facts = Facts {
                start_ms,
                end_ms,
                settle_ms: settle_ms(row_s),
                credit: run.sampler.series(sample::METRICS[1], start_ms, end_ms),
                history_bytes: run
                    .sampler
                    .series(sample::HISTORY_BYTES, start_ms, end_ms + 1000),
                collect_memory: run.sampler.series("collect_memory", start_ms, end_ms),
                live_p95_s: super::live_lag(&run.ch, 0.95, start_ms, end_ms, "1")?,
                parts_max: run.peak("parts_max", start_ms, end_ms),
                inserts_before,
                inserts_after,
            };
            Ok(measures(&facts))
        }
    };
    // Row 0 during 3: the copies of the served log as in the steps, and every `ok` history session against the
    // store. An id that a NIP-77 session announced is no copy: a session that did not end `ok` leaves its window and
    // its `wanted` ids to a later one (docs/spec/collect.md#nip77); nor is the `probe` copy, a measurement. History never runs dry, so the relays first refuse
    // each new history request: the sessions in flight end, and the served log stops growing.
    net.close_history();
    let (served, _, _) = run.settle(DURING + 3, up_ms, row0::COPIES).await?;
    let ranks = ranks(&run.ch, net)?;
    let bound = row0::server_bound(&run.ch)?;
    let sessions = row0::held(&run.ch, RECORD, HARNESS, store, &ranks, bound)?;
    let completeness = Completeness {
        missing: served.missing + sessions.missing,
        extra: served.extra + sessions.extra,
        unserved: served.unserved + sessions.unserved,
    };
    net.stop().await;
    let idle = idle::read(stack).await?;
    let samples = run.sampler.finish();
    Ok((measures, (completeness, served.missing), idle, samples))
}

/// `DelayedInserts` and `RejectedInserts` of ClickHouse `system.events` now (0 before the first).
fn inserts(ch: &super::ch::Ch) -> io::Result<[f64; 2]> {
    let mut out = [0.0; 2];
    for (i, event) in ["DelayedInserts", "RejectedInserts"].iter().enumerate() {
        out[i] = ch.number(&format!(
            "SELECT sum(value) FROM system.events WHERE event = '{event}'"
        ))?;
    }
    Ok(out)
}

/// The registry id of each fed relay with its rank in the store, from the harness table `relay_map`.
fn ranks(ch: &super::ch::Ch, net: &Relays) -> io::Result<Vec<(u32, usize)>> {
    let text = ch.query(&format!(
        "SELECT url, relay FROM {HARNESS}.relay_map FORMAT TSV"
    ))?;
    let rank: std::collections::HashMap<String, usize> =
        (0..net.len()).map(|i| (net.served_url(i), i)).collect();
    let mut out = Vec::new();
    for line in text.lines() {
        let Some((url, relay)) = line.split_once('\t') else {
            continue;
        };
        if let (Some(r), Ok(id)) = (rank.get(url), relay.parse::<u32>()) {
            out.push((id, *r));
        }
    }
    if out.len() != net.len() {
        return Err(io::Error::other(format!(
            "row 3: the registry maps {} of {} fed relays",
            out.len(),
            net.len()
        )));
    }
    Ok(out)
}

/// The measures of row 3 for the report, with row 0 `during` 3 and the row `idle` of its stack.
pub fn report_measures(ran: &Ran) -> Vec<Measure> {
    let mut out = Vec::new();
    for (name, v) in [
        ("missing", ran.completeness.missing),
        ("extra", ran.completeness.extra),
    ] {
        out.push(Measure::new(0, None, name, json!(v)).during(3));
    }
    if let Ok(m) = &ran.measures {
        for (name, v) in m {
            out.push(Measure::new(3, None, name, json!(super::round(*v, 3))));
        }
    }
    out.extend(super::idle_measures(&ran.start, &ran.idle, Some(3)));
    out
}

/// The line of row 3 in `report.md` beside its verdict: its setup.
pub fn report_line(ran: &Ran) -> String {
    let mut s = String::new();
    let _ = write!(
        s,
        "history store {} events · {} pairs · {} least bytes · layout {:.1} MB/s",
        thousands(ran.held.events),
        thousands(ran.held.pairs),
        thousands(ran.held.least_bytes),
        ran.capacity / 1e6
    );
    if ran.completeness.missing > 0 {
        let _ = write!(
            s,
            " · row 0 missing {} in the served log, {} in ok sessions",
            ran.served_missing,
            ran.completeness.missing.saturating_sub(ran.served_missing)
        );
    }
    s
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

    use super::*;

    // Property: a fed relay of an even rank is NIP-77 and of an odd rank `paged`, and the settle time of the hour is
    // the 300 s of docs/spec/flow.md#credit-settles. Source of truth: docs/spec/code.md#load-row3.
    #[test]
    fn classes_by_rank_parity_and_settle() {
        assert!(!paged(0) && paged(1) && !paged(1982) && paged(1983));
        assert_eq!(settle_ms(ROW_S), 300_000);
        assert_eq!(least_bytes_target(ROW_S, 20_000_000), 144_000_000_000);
    }
}
