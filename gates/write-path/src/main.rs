//! The harness of the study "Write path at p95 1 s" (`ROADMAP.md#studies`, #526).
//!
//! It pushes synthetic epochs through the writer of the product (`store::Writer`) on a scratch database pair of the
//! test kit, as the ClickHouse user `wp_<database>` with the settings of one option file, and times the commit of
//! each epoch: the ClickHouse steps and the PostgreSQL transaction (`docs/spec/flow.md#epoch`). An option file
//! holds user settings of the writer and table settings of the scratch database (`ALTER TABLE ... MODIFY SETTING`):
//! the fsync settings and the part format are table settings, and the writer groups its INSERTs in code, so no user
//! setting changes the work of the chain.
//!
//! The load: every 100 ms, 2,000 new signed events (20,000/s) and 30,000 sightings (300,000/s). A new event has a
//! relay set of 9.69 relays on average (the test corpus after the alias merge, `docs/spec/data.md#engines`), in its
//! tick; 1 s later 5.31 more relays serve it on average, as copies of a known id with no body. So an event gets 15
//! sightings and the two rates hold. 70% of the events are of the current month and 10% of each of three more months
//! (the previous one and two history months): 4 hot months, one `events` INSERT each per epoch. The copies of
//! current and previous months are `live` on 1,800 relays; those of the history months are `req` on 64 relays, whose
//! history cursors move to the oldest `created_at` they served. Each relay has a live session; every second two of
//! them end (their final row) and open again. An event row is about 472 B (the test corpus): 145 B of fixed
//! columns, two tags of 65 B and a text of 97 to 297 B.
//!
//! The epoch follows `chain::run`: sealed every 2 s or at 1,000,000 sightings, one commit in flight, and while the
//! next epoch is due and the commit runs, no row is pushed; the pushes behind time then catch up. The commit time is
//! measured after a warm-up of 2 minutes. A commit that fails ends the run: the study needs no retry.
//!
//! A full gate pauses the engines of a `tools/longrun` job (`docker pause`). `--frozen FILE` names the
//! `cgroup.events` file of the ClickHouse container: a thread reads it every 50 ms. An epoch whose commit saw the
//! engine frozen is not measured, nor are the epochs of the 2 minutes after the freeze (a second warm-up); the time
//! of the freeze is dropped, never caught up; and only a commit that failed while the engine was frozen is sent
//! again. So a paused run measures fewer epochs, and no epoch that waited for a gate.

use std::collections::{HashMap, VecDeque};
use std::fs::File;
use std::io::Write as _;
use std::path::{Path, PathBuf};
use std::process::ExitCode;
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::mpsc as std_mpsc;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use bigbrotr_core::permit::{Pool, PoolKind};
use bigbrotr_core::session::Status;
use bigbrotr_core::url::canonical;
use bigbrotr_core::verify::{Admitted, admit};
use bigbrotr_core::{
    Access, Event, EventId, Kind, KindPolicy, Level, Method, PubKey, Received, RelayId, SessionId,
};
use bigbrotr_store::Store;
use bigbrotr_store::chain::EPOCH_MIN;
use bigbrotr_store::dedupe::Seen;
use bigbrotr_store::testkit::{self, TempDb};
use bigbrotr_store::writer::{Ack, CursorMove, SessionMethod, SessionRow, Stream, Writer};
use secp256k1::{Keypair, schnorr};
use tokio::sync::mpsc;
use tokio::task::JoinHandle;
use tokio::time::Instant;

// Why another allocator: Cargo.toml.
#[global_allocator]
static ALLOCATOR: mimalloc::MiMalloc = mimalloc::MiMalloc;

const TICK: Duration = Duration::from_millis(100);
const TICK_MS: i64 = 100;
const TICKS_PER_S: u64 = 10;
const WARMUP_S: u64 = 120;
/// How often the freeze of the engine is read. `tools/longrun` holds a pause for 5 s or more.
const FROZEN_POLL: Duration = Duration::from_millis(50);
const EVENTS_PER_TICK: u64 = 2_000;
/// Sightings per tick: 15 per event (9.69 at once, 5.31 one second later).
const SIGHTINGS_PER_TICK: u64 = 30_000;
const RELAYS: u64 = 1_800;
const HISTORY_RELAYS: u64 = 64;
const AUTHORS: u64 = 10_000;
/// The later copies of an event go out this many ticks after it: 1 s.
const LATER_TICKS: u64 = 10;
/// `chain::run` also seals an epoch at 1,000,000 rows in one buffer (`docs/spec/flow.md#epoch`); only a fill that
/// catches up reaches it. Checked between ticks, so an epoch can pass it by one tick.
const EPOCH_ROWS: u64 = 1_000_000;
const SESSIONS_ENDED_PER_S: u64 = 2;
const MAX_EVENT_SIZE: u32 = 1 << 20;
const SEED: u64 = 0x7772_6974_6570_6174;
/// The id parts of the invariants that match ids: 2.4 M ids of a 38.4 M id run in one query used 0.68 GiB
/// (measured on the development engine), so a run of 8 times as many events still fits the 7.45 GiB limit.
const ID_PARTS: u64 = 16;
/// The months of the events, as months before the current one, and the share of each in percent.
const MONTHS: [(u32, u64); 4] = [(0, 70), (1, 10), (3, 10), (12, 10)];
const WORDS: [&str; 24] = [
    "relay", "note", "the", "of", "and", "nostr", "event", "key", "a", "to", "is", "zap", "in",
    "for", "with", "client", "post", "on", "that", "it", "sats", "bitcoin", "gm", "this",
];
const CLICKHOUSE_URL: &str = "http://bigbrotr:bigbrotr@127.0.0.1:18123";
const POSTGRES_URL: &str = "postgres://bigbrotr:bigbrotr@127.0.0.1:15432/postgres";

fn main() -> ExitCode {
    let args = match Args::parse(std::env::args().skip(1)) {
        Ok(a) => a,
        Err(e) => {
            eprintln!("write-path: {e}\nusage: gates/write-path/run <option> [--minutes N]");
            return ExitCode::from(2);
        }
    };
    let rt = match tokio::runtime::Builder::new_multi_thread()
        .worker_threads(4)
        .enable_all()
        .build()
    {
        Ok(rt) => rt,
        Err(e) => {
            eprintln!("write-path: tokio: {e}");
            return ExitCode::FAILURE;
        }
    };
    match rt.block_on(run(args)) {
        Ok(true) => ExitCode::SUCCESS,
        Ok(false) => ExitCode::FAILURE,
        Err(e) => {
            eprintln!("write-path: {e}");
            ExitCode::FAILURE
        }
    }
}

#[derive(Debug)]
struct Args {
    option: String,
    minutes: u64,
    options: PathBuf,
    commit: String,
    frozen: Option<PathBuf>,
}

