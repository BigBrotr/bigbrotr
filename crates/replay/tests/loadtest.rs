//! The load test harness against its sources of truth: the table of docs/EXIT.md#load-test, read by a parser of
//! this file, and the record tables of the migrations on the ClickHouse of compose.yaml.

// clippy.toml allows unwrap and panic in #[test] functions only; the helpers below are test code too.
#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

use std::collections::HashSet;
use std::hash::{BuildHasher, RandomState};
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{SystemTime, UNIX_EPOCH};

use bigbrotr_replay::loadtest::ch::Ch;
use bigbrotr_replay::loadtest::pass::{Item, ROWS};
use bigbrotr_replay::loadtest::stack::Container;
use bigbrotr_replay::loadtest::{row0, stack};

const EXIT: &str = include_str!("../../../docs/EXIT.md");
const RECORD_DDL: &str = include_str!("../../../migrations/clickhouse/0001_record.sql");

/// The cells of the rows of the table under `<a id="load-test"></a>`: `(row, stage, cell)`.
fn exit_rows() -> Vec<(u8, String, String)> {
    let table = EXIT
        .split("<a id=\"load-test\"></a>")
        .nth(1)
        .expect("docs/EXIT.md has the anchor load-test");
    table
        .lines()
        .skip_while(|l| !l.starts_with('|'))
        .take_while(|l| l.starts_with('|'))
        .filter_map(|l| {
            let cells: Vec<&str> = l.trim_matches('|').split('|').map(str::trim).collect();
            let row = cells.first()?.parse().ok()?;
            Some((row, cells.get(1)?.to_string(), cells.get(2)?.to_string()))
        })
        .collect()
}

/// The numbers of a cell in their order: `3,858` is one number, `1.1` one, `50%` is 50.
fn numbers(cell: &str) -> Vec<f64> {
    let chars: Vec<char> = cell.chars().collect();
    let mut out = Vec::new();
    let mut i = 0;
    while i < chars.len() {
        if !chars[i].is_ascii_digit() {
            i += 1;
            continue;
        }
        // Digits inside a word (`p95`, `NIP-77` is not one) name something; they are no value.
        if i > 0 && chars[i - 1].is_ascii_alphabetic() {
            while i < chars.len() && chars[i].is_ascii_alphanumeric() {
                i += 1;
            }
            continue;
        }
        let mut text = String::new();
        while i < chars.len() {
            let c = chars[i];
            let next_digit = chars.get(i + 1).is_some_and(char::is_ascii_digit);
            if c.is_ascii_digit() {
                text.push(c);
            } else if c == ',' && next_digit && chars.get(i + 4).is_none_or(|c| !c.is_ascii_digit())
            {
                // A thousands separator: three digits follow, then no digit.
            } else if c == '.' && next_digit {
                text.push(c);
            } else {
                break;
            }
            i += 1;
        }
        out.push(text.parse().unwrap());
    }
    out
}

// Property: every pass value and setup number the harness uses for rows 0 to 3 is the number of the cell of
// docs/EXIT.md#load-test at the same place, and the stage is the cell's. Source of truth: the table, read here by a
// parser that shares no code with the harness.
#[test]
fn pass_values_match_exit_md() {
    let exit = exit_rows();
    assert_eq!(exit.len(), 8, "rows 0 to 7 of the table");
    assert_eq!(
        numbers("at least 3,858 events/s, live p95 ≤ 1.1 ×, 50%"),
        vec![3858.0, 1.1, 50.0]
    );
    for row in &ROWS {
        let (_, stage, cell) = exit
            .iter()
            .find(|(r, _, _)| *r == row.row)
            .unwrap_or_else(|| panic!("row {} in docs/EXIT.md", row.row));
        assert_eq!(stage, row.stage, "stage of row {}", row.row);
        let ours: Vec<f64> = row
            .items
            .iter()
            .map(|i| match i {
                Item::Setup(n) => *n,
                Item::Pass { exit, .. } => *exit,
            })
            .collect();
        assert_eq!(ours, numbers(cell), "row {}: {cell}", row.row);
    }
}

