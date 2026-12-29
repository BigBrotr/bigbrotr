//! The census epoch and its chain on the engines of compose.yaml (docs/spec/census.md#storage, docs/spec/code.md#roles,
//! docs/spec/flow.md#path step 11). The writer connects as the user `census`; a fault is a right revoked from that
//! user for real. The checks are SQL written here from the rules of docs/spec/data.md, never read from the writer.
#![allow(clippy::unwrap_used, clippy::panic)]

use std::net::{Ipv4Addr, Ipv6Addr};
use std::sync::Arc;
use std::sync::atomic::{AtomicU32, Ordering};
use std::time::{Duration, UNIX_EPOCH};

use bigbrotr_core::doc::{CheckStatus, Health, Network, RelayState};
use bigbrotr_core::relay_state::{CheckReason, Outcome};
use bigbrotr_core::url::canonical;
use bigbrotr_core::{Access, RelayId, SessionId};
use bigbrotr_store::chain::{self, Inputs};
use bigbrotr_store::disk_sync;
use bigbrotr_store::testkit::{self, INSERT_INTO, Manual, TempDb};
use bigbrotr_store::writer::{
    CensusEpoch, CertRow, CheckKind, CheckRow, Checked, DocRow, Families, Family, HostCopy,
    IpInfoRow, Refused, RelayCopy, Round, RoundRow, SessionMethod, SessionRow, StateLogRow, Tcp,
    Verify,
};

mod lost_answer;
use lost_answer::losing_an_answer;

/// 2026-12-09 22:13:20 UTC: the time of the measured rows.
const T0: i64 = 1_796_854_400_000;

/// The census tables, with the step of the chain that writes each (docs/spec/census.md#storage, the issue order):
/// copies of hosts, then relays; documents, certificates and address data at once; checks and the state log at once;
/// rounds; relay_latest.
const STEPS: [(&str, u8); 9] = [
    ("hosts", 0),
    ("relays", 1),
    ("docs", 2),
    ("certs", 2),
    ("ip_info", 2),
    ("checks", 3),
    ("relay_state_log", 3),
    ("rounds", 4),
    ("relay_latest", 5),
];

fn host(id: u32) -> HostCopy {
    HostCopy {
        id,
        name: format!("h{id}.example.com"),
        network: Network::Clearnet,
    }
}

fn relay(id: u32, host: u32) -> RelayCopy {
    RelayCopy {
        id: RelayId(id),
        url: format!("wss://h{host}.example.com/r{id}"),
        network: Network::Clearnet,
        host,
        norm_version: 1,
        secret_path: false,
        discovered_at_ms: T0 - 86_400_000,
        discovered_source: "seed".to_owned(),
    }
}

/// A census check, `census-v1`; its round and monitor come from the `Round` it is pushed with.
fn check(kind: CheckKind, host: u32, relay: u32, at_ms: i64) -> CheckRow {
    let mut c = CheckRow::new(kind, host, relay, at_ms, CheckStatus::Ok);
    c.method = 1;
    c.ms = Some(120);
    c
}

/// The document `n`, whose name of 32 digits stands for its SHA-256, and the `nip11` check that found it.
fn doc(n: u32, host: u32, relay: u32, at_ms: i64) -> (DocRow, CheckRow) {
    let sha256 = <[u8; 32]>::try_from(format!("{n:032}").as_bytes()).unwrap();
    let mut c = check(CheckKind::Nip11, host, relay, at_ms);
    (c.doc, c.doc_norm) = (Some(sha256), Some(sha256));
    c.conformance = vec!["cors".to_owned(), "type:name".to_owned()];
    c.rule_version = 1;
    let row = DocRow {
        sha256,
        body: format!("{{\"version\":\"{n}\"}}"),
        first_at_ms: at_ms,
        facts: format!("{{\"version\":\"{n}\"}}"),
        rule_version: 1,
    };
    (row, c)
}

/// The certificate of the `ssl` check of `host` at `at_ms`, and the row of the check.
fn cert(host: u32, at_ms: i64) -> (CertRow, CheckRow) {
    let mut ssl = check(CheckKind::Ssl, host, 0, at_ms);
    ssl.port = 443;
    ssl.cert = Some([b'c'; 32]);
    let row = CertRow {
        fingerprint: [b'c'; 32],
        // No UTF-8, as a DER is none.
        der: vec![0x30, 0x82, 0xFF],
        subject_cn: "relay.example".to_owned(),
        san: vec!["relay.example".to_owned(), "*.relay.example".to_owned()],
        issuer_org: "An issuer".to_owned(),
        issuer_cn: "An issuer CA".to_owned(),
        not_before: 1_700_000_000,
        not_after: u32::MAX,
        key_type: "ecdsa-p256".to_owned(),
    };
    (row, ssl)
}

/// The data of the address of the `geo` check of `host` at `at_ms`, and the row of the check.
fn address(host: u32, at_ms: i64) -> (IpInfoRow, CheckRow) {
    let ip = Ipv4Addr::new(192, 0, 2, 1).to_ipv6_mapped();
    let mut geo = check(CheckKind::Geo, host, 0, at_ms);
    geo.ip = Some(ip);
    geo.ip_edition = Some("Test 2027-01-20".to_owned());
    let row = IpInfoRow {
        ip,
        edition: "Test 2027-01-20".to_owned(),
        asn: Some(64_496),
        as_org: "An org".to_owned(),
        prefix: "192.0.2.0/24".to_owned(),
        country: Some(*b"DE"),
        lat: Some(50.5),
        lon: Some(8.25),
        accuracy_km: Some(20),
        cdn: "a-cdn".to_owned(),
    };
    (row, geo)
}

fn round(subjects: u32) -> RoundRow {
    RoundRow {
        started_ms: T0,
        finished_ms: T0 + 60_000,
        canary_ok: true,
        unknown: false,
        subjects,
        families: Some(Families::V4V6),
        vantage: "u0".to_owned(),
        vantage_asn: Some(64_496),
        clock_offset_s: None,
    }
}

fn change(relay: u32, at_ms: i64, round: u32) -> StateLogRow {
    StateLogRow {
        relay: RelayId(relay),
        at_ms,
        from_state: Some(RelayState::Active),
        to_state: Some(RelayState::Active),
        health: Some(Health::Up),
        outcome: Some(Outcome::Answered),
        alias_of: 0,
        reason: "round".to_owned(),
        round,
    }
}

/// One round of three relays on two hosts: an `open` and a `read` row per relay, a failed `open` with its reason, a
/// `nip11` row with its document, a round row, a state change, a validation (round 0), and the `relay_latest` row of
/// each check.
fn fixture() -> CensusEpoch {
    let mut e = CensusEpoch::new();
    e.push_host_copy(host(1)).unwrap();
    e.push_host_copy(host(2)).unwrap();
    e.push_relay_copy(relay(10, 1)).unwrap();
    e.push_relay_copy(relay(11, 1)).unwrap();
    e.push_relay_copy(relay(12, 2)).unwrap();
    let one = Round::open(1, 1);
    let mut checks = Vec::new();
    for (i, (r, h)) in [(10, 1), (11, 1), (12, 2)].into_iter().enumerate() {
        let at = T0 + i64::try_from(i).unwrap() * 1_000;
        checks.push(check(CheckKind::Open, h, r, at));
        checks.push(check(CheckKind::Read, h, r, at + 300));
    }
    checks[4].status = CheckStatus::Fail;
    checks[4].reason = Some(CheckReason::Timeout);
    checks[4].reason_text = "connect timed out".to_owned();
    let (row, nip11) = doc(1, 1, 10, T0 + 20_000);
    e.push_doc(row);
    checks.push(nip11);
    let (cert, ssl) = cert(1, T0 + 40_000);
    e.push_cert(cert);
    checks.push(ssl);
    let (info, geo) = address(1, T0 + 41_000);
    e.push_ip_info(info);
    checks.push(geo);
    let checked: Vec<_> = checks
        .into_iter()
        .map(|c| e.push_check(&one, c).unwrap())
        .collect();
    testkit::push_state_log(&mut e, change(10, T0 + 60_000, 1)).unwrap();
    testkit::push_state_log(
        &mut e,
        StateLogRow {
            from_state: None,
            outcome: None,
            reason: "validated".to_owned(),
            round: 0,
            health: Some(Health::Unknown),
            ..change(12, T0 - 1_000, 0)
        },
    )
    .unwrap();
    e.push_round(one, round(3));
    for c in checked {
        e.push_latest(c, Some(Health::Up));
    }
    e
}

async fn count(db: &TempDb, sql: &str) -> u64 {
    db.clickhouse().query(sql).fetch_one().await.unwrap()
}

/// Every row of the census tables, with no merge (`FINAL` would hide a row written twice), as TSV. A byte
/// that is no printable ASCII is escaped.
async fn dump(db: &TempDb) -> Vec<(&'static str, String)> {
    let mut out = Vec::new();
    for (table, _) in STEPS {
        let text = db
            .clickhouse()
            .query(&format!("SELECT * FROM {table} ORDER BY ALL"))
            .fetch_bytes("TSV")
            .unwrap()
            .collect()
            .await
            .unwrap();
        out.push((table, text.escape_ascii().to_string()));
    }
    out
}

