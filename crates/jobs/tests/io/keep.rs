//! `keep` (docs/spec/config.md#keep) on a record of six whole months, 2026-01 to 2026-06, by a clock of the test. What
//! must be left is counted here: the events that the test planted in each month, and the bytes that SQL of the test
//! reads from `system.parts`.

use std::collections::{BTreeMap, BTreeSet};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use bigbrotr_core::permit::{Pool, PoolKind};
use bigbrotr_core::session::Status;
use bigbrotr_core::url::canonical;
use bigbrotr_core::verify::{Admitted, admit};
use bigbrotr_core::{Access, Event, Kind, KindPolicy, Level, Method, Received, RelayId, SessionId};
use bigbrotr_jobs::io::export::ExportCmd;
use bigbrotr_jobs::io::folder::Manifest;
use bigbrotr_jobs::io::keep::{self, Done, Keep, Limit, Plan, Removal, Round, Stays};
use bigbrotr_jobs::stats::monthly;
use bigbrotr_jobs::stats::run::{Job, Session};
use bigbrotr_replay::fixtures::{keys, signed, synthetic_at};
use bigbrotr_store::dedupe::fallback::{Key, resolve};
use bigbrotr_store::dedupe::{Recent, Seen};
use bigbrotr_store::disk::DiskFreeMin;
use bigbrotr_store::governor::{self as go, Bulk};
use bigbrotr_store::migrations::Target;
use bigbrotr_store::ops::compact::snapshot;
use bigbrotr_store::ops::doctor::{self, DoctorDoc};
use bigbrotr_store::ops::prune::statistics::{self, By};
use bigbrotr_store::ops::prune::{self, Month};
use bigbrotr_store::ops::{Hooks, LOCATORS, OpsReport, rebuild};
use bigbrotr_store::testkit::{self, TempDb};
use bigbrotr_store::writer::{SessionMethod, SessionRow};

use crate::fixture::{CUT, Dir, close_day, command, export, export_beside, governor};

/// The first second of each month, by `date -u -d 2026-01-01 +%s` and so on.
const MONTHS: [(&str, u64); 6] = [
    ("202601", 1_767_225_600),
    ("202602", 1_769_904_000),
    ("202603", 1_772_323_200),
    ("202604", 1_775_001_600),
    ("202605", 1_777_593_600),
    ("202606", 1_780_272_000),
];
/// 2026-07-01 00:00:00 UTC, the first second after the six months.
const JULY: u64 = 1_782_864_000;
const DAY: u64 = 86_400;
/// The events of each month: enough that a month is larger than all that the rounds themselves write.
const EVENTS: usize = 120;
/// The day of the epoch that writes the record, 2026-12-09.
const SEAL_MS: i64 = 1_796_860_799_900;
const W_MS: i64 = SEAL_MS - 300_000;
/// 2100-01-01, after every row of a test.
const LATER_MS: i64 = 4_102_444_800_000;

/// The row of `table` in `derived`: `done_ins`, `epoch`, `canon`, `rolled` and `state` in SQL.
async fn built(db: &TempDb, table: &str, row: &str) {
    let sql = format!(
        "INSERT INTO derived (tbl, done_ins, epoch, canon, rolled, state, updated) VALUES ('{table}', {row}, now()) \
         ON CONFLICT (tbl) DO UPDATE SET done_ins = EXCLUDED.done_ins, state = EXCLUDED.state"
    );
    db.postgres().batch_execute(&sql).await.unwrap();
}

struct Rig {
    db: TempDb,
    url: String,
    /// Every event of the record, with the partition that it is in.
    events: Vec<(&'static str, Event)>,
    relays: Vec<RelayId>,
    epochs: u64,
}

impl Rig {
    async fn new() -> Rig {
        Rig::of(EVENTS).await
    }

    /// `n` events in each month, the first one at its first second and the last one at its last, and one in each
    /// overflow partition, at 2019-12-31 23:59:59 and 2040-01-01 00:00:00. Relay 0 served each of them; a closed `req`
    /// session of each relay covers them all, so relay 1 did not hold them. Two samples were asked in each month.
    async fn of(n: usize) -> Rig {
        let db = TempDb::with_views().await;
        let url = db.postgres_url();
        for table in statistics::TABLES {
            built(&db, table.table, "20795, 1, 0, 0, 'ok'").await;
        }
        // The reads of presence need the user of the dictionary.
        for sql in [
            "CREATE USER IF NOT EXISTS canon_loader IDENTIFIED WITH no_password HOST IP '127.0.0.1', IP '::1'"
                .to_owned(),
            format!("GRANT SELECT ON {}.relay_canon TO canon_loader", db.name()),
        ] {
            db.clickhouse().query(&sql).execute().await.unwrap();
        }
        let mut events = vec![
            ("0", synthetic_at(1, 1_577_836_799).remove(0)),
            ("1", synthetic_at(1, 2_208_988_800).remove(0)),
        ];
        let ends = MONTHS.iter().skip(1).map(|m| m.1).chain([JULY]);
        for ((name, start), end) in MONTHS.into_iter().zip(ends) {
            events.extend(synthetic_at(1, start).into_iter().map(|e| (name, e)));
            let within = synthetic_at(n - 2, start + DAY);
            events.extend(within.into_iter().map(|e| (name, e)));
            events.extend(synthetic_at(1, end - 1).into_iter().map(|e| (name, e)));
        }
        let mut relays = Vec::new();
        for i in 0..2 {
            let url = canonical(&format!("wss://relay{i}.example.com")).unwrap();
            relays.push(db.store().relay_id(&url, "operator").await.unwrap());
        }
        let mut writer = db.writer().await;
        let mut epoch = testkit::epoch(1);
        for (_, e) in &events {
            epoch.push(copy(e, relays[0]), Seen::New);
        }
        let mut ids = writer.session_ids();
        for &relay in &relays {
            epoch.push_session(SessionRow {
                id: ids.next().await.unwrap(),
                relay,
                access: Access::Anon,
                method: SessionMethod::Req,
                filter: "{}".to_owned(),
                t_from: 0,
                t_to: 2_300_000_000,
                started_ms: W_MS - 60_000,
                ended_ms: W_MS,
                found: 0,
                missing: 0,
                remote_ids: 0,
                bytes: 0,
                messages: 0,
                pages: 1,
                rejected: Vec::new(),
                unserved: Vec::new(),
                tls: true,
                status: Status::Ok,
                compared: 0,
                missing_known: 0,
            });
        }
        testkit::seal(&mut epoch, SEAL_MS, W_MS);
        writer.commit(&epoch).await.unwrap();
        let rig = Rig {
            db,
            url,
            events,
            relays,
            epochs: 1,
        };
        for (_, start) in MONTHS {
            rig.ch(&format!(
                "INSERT INTO samples (relay, session, id, created_at, kind, claim, outcome, asked_at, ins) \
                 SELECT 1, number + 1, unhex(repeat('ab', 32)), 1700000000, 1, 'known', 'served', \
                        toDateTime64({start} + number * 86400, 3, 'UTC'), 20796 FROM numbers(2)"
            ))
            .await;
        }
        rig.audited().await;
        rig
    }

    /// An audit found each event of the record gone from relay 1: one transition of each, the same one at every call.
    async fn audited(&self) {
        self.ch(&format!(
            "INSERT INTO transitions (created_at, id, relay, at, state, session) \
             SELECT created_at, id, {}, fromUnixTimestamp64Milli({W_MS}), 'gone', 2 FROM events FINAL",
            self.relays[1].0
        ))
        .await;
    }

    /// An epoch sealed at `seal_ms` with `events` of the month `name`, which relay 0 served.
    async fn arrive(&mut self, name: &'static str, events: Vec<Event>, seal_ms: i64) {
        self.epochs += 1;
        let mut epoch = testkit::epoch(self.epochs);
        for e in events {
            epoch.push(copy(&e, self.relays[0]), Seen::New);
            self.events.push((name, e));
        }
        testkit::seal(&mut epoch, seal_ms, W_MS);
        self.db.writer().await.commit(&epoch).await.unwrap();
        self.audited().await;
    }

    /// Merges every table and takes out its parts with no row, so that nothing that the engine does later changes the
    /// bytes between a read of the test and a round. A removal of a partition can leave such a part; the engine takes it
    /// out within a minute, and at once with the next removal from that table, also of a partition that is not there.
    async fn merged(&self) {
        const EMPTY: &str = "SELECT DISTINCT table FROM system.parts \
                             WHERE active AND database = currentDatabase() AND rows = 0";
        let tables = "SELECT name FROM system.tables WHERE database = currentDatabase() AND engine LIKE '%MergeTree'";
        for table in self.names(tables).await {
            self.ch(&format!("OPTIMIZE TABLE `{table}` FINAL")).await;
        }
        let mut empty = self.names(EMPTY).await;
        while !empty.is_empty() {
            for table in empty {
                self.ch(&format!("ALTER TABLE `{table}` DROP PARTITION ID 'none'"))
                    .await;
            }
            empty = self.names(EMPTY).await;
        }
    }

    async fn names(&self, sql: &str) -> Vec<String> {
        let ch = self.db.clickhouse();
        ch.query(sql).fetch_all().await.unwrap()
    }

    /// Builds the four locators again, as maintain does for the rows that a removal queues, and merges.
    async fn rebuilt(&self) {
        for locator in LOCATORS {
            let free = DiskFreeMin::Bytes(1);
            rebuild::run(self.db.store(), locator, free, &mut |_| {})
                .await
                .unwrap();
        }
        self.merged().await;
    }