impl Args {
    fn parse(mut it: impl Iterator<Item = String>) -> Result<Args, String> {
        let (mut option, mut minutes, mut options, mut commit) = (None, 10, None, String::new());
        let mut frozen = None;
        while let Some(a) = it.next() {
            let mut value = || it.next().ok_or(format!("{a} takes a value"));
            match a.as_str() {
                "--minutes" => {
                    minutes = value()?
                        .parse()
                        .ok()
                        .filter(|m| *m > 0)
                        .ok_or("--minutes takes a whole number above 0")?
                }
                "--options" => options = Some(PathBuf::from(value()?)),
                "--commit" => commit = value()?,
                "--frozen" => frozen = Some(PathBuf::from(value()?)),
                _ if a.starts_with('-') || option.is_some() => {
                    return Err(format!("unknown argument {a}"));
                }
                _ => option = Some(a),
            }
        }
        let option = option.ok_or("no option: name a file of options/, without .sql")?;
        if option.is_empty()
            || !option
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || b == b'_' || b == b'-')
        {
            return Err(format!(
                "the option {option} is not a file name of letters, digits, _ and -"
            ));
        }
        let options = options.ok_or("--options DIR is set by gates/write-path/run")?;
        Ok(Args {
            option,
            minutes,
            options,
            commit,
            frozen,
        })
    }
}

/// One setting of an option file: a user setting of the writer, or a setting of one table of the scratch database.
#[derive(Debug, PartialEq)]
struct Setting {
    table: Option<String>,
    name: String,
    value: String,
}

/// The settings of an option file: one `name = value` (a user setting) or `table.name = value` (a table setting)
/// per line; `--` starts a comment.
fn read_option(path: &Path) -> Result<Vec<Setting>, String> {
    let text = std::fs::read_to_string(path).map_err(|e| format!("{}: {e}", path.display()))?;
    parse_option(&text).map_err(|e| format!("{}: {e}", path.display()))
}

fn parse_option(text: &str) -> Result<Vec<Setting>, String> {
    let mut out = Vec::new();
    for (n, line) in text.lines().enumerate() {
        let line = line.split("--").next().unwrap_or("").trim();
        if line.is_empty() {
            continue;
        }
        let bad = || format!("line {}: not \"name = value\"", n + 1);
        let (name, value) = line.split_once('=').ok_or_else(bad)?;
        let (name, value) = (name.trim(), value.trim());
        let (table, name) = match name.split_once('.') {
            Some((table, name)) => (Some(table), name),
            None => (None, name),
        };
        let word = |w: &str| {
            !w.is_empty()
                && w.bytes()
                    .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'_')
        };
        let value_ok = !value.is_empty()
            && value
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || b == b'_' || b == b'.');
        if !word(name) || !table.is_none_or(word) || !value_ok {
            return Err(bad());
        }
        out.push(Setting {
            table: table.map(str::to_owned),
            name: name.to_owned(),
            value: value.to_owned(),
        });
    }
    if out.is_empty() {
        return Err("no setting".to_owned());
    }
    Ok(out)
}

/// The printed lines, also written to DIR/summary.txt.
struct Report {
    file: File,
}

impl Report {
    fn line(&mut self, s: String) {
        println!("{s}");
        let _ = writeln!(self.file, "{s}");
    }
}

/// What one sealed epoch did.
struct EpochLine {
    number: u64,
    sealed_ms: u128,
    sightings: u64,
    events: u64,
    measured: bool,
    /// The frozen samples at the seal: more at the acknowledgement, and the commit saw the engine frozen.
    frozen: u64,
}

type Commit = JoinHandle<(Writer, Result<Ack, bigbrotr_store::Error>, Duration)>;

async fn run(args: Args) -> Result<bool, String> {
    let settings = read_option(&args.options.join(format!("{}.sql", args.option)))?;
    let scratch = std::env::var("BB_SCRATCH").unwrap_or_else(|_| "/work/scratch".to_owned());
    let out = PathBuf::from(scratch)
        .join("gates/write-path")
        .join(utc_stamp(now_ms()));
    std::fs::create_dir_all(&out).map_err(|e| format!("{}: {e}", out.display()))?;
    let mut report = Report {
        file: File::create(out.join("summary.txt")).map_err(|e| format!("summary.txt: {e}"))?,
    };
    let mut csv = File::create(out.join("epochs.csv")).map_err(|e| format!("epochs.csv: {e}"))?;
    let _ = writeln!(
        csv,
        "epoch,sealed_ms,sightings,events,rows,commit_ms,clickhouse_ms,measured"
    );
    report.line(format!("option {}", args.option));
    report.line(format!("commit {}", args.commit));

    let db = TempDb::new().await;
    report.line(format!("database {}", db.name()));
    let user = format!("wp_{}", db.name());
    let result = measure(&args, &settings, &db, &user, &mut report, &mut csv).await;
    // The user is global; the test kit removes only the database pair and the grants on it.
    let dropped = db
        .clickhouse()
        .query(&format!("DROP USER IF EXISTS {user}"))
        .execute()
        .await;
    if let Err(e) = dropped {
        eprintln!("write-path: DROP USER {user}: {e}");
    }
    eprintln!("write-path: files in {}", out.display());
    result
}

