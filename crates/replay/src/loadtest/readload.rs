//! The read load (docs/spec/code.md#load-test, row "Read load"; docs/EXIT.md#load-test, row `read`): three phases on one stack
//! at 20,000 events/s with 15 copies each (300,000 sightings/s): the writer alone, the writer with 128 clients of the
//! lookup views, the writer with those and 32 clients of heavy scans. The writer is collect of the test-dial build,
//! fed by the replay relays: the `replay` crate depends on `core` only (docs/spec/code.md#dependency-rules), so the
//! harness cannot drive `store::Writer` itself.
//!
//! Every client is a closed loop as `reader`, the user of every read surface (docs/spec/flow.md#reader-limits).
//! Latency is what the client sees, queue time included: a query that `reader` refuses because 16 of its queries
//! run (`TOO_MANY_SIMULTANEOUS_QUERIES`) is asked again after `RETRY`, and its time runs from the first ask. A read
//! that fails counts at the time limit of `reader`, `FAILED_MS`, never as a fast read.

use std::io;
use std::path::Path;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

use bigbrotr_core::doc::thousands;
use serde_json::json;

use super::ch::Ch;
use super::report::Measure;
use super::{
    Args, CORPUS_R, HARNESS, LIVE_BUDGET, PG_FROM_CH, RELAYS, Relays, Run, Source, Stack, Step,
    export, feed_step, float, judge_step, now_ms, on_stack, pass, report_doc, round, row0, setup,
    write_report,
};
use crate::fixtures::splitmix64;

/// The clients of each kind (docs/spec/code.md#load-test).
pub const POINT_CLIENTS: usize = 128;
pub const SCAN_CLIENTS: usize = 32;
/// The feed: events a second, and the relays that serve each one.
pub const FED_EVENTS_PER_S: f64 = 20_000.0;
pub const COPIES: usize = 15;
/// `--quick`: phases of 5 minutes on generated events.
const QUICK_MINUTES: u64 = 5;
/// The time limit of a `reader` query (`max_execution_time` of `bb_reader`): the time a failed read counts.
pub const FAILED_MS: f64 = 600_000.0;
/// The wait before a refused query is asked again.
const RETRY: Duration = Duration::from_millis(20);
/// The ClickHouse error of a query past `max_concurrent_queries_for_user`.
const REFUSED: &str = "Code: 202.";
/// The ids and relays the lookup clients draw from.
const IDS: u64 = 100_000;

/// One read of a client: a lookup view or a heavy scan.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub enum Read {
    EventById,
    SightingsOf,
    PresenceOf,
    Relay,
    LatestOfKind,
    KindCounts,
    MonthAuthors,
}

impl Read {
    pub const POINTS: [Read; 4] = [
        Read::EventById,
        Read::SightingsOf,
        Read::PresenceOf,
        Read::Relay,
    ];
    pub const SCANS: [Read; 3] = [Read::LatestOfKind, Read::KindCounts, Read::MonthAuthors];

    pub fn name(self) -> &'static str {
        match self {
            Read::EventById => "event_by_id",
            Read::SightingsOf => "sightings_of",
            Read::PresenceOf => "presence_of",
            Read::Relay => "relay",
            Read::LatestOfKind => "latest_of_kind",
            Read::KindCounts => "kind_counts",
            Read::MonthAuthors => "month_authors",
        }
    }

    /// The SQL of this read on the id `id` (lower-case hex) and the registry id `relay`, at `now_ms`. The lookups
    /// are the reads of `event` and `relay show`; the scans are the measured heavy forms on `bb.event`
    /// (docs/spec/flow.md#reader-limits): latest 100 of a kind without `by_time`, the count per kind, and the
    /// distinct authors of the last 30 days.
    pub fn sql(self, id: &str, relay: u32, now_ms: u64) -> String {
        let now_s = now_ms / 1000;
        match self {
            Read::EventById => format!("SELECT * FROM bb.event_by_id(id = '{id}')"),
            Read::SightingsOf => format!("SELECT * FROM bb.sightings_of(id = '{id}')"),
            Read::PresenceOf => format!(
                "SELECT * FROM bb.presence_of(id = '{id}', at = '{}')",
                datetime_ms(now_ms)
            ),
            Read::Relay => format!("SELECT * FROM bb.relay WHERE relay_id = {relay}"),
            Read::LatestOfKind => {
                "SELECT id, created_at FROM bb.event WHERE kind = 1 ORDER BY created_at DESC LIMIT 100".to_owned()
            }
            Read::KindCounts => "SELECT kind, count() FROM bb.event GROUP BY kind".to_owned(),
            Read::MonthAuthors => format!(
                "SELECT uniqExact(pubkey) FROM bb.event WHERE created_at >= {} AND created_at < {now_s}",
                now_s.saturating_sub(30 * 86_400)
            ),
        }
    }
}

