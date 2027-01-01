//! The `nip11` check of a round and the stored documents (docs/spec/census.md#checks, #check-result, #cadence,
//! #nip11-rules) against replay relays, a server of raw HTTP answers and the engines of compose.yaml. The rows are read
//! with SQL. No answer comes from outside the machine.
#![allow(clippy::unwrap_used, clippy::panic)]

#[path = "common/clock.rs"]
mod clock;
mod common;
#[allow(dead_code, reason = "the tests of `net` use the rest of it")]
#[path = "../../net/tests/common/log.rs"]
mod log;

mod nip11 {
    use std::cell::Cell;
    use std::collections::{HashMap, HashSet};
    use std::fmt::Write as _;
    use std::future::Future;
    use std::net::{IpAddr, Ipv4Addr, SocketAddr};
    use std::pin::Pin;
    use std::sync::atomic::{AtomicBool, AtomicI64, Ordering};
    use std::sync::{Arc, Mutex};
    use std::time::{Duration, UNIX_EPOCH};

    use bigbrotr_census::checks::{Checks, Net};
    use bigbrotr_census::cycle::{self, Held};
    use bigbrotr_census::discover::Options;
    use bigbrotr_census::epochs::Epochs;
    use bigbrotr_census::metrics::CensusMetrics;
    use bigbrotr_census::places::Places;
    use bigbrotr_core::RelayId;
    use bigbrotr_core::doc::{
        CheckStatus, Health, KindRange, Limitation, Nip11Check, RetentionEntry,
    };
    use bigbrotr_core::relay_state::CheckReason;
    use bigbrotr_core::url::{RelayUrl, canonical};
    use bigbrotr_net::addr::{Clock, Table};
    use bigbrotr_net::dial::{Dns, Guard, Resolve};
    use bigbrotr_net::fetch::DOCUMENT_MAX;
    use bigbrotr_net::metrics::NetMetrics;
    use bigbrotr_replay::{Config, Handle, Hostile, Rate, Refusal, Server};
    use bigbrotr_store::coordination::Coordination;
    use bigbrotr_store::testkit::{Manual, TempDb};
    use bigbrotr_store::writer::{CheckKind, CheckRow, RoundRow};
    use bigbrotr_store::{Store, chain, governor};
    use serde_json::{Value, json};
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    use tokio::net::TcpListener;
    use tokio::sync::{mpsc, watch};

    use crate::clock::{Going, STILL, Virtual};
    use crate::common::Canaries;
    use crate::log::Text;

    /// 2026-12-09 22:00:00 UTC: an hour boundary and a slice boundary.
    const T0: i64 = 1_796_853_600_000;
    const HOUR: i64 = 3_600_000;
    /// One interval of the `open` + `read` check: an `up` relay is due once in it.
    const HALF: i64 = HOUR / 2;
    /// The interval of the document of a relay that is up.
    const GET: i64 = 6 * HOUR;
    /// A wait on an event that never comes fails the test here: a hang guard, never a measure.
    const DEADLINE: Duration = Duration::from_secs(120);

    /// The resolver of a test: each host name to its loopback addresses.
    #[derive(Clone, Default)]
    struct Hosts(Arc<Mutex<HashMap<String, Vec<IpAddr>>>>);

    impl Resolve for Hosts {
        async fn lookup(&self, host: &str) -> Result<Vec<IpAddr>, Dns> {
            self.0.lock().unwrap().get(host).cloned().ok_or(Dns::NoName)
        }
    }

    /// The database and the time of a census whose rounds a test makes one by one.
    struct World {
        db: TempDb,
        clock: Manual,
        /// The time of the dialer.
        time: Virtual,
        hosts: Hosts,
        store: Store,
        held: Held,
        net: Net<Hosts>,
        round: Cell<u32>,
    }

    impl World {
        async fn new() -> World {
            let db = TempDb::new().await;
            let clock = Manual::new(T0);
            let store = db.store_as("census").await;
            let held = cycle::start(&store, &clock, STILL).await.unwrap();
            let hosts = Hosts::default();
            // No dial of a check waits for a new connection.
            let time = Virtual::new(&clock).a_minute_at_most();
            let net = dialer(&db, &time, hosts.clone()).await;
            World {
                db,
                clock,
                time,
                hosts,
                store,
                held,
                net,
                round: Cell::new(0),
            }
        }

        /// The checks of a census that starts now: what it knows of the checks before is in the store.
        fn checks(&self) -> Checks<'_, Hosts> {
            Checks::new(&self.net, STILL, None)
        }

        /// Registers `name`, a relay on `addr`, with this state and health.
        async fn relay(&self, name: &str, addr: SocketAddr, state: &str, health: &str) -> RelayId {
            register(&self.db, &self.hosts, name, addr, state, health).await
        }

        /// Registers the relay at `path` of `relay`, a root, on the same host and port.
        async fn beside(&self, relay: RelayId, path: &str, state: &str, health: &str) -> RelayId {
            let sql = format!(
                "INSERT INTO relay_url (url, norm_version, host, network, state, health, state_at, discovered_at, \
                   discovered_source) \
                 SELECT url || '{path}', 1, host, network, '{state}', '{health}', now(), now(), 'seed' \
                 FROM relay_url WHERE id = {} RETURNING id",
                relay.0
            );
            let row = self.db.postgres().query_one(&sql, &[]).await.unwrap();
            RelayId(row.get::<_, i32>(0).cast_unsigned())
        }

        /// Another role takes `n` connections of `relay`, up to the time of its check in the round of `from`: none of
        /// them is back at that check. It must be the last one of its round, or less than 5 min before it: the clock
        /// goes on to the next check while one waits for its answer.
        async fn taken_at_its_check(&self, relay: RelayId, from: i64, n: usize) {
            let others = Coordination::connect(&self.db.postgres_url())
                .await
                .unwrap();
            let point = STILL.point(relay, HALF, from, from + HALF).unwrap();
            let at = UNIX_EPOCH + Duration::from_millis(point.unsigned_abs());
            for _ in 0..n {
                others.count_connection(relay, at).await.unwrap();
            }
        }

        /// Gives `host`, a host of no relay, the address of `addr`.
        fn name(&self, host: &str, addr: SocketAddr) {
            let mut names = self.hosts.0.lock().unwrap();
            names.insert(host.to_owned(), vec![addr.ip()]);
        }

        /// The round of the 30 min from `from`, stored as the loop of rounds stores it. Returns its `nip11` rows by
        /// relay, and the number of `docs` rows that it wrote.
        async fn round(
            &self,
            checks: &mut Checks<'_, Hosts>,
            from: i64,
        ) -> (HashMap<u32, CheckRow>, usize) {
            self.clock.set(from);
            let to = from + HALF;
            let mut checked = checks
                .round(&self.store, &Going(&self.clock), from, to)
                .await
                .unwrap();
            self.round.set(self.round.get() + 1);
            let contents = checks.settle(&self.store, &mut checked).await.unwrap();
            let docs = contents.docs.len();
            let rows = checked.rows;
            let (sender, mut sent) = mpsc::channel(1);
            let mut epochs = Epochs::new(sender, watch::channel(None).1, self.round.get());
            let mut round = epochs.open().await.unwrap();
            round.contents(contents);
            round.checks(self.held.lock(), rows.clone()).await.unwrap();
            let row = RoundRow {
                started_ms: from,
                finished_ms: to,
                canary_ok: true,
                unknown: false,
                subjects: round.subjects(),
                families: None,
                vantage: String::new(),
                vantage_asn: None,
                clock_offset_s: None,
            };
            round.send(row, |_| Health::Unknown).await.unwrap();
            let mut writer = self.db.census_writer().await;
            let mut epoch = sent.try_recv().unwrap();
            writer.commit_census(&mut epoch).await.unwrap();
            checks.stored(checked.seen);
            let nip11 = rows
                .into_iter()
                .filter(|r| r.kind == CheckKind::Nip11)
                .map(|r| (r.relay, r))
                .collect();
            (nip11, docs)
        }

        /// The connections of the day in the row of `relay` in the shared budget.
        async fn conns(&self, relay: RelayId) -> i64 {
            let sql = "SELECT conns_day::bigint FROM relay_status WHERE relay_url_id = $1";
            let row = self
                .db
                .postgres()
                .query_one(sql, &[&relay.0.cast_signed()])
                .await;
            row.unwrap().get(0)
        }

        async fn count(&self, sql: &str) -> u64 {
            count(&self.db, sql).await
        }