async fn measure(
    args: &Args,
    settings: &[Setting],
    db: &TempDb,
    user: &str,
    report: &mut Report,
    csv: &mut File,
) -> Result<bool, String> {
    let ch = db.clickhouse();
    drop_stale_users(db).await?;
    // A user of its own, not `collect`: users are global, and the settings of one run must not reach the tests or
    // the other runs that share the engine. The grants are those of `collect` (migrations/clickhouse/0001_record.sql).
    let password = format!("wp{}", db.name().rsplit('_').next().unwrap_or("0"));
    let name = db.name();
    let mut setup = vec![
        format!("CREATE USER {user} IDENTIFIED WITH sha256_password BY '{password}'"),
        format!("GRANT SELECT, INSERT ON {name}.* TO {user}"),
    ];
    let list: Vec<String> = settings
        .iter()
        .filter(|s| s.table.is_none())
        .map(|s| format!("{} = {}", s.name, s.value))
        .collect();
    if !list.is_empty() {
        setup.push(format!("ALTER USER {user} SETTINGS {}", list.join(", ")));
    }
    for s in settings {
        if let Some(table) = &s.table {
            setup.push(format!(
                "ALTER TABLE {table} MODIFY SETTING {} = {}",
                s.name, s.value
            ));
        }
    }
    for sql in setup {
        ch.query(&sql)
            .execute()
            .await
            .map_err(|e| format!("{sql}: {e}"))?;
    }

    let mut relays = Vec::new();
    for i in 0..RELAYS {
        let url = canonical(&format!("wss://relay{i}.write-path.example"))
            .map_err(|e| format!("{e:?}"))?;
        relays.push(
            db.store()
                .relay_id(&url, "seed")
                .await
                .map_err(|e| e.to_string())?,
        );
    }
    let ch_base = std::env::var("BB_TEST_CLICKHOUSE").unwrap_or_else(|_| CLICKHOUSE_URL.to_owned());
    let pg_base = std::env::var("BB_TEST_POSTGRES").unwrap_or_else(|_| POSTGRES_URL.to_owned());
    let store = Store::connect(
        &clickhouse_url(&ch_base, user, &password, name)?,
        &postgres_url(&pg_base, name)?,
    )
    .await
    .map_err(|e| e.to_string())?;
    let writer = store.writer().await.map_err(|e| e.to_string())?;

    let ticks_total = (WARMUP_S + args.minutes * 60) * TICKS_PER_S;
    let warmup_ticks = WARMUP_S * TICKS_PER_S;
    let mut start = Instant::now() + Duration::from_secs(1);
    let t0_ms = now_ms() + 1_000;
    let frozen = watch_frozen(args.frozen.clone());
    // No epoch is measured up to this tick: the warm-up, and the same time again after each freeze.
    let mut warm_at = warmup_ticks;
    let (mut frozen_seen, mut not_measured) = (0u64, 0u64);
    let plan = Arc::new(Plan::new(t0_ms, relays.clone()));
    let threads = std::thread::available_parallelism()
        .map_or(4, |n| n.get() / 2)
        .clamp(2, 8);
    let mut gen_rx = spawn_generators(plan, ticks_total, threads);

    let mut ids = writer.session_ids();
    let mut live: Vec<(SessionId, i64)> = Vec::new();
    let mut last_recv: HashMap<u32, i64> = HashMap::new();
    let mut history_min: HashMap<u32, u64> = HashMap::new();
    let mut pushed = Pushed::default();
    let mut later: VecDeque<Vec<(Admitted, Seen)>> = VecDeque::new();
    let mut open = testkit::epoch(1);
    let mut open_line = EpochLine {
        number: 1,
        sealed_ms: 0,
        sightings: 0,
        events: 0,
        measured: false,
        frozen: 0,
    };
    let mut open_items = 0u64;
    for &r in &relays {
        let id = ids.next().await.map_err(|e| e.to_string())?;
        open.push_session(session(id, r, t0_ms, 0, Status::Open));
        live.push((id, t0_ms));
        pushed.sessions += 1;
        open_items += 1;
    }

    let mut ticker = tokio::time::interval_at(start, TICK);
    let mut seal_at = start + EPOCH_MIN;
    let (mut j, mut behind_max) = (0u64, Duration::ZERO);
    let mut idle = Some(writer);
    let mut flight: Option<(Commit, EpochLine)> = None;
    let (mut commit_ms, mut ch_ms, mut rows_passed) = (Vec::new(), Vec::new(), 0u64);
    loop {
        let pushing_done = j == ticks_total;
        let now = Instant::now();
        let samples = frozen.samples.load(Ordering::Relaxed);
        if samples != frozen_seen {
            // The engine was frozen since the last turn. The time it took is dropped: the ticks go on from now at
            // their rate, with no catch-up above the load of the study, and the warm-up starts again.
            frozen_seen = samples;
            warm_at = j + warmup_ticks;
            start = now
                .checked_sub(TICK * u32::try_from(j).unwrap_or(u32::MAX))
                .unwrap_or(now);
            ticker = tokio::time::interval_at(now + TICK, TICK);
        }
        let full = open_line.sightings >= EPOCH_ROWS;
        if (now >= seal_at || full || pushing_done)
            && open_items > 0
            && let Some(mut w) = idle.take()
        {
            let w_ms = t0_ms + i64::try_from(j).unwrap_or(i64::MAX) * TICK_MS;
            testkit::seal(&mut open, now_ms(), w_ms);
            let next = open_line.number + 1;
            let sealed = std::mem::replace(&mut open, testkit::epoch(next));
            let mut line = std::mem::replace(
                &mut open_line,
                EpochLine {
                    number: next,
                    sealed_ms: 0,
                    sightings: 0,
                    events: 0,
                    measured: false,
                    frozen: 0,
                },
            );
            line.sealed_ms = now.saturating_duration_since(start).as_millis();
            let warm = !pushing_done && j > warmup_ticks;
            line.measured = warm && j > warm_at;
            not_measured += u64::from(warm && !line.measured);
            line.frozen = samples;
            open_items = 0;
            let seen = frozen.clone();
            let task = tokio::spawn(async move {
                let t = std::time::Instant::now();
                // A frozen engine can fail a commit (the 5 s limit of the epoch transaction). The same epoch goes
                // again, as the writer allows after any failure; a try that saw no freeze gives the result.
                let ack = loop {
                    let before = seen.samples.load(Ordering::Relaxed);
                    let ack = w.commit(&sealed).await;
                    if ack.is_ok() || seen.samples.load(Ordering::Relaxed) == before {
                        break ack;
                    }
                    tokio::time::sleep(Duration::from_secs(1)).await;
                };
                (w, ack, t.elapsed())
            });
            flight = Some((task, line));
            seal_at = now + EPOCH_MIN;
        } else if now >= seal_at && open_items == 0 {
            seal_at = now + EPOCH_MIN;
        }
        if pushing_done && flight.is_none() && open_items == 0 {
            break;
        }
        let due = now >= seal_at || open_line.sightings >= EPOCH_ROWS;
        tokio::select! {
            r = async { match flight.as_mut() { Some((t, _)) => t.await, None => std::future::pending().await } },
                if flight.is_some() => {
                let (w, ack, took) = r.map_err(|e| format!("the commit task: {e}"))?;
                let ack = ack.map_err(|e| format!("commit: {e}"))?;
                if let Some((_, mut line)) = flight.take() {
                    // An epoch that waited for a frozen engine is no sample of the chain.
                    if line.measured && frozen.samples.load(Ordering::Relaxed) != line.frozen {
                        line.measured = false;
                        not_measured += 1;
                    }
                    let ms = took.as_millis();
                    let _ = writeln!(
                        csv,
                        "{},{},{},{},{},{ms},{},{}",
                        line.number, line.sealed_ms, line.sightings, line.events, ack.rows, ack.chain_ms,
                        u8::from(line.measured)
                    );
                    if line.measured {
                        commit_ms.push(u64::try_from(ms).unwrap_or(u64::MAX));
                        ch_ms.push(u64::from(ack.chain_ms));
                        rows_passed += ack.rows;
                    }
                }
                idle = Some(w);
            }
            _ = ticker.tick(), if !due && !pushing_done => {
                let behind = Instant::now().saturating_duration_since(start + TICK * u32::try_from(j).unwrap_or(u32::MAX));
                if j >= warm_at {
                    behind_max = behind_max.max(behind);
                }
                let tick = gen_rx.recv().await.ok_or("the generator stopped")?;
                later.push_back(tick.later);
                let mut items = tick.now;
                if j >= LATER_TICKS {
                    items.extend(later.pop_front().unwrap_or_default());
                }
                let mut moved: Vec<u32> = Vec::new();
                for (a, seen) in items {
                    let r = a.relay().0;
                    let e = last_recv.entry(r).or_insert(a.recv_ms());
                    *e = (*e).max(a.recv_ms());
                    if a.method() == Method::Req {
                        let c = a.event().created_at;
                        let m = history_min.entry(r).or_insert(u64::MAX);
                        if c < *m {
                            *m = c;
                            moved.push(r);
                        }
                    }
                    if seen == Seen::New {
                        pushed.events += 1;
                        open_line.events += 1;
                    }
                    pushed.sightings += 1;
                    open_line.sightings += 1;
                    open_items += 1;
                    open.push(a, seen);
                }
                moved.sort_unstable();
                moved.dedup();
                for r in moved {
                    let pos = i64::try_from(history_min[&r]).unwrap_or(i64::MAX);
                    open.push_cursor(CursorMove { relay: RelayId(r), stream: Stream::History, pos: bigbrotr_store::writer::Change::Set(pos), pinned: bigbrotr_store::writer::Change::Keep, wanted: Vec::new() });
                }
                if j % TICKS_PER_S == 0 && j > 0 {
                    for k in 0..SESSIONS_ENDED_PER_S {
                        let i = usize::try_from((j / TICKS_PER_S * SESSIONS_ENDED_PER_S + k) % RELAYS).unwrap_or(0);
                        let r = relays[i];
                        let (id, started) = live[i];
                        let ended = last_recv.get(&r.0).copied().unwrap_or(started).max(started);
                        open.push_session(session(id, r, started, ended, Status::Ok));
                        let id = ids.next().await.map_err(|e| e.to_string())?;
                        open.push_session(session(id, r, ended, 0, Status::Open));
                        live[i] = (id, ended);
                        pushed.sessions += 1;
                        open_items += 2;
                    }
                }
                j += 1;
            }
            _ = tokio::time::sleep_until(seal_at), if !due && !pushing_done => {}
        }
    }

    commit_ms.sort_unstable();
    ch_ms.sort_unstable();
    report.line(format!("epochs {}", commit_ms.len()));
    report.line(format!("chain_p50_ms {}", rank(&commit_ms, 50)));
    report.line(format!("chain_p95_ms {}", rank(&commit_ms, 95)));
    report.line(format!(
        "chain_max_ms {}",
        commit_ms.last().copied().unwrap_or(0)
    ));
    report.line(format!("clickhouse_p95_ms {}", rank(&ch_ms, 95)));
    report.line(format!("rows_passed {rows_passed}"));
    report.line(format!(
        "rows_target {}",
        args.minutes * 60 * (EVENTS_PER_TICK + SIGHTINGS_PER_TICK) * TICKS_PER_S
    ));
    report.line(format!("behind_ms_max {}", behind_max.as_millis()));
    report.line(match &args.frozen {
        Some(_) => format!("freezes {}", frozen.freezes.load(Ordering::Relaxed)),
        None => "freezes not watched".to_owned(),
    });
    report.line(format!("epochs_not_measured {not_measured}"));

    let mut valid = true;
    for (table, sql, want) in [
        ("events", "SELECT count() FROM events", pushed.events),
        (
            "sightings",
            "SELECT count() FROM sightings",
            pushed.sightings,
        ),
        (
            "sessions",
            "SELECT uniqExact(id) FROM sessions",
            pushed.sessions,
        ),
    ] {
        let got: u64 = ch
            .query(sql)
            .fetch_one()
            .await
            .map_err(|e| format!("{sql}: {e}"))?;
        report.line(format!("count {table} {got} pushed {want}"));
        valid &= got == want;
    }
    for (name, n) in invariants(db).await? {
        report.line(format!("invariant {name} {n}"));
        valid &= n == 0;
    }
    ch.query("SYSTEM FLUSH LOGS")
        .execute()
        .await
        .map_err(|e| format!("SYSTEM FLUSH LOGS: {e}"))?;
    for s in settings {
        let (n, v) = (&s.name, &s.value);
        if let Some(table) = &s.table {
            let set: u64 = ch
                .query(
                    "SELECT count() FROM system.tables WHERE database = currentDatabase() AND name = ? \
                     AND match(create_table_query, ?)",
                )
                .bind(table)
                .bind(format!("\\b{n} = {v}(,|\\s|$)"))
                .fetch_one()
                .await
                .map_err(|e| format!("system.tables: {e}"))?;
            report.line(format!("table_setting {table}.{n}={v} set {set}"));
            valid &= set == 1;
            continue;
        }
        let (inserts, with): (u64, u64) = ch
            .query(
                "SELECT count(), countIf(Settings[?] = ?) FROM system.query_log \
                 WHERE event_date >= yesterday() AND type = 'QueryFinish' AND query_kind = 'Insert' \
                 AND user = ? AND current_database = ?",
            )
            .bind(n)
            .bind(v)
            .bind(user)
            .bind(name)
            .fetch_one()
            .await
            .map_err(|e| format!("system.query_log: {e}"))?;
        report.line(format!("setting {n}={v} inserts {with} of {inserts}"));
        valid &= inserts > 0 && with == inserts;
    }
    // Where the chain time goes: the INSERTs of the writer per table after the first warm-up, with the fsync calls
    // of one INSERT (files and part directories) and their time. Every INSERT counts, also one of an epoch that is
    // not measured.
    let inserts: Vec<(String, u64, u64, u64, u64, u64)> = ch
        .query(
            "SELECT arrayElement(splitByChar('.', toString(tables[1])), 2) AS t, count(), \
             toUInt64(quantileExact(0.5)(query_duration_ms)), toUInt64(quantileExact(0.95)(query_duration_ms)), \
             toUInt64(round(avg(ProfileEvents['FileSync'] + ProfileEvents['DirectorySync']))), \
             toUInt64(round(avg(ProfileEvents['FileSyncElapsedMicroseconds'] \
                 + ProfileEvents['DirectorySyncElapsedMicroseconds']) / 1000)) \
             FROM system.query_log WHERE event_date >= yesterday() AND type = 'QueryFinish' \
             AND query_kind = 'Insert' AND user = ? AND current_database = ? AND event_time >= fromUnixTimestamp(?) \
             GROUP BY t ORDER BY t",
        )
        .bind(user)
        .bind(name)
        .bind(t0_ms / 1_000 + i64::try_from(WARMUP_S).unwrap_or(0))
        .fetch_all()
        .await
        .map_err(|e| format!("system.query_log: {e}"))?;
    for (table, n, p50, p95, syncs, sync_ms) in inserts {
        report.line(format!(
            "insert {table} n {n} p50_ms {p50} p95_ms {p95} fsyncs {syncs} fsync_ms {sync_ms}"
        ));
    }
    let parts: Vec<(String, String, u64)> = ch
        .query(
            "SELECT table, partition, count() FROM system.parts WHERE database = currentDatabase() AND active \
             GROUP BY table, partition ORDER BY table, partition",
        )
        .fetch_all()
        .await
        .map_err(|e| format!("system.parts: {e}"))?;
    for (table, partition, n) in parts {
        report.line(format!("parts {table} {partition} {n}"));
    }
    if !valid {
        report.line("NOT VALID: a read-back count, an invariant or a setting is wrong".to_owned());
    }
    Ok(valid)
}