    /// The bytes and the rows of each locator, and the rows of `events` in the months `names`.
    async fn locators(&self, names: &[&str]) -> (Vec<(u64, u64)>, u64) {
        let mut held = Vec::new();
        for locator in LOCATORS {
            let of = format!(
                "FROM system.parts WHERE active AND database = currentDatabase() AND table = '{}'",
                locator.as_str()
            );
            let bytes = self
                .number(&format!("SELECT sum(bytes_on_disk) {of}"))
                .await;
            held.push((bytes, self.number(&format!("SELECT sum(rows) {of}")).await));
        }
        let names = names.join("', '");
        let events = format!(
            "SELECT sum(rows) FROM system.parts WHERE active AND database = currentDatabase() AND table = 'events' \
             AND partition_id IN ('{names}')"
        );
        (held, self.number(&events).await)
    }

    /// Takes the months `names` out of the record, with no trace of a prune.
    async fn drop(&self, names: &[&str]) {
        for table in ["events", "sightings", "transitions", "samples"] {
            for name in names {
                self.ch(&format!("ALTER TABLE {table} DROP PARTITION {name}"))
                    .await;
            }
        }
    }

    /// No disk is that full, and no collect runs: the go-ahead is the tick of the job itself.
    fn job(&self) -> Job<'_> {
        Job {
            store: self.db.store(),
            postgres_url: &self.url,
            disk_free_min: DiskFreeMin::Bytes(1),
            turns: None,
        }
    }

    async fn ch(&self, sql: &str) {
        if let Err(e) = self.db.clickhouse().query(sql).execute().await {
            panic!("{sql}: {e}");
        }
    }

    async fn number(&self, sql: &str) -> u64 {
        match self.db.clickhouse().query(sql).fetch_one().await {
            Ok(n) => n,
            Err(e) => panic!("{sql}: {e}"),
        }
    }

    async fn plan(&self, keep: &Keep, now: u64) -> Plan {
        keep::plan(self.job(), keep, at(now)).await.unwrap()
    }

    async fn round(&self, keep: &Keep, now: u64) -> Done {
        done(self.job(), keep, now).await
    }

    /// The round at `now` removes nothing.
    async fn quiet(&self, keep: &Keep, now: u64) -> Plan {
        let before = self.partitions().await;
        let round = self.round(keep, now).await;
        assert_eq!((round.finished, round.removed), (vec![], None));
        assert_eq!(self.partitions().await, before);
        round.plan
    }