/// `t_<unix seconds>_<16 hex digits>`, the name rule of AGENTS.md, as `fresh_name` of the store testkit makes it: the
/// random keys of `RandomState` (new keys per process, a different hasher per call) over a counter of this process.
/// Seconds and nanoseconds alone are no rule: two tests on two threads can read the same clock.
fn fresh_name() -> String {
    static NEXT: AtomicU64 = AtomicU64::new(0);
    let unix = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap()
        .as_secs();
    let random =
        RandomState::new().hash_one((NEXT.fetch_add(1, Ordering::Relaxed), std::process::id()));
    format!("t_{unix}_{random:016x}")
}

/// The name rule of AGENTS.md, written out: `t_`, decimal seconds, `_`, 16 lowercase hex digits (64 random bits).
fn follows_name_rule(name: &str) -> bool {
    let Some((secs, random)) = name.strip_prefix("t_").and_then(|r| r.split_once('_')) else {
        return false;
    };
    !secs.is_empty()
        && secs.bytes().all(|b| b.is_ascii_digit())
        && random.len() == 16
        && random
            .bytes()
            .all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f'))
}

#[test]
fn database_names_differ() {
    // 64 threads that start together and each make 157 names: at least 10,000 names, made at the same time.
    let start = std::sync::Barrier::new(64);
    let names: Vec<String> = std::thread::scope(|s| {
        let threads: Vec<_> = (0..64)
            .map(|_| {
                s.spawn(|| {
                    start.wait();
                    (0..157).map(|_| fresh_name()).collect::<Vec<_>>()
                })
            })
            .collect();
        threads
            .into_iter()
            .flat_map(|t| t.join().unwrap())
            .collect()
    });
    assert!(names.len() >= 10_000);
    let distinct: HashSet<&String> = names.iter().collect();
    assert_eq!(
        distinct.len(),
        names.len(),
        "two threads took the same name"
    );
    for name in &names {
        assert!(follows_name_rule(name), "{name}");
    }
    // The rule itself: the old form of seconds and nanoseconds fails it, and so does a short random part.
    assert!(!follows_name_rule("t_1765000000_123456789"));
    assert!(!follows_name_rule("t_1765000000_00ff"));
    assert!(follows_name_rule("t_1765000000_0123456789abcdef"));
    // A database that TempCh creates on ClickHouse follows the rule too; TempCh and limited_container both call fresh_name.
    let db = TempCh::new();
    assert!(follows_name_rule(&db.name), "{}", db.name);
}

/// A database of its own on the ClickHouse of compose.yaml, removed at the end.
struct TempCh {
    ch: Ch,
    name: String,
}

impl TempCh {
    fn new() -> TempCh {
        let url = std::env::var("BB_TEST_CLICKHOUSE")
            .unwrap_or_else(|_| "http://bigbrotr:bigbrotr@127.0.0.1:18123".to_owned());
        let ch = Ch::parse(&url).unwrap();
        let name = fresh_name();
        ch.query(&format!("CREATE DATABASE {name}")).unwrap();
        TempCh { ch, name }
    }

    /// The `CREATE TABLE` of `table` from the migration, in this database.
    fn table(&self, table: &str) {
        let head = format!("CREATE TABLE IF NOT EXISTS {table} (");
        let code: String = RECORD_DDL
            .lines()
            .map(|l| l.split("--").next().unwrap_or(""))
            .collect::<Vec<_>>()
            .join("\n");
        let ddl = code
            .split(';')
            .find(|s| s.contains(&head))
            .unwrap_or_else(|| panic!("{table} in 0001_record.sql"));
        let ddl = ddl.replace(&head, &format!("CREATE TABLE {}.{table} (", self.name));
        self.ch.query(&ddl).unwrap();
    }
}

impl Drop for TempCh {
    fn drop(&mut self) {
        let _ = self
            .ch
            .query(&format!("DROP DATABASE IF EXISTS {}", self.name));
    }
}

const T0: u64 = 1_800_000_000_000;