/// `YYYY-MM-DD hh:mm:ss.mmm` in UTC, a `DateTime64(3)` literal.
fn datetime_ms(ms: u64) -> String {
    let (date, s) = super::civil(ms);
    format!(
        "{date} {:02}:{:02}:{:02}.{:03}",
        s / 3600,
        s % 3600 / 60,
        s % 60,
        ms % 1000
    )
}

/// One answered or failed read.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Sample {
    /// When the client asked first, Unix ms.
    pub at_ms: u64,
    pub read: Read,
    /// From the first ask to the answer; `FAILED_MS` for a read that failed.
    pub ms: f64,
    /// The asks that `reader` refused before this one ran.
    pub refused: u32,
    pub failed: bool,
}

/// The clients of a phase, each on a thread of its own.
pub struct Clients {
    stop: Arc<AtomicBool>,
    threads: Vec<JoinHandle<Vec<Sample>>>,
}

impl Clients {
    /// `points` lookup clients and `scans` scan clients on `reader`. A lookup client takes each read of
    /// `Read::POINTS` in turn on an id of `ids` and a relay of `relays`, each drawn at random; a scan client each of
    /// `Read::SCANS` in turn.
    pub fn start(
        reader: &Ch,
        points: usize,
        scans: usize,
        ids: Arc<Vec<String>>,
        relays: Arc<Vec<u32>>,
    ) -> Clients {
        let stop = Arc::new(AtomicBool::new(false));
        let mut threads = Vec::new();
        for c in 0..points + scans {
            let reads: &'static [Read] = if c < points {
                &Read::POINTS
            } else {
                &Read::SCANS
            };
            let (ch, stop, ids, relays) = (
                reader.clone(),
                Arc::clone(&stop),
                Arc::clone(&ids),
                Arc::clone(&relays),
            );
            threads.push(std::thread::spawn(move || {
                let mut seed = 0x5ead_u64 ^ u64::try_from(c).unwrap_or(0);
                let mut out = Vec::new();
                let mut turn = c;
                while !stop.load(Ordering::Relaxed) {
                    let read = reads[turn % reads.len()];
                    turn += 1;
                    let pick = |seed: &mut u64, n: usize| {
                        usize::try_from(splitmix64(seed) % u64::try_from(n.max(1)).unwrap_or(1))
                            .unwrap_or(0)
                    };
                    let id = ids
                        .get(pick(&mut seed, ids.len()))
                        .map_or("", String::as_str);
                    let relay = relays
                        .get(pick(&mut seed, relays.len()))
                        .copied()
                        .unwrap_or(0);
                    out.push(ask(&ch, read, id, relay));
                }
                out
            }));
        }
        Clients { stop, threads }
    }

    /// Stops every client after its read in flight and returns the samples of all of them. A read that `reader`
    /// refuses is in flight until it runs: its wait is in its latency, and the longest waits are the ones still
    /// refused at the stop.
    pub fn stop(self) -> Vec<Sample> {
        self.stop.store(true, Ordering::Relaxed);
        self.threads
            .into_iter()
            .flat_map(|t| t.join().unwrap_or_default())
            .collect()
    }
}

/// Asks each lookup once, on `relay` and an id that no relay serves. A lookup that cannot run ends the load run here,
/// with its error: in a phase it is only one more failed read.
pub fn each_lookup_answers(reader: &Ch, relay: u32) -> io::Result<()> {
    for read in Read::POINTS {
        reader
            .query(&read.sql(&"0".repeat(64), relay, now_ms()))
            .map_err(|e| io::Error::other(format!("{} does not answer: {e}", read.name())))?;
    }
    Ok(())
}