    /// The round at `now` waits for the statistics tables `tables`.
    async fn waits(&self, keep: &Keep, now: u64, tables: &[&'static str]) {
        let round = keep::round(self.job(), keep, at(now)).await.unwrap();
        assert_eq!(round, Round::Waits(tables.to_vec()));
    }

    /// The round at `now` removes the month `name`, `YYYY-MM`.
    async fn removes(&self, keep: &Keep, now: u64, name: &str) -> Plan {
        let round = self.round(keep, now).await;
        let (month, kept) = round.removed.unwrap();
        assert_eq!(month.to_string(), name);
        assert!(kept.id.is_some() && kept.rows > 0 && kept.bytes > 0);
        round.plan
    }

    /// The partitions of each table that a month removal takes from.
    async fn partitions(&self) -> BTreeSet<(String, String)> {
        let rows: Vec<(String, String)> = self
            .db
            .clickhouse()
            .query(
                "SELECT DISTINCT table, partition_id FROM system.parts WHERE active AND database = currentDatabase() \
                 AND table IN ('events', 'sightings', 'transitions', 'samples')",
            )
            .fetch_all()
            .await
            .unwrap();
        rows.into_iter().collect()
    }

    /// The record holds the planted events of every partition but `gone`, each with its sighting, and the samples of
    /// every month but `gone`; nothing else.
    async fn holds_all_but(&self, gone: &[&str]) {
        let kept = |name: &str| !gone.contains(&name);
        let want: BTreeSet<String> = self
            .events
            .iter()
            .filter(|(name, _)| kept(name))
            .map(|(_, e)| hex::encode(e.id.0))
            .collect();
        for table in ["events", "sightings", "transitions"] {
            let ids: Vec<String> = self
                .db
                .clickhouse()
                .query(&format!("SELECT lower(hex(id)) FROM {table} FINAL"))
                .fetch_all()
                .await
                .unwrap();
            assert_eq!(ids.len(), want.len(), "{table}");
            assert_eq!(ids.into_iter().collect::<BTreeSet<_>>(), want, "{table}");
        }
        let samples: Vec<(u32, u64)> = self
            .db
            .clickhouse()
            .query("SELECT toYYYYMM(asked_at) AS m, count() FROM samples GROUP BY m ORDER BY m")
            .fetch_all()
            .await
            .unwrap();
        let want: Vec<(u32, u64)> = MONTHS
            .iter()
            .filter(|(name, _)| kept(name))
            .map(|(name, _)| (name.parse().unwrap(), 2))
            .collect();
        assert_eq!(samples, want);
    }

    /// The bytes on disk of all ClickHouse data that stays: not those of a working table, which hold one run
    /// (docs/spec/statistics.md#working-new).
    async fn bytes(&self) -> u64 {
        self.number(
            "SELECT sum(bytes_on_disk) FROM system.parts WHERE active AND database = currentDatabase() \
             AND NOT match(table, '^(day_(bodies|pairs|events|new|tags|faults)|list_versions|month_(bodies|events)|\
                                     author_month_work|holder_groups|absence_pairs|\
                                     rank_(seeds|targets|follows|nodes|scores))$')",
        )
        .await
    }

    /// The bytes of the months `names` in the tables that a month removal takes from.
    async fn bytes_of(&self, names: &[&str]) -> u64 {
        self.number(&format!(
            "SELECT sum(bytes_on_disk) FROM system.parts WHERE active AND database = currentDatabase() \
             AND table IN ('events', 'sightings', 'transitions', 'samples') AND partition_id IN ('{}')",
            names.join("', '")
        ))
        .await
    }

    /// The job rows `keep`, oldest first: the state and the `args`.
    async fn rows(&self) -> Vec<(String, serde_json::Value)> {
        let rows = self
            .db
            .postgres()
            .query(
                "SELECT state, args::text FROM job WHERE name = 'keep' ORDER BY id",
                &[],
            )
            .await
            .unwrap();
        rows.iter()
            .map(|r| (r.get(0), serde_json::from_str(r.get(1)).unwrap()))
            .collect()
    }

    /// The announced month, its time in seconds and the value of the key.
    async fn announced(&self) -> Option<(String, u64, String)> {
        let rows = self.rows().await;
        let mut queued = rows.iter().filter(|(state, _)| state == "queued");
        let args = queued.next()?.1.clone();
        assert!(queued.next().is_none());
        assert_eq!(args.as_object().unwrap().len(), 3, "{args}");
        let at_ms = args["at_ms"].as_u64().unwrap();
        assert_eq!(at_ms % 1_000, 0);
        Some((
            args["month"].as_str().unwrap().to_owned(),
            at_ms / 1_000,
            args["keep"].as_str().unwrap().to_owned(),
        ))
    }

    /// The rows of `prune_log` after the merge: what, arg, state.
    async fn log(&self) -> Vec<(String, String, String)> {
        self.db
            .clickhouse()
            .query("SELECT toString(what), arg, toString(state) FROM prune_log FINAL ORDER BY id")
            .fetch_all()
            .await
            .unwrap()
    }

    /// The rows and the sum of the row hashes of every table that a month removal does not name: the statistics
    /// tables, `sessions`, `checks` and the others.
    async fn others(&self) -> BTreeMap<String, (u64, u64)> {
        let ch = self.db.clickhouse();
        let tables: Vec<String> = ch
            .query(
                "SELECT name FROM system.tables WHERE database = currentDatabase() AND engine LIKE '%MergeTree' \
                 AND name NOT IN ('events', 'sightings', 'transitions', 'samples', 'prune_log', 'prune_keys', \
                                  'id_index', 'tags', 'by_time', 'by_author')",
            )
            .fetch_all()
            .await
            .unwrap();
        let mut out = BTreeMap::new();
        for table in tables {
            let rows = ch
                .query(&format!(
                    "SELECT count(), sum(cityHash64(toString(tuple(*)))) FROM `{table}`"
                ))
                .fetch_one()
                .await
                .unwrap();
            out.insert(table, rows);
        }
        out
    }

    /// Three rows with fixed random values in each table of `others` that is empty. `gone` of `list_span` is the mark of a
    /// deleted row, which the engine takes as 0 or 1 alone.
    async fn fill_others(&self) {
        for (table, (rows, _)) in self.others().await {
            if rows == 0 {
                self.fill(&table, 3).await;
            }
        }
    }

    /// `rows` rows with fixed random values in `table`.
    async fn fill(&self, table: &str, rows: u64) {
        let columns: String = self
            .db
            .clickhouse()
            .query(
                "SELECT arrayStringConcat(groupArray(concat('`', name, '` ', if(name = 'gone', 'Bool', type))), ', ') \
                 FROM system.columns \
                 WHERE database = currentDatabase() AND table = ? AND default_kind NOT IN ('MATERIALIZED', 'ALIAS')",
            )
            .bind(table)
            .fetch_one()
            .await
            .unwrap();
        let columns = columns.replace('\'', "\\'");
        self.ch(&format!(
            "INSERT INTO `{table}` SELECT * FROM generateRandom('{columns}', 1991, 8, 2) LIMIT {rows}"
        ))
        .await;
    }

    /// The answer of each relay for `e`, from `bb.presence_of`: the relay that served it, then the relay whose session
    /// covered it.
    async fn presence(&self, e: &Event) -> Vec<(String, String)> {
        let target = Target {
            database: self.db.name().to_owned(),
            reads_threads: 1,
        };
        self.db
            .clickhouse_as(&self.db.reader().await)
            .query(&target.statement(&format!(
                "SELECT presence, ifNull(reason, '') FROM bb.presence_of(id = '{}', at = {LATER_MS}) ORDER BY relay",
                hex::encode(e.id.0)
            )))
            .fetch_all()
            .await
            .unwrap()
    }

    /// The first event of the month `name`.
    fn event(&self, name: &str) -> &Event {
        &self.events.iter().find(|(n, _)| *n == name).unwrap().1
    }

    /// `doctor --full` after a clean stop of collect: no pass has checked the closed days here.
    async fn doctor(&self) -> DoctorDoc {
        self.db
            .postgres()
            .execute("UPDATE collect_stop SET clean = true", &[])
            .await
            .unwrap();
        let args = doctor::Args {
            full: true,
            ..doctor::Args::waiting(Duration::ZERO)
        };
        doctor::run_with(self.db.store(), args).await.unwrap()
    }

    /// `doctor` exits 0: no orphan row, no lost part.
    async fn healthy(&self) {
        let doc = self.doctor().await;
        let code = OpsReport::Doctor(Box::new(doc.clone())).exit_code();
        assert_eq!(code, 0, "{doc:?}");
    }
}

/// The round of `job` at `now`, which neither waits nor meets another one.
async fn done(job: Job<'_>, keep: &Keep, now: u64) -> Done {
    // Boxed: it is part of the future of a test, which another helper takes by value.
    match Box::pin(keep::round(job, keep, at(now))).await.unwrap() {
        Round::Done(done) => done,
        other => panic!("{other:?}"),
    }
}

fn at(s: u64) -> SystemTime {
    UNIX_EPOCH + Duration::from_secs(s)
}

fn months(n: u32) -> Keep {
    Keep {
        written: format!("{n} months"),
        limit: Limit::Months(n),
    }
}

fn size(bytes: u64) -> Keep {
    Keep {
        written: format!("{bytes}B"),
        limit: Limit::Size(bytes),
    }
}

fn off() -> Keep {
    Keep {
        written: "off".to_owned(),
        limit: Limit::Off,
    }
}

fn month(text: &str) -> Month {
    Month::parse(text).unwrap()
}

fn removal(name: &str, at: u64) -> Option<Removal> {
    Some(Removal {
        month: month(name),
        at_ms: i64::try_from(at * 1_000).unwrap(),
    })
}

fn announced(name: &str, at: u64, keep: &Keep) -> Option<(String, u64, String)> {
    Some((name.to_owned(), at, keep.written.clone()))
}

fn pair(a: &str, b: &str) -> (String, String) {
    (a.to_owned(), b.to_owned())
}

/// The copy of `e` that `relay` served, as collect admits it.
fn copy(e: &Event, relay: RelayId) -> Admitted {
    let raw = e.to_json();
    let len = u64::try_from(raw.len()).unwrap();
    let received = Received {
        relay,
        session: SessionId(1),
        method: Method::Req,
        access: bigbrotr_core::Access::Anon,
        raw: raw.into(),
        recv_ms: W_MS - 1_000,
        permit: Pool::new(len, 0, 0).try_take(PoolKind::Live, len).unwrap(),
    };
    admit(&received, &KindPolicy::all(Level::Full), 1 << 20, |_| None).unwrap()
}

// Property (docs/spec/config.md#keep): with `keep = "4 months"` just after six whole months, two rounds remove the two
// oldest, one each, and a third removes none; the first second that a month is older than the duration is the first
// second of a month in UTC. With a size below all ClickHouse data and above that data without the oldest month, one
// round removes the oldest month and the next one none. After each case the record holds the planted events of every
// other month, at both ends of the month, and of the two overflow partitions; each other table, the statistics,
// `sessions` and `checks` among them, has the rows of before; presence answers `unknown`, `removed` for the removed
// months, on the relay that served the event and on the relay whose session covered it; and `doctor` finds no lost part
// after the snapshot of the parts. Source of truth: the events planted here by month, the sizes that SQL of the test
// reads from `system.parts`, and the month starts of `date -u`.
#[tokio::test]
async fn keep_removes_whole_months() {
    let rig = Rig::new().await;
    rig.fill_others().await;
    let others = rig.others().await;
    assert!(others.contains_key("relay_day") && others.contains_key("checks"));
    assert!(others.values().all(|(rows, _)| *rows > 0));
    assert!(snapshot(rig.db.store()).await.unwrap() > 0);
    let served = [pair("served", ""), pair("absent", "")];
    let gone = [pair("unknown", "removed"), pair("unknown", "removed")];
    assert_eq!(rig.presence(rig.event("202601")).await, served);

    let keep = months(4);
    let last_of_june = rig.plan(&keep, JULY - 1).await;
    assert_eq!(last_of_june.first_kept, Some(month("2026-02")));
    let plan = rig.quiet(&keep, JULY).await;
    assert_eq!(plan.first_kept, Some(month("2026-03")));
    assert_eq!(plan.next, removal("2026-01", JULY + DAY));
    let plan = rig.removes(&keep, JULY + DAY, "2026-01").await;
    rig.holds_all_but(&["202601"]).await;
    assert_eq!(plan.next, removal("2026-02", JULY + 2 * DAY));
    let plan = rig.removes(&keep, JULY + 2 * DAY, "2026-02").await;
    rig.holds_all_but(&["202601", "202602"]).await;
    // March goes a day after July has ended: 2026-08-02.
    assert!(!plan.asked);
    assert_eq!(plan.next, removal("2026-03", JULY + 32 * DAY));
    assert_eq!(rig.quiet(&keep, JULY + 3 * DAY).await, plan);
    assert_eq!(rig.announced().await, None);
    assert_eq!(rig.others().await, others);
    let done = |arg: &str| ("keep".to_owned(), arg.to_owned(), "done".to_owned());
    assert_eq!(rig.log().await, [done("[202601]"), done("[202602]")]);
    for name in ["202601", "202602"] {
        assert_eq!(rig.presence(rig.event(name)).await, gone, "{name}");
    }
    assert_eq!(rig.presence(rig.event("202603")).await, served);
    // Its exit code says nothing here: the random rows hold ids that no sequence gave.
    assert_eq!(rig.doctor().await.parts.unwrap().uncovered, 0);

    let rig = Rig::new().await;
    rig.fill_others().await;
    let others = rig.others().await;
    let keep = size(rig.bytes().await - rig.bytes_of(&["202601"]).await / 2);
    let plan = rig.quiet(&keep, JULY).await;
    assert_eq!(plan.first_kept, Some(month("2026-02")));
    assert_eq!(
        rig.announced().await,
        announced("2026-01", JULY + DAY, &keep)
    );
    let plan = rig.removes(&keep, JULY + DAY, "2026-01").await;
    assert_eq!(
        (plan.asked, plan.next, plan.newest_bytes),
        (false, None, None)
    );
    rig.quiet(&keep, JULY + 2 * DAY).await;
    rig.holds_all_but(&["202601"]).await;
    assert_eq!(rig.others().await, others);
    assert_eq!(rig.presence(rig.event("202601")).await, gone);
    assert_eq!(rig.presence(rig.event("202602")).await, served);

    // The first removal does not free enough: one month a round, each one announced for its 24 h.
    rig.rebuilt().await;
    let keep = size(rig.bytes().await - rig.bytes_of(&["202602", "202603"]).await * 3 / 4);
    let plan = rig.quiet(&keep, JULY + 3 * DAY).await;
    assert_eq!(plan.first_kept, Some(month("2026-04")));
    rig.removes(&keep, JULY + 4 * DAY, "2026-02").await;
    assert_eq!(
        rig.announced().await,
        announced("2026-03", JULY + 5 * DAY, &keep)
    );
    rig.quiet(&keep, JULY + 5 * DAY - 1).await;
    rig.removes(&keep, JULY + 5 * DAY, "2026-03").await;
    rig.quiet(&keep, JULY + 6 * DAY).await;
    rig.holds_all_but(&["202601", "202602", "202603"]).await;
}

// Property: a round that finds a month to remove writes the job row `keep`, `queued`, with the month, its own time and
// 24 h, and the value of the key, and drops nothing; a round 1 s before that time drops nothing and leaves the row; a
// longer `keep`, `"off"` and a size above the data each take the row back and drop nothing, and a later round that asks
// for the month again gives it 24 h of its own. A `keep` that changes and still asks for the month keeps the time and
// shows its new value. The round at that time removes the month with the `samples` asked in it, and the row is `done`.
// An older month that comes into the record after the announcement does not take its place. Source of truth:
// docs/spec/data.md#postgresql ("The `keep` announcement"), and the events and samples planted here.
#[tokio::test]
async fn announces_first() {
    let mut rig = Rig::new().await;
    assert!(snapshot(rig.db.store()).await.unwrap() > 0);
    let four = months(4);
    rig.quiet(&four, JULY).await;
    assert_eq!(
        rig.announced().await,
        announced("2026-01", JULY + DAY, &four)
    );
    rig.quiet(&four, JULY + DAY - 1).await;
    assert_eq!(
        rig.announced().await,
        announced("2026-01", JULY + DAY, &four)
    );
    for (i, longer) in [months(6), off(), size(1 << 50)].iter().enumerate() {
        rig.quiet(&four, JULY).await;
        assert!(rig.announced().await.is_some());
        rig.quiet(longer, JULY + DAY).await;
        assert_eq!(rig.rows().await, [], "{i}");
    }
    rig.holds_all_but(&[]).await;

    rig.quiet(&four, JULY + DAY).await;
    let five = months(5);
    rig.quiet(&five, JULY + DAY + 60).await;
    let row = announced("2026-01", JULY + 2 * DAY, &five);
    assert_eq!(rig.announced().await, row);
    // An event of 2025-06-15 enters, as an import brings it.
    rig.arrive("202506", synthetic_at(1, 1_749_945_600), SEAL_MS)
        .await;
    rig.removes(&five, JULY + 2 * DAY, "2026-01").await;
    assert_eq!(
        rig.announced().await,
        announced("2025-06", JULY + 3 * DAY, &five)
    );
    assert_eq!(rig.rows().await[0].0, "done");
    rig.removes(&five, JULY + 3 * DAY, "2025-06").await;
    rig.holds_all_but(&["202601", "202506"]).await;
    rig.healthy().await;
}

// Property: the copy of what goes, while one month goes a day. An export of a month alone ends with each of its events
// and sightings, also when a round announces that month in the middle of it. One that runs while a round removes the
// month before stops, exit 1, and names the removal and the command; run again after that round, it ends whole before
// the next round, which removes the month. Source of truth: docs/spec/config.md#keep ("A copy of what goes") and the
// events planted here.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn an_announced_month_is_exported() {
    let rig = Rig::new().await;
    close_day(&rig.db, CUT).await;
    let four = months(4);
    let dir = Dir::new(&rig.db);
    let of = |name: &str, folder: &str| ExportCmd {
        month: Some(name.to_owned()),
        ..command(&dir.join(folder))
    };
    let whole = |manifest: Manifest| {
        for table in ["events", "sightings"] {
            assert_eq!(manifest.tables[table].rows, u64::try_from(EVENTS).unwrap());
        }
    };
    let announces = async {
        rig.quiet(&four, JULY).await;
    };
    let done = export_beside(&rig.db, of("2026-01", "01"), "events", announces).await;
    whole(done.unwrap().0.unwrap());
    let row = announced("2026-01", JULY + DAY, &four);
    assert_eq!(rig.announced().await, row);

