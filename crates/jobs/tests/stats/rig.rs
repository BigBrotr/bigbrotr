//! A test database as the day job finds it, and the rows of the record that a test writes with SQL.

use std::future::Future;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use bigbrotr_jobs::Error;
use bigbrotr_jobs::stats::day::{self, Report};
use bigbrotr_jobs::stats::monthly::{self, Run, Table};
use bigbrotr_jobs::stats::run::{InTurns, Job, Limits, Session};
use bigbrotr_store::Store;
use bigbrotr_store::canon::{self, Change};
use bigbrotr_store::disk::DiskFreeMin;
use bigbrotr_store::governor::{Bulk, Disk, Live, Turns};
use bigbrotr_store::locator::Locator;
use bigbrotr_store::ops::rebuild;
use bigbrotr_store::pg::rows::governor::{self, Governor};
use bigbrotr_store::testkit::TempDb;

/// The first insert day of the tests: 2026-12-09.
pub(crate) const D: i32 = 20_796;
/// The first second of that day, Unix time.
pub(crate) const T: u64 = 20_796 * DAY;
pub(crate) const DAY: u64 = 86_400;

/// A slice that holds every row of a test.
pub(crate) const ONE: u64 = 1_000_000_000;

/// The tables of the day job, in the order of docs/spec/statistics.md#day-job; not those of `core::questions`.
pub(crate) const TABLES: [&str; 31] = [
    "kind_day",
    "relay_day",
    "relay_kind_month",
    "seen_day",
    "replication",
    "coverage_month",
    "author_day",
    "active_authors",
    "relay_span",
    "author_kind",
    "coverage_span",
    "id_checks",
    "current",
    "deletion",
    "list_span",
    "write_relay_span",
    "author_relay",
    "relay_removal_month",
    "delay_first",
    "relay_lag",
    "relay_first",
    "restricted_served",
    "facet_month",
    "facet_day",
    "cited_day",
    "author_counts",
    "zap_invoice",
    "zap_month",
    "zap_signer_month",
    "relay_list_stats",
    "relay_declared",
];

/// Every working table that the steps of the day job read, and the two columns that a step asks for.
pub(crate) const WORKING: [&str; 7] = [
    "day_pairs",
    "day_events",
    "day_new",
    "day_tags",
    "day_faults",
    "facets",
    "receipt",
];

pub(crate) const A: &str = "wss://a.example";
pub(crate) const B: &str = "wss://b.example";
/// Another address of the relay `A`.
pub(crate) const ALIAS: &str = "wss://alias.example";

/// The same numbers on each run (SplitMix64).
pub(crate) struct Numbers(pub(crate) u64);

impl Numbers {
    pub(crate) fn next(&mut self) -> u64 {
        self.0 = self.0.wrapping_add(0x9e37_79b9_7f4a_7c15);
        let z = (self.0 ^ (self.0 >> 30)).wrapping_mul(0xbf58_476d_1ce4_e5b9);
        let z = (z ^ (z >> 27)).wrapping_mul(0x94d0_49bb_1331_11eb);
        z ^ (z >> 31)
    }

    pub(crate) fn below(&mut self, n: u64) -> u64 {
        self.next() % n
    }

    /// An id whose first 8 bytes are of no other event, as those of a hash.
    pub(crate) fn id(&mut self) -> String {
        (0..4).map(|_| format!("{:016x}", self.next())).collect()
    }
}

pub(crate) struct Rig {
    pub(crate) db: TempDb,
    url: String,
}

