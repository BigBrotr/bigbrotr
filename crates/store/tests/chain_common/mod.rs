//! The helpers that the test binaries `chain_1` to `chain_5` share: the writer and the chain on the engines of
//! compose.yaml (docs/spec/flow.md#epoch, docs/spec/data.md#write-chain). The tests are split into five binaries so
//! that the CI shares of `tools/gate` balance them (#1586).

// Each test binary uses a part of this module.
#![allow(dead_code)]

use std::sync::{Arc, OnceLock};
use std::time::Duration;

use bigbrotr_core::doc::TransitionState;
use bigbrotr_core::permit::{Permit, Pool, PoolKind};
use bigbrotr_core::session::Status;
use bigbrotr_core::url::canonical;
use bigbrotr_core::verify::{Admitted, admit};
use bigbrotr_core::{Access, Event, KindPolicy, Level, Method, Received, RelayId, SessionId};
use bigbrotr_store::chain::{Inputs, Item, Quota};
use bigbrotr_store::dedupe::Seen;
use bigbrotr_store::ops::{LOCATORS, doctor};
use bigbrotr_store::testkit::{self, Manual, TempDb};
use bigbrotr_store::writer::{
    Ack, Acked, Change, Cold, ColdBytes, CursorMove, Epoch, Hot, Most, Retention, SessionMethod,
    SessionRow, Transition, Writer,
};
use sha2::{Digest, Sha256};

/// 2026-12-09 23:59:59.900 UTC, the last 100 ms of day 20796: every commit of these tests runs on a later day.
pub(crate) const SEAL_MS: i64 = 1_796_860_799_900;
pub(crate) const SEAL_DAY: u16 = 20_796;
/// The W of the producer at that seal: 5 min earlier, so a test that finds the seal time as W fails.
pub(crate) const W_MS: i64 = SEAL_MS - 300_000;

/// The steps of the chain, in order, by the table each one inserts into; `batch` is the PostgreSQL transaction.
pub(crate) const STEPS: [&str; 8] = [
    "relays",
    "by_arrival",
    "events",
    "sightings",
    "id_index",
    "tags",
    "sessions",
    "batch",
];

pub(crate) fn policy() -> &'static KindPolicy {
    static POLICY: OnceLock<KindPolicy> = OnceLock::new();
    POLICY.get_or_init(|| KindPolicy::all(Level::Full))
}

/// The copy of `e` that `relay` served, through the one door to the writer.
pub(crate) fn copy(e: &Event, relay: RelayId, recv_ms: i64) -> Admitted {
    let raw = e.to_json();
    let len = u64::try_from(raw.len()).unwrap();
    let r = Received {
        relay,
        session: SessionId(1_000),
        method: Method::Req,
        access: bigbrotr_core::Access::Anon,
        raw: raw.into(),
        recv_ms,
        permit: Pool::new(len, 0, 0).try_take(PoolKind::Live, len).unwrap(),
    };
    admit(&r, policy(), 1 << 20, |_| None).unwrap()
}

/// The permit of a copy that the test sends to the chain, from a pool of its own: the test counts no pool. The chain
/// shrinks it to the bytes of the rows, which are less than 1 MiB here.
pub(crate) fn permit() -> Permit {
    Pool::new(1 << 20, 0, 0)
        .try_take(PoolKind::Live, 1 << 20)
        .unwrap()
}

/// `n` relays in the registry of `db`, ids in the order of their URLs.
pub(crate) async fn relays(db: &TempDb, n: usize) -> Vec<RelayId> {
    relays_of(db, "example.com", n).await
}

/// `relays` on hosts under `domain`: with a domain of its own, an epoch has relays and hosts that no epoch before it
/// wrote, so each step of its chain has a row to send.
pub(crate) async fn relays_of(db: &TempDb, domain: &str, n: usize) -> Vec<RelayId> {
    let mut out = Vec::new();
    for i in 0..n {
        let url = canonical(&format!("wss://relay{i}.{domain}")).unwrap();
        out.push(db.store().relay_id(&url, "operator").await.unwrap());
    }
    out
}

/// The copy of `e` that `relay` served, admitted as a known id whose signature fingerprint matches: `admit` checks
/// the id and not the signature (docs/spec/collect.md#verification-chain, step 8), so `e` may carry the signature of
/// other content. The store tests have no signer, and the writer stores what `admit` passed.
pub(crate) fn known_copy(e: &Event, relay: RelayId, recv_ms: i64) -> Admitted {
    known_copy_at(e, relay, recv_ms, Level::Full)
}