    let removes = async {
        rig.removes(&four, JULY + DAY, "2026-01").await;
    };
    let stopped = export_beside(&rig.db, of("2026-02", "02"), "events", removes).await;
    let error = stopped.expect_err("a month went while it ran");
    assert_eq!(error.exit_code(), 1);
    let text = error.to_string();
    assert!(text.contains("began while export ran"), "{text}");
    let row = announced("2026-02", JULY + 2 * DAY, &four);
    assert_eq!(rig.announced().await, row);
    whole(
        export(&rig.db, of("2026-02", "again"))
            .await
            .unwrap()
            .0
            .unwrap(),
    );
    rig.removes(&four, JULY + 2 * DAY, "2026-02").await;
}

// Property: the bottom of history (docs/spec/collect.md#history-asks) is the start of the first month that a duration
// keeps, or of the month after the newest one that a round announced or removed. It rises with the announcement, stays
// after the removal, when the data is below the size again, and with `off`; an announcement that no round takes back
// counts until 7 days past its time. With no round and no duration it is 0. Source of truth: the months planted here and
// the rounds of this test; docs/spec/config.md#keep.
#[tokio::test]
async fn bottom_of_history() {
    let rig = Rig::new().await;
    rig.fill_others().await;
    let bottom = async |keep: &Keep, now: u64| {
        let read = keep::bottom(rig.db.store(), 0, keep, at(now)).await;
        read.unwrap()
    };
    let start = |name: &str| month(name).start_s();
    assert_eq!(bottom(&off(), JULY).await, 0);
    assert_eq!(bottom(&months(4), JULY - 1).await, start("2026-02"));
    assert_eq!(bottom(&months(4), JULY).await, start("2026-03"));
    assert_eq!(bottom(&months(1_200), JULY).await, 0);

    let keep = size(rig.bytes().await - rig.bytes_of(&["202601"]).await / 2);
    assert_eq!(bottom(&keep, JULY).await, 0);
    rig.quiet(&keep, JULY).await;
    assert_eq!(bottom(&keep, JULY).await, start("2026-02"));
    assert_eq!(bottom(&keep, JULY + 8 * DAY).await, start("2026-02"));
    assert_eq!(bottom(&keep, JULY + 8 * DAY + 1).await, 0);
    assert_eq!(bottom(&off(), JULY).await, 0);

    rig.removes(&keep, JULY + DAY, "2026-01").await;
    assert_eq!(rig.announced().await, None);
    for keep in [&keep, &size(u64::MAX), &off()] {
        assert_eq!(bottom(keep, JULY + DAY).await, start("2026-02"), "{keep:?}");
    }
    assert_eq!(bottom(&months(4), JULY + DAY).await, start("2026-03"));
    // The later of it and `since`.
    for (since, want) in [("2026-01", "2026-03"), ("2026-04", "2026-04")] {
        let read = keep::bottom(rig.db.store(), start(since), &months(4), at(JULY + DAY)).await;
        assert_eq!(read.unwrap(), start(want), "{since}");
    }
}

// Property: with no record beside it, a file has the bottom of a record that grows: a duration keeps the running month and
// that many before it, the 3 newest at least, a size and `off` keep every month, and a later `since` stays. Source of
// truth: docs/spec/config.md#keep, the months by hand.
#[test]
fn bottom_of_a_file() {
    let start = |name: &str| month(name).start_s();
    let of = |keep: &Keep, since: u64| keep.bottom(since, Stays::by_calendar(at(JULY)));
    assert_eq!(of(&months(4), 0), start("2026-03"));
    assert_eq!(of(&months(1), 0), start("2026-05"));
    assert_eq!(of(&months(4), start("2026-06")), start("2026-06"));
    assert_eq!(of(&months(1_200), 0), 0);
    for keep in [size(1), off()] {
        assert_eq!(of(&keep, 5), 5, "{keep:?}");
    }
}

// Property: `plan` and a round refuse a duration below 3 months with exit 2, and the round removes nothing; at 3 months
// the plan stands. A size that the 3 newest months alone exceed asks for no month, though older ones are there, and the
// plan gives the bytes of those three; at exactly their bytes it asks for every older month and for none of the three.
// An empty record asks for nothing. Source of truth: docs/spec/config.md#keep ("the 3 newest months are never
// removed"), and the bytes that SQL of the test reads.
#[tokio::test]
async fn short_and_small() {
    let rig = Rig::new().await;
    for n in [0, 1, 2] {
        for e in [
            keep::plan(rig.job(), &months(n), at(JULY))
                .await
                .unwrap_err(),
            keep::round(rig.job(), &months(n), at(JULY))
                .await
                .unwrap_err(),
        ] {
            let bigbrotr_jobs::Error::Store(e) = e else {
                panic!("{e}")
            };
            assert_eq!(e.exit_code(), 2);
            assert!(e.to_string().contains(&format!("\"{n} months\"")), "{e}");
        }
    }
    let three = rig.plan(&months(3), JULY).await;
    assert_eq!(three.first_kept, Some(month("2026-04")));

    let newest = rig.bytes_of(&["202604", "202605", "202606"]).await;
    rig.merged().await;
    let total = rig.bytes().await;
    for bytes in [0, newest - 1] {
        let plan = rig.quiet(&size(bytes), JULY).await;
        assert_eq!(plan.above, Some(total - bytes));
        assert_eq!((plan.asked, plan.next), (false, None));
        assert_eq!(plan.newest_bytes, Some(newest));
        assert_eq!(plan.first_kept, Some(month("2026-01")));
    }
    assert_eq!(rig.rows().await, []);
    let plan = rig.plan(&size(newest), JULY).await;
    assert_eq!((plan.asked, plan.newest_bytes), (true, None));
    assert_eq!(plan.first_kept, Some(month("2026-04")));
    rig.holds_all_but(&[]).await;

    let empty = Rig {
        db: TempDb::with_views().await,
        ..rig
    };
    let url = empty.db.postgres_url();
    let job = Job {
        postgres_url: &url,
        ..empty.job()
    };
    for keep in [months(4), size(0)] {
        let round = done(job, &keep, JULY).await;
        assert_eq!((round.removed, round.plan.next), (None, None));
    }
}

// Property: a copy of an id of a removed month that comes back after the row `done`, judged by a new dedupe map as
// collect builds it after the pause, is new: its body is stored with its sighting, and `doctor` exits 0. Source of truth:
// docs/spec/collect.md#prune-pause, and the rows read with SQL.
#[tokio::test]
async fn removed_id_comes_back() {
    let rig = Rig::new().await;
    let keep = months(4);
    rig.quiet(&keep, JULY).await;
    rig.removes(&keep, JULY + DAY, "2026-01").await;
    let e = rig.event("202601").clone();
    let id = hex::encode(e.id.0);
    let count = async |table: &str| {
        rig.number(&format!(
            "SELECT count() FROM {table} WHERE id = unhex('{id}')"
        ))
        .await
    };
    assert_eq!((count("events").await, count("sightings").await), (0, 0));

    let store = rig.db.store();
    let mut map = Recent::default();
    let back = copy(&e, rig.relays[1]);
    assert_eq!(map.lookup(&e.id), Seen::Unsure);
    assert!(resolve(store, &[Key::of(&e)]).await.unwrap().is_empty());
    let seen = map.enter(&back, 1);
    assert_eq!(seen, Seen::New);
    let lock = store.collect_lock().await.unwrap();
    let mut writer = store.collect_writers(lock).await.unwrap().live;
    let mut epoch = testkit::epoch(2);
    epoch.push(back, seen);
    testkit::seal(&mut epoch, SEAL_MS + 1_000, W_MS + 1_000);
    writer.commit(&epoch).await.unwrap();
    drop(writer);
    assert_eq!((count("events").await, count("sightings").await), (1, 1));
    rig.healthy().await;
}