impl Rig {
    /// A migrated pair with the relays 1 (`A`), 2 (`B`), 3 (`ALIAS`, an alias of 1) and 4 (the pseudo relay of an
    /// import), each table done up to the day before `D`, and collect stopped cleanly: every day before now is closed.
    pub(crate) async fn new() -> Rig {
        let rig = Rig::over(TempDb::new().await).await;
        rig.ch(&format!(
            "INSERT INTO relays (id, url, network, host) VALUES (1, '{A}', 'clearnet', 1), (2, '{B}', 'clearnet', 2), \
             (3, '{ALIAS}', 'clearnet', 3), (4, 'import:corpus', 'import', 0)"
        ))
        .await;
        rig.ch("INSERT INTO relay_canon VALUES (3, 1, 7, now64(3), 'alias-test')")
            .await;
        rig.ch(&format!("SYSTEM RELOAD DICTIONARY {}.canon", rig.db.name()))
            .await;
        for table in TABLES.iter().chain(&["deletion_log"]) {
            rig.checkpoint(table, D - 1, "ok").await;
        }
        rig.counted_before().await;
        rig.pg("UPDATE collect_stop SET clean = true").await;
        rig
    }

    /// The arrival spread has the days up to the one before `D`, with no event, by the newest relay map.
    pub(crate) async fn counted_before(&self) {
        let none = "SELECT toDate(0), toDate(0), 0, 0, 0, 0 WHERE 0";
        self.db.counted("arrival_spread", D - 1, none).await;
    }

    /// `db` with the user of its dictionary, and with the rows that it has.
    pub(crate) async fn over(db: TempDb) -> Rig {
        let rig = Rig {
            url: db.postgres_url(),
            db,
        };
        // The dictionary logs in as this user, which an installation defines in `deploy/clickhouse/users.d`.
        rig.ch(
            "CREATE USER IF NOT EXISTS canon_loader IDENTIFIED WITH no_password HOST IP '127.0.0.1', IP '::1'",
        )
        .await;
        rig.ch(&format!(
            "GRANT SELECT ON {}.relay_canon TO canon_loader",
            rig.db.name()
        ))
        .await;
        rig
    }