fn sighting(db: &str, relay: u32, id: u8, method: &str, ms: u64) -> String {
    format!(
        "INSERT INTO {db}.sightings (created_at, id, relay, method, src, first_seen, ins, kind) \
         VALUES (1700000000, unhex('{}'), {relay}, '{method}', 0, fromUnixTimestamp64Milli({ms}), 1, 1)",
        format!("{id:02x}").repeat(32)
    )
}

// Property: row 0 counts a copy of the served log with no sighting for its relay as missing, and a sighting of a
// pair that no step served as extra, and nothing when the record holds exactly the served pairs; a served URL that
// is no relay of the registry is missing, never dropped. Source of truth: the rows planted and deleted by hand in the
// tables of the migration.
#[test]
fn row0_finds_a_missing_copy() {
    let db = TempCh::new();
    let (ch, name) = (&db.ch, db.name.as_str());
    db.table("sightings");
    db.table("relays");
    row0::create(ch, name).unwrap();
    ch.query(&format!(
        "INSERT INTO {name}.relays (id, url, network, host, norm_version, secret_path, discovered_at, \
         discovered_source) VALUES (1, 'ws://r0.replay.test:4000', 'clearnet', 1, 1, 0, now64(3), 'config'), \
         (2, 'ws://r1.replay.test:4000', 'clearnet', 1, 1, 0, now64(3), 'config')"
    ))
    .unwrap();
    let names = [
        (
            "ws://127.0.2.1:4000".to_owned(),
            "ws://r0.replay.test:4000".to_owned(),
        ),
        // Another address on the same port: the map holds the address, not only the port.
        (
            "ws://127.0.2.2:4000".to_owned(),
            "ws://r1.replay.test:4000".to_owned(),
        ),
    ];
    row0::map_relays(
        ch,
        &format!("(SELECT id, url FROM {name}.relays FINAL)"),
        name,
        &names,
    )
    .unwrap();
    // Step 1 served id 01 on both relays (live), id 02 on relay 2 (req).
    let id = |b: u8| format!("{b:02x}").repeat(32);
    let log = format!(
        "ws://127.0.2.1:4000\t{a}\tlive\t{t}\nws://127.0.2.2:4000\t{a}\tlive\t{t}\nws://127.0.2.2:4000\t{b}\treq\t{t}\n",
        a = id(1),
        b = id(2),
        t = T0 + 10
    );
    row0::load(ch, name, 1, log.as_bytes()).unwrap();
    for (relay, i, method) in [(1, 1, "live"), (2, 1, "live"), (2, 2, "req")] {
        ch.query(&sighting(name, relay, i, method, T0 + 20))
            .unwrap();
    }
    let check = || row0::check(ch, name, name, 1, T0, T0 + 60_000).unwrap();
    let whole = check();
    assert_eq!((whole.missing, whole.extra), (0, 0));
    assert_eq!(row0::summary(&[whole]), "0 missing · 0 extra over 1 step");

    // A sighting deleted by hand after the step.
    ch.query(&format!(
        "ALTER TABLE {name}.sightings DELETE WHERE relay = 2 AND id = unhex('{}') SETTINGS mutations_sync = 2",
        id(2)
    ))
    .unwrap();
    let lost = check();
    assert_eq!((lost.missing, lost.extra), (1, 0));
    assert_eq!(row0::summary(&[lost]), "1 missing · 0 extra over 1 step");

    // A planted sighting of a pair never served: id 01 on relay 1 by req is served (as live), id 03 is not.
    ch.query(&sighting(name, 1, 1, "req", T0 + 30)).unwrap();
    ch.query(&sighting(name, 1, 3, "live", T0 + 30)).unwrap();
    let planted = check();
    assert_eq!((planted.missing, planted.extra), (1, 1));
    assert_eq!(row0::summary(&[planted]), "1 missing · 1 extra over 1 step");
    // Outside the window of the step it is no extra of that step.
    assert_eq!(
        row0::check(ch, name, name, 1, T0 + 31, T0 + 60_000)
            .unwrap()
            .extra,
        0
    );

    // A copy served under a URL that no relay of the registry has.
    row0::load(
        ch,
        name,
        2,
        format!("ws://127.0.2.3:4000\t{}\tlive\t{}\n", id(4), T0).as_bytes(),
    )
    .unwrap();
    let unknown = row0::check(ch, name, name, 2, T0 + 60_000, T0 + 120_000).unwrap();
    assert_eq!((unknown.missing, unknown.extra), (1, 0));
}