/// One read, asked again while `reader` refuses it, until it runs.
fn ask(ch: &Ch, read: Read, id: &str, relay: u32) -> Sample {
    let at_ms = now_ms();
    let started = Instant::now();
    let mut refused = 0;
    loop {
        match ch.query(&read.sql(id, relay, now_ms())) {
            Err(e) if e.to_string().contains(REFUSED) => {
                refused += 1;
                std::thread::sleep(RETRY);
            }
            answer => {
                let failed = answer.is_err();
                return Sample {
                    at_ms,
                    read,
                    ms: if failed {
                        FAILED_MS
                    } else {
                        started.elapsed().as_secs_f64() * 1000.0
                    },
                    refused,
                    failed,
                };
            }
        }
    }
}

/// The `q` quantile of the times of `samples` of the reads `reads` asked in `[from, to)`; `None` with none.
pub fn quantile_ms(samples: &[Sample], reads: &[Read], from: u64, to: u64, q: f64) -> Option<f64> {
    let mut ms: Vec<f64> = samples
        .iter()
        .filter(|s| reads.contains(&s.read) && s.at_ms >= from && s.at_ms < to)
        .map(|s| s.ms)
        .collect();
    if ms.is_empty() {
        return None;
    }
    ms.sort_by(f64::total_cmp);
    let at = (float(u64::try_from(ms.len()).unwrap_or(0)) * q).ceil();
    let at = usize::try_from(super::whole(at))
        .unwrap_or(0)
        .saturating_sub(1);
    ms.get(at).copied()
}

/// One phase: its step (writer rate and row 0), its window, its chain p50 and the samples of its clients.
struct Phase {
    step: Step,
    from: u64,
    to: u64,
    /// The epochs of collect sealed in `[from, to)`, and their chain p50 in seconds; `None` with no epoch.
    epochs: u64,
    chain_p50_s: Option<f64>,
    samples: Vec<Sample>,
}