#[derive(Default)]
struct Pushed {
    events: u64,
    sightings: u64,
    sessions: u64,
}

/// The invariants of `docs/spec/data.md#write-chain` with the names of `doctor/1` (`docs/spec/cli.md#doctor`), over
/// the whole scratch database. Two rows of the table have no check here: a relay or session id is never reused (a
/// restore) and `events.ins` from the dedupe map (no body is stored twice here); `events_ins_not_first` checks that
/// the body has the insert day of its first sighting.
///
/// The three checks that match ids run once per id part `{p}` (`ID_PARTS`) and add the counts: the rows of one id
/// are all in its part, on both sides. Over the whole run in one query, 38.4 M ids needed 7.65 GiB, above the limit
/// of 7.45 GiB (#1229).
async fn invariants(db: &TempDb) -> Result<Vec<(&'static str, u64)>, String> {
    let ch = db.clickhouse();
    let mut out = Vec::new();
    for (name, sql) in [
        (
            "sightings_without_event",
            "SELECT count() FROM (SELECT DISTINCT created_at, id FROM sightings WHERE {p}) \
             WHERE (created_at, id) NOT IN (SELECT created_at, id FROM events WHERE {p})",
        ),
        (
            "events_without_sighting",
            "SELECT count() FROM events \
             WHERE {p} AND (created_at, id) NOT IN (SELECT created_at, id FROM sightings WHERE {p})",
        ),
        (
            // A final row claims the live rows of its relay up to `ended`: they are stored.
            "sessions_beyond_data",
            "SELECT count() FROM (SELECT relay, ended FROM sessions FINAL WHERE status != 'open') AS s \
             LEFT JOIN (SELECT relay, max(first_seen) AS last FROM sightings GROUP BY relay) AS d USING relay \
             WHERE s.ended > d.last",
        ),
        (
            "relays_missing_in_clickhouse",
            "SELECT count() FROM (SELECT relay FROM sightings UNION DISTINCT SELECT relay FROM sessions) \
             WHERE relay NOT IN (SELECT id FROM relays)",
        ),
        (
            "events_ins_not_first",
            "SELECT count() FROM (SELECT created_at, id, ins FROM events WHERE {p}) AS e \
             INNER JOIN (SELECT created_at, id, min(ins) AS first FROM sightings WHERE {p} \
                         GROUP BY created_at, id) AS s \
             USING (created_at, id) WHERE e.ins != s.first",
        ),
    ] {
        let parts = if sql.contains("{p}") { ID_PARTS } else { 1 };
        let mut n = 0u64;
        for k in 0..parts {
            let part = format!("reinterpretAsUInt64(id) % {ID_PARTS} = {k}");
            n += ch
                .query(&format!(
                    "{} SETTINGS max_memory_usage = 8000000000",
                    sql.replace("{p}", &part)
                ))
                .fetch_one::<u64>()
                .await
                .map_err(|e| format!("{name}: {e}"))?;
        }
        out.push((name, n));
    }

    // A history cursor claims the history of its relay down to `pos`: its `req` rows reach that far.
    let reached: HashMap<u32, u64> = ch
        .query("SELECT relay, min(created_at) FROM sightings WHERE method = 'req' GROUP BY relay")
        .fetch_all::<(u32, u64)>()
        .await
        .map_err(|e| format!("cursors_beyond_acknowledged: {e}"))?
        .into_iter()
        .collect();
    let pg = db.postgres();
    let cursors = pg
        .query(
            "SELECT relay, pos FROM cursor WHERE stream = 'history'",
            &[],
        )
        .await
        .map_err(|e| format!("cursors_beyond_acknowledged: {e}"))?;
    let beyond = cursors
        .iter()
        .filter(|row| {
            let relay = u32::try_from(row.get::<_, i32>(0)).unwrap_or(0);
            let pos = u64::try_from(row.get::<_, Option<i64>>(1).unwrap_or(0)).unwrap_or(0);
            reached.get(&relay).is_none_or(|&min| pos < min)
        })
        .count();
    out.push((
        "cursors_beyond_acknowledged",
        u64::try_from(beyond).unwrap_or(u64::MAX),
    ));

    // The sequences of PostgreSQL are at or above every id that ClickHouse holds.
    let seq = pg
        .query_one(
            "SELECT coalesce(pg_sequence_last_value(pg_get_serial_sequence('relay', 'id')::regclass), 0), \
             coalesce(pg_sequence_last_value('session_id'), 0)",
            &[],
        )
        .await
        .map_err(|e| format!("identity_sequences_behind_data: {e}"))?;
    let (relay_seq, session_seq) = (seq.get::<_, i64>(0), seq.get::<_, i64>(1));
    let (relay_max, session_max): (u32, u64) = ch
        .query("SELECT toUInt32(ifNull((SELECT max(id) FROM relays), 0)), toUInt64(ifNull((SELECT max(id) FROM sessions), 0))")
        .fetch_one()
        .await
        .map_err(|e| format!("identity_sequences_behind_data: {e}"))?;
    let session_end = u64::try_from(session_seq).unwrap_or(0) * 1_000 + 999;
    let behind = u64::from(i64::from(relay_max) > relay_seq) + u64::from(session_max > session_end);
    out.push(("identity_sequences_behind_data", behind));

    // The record tables are those of the storage policy `record` (docs/spec/data.md#engines).
    let detached: u64 = ch
        .query(
            "SELECT count() FROM system.detached_parts WHERE database = currentDatabase() AND table IN \
             (SELECT name FROM system.tables WHERE database = currentDatabase() AND storage_policy = 'record')",
        )
        .fetch_one()
        .await
        .map_err(|e| format!("record_parts_detached: {e}"))?;
    out.push(("record_parts_detached", detached));
    Ok(out)
}