/// `known_copy` with every kind at `level`.
pub(crate) fn known_copy_at(e: &Event, relay: RelayId, recv_ms: i64, level: Level) -> Admitted {
    let raw = e.to_json();
    let len = u64::try_from(raw.len()).unwrap();
    let r = Received {
        relay,
        session: SessionId(1_000),
        method: Method::Req,
        access: bigbrotr_core::Access::Anon,
        raw: raw.into(),
        recv_ms,
        permit: Pool::new(len, 0, 0).try_take(PoolKind::Live, len).unwrap(),
    };
    let digest: [u8; 32] = Sha256::digest(e.sig).into();
    let policy = KindPolicy::all(level);
    admit(&r, &policy, 1 << 20, |_| digest[..8].try_into().ok()).unwrap()
}

/// One epoch of a REQ walk: every event served by every relay, each relay's final `ok` session over the window,
/// and its cursor at the oldest `created_at` of the window.
pub(crate) fn walk(number: u64, events: &[Event], relays: &[RelayId], first_session: u64) -> Epoch {
    walk_of(testkit::epoch(number), events, relays, first_session, copy)
}

/// `walk` in an epoch with provenance `off`: the first copy of each event brings its body, the others are counted.
pub(crate) fn walk_off(
    number: u64,
    events: &[Event],
    relays: &[RelayId],
    first_session: u64,
) -> Epoch {
    let mut epoch = testkit::epoch(number);
    testkit::provenance_off(&mut epoch);
    walk_of(epoch, events, relays, first_session, copy)
}

/// `walk` into `epoch`, with the copies made by `admitted`.
pub(crate) fn walk_of(
    mut epoch: Epoch,
    events: &[Event],
    relays: &[RelayId],
    first_session: u64,
    admitted: fn(&Event, RelayId, i64) -> Admitted,
) -> Epoch {
    for (i, e) in events.iter().enumerate() {
        for (k, &r) in relays.iter().enumerate() {
            let recv = 1_796_860_000_000 + i64::try_from(i * 10 + k).unwrap();
            epoch.push(admitted(e, r, recv), Seen::New);
        }
    }
    let t_from = events.iter().map(|e| e.created_at).min().unwrap_or(0);
    let t_to = events.iter().map(|e| e.created_at).max().unwrap_or(0) + 1;
    for (k, &r) in relays.iter().enumerate() {
        epoch.push_session(session(
            first_session + u64::try_from(k).unwrap(),
            r,
            t_from,
            t_to,
            Status::Ok,
        ));
        epoch.push_cursor(CursorMove {
            relay: r,
            pos: Change::Set(i64::try_from(t_from).unwrap()),
            pinned: Change::Keep,
        });
    }
    testkit::seal(&mut epoch, SEAL_MS, W_MS);
    epoch
}

pub(crate) fn session(
    id: u64,
    relay: RelayId,
    t_from: u64,
    t_to: u64,
    status: Status,
) -> SessionRow {
    SessionRow {
        id: SessionId(id),
        relay,
        access: Access::Anon,
        method: SessionMethod::Req,
        filter: "{}".to_owned(),
        t_from,
        t_to,
        started_ms: 1_796_860_000_000,
        ended_ms: if status == Status::Open { 0 } else { ENDED_MS },
        found: 0,
        missing: 0,
        remote_ids: 0,
        bytes: 0,
        messages: 0,
        pages: 1,
        rejected: vec![("bad_sig".to_owned(), 1)],
        unserved: Vec::new(),
        tls: true,
        status,
        compared: 0,
        missing_known: 0,
    }
}

/// The end of the sessions of `session`.
pub(crate) const ENDED_MS: i64 = 1_796_860_700_000;

/// The start and the end of a session of `retention`.
pub(crate) const MINUTE: (i64, i64) = (ENDED_MS - 60_000, ENDED_MS);

/// The transition of `e` on `relay` that `session` found, `at_ms` its start: it ran for a minute.
pub(crate) fn transition(
    e: &Event,
    relay: RelayId,
    session: u64,
    at_ms: i64,
    state: TransitionState,
) -> Transition {
    Transition {
        created_at: e.created_at,
        id: e.id,
        relay,
        at_ms,
        ended_ms: at_ms + 60_000,
        state,
        session: SessionId(session),
    }
}

/// The horizon `[t_from, t_min)` that `session` found on `relay`, with `n` ids of the local set in it.
pub(crate) fn retention(
    relay: RelayId,
    session: u64,
    (t_from, t_min): (u64, u64),
    n: u64,
) -> Retention {
    Retention {
        relay,
        at_ms: MINUTE.0,
        ended_ms: MINUTE.1,
        session: SessionId(session),
        access: Access::Anon,
        t_from,
        t_min,
        n,
        skipped: vec![(20_000, 29_999)],
    }
}