pub(super) async fn run_in(
    args: &Args,
    started_ms: u64,
    folder: &Path,
    work: &Path,
) -> io::Result<u32> {
    let minutes = if args.quick {
        QUICK_MINUTES
    } else {
        args.minutes
    };
    let phase_s = minutes * 60;
    let compose = std::fs::canonicalize(&args.compose)?;
    let net = Relays::spawn(RELAYS, &work.join("served.log"), None, LIVE_BUDGET).await?;
    let urls: Vec<String> = (0..RELAYS).map(|i| net.registry_url(i)).collect();
    let ips: Vec<_> = (0..RELAYS).map(|i| net.ip(i)).collect();
    let share = CORPUS_R / float(u64::try_from(RELAYS).unwrap_or(1));
    let mut stack = Stack::prepare(&compose, work, &urls, &ips, &args.memory, share)?;
    let shape = stack.shape()?;
    let needed = format!("{:.0}", 3.0 * float(phase_s) * FED_EVENTS_PER_S * 1.05)
        .parse::<u64>()
        .unwrap_or(0);
    let (source, corpus_line) = match &args.corpus {
        Some(dir) if !args.quick => {
            let (file, line) = export(dir, work, needed, RELAYS)?;
            let max = usize::try_from(shape.max_event_size).unwrap_or(usize::MAX);
            (Source::file(&file, RELAYS, max, 6)?, line)
        }
        _ => (
            Source::synthetic(
                usize::try_from(needed).unwrap_or(usize::MAX),
                started_ms / 1000,
                RELAYS,
            ),
            format!("synthetic ({} generated events)", thousands(needed)),
        ),
    };
    let mut source = source.with_copies(COPIES, RELAYS);
    let ran = on_stack(&mut stack, &shape, started_ms, async |stack: &Stack| {
        measure(stack, &net, &mut source, phase_s).await
    })
    .await?;
    let (phases, samples_parquet) = &ran.value;
    std::fs::write(folder.join("metrics.parquet"), samples_parquet)?;
    let measures = measures(phases);
    let verdict = pass::judge_as("read", &pass::READ, &measures, None);
    let passed = u32::from(verdict == pass::Verdict::Pass);

    let mut md = format!(
        "read load · replay {} · corpus {corpus_line}\n\
         stack  {} relays · memory = \"{}\" · fed {} events/s x {COPIES} copies · {minutes} min per phase\n\
         phase  clients        events/s  sightings/s  chain p50  refused  failed  p99 ms by read\n",
        env!("CARGO_PKG_VERSION"),
        thousands(u64::try_from(RELAYS).unwrap_or(0)),
        args.memory,
        thousands(super::whole(FED_EVENTS_PER_S)),
    );
    for (n, p) in phases.iter().enumerate() {
        let clients = match n {
            0 => "writer alone".to_owned(),
            1 => format!("{POINT_CLIENTS} lookups"),
            _ => format!("+ {SCAN_CLIENTS} scans"),
        };
        let mut reads = String::new();
        for read in Read::POINTS.iter().chain(&Read::SCANS) {
            if let Some(v) = quantile_ms(&p.samples, &[*read], p.from, p.to, 0.99) {
                reads.push_str(&format!("{} {v:.0} · ", read.name()));
            }
        }
        md.push_str(&format!(
            "{:<6} {clients:<14} {:>8}  {:>11}  {:>9}  {:>7}  {:>6}  {}\n",
            n + 1,
            thousands(super::whole(p.step.events_per_s)),
            thousands(super::whole(p.step.sightings_per_s)),
            p.chain_p50_s
                .map_or("no epoch".to_owned(), |v| format!("{v:.2} s")),
            p.samples.iter().map(|s| u64::from(s.refused)).sum::<u64>(),
            p.samples.iter().filter(|s| s.failed).count(),
            reads.trim_end_matches(" · "),
        ));
        md.push_str(&format!(
            "       row 0 {}\n",
            row0::summary(&[p.step.completeness])
        ));
    }
    let text = match &verdict {
        pass::Verdict::Pass => "PASS".to_owned(),
        pass::Verdict::Fail(why) => format!("FAIL   {}", why.join(" · ")),
        pass::Verdict::NotRun(why) => format!("not run: {why}"),
    };
    md.push_str(&format!(
        "row 17 read load: {text}\noom_kill collect {} · clickhouse {}\nreport {} · metrics.parquet\n",
        ran.oom.0,
        ran.oom.1,
        folder.join("report.md").display()
    ));
    let setup = setup(&args.memory, RELAYS, &shape);
    write_report(
        folder,
        &report_doc(started_ms, &ran, setup, &measures),
        &md,
        passed,
    )
}