// Property: a copy that was served before the step quiesced and is recorded only after the first count (it waited in
// the socket buffers of a relay whose reads collect paused) is late, not missing: row 0 counts again after each newer
// epoch and ends at 0; a copy that never arrives is still missing when the wait for an epoch ends at its limit.
// Source of truth: the served line and the sighting planted by hand, the second one only at the first newer epoch.
#[test]
fn row0_counts_a_late_copy_again() {
    let db = TempCh::new();
    let (ch, name) = (&db.ch, db.name.as_str());
    db.table("sightings");
    row0::create(ch, name).unwrap();
    ch.query(&format!(
        "INSERT INTO {name}.relay_map VALUES ('ws://127.0.2.1:4000', 1)"
    ))
    .unwrap();
    let id = |b: u8| format!("{b:02x}").repeat(32);
    let line = |step: u32, b: u8| {
        let log = format!("ws://127.0.2.1:4000\t{}\tlive\t{}\n", id(b), T0 + 10);
        row0::load(ch, name, step, log.as_bytes()).unwrap();
    };
    let rt = tokio::runtime::Builder::new_current_thread()
        .enable_time()
        .build()
        .unwrap();
    let count =
        |step: u32| move || row0::check(ch, name, name, step, T0, T0 + 60_000).map(|c| (c, ()));

    // Step 1: the copy arrives at the first newer epoch.
    line(1, 1);
    let (mut epochs, mut first) = (0, None);
    let (late, (), quiesced) = rt
        .block_on(row0::recount(
            true,
            || {
                let c = count(1)()?;
                first.get_or_insert(c.0.missing);
                Ok(c)
            },
            async || {
                epochs += 1;
                ch.query(&sighting(name, 1, 1, "live", T0 + 20_000))
                    .unwrap();
                true
            },
        ))
        .unwrap();
    assert_eq!(
        first,
        Some(1),
        "the first count runs before the copy is recorded"
    );
    assert_eq!(
        (late.missing, late.extra, quiesced, epochs),
        (0, 0, true, 1)
    );

    // Step 2: the copy never arrives; the third wait ends at its limit.
    line(2, 2);
    let mut waits = 0;
    let (lost, (), quiesced) = rt
        .block_on(row0::recount(true, count(2), async || {
            waits += 1;
            waits < 3
        }))
        .unwrap();
    assert_eq!((lost.missing, quiesced, waits), (1, false, 3));

    // A step that did not quiesce keeps its first count and waits for no epoch.
    let (once, (), _) = rt
        .block_on(row0::recount(false, count(2), async || panic!("no wait")))
        .unwrap();
    assert_eq!(once.missing, 1);
}

/// A container of its own, removed at the end.
struct TempContainer(String);

impl Drop for TempContainer {
    fn drop(&mut self) {
        let _ = std::process::Command::new("docker")
            .args(["rm", "-f", &self.0])
            .output();
    }
}