/// A row of `transitions`: `created_at`, the id as lower hex, the relay, `at` and `ended` in milliseconds, the state and
/// the session.
pub(crate) type TransitionOf = (u64, String, u32, i64, i64, String, u64);

/// `transition` as the row that it leaves.
pub(crate) fn transition_row(t: &Transition) -> TransitionOf {
    let state = match t.state {
        TransitionState::Gone => "gone",
        TransitionState::Back => "back",
    };
    (
        t.created_at,
        hex::encode(t.id.0),
        t.relay.0,
        t.at_ms,
        t.ended_ms,
        state.to_owned(),
        t.session.0,
    )
}

/// The rows of `transitions` after the merge, in the order of the key.
pub(crate) async fn transitions(db: &TempDb) -> Vec<TransitionOf> {
    db.clickhouse()
        .query(
            "SELECT created_at, lower(hex(id)), relay, toUnixTimestamp64Milli(at), toUnixTimestamp64Milli(ended), \
                    toString(state), session \
             FROM transitions FINAL ORDER BY created_at, id, relay, at",
        )
        .fetch_all()
        .await
        .unwrap()
}

/// The rows of `retention`, equal ones as one: the relay, `at` and `ended` in milliseconds, the session, the access,
/// `t_from`, `t_min` and `n`.
pub(crate) async fn retentions(db: &TempDb) -> Vec<(u32, (i64, i64), u64, String, u64, u64, u64)> {
    db.clickhouse()
        .query(
            "SELECT relay, toUnixTimestamp64Milli(at), toUnixTimestamp64Milli(ended), session, toString(access), \
                    t_from, t_min, n FROM retention FINAL \
             ORDER BY ALL",
        )
        .fetch_all()
        .await
        .unwrap()
        .into_iter()
        .map(|(relay, at, ended, session, access, t_from, t_min, n)| {
            (relay, (at, ended), session, access, t_from, t_min, n)
        })
        .collect()
}

pub(crate) async fn refuse(db: &TempDb, step: &str) {
    if step == "batch" {
        db.refuse_insert_postgres("batch").await;
    } else {
        db.revoke_insert(step).await;
    }
}

pub(crate) async fn allow(db: &TempDb, step: &str) {
    if step == "batch" {
        db.allow_insert_postgres("batch").await;
    } else {
        db.grant_insert(step).await;
    }
}

/// From now on ClickHouse takes each insert into the locator `table` and keeps no row of it, until `keep` puts the table
/// back.
pub(crate) async fn swallow(db: &TempDb, table: &str) {
    for sql in [
        format!("RENAME TABLE {table} TO {table}_own"),
        format!("CREATE TABLE {table} AS {table}_own ENGINE = Null"),
    ] {
        db.clickhouse().query(&sql).execute().await.unwrap();
    }
}

pub(crate) async fn keep(db: &TempDb, table: &str) {
    for sql in [
        format!("DROP TABLE {table}"),
        format!("RENAME TABLE {table}_own TO {table}"),
    ] {
        db.clickhouse().query(&sql).execute().await.unwrap();
    }
}

pub(crate) async fn ch_count(db: &TempDb, sql: &str) -> u64 {
    db.clickhouse().query(sql).fetch_one().await.unwrap()
}

pub(crate) async fn pg_count(db: &TempDb, sql: &str) -> i64 {
    db.postgres().query_one(sql, &[]).await.unwrap().get(0)
}

/// `sightings_without_event`: a sighting whose id has no body (docs/spec/data.md#write-chain).
pub(crate) async fn sightings_without_event(db: &TempDb) -> u64 {
    ch_count(
        db,
        "SELECT count() FROM sightings LEFT ANTI JOIN events USING id",
    )
    .await
}

/// Every row of both engines, after the merge, as the bytes of TSV (binary columns as they are): equal dumps are
/// equal records. The discovery time of a relay is the time of `relay_id` and the chain time a measure, so neither
/// is compared.
pub(crate) async fn dump(db: &TempDb) -> Vec<(String, Vec<u8>)> {
    let mut out = Vec::new();
    for (table, columns) in [
        ("relays", "* EXCEPT (discovered_at)"),
        ("by_arrival", "*"),
        ("events", "*"),
        ("sightings", "*"),
        ("id_index", "*"),
        ("tags", "*"),
        ("sessions", "*"),
    ] {
        let text = db
            .clickhouse()
            .query(&format!("SELECT {columns} FROM {table} FINAL ORDER BY ALL"))
            .fetch_bytes("TSV")
            .unwrap()
            .collect()
            .await
            .unwrap();
        out.push((table.to_owned(), text.to_vec()));
    }
    for sql in [
        "SELECT epoch::text, writer, w::text, ins::text, rows::text FROM batch ORDER BY epoch",
        "SELECT relay::text, pos::text, coalesce(pinned::text, '') FROM cursor ORDER BY relay",
    ] {
        let rows = db.postgres().query(sql, &[]).await.unwrap();
        let text: Vec<String> = rows
            .iter()
            .map(|r| {
                (0..r.len())
                    .map(|i| r.get::<_, String>(i))
                    .collect::<Vec<_>>()
                    .join("\t")
            })
            .collect();
        out.push((sql.to_owned(), text.join("\n").into_bytes()));
    }
    out
}