/// What the watcher of `--frozen` saw: the samples with the engine frozen, and the freezes (a frozen sample after
/// one that was not).
#[derive(Default)]
struct Frozen {
    samples: AtomicU64,
    freezes: AtomicU64,
}

impl Frozen {
    /// One read of the file: `is` frozen now, `was` frozen at the read before.
    fn read(&self, was: &mut bool, is: bool) {
        if is {
            self.samples.fetch_add(1, Ordering::Relaxed);
            self.freezes.fetch_add(u64::from(!*was), Ordering::Relaxed);
        }
        *was = is;
    }
}

/// A thread reads `file`, the `cgroup.events` of the ClickHouse container, every `FROZEN_POLL`: `docker pause`
/// sets its line `frozen 1`. With no file nothing is read and nothing is ever frozen.
fn watch_frozen(file: Option<PathBuf>) -> Arc<Frozen> {
    let seen = Arc::new(Frozen::default());
    if let Some(file) = file {
        let seen = seen.clone();
        std::thread::spawn(move || {
            let mut was = false;
            loop {
                let is = std::fs::read_to_string(&file).is_ok_and(|s| is_frozen(&s));
                seen.read(&mut was, is);
                std::thread::sleep(FROZEN_POLL);
            }
        });
    }
    seen
}

/// Whether a `cgroup.events` text says that the group is frozen.
fn is_frozen(events: &str) -> bool {
    events.lines().any(|l| l.trim() == "frozen 1")
}

/// Removes the users of earlier runs whose database is gone: a run that was killed leaves its user.
async fn drop_stale_users(db: &TempDb) -> Result<(), String> {
    let ch = db.clickhouse();
    let stale: Vec<String> = ch
        .query(
            "SELECT name FROM system.users WHERE startsWith(name, 'wp_t_') \
             AND substring(name, 4) NOT IN (SELECT name FROM system.databases)",
        )
        .fetch_all()
        .await
        .map_err(|e| format!("system.users: {e}"))?;
    for user in stale {
        ch.query(&format!("DROP USER IF EXISTS {user}"))
            .execute()
            .await
            .map_err(|e| format!("DROP USER: {e}"))?;
    }
    Ok(())
}

/// The value at percent `p` by the nearest rank of a sorted list; 0 for an empty one.
fn rank(sorted: &[u64], p: usize) -> u64 {
    if sorted.is_empty() {
        return 0;
    }
    let i = (sorted.len() * p).div_ceil(100).max(1) - 1;
    sorted[i]
}

fn session(
    id: SessionId,
    relay: RelayId,
    started_ms: i64,
    ended_ms: i64,
    status: Status,
) -> SessionRow {
    SessionRow {
        id,
        relay,
        access: Access::Anon,
        method: SessionMethod::Live,
        filter: "{}".to_owned(),
        t_from: 0,
        t_to: 0,
        started_ms,
        ended_ms,
        found: 0,
        missing: 0,
        remote_ids: 0,
        bytes: 0,
        messages: 0,
        pages: 0,
        rejected: Vec::new(),
        unserved: Vec::new(),
        tls: true,
        status,
        compared: 0,
        missing_known: 0,
    }
}