    pub(crate) fn job(&self) -> Job<'_> {
        self.job_on(self.db.store())
    }

    /// No disk is that full: with no session on the collect lock the go-ahead of the job is its own.
    pub(crate) fn job_on<'s>(&'s self, store: &'s Store) -> Job<'s> {
        Job {
            store,
            postgres_url: &self.url,
            disk_free_min: DiskFreeMin::Bytes(1),
            turns: None,
        }
    }

    /// `job` as maintain has it for each job but the daily statistics.
    pub(crate) fn in_turns<'s>(&'s self, turns: &'s Turns) -> Job<'s> {
        Job {
            turns: Some(InTurns {
                of: turns,
                days: false,
            }),
            ..self.job()
        }
    }

    /// `work` beside a collect that ticks each second: a session of the test holds the collect lock, and its row gives
    /// the go-ahead. So a statement of a job reads that row, as beside a live collection; with no collect each one takes
    /// a whole tick of the governor, whose reads of the engine take most of the time of a run on a few rows. The caller
    /// boxes a job: its future is large.
    pub(crate) fn beside_collect<T>(
        &self,
        work: impl Future<Output = T>,
    ) -> impl Future<Output = T> {
        self.beside(Bulk::MayStart, work)
    }

    /// `beside_collect`, with the go-ahead `bulk` in the row.
    pub(crate) async fn beside<T>(&self, bulk: Bulk, work: impl Future<Output = T>) -> T {
        const LOCK: &str = "x'6262636f6c6c6563'::bigint";
        let (pg, connection) = tokio_postgres::connect(&self.url, tokio_postgres::NoTls)
            .await
            .unwrap();
        tokio::spawn(connection);
        let took: bool = pg
            .query_one(&format!("SELECT pg_try_advisory_lock({LOCK})"), &[])
            .await
            .unwrap()
            .get(0);
        if !took {
            // The collect of the test itself.
            return work.await;
        }
        let ticks = async {
            loop {
                let row = Governor {
                    at: SystemTime::now(),
                    credit: 0,
                    cap: 1,
                    live: Live::Reading,
                    bulk,
                    guard: Disk::None,
                    p: None,
                    m: None,
                    l: None,
                    delayed: 0,
                    rejected: 0,
                    disk_free: 1,
                    wanted: 0,
                    reason: "test".to_owned(),
                    stages: serde_json::json!({}),
                };
                governor::upsert(&pg, &row).await.unwrap();
                tokio::time::sleep(Duration::from_secs(1)).await;
            }
        };
        let out = tokio::select! {
            out = work => out,
            () = ticks => unreachable!("collect ticks on"),
        };
        // The end of the session frees it too, but some moments later.
        pg.execute(&format!("SELECT pg_advisory_unlock({LOCK})"), &[])
            .await
            .unwrap();
        out
    }

    /// The `batch` row of an epoch of `rows` rows of the live lane on the insert day `ins`: a pass is cut by these
    /// numbers; and that of an empty epoch of the bulk lane, as each lane seals one on each day.
    pub(crate) async fn epoch(&self, ins: i32, rows: i64) {
        self.pg(&format!(
            "INSERT INTO batch (epoch, writer, w, ins, rows, chain_ms) VALUES ({ins}, 'live', now(), {ins}, {rows}, 1), \
             (1000000 + {ins}, 'bulk', now(), {ins}, 0, 1)"
        ))
        .await;
    }

    /// A statement of the test itself in ClickHouse.
    pub(crate) async fn ch(&self, sql: &str) {
        if let Err(e) = self.db.clickhouse().query_raw(sql).execute().await {
            panic!("{sql}: {e}");
        }
    }

    /// A statement of the test itself in PostgreSQL.
    pub(crate) async fn pg(&self, sql: &str) {
        if let Err(e) = self.db.postgres().batch_execute(sql).await {
            panic!("{sql}: {e}");
        }
    }

    /// The rows of `sql` as text, one per line, the columns apart by one space.
    pub(crate) async fn read(&self, sql: &str) -> Vec<String> {
        let csv = self
            .db
            .clickhouse()
            .query_raw(sql)
            .fetch_bytes("TSVRaw")
            .unwrap()
            .collect()
            .await
            .unwrap_or_else(|e| panic!("{sql}: {e}"));
        let text = String::from_utf8(csv.to_vec()).unwrap();
        text.lines().map(|l| l.replace('\t', " ")).collect()
    }

    /// Loads the version `version` of the relay map: `relay` counts as `canonical`.
    pub(crate) async fn map(&self, changes: &[(u32, u32)], version: u32) {
        let changes: Vec<Change> = changes
            .iter()
            .map(|&(relay, canonical)| Change {
                relay,
                canonical,
                since_ms: 0,
            })
            .collect();
        let loaded = canon::reload(self.db.store(), &changes, "operator", 1).await;
        assert_eq!(loaded.unwrap(), version);
    }

    /// The job row that names the loaded map of the rig, which the reads of an installation have.
    pub(crate) async fn load_map(&self) {
        self.pg(
            "INSERT INTO job (name, state, checkpoint) VALUES ('canon', 'done', '{\"version\": 7, \"at_ms\": 1}')",
        )
        .await;
    }

    /// Writes the `derived` row of `table`, with the loaded map version and months that no step may change.
    pub(crate) async fn checkpoint(&self, table: &str, done: i32, state: &str) {
        self.pg(&format!(
            "INSERT INTO derived (tbl, done_ins, epoch, canon, canon_removed, kept_months, state, updated) \
             VALUES ('{table}', {done}, 3, 7, 2, '{{202401}}', '{state}', now()) \
             ON CONFLICT (tbl) DO UPDATE SET done_ins = EXCLUDED.done_ins, state = EXCLUDED.state"
        ))
        .await;
    }

    /// Each table with its `done_ins` and its `state`, in the order of `TABLES`; not the log that the end of a day writes, and
    /// not the tables of `core::questions`.
    pub(crate) async fn checkpoints(&self) -> Vec<(String, i32, String)> {
        let rows = self
            .db
            .postgres()
            .query(
                "SELECT tbl, done_ins, state FROM derived WHERE tbl NOT IN ('deletion_log', 'arrival_spread') \
                 ORDER BY array_position($1::text[], tbl)",
                &[&TABLES.as_slice()],
            )
            .await
            .unwrap();
        rows.iter()
            .map(|r| (r.get(0), r.get(1), r.get(2)))
            .collect()
    }

    /// Runs the job at 00:15 UTC after the insert day `day`, within `limits`, until no day waits or a step fails;
    /// returns what all the runs did. A run works on a day, or writes a row of `deletion_log` or those of
    /// `headline_log`, exactly when `day::due` says so.
    pub(crate) async fn run_k(&self, day: i32, limits: impl Into<Limits>) -> Report {
        let limits = limits.into();
        let mut all = Report::default();
        let logs = async || -> (i32, String, Vec<String>) {
            let sql = "SELECT coalesce((SELECT 1000 * done_ins + epoch FROM derived WHERE tbl = 'deletion_log'), 0), \
                       coalesce((SELECT checkpoint::text FROM job WHERE name = 'headline'), '')";
            let row = self.db.postgres().query_one(sql, &[]).await.unwrap();
            let counted = "SELECT table, max(at) FROM counted GROUP BY table ORDER BY table";
            (row.get(0), row.get(1), self.read(counted).await)
        };
        loop {
            let before = logs().await;
            let due = day::due(self.job(), after(day)).await.unwrap();
            let run = Box::pin(day::run(self.job(), after(day), limits));
            let report = self.beside_collect(run).await.unwrap();
            let report = report.unwrap_or_else(|| panic!("another run holds the working tables"));
            let worked = !report.days.is_empty() || !report.failed.is_empty();
            assert_eq!(due, worked || logs().await != before);
            all.closed = report.closed;
            all.days.extend(report.days);
            all.failed.extend(report.failed);
            if !report.waits || !all.failed.is_empty() {
                return all;
            }
        }
    }

    /// Runs the job up to the insert day `day`, and no step of it fails.
    pub(crate) async fn run(&self, day: i32) -> Report {
        let report = self.run_k(day, ONE).await;
        assert!(report.failed.is_empty(), "{:?}", report.failed);
        report
    }

    /// The rebuild of `id_index` that a prune asks for: `deletion_log` waits for it.
    pub(crate) async fn locate(&self) {
        let free = DiskFreeMin::Bytes(0);
        rebuild::run(self.db.store(), Locator::IdIndex, free, &mut |_| {})
            .await
            .unwrap();
    }

    /// Writes `events` with their sightings, as one epoch: one insert per table.
    pub(crate) async fn write(&self, events: &[Ev]) {
        let bodies: Vec<String> = events.iter().map(Ev::body).collect();
        self.ch(&format!(
            "INSERT INTO events (kind, pubkey, created_at, id, tags, content, content_len, level, ins) VALUES {}",
            bodies.join(", ")
        ))
        .await;
        let sightings: Vec<String> = events.iter().flat_map(Ev::sightings).collect();
        if !sightings.is_empty() {
            self.ch(&format!(
                "INSERT INTO sightings (created_at, id, relay, method, src, first_seen, ins, kind) VALUES {}",
                sightings.join(", ")
            ))
            .await;
        }
    }
}