/// The invariants that `bigbrotr doctor` finds on `db`, on every day: the checks of lane store-ops, apart from the writer.
/// On the first day of 1970 no day is closed, so it reads them all as one range; `--full` reads one month at a time, which
/// takes minutes on the 242 partitions of a hostile epoch.
pub(crate) async fn invariants(db: &TempDb) -> Vec<(&'static str, u64)> {
    // The doctor judges no database that waits for `migrate`.
    db.make_views().await;
    let args = doctor::Args {
        today: 0,
        ..doctor::Args::waiting(Duration::from_secs(300))
    };
    let doc = doctor::run_with(db.store(), args).await.unwrap();
    assert!(
        doc.invariants_part.is_none() && doc.invariants_not_checked.is_none(),
        "a day or a part of one was not read: {:?}, {:?}",
        doc.invariants_part,
        doc.invariants_not_checked
    );
    doc.invariants.unwrap().list().to_vec()
}

/// The invariants above that are not 0.
pub(crate) async fn broken(db: &TempDb) -> Vec<(&'static str, u64)> {
    invariants(db)
        .await
        .into_iter()
        .filter(|(_, n)| *n > 0)
        .collect()
}

/// The gap of `relay` starts at `pos`.
pub(crate) fn gap(relay: RelayId, pos: i64) -> CursorMove {
    CursorMove {
        relay,
        pos: Change::Set(pos),
        pinned: Change::Keep,
    }
}

/// The copy of `e` that `relay` served, admitted at `level`.
pub(crate) fn copy_at(e: &Event, relay: RelayId, level: Level) -> Admitted {
    let raw = e.to_json();
    let len = u64::try_from(raw.len()).unwrap();
    let r = Received {
        relay,
        session: SessionId(1_000),
        method: Method::Req,
        access: bigbrotr_core::Access::Anon,
        raw: raw.into(),
        recv_ms: 1_796_860_000_000,
        permit: Pool::new(len, 0, 0).try_take(PoolKind::Live, len).unwrap(),
    };
    admit(&r, &KindPolicy::all(level), 1 << 20, |_| None).unwrap()
}

/// The backend of this database that waits on a lock.
pub(crate) async fn waiting(db: &TempDb) -> i32 {
    loop {
        let rows = db
            .postgres()
            .query(
                "SELECT pid FROM pg_stat_activity WHERE datname = current_database() \
                 AND wait_event_type = 'Lock' AND pid <> pg_backend_pid()",
                &[],
            )
            .await
            .unwrap();
        if let Some(r) = rows.first() {
            return r.get(0);
        }
    }
}

/// The events that the random epochs take their copies from: large enough that most epochs bring new bodies,
/// and later ones also known ids.
pub(crate) const POOL: usize = 2_000;

/// 2026-12-10 00:00:00 UTC: the clock of the cold tests, so 2026-12 and 2026-11 are the hot months.
pub(crate) const CLOCK0: i64 = 1_796_860_800_000;
/// The receive time of the first row of a cold test.
pub(crate) const RECV0: i64 = CLOCK0 - 3_600_000;

/// The first second of each month, a partition number of the events DDL; a second inside each overflow
/// partition. Source of truth: ClickHouse.
pub(crate) async fn month_starts(db: &TempDb, months: &[u32]) -> Vec<u64> {
    let starts: Vec<u64> = db
        .clickhouse()
        .query(
            "SELECT arrayMap(m -> multiIf(m = 0, 1500000000, m = 1, 2300000000, \
             toUInt64(toUnixTimestamp(makeDateTime(intDiv(m, 100), m % 100, 1, 0, 0, 0, 'UTC')))), ?)",
        )
        .bind(months)
        .fetch_one()
        .await
        .unwrap();
    starts
}

/// The second after `start`, on a clock.
pub(crate) fn second_ms(start: u64) -> i64 {
    i64::try_from(start).unwrap() * 1_000 + 1_000
}

/// An event `n` of the month that starts at `start`, with `size` bytes of content and one `t` tag; its id is the
/// id of that content.
pub(crate) fn month_event(base: &Event, start: u64, n: usize, size: usize) -> Event {
    let mut e = base.clone();
    e.created_at = start + u64::try_from(n % 86_400).unwrap();
    e.content = format!("{n:08} {}", "x".repeat(size));
    e.tags = vec![vec!["t".to_owned(), "cold".to_owned()]];
    e.id = e.computed_id();
    e
}