/// `http://<user>:<password>@<host:port of base>/<database>`.
fn clickhouse_url(
    base: &str,
    user: &str,
    password: &str,
    database: &str,
) -> Result<String, String> {
    let (scheme, rest) = base
        .split_once("://")
        .ok_or("BB_TEST_CLICKHOUSE: no scheme")?;
    let authority = rest.split('/').next().unwrap_or(rest);
    let host = authority.rsplit_once('@').map_or(authority, |(_, h)| h);
    Ok(format!("{scheme}://{user}:{password}@{host}/{database}"))
}

/// The PostgreSQL URL `base` with the database `database`; its parameters stay.
fn postgres_url(base: &str, database: &str) -> Result<String, String> {
    let (scheme, rest) = base
        .split_once("://")
        .ok_or("BB_TEST_POSTGRES: no scheme")?;
    let (authority, tail) = rest.split_once('/').unwrap_or((rest, ""));
    Ok(match tail.split_once('?') {
        Some((_, query)) => format!("{scheme}://{authority}/{database}?{query}"),
        None => format!("{scheme}://{authority}/{database}"),
    })
}

/// What the generator of every tick shares.
struct Plan {
    t0_ms: i64,
    /// `[start, end)` of each month of `MONTHS`, in seconds.
    months: [(u64, u64); 4],
    keys: Vec<Keypair>,
    relays: Vec<RelayId>,
    policy: KindPolicy,
}

impl Plan {
    fn new(t0_ms: i64, relays: Vec<RelayId>) -> Plan {
        let now_s = u64::try_from(t0_ms / 1_000).unwrap_or(0);
        let mut rng = Rng(SEED);
        let mut keys = Vec::new();
        while keys.len() < usize::try_from(AUTHORS).unwrap_or(0) {
            // A draw at or above the group order is not a key: the next draw is.
            if let Ok(k) = Keypair::from_secret_bytes(rng.bytes32()) {
                keys.push(k);
            }
        }
        Plan {
            t0_ms,
            months: MONTHS.map(|(back, _)| month_bounds(now_s, back)),
            keys,
            relays,
            policy: KindPolicy::all(Level::Full),
        }
    }
}

/// The copies of one tick, and the later copies of its events, for the tick `LATER_TICKS` after it.
struct GenTick {
    now: Vec<(Admitted, Seen)>,
    later: Vec<(Admitted, Seen)>,
}

/// Tick `j`, the same on every run for the same start time: its random draws come from `SEED` and `j`.
fn gen_tick(plan: &Plan, j: u64) -> GenTick {
    let mut rng = Rng(SEED ^ j.wrapping_mul(0x9e37_79b9_7f4a_7c15));
    let tick_ms = plan.t0_ms + i64::try_from(j).unwrap_or(0) * TICK_MS;
    let mut tick = GenTick {
        now: Vec::new(),
        later: Vec::new(),
    };
    for i in 0..EVENTS_PER_TICK {
        let recv_ms = tick_ms + i64::try_from(i * 100 / EVENTS_PER_TICK).unwrap_or(0);
        let (event, history) = new_event(plan, &mut rng, j, i, recv_ms);
        let (ring, method) = if history {
            (HISTORY_RELAYS, Method::Req)
        } else {
            (RELAYS, Method::Live)
        };
        let first_n = 9 + u64::from(rng.below(100) < 69);
        let later_n = 5 + u64::from(rng.below(100) < 31);
        let start = rng.below(ring);
        let relay = |k: u64| plan.relays[usize::try_from((start + k) % ring).unwrap_or(0)];
        let raw = event.to_json();
        let len = u64::try_from(raw.len()).unwrap_or(u64::MAX);
        let first = Received {
            relay: relay(0),
            session: SessionId(0),
            method,
            raw: raw.into(),
            recv_ms,
            permit: Pool::new(len, 0, 0)
                .try_take(PoolKind::Live, len)
                .unwrap_or_else(|| panic!("a pool of the size")),
        };
        let Ok(a) = admit(&first, &plan.policy, MAX_EVENT_SIZE, |_| None) else {
            panic!("tick {j}: a generated event is not admitted");
        };
        let sig8 = a.fingerprint();
        tick.now.push((a, Seen::New));
        let copy = |k: u64, recv_ms: i64| {
            let r = Received {
                relay: relay(k),
                session: first.session,
                method: first.method,
                raw: first.raw.clone(),
                recv_ms,
                permit: Pool::new(len, 0, 0)
                    .try_take(PoolKind::Live, len)
                    .unwrap_or_else(|| panic!("a pool of the size")),
            };
            let Ok(a) = admit(&r, &plan.policy, MAX_EVENT_SIZE, |_| Some(sig8)) else {
                panic!("tick {j}: a copy of a generated event is not admitted");
            };
            // What `Map::enter` gives a copy after its first copy entered: the fingerprint of that copy.
            (a, Seen::Known { sig8: Some(sig8) })
        };
        for k in 1..first_n {
            tick.now.push(copy(k, recv_ms));
        }
        let later_ms = recv_ms + i64::try_from(LATER_TICKS).unwrap_or(0) * TICK_MS;
        for k in first_n..first_n + later_n {
            tick.later.push(copy(k, later_ms));
        }
    }
    tick
}

/// A signed event of tick `j`, and whether it is of a history month. Its text starts with `j.i`, so no two
/// events of a run have the same id.
fn new_event(plan: &Plan, rng: &mut Rng, j: u64, i: u64, recv_ms: i64) -> (Event, bool) {
    let recv_s = u64::try_from(recv_ms / 1_000).unwrap_or(0);
    let mut draw = rng.below(100);
    let mut month = 0;
    while month + 1 < MONTHS.len() && draw >= MONTHS[month].1 {
        draw -= MONTHS[month].1;
        month += 1;
    }
    let (start, end) = plan.months[month];
    let created_at = if month == 0 {
        recv_s.saturating_sub(rng.below(3_600)).max(start)
    } else {
        start + rng.below(end - start)
    };
    let key = &plan.keys[usize::try_from(rng.below(AUTHORS)).unwrap_or(0)];
    let kind = [1, 1, 1, 1, 1, 1, 7, 7, 6, 1111][usize::try_from(rng.below(10)).unwrap_or(0)];
    let tags = vec![
        vec!["e".to_owned(), hex::encode(rng.bytes32())],
        vec!["p".to_owned(), hex::encode(rng.bytes32())],
    ];
    let len = usize::try_from(97 + rng.below(201)).unwrap_or(97);
    let mut content = format!("{j}.{i}");
    while content.len() < len {
        content.push(' ');
        content.push_str(WORDS[usize::try_from(rng.below(24)).unwrap_or(0)]);
    }
    content.truncate(len);
    let mut event = Event {
        id: EventId([0; 32]),
        pubkey: PubKey(key.x_only_public_key().0.to_byte_array()),
        created_at,
        kind: Kind(kind),
        tags,
        content,
        sig: [0; 64],
    };
    event.id = event.computed_id();
    event.sig = schnorr::sign_no_aux_rand(&event.id.0, key).to_byte_array();
    (event, month >= 2)
}