/// The `read` measures of the three phases (docs/spec/code.md#load-report). The names that row 17 judges have no
/// key: `point_p99_ms` and `relays_of_event_p99_ms` over the reads of phases 2 and 3, `chain_p50_s` the largest of
/// the three phases, `writer_*_per_s` of phase 3, while the scans run. Each phase has its own with the key `phase`.
/// A phase in which collect sealed no epoch has no chain p50: then `chain_p50_s` is not written, so row 17 is not
/// run, never passed. A writer that stalls is no chain of 0 s.
pub fn measures_of(phases: &[PhaseMeasures]) -> Vec<Measure> {
    let read = |name: &str, v: serde_json::Value| Measure::of("read", name, v);
    let mut out = vec![
        read("point_clients", json!(POINT_CLIENTS)),
        read("scan_clients", json!(SCAN_CLIENTS)),
    ];
    for (n, p) in phases.iter().enumerate() {
        let phase = (n + 1).to_string();
        for (name, v) in [
            ("phase_sightings_per_s", Some(p.sightings_per_s)),
            ("phase_events_per_s", Some(p.events_per_s)),
            ("phase_epochs", Some(float(p.epochs))),
            ("phase_chain_p50_s", p.chain_p50_s),
            ("phase_point_p99_ms", p.point_p99_ms),
            ("phase_relays_of_event_p99_ms", p.relays_of_event_p99_ms),
            ("phase_scan_p99_ms", p.scan_p99_ms),
            ("phase_reads", Some(float(p.reads))),
            ("phase_refused", Some(float(p.refused))),
            ("phase_failed", Some(float(p.failed))),
        ] {
            if let Some(v) = v {
                out.push(read(name, json!(round(v, 3))).with("phase", &phase));
            }
        }
    }
    if let Some(first) = phases.first() {
        out.push(read(
            "fed_sightings_per_s",
            json!(round(first.fed_sightings_per_s, 1)),
        ));
        out.push(read(
            "fed_events_per_s",
            json!(round(first.fed_events_per_s, 1)),
        ));
    }
    let chain: Option<Vec<f64>> = phases.iter().map(|p| p.chain_p50_s).collect();
    if let Some(v) = chain.and_then(|c| c.into_iter().reduce(f64::max)) {
        out.push(read("chain_p50_s", json!(round(v, 3))));
    }
    let with_reads = phases.get(1..).unwrap_or_default();
    let points = with_reads.iter().filter_map(|p| p.point_p99_ms);
    let relays = with_reads.iter().filter_map(|p| p.relays_of_event_p99_ms);
    for (name, v) in [
        ("point_p99_ms", points.reduce(f64::max)),
        ("relays_of_event_p99_ms", relays.reduce(f64::max)),
    ] {
        if let Some(v) = v {
            out.push(read(name, json!(round(v, 1))));
        }
    }
    if let Some(p) = phases.get(2) {
        out.push(read(
            "writer_sightings_per_s",
            json!(round(p.sightings_per_s, 1)),
        ));
        out.push(read("writer_events_per_s", json!(round(p.events_per_s, 1))));
    }
    out
}

/// The numbers of one phase that its measures take.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct PhaseMeasures {
    pub fed_events_per_s: f64,
    pub fed_sightings_per_s: f64,
    pub events_per_s: f64,
    pub sightings_per_s: f64,
    pub epochs: u64,
    pub chain_p50_s: Option<f64>,
    pub point_p99_ms: Option<f64>,
    pub relays_of_event_p99_ms: Option<f64>,
    pub scan_p99_ms: Option<f64>,
    pub reads: u64,
    pub refused: u64,
    pub failed: u64,
}

fn measures(phases: &[Phase]) -> Vec<Measure> {
    let numbers: Vec<PhaseMeasures> = phases
        .iter()
        .map(|p| {
            let q = |reads: &[Read]| quantile_ms(&p.samples, reads, p.from, p.to, 0.99);
            let inside: Vec<&Sample> = p
                .samples
                .iter()
                .filter(|s| s.at_ms >= p.from && s.at_ms < p.to)
                .collect();
            PhaseMeasures {
                fed_events_per_s: float(p.step.fed.events) / p.step.seconds,
                fed_sightings_per_s: float(p.step.fed.copies) / p.step.seconds,
                events_per_s: p.step.events_per_s,
                sightings_per_s: p.step.sightings_per_s,
                epochs: p.epochs,
                chain_p50_s: p.chain_p50_s,
                // bb.sightings_of answers "relays of an event"; the other lookups are point reads.
                point_p99_ms: q(&[Read::EventById, Read::PresenceOf, Read::Relay]),
                relays_of_event_p99_ms: q(&[Read::SightingsOf]),
                scan_p99_ms: q(&Read::SCANS),
                reads: u64::try_from(inside.len()).unwrap_or(0),
                refused: inside.iter().map(|s| u64::from(s.refused)).sum(),
                failed: u64::try_from(inside.iter().filter(|s| s.failed).count()).unwrap_or(0),
            }
        })
        .collect();
    measures_of(&numbers)
}

/// The count and the chain p50 of a phase from `count TAB p50` (TSV): no p50 when the count is 0 or the p50 is
/// `\N`; anything else is a harness error, never a 0.
pub fn chain_of(tsv: &str) -> io::Result<(u64, Option<f64>)> {
    let bad = || io::Error::other(format!("the epochs of a phase: {tsv:?}"));
    let (count, p50) = tsv.trim().split_once('\t').ok_or_else(bad)?;
    let count: u64 = count.parse().map_err(|_| bad())?;
    if count == 0 || p50 == "\\N" {
        return Ok((count, None));
    }
    let p50: f64 = p50.parse().map_err(|_| bad())?;
    if !p50.is_finite() {
        return Err(bad());
    }
    Ok((count, Some(p50)))
}