pub(crate) fn id_hex(e: &Event) -> String {
    hex::encode_upper(e.id.0)
}

/// The `pinned` time of `relay`.
pub(crate) async fn pinned_of(db: &TempDb, relay: RelayId) -> Option<i64> {
    db.postgres()
        .query_opt(
            "SELECT pinned FROM cursor WHERE relay = $1",
            &[&i32::try_from(relay.0).unwrap()],
        )
        .await
        .unwrap()
        .and_then(|r| r.get(0))
}

/// The chain of the live lane alone on the engines, with the clock and the hot months of the test.
pub(crate) struct Run {
    pub(crate) tx: tokio::sync::mpsc::Sender<bigbrotr_store::chain::Item>,
    pub(crate) acks: tokio::sync::watch::Receiver<Option<Ack>>,
    pub(crate) clock: Manual,
    pub(crate) deadline: tokio::sync::watch::Receiver<Option<i64>>,
    pub(crate) cold: tokio::sync::watch::Receiver<ColdBytes>,
    /// What each acknowledged epoch tells, as collect gets it.
    pub(crate) acked: tokio::sync::mpsc::UnboundedReceiver<Acked>,
    /// `Writer::chain_running` of the chain's writer; a test takes it to drop it.
    pub(crate) running: Option<tokio::sync::watch::Receiver<Option<std::time::SystemTime>>>,
    pub(crate) chain: tokio::task::JoinHandle<Result<(), bigbrotr_store::Error>>,
    pub(crate) last: u64,
    pub(crate) registry: prometheus_client::registry::Registry,
}

impl Run {
    pub(crate) async fn start(db: &TempDb, clock_ms: i64, cold_quota: u64) -> Run {
        Run::start_hot(db, clock_ms, cold_quota, Hot::Recent).await
    }

    /// `start` with other hot months.
    pub(crate) async fn start_hot(db: &TempDb, clock_ms: i64, cold_quota: u64, hot: Hot) -> Run {
        Run::of(db, db.writer().await, clock_ms, cold_quota, hot).await
    }

    /// The chain of `w`, of either lane.
    pub(crate) async fn of(
        db: &TempDb,
        w: Writer,
        clock_ms: i64,
        cold_quota: u64,
        hot: Hot,
    ) -> Run {
        Run::with_most(db, w, clock_ms, cold_quota, hot, Most::default()).await
    }

    /// `of`, whose epochs have at most `most`.
    pub(crate) async fn with_most(
        db: &TempDb,
        w: Writer,
        clock_ms: i64,
        cold_quota: u64,
        hot: Hot,
        most: Most,
    ) -> Run {
        let clock = Manual::new(clock_ms);
        let (told, acked) = tokio::sync::mpsc::unbounded_channel();
        let mut registry = prometheus_client::registry::Registry::default();
        let metrics = bigbrotr_store::metrics::register(&mut registry);
        let w = w.with_metrics(metrics).with_inputs(Inputs {
            hot,
            cold_quota: Quota::new(cold_quota),
            clock: Arc::new(clock.clone()),
            most,
        });
        let cold = w.cold();
        let running = Some(w.chain_running());
        let (tx, rx) = tokio::sync::mpsc::channel(64);
        let (acks_tx, acks) = tokio::sync::watch::channel(None);
        let last =
            u64::try_from(pg_count(db, "SELECT coalesce(max(epoch), 0) FROM batch").await).unwrap();
        let chain = tokio::spawn(testkit::one_lane_to(rx, w, acks_tx, told));
        Run {
            tx,
            acks,
            deadline: clock.deadline(),
            clock,
            cold,
            acked,
            running,
            chain,
            last,
            registry,
        }
    }

    /// The value of the gauge `name` of the writer's registry.
    pub(crate) fn gauge(&self, name: &str) -> u64 {
        let mut text = String::new();
        prometheus_client::encoding::text::encode(&mut text, &self.registry).unwrap();
        text.lines()
            .find_map(|l| l.strip_prefix(&format!("{name} "))?.parse().ok())
            .unwrap_or_else(|| panic!("{name}: {text}"))
    }

    pub(crate) async fn send(&self, item: bigbrotr_store::chain::Item) {
        self.tx.send(item).await.unwrap();
    }

    /// Waits until the chain has taken every item sent: it takes each one whole when it receives it, and the
    /// test runtime has one thread.
    pub(crate) async fn settle(&self) {
        while self.tx.capacity() < self.tx.max_capacity() {
            tokio::task::yield_now().await;
        }
    }