fn docker(args: &[&str]) -> String {
    let out = std::process::Command::new("docker")
        .args(args)
        .output()
        .unwrap();
    assert!(
        out.status.success(),
        "docker {args:?}: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    String::from_utf8_lossy(&out.stdout).trim().to_owned()
}

/// `oom_kill` of /proc/vmstat: the processes the kernel's OOM killer ended since boot, in every cgroup of the host.
fn host_oom_kills() -> u64 {
    let vmstat = std::fs::read_to_string("/proc/vmstat").unwrap();
    vmstat
        .lines()
        .find_map(|l| l.strip_prefix("oom_kill ")?.parse().ok())
        .unwrap()
}

/// A container of the PostgreSQL 18 image of compose.yaml with no restart policy (as in tests/load/compose.yaml) and
/// a memory limit of 32 MiB with no swap, that runs `script` in `sh`.
fn limited_container(script: &str) -> TempContainer {
    let name = fresh_name();
    TempContainer(docker(&[
        "run",
        "-d",
        "--name",
        &name,
        "--restart",
        "no",
        "--memory",
        "32m",
        "--memory-swap",
        "32m",
        "--entrypoint",
        "sh",
        "postgres:18",
        "-c",
        script,
    ]))
}

// Property: a service whose main process the OOM killer ends during a step keeps its Id and start time and loses
// its cgroup; it still counts as a memory error, also when Docker does not report OOMKilled, and also when it is
// started again after the kill; the same container running and unchanged does not count. Docker sets OOMKilled from
// an OOM event of containerd that is not ordered with the exit: `docker wait` can return before it, and containerd
// 2.2 and older can drop it when the cgroup is empty before its watcher reads memory.events (#1440). Source of truth:
// the kernel, by the exit status 137 (SIGKILL, which nothing else sends to this container) and a rise of oom_kill of
// /proc/vmstat across the step; a real container whose process reads /dev/zero as one line under 32 MiB.
#[test]
fn an_oom_killed_service_is_a_memory_error() {
    // The process waits for the file /dev/shm/go, then holds a line of /dev/zero that never ends.
    let container =
        limited_container("while [ ! -e /dev/shm/go ]; do sleep 0.05; done; exec tail /dev/zero");
    let id = container.0.as_str();
    let start = stack::inspect("collect", id).unwrap();
    assert_eq!(
        (start.status.as_str(), start.oom_killed),
        ("running", false)
    );
    assert!(
        stack::memory_errors(std::slice::from_ref(&start), std::slice::from_ref(&start)).is_empty()
    );

    // The step: the process takes memory until the kernel kills it; `docker wait` returns when it has ended.
    let kills = host_oom_kills();
    docker(&["exec", id, "touch", "/dev/shm/go"]);
    let code = docker(&["wait", id]);
    let end = stack::inspect("collect", id).unwrap();
    assert_eq!(
        (code.as_str(), host_oom_kills() > kills),
        ("137", true),
        "the kernel's OOM killer ended the process: {end:?}"
    );
    assert_eq!(
        (
            end.id.as_str(),
            end.started_at.as_str(),
            end.status.as_str()
        ),
        (start.id.as_str(), start.started_at.as_str(), "exited"),
        "the same container, not started again"
    );
    let not_reported = Container {
        oom_killed: false,
        ..end.clone()
    };
    assert_eq!(
        stack::memory_errors(std::slice::from_ref(&start), &[not_reported]),
        vec!["collect"]
    );
    assert_eq!(
        stack::memory_errors(std::slice::from_ref(&start), &[end]),
        vec!["collect"]
    );

    // Started again after the kill (#1368): the same Id and a new start. Its OOMKilled is not read: Docker clears it
    // on the start, and a late OOM event of the kill can set it again.
    docker(&["start", id]);
    let again = stack::inspect("collect", id).unwrap();
    assert_eq!(again.id, start.id);
    assert_ne!(again.started_at, start.started_at);
    assert_eq!(stack::memory_errors(&[start], &[again]), vec!["collect"]);
}

// Property: a process that ends on its own with status 137 is no OOM kill: Docker does not report OOMKilled for it.
// It is still a stopped service, so it counts as a memory error: the state of a stopped container cannot tell a
// self exit from an OOM kill whose event Docker missed (above), and the row fails rather than pass on a lost kill.
// Source of truth: a real container whose process exits with 137 and never nears its 32 MiB.
#[test]
fn a_self_exit_with_137_is_no_oom_kill_and_still_a_stop() {
    let container = limited_container("while [ ! -e /dev/shm/go ]; do sleep 0.05; done; exit 137");
    let id = container.0.as_str();
    let start = stack::inspect("collect", id).unwrap();
    docker(&["exec", id, "touch", "/dev/shm/go"]);
    assert_eq!(docker(&["wait", id]), "137");
    let end = stack::inspect("collect", id).unwrap();
    assert_eq!(
        (end.status.as_str(), end.oom_killed, end.started_at.as_str()),
        ("exited", false, start.started_at.as_str())
    );
    assert_eq!(stack::memory_errors(&[start], &[end]), vec!["collect"]);
}

/// The crash drill's checks on the record tables of the migrations (docs/spec/code.md#crash-drill).
mod crash_drill {
    use std::collections::{BTreeMap, BTreeSet};

    use bigbrotr_replay::loadtest::crash::{self, Acked, Cycle};

    use super::{T0, TempCh};

    /// Insert days: the drill's restart marked `MARKED`, not `UNMARKED`.
    const MARKED: u32 = 20_800;
    const UNMARKED: u32 = 20_801;

    fn hex(b: u8) -> String {
        format!("{b:02x}").repeat(32)
    }

    /// Event `n` of an epoch whose insert day is `ins`: its body, its `id_index` row and a live sighting on relays 1
    /// and 2 received at `ms`, each table in one INSERT per call, as one part.
    fn epoch(db: &TempCh, ins: u32, events: &[(u8, u64)]) {
        let name = &db.name;
        let (mut bodies, mut index, mut sightings) = (Vec::new(), Vec::new(), Vec::new());
        for &(n, ms) in events {
            let id = hex(n);
            bodies.push(format!(
                "(1, unhex('{pk}'), 1700000000, unhex('{id}'), unhex('{sig}'), [], '', 0, 'full', {ins})",
                pk = hex(0xaa),
                sig = "00".repeat(64)
            ));
            index.push(format!(
                "(unhex('{}'), 1700000000, 1, unhex('aaaaaaaa'))",
                &id[..16]
            ));
            for relay in [1, 2] {
                sightings.push(format!(
                    "(1700000000, unhex('{id}'), {relay}, 'live', 0, fromUnixTimestamp64Milli({ms}), {ins}, 1)"
                ));
            }
        }
        let ch = &db.ch;
        ch.query(&format!(
            "INSERT INTO {name}.events (kind, pubkey, created_at, id, sig, tags, content, content_len, level, ins) \
             VALUES {}",
            bodies.join(", ")
        ))
        .unwrap();
        ch.query(&format!(
            "INSERT INTO {name}.id_index (id8, created_at, kind, pk4) VALUES {}",
            index.join(", ")
        ))
        .unwrap();
        ch.query(&format!(
            "INSERT INTO {name}.sightings (created_at, id, relay, method, src, first_seen, ins, kind) VALUES {}",
            sightings.join(", ")
        ))
        .unwrap();
    }

    // Property: the drill finds a lost acknowledged epoch and a lost locator row. Three epochs (W at T0 + 1, 2 and
    // 3 s), each its own part; the part of epoch 2 is dropped by hand between the read before the drop and the read
    // after it: the cycle reports `1 lost`. One `id_index` row deleted on the marked day and one on an unmarked day:
    // 2 locator gaps, `1 locator gaps outside marked days`. What collect writes after the drop does not count: a live
    // row received after the last W (the start repair writes such rows), and a `req` row in the window of epoch 1
    // (the recovery after the start). Source of truth: the rows planted and removed by hand in the tables of the
    // migration; the part names come from ClickHouse's own `_part`.
    #[test]
    fn detects_a_lost_epoch() {
        let db = TempCh::new();
        for table in ["events", "sightings", "id_index"] {
            db.table(table);
        }
        let (ch, name) = (&db.ch, db.name.as_str());
        // One part per epoch until the drop: a merge would join the parts of two epochs.
        ch.query(&format!("SYSTEM STOP MERGES {name}.sightings"))
            .unwrap();
        let w = |s: i64| i64::try_from(T0).unwrap() + s * 1000;
        epoch(&db, MARKED, &[(1, T0 + 100), (2, T0 + 900)]);
        epoch(&db, MARKED, &[(3, T0 + 1500), (4, T0 + 2000)]);
        epoch(&db, UNMARKED, &[(5, T0 + 2001), (6, T0 + 2999)]);
        let logged = BTreeMap::from([(1, 6), (2, 6), (3, 6)]);
        let acked = crash::acked(&logged, &[(1, w(1)), (2, w(2)), (3, w(3))]);
        let windows = crash::windows(&acked);
        let before = crash::prints(ch, name, &windows).unwrap();
        assert_eq!(before.values().map(|p| p.0).collect::<Vec<_>>(), [4, 4, 4]);
        crash::windows_hold_epochs(&acked, &before).unwrap();

        // The drop: the part of epoch 2's sightings.
        let part = ch
            .query(&format!(
                "SELECT DISTINCT _part FROM {name}.sightings WHERE first_seen > fromUnixTimestamp64Milli({}) \
                 AND first_seen <= fromUnixTimestamp64Milli({})",
                w(1),
                w(2)
            ))
            .unwrap();
        let part = part.trim();
        assert!(!part.is_empty() && !part.contains('\n'), "one part: {part}");
        ch.query(&format!("ALTER TABLE {name}.sightings DROP PART '{part}'"))
            .unwrap();
        // What the next start of collect writes.
        ch.query(&format!(
            "INSERT INTO {name}.sightings (created_at, id, relay, method, src, first_seen, ins, kind) VALUES \
             (1700000000, unhex('{}'), 3, 'live', 0, fromUnixTimestamp64Milli({}), {UNMARKED}, 1), \
             (1700000000, unhex('{}'), 3, 'req', 0, fromUnixTimestamp64Milli({}), {UNMARKED}, 1)",
            hex(7),
            w(3) + 1,
            hex(1),
            T0 + 500
        ))
        .unwrap();
        // A second body row of event 1 on the unmarked day (a later copy at another level): its gap stays on the
        // day of its first body row, whose locator insert wrote its row.
        ch.query(&format!(
            "INSERT INTO {name}.events (kind, pubkey, created_at, id, sig, tags, content, content_len, level, ins) \
             VALUES (1, unhex('{}'), 1700000000, unhex('{}'), unhex('{}'), [], '', 0, 'lean', {UNMARKED})",
            hex(0xaa),
            hex(1),
            "00".repeat(64)
        ))
        .unwrap();
        // The locator rows that the drop took: event 1 (marked day), event 6 (unmarked).
        for n in [1, 6] {
            ch.query(&format!(
                "DELETE FROM {name}.id_index WHERE id8 = unhex('{}') SETTINGS mutations_sync = 2",
                &hex(n)[..16]
            ))
            .unwrap();
        }

        let after = crash::prints(ch, name, &windows).unwrap();
        let present = crash::present(&acked, &before, &after);
        assert_eq!(present, 2);
        let gaps = crash::gaps(ch, name, w(3)).unwrap();
        // Event 3 and 4 lost their sightings with the part, so they are no acknowledged event any more.
        assert_eq!(gaps, BTreeMap::from([(MARKED, 1), (UNMARKED, 1)]));
        let marked = BTreeSet::from([MARKED]);
        let cycle = Cycle {
            cycle: 1,
            load_s: 180,
            acked_epochs: u64::try_from(acked.len()).unwrap(),
            present_epochs: present,
            lost_unsynced_bytes: 1,
            locator_gaps: gaps.values().sum(),
            locator_gaps_outside_marked: crash::outside(&gaps, &marked),
            marked_days: marked.into_iter().collect(),
            invariants: Some(0),
            why: None,
        };
        let md = crash::render("dev-test", 1, &[cycle]);
        assert!(
            md.ends_with(
                "✗ 0 of 1 cycles · 3 acknowledged epochs · 1 lost · 1 locator gaps outside marked days · \
                 0 invariant violations\n"
            ),
            "{md}"
        );

        // The same reads with nothing dropped find nothing.
        assert_eq!(crash::present(&acked, &after, &after), 3);
        let all = BTreeSet::from([MARKED, UNMARKED]);
        assert_eq!(crash::outside(&gaps, &all), 0);
        // An epoch logged without its batch row is lost whatever its rows.
        let cut = crash::acked(&logged, &[(1, w(1)), (2, w(2))]);
        assert_eq!(
            cut.last(),
            Some(&Acked {
                epoch: 3,
                w_ms: None,
                logged_rows: Some(6)
            })
        );
        assert_eq!(crash::present(&cut, &after, &after), 2);
    }
}