/// The `n` ids of the served log in `harness` with the least `cityHash64`, as lower-case hex. A GROUP BY of the whole
/// log holds each of its ids in memory, 5.71 GiB at the 360 M lines of one phase (#2023), and the log grows by a
/// phase each phase. So it groups only the lines whose hash is in the least part of the range that holds about
/// 4 × `n` × `COPIES` lines: an id has at most `COPIES` lines in the read load, so that part holds at least about
/// 4 × `n` ids, the `n` least among them. At 360 M lines it gave the same 100,000 ids in 0.56 GiB.
pub fn lookup_ids(ch: &Ch, harness: &str, n: u64) -> io::Result<Vec<String>> {
    let lines = n
        .saturating_mul(4)
        .saturating_mul(u64::try_from(COPIES).unwrap_or(u64::MAX));
    let ids = ch.query(&format!(
        "SELECT lower(hex(id)) FROM {harness}.served \
         WHERE cityHash64(id) / pow(2, 64) <= {lines} / (SELECT greatest(count(), 1) FROM {harness}.served) \
         GROUP BY id ORDER BY cityHash64(id) LIMIT {n}"
    ))?;
    Ok(ids.lines().map(str::to_owned).collect())
}

/// The three phases on the running stack; then the samples of the run as `metrics.parquet`.
async fn measure(
    stack: &Stack,
    net: &Relays,
    source: &mut Source,
    phase_s: u64,
) -> io::Result<(Vec<Phase>, Vec<u8>)> {
    let mut run = Run::start(stack, net, None)?;
    let reader = Ch::parse(&stack.reader_url())?;
    let relays = run
        .ch
        .query(&format!("SELECT relay FROM {HARNESS}.relay_map"))?;
    let relays: Arc<Vec<u32>> = Arc::new(relays.lines().filter_map(|l| l.parse().ok()).collect());
    each_lookup_answers(&reader, relays.first().copied().unwrap_or(0))?;
    let mut phases = Vec::new();
    for (n, (points, scans)) in [(0, 0), (POINT_CLIENTS, 0), (POINT_CLIENTS, SCAN_CLIENTS)]
        .into_iter()
        .enumerate()
    {
        // The ids that the phases before served; the first phase has no reads.
        let ids = lookup_ids(&run.ch, HARNESS, IDS)?;
        if points > 0 && ids.is_empty() {
            return Err(io::Error::other(format!(
                "phase {}: no id served before it to read",
                n + 1
            )));
        }
        let clients = Clients::start(&reader, points, scans, Arc::new(ids), Arc::clone(&relays));
        let from = now_ms();
        let key = 2_000_000 + u32::try_from(n).unwrap_or(0);
        let fed = feed_step(&run, source, FED_EVENTS_PER_S, phase_s).await;
        // The phase is its feed: its measures read the samples asked in it, each with its wait (`Clients::stop`).
        // The clients stop before row 0, which reads every pair of the run and must not share the memory of
        // ClickHouse with 16 reads of up to 4 GB each (#2023).
        let samples = clients.stop();
        let step = judge_step(&mut run, key, fed).await?;
        let to = from + super::whole(step.seconds * 1000.0);
        // The epochs of the phase by their seal (commit less chain time), so an epoch sealed in the phase and
        // acknowledged after it counts for it: `judge_step` waited for an epoch past its last copy.
        let epochs = run.ch.query(&format!(
            "SELECT count(), quantileOrNull(0.5)(chain_ms) / 1000 FROM (SELECT chain_ms, \
             toUnixTimestamp64Milli(toDateTime64(acked, 3)) - chain_ms AS seal FROM {PG_FROM_CH} \
             WHERE writer = 'live') WHERE seal >= {from} AND seal < {to}"
        ))?;
        let (epochs, chain_p50_s) = chain_of(&epochs)?;
        phases.push(Phase {
            step,
            from,
            to,
            epochs,
            chain_p50_s,
            samples,
        });
    }
    Ok((phases, run.finish(Vec::new())?))
}