// Property: with a duration the removals end. A month that came back with some rows stays, whatever number of rounds
// asks, and no round announces it; with a size that it alone would bring the data under, the next month goes. It goes
// once it holds a tenth of a month, the largest one first, with its 24 h; never before a month that no round removed yet,
// which takes its place also when it was announced. Source of truth: docs/spec/config.md#keep; the bytes that SQL of the test reads,
// after a merge: the part of one event takes 6 KB whatever it holds, so the months here are larger than in the others.
#[tokio::test]
async fn few_rows_stay() {
    let mut rig = Rig::of(600).await;
    let (january, february) = (MONTHS[0].1 + 20 * DAY, MONTHS[1].1 + 20 * DAY);
    let (three, four) = (months(3), months(4));
    rig.quiet(&four, JULY).await;
    rig.removes(&four, JULY + DAY, "2026-01").await;
    rig.arrive("202601", synthetic_at(1, january), SEAL_MS)
        .await;
    let plan = rig.removes(&four, JULY + 2 * DAY, "2026-02").await;
    assert_eq!(plan.next, removal("2026-03", JULY + 32 * DAY));
    let tenth = rig.bytes_of(&["202604", "202605", "202606"]).await / 30;
    for day in 3..10 {
        rig.arrive("202601", synthetic_at(1, january + day), SEAL_MS)
            .await;
        rig.merged().await;
        assert!(rig.bytes_of(&["202601"]).await < tenth);
        assert_eq!(rig.quiet(&four, JULY + day * DAY).await, plan);
        assert_eq!(rig.announced().await, None);
    }
    rig.rebuilt().await;
    let over = size(rig.bytes().await - 1);
    rig.quiet(&over, JULY + 9 * DAY).await;
    let row = announced("2026-03", JULY + 10 * DAY, &over);
    assert_eq!(rig.announced().await, row);

    rig.arrive("202601", synthetic_at(100, january + DAY), SEAL_MS)
        .await;
    rig.arrive("202602", synthetic_at(200, february), SEAL_MS)
        .await;
    let at = JULY + 10 * DAY;
    // `arrive` writes the transitions of every event again, so January holds more copies than February until a merge.
    rig.merged().await;
    assert!(rig.bytes_of(&["202602"]).await > rig.bytes_of(&["202601"]).await);
    rig.quiet(&four, at).await;
    let row = announced("2026-02", at + DAY, &four);
    assert_eq!(rig.announced().await, row);
    rig.quiet(&three, at + DAY).await;
    let row = announced("2026-03", at + 2 * DAY, &three);
    assert_eq!(rig.announced().await, row);
    rig.quiet(&four, at + 2 * DAY).await;
    let row = announced("2026-02", at + 3 * DAY, &four);
    assert_eq!(rig.announced().await, row);
    rig.removes(&four, at + 3 * DAY, "2026-02").await;
    let row = announced("2026-01", at + 4 * DAY, &four);
    assert_eq!(rig.announced().await, row);
    rig.removes(&four, at + 4 * DAY, "2026-01").await;
    assert_eq!(rig.announced().await, None);
    rig.holds_all_but(&["202601", "202602"]).await;
}

// Property: a month that a round removes keeps the newest profile of an author, with its sighting and its transition, and
// loses the one before it. No later round announces that month for what stays, with a duration or with a size under all
// data, and the plan counts it among the data. Source of truth: docs/spec/data.md#present-state, and the two profiles
// signed here.
#[tokio::test]
async fn a_profile_stays() {
    let mut rig = Rig::new().await;
    let author = &keys()[0];
    let profile = |day: u64| {
        let at = MONTHS[0].1 + day * DAY;
        signed(author, at, Kind(0), Vec::new(), format!("profile {day}"))
    };
    rig.arrive("once", vec![profile(3)], SEAL_MS).await;
    rig.arrive("stays", vec![profile(4)], SEAL_MS).await;
    let keep = months(4);
    rig.quiet(&keep, JULY).await;
    rig.removes(&keep, JULY + DAY, "2026-01").await;
    rig.holds_all_but(&["202601", "once"]).await;
    rig.removes(&keep, JULY + 2 * DAY, "2026-02").await;
    let plan = rig.quiet(&keep, JULY + 3 * DAY).await;
    assert_eq!(plan.next, removal("2026-03", JULY + 32 * DAY));
    assert_eq!(rig.announced().await, None);

    rig.rebuilt().await;
    let keep = size(rig.bytes().await - 1);
    rig.quiet(&keep, JULY + 4 * DAY).await;
    let row = announced("2026-03", JULY + 5 * DAY, &keep);
    assert_eq!(rig.announced().await, row);
    rig.removes(&keep, JULY + 5 * DAY, "2026-03").await;
    rig.holds_all_but(&["202601", "202602", "202603", "once"])
        .await;
    let keep = size(1);
    let over = rig.bytes().await;
    let plan = rig.quiet(&keep, JULY + 6 * DAY).await;
    assert_eq!((plan.asked, plan.next), (false, None));
    assert!(
        plan.above
            .is_some_and(|above| above.abs_diff(over) < over / 10)
    );
}

// Property: a month below the bottom that holds only what history asks there is no removal: a profile, the one that it
// replaced and a request to vanish come for 2025-03, and no round announces or takes that month, copies its statistics or
// queues a rebuild. With one note it goes as any other, and leaves the newest profile and its request. Failing input: a
// record whose `since` lies years above the oldest profile, and `keep` as a duration. Source of truth:
// docs/spec/config.md#keep, and the events signed here.
#[tokio::test]
async fn a_month_of_the_present_state_is_no_removal() {
    let mut rig = Rig::of(600).await;
    let author = &keys()[0];
    let at = month("2025-03").start_s();
    let sign = |day: u64, kind: u16, tags: Vec<Vec<String>>| {
        signed(
            author,
            at + day * DAY,
            Kind(kind),
            tags,
            format!("day {day}"),
        )
    };
    let newest = sign(4, 0, Vec::new());
    let every = vec![vec!["relay".to_owned(), "ALL_RELAYS".to_owned()]];
    let below = vec![newest, sign(5, 62, every)];
    rig.arrive("stays", below, SEAL_MS).await;
    rig.arrive("once", vec![sign(3, 0, Vec::new())], SEAL_MS)
        .await;
    let keep = months(6);
    let plan = rig.quiet(&keep, JULY).await;
    assert!(!plan.asked, "{plan:?}");
    assert_eq!(rig.announced().await, None);
    assert_eq!(rig.log().await, []);
    let queued = "SELECT count(*) FROM job WHERE name LIKE 'rebuild:%' AND state <> 'done'";
    let queued = rig.db.postgres().query_one(queued, &[]).await.unwrap();
    assert_eq!(queued.get::<_, i64>(0), 0);

    rig.arrive("once", synthetic_at(1, at + 6 * DAY), SEAL_MS)
        .await;
    rig.quiet(&keep, JULY + DAY).await;
    let row = announced("2025-03", JULY + 2 * DAY, &keep);
    assert_eq!(rig.announced().await, row);
    rig.removes(&keep, JULY + 2 * DAY, "2025-03").await;
    rig.holds_all_but(&["once"]).await;
}

// Property: what a run fills and then drops, or makes new at its next start, takes no month away: a `<table>_next` that a
// killed run left, a slice and a working table, each larger than a month, with the data at the size of `keep`. A size one
// byte smaller does ask for a month. Source of truth: the bytes that SQL of the test reads before and after.
#[tokio::test]
async fn a_run_takes_no_month() {
    let rig = Rig::new().await;
    rig.merged().await;
    let (stays, a_month) = (rig.bytes().await, rig.bytes_of(&["202601"]).await);
    for (table, like) in [
        ("relay_day_next", "relay_day"),
        ("month_events_slice", "month_events"),
        ("month_events", "month_events"),
    ] {
        if table != like {
            rig.ch(&format!("CREATE TABLE {table} AS {like}")).await;
        }
        rig.fill(table, 20_000).await;
        let of_run = "SELECT sum(bytes_on_disk) FROM system.parts WHERE active AND database = currentDatabase()";
        let of_run = rig.number(&format!("{of_run} AND table = '{table}'")).await;
        assert!(of_run > a_month, "{table}");
        let plan = rig.quiet(&size(stays), JULY).await;
        assert_eq!((plan.asked, plan.next, plan.above), (false, None, None));
    }
    assert!(rig.plan(&size(stays - 1), JULY).await.asked);
}

// Property: with a size, a month below a tenth of a month stays and counts as not freed, whether a round removed it before
// or not: with four small months of each kind before 2026-01, and the data above the size by half of what the eight hold,
// the round takes 2026-01, and the next one none. A larger month goes in its order, the oldest first, also when it came
// back. Once only small months are left before the 3 newest, no round takes one, and the plan gives the bytes that stay
// above the size, already while the last ones are announced: there it takes off the months with their rows in the locators. With a duration the four that no round removed go, one a
// round, and the others stay. Source of truth: docs/spec/config.md#keep, and the bytes that SQL of the test reads, merged.
#[tokio::test]
async fn small_months_free_nothing() {
    const OLD: [(&str, &str); 8] = [
        ("202501", "2025-01"),
        ("202502", "2025-02"),
        ("202503", "2025-03"),
        ("202504", "2025-04"),
        ("202505", "2025-05"),
        ("202506", "2025-06"),
        ("202507", "2025-07"),
        ("202508", "2025-08"),
    ];
    // The events once 2026-01 and the many of 2025-06 are gone: 600 in each of five months, one in each overflow partition
    // and in each small month but 2025-06.
    const LEFT: u64 = 5 * 600 + 2 + 7;
    let mut rig = Rig::of(600).await;
    for (_, text) in &OLD[4..] {
        let once = synthetic_at(1, month(text).start_s());
        rig.arrive("once", once, SEAL_MS).await;
        prune::keep(rig.db.store(), month(text)).await.unwrap();
    }
    for (name, text) in OLD {
        let one = synthetic_at(1, month(text).start_s() + DAY);
        rig.arrive(name, one, SEAL_MS).await;
    }
    rig.merged().await;
    let newest = rig.bytes_of(&["202604", "202605", "202606"]).await;
    let small = rig.bytes_of(&OLD.map(|(name, _)| name)).await;
    assert!(small / 8 < newest / 30);

    let keep = size(rig.bytes().await - small / 2);
    let plan = rig.quiet(&keep, JULY).await;
    assert_eq!(plan.next, removal("2026-01", JULY + DAY));
    assert_eq!(plan.first_kept, Some(month("2026-02")));
    assert_eq!(plan.above, None);
    let plan = rig.removes(&keep, JULY + DAY, "2026-01").await;
    assert_eq!((plan.next, plan.above), (None, None));

    let many = synthetic_at(100, month("2025-06").start_s() + 2 * DAY);
    rig.arrive("202506", many, SEAL_MS).await;
    rig.rebuilt().await;
    let keep = size(rig.bytes().await - 1);
    rig.quiet(&keep, JULY + 2 * DAY).await;
    rig.removes(&keep, JULY + 3 * DAY, "2025-06").await;

    let keep = size(newest);
    rig.rebuilt().await;
    let gone = rig.bytes_of(&["202602", "202603"]).await;
    // The locators lose the part of the two months, each rounded down.
    let (locators, events) = rig.locators(&["202602", "202603"]).await;
    assert_eq!(events, 1_200);
    let held: u64 = locators.iter().map(|l| l.0).sum();
    let stays = rig.bytes().await - gone - held * 600 / LEFT - held * 600 / LEFT;
    let plan = rig.quiet(&keep, JULY + 4 * DAY).await;
    assert_eq!(plan.next, removal("2026-02", JULY + 5 * DAY));
    assert_eq!((plan.above, plan.waiting), (Some(stays - newest), None));
    rig.removes(&keep, JULY + 5 * DAY, "2026-02").await;
    rig.removes(&keep, JULY + 6 * DAY, "2026-03").await;
    rig.rebuilt().await;
    let over = rig.bytes().await - newest;
    let plan = rig.quiet(&keep, JULY + 7 * DAY).await;
    assert_eq!((plan.asked, plan.next), (false, None));
    assert_eq!((plan.above, plan.newest_bytes), (Some(over), None));
    assert_eq!(rig.announced().await, None);
    let mut gone = vec!["once", "202506", "202601", "202602", "202603"];
    rig.holds_all_but(&gone).await;

    let keep = months(3);
    let at = JULY + 8 * DAY;
    rig.quiet(&keep, at).await;
    for (day, (name, text)) in (1..).zip(&OLD[..4]) {
        rig.removes(&keep, at + day * DAY, text).await;
        gone.push(name);
    }
    let plan = rig.quiet(&keep, at + 5 * DAY).await;
    assert_eq!((plan.asked, plan.above), (false, None));
    assert_eq!(plan.next, removal("2026-04", JULY + 32 * DAY));
    rig.holds_all_but(&gone).await;
}