    /// The time at which the open epoch is due, as the chain asks its clock.
    pub(crate) async fn deadline(&mut self) -> i64 {
        self.settle().await;
        let due = *self.deadline.wait_for(Option::is_some).await.unwrap();
        due.unwrap()
    }

    /// The number of the next epoch when the chain seals it at `at` (docs/spec/flow.md#epoch-number, rule 1): that
    /// millisecond, or 1 above the last epoch when that is higher.
    pub(crate) fn number(&self, at: i64) -> u64 {
        u64::try_from(at).unwrap().max(self.last + 1)
    }

    /// Sets the clock to `at`, at or after the deadline of the open epoch, and waits for its acknowledgement.
    pub(crate) async fn epoch_at(&mut self, at: i64) -> Ack {
        let due = self.deadline().await;
        assert!(at >= due, "{at} before the deadline {due}");
        self.clock.set(at);
        let want = self.number(at);
        let ack = *self
            .acks
            .wait_for(|a| a.is_some_and(|a| a.epoch >= want))
            .await
            .unwrap();
        let ack = ack.unwrap();
        assert_eq!(ack.epoch, want);
        self.last = want;
        ack
    }

    pub(crate) async fn epoch(&mut self) -> Ack {
        let due = self.deadline().await;
        self.epoch_at(due).await
    }

    /// The clean stop: the chain writes every cold and held row, then returns.
    pub(crate) async fn stop(self) {
        drop(self.tx);
        self.chain.await.unwrap().unwrap();
    }

    /// The unclean stop: whatever the chain holds is lost.
    pub(crate) async fn crash(self) {
        self.chain.abort();
        let _ = self.chain.await;
    }
}

/// The copies of `cold_flush_and_session_order`: each of a new event of its month, received 1 ms after the one
/// before.
pub(crate) struct Feed {
    pub(crate) months: Vec<u32>,
    pub(crate) starts: Vec<u64>,
    pub(crate) base: Event,
    pub(crate) n: usize,
    pub(crate) recv: i64,
}

impl Feed {
    pub(crate) fn copy(&mut self, relay: RelayId, month: u32, size: usize) -> (Item, i64) {
        self.n += 1;
        self.recv += 1;
        let at = self.months.iter().position(|&m| m == month).unwrap();
        let e = month_event(&self.base, self.starts[at], self.n, size);
        (
            Item::Copy(known_copy(&e, relay, self.recv), Seen::New, permit()),
            self.recv,
        )
    }
}

/// The writer of the random epochs: the hot months of `CLOCK0`, its own `Cold`.
pub(crate) async fn random_writer(db: &TempDb) -> (Writer, Cold) {
    let w = db.writer().await.with_inputs(Inputs {
        hot: Hot::Recent,
        ..Inputs::default()
    });
    let cold = Cold::of(&w);
    (w, cold)
}

/// The token of `chain_token`, read here with SQL.
pub(crate) async fn token(db: &TempDb) -> String {
    db.postgres()
        .query_one("SELECT token::text FROM chain_token", &[])
        .await
        .unwrap()
        .get(0)
}

/// The user of the dictionary `canon` (docs/spec/security.md#secrets), which an installation has from its files, for the
/// answers that read sightings.
pub(crate) async fn canon_loader(db: &TempDb) {
    let user = "CREATE USER IF NOT EXISTS canon_loader IDENTIFIED WITH no_password HOST IP '127.0.0.1', IP '::1'";
    let grant = format!("GRANT SELECT ON {}.relay_canon TO canon_loader", db.name());
    for sql in [user, &grant] {
        db.clickhouse().query_raw(sql).execute().await.unwrap();
    }
}

/// Every row of the four locators, as TSV.
pub(crate) async fn locators(db: &TempDb) -> [Vec<u8>; 4] {
    let mut out = LOCATORS.map(|_| Vec::new());
    for (rows, locator) in out.iter_mut().zip(LOCATORS) {
        let sql = format!("SELECT * FROM {} FINAL ORDER BY ALL", locator.as_str());
        let mut bytes = db.clickhouse().query(&sql).fetch_bytes("TSV").unwrap();
        *rows = bytes.collect().await.unwrap().to_vec();
    }
    out
}

/// 240,000 events of 5,000 authors in 12 months, the last of them the month of second 1,790,000,000, in one part a month.
pub(crate) async fn a_year_of_others(db: &TempDb) {
    let sql = "INSERT INTO events (kind, pubkey, created_at, id, sig, tags, content, content_len, level, ins) \
               SELECT 1, SHA256(toString(number % 5000)), 1760000000 + number % 12 * 2678400, SHA256(toString(number)), \
                 toFixedString('', 64), [['t', 'other']], '', 0, 'full', 1 FROM numbers(240000)";
    db.clickhouse().query(sql).execute().await.unwrap();
}