/// Runs `month` of `table` alone, with slices of `k` events. `None`: another session holds the table.
pub(crate) async fn month(
    job: Job<'_>,
    session: &Session,
    table: Table,
    month: u32,
    k: u64,
) -> Result<Option<Run>, Error> {
    let ran = monthly::run(job, session, &[table], month, k).await?;
    if let Some((_, error)) = ran.failed.into_iter().next() {
        return Err(error);
    }
    Ok(ran.done.first().map(|&(_, run)| run))
}

/// 00:15 UTC on the day after the insert day `day`.
pub(crate) fn after(day: i32) -> SystemTime {
    UNIX_EPOCH + Duration::from_secs((u64::try_from(day).unwrap() + 1) * DAY + 900)
}

/// 32 bytes in hex: the first byte is `first`, the others are the number `n`.
pub(crate) fn hex32(first: u8, n: u64) -> String {
    format!("{first:02x}{n:062x}")
}

/// A sighting of an event.
#[derive(Clone, Copy, Debug)]
pub(crate) struct Seen {
    pub(crate) relay: u32,
    pub(crate) method: &'static str,
    pub(crate) src: u16,
    /// Unix seconds.
    pub(crate) at: u64,
    pub(crate) ins: i32,
}

/// An event of the record with its sightings.
#[derive(Clone, Debug)]
pub(crate) struct Ev {
    pub(crate) kind: u16,
    pub(crate) author: String,
    pub(crate) at: u64,
    pub(crate) id: String,
    pub(crate) tags: Vec<Vec<String>>,
    /// The bytes of its content.
    pub(crate) content: u32,
    /// Its content as stored; empty unless the test is about it.
    pub(crate) text: String,
    pub(crate) level: &'static str,
    pub(crate) ins: i32,
    pub(crate) seen: Vec<Seen>,
}