/// `threads` threads make the ticks `0..ticks`, thread `t` the ticks `t, t + threads, ...`; one more thread hands
/// them on in order. A tick is made before its time: the channels hold a few ticks.
fn spawn_generators(plan: Arc<Plan>, ticks: u64, threads: usize) -> mpsc::Receiver<GenTick> {
    let (tx, rx) = mpsc::channel(threads * 2);
    let step = u64::try_from(threads).unwrap_or(1);
    let mut parts = Vec::new();
    for t in 0..step {
        let (part_tx, part_rx) = std_mpsc::sync_channel(2);
        let plan = plan.clone();
        std::thread::spawn(move || {
            for j in (t..ticks).step_by(threads) {
                if part_tx.send(gen_tick(&plan, j)).is_err() {
                    return;
                }
            }
        });
        parts.push(part_rx);
    }
    std::thread::spawn(move || {
        for j in 0..ticks {
            let Ok(tick) = parts[usize::try_from(j % step).unwrap_or(0)].recv() else {
                return;
            };
            if tx.blocking_send(tick).is_err() {
                return;
            }
        }
    });
    rx
}

/// SplitMix64: a seeded generator with no dependency.
struct Rng(u64);

impl Rng {
    fn next(&mut self) -> u64 {
        self.0 = self.0.wrapping_add(0x9e37_79b9_7f4a_7c15);
        let mut z = self.0;
        z = (z ^ (z >> 30)).wrapping_mul(0xbf58_476d_1ce4_e5b9);
        z = (z ^ (z >> 27)).wrapping_mul(0x94d0_49bb_1331_11eb);
        z ^ (z >> 31)
    }

    fn below(&mut self, n: u64) -> u64 {
        self.next() % n
    }

    fn bytes32(&mut self) -> [u8; 32] {
        let mut out = [0; 32];
        for chunk in out.chunks_mut(8) {
            chunk.copy_from_slice(&self.next().to_le_bytes());
        }
        out
    }
}

/// `[start, end)` in seconds of the UTC month `back` months before the month of `now_s`.
fn month_bounds(now_s: u64, back: u32) -> (u64, u64) {
    let (y, m) = civil_month(i64::try_from(now_s / 86_400).unwrap_or(0));
    let index = y * 12 + i64::from(m) - 1 - i64::from(back);
    let start = days_from_civil(
        index.div_euclid(12),
        u32::try_from(index.rem_euclid(12) + 1).unwrap_or(1),
    );
    let end = days_from_civil(
        (index + 1).div_euclid(12),
        u32::try_from((index + 1).rem_euclid(12) + 1).unwrap_or(1),
    );
    let secs = |d: i64| u64::try_from(d * 86_400).unwrap_or(0);
    (secs(start), secs(end))
}

/// The year and month of a day since 1970-01-01 (H. Hinnant, "chrono-Compatible Low-Level Date Algorithms").
fn civil_month(days: i64) -> (i64, u32) {
    let z = days + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z - era * 146_097;
    let yoe = (doe - doe / 1_460 + doe / 36_524 - doe / 146_096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let month = if mp < 10 { mp + 3 } else { mp - 9 };
    (
        yoe + era * 400 + i64::from(month <= 2),
        u32::try_from(month).unwrap_or(1),
    )
}

/// The day since 1970-01-01 of the first day of a month (the same source).
fn days_from_civil(year: i64, month: u32) -> i64 {
    let y = if month <= 2 { year - 1 } else { year };
    let era = y.div_euclid(400);
    let yoe = y - era * 400;
    let m = i64::from(month);
    let doy = (153 * (if m > 2 { m - 3 } else { m + 9 }) + 2) / 5;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    era * 146_097 + doe - 719_468
}

fn now_ms() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| i64::try_from(d.as_millis()).unwrap_or(i64::MAX))
}

/// `YYYY-MM-DDTHHMMSSZ` of a time in milliseconds, UTC: the name of the folder of a run.
fn utc_stamp(ms: i64) -> String {
    let s = ms.div_euclid(1_000);
    let days = s.div_euclid(86_400);
    let (y, m) = civil_month(days);
    let day = days - days_from_civil(y, m) + 1;
    let t = s.rem_euclid(86_400);
    format!(
        "{y:04}-{m:02}-{day:02}T{:02}{:02}{:02}Z",
        t / 3_600,
        t / 60 % 60,
        t % 60
    )
}

#[cfg(test)]
mod tests {
    use std::collections::HashSet;

    use bigbrotr_store::dedupe::Map;

    use super::*;

    // Property: the month bounds are the first seconds of UTC months, across a year end and a leap February.
    // Source of truth: `date -u -d <day> +%s` of GNU coreutils.
    #[test]
    fn month_bounds_are_utc_months() {
        let now = 1_797_253_199; // 2026-12-14T12:59:59Z
        assert_eq!(month_bounds(now, 0), (1_796_083_200, 1_798_761_600));
        assert_eq!(month_bounds(now, 1), (1_793_491_200, 1_796_083_200));
        assert_eq!(month_bounds(now, 3).0, 1_788_220_800);
        assert_eq!(month_bounds(now, 11), (1_767_225_600, 1_769_904_000));
        assert_eq!(month_bounds(now, 12).0, 1_764_547_200);
        // 2024-03-10: one month back is the leap February, two months back crosses the year.
        assert_eq!(
            month_bounds(1_710_028_800, 1),
            (1_706_745_600, 1_709_251_200)
        );
        assert_eq!(month_bounds(1_710_028_800, 3).0, 1_701_388_800);
        assert_eq!(utc_stamp(1_797_253_199_000), "2026-12-14T125959Z");
    }

    // Property: the percentile is the nearest rank: the smallest value with at least p% of the values at or below it.
    // Source of truth: the definition, on 1..=20 (p50 = 10, p95 = 19) and on one value.
    #[test]
    fn rank_is_the_nearest_rank() {
        let v: Vec<u64> = (1..=20).collect();
        assert_eq!((rank(&v, 50), rank(&v, 95), rank(&v, 100)), (10, 19, 20));
        assert_eq!(rank(&[7], 95), 7);
        assert_eq!(rank(&[], 95), 0);
    }

    // Property: an option file gives its settings and refuses a line that could carry more SQL into ALTER USER.
    // Source of truth: the two files of options/ and hand-written lines.
    #[test]
    fn option_files_parse() {
        let dir = Path::new(env!("CARGO_MANIFEST_DIR")).join("options");
        let set = |table: Option<&str>, name: &str, value: &str| Setting {
            table: table.map(str::to_owned),
            name: name.to_owned(),
            value: value.to_owned(),
        };
        assert_eq!(
            read_option(&dir.join("A.sql")).unwrap()[0],
            set(None, "async_insert", "0")
        );
        assert_eq!(
            parse_option("a = 1 -- user\nevents.b_c = 0.5\n").unwrap(),
            [set(None, "a", "1"), set(Some("events"), "b_c", "0.5")]
        );
        for file in std::fs::read_dir(&dir).unwrap() {
            assert!(read_option(&file.unwrap().path()).is_ok());
        }
        for bad in [
            "a = 1, readonly = 1",
            "a = 1; DROP USER x",
            "a = '1'",
            "-- only a comment",
            "a",
            "t.a.b = 1",
            ".a = 1",
            "T.a = 1",
            "t;x.a = 1",
        ] {
            assert!(parse_option(bad).is_err(), "{bad}");
        }
    }