// Property: with a size, a month takes its part of the locators with it, whether their rebuild has run or not. The size is
// one that two of the three older months reach only with their rows in the locators: the plan of the first day says that
// they are enough. After both removals, with no rebuild, the data is above the size: the round announces no third month
// and says no `above`, only the bytes that wait in the locators. A size one byte below the data without these bytes does
// ask for the third month, so the wait holds no removal back that the rebuild leaves due. The rebuild then brings the data
// below the first size, and nothing waits. The same with the third month, after which none is left to go: there the plan
// gives that byte as `above`. Source of truth: the bytes on disk that SQL of the
// test reads before and after the rebuild of the store, and the rows of each table.
#[tokio::test]
async fn locators_go_with_their_month() {
    let rig = Rig::of(600).await;
    rig.merged().await;
    let mut at = JULY;
    let cases = [
        (
            &["202601", "202602"][..],
            &["2026-01", "2026-02"][..],
            "2026-03",
        ),
        (&["202603"][..], &["2026-03"][..], "2026-04"),
    ];
    for (names, texts, kept) in cases {
        let (locators, rows) = rig.locators(names).await;
        let events = locators[0].1;
        let held: u64 = locators.iter().map(|l| l.0).sum();
        let (parts, part) = (rig.bytes_of(names).await, held * rows / events);
        let bytes = rig.bytes().await - parts - part / 2;
        let keep = size(bytes);
        let plan = rig.quiet(&keep, at).await;
        assert_eq!(plan.first_kept, Some(month(kept)));
        assert_eq!((plan.above, plan.waiting), (None, None));
        for text in texts {
            at += DAY;
            rig.removes(&keep, at, text).await;
        }
        rig.merged().await;
        assert!(rig.bytes().await > bytes);
        at += DAY;
        let plan = rig.quiet(&keep, at).await;
        assert_eq!((plan.asked, plan.next, plan.above), (false, None, None));
        assert_eq!(rig.announced().await, None);
        let (locators, _) = rig.locators(names).await;
        let left = events - rows;
        let dead = |&(bytes, _): &(u64, u64)| bytes - bytes * left / events;
        let waiting: u64 = locators.iter().map(dead).sum();
        assert_eq!(plan.waiting, Some(waiting));
        let least = rig.bytes().await - waiting;
        assert!(!rig.plan(&size(least), at).await.asked);
        let short = rig.plan(&size(least - 1), at).await;
        let more = kept == "2026-03";
        assert_eq!((short.asked, short.above), (more, (!more).then_some(1)));
        let fits = rig.plan(&size(least + waiting), at).await;
        assert_eq!((fits.above, fits.waiting), (None, None));
        if more {
            // The third month takes its part of what the locators hold for the events that are left, not of what waits.
            let live = locators.iter().map(|l| l.0).sum::<u64>() - waiting;
            let least = least - rig.bytes_of(&["202603"]).await - live * 600 / left;
            assert_eq!(rig.plan(&size(least), at).await.above, None);
            assert_eq!(rig.plan(&size(least - 1), at).await.above, Some(1));
        }

        rig.rebuilt().await;
        assert!(rig.bytes().await <= bytes);
        let plan = rig.quiet(&keep, at).await;
        assert_eq!((plan.next, plan.above, plan.waiting), (None, None, None));
    }
    rig.holds_all_but(&["202601", "202602", "202603"]).await;
}

// Property: a disk guard holds the rebuild of the locators back, so under it their rows of a removed month count as data and
// the months go on. The history guard holds, and the size is one that 2026-01 reaches only with its rows in the locators:
// after its removal the round announces 2026-02 and takes it a day later, and the data is below the size with no rebuild.
// The same record with a free disk asks for no second month and says what waits. With a size that all older months
// together do not reach, `above` is larger under the guard by exactly the bytes that wait without it. Source of truth:
// docs/spec/flow.md#disk ("Compaction, rebuilds and imports stay stopped under both guards"), the free space that
// `system.disks` gives, and the bytes on disk that SQL of the test reads.
#[tokio::test]
async fn a_disk_guard_counts_the_locators() {
    let rig = Rig::of(600).await;
    rig.merged().await;
    // The history guard holds below 5/3 of `disk_free_min`, the collection guard below 4/3: 3/2 is between them.
    let free = rig.number("SELECT min(free_space) FROM system.disks").await;
    let guarded = Job {
        disk_free_min: DiskFreeMin::Bytes(free / 3 * 2),
        ..rig.job()
    };
    let held = go::go_ahead(guarded.store, guarded.disk_free_min).await;
    assert_ne!(held, Bulk::MayStart);

    let (locators, rows) = rig.locators(&["202601"]).await;
    let part = locators.iter().map(|l| l.0).sum::<u64>() * rows / locators[0].1;
    let bytes = rig.bytes().await - rig.bytes_of(&["202601"]).await - part / 2;
    let keep = size(bytes);
    let round = async |now| {
        let round = done(guarded, &keep, now).await;
        (round.removed.map(|(month, _)| month), round.plan)
    };
    let (removed, plan) = round(JULY).await;
    assert_eq!((removed, plan.first_kept), (None, Some(month("2026-02"))));
    let (removed, plan) = round(JULY + DAY).await;
    assert_eq!(removed, Some(month("2026-01")));
    assert_eq!(plan.next, removal("2026-02", JULY + 2 * DAY));
    assert_eq!((plan.above, plan.waiting), (None, None));

    rig.merged().await;
    let plan = rig.plan(&keep, JULY + DAY).await;
    assert_eq!((plan.asked, plan.above), (false, None));
    let waiting = plan.waiting.unwrap();
    let least = size(rig.bytes_of(&["202604", "202605", "202606"]).await);
    let calm = rig.plan(&least, JULY + DAY).await;
    let held = keep::plan(guarded, &least, at(JULY + DAY)).await.unwrap();
    assert_eq!((calm.waiting, held.waiting), (Some(waiting), None));
    assert_eq!(held.above, Some(calm.above.unwrap() + waiting));

    let (removed, plan) = round(JULY + 2 * DAY).await;
    assert_eq!(removed, Some(month("2026-02")));
    assert_eq!((plan.asked, plan.above, plan.waiting), (false, None, None));
    assert_eq!(rig.announced().await, None);
    assert!(rig.bytes().await <= bytes);
    rig.holds_all_but(&["202601", "202602"]).await;
}

// Property: events with a date in the future, which anyone can write, move neither the end of the record nor its 3
// newest months. The record stopped in 2026-06 with one event in each of 2027-04, 2027-05 and 2027-06, and the clock is
// right, 2027-07-01: a duration of 4 months takes 2026-01 and 2026-02, as without them, and then no round removes one; a
// size below the months from 2026-04 on takes none. Once an event of 2027-07 arrives, the 3 newest are 2026-05, 2026-06
// and 2027-07. Source of truth: docs/spec/config.md#keep, and the insert days given here.
#[tokio::test]
async fn stopped_record() {
    const NOW: u64 = 1_814_400_000;
    let mut rig = Rig::new().await;
    let ahead = [
        ("202704", 1_807_747_200),
        ("202705", 1_810_339_200),
        ("202706", 1_813_017_600),
    ];
    for (name, at) in ahead {
        rig.arrive(name, synthetic_at(1, at), SEAL_MS).await;
    }
    // The last day before the removals: a removal waits for no day here.
    let days = "UPDATE derived SET done_ins = 21001";
    rig.db.postgres().batch_execute(days).await.unwrap();
    let keep = months(4);
    let plan = rig.quiet(&keep, NOW).await;
    assert_eq!(plan.first_kept, Some(month("2026-03")));
    rig.removes(&keep, NOW + DAY, "2026-01").await;
    rig.removes(&keep, NOW + 2 * DAY, "2026-02").await;
    for day in 3..6 {
        assert_eq!(rig.quiet(&keep, NOW + day * DAY).await.next, None);
        assert_eq!(rig.announced().await, None);
    }
    rig.holds_all_but(&["202601", "202602"]).await;

    let newest = rig
        .bytes_of(&["202604", "202605", "202606", "202704", "202705", "202706"])
        .await;
    let plan = rig.quiet(&size(newest - 1), NOW + 6 * DAY).await;
    assert_eq!((plan.next, plan.newest_bytes), (None, Some(newest)));
    let plan = rig.plan(&size(newest), NOW + 6 * DAY).await;
    assert_eq!(plan.first_kept, Some(month("2026-04")));

    let now_ms = i64::try_from(NOW * 1_000).unwrap();
    rig.arrive("202707", synthetic_at(1, NOW), now_ms).await;
    let plan = rig.plan(&keep, NOW + 7 * DAY).await;
    assert_eq!(plan.first_kept, Some(month("2026-05")));

    // With future dates alone nothing says where the record ends, so none goes, also years later.
    rig.drop(&["202603", "202604", "202605", "202606", "202707"])
        .await;
    assert_eq!(rig.plan(&keep, NOW + 1_000 * DAY).await.next, None);
}