/// The rows that break the order of docs/spec/census.md#storage: a check or a state change whose relay or host has no
/// copy, a relay copy whose host has none, a check whose document has no row, a `relay_latest` row with no `checks` row
/// of the same `(type, host, relay, at, port)`, and a round with fewer stored checks than its subjects (the tests push
/// every check of a round in the epoch of its round row or before).
async fn orphans(db: &TempDb) -> Vec<(&'static str, u64)> {
    const NAMES: [&str; 9] = [
        "check without relay copy",
        "check without host copy",
        "state change without relay copy",
        "relay copy without host copy",
        "check without its document",
        "check without its certificate",
        "check without its address data",
        "latest without check",
        "round with fewer checks than subjects",
    ];
    // One query: the test runs it after each of 400 commits.
    let counts: Vec<u64> = db
        .clickhouse()
        .query(
            "SELECT arrayMap(n -> assumeNotNull(n), [\
             (SELECT count() FROM checks WHERE relay != 0 AND relay NOT IN (SELECT id FROM relays)), \
             (SELECT count() FROM checks WHERE host NOT IN (SELECT id FROM hosts)), \
             (SELECT count() FROM relay_state_log WHERE relay NOT IN (SELECT id FROM relays)), \
             (SELECT count() FROM relays WHERE host NOT IN (SELECT id FROM hosts)), \
             (SELECT count() FROM checks WHERE doc IS NOT NULL AND doc NOT IN (SELECT sha256 FROM docs)), \
             (SELECT count() FROM checks WHERE cert IS NOT NULL AND cert NOT IN (SELECT fingerprint FROM certs)), \
             (SELECT count() FROM checks WHERE ip_edition IS NOT NULL \
              AND (ip, ip_edition) NOT IN (SELECT ip, edition FROM ip_info)), \
             (SELECT count() FROM relay_latest AS l LEFT ANTI JOIN \
              (SELECT toString(type) AS t, host, relay, at, port FROM checks) AS c \
              ON toString(l.type) = c.t AND l.host = c.host AND l.relay = c.relay AND l.at = c.at \
              AND l.port = c.port), \
             (SELECT count() FROM rounds AS r LEFT JOIN (SELECT round, count() AS n FROM checks GROUP BY round) AS c \
              ON r.round = c.round WHERE c.n < r.subjects)])",
        )
        .fetch_one()
        .await
        .unwrap();
    NAMES
        .into_iter()
        .zip(counts)
        .filter(|(_, n)| *n > 0)
        .collect()
}

// Property: a census epoch refused at any step returns an error, writes nothing of the steps after it, and the same
// epoch sent again after the right is back leaves the rows of a run with no fault, row for row and with no merge:
// the plain MergeTree tables hold each row once. Source of truth: the dump of a pair that ran with no fault; the
// rights of the user `census`, revoked for real.
#[tokio::test]
async fn failure_at_each_step_acknowledges_nothing() {
    let want = {
        let db = TempDb::new().await;
        db.census_writer()
            .await
            .commit_census(&mut fixture())
            .await
            .unwrap();
        dump(&db).await
    };
    for (table, at) in STEPS {
        let db = TempDb::new().await;
        let mut w = db.census_writer().await;
        let mut epoch = fixture();
        db.revoke_insert_from("census", table).await;
        let e = w.commit_census(&mut epoch).await.unwrap_err();
        assert!(e.to_string().contains(table), "{table}: {e}");
        for (later, step) in STEPS {
            if step > at {
                assert_eq!(
                    count(&db, &format!("SELECT count() FROM {later}")).await,
                    0,
                    "{table}: {later} written"
                );
            }
        }
        assert_eq!(orphans(&db).await, [], "{table}");
        db.grant_insert_to("census", table).await;
        let ack = w.commit_census(&mut epoch).await.unwrap();
        assert_eq!(ack.rows, 2 + 3 + 3 + 9 + 2 + 1 + 9, "{table}");
        assert_eq!(dump(&db).await, want, "{table}");
    }
}