    // Property: a `cgroup.events` text says frozen only by its line `frozen 1`. Source of truth: the two texts of
    // the file of a container on the development host, read while it ran and after `docker pause`.
    #[test]
    fn frozen_is_the_line_of_cgroup_events() {
        assert!(is_frozen("populated 1\nfrozen 1\n"));
        assert!(!is_frozen("populated 1\nfrozen 0\n"));
        assert!(!is_frozen("populated 1\n"));
        assert!(!is_frozen(""));
    }

    // Property: frozen reads in a row are one freeze, a frozen read after one that was not is the next, and every
    // frozen read is a sample. Source of truth: the counts of a hand-written sequence of reads.
    #[test]
    fn frozen_reads_in_a_row_are_one_freeze() {
        let (seen, mut was) = (Frozen::default(), false);
        for is in [false, true, true, true, false, false, true, false] {
            seen.read(&mut was, is);
        }
        assert_eq!(seen.samples.load(Ordering::Relaxed), 4);
        assert_eq!(seen.freezes.load(Ordering::Relaxed), 2);
    }

    // Property: the URLs of the writer keep the host, port and parameters of the engine URLs and name the database.
    // Source of truth: hand-written URLs.
    #[test]
    fn urls_name_the_database() {
        assert_eq!(
            clickhouse_url("http://bigbrotr:pw@127.0.0.1:18123", "wp_t", "x", "t_1").unwrap(),
            "http://wp_t:x@127.0.0.1:18123/t_1"
        );
        assert_eq!(
            clickhouse_url("http://127.0.0.1:18123/other", "u", "p", "d").unwrap(),
            "http://u:p@127.0.0.1:18123/d"
        );
        assert_eq!(
            postgres_url(
                "postgres://b:b@127.0.0.1:15432/postgres?sslmode=disable",
                "t_1"
            )
            .unwrap(),
            "postgres://b:b@127.0.0.1:15432/t_1?sslmode=disable"
        );
        assert_eq!(
            postgres_url("postgres://h:1", "d").unwrap(),
            "postgres://h:1/d"
        );
    }

    // Property: ten ticks (1 s) hold 20,000 new events and 300,000 sightings within 1%, every sighting key
    // (id, relay, method) once, each event in one of the 4 months, the history months as `req` on the 64 history
    // relays only; and a tick is the same on a second call. Source of truth: the rates of the issue and the counts of
    // the generated rows, read from the admitted copies.
    #[test]
    fn ticks_hold_the_rates() {
        let relays: Vec<RelayId> = (1..=u32::try_from(RELAYS).unwrap()).map(RelayId).collect();
        let plan = Plan::new(1_797_253_199_000, relays);
        let (mut events, mut sightings) = (0u64, 0u64);
        let mut keys = HashSet::new();
        let mut months = [0u64; 4];
        for j in 0..TICKS_PER_S {
            let tick = gen_tick(&plan, j);
            for (a, seen) in tick.now.iter().chain(&tick.later) {
                sightings += 1;
                let e = a.event();
                assert!(keys.insert((e.id, a.relay(), a.method() == Method::Req)));
                let m = plan
                    .months
                    .iter()
                    .position(|&(s, end)| s <= e.created_at && e.created_at < end)
                    .unwrap();
                if *seen == Seen::New {
                    events += 1;
                    months[m] += 1;
                }
                assert_eq!(m >= 2, a.method() == Method::Req);
                if m >= 2 {
                    assert!(u64::from(a.relay().0) <= HISTORY_RELAYS);
                }
            }
        }
        assert_eq!(events, EVENTS_PER_TICK * TICKS_PER_S);
        assert!(
            sightings.abs_diff(SIGHTINGS_PER_TICK * TICKS_PER_S) < 3_000,
            "{sightings}"
        );
        for (m, (_, share)) in months.iter().zip(MONTHS) {
            assert!(m.abs_diff(events * share / 100) < 600, "{months:?}");
        }
        let again = gen_tick(&plan, 3);
        assert_eq!(
            again.now[0].0.event().id,
            gen_tick(&plan, 3).now[0].0.event().id
        );
    }

    // Property: each copy of a tick carries the answer that the dedupe map of the product gives it, so the writer
    // gets the epochs that collect would give it: `New` for the first copy, `Known` with the fingerprint of the first
    // copy for the rest, now and a few ticks later; and a stray (an id the map did not know, found in `events`) gets
    // the same `Known`. Source of truth: `dedupe::Map` of the store, fed the copies in their order.
    #[test]
    fn ticks_carry_the_answers_of_the_dedupe_map() {
        let relays: Vec<RelayId> = (1..=u32::try_from(RELAYS).unwrap()).map(RelayId).collect();
        let plan = Plan::new(1_797_253_199_000, relays);
        let mut map = Map::new();
        let mut later = Vec::new();
        for j in 0..3 {
            let tick = gen_tick(&plan, j);
            for (a, seen) in &tick.now {
                assert_eq!(
                    map.enter(a, j, bigbrotr_store::dedupe::Hold::Arrival),
                    *seen
                );
                let mut fresh = Map::new();
                if *seen != Seen::New {
                    assert_eq!(fresh.stray(a, a.recv_ms()), *seen);
                }
            }
            later.extend(tick.later);
        }
        assert!(!later.is_empty());
        for (a, seen) in &later {
            assert!(matches!(seen, Seen::Known { sig8: Some(_) }));
            assert_eq!(
                map.enter(a, 3, bigbrotr_store::dedupe::Hold::Arrival),
                *seen
            );
        }
    }

    // Property: the checks that run once per id part count each id once over all parts. Source of truth: the rows
    // inserted here: 1,000 bodies, 3 sightings each for the ids 50..1100, so 100 ids with no body and 50 bodies with
    // no sighting; 20 bodies with an `ins` after the one of their first sighting.
    #[tokio::test]
    async fn invariants_count_each_id_once() {
        let db = TempDb::new().await;
        let ch = db.clickhouse();
        for sql in [
            "INSERT INTO events (kind, created_at, id, ins) \
             SELECT 1, 1790000000 + number % 7, SHA256(toString(number)), 1 + (number BETWEEN 100 AND 119) \
             FROM numbers(1000)",
            "INSERT INTO sightings (created_at, id, relay, method, ins) \
             SELECT 1790000000 + number % 7, SHA256(toString(number)), r, 'live', 1 \
             FROM numbers(50, 1050) ARRAY JOIN [1, 2, 3] AS r",
        ] {
            ch.query(sql).execute().await.unwrap();
        }
        let got: HashMap<_, _> = invariants(&db).await.unwrap().into_iter().collect();
        assert_eq!(got["sightings_without_event"], 100);
        assert_eq!(got["events_without_sighting"], 50);
        assert_eq!(got["events_ins_not_first"], 20);
    }

    // Property: the build folder that `cargo test` makes here without CARGO_TARGET_DIR is ignored, so `git add -A`
    // cannot commit it. Source of truth: `git check-ignore`.
    #[test]
    fn the_build_folder_is_ignored() {
        let dir = std::path::Path::new(env!("CARGO_MANIFEST_DIR"));
        let status = std::process::Command::new("git")
            .arg("-C")
            .arg(dir)
            .args(["check-ignore", "-q", "target/debug/x"])
            .status()
            .expect("git runs");
        assert!(status.success());
    }
}