/// The time of ClickHouse, for `marks_of_events`.
pub(crate) async fn clock_us(db: &TempDb) -> i64 {
    let sql = "SELECT toUnixTimestamp64Micro(now64(6))";
    db.clickhouse().query(sql).fetch_one().await.unwrap()
}

/// The most granules that one statement since `from_us` opened, of those that read `events`; the granules of the largest
/// month of `events`; and those of all months.
pub(crate) async fn marks_of_events(db: &TempDb, from_us: i64) -> (u64, u64, u64) {
    let read: Vec<u64> = db
        .query_log(
            &format!(
                "SELECT ProfileEvents['SelectedMarks'] FROM system.query_log WHERE current_database = ? \
                 AND type = 'QueryFinish' AND has(tables, concat(current_database, '.events')) \
                 AND event_time_microseconds >= fromUnixTimestamp64Micro({from_us}) AND query_kind IN ('Select', 'Insert')"
            ),
            1,
        )
        .await;
    let (month, all) = db
        .clickhouse()
        .query(
            "SELECT max(marks), sum(marks) FROM (SELECT sum(marks) AS marks FROM system.parts \
             WHERE database = currentDatabase() AND table = 'events' AND active GROUP BY partition_id)",
        )
        .fetch_one()
        .await
        .unwrap();
    (read.into_iter().max().unwrap(), month, all)
}

/// Four small events of one author, one kind and one tag, a few seconds apart: `large_neighbours` lie between them.
pub(crate) fn small_events() -> Vec<Event> {
    let mut events = bigbrotr_replay::fixtures::synthetic(4);
    let (pubkey, kind, first) = (events[0].pubkey, events[0].kind, events[0].created_at);
    for (e, n) in events.iter_mut().zip(0..) {
        (e.pubkey, e.kind, e.created_at) = (pubkey, kind, first + 3 * n);
        e.tags = vec![vec!["t".to_owned(), "own".to_owned()]];
        e.id = e.computed_id();
    }
    events
}

/// 20 events of others beside `e` in the order of the key of `events`, each with more than 1 MB of tags.
pub(crate) async fn large_neighbours(db: &TempDb, e: &Event) {
    let sql = format!(
        "INSERT INTO events (kind, pubkey, created_at, id, tags, content_len, level, ins) \
         SELECT {}, unhex('{}'), {} - 10 + number, toFixedString(unhex(hex(sipHash128(number))), 32), \
                arrayMap(i -> ['p', lower(hex(sipHash128(number, i, 1))) || lower(hex(sipHash128(number, i, 2)))], \
                         range(16000)), 0, 'full', {SEAL_DAY} FROM numbers(20)",
        e.kind.0,
        hex::encode(e.pubkey.0),
        e.created_at,
    );
    db.clickhouse().query(&sql).execute().await.unwrap();
}

/// The most bytes that a statement read which made rows of `tags` from `events`.
pub(crate) async fn read_for_tags(db: &TempDb) -> u64 {
    let sql = "SELECT max(read_bytes) FROM system.query_log WHERE type = 'QueryFinish' AND current_database = ? \
               AND startsWith(query, 'INSERT INTO tags (name')";
    db.query_log::<u64>(sql, 1).await[0]
}

/// The chain id of `table` in the live lane, in the form of docs/spec/data.md#writer-stopped, built here.
pub(crate) fn chain_id(db: &TempDb, table: &str, token: &str) -> String {
    format!("chain:{}:{table}:live:{token}", db.name())
}

/// The queries with the id `id` that run, as the admin user reads `system.processes`.
pub(crate) async fn running(db: &TempDb, id: &str) -> u64 {
    db.clickhouse()
        .query("SELECT count() FROM system.processes WHERE query_id = ?")
        .bind(id)
        .fetch_one()
        .await
        .unwrap()
}

/// The earlier query of a test with the id `id` that runs, by its text (`sleepEachRow`), as the admin user reads
/// `system.processes`. The `SELECT 1` of a stop carries the same id, and the server lists it until a moment after
/// its answer (#1518: the entry goes when the server has sent the answer and logged the query), so a count of the
/// id alone can still find that `SELECT 1`, which writes nothing.
pub(crate) async fn earlier_running(db: &TempDb, id: &str) -> u64 {
    db.clickhouse()
        .query("SELECT count() FROM system.processes WHERE query_id = ? AND position(query, 'sleepEachRow') > 0")
        .bind(id)
        .fetch_one()
        .await
        .unwrap()
}