/// `dump` with equal rows as one: they stand side by side in it.
fn as_one(dump: Vec<(&'static str, String)>) -> Vec<(&'static str, Vec<String>)> {
    let lines = |text: String| {
        let mut lines: Vec<String> = text.split("\\n").map(str::to_owned).collect();
        lines.dedup();
        lines
    };
    dump.into_iter()
        .map(|(table, text)| (table, lines(text)))
        .collect()
}

/// What the census reads of the rows of `fixture`: the evidence, the rounds and the counts of the canary pool.
async fn read_by_the_census(db: &TempDb) -> String {
    let census = db.store_as("census").await;
    let day = Duration::from_secs(86_400);
    let at = UNIX_EPOCH + Duration::from_millis(u64::try_from(T0).unwrap());
    let (from, to) = (at - day, at + day);
    let evidence = census.census_rows(from, to).await.unwrap();
    let rounds = census.rounds(from, to).await.unwrap();
    let canary = census.canary_counts(from, to).await.unwrap();
    assert!(!evidence.is_empty() && !rounds.is_empty() && !canary.is_empty());
    format!("{evidence:?} {rounds:?} {canary:?}")
}

// Property: an epoch is whole after the next try, whatever ClickHouse kept of an insert that failed at its end: all of its
// rows, with the answer lost, which are there twice then and are read as one; or none, as when the new part gets no place.
// ClickHouse would take the second insert for done in both cases if it remembered the first one. Source of truth:
// docs/spec/data.md#equal-rows; the rows of a run with no fault, by SQL and as the census reads them; a proxy that keeps
// the answer for itself, and a mutation that takes the rows and leaves what a table remembers of its inserts.
#[tokio::test]
async fn no_row_is_missing_after_a_lost_answer() {
    let (want, read) = {
        let db = TempDb::new().await;
        let mut w = db.census_writer().await;
        w.commit_census(&mut fixture()).await.unwrap();
        (as_one(dump(&db).await), read_by_the_census(&db).await)
    };
    for table in ["checks", "relay_state_log", "rounds"] {
        for kept in [true, false] {
            let db = TempDb::new().await;
            let (addr, armed) = losing_an_answer(&db, table).await;
            let mut w = db
                .store_through("census", addr)
                .await
                .writer()
                .await
                .unwrap();
            let mut epoch = fixture();
            armed.store(true, Ordering::SeqCst);
            w.commit_census(&mut epoch).await.unwrap_err();
            assert!(!armed.load(Ordering::SeqCst), "{table}: no answer was kept");
            let rows = format!("SELECT count() FROM {table}");
            let first = count(&db, &rows).await;
            assert!(first > 0, "{table}: the rows are there");
            if !kept {
                let take =
                    format!("ALTER TABLE {table} DELETE WHERE 1 SETTINGS mutations_sync = 1");
                db.clickhouse().query(&take).execute().await.unwrap();
                assert_eq!(count(&db, &rows).await, 0, "{table}");
            }
            // The chain sends it again after its wait; ClickHouse can still list the first insert (code 216).
            while w.commit_census(&mut epoch).await.is_err() {}
            let times = if kept { 2 } else { 1 };
            assert_eq!(count(&db, &rows).await, times * first, "{table} {kept}");
            assert_eq!(as_one(dump(&db).await), want, "{table} {kept}");
            assert_eq!(read_by_the_census(&db).await, read, "{table} {kept}");
        }
    }
}

// Property: a view of `checks` that fails after ClickHouse stored the rows gets them when the epoch goes again; `checks` has
// them twice then, equal. Source of truth: docs/spec/data.md#equal-rows; the rows of the table and of a view made here,
// which fails while a table holds a row.
#[tokio::test]
async fn a_view_that_failed_gets_its_rows() {
    let db = TempDb::new().await;
    let run = async |sql: &str| db.clickhouse().query(sql).execute().await.unwrap();
    run("CREATE TABLE fails (n UInt8) ENGINE = MergeTree ORDER BY n").await;
    run("INSERT INTO fails VALUES (1)").await;
    run("CREATE TABLE seen_checks (relay UInt32) ENGINE = MergeTree ORDER BY relay").await;
    run(
        "CREATE MATERIALIZED VIEW seen_view TO seen_checks SQL SECURITY NONE AS SELECT relay FROM checks \
         WHERE throwIf((SELECT count() FROM fails) > 0) = 0",
    )
    .await;
    let mut w = db.census_writer().await;
    let mut epoch = fixture();
    w.commit_census(&mut epoch).await.unwrap_err();
    let rows = "SELECT count() FROM checks";
    assert_eq!(count(&db, rows).await, 9, "the rows are there");
    assert_eq!(count(&db, "SELECT count() FROM seen_checks").await, 0);

    run("TRUNCATE TABLE fails").await;
    w.commit_census(&mut epoch).await.unwrap();
    assert_eq!(count(&db, rows).await, 18);
    let once = "SELECT count() FROM (SELECT DISTINCT * FROM checks)";
    assert_eq!(count(&db, once).await, 9);
    assert_eq!(count(&db, "SELECT count() FROM seen_checks").await, 9);
}

// Property: a power cut can leave any part of what one call covers, so what a row speaks for is on the disk before it: the
// documents, the certificates and the addresses before the checks that cite them, the checks and the states before the
// round that says that they are all there. After a call that failed no row counts as there, and the epoch is sent again
// whole; it is acknowledged after the call that follows its last row. Source of truth: the rows at each failed call, and
// those of the epoch sent again, by SQL.
#[tokio::test]
async fn a_census_epoch_goes_onto_the_disk_in_order() {
    for failed in 1..=3 {
        let mut db = TempDb::new().await;
        let calls = Arc::new(AtomicU32::new(0));
        let called = Arc::clone(&calls);
        db.sync_with(move || {
            if called.fetch_add(1, Ordering::SeqCst) + 1 == failed {
                Err("a test disk that fails".to_owned())
            } else {
                Ok(())
            }
        });
        for (table, _) in STEPS {
            // A merge would hide the second send. Named, as the server is shared.
            let stop = format!("SYSTEM STOP MERGES {}.{table}", db.name());
            db.clickhouse().query(&stop).execute().await.unwrap();
        }
        let mut w = db.census_writer().await;
        let mut epoch = fixture();
        let rows = async || {
            let mut rows = Vec::new();
            for (table, _) in STEPS {
                let all = count(&db, &format!("SELECT count() FROM {table}")).await;
                let distinct = format!("SELECT count() FROM (SELECT DISTINCT * FROM {table})");
                rows.push((table, all, count(&db, &distinct).await));
            }
            rows
        };
        let told = w.commit_census(&mut epoch).await.unwrap_err().to_string();
        assert!(told.contains("a test disk that fails"), "{failed}: {told}");
        let last_step = [2, 3, 5][usize::try_from(failed - 1).unwrap()];
        for ((table, all, distinct), (_, step)) in rows().await.into_iter().zip(STEPS) {
            assert_eq!(all > 0, step <= last_step, "{failed}: {table}");
            assert_eq!(all, distinct, "{failed}: {table}");
        }
        w.commit_census(&mut epoch).await.unwrap();
        assert_eq!(calls.load(Ordering::SeqCst), failed + 3);
        for ((table, all, distinct), (_, step)) in rows().await.into_iter().zip(STEPS) {
            let sent = if step <= last_step { 2 } else { 1 };
            assert_eq!(all, sent * distinct, "{failed}: {table}");
        }
    }
}

// Property: a census that ends between a failed call and the next good one leaves documents, certificates and addresses
// that the next census takes for stored. Its start writes them again before it reads one: with the parts of before gone
// each is there. Source of truth: the rows before, and the parts that this test takes
// away.
#[tokio::test]
async fn a_start_of_the_census_writes_again_what_it_trusts() {
    const TABLES: [&str; 3] = ["docs", "certs", "ip_info"];
    let mut db = TempDb::new().await;
    let mut calls = 0;
    db.sync_with(move || {
        calls += 1;
        if calls == 1 {
            Err("a test disk that fails".to_owned())
        } else {
            Ok(())
        }
    });
    for table in TABLES {
        let stop = format!("SYSTEM STOP MERGES {}.{table}", db.name());
        db.clickhouse().query(&stop).execute().await.unwrap();
    }
    let mut epoch = fixture();
    let mut w = db.census_writer().await;
    w.commit_census(&mut epoch).await.unwrap_err();
    drop((w, epoch));
    let rows = async || -> Vec<String> {
        let mut rows = Vec::new();
        for table in TABLES {
            let sql = format!("SELECT DISTINCT hex(toString(tuple(*))) FROM {table} ORDER BY 1");
            let of: Vec<String> = db.clickhouse().query(&sql).fetch_all().await.unwrap();
            assert!(!of.is_empty(), "{table}");
            rows.extend(of);
        }
        rows
    };
    let before = rows().await;
    let parts = async || -> Vec<(String, String)> {
        db.clickhouse()
            .query(
                "SELECT table, name FROM system.parts WHERE database = currentDatabase() AND active \
                 AND has(?, table) ORDER BY table, name",
            )
            .bind(TABLES.as_slice())
            .fetch_all()
            .await
            .unwrap()
    };
    let lost = parts().await;
    let mut found = Vec::new();
    let census = db.store_as("census").await.with_disk_of(db.store());
    for _ in 0..2 {
        let lock = census.census_lock().await.unwrap();
        lock.on_disk(&census).await.unwrap();
        found.push(parts().await.len() / TABLES.len());
    }
    assert_eq!(found, [2, 3], "one part more for each start");
    for (table, part) in lost {
        let sql = format!("ALTER TABLE {table} DROP PART '{part}'");
        db.clickhouse().query(&sql).execute().await.unwrap();
    }
    assert_eq!(rows().await, before);
}

/// SplitMix64: the random epochs of a test, the same in every run.
struct Random(u64);

impl Random {
    fn next(&mut self) -> u64 {
        self.0 = self.0.wrapping_add(0x9E37_79B9_7F4A_7C15);
        let mut z = self.0;
        z = (z ^ (z >> 30)).wrapping_mul(0xBF58_476D_1CE4_E5B9);
        z = (z ^ (z >> 27)).wrapping_mul(0x94D0_49BB_1331_11EB);
        z ^ (z >> 31)
    }

    fn below(&mut self, n: u64) -> u64 {
        self.next() % n
    }

    fn pick<T: Copy>(&mut self, of: &[T]) -> T {
        of[usize::try_from(self.below(u64::try_from(of.len()).unwrap())).unwrap()]
    }
}

// Property: over 200 random epochs, each with a random step refused, every host and relay that `checks`,
// `relay_state_log` and the relay copies cite has its copy, every `relay_latest` row its check, and every round its
// checks, also when the `relay_latest` row or the round row comes in the epoch after its checks: after each refused
// commit and after each acknowledged one. At the end each row is stored once. Source of
// truth: the invariant queries of `orphans`, and the rows the test pushed.
#[tokio::test]
async fn copy_before_first_row() {
    // Four pairs of 50 epochs at once: each commit waits for the fsync of its parts, about 25 ms per insert here.
    let (a, b, c, d) = tokio::join!(
        random_epochs(1, 50),
        random_epochs(2, 50),
        random_epochs(3, 50),
        random_epochs(4, 50)
    );
    let refused = a + b + c + d;
    assert!(refused > 100, "{refused} refused commits of 200");
}

/// `epochs` random epochs of the seed `seed` on a pair of its own, and one more for the rows carried from the last,
/// each refused at a random step or at none and then sent again; checks the order after each commit and the rows at the end. Returns the refused commits.
async fn random_epochs(seed: u64, epochs: u32) -> u32 {
    let db = TempDb::new().await;
    let mut w = db.census_writer().await;
    let mut rng = Random(seed);
    let mut relays: Vec<(u32, u32)> = Vec::new();
    let (mut next_host, mut next_relay) = (1u32, 1_000u32);
    let (mut checks, mut changes, mut refused) = (0, 0, 0);
    // `relay_latest` keeps one row per key after a merge: the test counts keys.
    let mut latest = std::collections::HashSet::new();
    // The census writes a round's `relay_latest` rows and its round row at the end of the round, often in the epoch
    // after its checks: such rows are carried to the next epoch. The last epoch only takes what is carried.
    let mut carried: Vec<(Checked, Option<Health>)> = Vec::new();
    let mut carried_round: Option<(Round, RoundRow)> = None;
    for n in 1..=epochs + 1 {
        let mut e = CensusEpoch::new();
        for (c, health) in carried.drain(..) {
            e.push_latest(c, health);
        }
        if let Some((r, row)) = carried_round.take() {
            e.push_round(r, row);
        }
        if n <= epochs {
            for _ in 0..rng.below(2) {
                next_host += 1;
            }
            for _ in 0..rng.below(3) {
                next_relay += 1;
                relays.push((
                    next_relay,
                    1 + u32::try_from(rng.below(u64::from(next_host))).unwrap(),
                ));
            }
            // The census pushes the copies of what its rows cite, in each epoch.
            let cited: Vec<(u32, u32)> = (0..rng.below(4))
                .filter(|_| !relays.is_empty())
                .map(|_| rng.pick(&relays))
                .collect();
            let host_only = 1 + u32::try_from(rng.below(u64::from(next_host))).unwrap();
            e.push_host_copy(host(host_only)).unwrap();
            for &(r, h) in &cited {
                e.push_host_copy(host(h)).unwrap();
                e.push_relay_copy(relay(r, h)).unwrap();
            }
            let this = Round::open(n, 1);
            let mut round_checks = 0;
            let mut rows: Vec<(CheckRow, Option<Health>, (u32, u32))> = Vec::new();
            for (i, &(r, h)) in cited.iter().enumerate() {
                let at = T0 + i64::from(n) * 60_000 + i64::try_from(i).unwrap();
                rows.push((check(CheckKind::Open, h, r, at), Some(Health::Up), (r, h)));
                if rng.below(3) == 0 {
                    testkit::push_state_log(&mut e, change(r, at, n)).unwrap();
                    changes += 1;
                }
            }
            if let Some(&(r, h)) = cited.first() {
                let (row, nip11) = doc(n, h, r, T0 + i64::from(n) * 60_000 + 20);
                e.push_doc(row);
                e.push_check(&this, nip11).unwrap();
                round_checks += 1;
            }
            let dns_at = T0 + i64::from(n) * 60_000 + 50;
            let (row, ssl) = cert(host_only, dns_at + 1);
            e.push_cert(row);
            e.push_check(&this, ssl).unwrap();
            let (row, geo) = address(host_only, dns_at + 2);
            e.push_ip_info(row);
            e.push_check(&this, geo).unwrap();
            round_checks += 2;
            rows.push((
                check(CheckKind::Dns, host_only, 0, dns_at),
                None,
                (0, host_only),
            ));
            for (c, health, key) in rows {
                let checked = e.push_check(&this, c).unwrap();
                round_checks += 1;
                // Its latest row now, in the next epoch, or none.
                match rng.below(3) {
                    0 => e.push_latest(checked, health),
                    1 => carried.push((checked, health)),
                    _ => continue,
                }
                latest.insert(key);
            }
            checks += u64::from(round_checks);
            if rng.below(2) == 0 {
                e.push_round(this, round(round_checks));
            } else {
                carried_round = Some((this, round(round_checks)));
            }
        }
        let fault = rng.below(10);
        if let Some(&(table, _)) = STEPS.get(usize::try_from(fault).unwrap()) {
            db.revoke_insert_from("census", table).await;
            if w.commit_census(&mut e).await.is_err() {
                refused += 1;
            }
            assert_eq!(orphans(&db).await, [], "epoch {n}, {table} refused");
            db.grant_insert_to("census", table).await;
        }
        w.commit_census(&mut e).await.unwrap();
        assert_eq!(orphans(&db).await, [], "epoch {n}");
    }
    assert_eq!(count(&db, "SELECT count() FROM checks").await, checks);
    assert_eq!(
        count(&db, "SELECT count() FROM rounds").await,
        u64::from(epochs)
    );
    assert_eq!(
        count(&db, "SELECT count() FROM relay_state_log").await,
        changes
    );
    assert_eq!(
        count(&db, "SELECT count() FROM relay_latest FINAL").await,
        u64::try_from(latest.len()).unwrap()
    );
    assert_eq!(
        count(&db, "SELECT count() FROM relays").await,
        count(&db, "SELECT uniqExact(id) FROM relays").await
    );
    refused
}

// Property: a failure between the checks step and the rounds step leaves the checks of the round and no `rounds`
// row; a failure at the `relay_latest` step leaves the round and no `relay_latest` row; no `relay_latest` row is ever
// without its check. Source of truth: the rows counted by SQL.
#[tokio::test]
async fn round_after_its_checks() {
    let db = TempDb::new().await;
    let mut w = db.census_writer().await;
    let mut epoch = fixture();
    db.revoke_insert_from("census", "rounds").await;
    w.commit_census(&mut epoch).await.unwrap_err();
    assert_eq!(
        count(&db, "SELECT count() FROM checks WHERE round = 1").await,
        9
    );
    assert_eq!(count(&db, "SELECT count() FROM rounds").await, 0);
    assert_eq!(count(&db, "SELECT count() FROM relay_latest").await, 0);
    db.grant_insert_to("census", "rounds").await;
    db.revoke_insert_from("census", "relay_latest").await;
    w.commit_census(&mut epoch).await.unwrap_err();
    assert_eq!(count(&db, "SELECT count() FROM rounds").await, 1);
    assert_eq!(count(&db, "SELECT count() FROM relay_latest").await, 0);
    assert_eq!(orphans(&db).await, []);
    db.grant_insert_to("census", "relay_latest").await;
    w.commit_census(&mut epoch).await.unwrap();
    assert_eq!(count(&db, "SELECT count() FROM relay_latest").await, 9);
    assert_eq!(count(&db, "SELECT count() FROM checks").await, 9);
    assert_eq!(orphans(&db).await, []);
}

// Property: each insert of a census commit carries the census id of its table, `census:<database>:<table>:<token>`,
// so the next census start stops exactly these inserts, and none carries a chain id of collect
// (docs/spec/data.md#writer-stopped, "The census ids"). Restricted: while a query of another user holds the true id of
// `rounds`, the commit fails at that step with `ChainHeld` of `rounds`, whose text holds no token, and writes nothing of
// the step after it; once that query ended, the same epoch is acknowledged and each table holds the rows of one run.
// Source of truth: the ids built here from the token read by SQL, `system.processes` and `system.query_log` as the
// admin user, and the rows counted by SQL.
#[tokio::test]
async fn inserts_carry_the_census_id() {
    let db = TempDb::new().await;
    let token: String = db
        .postgres()
        .query_one("SELECT token::text FROM chain_token", &[])
        .await
        .unwrap()
        .get(0);
    let id = |table: &str| format!("census:{}:{table}:{token}", db.name());
    let listed = |id: String| {
        let ch = db.clickhouse();
        async move {
            ch.query("SELECT count() FROM system.processes WHERE query_id = ? AND position(query, 'sleepEachRow') > 0")
                .bind(id)
                .fetch_one::<u64>()
                .await
                .unwrap()
        }
    };
    // A read of the reader with the id that runs until it is killed: one block of 100 rows each 0.1 s.
    let held = tokio::spawn({
        let (ch, id) = (db.clickhouse_as(&db.reader().await), id("rounds"));
        async move {
            ch.query("SELECT count() FROM numbers(1000000) WHERE sleepEachRow(0.001) = 0 SETTINGS max_block_size = 100")
                .with_setting("query_id", id)
                .execute()
                .await
        }
    });
    while listed(id("rounds")).await != 1 {
        assert!(!held.is_finished(), "the held read ended before it ran");
    }

    let mut w = db.census_writer().await;
    let mut epoch = fixture();
    let e = w.commit_census(&mut epoch).await.unwrap_err();
    assert!(
        matches!(
            e,
            bigbrotr_store::Error::ChainHeld {
                table: "rounds",
                form: "census"
            }
        ),
        "{e}"
    );
    assert!(
        !e.to_string().contains(&token) && !format!("{e:?}").contains(&token),
        "the error holds the token"
    );
    assert_eq!(count(&db, "SELECT count() FROM rounds").await, 0);
    assert_eq!(count(&db, "SELECT count() FROM relay_latest").await, 0);
    db.clickhouse()
        .query("KILL QUERY WHERE query_id = ? SYNC")
        .bind(id("rounds"))
        .execute()
        .await
        .unwrap();
    assert!(held.await.unwrap().is_err());
    w.commit_census(&mut epoch).await.unwrap();

    let ids: Vec<(String, String)> = db
        .query_log(
            &format!(
                "SELECT {INSERT_INTO}, query_id FROM system.query_log WHERE current_database = ? \
                 AND endsWith(user, '_census') AND query_kind = 'Insert' AND type = 'QueryFinish' \
                 ORDER BY event_time_microseconds"
            ),
            STEPS.len(),
        )
        .await;
    let tables: Vec<&str> = ids.iter().map(|(t, _)| t.as_str()).collect();
    let mut want: Vec<&str> = STEPS.iter().map(|(t, _)| *t).collect();
    want.sort_unstable();
    let mut got = tables.clone();
    got.sort_unstable();
    assert_eq!(got, want, "one acknowledged insert per table: {tables:?}");
    for (table, query) in &ids {
        assert_eq!(query, &id(table), "{table}");
    }
    for (table, rows) in [
        ("hosts", 2),
        ("relays", 3),
        ("docs", 1),
        ("certs", 1),
        ("ip_info", 1),
        ("checks", 9),
        ("relay_state_log", 2),
        ("rounds", 1),
        ("relay_latest", 9),
    ] {
        assert_eq!(
            count(&db, &format!("SELECT count() FROM {table}")).await,
            rows,
            "{table}"
        );
    }
}

/// The inserts of the user `census` in `db` that finished: table, start and end in microseconds, rows written. The
/// test knows `n`, the number of inserts it waits for (`TempDb::query_log`).
async fn census_inserts(db: &TempDb, n: usize) -> Vec<(String, i64, i64, u64)> {
    db.query_log(
        &format!(
            "SELECT {INSERT_INTO}, toUnixTimestamp64Micro(query_start_time_microseconds), \
             toUnixTimestamp64Micro(event_time_microseconds), written_rows FROM system.query_log \
             WHERE current_database = ? AND endsWith(user, '_census') AND query_kind = 'Insert' \
             AND type = 'QueryFinish' ORDER BY query_start_time_microseconds"
        ),
        n,
    )
    .await
}

/// The inserts of the user `census` into `table` of `db` that ClickHouse refused for a missing right (`ACCESS_DENIED`,
/// 497). A refused insert names no table in the log, so its text names it.
async fn refused_inserts(db: &TempDb, table: &str) -> u64 {
    db.clickhouse()
        .query("SYSTEM FLUSH LOGS")
        .execute()
        .await
        .unwrap();
    db.clickhouse()
        .query(
            "SELECT count() FROM system.query_log WHERE current_database = ? AND endsWith(user, '_census') \
             AND exception_code = 497 AND startsWith(query, ?)",
        )
        .bind(db.name())
        .bind(format!("INSERT INTO `{table}`"))
        .fetch_one()
        .await
        .unwrap()
}

// Property: the inserts of one census commit run in the order of docs/spec/census.md#storage: hosts, relays, then docs, certs and ip_info, then
// checks and relay_state_log, then rounds, then relay_latest; each starts after the one before it finished, and each
// table gets one insert. Source of truth: the query log of ClickHouse.
#[tokio::test]
async fn steps_in_order() {
    let db = TempDb::new().await;
    db.census_writer()
        .await
        .commit_census(&mut fixture())
        .await
        .unwrap();
    let log = census_inserts(&db, STEPS.len()).await;
    let span = |at: u8| -> (i64, i64) {
        let of: Vec<&(String, i64, i64, u64)> = log
            .iter()
            .filter(|(t, ..)| STEPS.iter().any(|(s, a)| s == t && *a == at))
            .collect();
        assert!(!of.is_empty(), "step {at}: no insert in {log:?}");
        (
            of.iter().map(|x| x.1).min().unwrap(),
            of.iter().map(|x| x.2).max().unwrap(),
        )
    };
    assert_eq!(log.len(), STEPS.len(), "one insert per table: {log:?}");
    for at in 1..=5 {
        assert!(span(at - 1).1 <= span(at).0, "step {at}: {log:?}");
    }
}

// Property: while the chain of one epoch is refused, the next epoch is held: its checks are inserted only after the
// first epoch's round is acknowledged, and they keep the `at` they were measured with, not the seal time or the
// time of the insert. Source of truth: the query log of ClickHouse; the `at` the test measured; a clock that only
// the test moves.
#[tokio::test]
async fn full_chain_waits() {
    let db = TempDb::new().await;
    let clock = Manual::new(T0);
    let mut deadline = clock.deadline();
    let writer = db.census_writer().await.with_inputs(Inputs {
        clock: Arc::new(clock.clone()),
        ..Inputs::default()
    });
    db.revoke_insert_from("census", "rounds").await;
    let (tx, rx) = tokio::sync::mpsc::channel(1);
    let (acks, mut ack) = tokio::sync::watch::channel(None);
    let chain = tokio::spawn(chain::census::run(rx, writer, acks));
    let epoch_ms = chain::census::EPOCH_MS;
    deadline
        .wait_for(|d| *d == Some(T0 + epoch_ms))
        .await
        .unwrap();

    // Epoch 1: the round, whose `rounds` insert is refused.
    tx.send(fixture()).await.unwrap();
    // The channel holds one: a free place means the chain took the first.
    drop(tx.reserve().await.unwrap());
    clock.set(T0 + epoch_ms);
    deadline
        .wait_for(|d| *d == Some(T0 + 2 * epoch_ms))
        .await
        .unwrap();
    // The chain is at the refused `rounds` step: ClickHouse refused its round. Stored checks are not enough: the chain
    // sends `rounds` after `relay_state_log` too, so the grant below can come before the first `rounds` insert, and
    // then no epoch is ever refused.
    while refused_inserts(&db, "rounds").await == 0 {
        tokio::task::yield_now().await;
    }

    // Epoch 2: checks measured in the next 10 s, due while epoch 1 is refused.
    let measured = [T0 + 12_345, T0 + 17_000];
    let mut second = CensusEpoch::new();
    second.push_host_copy(host(1)).unwrap();
    second.push_relay_copy(relay(10, 1)).unwrap();
    let two = Round::open(2, 1);
    for at in measured {
        second
            .push_check(&two, check(CheckKind::Open, 1, 10, at))
            .unwrap();
    }
    tx.send(second).await.unwrap();
    drop(tx.reserve().await.unwrap());
    clock.set(T0 + 2 * epoch_ms);
    db.grant_insert_to("census", "rounds").await;
    ack.wait_for(|a| a.is_some_and(|a| a.epoch == 2))
        .await
        .unwrap();
    drop(tx);
    chain.await.unwrap();

    // Epoch 1: each table; epoch 2: its checks (its copies exist).
    let log = census_inserts(&db, STEPS.len() + 1).await;
    let rounds: Vec<_> = log.iter().filter(|(t, ..)| t == "rounds").collect();
    let checks: Vec<_> = log.iter().filter(|(t, ..)| t == "checks").collect();
    assert_eq!((rounds.len(), checks.len()), (1, 2), "{log:?}");
    // the log counts what the view writes too: the 2 checks, and the row of their relay and day in `check_day`
    assert_eq!(checks[1].3, 2 + 1, "{log:?}");
    assert!(
        rounds[0].2 <= checks[1].1,
        "epoch 2 before epoch 1 was acknowledged: {log:?}"
    );
    let at: Vec<i64> = db
        .clickhouse()
        .query("SELECT toUnixTimestamp64Milli(at) FROM checks WHERE round = 2 ORDER BY at")
        .fetch_all()
        .await
        .unwrap();
    assert_eq!(at, measured);
}

// Property: a census that has no call ends at the first epoch after `migrate` turned the synced inserts off beside it, and
// does not acknowledge it. Source of truth: the end of the chain, which sends every other failed epoch again without end.
#[tokio::test]
async fn ends_without_a_sync_of_either_form() {
    let mut db = TempDb::new().await;
    db.sync_each_insert().await.unwrap();
    let writer = db.census_writer().await;
    db.sync_with(|| Ok(()));
    disk_sync::set_form(db.store()).await.unwrap();
    let (tx, rx) = tokio::sync::mpsc::channel(1);
    let (acks, ack) = tokio::sync::watch::channel(None);
    tx.send(fixture()).await.unwrap();
    drop(tx);
    chain::census::run(rx, writer, acks).await;
    assert!(ack.borrow().is_none());
}

// Property: a check pushed in one epoch, with its `relay_latest` row and its round row in the next epoch, is stored
// before them: while the epoch of the check is refused at `checks`, the next epoch is held, and its rows come after
// the check. Source of truth: the query log of ClickHouse; the anti-join of `orphans`.
#[tokio::test]
async fn latest_in_a_later_epoch() {
    let db = TempDb::new().await;
    let clock = Manual::new(T0);
    let mut deadline = clock.deadline();
    let writer = db.census_writer().await.with_inputs(Inputs {
        clock: Arc::new(clock.clone()),
        ..Inputs::default()
    });
    db.revoke_insert_from("census", "checks").await;
    let (tx, rx) = tokio::sync::mpsc::channel(1);
    let (acks, mut ack) = tokio::sync::watch::channel(None);
    let chain = tokio::spawn(chain::census::run(rx, writer, acks));
    let epoch_ms = chain::census::EPOCH_MS;
    deadline
        .wait_for(|d| *d == Some(T0 + epoch_ms))
        .await
        .unwrap();

    let mut first = CensusEpoch::new();
    first.push_host_copy(host(1)).unwrap();
    first.push_relay_copy(relay(10, 1)).unwrap();
    let one = Round::open(1, 1);
    let checked = first
        .push_check(&one, check(CheckKind::Open, 1, 10, T0 + 5))
        .unwrap();
    tx.send(first).await.unwrap();
    drop(tx.reserve().await.unwrap());
    clock.set(T0 + epoch_ms);
    deadline
        .wait_for(|d| *d == Some(T0 + 2 * epoch_ms))
        .await
        .unwrap();
    // The chain is at the refused `checks` step.
    while refused_inserts(&db, "checks").await == 0 {
        tokio::task::yield_now().await;
    }

    // The next epoch holds only the derived rows of the check: no copy, no check.
    let mut second = CensusEpoch::new();
    second.push_latest(checked, Some(Health::Up));
    second.push_round(one, round(1));
    tx.send(second).await.unwrap();
    drop(tx.reserve().await.unwrap());
    clock.set(T0 + 2 * epoch_ms);
    db.grant_insert_to("census", "checks").await;
    ack.wait_for(|a| a.is_some_and(|a| a.epoch == 2))
        .await
        .unwrap();
    drop(tx);
    chain.await.unwrap();

    // Epoch 1: hosts, relays, checks; epoch 2: rounds, relay_latest.
    let log = census_inserts(&db, 5).await;
    let end_of = |table: &str| log.iter().find(|(t, ..)| t == table).unwrap().2;
    let start_of = |table: &str| log.iter().find(|(t, ..)| t == table).unwrap().1;
    assert!(end_of("checks") <= start_of("rounds"), "{log:?}");
    assert!(end_of("checks") <= start_of("relay_latest"), "{log:?}");
    assert_eq!(count(&db, "SELECT count() FROM relay_latest").await, 1);
    assert_eq!(count(&db, "SELECT count() FROM rounds").await, 1);
    assert_eq!(orphans(&db).await, []);
}

// Property: an epoch whose checks fall in 101 months is acknowledged at its first commit. ClickHouse refuses an
// insert over more than 100 partitions by default, and the census chain would send such an epoch again for ever.
// Source of truth: the rows and the active parts of `checks`, counted by SQL.
#[tokio::test]
async fn checks_of_101_months() {
    let db = TempDb::new().await;
    let mut e = CensusEpoch::new();
    e.push_host_copy(host(1)).unwrap();
    e.push_relay_copy(relay(10, 1)).unwrap();
    let one = Round::open(1, 1);
    // 31 days apart: each check is in a later month than the one before.
    for m in 0..101 {
        e.push_check(
            &one,
            check(CheckKind::Open, 1, 10, T0 + m * 31 * 86_400_000),
        )
        .unwrap();
    }
    e.push_round(one, round(101));
    db.census_writer()
        .await
        .commit_census(&mut e)
        .await
        .unwrap();
    assert_eq!(
        count(&db, "SELECT uniqExact(toYYYYMM(at)) FROM checks").await,
        101
    );
    assert_eq!(count(&db, "SELECT count() FROM checks").await, 101);
    assert_eq!(orphans(&db).await, []);
}

/// The registry row of `url` in `db`, as its copies: the relay and its host.
async fn registered(db: &TempDb, url: &str) -> (RelayCopy, HostCopy) {
    let id = db
        .store()
        .relay_id(&canonical(url).unwrap(), "operator")
        .await
        .unwrap();
    let r = db
        .postgres()
        .query_one(
            "SELECT r.url, r.host, h.name, r.norm_version, r.secret_path, \
             (extract(epoch FROM r.discovered_at) * 1000)::bigint, r.discovered_source \
             FROM relay r JOIN host h ON h.id = r.host WHERE r.id = $1",
            &[&i32::try_from(id.0).unwrap()],
        )
        .await
        .unwrap();
    let host_id = u32::try_from(r.get::<_, i32>(1)).unwrap();
    (
        RelayCopy {
            id,
            url: r.get(0),
            network: Network::Clearnet,
            host: host_id,
            norm_version: u8::try_from(r.get::<_, i16>(3)).unwrap(),
            secret_path: r.get(4),
            discovered_at_ms: r.get(5),
            discovered_source: r.get(6),
        },
        HostCopy {
            id: host_id,
            name: r.get(2),
            network: Network::Clearnet,
        },
    )
}

// Property: the census writer and collect's writer, committing at once and both copying the same new relays, lose
// no row: every check, every session and every `batch` row is stored, and after the merge each relay has one copy,
// equal to its registry row, with its host copy. Source of truth: the registry rows in PostgreSQL; the rows the
// test pushed.
#[tokio::test]
async fn census_and_collect_write_at_once() {
    let db = TempDb::new().await;
    let mut census = db.census_writer().await;
    let mut collect = db.writer().await;
    for n in 1..=20u32 {
        let (r, h) = registered(&db, &format!("wss://relay{n}.example.com")).await;
        let mut ours = CensusEpoch::new();
        ours.push_host_copy(h.clone()).unwrap();
        ours.push_relay_copy(r.clone()).unwrap();
        let this = Round::open(n, 1);
        ours.push_check(
            &this,
            check(CheckKind::Open, h.id, r.id.0, T0 + i64::from(n)),
        )
        .unwrap();
        ours.push_round(this, round(1));
        let mut theirs = testkit::epoch(u64::from(n));
        theirs.push_session(SessionRow {
            id: SessionId(u64::from(n)),
            relay: r.id,
            access: Access::Anon,
            method: SessionMethod::Live,
            filter: "{}".to_owned(),
            t_from: 1,
            t_to: 2,
            started_ms: T0,
            ended_ms: 0,
            found: 0,
            missing: 0,
            remote_ids: 0,
            bytes: 0,
            messages: 0,
            pages: 0,
            rejected: Vec::new(),
            unserved: Vec::new(),
            tls: true,
            status: bigbrotr_core::session::Status::Open,
            compared: 0,
            missing_known: 0,
        });
        testkit::seal(&mut theirs, T0 + 60_000, T0);
        let (a, b) = tokio::join!(census.commit_census(&mut ours), collect.commit(&theirs));
        a.unwrap();
        b.unwrap();
    }
    assert_eq!(count(&db, "SELECT count() FROM checks").await, 20);
    assert_eq!(count(&db, "SELECT count() FROM rounds").await, 20);
    assert_eq!(count(&db, "SELECT count() FROM sessions FINAL").await, 20);
    let batches: i64 = db
        .postgres()
        .query_one("SELECT count(*) FROM batch", &[])
        .await
        .unwrap()
        .get(0);
    assert_eq!(batches, 20);
    let copies: Vec<(u32, String, u32, String)> = db
        .clickhouse()
        .query(
            "SELECT r.id, r.url, r.host, h.name FROM relays AS r FINAL JOIN hosts AS h FINAL ON h.id = r.host \
             ORDER BY r.id",
        )
        .fetch_all()
        .await
        .unwrap();
    let registry: Vec<(u32, String, u32, String)> = db
        .postgres()
        .query(
            "SELECT r.id, r.url, r.host, h.name FROM relay r JOIN host h ON h.id = r.host ORDER BY r.id",
            &[],
        )
        .await
        .unwrap()
        .iter()
        .map(|row| {
            (
                u32::try_from(row.get::<_, i32>(0)).unwrap(),
                row.get(1),
                u32::try_from(row.get::<_, i32>(2)).unwrap(),
                row.get(3),
            )
        })
        .collect();
    assert_eq!(copies, registry);
    assert_eq!(orphans(&db).await, []);
}

/// The inserts into `relay_state_log` of this database that run, as the admin user reads `system.processes`.
async fn state_log_inserts(db: &TempDb) -> u64 {
    count(
        db,
        "SELECT count() FROM system.processes WHERE current_database = currentDatabase() \
         AND query_kind = 'Insert' AND startsWith(query, 'INSERT INTO `relay_state_log`')",
    )
    .await
}

// Property: a census chain stopped in the middle of an epoch (the process ends while its insert into `relay_state_log`
// runs, before the `rounds` step) acknowledges nothing and leaves no row without its copy and no round or
// `relay_latest` row; the writer of the next process writes the copies again, as no merge has put them on the disk. The stop
// ends the request of the chain and not its insert on the server: a view that sleeps keeps that insert running until it
// is cancelled, and the census lock of the next process ends it before that process writes with the same census ids, as
// `bigbrotr census` takes it (docs/spec/data.md#writer-stopped). Source of truth: the rows counted by SQL, with no merge, and
// `system.processes` as the admin user.
#[tokio::test]
async fn stop_mid_epoch_leaves_no_orphan() {
    let db = TempDb::new().await;
    let clock = Manual::new(T0);
    let writer = db.census_writer().await.with_inputs(Inputs {
        clock: Arc::new(clock.clone()),
        ..Inputs::default()
    });
    let ch = db.clickhouse();
    ch.query(
        "CREATE MATERIALIZED VIEW held ENGINE = Null AS SELECT relay FROM relay_state_log CROSS JOIN \
         (SELECT count() FROM numbers(1000000) WHERE sleepEachRow(0.001) = 0 SETTINGS max_block_size = 100) AS slept",
    )
    .execute()
    .await
    .unwrap();
    let (tx, rx) = tokio::sync::mpsc::channel(1);
    let (acks, ack) = tokio::sync::watch::channel(None);
    let chain = tokio::spawn(chain::census::run(rx, writer, acks));
    tx.send(fixture()).await.unwrap();
    drop(tx.reserve().await.unwrap());
    clock.set(T0 + chain::census::EPOCH_MS);
    while count(&db, "SELECT count() FROM checks").await == 0 || state_log_inserts(&db).await == 0 {
        tokio::task::yield_now().await;
    }
    chain.abort();
    assert!(chain.await.unwrap_err().is_cancelled());
    assert_eq!(*ack.borrow(), None);
    assert_eq!(count(&db, "SELECT count() FROM rounds").await, 0);
    assert_eq!(count(&db, "SELECT count() FROM relay_latest").await, 0);
    assert_eq!(orphans(&db).await, []);
    assert_eq!(state_log_inserts(&db).await, 1, "the server goes on");

    let census = db.store_as("census").await;
    let _lock = census.census_lock().await.unwrap();
    assert_eq!(
        state_log_inserts(&db).await,
        0,
        "the lock beside the insert"
    );
    ch.query("DROP TABLE held SYNC").execute().await.unwrap();
    // The server lists the `SELECT 1` of the lock with a census id until a moment after its answer. The chain sends
    // such an epoch again; this test sends it once.
    let listed = format!(
        "SELECT count() FROM system.processes WHERE startsWith(query_id, 'census:{}:')",
        db.name()
    );
    while count(&db, &listed).await > 0 {}
    let mut next = db.census_writer().await;
    let mut again = fixture();
    let ack = next.commit_census(&mut again).await.unwrap();
    assert_eq!(ack.rows, 2 + 3 + 3 + 9 + 2 + 1 + 9);
    assert_eq!(count(&db, "SELECT uniqExact(id) FROM hosts").await, 2);
    assert_eq!(count(&db, "SELECT uniqExact(id) FROM relays").await, 3);
    assert_eq!(count(&db, "SELECT count() FROM rounds").await, 1);
    assert_eq!(orphans(&db).await, []);
}

// Property: hostile text from a relay or a header reaches `checks` as it was sent, byte for byte: NUL, control
// characters, quotes, backslashes, SQL, U+2028, U+FFFD, right-to-left marks and 4-byte characters, with only the cut
// of docs/spec/census.md#check-result: the first 200 characters of `reason_text`, the first 64 of each kept
// header; the cut never splits a character. Source of truth: ClickHouse `leftUTF8` on the bytes the test sent.
#[tokio::test]
async fn hostile_text_stored_as_sent() {
    let db = TempDb::new().await;
    let hostile = "\0\t\r\n'\"\\`'); DROP TABLE checks; --\u{2028}\u{fffd}\u{202e}\u{1f600}";
    let long: String = std::iter::repeat_n(hostile, 30).collect();
    let mut e = CensusEpoch::new();
    e.push_host_copy(host(1)).unwrap();
    e.push_relay_copy(relay(10, 1)).unwrap();
    let mut c = check(CheckKind::Open, 1, 10, T0);
    c.status = CheckStatus::Fail;
    c.reason = Some(CheckReason::Error);
    c.reason_text = long.clone();
    c.retry_after = Some(long.clone());
    c.server = Some(long.clone());
    c.cf_mitigated = Some(hostile.to_owned());
    c.via = Some(long.clone());
    c.ns = vec![hostile.to_owned()];
    e.push_check(&Round::open(1, 1), c).unwrap();
    db.census_writer()
        .await
        .commit_census(&mut e)
        .await
        .unwrap();
    let stored: Vec<String> = db
        .clickhouse()
        .query(
            "SELECT [hex(reason_text), hex(assumeNotNull(retry_after)), hex(assumeNotNull(server)), \
             hex(assumeNotNull(via)), hex(assumeNotNull(cf_mitigated)), hex(ns[1]), toString(length(ns))] FROM checks",
        )
        .fetch_one()
        .await
        .unwrap();
    let want: (String, String, String) = db
        .clickhouse()
        .query("SELECT hex(leftUTF8(unhex(?), 200)), hex(leftUTF8(unhex(?), 64)), hex(unhex(?))")
        .bind(hex::encode(&long))
        .bind(hex::encode(&long))
        .bind(hex::encode(hostile))
        .fetch_one()
        .await
        .unwrap();
    assert_eq!(
        stored,
        [&want.0, &want.1, &want.1, &want.1, &want.2, &want.2, "1"]
    );
    assert!(want.0.len() < hex::encode(&long).len());
}

// Property: a census epoch refuses the rows the census may not write and the rows that would cite a missing copy:
// a `live` check, a method of 0 or of 128 and above (collect's rows), a check or state change of a relay with no
// copy, a check on a host that is not its relay's, a copy with id 0, a relay copy before its host copy. The epoch
// keeps only the rows it took, and the census writer stores them. Source of truth: the `Refused` values of the rule,
// and the rows counted by SQL.
#[tokio::test]
async fn collect_rows_and_missing_copies_refused() {
    let db = TempDb::new().await;
    let mut e = CensusEpoch::new();
    assert_eq!(e.push_relay_copy(relay(10, 1)), Err(Refused::NoHostCopy(1)));
    assert_eq!(e.push_host_copy(host(0)), Err(Refused::ZeroId));
    e.push_host_copy(host(1)).unwrap();
    e.push_host_copy(host(2)).unwrap();
    assert_eq!(e.push_relay_copy(relay(0, 1)), Err(Refused::ZeroId));
    e.push_relay_copy(relay(10, 1)).unwrap();
    let one = Round::open(1, 1);
    // A refused check gives no `Checked`, so it can have no `relay_latest` row either.
    let refused = |e: &mut CensusEpoch, c: CheckRow| e.push_check(&one, c).map(drop);
    assert_eq!(
        refused(&mut e, check(CheckKind::Live, 1, 10, T0)),
        Err(Refused::NotCensus)
    );
    for method in [0, 128, 255] {
        let mut c = check(CheckKind::Open, 1, 10, T0);
        c.method = method;
        assert_eq!(
            refused(&mut e, c),
            Err(Refused::NotCensus),
            "method {method}"
        );
    }
    assert_eq!(
        refused(&mut e, check(CheckKind::Open, 1, 11, T0)),
        Err(Refused::NoRelayCopy(11))
    );
    assert_eq!(
        refused(&mut e, check(CheckKind::Open, 2, 10, T0)),
        Err(Refused::WrongHost { relay: 10, host: 2 })
    );
    assert_eq!(
        refused(&mut e, check(CheckKind::Dns, 3, 0, T0)),
        Err(Refused::NoHostCopy(3))
    );
    assert_eq!(
        refused(&mut e, check(CheckKind::Dns, 0, 0, T0)),
        Err(Refused::ZeroId)
    );
    assert_eq!(
        testkit::push_state_log(&mut e, change(11, T0, 1)),
        Err(Refused::NoRelayCopy(11))
    );
    let mut restricted = check(CheckKind::Read, 1, 10, T0);
    restricted.status = CheckStatus::Fail;
    restricted.reason = Some(CheckReason::Restricted);
    let checked = e.push_check(&one, restricted).unwrap();
    e.push_latest(checked, Some(Health::Up));
    assert_eq!(e.rows(), 2 + 1 + 1 + 1);
    db.census_writer()
        .await
        .commit_census(&mut e)
        .await
        .unwrap();
    assert_eq!(
        count(
            &db,
            "SELECT count() FROM checks WHERE method >= 128 OR type = 'live'"
        )
        .await,
        0
    );
    assert_eq!(
        count(
            &db,
            "SELECT count() FROM checks WHERE reason = 'restricted' AND status = 'fail'"
        )
        .await,
        1
    );
    assert_eq!(
        count(
            &db,
            "SELECT count() FROM relay_latest WHERE reason = 'restricted'"
        )
        .await,
        1
    );
}

// Property: every column of a check reaches `checks` with the value of docs/spec/data.md#census-tables, and its
// `relay_latest` row has the key and values of the check; each reason is stored under the name that core gives it.
// Source of truth: the DDL text values, written here by hand; the serde names of `CheckReason`.
#[tokio::test]
async fn check_columns_read_back() {
    let db = TempDb::new().await;
    let mut e = CensusEpoch::new();
    e.push_host_copy(host(1)).unwrap();
    e.push_relay_copy(relay(10, 1)).unwrap();
    let mut c = check(CheckKind::Ssl, 1, 10, T0);
    c.port = 443;
    c.status = CheckStatus::Unknown;
    c.reason = Some(CheckReason::Monitor);
    c.http_status = Some(503);
    c.dns_ms = Some(1);
    c.tcp_ms = Some(2);
    c.tls_ms = Some(3);
    c.upgrade_ms = Some(4);
    c.family = Some(Family::V4);
    c.ip = Some(Ipv4Addr::new(192, 0, 2, 1).to_ipv6_mapped());
    c.tcp_v4 = Some(Tcp::Ok);
    c.tcp_v6 = Some(Tcp::NotTried);
    c.cdn = "cloudflare".to_owned();
    c.host_sockets = 9;
    c.auth_challenge = true;
    c.events = Some(0);
    c.last_at_ms = Some(T0 + 5);
    c.doc = Some([0xAB; 32]);
    c.doc_norm = Some([0xCD; 32]);
    c.a = vec![Ipv4Addr::new(192, 0, 2, 1), Ipv4Addr::new(198, 51, 100, 7)];
    c.aaaa = vec![Ipv6Addr::new(0x2001, 0xdb8, 0, 0, 0, 0, 0, 1)];
    c.cname = Some("edge.example.net".to_owned());
    c.ns = vec!["ns1.example.net".to_owned()];
    c.ptr = Some("host.example.net".to_owned());
    c.cert = Some([0xEF; 32]);
    c.verify = Some(Verify::SelfSigned);
    c.tls_version = Some("TLSv1.3".to_owned());
    c.ip_edition = Some("2026-12".to_owned());
    c.probe_event = Some([0x01; 32]);
    c.probe_age_s = Some(3_600);
    c.conformance = vec!["cors".to_owned(), "legacy:tags".to_owned()];
    c.rule_version = 1;
    let checked = e.push_check(&Round::open(7, 3), c).unwrap();
    e.push_latest(checked, Some(Health::Down));
    let eight = Round::open(8, 1);
    let reasons = [
        CheckReason::Timeout,
        CheckReason::Dns,
        CheckReason::PortClosed,
        CheckReason::Unreachable,
        CheckReason::Tls,
        CheckReason::Http,
        CheckReason::Protocol,
        CheckReason::AuthRequired,
        CheckReason::PaymentRequired,
        CheckReason::Pow,
        CheckReason::Restricted,
        CheckReason::Blocked,
        CheckReason::RateLimited,
        CheckReason::Invalid,
        CheckReason::Unsupported,
        CheckReason::Duplicate,
        CheckReason::Mute,
        CheckReason::Error,
        CheckReason::Missing,
        CheckReason::Replaced,
        CheckReason::AfterAuth,
        CheckReason::Disabled,
        CheckReason::NotApplicable,
        CheckReason::NoDatabase,
        CheckReason::Dependency,
        CheckReason::Monitor,
        CheckReason::BlockedAddress,
    ];
    // One relay per reason: `relay_latest` keeps one row per relay and type after a merge.
    for (i, r) in reasons.iter().enumerate() {
        let id = 100 + u32::try_from(i).unwrap();
        e.push_relay_copy(relay(id, 1)).unwrap();
        let mut x = check(
            CheckKind::Open,
            1,
            id,
            T0 + 1_000 + i64::try_from(i).unwrap(),
        );
        x.status = CheckStatus::Fail;
        x.reason = Some(*r);
        let checked = e.push_check(&eight, x).unwrap();
        e.push_latest(checked, Some(Health::Down));
    }
    db.census_writer()
        .await
        .commit_census(&mut e)
        .await
        .unwrap();
    let row: Vec<String> = db
        .clickhouse()
        .query(
            "SELECT arrayMap(x -> ifNull(x, 'NULL'), [toString(type), toString(host), toString(relay), toString(toUnixTimestamp64Milli(at)), \
             toString(port), toString(round), toString(monitor), toString(method), toString(status), \
             toString(reason), reason_text, toString(http_status), toString(ms), toString(dns_ms), toString(tcp_ms), \
             toString(tls_ms), toString(upgrade_ms), toString(family), toString(ip), toString(tcp_v4), \
             toString(tcp_v6), cdn, toString(host_sockets), toString(retry_after), toString(auth_challenge), \
             toString(events), toString(toUnixTimestamp64Milli(last_at)), hex(assumeNotNull(doc)), \
             hex(assumeNotNull(doc_norm)), toString(a), toString(aaaa), toString(cname), toString(ns), \
             toString(ptr), hex(assumeNotNull(cert)), toString(verify), toString(tls_version), \
             toString(ip_edition), hex(assumeNotNull(probe_event)), toString(probe_age_s), \
             toString(conformance), toString(rule_version)]) FROM checks WHERE type = 'ssl'",
        )
        .fetch_one()
        .await
        .unwrap();
    let want = [
        "ssl",
        "1",
        "10",
        &T0.to_string(),
        "443",
        "7",
        "3",
        "1",
        "unknown",
        "monitor",
        "",
        "503",
        "120",
        "1",
        "2",
        "3",
        "4",
        "v4",
        "::ffff:192.0.2.1",
        "ok",
        "not-tried",
        "cloudflare",
        "9",
        "NULL",
        "1",
        "0",
        &(T0 + 5).to_string(),
        &"AB".repeat(32),
        &"CD".repeat(32),
        "['192.0.2.1','198.51.100.7']",
        "['2001:db8::1']",
        "edge.example.net",
        "['ns1.example.net']",
        "host.example.net",
        &"EF".repeat(32),
        "self-signed",
        "TLSv1.3",
        "2026-12",
        &"01".repeat(32),
        "3600",
        "['cors','legacy:tags']",
        "1",
    ];
    assert_eq!(row, want);
    let latest: (String, String, u16, String, String, Option<u32>, String, String, String) = db
        .clickhouse()
        .query(
            "SELECT toString(type), toString(toUnixTimestamp64Milli(at)), port, toString(status), reason, ms, \
             hex(assumeNotNull(doc)), hex(assumeNotNull(cert)), toString(health) FROM relay_latest \
             WHERE type = 'ssl'",
        )
        .fetch_one()
        .await
        .unwrap();
    assert_eq!(
        latest,
        (
            "ssl".to_owned(),
            T0.to_string(),
            443,
            "unknown".to_owned(),
            "monitor".to_owned(),
            Some(120),
            "AB".repeat(32),
            "EF".repeat(32),
            "down".to_owned()
        )
    );
    let stored: Vec<(String, String)> = db
        .clickhouse()
        .query(
            "SELECT toString(c.reason), l.reason FROM checks AS c JOIN relay_latest AS l \
             ON l.relay = c.relay AND l.at = c.at AND toString(l.type) = toString(c.type) \
             WHERE c.round = 8 ORDER BY c.at",
        )
        .fetch_all()
        .await
        .unwrap();
    let names: Vec<(String, String)> = reasons
        .iter()
        .map(|r| {
            let name = serde_json::to_value(r)
                .unwrap()
                .as_str()
                .unwrap()
                .to_owned();
            (name.clone(), name)
        })
        .collect();
    assert_eq!(stored, names);
}

// Property: `published_facts` gives, of the asked relays and of their hosts alone, each census row from the given time
// on of a type that a 30166 tells, with every value that the event can hold as it was stored, the document of the
// newest `nip11` row of a relay and no older one, the certificate, and the address in the asked editions alone.
// Source of truth: the rows pushed here, with the columns that no event tells left out by hand.
#[tokio::test]
async fn published_facts_read_back() {
    let db = TempDb::new().await;
    let mut e = CensusEpoch::new();
    for h in [1, 2] {
        e.push_host_copy(host(h)).unwrap();
    }
    for (r, h) in [(10, 1), (11, 1), (12, 2)] {
        e.push_relay_copy(relay(r, h)).unwrap();
    }
    let (old, first) = doc(1, 1, 10, T0);
    let (new, second) = doc(2, 1, 10, T0 + 1_000);
    let (certificate, mut ssl) = cert(1, T0 + 2_000);
    ssl.verify = Some(Verify::IncompleteChain);
    ssl.tls_version = Some("1.3".to_owned());
    (ssl.status, ssl.reason) = (CheckStatus::Fail, Some(CheckReason::Tls));
    let (info, geo) = address(1, T0 + 3_000);
    let other = IpInfoRow {
        edition: "Test 2027-01-19".to_owned(),
        ..info.clone()
    };
    let mut open = check(CheckKind::Open, 1, 10, T0 + 4_000);
    open.ip = Some(info.ip);
    let mut read = check(CheckKind::Read, 1, 10, T0 + 4_000);
    (read.auth_challenge, read.events) = (true, Some(0));
    let mut http = check(CheckKind::Http, 1, 10, T0 + 5_000);
    http.server = Some("nginx".to_owned());
    (http.http_status, http.status) = (Some(502), CheckStatus::Fail);
    http.reason = Some(CheckReason::Http);
    http.reason_text = "bad gateway".to_owned();
    let mut dns = check(CheckKind::Dns, 1, 0, T0 + 6_000);
    dns.a = vec![Ipv4Addr::new(192, 0, 2, 1)];
    dns.aaaa = vec!["2001:db8::1".parse::<Ipv6Addr>().unwrap()];
    dns.cname = Some("edge.example.net".to_owned());
    let mut write = check(CheckKind::Write, 1, 10, T0 + 6_500);
    (write.status, write.reason) = (CheckStatus::Fail, Some(CheckReason::Pow));
    write.reason_text = "pow: 28 bits needed".to_owned();
    let mut retained = check(CheckKind::Retained, 1, 10, T0 + 7_000);
    retained.probe_age_s = Some(3_600);
    let of_another = check(CheckKind::Open, 1, 11, T0 + 8_000);
    let before = check(CheckKind::Read, 1, 10, T0 - 1);
    let elsewhere = check(CheckKind::Dns, 2, 0, T0 + 9_000);

    for d in [old, new.clone()] {
        e.push_doc(d);
    }
    e.push_cert(certificate.clone());
    for i in [&info, &other] {
        e.push_ip_info(i.clone());
    }
    let one = Round::open(7, 1);
    let mut want = vec![first, second, ssl, open, read, http, dns, write, retained];
    for row in want.iter().chain([&geo, &of_another, &before, &elsewhere]) {
        e.push_check(&one, row.clone()).unwrap();
    }
    db.census_writer()
        .await
        .commit_census(&mut e)
        .await
        .unwrap();

    let store = db.store_as("census").await;
    let from = std::time::UNIX_EPOCH + std::time::Duration::from_millis(T0.cast_unsigned());
    let facts = store
        .published_facts(&[(RelayId(10), 1)], from, &["Test 2027-01-20"])
        .await
        .unwrap();
    for row in &mut want {
        row.round = 7;
        (row.doc_norm, row.conformance, row.rule_version) = (None, Vec::new(), 0);
        // Of the texts only the one that asks for work gives a value: the bits.
        if row.reason != Some(CheckReason::Pow) {
            row.reason_text = String::new();
        }
    }
    assert_eq!(facts.checks, want);
    assert_eq!(facts.docs, [new]);
    let without = CertRow {
        der: Vec::new(),
        ..certificate
    };
    assert_eq!(facts.certs, [without]);
    assert_eq!(facts.ip_info, [info]);
    let none = store.published_facts(&[], from, &[]).await.unwrap();
    assert!(none.checks.is_empty() && none.docs.is_empty());
}