// Property: the 3 newest months of the record stay with a duration too, however old they are: with 2026-01, 2026-02 and
// 2026-06 alone, `"3 months"` on 2026-07-01 takes none. Source of truth: docs/spec/config.md#keep ("the 3 newest months
// are never removed"), and the months left here.
#[tokio::test]
async fn a_gap_keeps_the_newest() {
    let rig = Rig::new().await;
    let hole = ["202603", "202604", "202605"];
    rig.drop(&hole).await;
    let plan = rig.quiet(&months(3), JULY).await;
    assert_eq!(plan.first_kept, Some(month("2026-01")));
    assert_eq!(rig.announced().await, None);
    rig.holds_all_but(&hole).await;
}

// Property: a clock ten years ahead asks for no month that the clock of the record would not, also with events of those
// years in the record that arrived before the jump, and the round at that
// clock removes nothing, though the time of the announcement is long past: it announces the month again, for 24 h of
// that clock. Set right again, the clock is before that time by years: the month is announced again for 24 h from now,
// with a size too, and goes then. Source of truth: docs/spec/config.md#keep (the 24 h, the months kept), the months
// planted here and the two clocks.
#[tokio::test]
async fn clock_jumps() {
    let mut rig = Rig::new().await;
    let years_on = [
        ("203604", 2_091_830_400),
        ("203605", 2_094_422_400),
        ("203606", 2_097_100_800),
    ];
    for (name, at) in years_on {
        rig.arrive(name, synthetic_at(1, at), SEAL_MS).await;
    }
    let keep = months(4);
    // 2036-07-01, by `date -u`.
    let ahead = 2_098_483_200;
    rig.quiet(&keep, JULY).await;
    let plan = rig.quiet(&keep, ahead).await;
    assert_eq!(plan.first_kept, Some(month("2026-03")));
    assert_eq!(
        rig.announced().await,
        announced("2026-01", ahead + DAY, &keep)
    );
    let small = size(rig.bytes().await - rig.bytes_of(&["202601"]).await / 2);
    rig.quiet(&small, JULY + 60).await;
    assert_eq!(
        rig.announced().await,
        announced("2026-01", JULY + 60 + DAY, &small)
    );
    rig.quiet(&keep, JULY + DAY).await;
    rig.removes(&keep, JULY + 60 + DAY, "2026-01").await;

    // In March, before the newest months of the record: the 3 newest of the calendar begin with January.
    let small = size(rig.bytes().await - 1);
    let plan = rig.plan(&small, MONTHS[3].1 - 1).await;
    assert_eq!(plan.next, None);

    // Years before the record: nothing is old.
    let plan = rig.quiet(&keep, 0).await;
    assert_eq!(
        (plan.asked, plan.first_kept),
        (false, Some(month("1970-01")))
    );
    rig.holds_all_but(&["202601"]).await;
}

// Property: a prune of an operator that runs makes the round fail and removes nothing; the announcement stands with its
// time, so the next round after it removes the month, also some days late; more than a week late it is announced again.
// Source of truth: docs/spec/data.md#postgresql ("The `keep` announcement"), and the lock `prune` taken here.
#[tokio::test]
async fn missed_rounds() {
    let rig = Rig::new().await;
    let keep = months(4);
    rig.quiet(&keep, JULY).await;
    let pg = rig.db.postgres();
    pg.execute("SELECT pg_advisory_lock(hashtext('prune'))", &[])
        .await
        .unwrap();
    let e = keep::round(rig.job(), &keep, at(JULY + DAY)).await;
    assert!(
        matches!(
            e,
            Err(bigbrotr_jobs::Error::Store(
                bigbrotr_store::Error::PruneRunning { .. }
            ))
        ),
        "{e:?}"
    );
    pg.execute("SELECT pg_advisory_unlock(hashtext('prune'))", &[])
        .await
        .unwrap();
    let row = announced("2026-01", JULY + DAY, &keep);
    assert_eq!(rig.announced().await, row);
    rig.holds_all_but(&[]).await;

    rig.quiet(&keep, JULY + 8 * DAY + 1).await;
    let row = announced("2026-01", JULY + 9 * DAY + 1, &keep);
    assert_eq!(rig.announced().await, row);
    rig.removes(&keep, JULY + 16 * DAY + 1, "2026-01").await;
}

// Property: a removal that stopped after its step 2 is finished by the next round, before anything else, and the round
// removes no second month: it announces the next one. A round beside another one does nothing. Source of truth:
// docs/spec/data.md#prune-restart, the `prune_log` rows, and the lock taken here on a session of the test.
#[tokio::test]
async fn stopped_removal() {
    let rig = Rig::new().await;
    let keep = months(4);
    rig.quiet(&keep, JULY).await;
    prune::keep_with(rig.db.store(), month("2026-01"), Hooks::killed(2))
        .await
        .unwrap();
    assert_eq!(rig.log().await[0].2, "running");

    let pg = rig.db.postgres();
    pg.execute("SELECT pg_advisory_lock(hashtext('keep'))", &[])
        .await
        .unwrap();
    let beside = keep::round(rig.job(), &keep, at(JULY + DAY)).await.unwrap();
    assert_eq!(beside, Round::Taken);
    assert_eq!(rig.log().await[0].2, "running");
    pg.execute("SELECT pg_advisory_unlock(hashtext('keep'))", &[])
        .await
        .unwrap();

    let round = rig.round(&keep, JULY + DAY).await;
    assert_eq!((round.finished, round.removed), (vec![1], None));
    assert_eq!(rig.log().await[0].2, "done");
    assert_eq!(
        rig.announced().await,
        announced("2026-02", JULY + 2 * DAY, &keep)
    );
    rig.holds_all_but(&["202601"]).await;
    rig.healthy().await;
}

// Property: with the go-ahead `pause` and free disk the round removes nothing, however often it asks, and with
// `may_start` it removes the month. Source of truth: the `governor` row that the test writes as collect does, and the
// table `governor`, which the test takes twice: `pg_locks` shows each read of the round, and the second one proves that
// the first answer did not let it go.
#[tokio::test]
async fn waits_for_the_go_ahead() {
    const LOCK: &str = "BEGIN; LOCK TABLE governor IN ACCESS EXCLUSIVE MODE";
    let rig = Rig::new().await;
    let keep = months(4);
    rig.quiet(&keep, JULY).await;
    let before = rig.partitions().await;
    let (pg, connection) = tokio_postgres::connect(&rig.url, tokio_postgres::NoTls)
        .await
        .unwrap();
    tokio::spawn(connection);
    // The lock of collect (docs/spec/data.md#postgresql, "One collect per database"): with it held, its row counts.
    pg.execute("SELECT pg_advisory_lock(x'6262636f6c6c6563'::bigint)", &[])
        .await
        .unwrap();
    governor(&pg, Bulk::Pause).await;
    let steer = async {
        for _ in 0..2 {
            pg.batch_execute(LOCK).await.unwrap();
            asked(&pg).await;
            assert_eq!(rig.partitions().await, before);
            governor(&pg, Bulk::Pause).await;
            pg.batch_execute("COMMIT").await.unwrap();
        }
        governor(&pg, Bulk::MayStart).await;
        // Collect stops its writer for the pause of the prune.
        pg.execute("SELECT pg_advisory_unlock_all()", &[])
            .await
            .unwrap();
    };
    let (round, ()) = tokio::join!(rig.round(&keep, JULY + DAY), steer);
    assert_eq!(round.removed.unwrap().0, month("2026-01"));
    rig.holds_all_but(&["202601"]).await;
}