impl Ev {
    /// An event at `full` that relay 1 served live on the insert day `ins`, at the second `at` or, for a later day, at
    /// noon of it.
    pub(crate) fn new(kind: u16, author: &str, at: u64, id: &str, ins: i32) -> Ev {
        let day = u64::try_from(ins).unwrap() * DAY;
        let arrived = if (day..day + DAY).contains(&at) {
            at
        } else {
            day + DAY / 2
        };
        Ev {
            kind,
            author: author.to_owned(),
            at,
            id: id.to_owned(),
            tags: Vec::new(),
            content: 1,
            text: String::new(),
            level: "full",
            ins,
            seen: vec![Seen {
                relay: 1,
                method: "live",
                src: 0,
                at: arrived,
                ins,
            }],
        }
    }

    pub(crate) fn tag(mut self, tag: &[&str]) -> Ev {
        self.tags.push(tag.iter().map(|&t| t.to_owned()).collect());
        self
    }

    pub(crate) fn content(mut self, bytes: u32) -> Ev {
        self.content = bytes;
        self
    }

    /// The content itself, and its bytes.
    pub(crate) fn text(mut self, text: &str) -> Ev {
        self.text = text.to_owned();
        self.content = u32::try_from(text.len()).unwrap();
        self
    }

    pub(crate) fn level(mut self, level: &'static str) -> Ev {
        self.level = level;
        self
    }

    /// One more sighting.
    pub(crate) fn seen(mut self, relay: u32, method: &'static str, at: u64, ins: i32) -> Ev {
        let src = u16::from(method == "import");
        self.seen.push(Seen {
            relay,
            method,
            src,
            at,
            ins,
        });
        self
    }

    /// The first sighting comes at the second `at`.
    pub(crate) fn arrives(mut self, at: u64) -> Ev {
        self.seen[0].at = at;
        self
    }

    /// No sighting at all, as with provenance `off`.
    pub(crate) fn unseen(mut self) -> Ev {
        self.seen.clear();
        self
    }

    fn body(&self) -> String {
        let tags: Vec<String> = self
            .tags
            .iter()
            .map(|tag| {
                let values: Vec<String> = tag.iter().map(|v| quote(v)).collect();
                format!("[{}]", values.join(", "))
            })
            .collect();
        format!(
            "({}, unhex('{}'), {}, unhex('{}'), [{}], {}, {}, '{}', {})",
            self.kind,
            self.author,
            self.at,
            self.id,
            tags.join(", "),
            quote(&self.text),
            self.content,
            self.level,
            self.ins
        )
    }

    fn sightings(&self) -> Vec<String> {
        self.seen
            .iter()
            .map(|s| {
                format!(
                    "({}, unhex('{}'), {}, '{}', {}, toDateTime64({}, 3, 'UTC'), {}, {})",
                    self.at, self.id, s.relay, s.method, s.src, s.at, s.ins, self.kind
                )
            })
            .collect()
    }
}

fn quote(s: &str) -> String {
    format!("'{}'", s.replace('\\', "\\\\").replace('\'', "\\'"))
}