/// Waits until a query with the id `id` runs: the server lists a query some time after its client sent it. `task`
/// sends it; a task that ends first (the query failed, or was done) is the failure, so the wait is for a fact on
/// either side and has no wall-clock bound.
pub(crate) async fn until_running<T>(db: &TempDb, id: &str, task: &tokio::task::JoinHandle<T>) {
    while running(db, id).await != 1 {
        assert!(
            !task.is_finished(),
            "the query {} ended before it ran",
            id.len()
        );
    }
}

/// Makes the PostgreSQL table `table` (`n integer`) and holds it locked in a session on a thread of its own, until the
/// returned sender goes. The thread ends the session then, also when the test panics: the runtime of the test
/// polls no task while it drops the database, and that drop waits for every insert that waits on the lock.
async fn hold_locked(db: &TempDb, table: String) -> tokio::sync::oneshot::Sender<()> {
    let url = db.postgres_url();
    let (locked, is_locked) = tokio::sync::oneshot::channel();
    let (release, released) = tokio::sync::oneshot::channel::<()>();
    std::thread::spawn(move || {
        let rt = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap();
        rt.block_on(async move {
            let (pg, connection) = tokio_postgres::connect(&url, tokio_postgres::NoTls)
                .await
                .unwrap();
            let connection = tokio::spawn(connection);
            // Two requests: one with BEGIN would make the CREATE a part of the held transaction.
            pg.batch_execute(&format!("CREATE TABLE {table} (n integer)"))
                .await
                .unwrap();
            pg.batch_execute(&format!(
                "BEGIN; LOCK TABLE {table} IN ACCESS EXCLUSIVE MODE"
            ))
            .await
            .unwrap();
            let _ = locked.send(());
            let _ = released.await;
            drop(pg);
            let _ = connection.await;
        });
    });
    is_locked
        .await
        .unwrap_or_else(|_| panic!("the lock session ended before its lock"));
    release
}

/// Holds each insert into `table` after it has read its rows and before one of them lands, from here until the returned
/// sender goes: a constraint asks a dictionary for each block, and the dictionary asks a PostgreSQL table that a session
/// of this test holds locked. A row of the insert is there after the hold, whatever a removal took meanwhile.
/// `key` (SQL): a number of a row.
pub(crate) async fn hold_landing(
    db: &TempDb,
    table: &str,
    key: &str,
) -> tokio::sync::oneshot::Sender<()> {
    let pg: tokio_postgres::Config = db.postgres_url().parse().unwrap();
    let password = String::from_utf8(pg.get_password().unwrap().to_vec()).unwrap();
    let (name, user) = (db.name(), pg.get_user().unwrap());
    let release = hold_locked(db, format!("{table}_hold")).await;
    for sql in [
        format!(
            "CREATE DICTIONARY {table}_hold (n UInt64, one UInt8 EXPRESSION 1) PRIMARY KEY n \
             SOURCE(POSTGRESQL(HOST 'postgres' PORT 5432 USER '{user}' PASSWORD '{password}' DB '{name}' \
             TABLE '{table}_hold')) LAYOUT(DIRECT())"
        ),
        format!(
            "GRANT dictGet ON {name}.{table}_hold TO {}",
            db.user("collect")
        ),
        // Of the row, so the engine asks for each block; true for any answer.
        format!(
            "ALTER TABLE {table} ADD CONSTRAINT held \
             CHECK dictHas('{name}.{table}_hold', toUInt64({key})) >= 0"
        ),
    ] {
        db.clickhouse().query(&sql).execute().await.unwrap();
    }
    release
}

/// Holds each insert into `table` that has a row with `rows` (SQL), from here until the returned sender goes: a view of
/// the table writes into a PostgreSQL table that a session of this test holds locked, so the insert waits on that lock,
/// never on a clock (an insert delay of the table runs out under load, and KILL does not end it).
pub(crate) async fn hold_inserts(
    db: &TempDb,
    table: &str,
    rows: &str,
) -> tokio::sync::oneshot::Sender<()> {
    let release = hold_locked(db, format!("{table}_hold")).await;
    // The PostgreSQL of the tests as ClickHouse reaches it on the network of compose.yaml, with the user and the
    // password of BB_TEST_POSTGRES.
    let pg: tokio_postgres::Config = db.postgres_url().parse().unwrap();
    let password = String::from_utf8(pg.get_password().unwrap().to_vec()).unwrap();
    for sql in [
        format!(
            "CREATE TABLE {table}_hold (n Int32) \
             ENGINE = PostgreSQL('postgres:5432', '{}', '{table}_hold', '{}', '{password}')",
            db.name(),
            pg.get_user().unwrap()
        ),
        format!(
            "CREATE MATERIALIZED VIEW {table}_held TO {table}_hold AS SELECT 1 AS n FROM {table} WHERE {rows}"
        ),
    ] {
        db.clickhouse().query(&sql).execute().await.unwrap();
    }
    release
}