// Property: a month that is due stays while a statistics table waits for its rebuild, as each one before its first and after
// a restore, while one lacks the insert day that ended last, and while a day of the day job or a rebuild runs: the
// announcement stands, and the same round removes the month once all are over. The last run of a monthly table is always
// older, and nothing waits for it. Past the history guard, where no rebuild goes on but the day job does, the round waits
// for a day alone: else the month goes, and the round names the table that never counts it. Source of truth:
// docs/spec/data.md#prune-stats, the rows of `derived` and the locks written here.
#[tokio::test]
async fn waits_for_the_statistics() {
    let rig = Rig::new().await;
    let keep = months(4);
    built(&rig.db, "overlap", "20000, 1, 0, 0, 'ok'").await;
    rig.quiet(&keep, JULY).await;
    let announced = rig.announced().await;
    let pg = rig.db.postgres();
    let built = async |sql: &str| built(&rig.db, "relay_day", sql).await;
    let waits = async |tables: &[&'static str]| {
        rig.waits(&keep, JULY + DAY, tables).await;
        assert_eq!(rig.announced().await, announced);
        rig.holds_all_but(&[]).await;
    };
    pg.batch_execute("DELETE FROM derived WHERE tbl = 'relay_day'")
        .await
        .unwrap();
    waits(&["relay_day"]).await;
    // A wait asks again each minute, so it reads nothing of the record.
    let reads = async || {
        let sql = "SELECT query FROM system.query_log WHERE type = 'QueryFinish' AND current_database = ? \
                   AND hasAny(tables, [current_database || '.events', current_database || '.sightings']) \
                   ORDER BY event_time_microseconds";
        rig.db.query_log::<String>(sql, 0).await
    };
    let before = reads().await;
    assert!(!before.is_empty());
    rig.waits(&keep, JULY + DAY, &["relay_day"]).await;
    assert_eq!(reads().await, before);
    built("0, 1, 0, 0, 'rebuilding'").await;
    waits(&["relay_day"]).await;
    built("20795, 1, 0, 0, 'failed'").await;
    waits(&["relay_day"]).await;
    // The day before 2026-07-01, which ended last.
    built("20634, 1, 0, 0, 'ok'").await;
    waits(&["relay_day"]).await;
    built("20635, 1, 0, 0, 'ok'").await;
    pg.batch_execute("SELECT pg_advisory_lock(hashtext('day_pass')::bigint)")
        .await
        .unwrap();
    waits(&[]).await;
    pg.batch_execute("SELECT pg_advisory_unlock(hashtext('day_pass')::bigint)")
        .await
        .unwrap();
    rig.removes(&keep, JULY + DAY, "2026-01").await;

    built("0, 1, 0, 0, 'rebuilding'").await;
    let free = rig.number("SELECT min(free_space) FROM system.disks").await;
    let guarded = Job {
        disk_free_min: DiskFreeMin::Bytes(free / 3 * 2),
        ..rig.job()
    };
    let round = async || {
        let round = keep::round(guarded, &keep, at(JULY + 2 * DAY)).await;
        round.unwrap()
    };
    // The day job goes on past the history guard, and ends by itself.
    pg.batch_execute(
        "SELECT pg_advisory_lock(hashtext('day_job')::bigint), pg_advisory_lock(hashtext('day_pass')::bigint)",
    )
    .await
    .unwrap();
    assert_eq!(round().await, Round::Waits(vec!["relay_day"]));
    // A rebuild has that lock alone, and stands still.
    pg.batch_execute("SELECT pg_advisory_unlock(hashtext('day_job')::bigint)")
        .await
        .unwrap();
    let Round::Done(round) = round().await else {
        panic!("the round waits for a rebuild that stands still")
    };
    assert_eq!(round.removed.unwrap().0, month("2026-02"));
    assert_eq!(round.not_counted_by, ["relay_day"]);
}

// Property: the month that a round announces is due in the monthly tables once it has 1% more than at its last run, though
// that was days ago, so what came since is counted before the next round takes the month; a month that no round announced
// waits its 30 days. Source of truth: docs/spec/statistics.md#monthly-hold, and the counts written here.
#[tokio::test]
async fn an_announced_month_is_counted_once_more() {
    let rig = Rig::new().await;
    let keep = months(4);
    let counted = async |ins: u32, n: u32| {
        let days =
            ["2026-01-05", "2026-02-05"].map(|day| format!("('{day}', 1, {ins}, {n}, 0, 0)"));
        rig.ch(&format!("INSERT INTO kind_day VALUES {}", days.join(", ")))
            .await;
        built(&rig.db, "kind_day", &format!("{ins}, 1, 0, 0, 'ok'")).await;
    };
    // The runs that the monthly job of maintain makes now.
    let runs = async || {
        let session = Session::open(rig.job()).await.unwrap();
        let mut months = Vec::new();
        for (month, tables) in monthly::waiting(rig.job(), &session).await.unwrap() {
            let names: Vec<&str> = tables.iter().map(|table| table.name).collect();
            assert_eq!(names, ["author_volume_month"]);
            let ran = Box::pin(monthly::run(rig.job(), &session, &tables, month, 1_000)).await;
            assert_eq!(ran.unwrap().failed.len(), 0);
            months.push(month);
        }
        months
    };
    counted(20_795, 100).await;
    assert_eq!(runs().await, [202_601, 202_602]);
    counted(20_800, 1).await;
    assert!(runs().await.is_empty());
    rig.quiet(&keep, JULY).await;
    assert_eq!(
        rig.announced().await,
        announced("2026-01", JULY + DAY, &keep)
    );
    assert_eq!(runs().await, [202_601]);
    assert!(runs().await.is_empty());
    // Before a month that has waited for longer: that one stays.
    counted(20_826, 2).await;
    assert_eq!(runs().await, [202_601, 202_602]);
    rig.removes(&keep, JULY + DAY, "2026-01").await;
}

// Property (restricted: a full disk): past the history guard, where the day job goes on, a removal waits for the insert day
// that the job brings next; under the collection guard, where the job stands still until space is free, the month goes, and
// the round names the tables that lack the day. Source of truth: docs/spec/flow.md#days and #disk, the day of the record and
// the rows of `derived`.
#[tokio::test]
async fn waits_for_a_day_past_the_history_guard() {
    let rig = Rig::new().await;
    let keep = months(4);
    // No writer runs, so the insert day of the record, 20796, is closed once it has ended.
    let stopped = "UPDATE collect_stop SET clean = true";
    rig.db.postgres().batch_execute(stopped).await.unwrap();
    let now = 20_797 * DAY + DAY / 2;
    rig.quiet(&keep, now - DAY).await;
    let free = rig.number("SELECT min(free_space) FROM system.disks").await;
    let round = async |disk_free_min: u64| {
        let job = Job {
            disk_free_min: DiskFreeMin::Bytes(disk_free_min),
            ..rig.job()
        };
        keep::round(job, &keep, at(now)).await.unwrap()
    };
    let behind: Vec<&str> = (statistics::TABLES.iter())
        .filter(|table| table.by != By::Month)
        .map(|table| table.table)
        .collect();
    let waits = Round::Waits(behind.clone());
    assert_eq!(round(free / 3 * 2).await, waits);
    let Round::Done(goes) = round(u64::MAX / 4).await else {
        panic!("the round waits for a day that stands still")
    };
    assert_eq!(goes.removed.unwrap().0, month("2026-01"));
    assert_eq!(goes.not_counted_by, behind);
}

// Property (restricted: a full disk): past the history guard a removal waits for no table whose last run failed, nor for one
// that reads it: such a day may never come, and live stops at the next guard. Only a day that comes holds the month. Source
// of truth: docs/spec/flow.md#disk ("live stops" at the collection guard), the failures written here as the day job writes
// them, and what each step reads (docs/spec/statistics.md#day-job).
#[tokio::test]
async fn waits_for_no_day_that_fails() {
    let rig = Rig::new().await;
    let keep = months(4);
    let pg = rig.db.postgres();
    let stopped = "UPDATE collect_stop SET clean = true";
    pg.batch_execute(stopped).await.unwrap();
    let now = 20_797 * DAY + DAY / 2;
    rig.quiet(&keep, now - DAY).await;
    // Every table has the day but these: `relay_lag` and `relay_first` read `write_relay_span`.
    pg.batch_execute(
        "UPDATE derived SET done_ins = 20796 WHERE tbl NOT IN ('write_relay_span', 'relay_lag', 'relay_first')",
    )
    .await
    .unwrap();
    let free = rig.number("SELECT min(free_space) FROM system.disks").await;
    let round = async || {
        let job = Job {
            disk_free_min: DiskFreeMin::Bytes(free / 3 * 2),
            ..rig.job()
        };
        keep::round(job, &keep, at(now)).await.unwrap()
    };
    let behind = vec!["write_relay_span", "relay_lag", "relay_first"];
    assert_eq!(round().await, Round::Waits(behind.clone()));
    pg.batch_execute(
        "INSERT INTO job (name, state, checkpoint) VALUES ('failed:write_relay_span', 'done', \
         '{\"day\": {\"since_ms\": 1, \"tries\": 3, \"tried_ms\": 1, \"why\": \"memory\", \"reason\": \"r\"}}')",
    )
    .await
    .unwrap();
    let Round::Done(goes) = round().await else {
        panic!("the round waits for a day that fails each time")
    };
    assert_eq!(goes.removed.unwrap().0, month("2026-01"));
    assert_eq!(goes.not_counted_by, behind);
}

/// Returns once a session waits for the table `governor`, which `pg` holds.
async fn asked(pg: &tokio_postgres::Client) {
    let wait = async {
        loop {
            let waits: bool = pg
                .query_one(
                    "SELECT EXISTS (SELECT 1 FROM pg_locks WHERE relation = 'governor'::regclass AND NOT granted \
                     AND database = (SELECT oid FROM pg_database WHERE datname = current_database()))",
                    &[],
                )
                .await
                .unwrap()
                .get(0);
            if waits {
                return;
            }
        }
    };
    // A round that never asks turns the test red instead of hanging the gate.
    tokio::time::timeout(Duration::from_secs(1_800), wait)
        .await
        .unwrap();
}

// Property: a removal waits for the go-ahead of the governor, but a disk guard, which holds that back too, does not hold
// the removal: on a disk below every guard, whose engine refuses what comes, the month goes. Source of truth:
// docs/spec/flow.md#disk ("Dropping whole partitions … runs under every guard, also the collection guard"), and
// `prune_log`.
#[tokio::test]
async fn runs_under_the_disk_guards() {
    let rig = Rig::new().await;
    let keep = months(4);
    rig.quiet(&keep, JULY).await;
    let full = Job {
        disk_free_min: DiskFreeMin::Bytes(u64::MAX / 4),
        ..rig.job()
    };
    rig.db.refuse_inserts_under(u64::MAX / 4).await;
    let held = go::go_ahead(full.store, full.disk_free_min).await;
    assert_eq!(held, Bulk::Stop);
    let round = done(full, &keep, JULY + DAY).await;
    assert_eq!(round.removed.unwrap().0, month("2026-01"));
    rig.holds_all_but(&["202601"]).await;
}