        /// The stored document that `row` names.
        async fn doc(&self, row: &CheckRow) -> Stored {
            let sql = "SELECT body, toUnixTimestamp64Milli(first_at), facts, rule_version FROM docs FINAL \
                 WHERE sha256 = unhex(?)";
            let mut hex = String::new();
            for b in row.doc.unwrap() {
                write!(hex, "{b:02x}").unwrap();
            }
            let query = self.db.clickhouse().query(sql).bind(hex);
            let (body, first_at_ms, facts, rule_version) = query.fetch_one().await.unwrap();
            Stored {
                body,
                first_at_ms,
                facts,
                rule_version,
            }
        }

        /// Rules of version 0 made the facts and the codes of every stored document.
        async fn older_rules(&self) {
            self.sql("CREATE TABLE old AS docs ENGINE = Memory").await;
            self.sql("INSERT INTO old SELECT sha256, body, first_at, '', 0 FROM docs")
                .await;
            self.sql("TRUNCATE TABLE docs").await;
            self.sql("INSERT INTO docs SELECT * FROM old").await;
            self.sql(
                "ALTER TABLE checks UPDATE rule_version = 0, conformance = [] WHERE type = 'nip11' \
                 SETTINGS mutations_sync = 1",
            )
            .await;
        }

        async fn sql(&self, sql: &str) {
            self.db.clickhouse().query(sql).execute().await.unwrap();
        }
    }

    struct Stored {
        body: String,
        first_at_ms: i64,
        facts: String,
        rule_version: u8,
    }

    impl Stored {
        /// The facts in the relay document: the type that its readers read them into.
        fn check(&self) -> Nip11Check {
            let mut doc =
                json!({"at_ms": 0, "status": "ok", "conformance_errors": [], "rule_version": 1});
            let facts: Value = serde_json::from_str(&self.facts).unwrap();
            doc.as_object_mut()
                .unwrap()
                .extend(facts.as_object().unwrap().clone());
            serde_json::from_value(doc).unwrap()
        }

        fn keys(&self) -> Vec<String> {
            let facts: Value = serde_json::from_str(&self.facts).unwrap();
            facts.as_object().unwrap().keys().cloned().collect()
        }
    }

    async fn count(db: &TempDb, sql: &str) -> u64 {
        db.clickhouse().query(sql).fetch_one().await.unwrap()
    }

    async fn dialer(db: &TempDb, time: &Virtual, hosts: Hosts) -> Net<Hosts> {
        let clock: Arc<dyn Clock> = Arc::new(time.clone());
        Net::new(
            Guard::default(),
            hosts,
            Table::new(Arc::clone(&clock), &NetMetrics::default()),
            clock,
            Coordination::connect(&db.postgres_url()).await.unwrap(),
            Duration::from_millis(200),
        )
    }

    async fn register(
        db: &TempDb,
        hosts: &Hosts,
        name: &str,
        addr: SocketAddr,
        state: &str,
        health: &str,
    ) -> RelayId {
        let host = format!("{name}.test");
        let names = &hosts.0;
        names.lock().unwrap().insert(host.clone(), vec![addr.ip()]);
        let url = canonical(&format!("ws://{host}:{}", addr.port())).unwrap();
        let sql = "WITH h AS (INSERT INTO host (name, network) VALUES ($1, 'clearnet') RETURNING id) \
             INSERT INTO relay_url (url, norm_version, host, network, state, health, state_at, discovered_at, \
               discovered_source) \
             SELECT $2, 1, h.id, 'clearnet', $3, $4, now(), now(), 'seed' FROM h RETURNING id";
        let row = db
            .postgres()
            .query_one(sql, &[&host, &url.as_str(), &state, &health])
            .await
            .unwrap();
        RelayId(row.get::<_, i32>(0).cast_unsigned())
    }

    async fn replay(relays: usize, hostile: Vec<Hostile>) -> Handle {
        let config = Config {
            corpus: Vec::new(),
            relays,
            rate: Rate::off(),
            hostile,
            classes: Vec::new(),
            served_log: None,
        };
        Server::spawn(config).await.unwrap()
    }

    /// The GETs of the replay relay `i`: its HTTP requests that are no upgrade.
    fn gets(net: &Handle, i: usize) -> usize {
        let c = net.counters(i);
        c.http.len() - c.upgrades.len()
    }

    /// The raw answer to a `GET`: what `head` and `body` say, and nothing that a client asked for.
    fn answer(head: &str, body: impl AsRef<[u8]>) -> Vec<u8> {
        let body = body.as_ref();
        let mut out =
            format!("HTTP/1.1 {head}\r\ncontent-length: {}\r\n\r\n", body.len()).into_bytes();
        out.extend_from_slice(body);
        out
    }

    /// The head of an answer with a document.
    const OK: &str =
        "200 OK\r\ncontent-type: application/nostr+json\r\naccess-control-allow-origin: *";

    /// The connections that a server got, each with the path of its `GET`, or `upgrade`.
    type Opened = Arc<Mutex<Vec<String>>>;

    /// A relay behind a proxy that answers each upgrade with 502 and the `GET` of a path with `reply`; with `again` it
    /// sends that again until the client goes.
    async fn site(
        reply: impl Fn(&str) -> Vec<u8> + Send + 'static,
        again: bool,
    ) -> (SocketAddr, Opened) {
        let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).await.unwrap();
        let addr = listener.local_addr().unwrap();
        let opened = Opened::default();
        let seen = Arc::clone(&opened);
        tokio::spawn(async move {
            loop {
                let (mut stream, _) = listener.accept().await.unwrap();
                let mut head = Vec::new();
                while !head.ends_with(b"\r\n\r\n") {
                    match stream.read_u8().await {
                        Ok(b) => head.push(b),
                        Err(_) => break,
                    }
                }
                let head = String::from_utf8_lossy(&head).to_lowercase();
                if head.contains("upgrade: websocket") {
                    seen.lock().unwrap().push("upgrade".to_owned());
                    let _ = stream.write_all(&answer("502 Bad Gateway", "")).await;
                    continue;
                }
                let path = head.split(' ').nth(1).unwrap_or_default();
                seen.lock().unwrap().push(path.to_owned());
                let bytes = reply(path);
                // The client closes at its limit: the write after it fails.
                while stream.write_all(&bytes).await.is_ok() && again {}
            }
        });
        (addr, opened)
    }

    /// The answer that redirects to `url`.
    fn to(status: &str, url: &str) -> Vec<u8> {
        answer(&format!("{status}\r\nlocation: {url}"), "")
    }

    /// A raw server that sends `bytes` once.
    async fn fixed(bytes: Vec<u8>) -> SocketAddr {
        site(move |_| bytes.clone(), false).await.0
    }

    // Property: the checks of three intervals of a relay whose document changes its `created_at_lower_limit` at every GET give 3
    // `nip11` rows with one `doc_norm`, and one `docs` row that each of them names; a changed `software` (the document
    // changes between two checks) gives a second `docs` row, which the row of that check names. The key of a `docs` row
    // is the sha256 of its body. Source of truth: docs/spec/census.md#check-result (`docs`) and #cadence (every 6 h);
    // the replay mode `CatchAll`, which raises the field at each GET; SQL.
    #[tokio::test]
    async fn volatile_document() {
        let volatile = Hostile::CatchAll {
            nip11_root_only: false,
            volatile_limit: true,
        };
        let net = replay(0, vec![volatile]).await;
        let doc = |software| json!({"software": software, "supported_nips": [1]});
        net.set_nip11(0, Some(doc("https://a.test/one")));
        let w = World::new().await;
        w.relay("volatile", net.addr(0), "active", "up").await;
        let mut checks = w.checks();
        for n in 0..3 {
            w.round(&mut checks, T0 + n * GET).await;
        }
        assert_eq!(gets(&net, 0), 3);
        let rows = "SELECT count() FROM checks WHERE type = 'nip11' AND status = 'ok'";
        assert_eq!(w.count(rows).await, 3);
        let versions = "SELECT uniqExact(doc, doc_norm) FROM checks WHERE type = 'nip11'";
        assert_eq!(w.count(versions).await, 1);
        assert_eq!(w.count("SELECT count() FROM docs").await, 1);

        net.set_nip11(0, Some(doc("https://a.test/two")));
        let (rows, docs) = w.round(&mut checks, T0 + 3 * GET).await;
        assert_eq!(docs, 1);
        let row = rows.values().next().unwrap();
        let stored = w.doc(row).await;
        assert_eq!(
            stored.check().software.as_deref(),
            Some("https://a.test/two")
        );
        assert_eq!(stored.first_at_ms, row.at_ms);
        assert_eq!(w.count(versions).await, 2);
        assert_eq!(w.count("SELECT count() FROM docs").await, 2);
        for (what, sql) in [
            (
                "a doc that is not stored",
                "SELECT count() FROM checks WHERE type = 'nip11' AND doc NOT IN (SELECT sha256 FROM docs)",
            ),
            (
                "a key that is not the sha256 of its body",
                "SELECT count() FROM docs WHERE sha256 != SHA256(body)",
            ),
        ] {
            assert_eq!(w.count(sql).await, 0, "{what}");
        }
    }

    // Property: a round that has room for one of two large documents stores one and the small one beside them; the check of the
    // other relay is a `skip` in our own words, with no document, and its `open` is `ok` as those of the two others. The
    // next check of that relay brings it, and nobody asks again the relays whose document is stored. After a restart, with
    // nothing of it in memory, a round asks all three and writes nothing. Source of truth: docs/spec/census.md#round-memory
    // and #cadence; the sizes written here; the `GET`s that the relays counted.
    #[tokio::test]
    async fn a_round_holds_what_fits() {
        let net = replay(3, Vec::new()).await;
        let text = |c: &str| json!({"software": c.repeat(3_000)});
        let docs = [text("a"), text("b"), json!({"software": "small"})];
        for (i, doc) in docs.iter().enumerate() {
            net.set_nip11(i, Some(doc.clone()));
        }
        let w = World::new().await;
        let mut ids = Vec::new();
        for i in 0..3 {
            let name = format!("holds{i}");
            ids.push(w.relay(&name, net.addr(i), "active", "up").await.0);
        }
        let of = |rows: &HashMap<u32, CheckRow>, id| (rows[&id].status, rows[&id].reason);
        let ok = (CheckStatus::Ok, None);

        let mut checks = w.checks().with_hold(5_000);
        let (rows, stored) = w.round(&mut checks, T0).await;
        assert_eq!((rows.len(), stored), (3, 2));
        assert_eq!(of(&rows, ids[2]), ok);
        let mut large = ids[..2].to_vec();
        large.sort_by_key(|id| rows[id].status != CheckStatus::Ok);
        assert_eq!(of(&rows, large[0]), ok);
        let waits = &rows[&large[1]];
        assert_eq!(
            of(&rows, large[1]),
            (CheckStatus::Skip, Some(CheckReason::Monitor))
        );
        assert!(waits.doc.is_none() && waits.reason_text.starts_with("no room was left "));
        assert_eq!(w.count(OPENED).await, 3);

        let (rows, stored) = w.round(&mut checks, T0 + HALF).await;
        assert_eq!((rows.len(), stored), (1, 1));
        assert_eq!(of(&rows, large[1]), ok);
        assert_eq!((0..3).map(|i| gets(&net, i)).sum::<usize>(), 4);

        let mut checks = w.checks().with_hold(10_000);
        let (rows, stored) = w.round(&mut checks, T0 + GET + HALF).await;
        assert_eq!((rows.len(), stored), (3, 0));
        assert!(rows.values().all(|r| r.doc.is_some()));
    }

    /// The answered `open` rows.
    const OPENED: &str = "SELECT count() FROM checks WHERE type = 'open' AND status = 'ok'";

    // Property: a check that found no room takes nothing from what its relay stated before: `nip11_facts`, which `bb.relay_urls`
    // reads, has the version of the document of the round before, and the new one once the check has run. Source of truth:
    // docs/spec/census.md#round-memory ("the document of the relay keeps the last result before it"); the versions here.
    #[tokio::test]
    async fn a_check_held_back_keeps_the_last_document() {
        let net = replay(2, Vec::new()).await;
        let stated = |version: &str, bytes| json!({"software": "s", "version": version, "name": "n".repeat(bytes)});
        let w = World::new().await;
        for i in 0..2 {
            net.set_nip11(i, Some(stated("1", 0)));
            w.relay(&format!("back{i}"), net.addr(i), "active", "up")
                .await;
        }
        w.round(&mut w.checks(), T0).await;
        let of = |v: &str| {
            format!("SELECT countIf(JSONExtractString(facts, 'version') = '{v}') FROM nip11_facts")
        };
        assert_eq!(w.count(&of("1")).await, 2);

        for i in 0..2 {
            net.set_nip11(i, Some(stated("2", 3_000)));
        }
        let mut checks = w.checks().with_hold(5_000);
        let (rows, _) = w.round(&mut checks, T0 + GET).await;
        let skips = rows.values().filter(|r| r.status == CheckStatus::Skip);
        assert_eq!((rows.len(), skips.count()), (2, 1));
        assert_eq!((w.count(&of("1")).await, w.count(&of("2")).await), (1, 1));
        w.round(&mut checks, T0 + GET + HALF).await;
        assert_eq!(w.count(&of("2")).await, 2);
    }

    // Property: a document of 256 KiB is stored and one byte more is a `fail` with no `docs` row; a relay with no
    // document gives `fail` `http` 404; a row with no document has no `doc`, no codes and version 0. The `open` of the
    // two raw relays failed: their `nip11` check runs. Source of truth: docs/spec/census.md#checks (row `nip11`,
    // "Dependencies") and #check-result; docs/spec/security.md#input-limits; SQL.
    #[tokio::test]
    async fn limit_and_absence() {
        let sized = |bytes: usize| {
            let doc = format!(r#"{{"software":"{}"}}"#, "s".repeat(bytes - 15));
            assert_eq!(doc.len(), bytes);
            answer(OK, doc)
        };
        let net = replay(1, Vec::new()).await;
        let w = World::new().await;
        let largest = fixed(sized(DOCUMENT_MAX)).await;
        let over = fixed(sized(DOCUMENT_MAX + 1)).await;
        let largest = w.relay("largest", largest, "active", "up").await;
        let over = w.relay("over", over, "active", "up").await;
        let none = w.relay("none", net.addr(0), "active", "up").await;
        let (rows, docs) = w.round(&mut w.checks(), T0).await;
        assert_eq!((rows.len(), docs), (3, 1));
        assert_eq!(w.doc(&rows[&largest.0]).await.body.len(), DOCUMENT_MAX);
        let failed = "SELECT count() FROM checks WHERE type = 'open' AND status = 'fail' AND http_status = 502";
        assert_eq!(w.count(failed).await, 2);
        for (relay, reason, status) in [
            (over, CheckReason::Protocol, None),
            (none, CheckReason::Http, Some(404)),
        ] {
            let row = &rows[&relay.0];
            assert_eq!(
                (row.status, row.reason, row.http_status),
                (CheckStatus::Fail, Some(reason), status)
            );
            let empty = format!(
                "SELECT count() FROM checks WHERE type = 'nip11' AND relay_url_id = {} AND doc IS NULL AND doc_norm IS NULL \
                 AND ms IS NULL AND conformance = [] AND rule_version = 0",
                relay.0
            );
            assert_eq!(w.count(&empty).await, 1, "{reason:?}");
        }
    }

    // Property: a relay that is up has its `nip11` check with its first check, then once in each 6 h; a `down` relay with
    // the check that it answers, and none while it does not; a `dormant` relay with a re-check that it
    // answers, and none with another. A restart keeps the place: the check before is in the store. Source of truth: the
    // `nip11` row of the table of docs/spec/census.md#cadence; the GETs that the replay relays counted.
    #[tokio::test]
    async fn cadence() {
        let net = replay(5, Vec::new()).await;
        for i in 0..5 {
            net.set_nip11(i, Some(json!({"version": "1"})));
        }
        let w = World::new().await;
        for (i, (name, state, health)) in [
            ("up", "active", "up"),
            ("back", "active", "down"),
            ("awake", "dormant", "down"),
            ("gone", "active", "down"),
            ("asleep", "dormant", "down"),
        ]
        .into_iter()
        .enumerate()
        {
            w.relay(name, net.addr(i), state, health).await;
        }
        net.kill(3).await;
        net.kill(4).await;
        let recheck =
            "UPDATE relay_url SET recheck_at = to_timestamp(1796853600) WHERE state = 'dormant'";
        w.db.postgres().batch_execute(recheck).await.unwrap();
        let got = || [0, 1, 2, 3, 4].map(|i| gets(&net, i));

        let mut checks = w.checks();
        w.round(&mut checks, T0).await;
        assert_eq!(got(), [1, 1, 1, 0, 0]);
        let checked = "SELECT uniqExact(relay_url_id) FROM checks WHERE type = 'open'";
        assert_eq!(w.count(checked).await, 5);
        // What the judgement of an answered round makes of the two.
        let up = "UPDATE relay_url SET state = 'active', health = 'up' WHERE url LIKE '%back%' OR url LIKE '%awake%'";
        w.db.postgres().batch_execute(up).await.unwrap();
        for n in 1..=12 {
            w.round(&mut checks, T0 + n * HALF).await;
        }
        assert_eq!(got(), [2, 2, 2, 0, 0]);

        for n in 13..=24 {
            if n % 4 == 1 {
                checks = w.checks();
            }
            w.round(&mut checks, T0 + n * HALF).await;
        }
        assert_eq!(got(), [3, 3, 3, 0, 0]);
    }

    // Property: a `GET` that the budget has no room for makes no request and no row, and goes with the next check of
    // the relay: here the `open` takes the last of the 12 connections of the relay. A host that refuses the `open`
    // with 429 is paused: no `GET` goes out until the pause ends, each `nip11` check in it is `skip` `monitor`, and the
    // first check after it has its `GET`. Restricted: both. Source of truth: docs/spec/collect.md#limits (12, one back
    // each 5 min),
    // docs/spec/census.md#cadence ("gets `skip` with reason `monitor` until the pause ends"); the GETs that the replay
    // relays counted.
    #[tokio::test]
    async fn budget_and_pause_hold_the_get() {
        let refuse = Hostile::Refuse(Refusal::Upgrade {
            status: 429,
            retry_after_s: Some(3_600),
            headers: Vec::new(),
        });
        let net = replay(1, vec![refuse]).await;
        let w = World::new().await;
        let full = w.relay("full", net.addr(0), "active", "up").await;
        let paused = w.relay("paused", net.addr(1), "active", "up").await;
        w.taken_at_its_check(full, T0, 11).await;
        let got = || (gets(&net, 0), gets(&net, 1));
        let skipped = |rows: &HashMap<u32, CheckRow>| {
            let row = &rows[&paused.0];
            (row.status, row.reason) == (CheckStatus::Skip, Some(CheckReason::Monitor))
        };

        let mut checks = w.checks();
        let (rows, _) = w.round(&mut checks, T0).await;
        assert!(rows.len() == 1 && skipped(&rows), "{rows:?}");
        w.taken_at_its_check(full, T0 + HALF, 11).await;
        let (rows, _) = w.round(&mut checks, T0 + HALF).await;
        assert!(rows.len() == 1 && skipped(&rows), "{rows:?}");
        assert_eq!(got(), (0, 0));
        net.set_hostile(1, None).unwrap();
        // The pause is an hour and its spread, up to a fifth.
        let (rows, _) = w.round(&mut checks, T0 + 3 * HALF).await;
        assert_eq!(rows.len(), 2, "{rows:?}");
        assert_eq!(got(), (1, 1));
    }

    // Property: a relay that the canary probe checked at the start of its round gets no second `open` there, and still
    // the `GET` that is due with its check, so a relay whose check point is always at its probe has its document. The
    // `GET` of a relay of the pool leaves the connections of its next probe: in a pool of 9 two, one for each family, so
    // the 10 connections before it hold it, and do not hold that of a relay outside the pool.
    // Source of truth: docs/spec/census.md#canary ("Canary relays", "Canary probe"); the GETs and the upgrades that the
    // relays counted.
    #[tokio::test]
    async fn a_canary_relay() {
        let net = replay(3, Vec::new()).await;
        let w = World::new().await;
        let mut ids = Vec::new();
        for (i, name) in ["busy", "roomy", "outside"].into_iter().enumerate() {
            ids.push(w.relay(name, net.addr(i), "active", "up").await);
        }
        for id in [ids[0], ids[2]] {
            w.taken_at_its_check(id, T0 + HALF, 9).await;
        }
        let mut pool: Vec<RelayUrl> = (0..7)
            .map(|i| canonical(&format!("wss://other{i}.test")).unwrap())
            .collect();
        for (i, name) in ["busy", "roomy"].into_iter().enumerate() {
            pool.push(canonical(&format!("ws://{name}.test:{}", net.addr(i).port())).unwrap());
        }
        let probe = [CheckKind::Open, CheckKind::Read]
            .map(|kind| CheckRow::new(kind, 1, ids[1].0, T0 + HALF, CheckStatus::Ok));

        let mut checks = w.checks();
        checks.pool(&pool);
        checks.probed(&mut probe.to_vec());
        let (rows, _) = w.round(&mut checks, T0 + HALF).await;
        let got = [0, 1, 2].map(|i| (net.counters(i).upgrades.len(), gets(&net, i)));
        assert_eq!(got, [(1, 0), (0, 1), (1, 1)]);
        assert_eq!(rows.len(), 2);
    }

    // Property: `docs.facts` holds the fields of the relay document that the NIP-11 document states and no other key,
    // and reads into the type of `latest.nip11`: every field as stated; a string `max_limit` absent and the limit
    // beside it kept; a retention `time` that is `null` kept as `null`. A second check of one body writes no `docs`
    // row. Two relays that give one new body in one round give one row (race), and a relay that gives it an hour later
    // names it: `first_at` stays the time of the first check. Source of truth: `core::doc::Nip11Check`,
    // docs/spec/census.md#check-result (`docs`); the documents and the values are written here by hand.
    #[tokio::test]
    async fn facts_with_document() {
        let net = replay(5, Vec::new()).await;
        let every = json!({
            "name": "n", "description": "d", "banner": "https://a.test/b", "icon": "https://a.test/i",
            "pubkey": "ab".repeat(32), "self": "cd".repeat(32), "contact": "mailto:a@a.test",
            "supported_nips": [1, 11], "software": "https://a.test/r", "version": "2",
            "terms_of_service": "https://a.test/t", "payments_url": "https://a.test/p", "fees": {"admission": []},
            "limitation": {
                "max_message_length": 1, "max_subscriptions": 2, "max_limit": 500, "max_subid_length": 3,
                "max_event_tags": 4, "max_content_length": 5, "min_pow_difficulty": 6, "auth_required": false,
                "payment_required": true, "restricted_writes": false, "created_at_lower_limit": 7,
                "created_at_upper_limit": 900, "default_limit": 8
            },
            "retention": [{"kinds": [0, [5, 7]], "time": 3600, "count": 10}], "x-own": 1
        });
        let text = json!({"limitation": {"max_limit": "500", "max_subscriptions": 20}});
        let forever = json!({"retention": [{"time": null}], "tags": []});
        for (i, doc) in [&every, &every, &every, &text, &forever]
            .into_iter()
            .enumerate()
        {
            net.set_nip11(i, Some(doc.clone()));
        }
        let w = World::new().await;
        let mut ids = Vec::new();
        for (i, name) in ["one", "two", "later", "text", "forever"]
            .into_iter()
            .enumerate()
        {
            let state = if name == "later" {
                "excluded"
            } else {
                "active"
            };
            ids.push(w.relay(name, net.addr(i), state, "up").await.0);
        }
        let mut checks = w.checks();
        let (rows, docs) = w.round(&mut checks, T0).await;
        assert_eq!((rows.len(), docs), (4, 3));
        assert_eq!(rows[&ids[0]].doc, rows[&ids[1]].doc);
        let first = rows[&ids[0]].at_ms.min(rows[&ids[1]].at_ms);

        let stored = w.doc(&rows[&ids[0]]).await;
        assert_eq!((stored.first_at_ms, stored.rule_version), (first, 1));
        assert_eq!(serde_json::from_str::<Value>(&stored.body).unwrap(), every);
        assert_eq!(
            stored.keys(),
            [
                "declared_nips",
                "limitation",
                "retention",
                "software",
                "version"
            ]
        );
        let c = stored.check();
        assert_eq!(c.software.as_deref(), Some("https://a.test/r"));
        assert_eq!(c.version.as_deref(), Some("2"));
        assert_eq!(c.declared_nips, Some(vec![1, 11]));
        assert_eq!(
            c.limitation,
            Some(Limitation {
                max_limit: Some(500),
                max_message_length: Some(1),
                max_subscriptions: Some(2),
                max_event_tags: Some(4),
                max_content_length: Some(5),
                min_pow_difficulty: Some(6),
                auth_required: Some(false),
                payment_required: Some(true),
                restricted_writes: Some(false),
                created_at_lower_limit: Some(7),
                created_at_upper_limit: Some(900),
            })
        );
        assert_eq!(
            c.retention,
            Some(vec![RetentionEntry {
                kinds: Some(vec![KindRange::One(0), KindRange::Range([5, 7])]),
                time: Some(Some(3600)),
                count: Some(Some(10)),
            }])
        );

        for id in &ids[3..] {
            assert_eq!(w.doc(&rows[id]).await.rule_version, 1);
        }
        let stored = w.doc(&rows[&ids[3]]).await;
        assert_eq!(stored.facts, r#"{"limitation":{"max_subscriptions":20}}"#);
        assert_eq!(stored.check().limitation.unwrap().max_limit, None);
        assert_eq!(rows[&ids[3]].conformance, ["type:limitation.max_limit"]);
        let stored = w.doc(&rows[&ids[4]]).await;
        assert_eq!(stored.facts, r#"{"retention":[{"time":null}]}"#);
        assert_eq!(stored.check().retention.unwrap()[0].time, Some(None));

        let unblock = "UPDATE relay_url SET state = 'active' WHERE state = 'excluded'";
        w.db.postgres().batch_execute(unblock).await.unwrap();
        let (rows, docs) = w.round(&mut checks, T0 + GET).await;
        assert_eq!((rows.len(), docs), (5, 0));
        let stored = w.doc(&rows[&ids[2]]).await;
        assert_eq!(stored.first_at_ms, first);
        assert_eq!(w.count("SELECT count() FROM docs").await, 3);
    }

    // Property: one body answered with and without the header `Access-Control-Allow-Origin` gives two `nip11` rows
    // whose codes differ by `cors` alone, sorted, with the version of the rules, and one document. Source of truth:
    // docs/spec/census.md#nip11-rules and #check-result (`conformance`); SQL.
    #[tokio::test]
    async fn conformance_in_row() {
        let body = r#"{"software":"r","version":2,"tags":1}"#;
        let w = World::new().await;
        let with = fixed(answer(OK, body)).await;
        let without = fixed(answer("200 OK", body)).await;
        let with = w.relay("with", with, "active", "up").await;
        let without = w.relay("without", without, "active", "up").await;
        let (rows, docs) = w.round(&mut w.checks(), T0).await;
        assert_eq!((rows.len(), docs), (2, 1));
        for (relay, codes) in [
            (with, "['legacy:tags','type:version','url:software']"),
            (
                without,
                "['cors','legacy:tags','type:version','url:software']",
            ),
        ] {
            let sql = format!(
                "SELECT count() FROM checks WHERE type = 'nip11' AND relay_url_id = {} AND conformance = {codes} \
                 AND rule_version = 1",
                relay.0
            );
            assert_eq!(w.count(&sql).await, 1, "{codes}");
        }
    }

    // Property: a relay whose rows older rules wrote (`rule_version` 0, no facts) gets at its next document the same
    // `docs` row with the facts and version 1: the sha256, the body and `first_at` stay, also when the document of the
    // relay is volatile, so its body today is another one. The check after it writes nothing. Source of truth:
    // docs/spec/census.md#check-result (`docs`: "The census writes the row of a body again under newer rules"); the
    // rows of version 0 are made here with SQL.
    #[tokio::test]
    async fn facts_follow_the_rules() {
        let volatile = Hostile::CatchAll {
            nip11_root_only: false,
            volatile_limit: true,
        };
        let net = replay(1, vec![volatile]).await;
        for i in 0..2 {
            net.set_nip11(i, Some(json!({"version": i.to_string()})));
        }
        let w = World::new().await;
        let ids = [
            w.relay("same", net.addr(0), "active", "up").await.0,
            w.relay("volatile", net.addr(1), "active", "up").await.0,
        ];
        let (rows, docs) = w.round(&mut w.checks(), T0).await;
        assert_eq!((rows.len(), docs), (2, 2));
        let mut before = Vec::new();
        for id in ids {
            before.push(w.doc(&rows[&id]).await);
        }
        w.older_rules().await;

        let mut checks = w.checks();
        let (after, docs) = w.round(&mut checks, T0 + GET).await;
        assert_eq!((after.len(), docs), (2, 2));
        for (id, old) in ids.iter().zip(&before) {
            assert_eq!(after[id].doc, rows[id].doc);
            assert_eq!(after[id].rule_version, 1);
            let new = w.doc(&after[id]).await;
            assert_eq!(new.rule_version, 1);
            assert_eq!(
                (&new.body, new.first_at_ms, &new.facts),
                (&old.body, old.first_at_ms, &old.facts)
            );
        }
        assert_eq!(w.count("SELECT count() FROM docs FINAL").await, 2);
        let (rows, docs) = w.round(&mut checks, T0 + 2 * GET).await;
        assert_eq!((rows.len(), docs), (2, 0));
    }

    // Property: the stored bodies that a round writes again under newer rules have the bound of those that it gets: of two
    // that do not fit together one is written, the check of the other relay did not run, and the next one writes it.
    // Source of truth: docs/spec/census.md#round-memory; the sizes written here: two documents of 2,000 spaces more in the
    // stored body than in the one of today, so that only the stored ones are large.
    #[tokio::test]
    async fn older_bodies_have_the_bound() {
        let compact = Arc::new(AtomicBool::new(false));
        let w = World::new().await;
        let mut ids = Vec::new();
        for n in 0..2 {
            let compact = Arc::clone(&compact);
            let of = move |_: &str| {
                let spaces = match compact.load(Ordering::Relaxed) {
                    true => 0,
                    false => 2_000,
                };
                answer(OK, format!(r#"{{"version":"{n}"{}}}"#, " ".repeat(spaces)))
            };
            let at = site(of, false).await.0;
            ids.push(w.relay(&format!("old{n}"), at, "active", "up").await.0);
        }
        let (rows, docs) = w.round(&mut w.checks(), T0).await;
        assert_eq!((rows.len(), docs), (2, 2));
        w.older_rules().await;
        compact.store(true, Ordering::Relaxed);

        let mut checks = w.checks().with_hold(3_000);
        let version = "SELECT sum(rule_version) FROM docs FINAL";
        let (after, docs) = w.round(&mut checks, T0 + GET).await;
        assert_eq!((after.len(), docs, w.count(version).await), (2, 1, 1));
        let waits: Vec<u32> = ids
            .iter()
            .copied()
            .filter(|id| after[id].doc.is_none())
            .collect();
        assert_eq!(waits.len(), 1);
        assert_eq!(after[&waits[0]].status, CheckStatus::Skip);
        let (next, docs) = w.round(&mut checks, T0 + GET + HALF).await;
        assert_eq!((next.len(), docs, w.count(version).await), (1, 1, 2));
        assert_eq!(next[&waits[0]].doc, rows[&waits[0]].doc);
        assert_eq!(w.count("SELECT count() FROM docs FINAL").await, 2);
    }

    // Property: each answer that a hostile, a broken or a restricted relay gives ends the check in one row with its
    // status, its reason and words of our own: a body that never ends, HTML, a cut document, bytes that are no UTF-8, a
    // raw control character, arrays 200 levels deep, a JSON array, 401, 403, 429, 500, a redirect to a private address
    // and one without end. None of them pauses the host, and none gives a `docs` row. A document is one whatever its
    // content type, behind a redirect too, and an escaped control character in it is stored as the escape. Source of
    // truth: docs/spec/census.md#checks (row `nip11`: "200 and the body is a JSON object"), #check-result (the
    // reasons), #refused (the class is of an upgrade and of a request) and #dial-guard (the redirects); the answers
    // written here.
    #[tokio::test]
    async fn hostile_answers() {
        use CheckReason::{BlockedAddress, Http, Protocol};
        let w = World::new().await;
        let deep = format!(r#"{{"x":{}{}}}"#, "[".repeat(200), "]".repeat(200));
        let mut want = Vec::new();
        for (name, bytes, reason, status) in [
            ("html", answer(OK, "<html>mark</html>"), Protocol, None),
            ("cut", answer(OK, r#"{"name":"mark"#), Protocol, None),
            ("utf8", answer(OK, b"{\"name\":\"\xff\"}"), Protocol, None),
            (
                "raw",
                answer(OK, b"{\"name\":\"\x1b[31m\"}"),
                Protocol,
                None,
            ),
            ("deep", answer(OK, deep), Protocol, None),
            ("array", answer(OK, r#"["mark"]"#), Protocol, None),
            ("auth", answer("401 mark", "mark"), Http, Some(401)),
            ("forbidden", answer("403 mark", "mark"), Http, Some(403)),
            (
                "limited",
                answer("429 mark\r\nretry-after: 600", ""),
                Http,
                Some(429),
            ),
            ("broken", answer("500 mark", "{}"), Http, Some(500)),
            (
                "inside",
                to("302 mark", "http://10.0.0.1/mark"),
                BlockedAddress,
                None,
            ),
            ("circle", to("301 mark", "/mark"), Http, Some(301)),
        ] {
            let relay = w.relay(name, fixed(bytes).await, "active", "up").await;
            want.push((name, relay.0, reason, status));
        }
        // No `content-length`: the body goes on for as long as the client reads.
        let mut endless = format!("HTTP/1.1 {OK}\r\n\r\n").into_bytes();
        endless.extend([b'['; 1 << 16]);
        let (endless, _) = site(move |_| endless.clone(), true).await;
        let relay = w.relay("endless", endless, "active", "up").await;
        want.push(("endless", relay.0, Protocol, None));

        let escaped = r#"{"software":"https://a.test/\u001b[31m"}"#;
        let html = answer("200 OK\r\ncontent-type: text/html", escaped);
        let html = fixed(html).await;
        let plain = w.relay("plain", html, "active", "up").await;
        let there = to("307 mark", &format!("http://plain.test:{}/", html.port()));
        let moved = w.relay("moved", fixed(there).await, "active", "up").await;

        let (rows, docs) = w.round(&mut w.checks(), T0).await;
        assert_eq!((rows.len(), docs), (want.len() + 2, 1));
        for (name, relay, reason, status) in want {
            let row = &rows[&relay];
            assert_eq!(
                (row.status, row.reason, row.http_status),
                (CheckStatus::Fail, Some(reason), status),
                "{name}"
            );
            assert!(row.doc.is_none() && row.conformance.is_empty(), "{name}");
            assert!(
                !row.reason_text.is_empty() && !row.reason_text.contains("mark"),
                "{name}: {}",
                row.reason_text
            );
        }
        for relay in [plain, moved] {
            let row = &rows[&relay.0];
            assert_eq!((row.status, row.reason), (CheckStatus::Ok, None));
            assert_eq!(row.conformance, ["cors", "url:software"]);
            assert_eq!(w.doc(row).await.facts, escaped);
        }
        let paused = "SELECT count(*) FROM relay_status WHERE refused_until IS NOT NULL";
        let paused = w.db.postgres().query_one(paused, &[]).await.unwrap();
        assert_eq!(paused.get::<_, i64>(0), 0);
    }

    // Property: the round ends with 16 relays whose `GET` is redirected to one URL (hostile), and no dial of it waits for
    // a new connection: the URL gets its 12 and those that come back while the turns of its host pass, as many checks give
    // the document, and each other one gives no row but a line of the log, and goes again with the next check of its relay.
    // Source of truth: docs/spec/collect.md#limits (12, one back each 5 min) and docs/spec/census.md#pace, rule 2
    // ("late"), and #cadence; the connections that the servers counted, on a clock that fails the test at a wait for the
    // budget.
    #[tokio::test]
    async fn redirects_to_one_url_end_the_round() {
        let log = Text::of_this_thread();
        let w = World::new().await;
        let (landing, landed) = site(|_| answer(OK, r#"{"version":"1"}"#), false).await;
        w.name("landing.test", landing);
        let (mut opened, mut ids) = (Vec::new(), Vec::new());
        for i in 0..16 {
            let url = format!("http://landing.test:{}/", landing.port());
            let (addr, seen) = site(move |_| to("302 Found", &url), false).await;
            ids.push(w.relay(&format!("r{i}"), addr, "active", "up").await.0);
            opened.push(seen);
        }
        let gets = || -> usize {
            let seen = opened.iter().map(|o| o.lock().unwrap().clone());
            seen.flatten().filter(|p| p == "/").count()
        };
        let mut checks = w.checks();
        let (rows, docs) = w.round(&mut checks, T0).await;
        let back = usize::try_from((w.time.unix_ms() - T0) / 300_000).unwrap();
        let (got, most) = (rows.len(), (12 + back).min(15));
        assert!((12..=most).contains(&got), "{got} with {back} back");
        assert_eq!(docs, 1);
        assert!(
            rows.values().all(|r| r.status == CheckStatus::Ok),
            "{rows:?}"
        );
        assert_eq!((gets(), landed.lock().unwrap().len()), (16, got));
        let late = "its connection would wait for the budget";
        assert_eq!(log.take().matches(late).count(), 16 - got);
        ids.retain(|id| !rows.contains_key(id));
        // The interval of another one can start here too.
        let (rows, _) = w.round(&mut checks, T0 + HOUR).await;
        assert!(ids.iter().all(|id| rows.contains_key(id)), "{rows:?}");
        let made = (gets(), landed.lock().unwrap().len());
        assert_eq!(made, (16 + rows.len(), got + rows.len()));
    }

    // Property: each redirect of a `GET` is a connection of the shared budget and a turn of its own. On the host of the
    // relay: `conns_day` is the connections that the server got, each `GET` 20 s after the one before; the 12th
    // connection is the last one, so the redirect after it gives no row; a redirect to another relay of the host counts
    // in the row of that one. On another host: it goes out while the row that counts it, that of the relay with the URL or
    // else of the first relay of the host, has fewer than 6 of its 12 connections taken, and its host fewer than 30; a
    // redirect to another URL of the host of the check leaves a canary relay there the connections of its next probe, 2
    // of the 12; and in no pause (`skip` `monitor`). Each `GET` with no row has a line of the log. Restricted: the
    // cases with no connection. Source of truth: docs/spec/census.md#pace, rule 2, and #canary;
    // docs/spec/collect.md#limits; `relay_status` read with SQL; the connections that the servers counted.
    #[tokio::test]
    async fn redirects_in_the_budget() {
        let log = Text::of_this_thread();
        // Each checked relay is new, so its check is due at once.
        let w = World::new().await;
        let doc = || answer(OK, r#"{"version":"1"}"#);
        let chain = move |path: &str| match path {
            "/" => to("302 Found", "/n1"),
            "/n1" => to("302 Found", "/n2"),
            "/n2" => to("302 Found", "/n3"),
            _ => doc(),
        };
        let time = w.time.clone();
        let at_ms = Arc::new(Mutex::new(Vec::new()));
        let times = Arc::clone(&at_ms);
        let timed = move |path: &str| {
            times.lock().unwrap().push(time.unix_ms());
            chain(path)
        };
        let (addr, opened) = site(timed, false).await;
        let whole = w.relay("whole", addr, "active", "unknown").await;
        let (rows, _) = w.round(&mut w.checks(), T0).await;
        assert_eq!(rows[&whole.0].status, CheckStatus::Ok);
        let got = opened.lock().unwrap().clone();
        assert_eq!(got, ["upgrade", "/", "/n1", "/n2", "/n3"]);
        assert_eq!(w.conns(whole).await, 5);
        for pair in at_ms.lock().unwrap().windows(2) {
            assert!(pair[1] - pair[0] >= 20_000, "{pair:?}");
        }

        let others = Coordination::connect(&w.db.postgres_url()).await.unwrap();
        let now = UNIX_EPOCH + Duration::from_millis(T0.unsigned_abs());
        let before = async |relay, n| {
            for _ in 0..n {
                others.count_connection(relay, now).await.unwrap();
            }
        };
        let (addr, full) = site(chain, false).await;
        let near = w.relay("near", addr, "active", "unknown").await;
        before(near, 9).await;
        // Not due, so each connection of it is a redirect.
        let (addr, root) = site(
            move |path| match path {
                "/a" => to("302 Found", "/"),
                _ => doc(),
            },
            false,
        )
        .await;
        let home = w.relay("home", addr, "dormant", "down").await;
        let path = w.beside(home, "/a", "active", "unknown").await;

        // In the pool, with 8 taken: its `open` and its `GET` leave the 2 of its next probe, and a redirect would not.
        let (addr, pooled) = site(chain, false).await;
        let pool_port = addr.port();
        let probed = w.relay("probed", addr, "active", "unknown").await;
        before(probed, 8).await;

        let mut away = Vec::new();
        for (name, path, counted, beside) in [
            ("five", "/", 5, 0),
            ("six", "/", 6, 0),
            ("document", "/doc", 5, 0),
            ("documents", "/doc", 6, 0),
            ("quiet", "/", 0, 29),
            ("crowd", "/", 0, 30),
            ("paused", "/", 0, 0),
        ] {
            let (addr, opened) = site(move |_| doc(), false).await;
            let target = w.relay(name, addr, "dormant", "down").await;
            before(target, counted).await;
            let other = w.beside(target, "/other", "dormant", "down").await;
            before(other, beside).await;
            let url = format!("http://{name}.test:{}", addr.port());
            let from = fixed(to("302 Found", &format!("{url}{path}"))).await;
            let from = w
                .relay(&format!("to-{name}"), from, "active", "unknown")
                .await;
            away.push((name, target, from, opened, url));
        }
        let rest = "UPDATE relay_url SET recheck_at = to_timestamp(1796940000) WHERE state = 'dormant'; \
             UPDATE relay_url SET state = 'excluded' WHERE url LIKE '%whole%'";
        w.db.postgres().batch_execute(rest).await.unwrap();
        let hour = Duration::from_secs(3_600);
        let paused = away.last().unwrap();
        others
            .pause_host(paused.1, now, now + hour, 3_600)
            .await
            .unwrap();
        let mut checks = w.checks();
        checks.pool(&vec![
            canonical(&format!("ws://probed.test:{pool_port}"))
                .unwrap();
            9
        ]);
        let (rows, _) = w.round(&mut checks, T0).await;

        assert_eq!(full.lock().unwrap().clone(), ["upgrade", "/", "/n1"]);
        assert_eq!(w.conns(near).await, 12);
        assert!(!rows.contains_key(&near.0));
        assert_eq!(pooled.lock().unwrap().clone(), ["upgrade", "/"]);
        assert_eq!(w.conns(probed).await, 10);
        assert!(!rows.contains_key(&probed.0));
        assert_eq!(root.lock().unwrap().clone(), ["upgrade", "/a", "/"]);
        assert_eq!((w.conns(path).await, w.conns(home).await), (2, 1));
        assert_eq!(rows[&path.0].status, CheckStatus::Ok);
        let ok = Some((CheckStatus::Ok, None));
        let got = away.iter().map(|(name, _, from, opened, _)| {
            let row = rows.get(&from.0).map(|r| (r.status, r.reason));
            (*name, opened.lock().unwrap().len(), row)
        });
        let skip = Some((CheckStatus::Skip, Some(CheckReason::Monitor)));
        assert_eq!(
            got.collect::<Vec<_>>(),
            [
                ("five", 1, ok),
                ("six", 0, None),
                ("document", 1, ok),
                ("documents", 0, None),
                ("quiet", 1, ok),
                ("crowd", 0, None),
                ("paused", 0, skip),
            ]
        );
        for (i, conns) in [(0, 6), (2, 6), (4, 1)] {
            assert_eq!(w.conns(away[i].1).await, conns, "{}", away[i].0);
        }
        let text = log.take();
        for from in [near, probed, away[1].2, away[3].2, away[5].2] {
            let line = format!(
                "relay_id={} why=the budget let no connection of it go",
                from.0
            );
            assert_eq!(text.matches(&line).count(), 1, "{line} in {text}");
        }
    }

    // Property: a redirect that makes no connection takes none of the census at the host that it leads to, when the
    // relay there has no room and when PostgreSQL refuses the count of its connection: after 12 of them, where the
    // census has 10 connections of a host in an hour, another relay of the host has its check in the same hour. Source
    // of truth: docs/spec/census.md#host-part; the connections that the server counted.
    #[tokio::test]
    async fn a_redirect_with_no_room_takes_no_part() {
        for uncounted in [false, true] {
            let mut w = World::new().await;
            let net = dialer(&w.db, &w.time, w.hosts.clone()).await;
            w.net = net.in_role(true);
            let (addr, opened) = site(|_| answer(OK, "{}"), false).await;
            let full = w.relay("full", addr, "dormant", "down").await;
            w.beside(full, "/beside", "dormant", "down").await;
            let url = format!("http://full.test:{}/", addr.port());
            for i in 0..12 {
                let from = fixed(to("302 Found", &url)).await;
                w.relay(&format!("from{i}"), from, "active", "unknown")
                    .await;
            }
            let others = Coordination::connect(&w.db.postgres_url()).await.unwrap();
            let now = UNIX_EPOCH + Duration::from_millis(T0.unsigned_abs());
            others.count_connection(full, now).await.unwrap();
            let due = format!(
                "UPDATE relay_url SET recheck_at = to_timestamp({0} + 86400) WHERE id = {1}; \
                 UPDATE relay_url SET recheck_at = to_timestamp({0} + 1800) WHERE url LIKE '%/beside'",
                T0 / 1_000,
                full.0
            );
            w.db.postgres().batch_execute(&due).await.unwrap();
            let spent = format!(
                "DROP TRIGGER IF EXISTS refuse_count ON relay_status; \
                 UPDATE relay_status SET conns_full = to_timestamp({} + 7200) WHERE relay_url_id = {}",
                T0 / 1_000,
                full.0
            );
            let refused = format!(
                "CREATE FUNCTION refuse_count() RETURNS trigger LANGUAGE plpgsql AS \
                 $$BEGIN RAISE EXCEPTION 'count refused by the test'; END$$; \
                 CREATE TRIGGER refuse_count BEFORE UPDATE ON relay_status FOR EACH ROW WHEN (NEW.relay_url_id = {}) \
                 EXECUTE FUNCTION refuse_count()",
                full.0
            );
            let first = if uncounted { &refused } else { &spent };
            w.db.postgres().batch_execute(first).await.unwrap();

            let mut checks = w.checks();
            w.round(&mut checks, T0).await;
            assert!(opened.lock().unwrap().is_empty());
            // No redirect holds the turn of `/beside` in its round.
            w.db.postgres().batch_execute(&spent).await.unwrap();
            w.round(&mut checks, T0 + HALF).await;
            assert_eq!(
                opened.lock().unwrap().clone(),
                ["upgrade"],
                "uncounted: {uncounted}"
            );
        }
    }

    // Property: a redirect to the URL of a relay that is `blocked` or an alias makes no connection, on another host, in
    // a pause of that host and on the host of the check: the row of the check is `fail` `http` with the status of the
    // redirect, and the check was made, so the next one has no `GET`. The URL of an `expired` candidate is followed.
    // Source of truth: docs/spec/census.md#dial-guard, step 5, #scope and #cadence (every second check); the connections
    // that the servers counted.
    #[tokio::test]
    async fn no_redirect_to_a_blocked_relay() {
        let w = World::new().await;
        let pg = w.db.postgres();
        let others = Coordination::connect(&w.db.postgres_url()).await.unwrap();
        let now = UNIX_EPOCH + Duration::from_millis(T0.unsigned_abs());
        let gets = Arc::new(AtomicI64::new(0));
        let source = |status: u16, url: String| {
            let gets = Arc::clone(&gets);
            let reply = move |_: &str| {
                gets.fetch_add(1, Ordering::SeqCst);
                to(&format!("{status} Moved"), &url)
            };
            site(reply, false)
        };
        let mut barred = Vec::new();
        for (state, pause) in [("excluded", false), ("excluded", true), ("alias", false)] {
            let name = format!("{state}-{pause}");
            let (addr, opened) = site(|_| answer(OK, "{}"), false).await;
            let there = w.relay(&name, addr, "dormant", "down").await;
            let sql = format!(
                "UPDATE relay_url SET state = '{state}' WHERE id = {}",
                there.0
            );
            pg.batch_execute(&sql).await.unwrap();
            if pause {
                let hour = Duration::from_secs(3_600);
                let paused = others.pause_host(there, now, now + hour, 3_600).await;
                paused.unwrap();
            }
            let url = format!("http://{name}.test:{}/", addr.port());
            let (addr, _) = source(302, url).await;
            let far = w.relay(&format!("far-{name}"), addr, "active", "up").await;
            barred.push((far, 302, opened, 0));

            let (addr, opened) = source(301, "/there".to_owned()).await;
            let near = w.relay(&format!("near-{name}"), addr, "active", "up").await;
            w.beside(near, "/there", state, "unknown").await;
            // The `open` and the `GET` of the relay itself.
            barred.push((near, 301, opened, 2));
        }
        let (addr, opened) = site(|_| answer(OK, "{}"), false).await;
        w.name("expired.test", addr);
        let expired = format!("//expired.test:{}/", addr.port());
        let candidate = format!(
            "INSERT INTO candidate (url, network, discovered_at, discovered_source, last_mentioned_at, attempts, \
               status) \
             VALUES ('ws:{expired}', 'clearnet', now(), 'seed', now(), 5, 'expired')"
        );
        pg.batch_execute(&candidate).await.unwrap();
        let from = fixed(to("302 Found", &format!("http:{expired}"))).await;
        let followed = w.relay("to-expired", from, "active", "up").await;

        let mut checks = w.checks();
        let (rows, _) = w.round(&mut checks, T0).await;
        assert_eq!(rows.len(), barred.len() + 1);
        for (from, status, opened, conns) in &barred {
            let row = &rows[&from.0];
            assert_eq!(
                (row.status, row.reason, row.http_status),
                (CheckStatus::Fail, Some(CheckReason::Http), Some(*status))
            );
            let text = &row.reason_text;
            assert!(text.contains("blocked or an alias"), "{text}");
            assert_eq!(opened.lock().unwrap().len(), *conns, "{from:?}");
        }
        assert_eq!(rows[&followed.0].status, CheckStatus::Ok);
        assert_eq!(opened.lock().unwrap().clone(), ["/"]);
        let made = i64::try_from(barred.len()).unwrap();
        assert_eq!(gets.load(Ordering::SeqCst), made);
        let (rows, _) = w.round(&mut checks, T0 + HALF).await;
        assert!(rows.is_empty(), "{rows:?}");
        assert_eq!(gets.load(Ordering::SeqCst), made);
    }

    // Property: a relay that redirects to a relay of a busy host has its document within two checks, wherever its check
    // point is in the hour: 12 of them, each with a host of its own that has 3, 6 or 10 `active` relays. Source of
    // truth: docs/spec/census.md#pace, rule 2 (fewer than 6 to the relay, fewer than 30 to its host) and #cadence (a
    // check in 30 min); the documents of an hour of rounds.
    #[tokio::test]
    async fn a_redirect_to_a_busy_host() {
        const SLICE: i64 = 300_000;
        for active in [3, 6, 10] {
            let w = World::new().await;
            let mut sources = Vec::new();
            for i in 0..12 {
                let (addr, _) = site(|_| answer(OK, "{}"), false).await;
                let first = w.relay(&format!("busy{i}"), addr, "active", "up").await;
                for k in 1..active {
                    w.beside(first, &format!("/{k}"), "active", "up").await;
                }
                let url = format!("http://busy{i}.test:{}/", addr.port());
                let from = fixed(to("302 Found", &url)).await;
                sources.push(w.relay(&format!("from{i}"), from, "active", "up").await);
            }
            let mut checks = w.checks();
            let mut have = HashSet::new();
            for from in (0..HOUR / SLICE).map(|k| T0 + k * SLICE) {
                w.clock.set(from);
                let going = Going(&w.clock);
                let round = checks.round(&w.store, &going, from, from + SLICE);
                let checked = round.await.unwrap();
                have.extend(checked.documents.iter().map(|d| d.row().relay));
                checks.stored(checked.seen);
            }
            let without = sources.iter().filter(|r| !have.contains(&r.0)).count();
            assert_eq!(without, 0, "{active} relays on the host");
        }
    }

    // Property: in 10 s, the time between two reads of the shared budget by collect, the census can open two connections
    // to one relay, a redirect to it and its own `open` in the next turn of the host; its `GET` comes later. Source of
    // truth: docs/spec/collect.md#limits ("read + 2 to a relay") and docs/spec/census.md#pace, rule 2 (a `GET` comes 20 s
    // after the `open` before it, so the `open` is at least that long before the time that the server has for the `GET`).
    #[tokio::test]
    async fn two_connections_between_two_reads() {
        let w = World::new().await;
        let time = w.time.clone();
        let gets = Arc::new(Mutex::new(Vec::new()));
        let got = Arc::clone(&gets);
        let reply = move |path: &str| {
            if path == "/" {
                got.lock().unwrap().push(time.unix_ms());
                return answer(OK, "{}");
            }
            to("302 Found", "/")
        };
        let (addr, _) = site(reply, false).await;
        // The check of the lower relay id goes first: that of `/a`.
        let path = w.relay("home", addr, "active", "unknown").await;
        let root = w.beside(path, "/b", "active", "unknown").await;
        let sql = format!(
            "UPDATE relay_url SET url = url || '/a' WHERE id = {}; \
             UPDATE relay_url SET url = replace(url, '/b', '') WHERE id = {}",
            path.0, root.0
        );
        w.db.postgres().batch_execute(&sql).await.unwrap();

        let (rows, _) = w.round(&mut w.checks(), T0).await;
        assert_eq!(rows.len(), 2);
        assert_eq!(w.conns(root).await, 3);
        let gets = gets.lock().unwrap().clone();
        let [redirect, own] = gets[..] else {
            panic!("{gets:?}");
        };
        let open = own - 20_000;
        assert!((redirect..redirect + 10_000).contains(&open), "{gets:?}");
    }

    // Property: a redirect goes out until 2 min after the end of the round of its check, and not at that time or later,
    // so a host with a queue of them holds no round: here the time passes while the relay answers its `GET`. The late
    // one gives no row but a line of the log. Source of truth: docs/spec/census.md#pace, rule 2 (2 min); the connections that the target
    // counted.
    #[tokio::test]
    async fn a_redirect_after_its_round() {
        for (past, followed) in [(119_999, 1), (120_000, 0)] {
            let log = Text::of_this_thread();
            let w = World::new().await;
            let (target, opened) = site(|_| answer(OK, "{}"), false).await;
            w.name("landing.test", target);
            let url = format!("http://landing.test:{}/", target.port());
            let clock = w.clock.clone();
            let slow = move |_: &str| {
                clock.set(T0 + HALF + past);
                to("302 Found", &url)
            };
            let (addr, _) = site(slow, false).await;
            w.relay("slow", addr, "active", "up").await;
            let (rows, _) = w.round(&mut w.checks(), T0).await;
            let got = (rows.len(), opened.lock().unwrap().len());
            assert_eq!(got, (followed, followed), "{past}");
            let late = "the turn of its redirect came too long after the round";
            assert_eq!(log.take().matches(late).count(), 1 - followed, "{past}");
        }
    }

    /// The clock of a census run that is at each time it is asked to wait for.
    struct Jump(AtomicI64);

    impl chain::Clock for Jump {
        fn now_ms(&self) -> i64 {
            self.0.load(Ordering::SeqCst)
        }

        fn until(&self, at_ms: i64) -> Pin<Box<dyn Future<Output = ()> + Send + '_>> {
            self.0.fetch_max(at_ms, Ordering::SeqCst);
            Box::pin(std::future::ready(()))
        }
    }

    // Property: a census run reads documents with a marker in every NIP-11 field, a page that is no document, and a
    // redirect, and no line or span of any level holds a marker; the run stored the document, so it read the markers. A
    // relay with no document stays `active`, and its answered round makes it `up`. Source of truth:
    // docs/spec/code.md#logs and docs/spec/security.md#logs; the markers made here; SQL.
    #[tokio::test]
    async fn logs_hold_no_relay_bytes() {
        let log = Text::of_this_thread();
        let mut fields = serde_json::Map::new();
        for field in [
            "name",
            "description",
            "banner",
            "icon",
            "pubkey",
            "self",
            "contact",
            "software",
            "version",
            "terms_of_service",
            "payments_url",
            "privacy_policy",
            "posting_policy",
            "supported_nips",
            "limitation",
            "fees",
            "relay_countries",
            "language_tags",
            "tags",
            "attributes",
            "retention",
            "mark-key",
        ] {
            fields.insert(field.to_owned(), json!(format!("mark-{field}")));
        }
        let mut limits = serde_json::Map::new();
        for field in [
            "max_message_length",
            "max_subscriptions",
            "max_limit",
            "max_event_tags",
            "max_content_length",
            "min_pow_difficulty",
            "auth_required",
            "payment_required",
            "restricted_writes",
            "created_at_lower_limit",
            "created_at_upper_limit",
        ] {
            limits.insert(field.to_owned(), json!(format!("mark-{field}")));
        }
        let nested =
            json!({"limitation": limits, "retention": [{"kinds": "mark", "time": "mark"}]});
        let net = replay(3, Vec::new()).await;
        net.set_nip11(0, Some(Value::Object(fields)));
        net.set_nip11(1, Some(nested));

        let db = TempDb::new().await;
        let clock = Manual::new(T0);
        let hosts = Hosts::default();
        for (name, addr) in [
            ("texts", net.addr(0)),
            ("nested", net.addr(1)),
            ("none", net.addr(2)),
            (
                "page",
                fixed(answer("200 mark\r\nserver: mark", "<html>mark</html>")).await,
            ),
            (
                "moved",
                fixed(answer("302 mark\r\nlocation: ftp://mark.test/mark", "")).await,
            ),
        ] {
            register(&db, &hosts, name, addr, "active", "unknown").await;
        }
        let dialer = dialer(&db, &Virtual::new(&clock), hosts).await;
        let store = db.store_as("census").await;
        let held = cycle::start(&store, &clock, STILL).await.unwrap();
        let canary = Canaries::spawn()
            .await
            .canary(|names| Hosts(Arc::new(Mutex::new(names))));
        let metrics = CensusMetrics::default();
        let last = cycle::slice_end(T0) / 1_000;
        let stop = async {
            while metrics.last_round_timestamp_seconds.get() < last {
                tokio::task::yield_now().await;
            }
        };
        let jump = Jump(AtomicI64::new(T0));
        let run = cycle::run(
            &store,
            held,
            &dialer,
            None,
            Places::default(),
            Options::default(),
            canary,
            &jump,
            &metrics,
            governor::Every::new(),
            stop,
        );
        tokio::time::timeout(DEADLINE, run).await.unwrap().unwrap();

        assert_eq!(count(&db, "SELECT count() FROM docs").await, 2);
        let read =
            "SELECT count() FROM docs WHERE JSONExtractString(facts, 'software') = 'mark-software'";
        assert_eq!(count(&db, read).await, 1);
        let rows = "SELECT uniqExact(relay_url_id) FROM checks WHERE type = 'nip11' AND relay_url_id IN (SELECT id FROM relay_urls \
             WHERE url NOT LIKE '%canary%')";
        assert_eq!(count(&db, rows).await, 5);
        let none = "SELECT state, health FROM relay_url WHERE url LIKE '%none%'";
        let none = db.postgres().query_one(none, &[]).await.unwrap();
        assert_eq!((none.get(0), none.get(1)), ("active", "up"));
        let text = log.take();
        assert!(text.contains("census epoch acknowledged"), "{text}");
        assert!(!text.contains("mark"), "{text}");
    }
}
