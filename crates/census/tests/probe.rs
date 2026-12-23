//! The write probe of the census (docs/spec/census.md#write-probe) on replay relays and the engines of compose.yaml:
//! the rounds of a run go on a clock that the test moves, their rows go through the census writer, and a restart is a
//! new run on the stored rows. No event leaves the machine. Sources of truth: the section above, NIP-01 (`EVENT`,
//! `OK`, addressable events), NIP-40, NIP-42, and what each replay relay received and holds.
#![allow(clippy::unwrap_used, clippy::panic)]

#[path = "common/clock.rs"]
mod clock;

mod probe {
    use std::cell::Cell;
    use std::collections::{BTreeMap, HashMap};
    use std::net::IpAddr;
    use std::sync::Arc;
    use std::time::Duration;

    use bigbrotr_census::checks::{Checks, Net};
    use bigbrotr_census::cycle::{self, Held};
    use bigbrotr_census::epochs::Epochs;
    use bigbrotr_core::doc::{CheckStatus, Health};
    use bigbrotr_core::relay_state::CheckReason;
    use bigbrotr_core::sign::{Signer, Template};
    use bigbrotr_core::url::canonical;
    use bigbrotr_core::{Event, Kind, RelayId};
    use bigbrotr_net::addr::{Clock, Table};
    use bigbrotr_net::dial::{Dns, Guard, Resolve};
    use bigbrotr_net::metrics::NetMetrics;
    use bigbrotr_replay::{Config, Handle, Hostile, Rate, Server, WriteGate};
    use bigbrotr_store::Store;
    use bigbrotr_store::coordination::Coordination;
    use bigbrotr_store::testkit::{Manual, TempDb};
    use bigbrotr_store::writer::{CheckKind, CheckRow, ProbeSlot, RoundRow};
    use serde_json::{Value, json};
    use tokio::sync::{mpsc, watch};

    use crate::clock::{Going, STILL, Virtual};

    /// 2026-12-09 22:00:00 UTC: an hour boundary and a slice boundary.
    pub(super) const T0: i64 = 1_796_853_600_000;
    pub(super) const HOUR: i64 = 3_600_000;
    pub(super) const HALF: i64 = HOUR / 2;
    const DAY: i64 = 24 * HOUR;
    const SLOT: i64 = 6 * HOUR;

    type Got = (CheckKind, CheckStatus, Option<CheckReason>);

    /// The resolver of a test: each host name to its loopback address.
    #[derive(Clone, Default)]
    pub(super) struct Hosts(HashMap<String, IpAddr>);

    impl Resolve for Hosts {
        async fn lookup(&self, host: &str) -> Result<Vec<IpAddr>, Dns> {
            Ok(vec![*self.0.get(host).ok_or(Dns::NoName)?])
        }
    }

    /// The probe key of the tests.
    fn signer() -> Signer {
        Signer::from_secret([9; 32]).unwrap()
    }

    /// A census with a probe key on the relays of one replay server, whose rounds a test makes.
    pub(super) struct World {
        pub(super) db: TempDb,
        clock: Manual,
        pub(super) store: Store,
        held: Held,
        net: Net<Hosts>,
        relays: Handle,
        pub(super) ids: Vec<RelayId>,
        round: Cell<u32>,
    }

    impl World {
        /// One `active` `up` relay for each mode, with its NIP-11 document. A round with no probe key, which ends at
        /// `T0`, has stored the documents.
        pub(super) async fn new(relays: Vec<(Option<Hostile>, Option<Value>)>) -> World {
            Box::pin(World::build(relays)).await
        }

        async fn build(relays: Vec<(Option<Hostile>, Option<Value>)>) -> World {
            let server = Server::spawn(Config {
                corpus: Vec::new(),
                relays: relays.len(),
                rate: Rate::off(),
                hostile: Vec::new(),
                classes: Vec::new(),
                served_log: None,
            })
            .await
            .unwrap();
            let db = TempDb::new().await;
            let mut hosts = Hosts::default();
            let mut ids = Vec::new();
            for (i, (mode, doc)) in relays.into_iter().enumerate() {
                server.set_hostile(i, mode).unwrap();
                server.set_nip11(i, doc);
                let (host, addr) = (format!("r{i}.test"), server.addr(i));
                let url = canonical(&format!("ws://{host}:{}", addr.port())).unwrap();
                hosts.0.insert(host.clone(), addr.ip());
                let sql = "WITH h AS (INSERT INTO host (name, network) VALUES ($1, 'clearnet') RETURNING id) \
                     INSERT INTO relay (url, norm_version, host, network, state, health, state_at, discovered_at, \
                       discovered_source) \
                     SELECT $2, 1, h.id, 'clearnet', 'active', 'up', now(), now(), 'seed' FROM h RETURNING id";
                let row = db.postgres().query_one(sql, &[&host, &url.as_str()]).await;
                ids.push(RelayId(row.unwrap().get::<_, i32>(0).cast_unsigned()));
            }
            let clock = Manual::new(T0 - HALF);
            let store = db.store_as("census").await;
            let held = cycle::start(&store, &clock, STILL).await.unwrap();
            let time: Arc<dyn Clock> = Arc::new(Virtual::new(&clock).no_hour());
            let net = async |probe| {
                Net::new(
                    Guard::default(),
                    hosts.clone(),
                    Table::new(Arc::clone(&time), &NetMetrics::default()),
                    Arc::clone(&time),
                    Coordination::connect(&db.postgres_url()).await.unwrap(),
                    Duration::from_millis(200),
                )
                .with_probe(probe)
            };
            let quiet = net(None).await;
            let world = World {
                net: net(Some(signer())).await,
                db,
                clock,
                store,
                held,
                relays: server,
                ids,
                round: Cell::new(0),
            };
            let mut first = Checks::new(&quiet, STILL, None);
            assert_eq!(world.play(&mut first, T0 - HALF, T0, HALF).await, []);
            world
        }

        /// A census that starts now: what it knows of the probes before is in the store.
        pub(super) fn checks(&self) -> Checks<'_, Hosts> {
            Checks::new(&self.net, STILL, None)
        }

        /// The rounds of `each` from `from` to `to`, stored as the loop of rounds stores them. Returns the rows of the
        /// write probe.
        pub(super) async fn play(
            &self,
            checks: &mut Checks<'_, Hosts>,
            from: i64,
            to: i64,
            each: i64,
        ) -> Vec<CheckRow> {
            let mut probes = Vec::new();
            for started in (from..to).step_by(usize::try_from(each).unwrap()) {
                self.clock.set(started);
                let finished = started + each;
                let mut checked = checks
                    .round(&self.store, &Going(&self.clock), started, finished)
                    .await
                    .unwrap();
                self.round.set(self.round.get() + 1);
                let contents = checks.settle(&self.store, &mut checked).await.unwrap();
                let rows = checked.rows;
                let (sender, mut sent) = mpsc::channel(1);
                let mut epochs = Epochs::new(sender, watch::channel(None).1, self.round.get());
                let mut round = epochs.open().await.unwrap();
                round.contents(contents);
                let lock = self.held.lock();
                round.copies(lock, &checked.through).await.unwrap();
                round.checks(lock, rows.clone()).await.unwrap();
                let row = RoundRow {
                    started_ms: started,
                    finished_ms: finished,
                    canary_ok: true,
                    unknown: false,
                    subjects: round.subjects(),
                    families: None,
                    vantage: String::new(),
                    vantage_asn: None,
                    clock_offset_s: None,
                };
                round.send(row, |_| Health::Unknown).await.unwrap();
                let mut epoch = sent.try_recv().unwrap();
                let mut writer = self.db.census_writer().await;
                writer.commit_census(&mut epoch).await.unwrap();
                checks.stored(checked.seen);
                probes.extend(rows.into_iter().filter(|r| r.probe_slot.is_some()));
            }
            probes
        }

        async fn sql(&self, sql: &str, relay: usize) {
            let id = self.ids[relay].0.cast_signed();
            assert_eq!(self.db.postgres().execute(sql, &[&id]).await.unwrap(), 1);
        }

        /// The rows of `relay` of `rows`, in the order of their times.
        fn of<'r>(&self, rows: &'r [CheckRow], relay: usize) -> Vec<&'r CheckRow> {
            let of = |r: &&CheckRow| r.relay == self.ids[relay].0;
            let mut rows: Vec<&CheckRow> = rows.iter().filter(of).collect();
            rows.sort_by_key(|r| r.at_ms);
            rows
        }

        /// The results of the rows of `relay`, each with its number.
        fn results(&self, rows: &[CheckRow], relay: usize) -> Vec<(Got, usize)> {
            let mut out: BTreeMap<String, (Got, usize)> = BTreeMap::new();
            for r in self.of(rows, relay) {
                let got = (r.kind, r.status, r.reason);
                out.entry(format!("{got:?}")).or_insert((got, 0)).1 += 1;
            }
            out.into_values().collect()
        }

        fn events(&self, relay: usize) -> Vec<Event> {
            self.relays.counters(relay).events
        }
    }

    /// The times of the `write` rows of `rows`.
    fn writes(rows: &[&CheckRow]) -> Vec<i64> {
        let write = |r: &&&CheckRow| r.kind == CheckKind::Write;
        rows.iter().filter(write).map(|r| r.at_ms).collect()
    }

    fn tag<'e>(e: &'e Event, name: &str) -> Option<&'e str> {
        let tag = e.tags.iter().find(|t| t[0] == name)?;
        Some(tag[1].as_str())
    }

    /// `n` rows of each fact of a relay with these results of `stored` and `retained`; the last fact has its own
    /// number.
    fn facts(
        written: Option<CheckReason>,
        read: (CheckStatus, Option<CheckReason>),
        n: usize,
        retained: usize,
    ) -> Vec<(Got, usize)> {
        vec![
            ((CheckKind::Retained, read.0, read.1), retained),
            ((CheckKind::Stored, read.0, read.1), n),
            ((CheckKind::Write, CheckStatus::Ok, written), n),
        ]
    }

    // Property: a relay that serves kind 30078 to its authenticated author only gives `stored` and `retained` `ok`. A
    // relay that lists NIP-42 and sends no challenge to a connection that only reads is judged by its anonymous
    // answers: `ok` where it serves the event, `missing` where it took the write without AUTH, and `skip`
    // `not-applicable` where it took it after AUTH (`after-auth`); it gets no `AUTH` for a read. Each `AUTH` that goes
    // out has the probe key.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn read_back_authenticated() {
        const MISSING: (CheckStatus, Option<CheckReason>) =
            (CheckStatus::Fail, Some(CheckReason::Missing));
        const HIDDEN: (CheckStatus, Option<CheckReason>) =
            (CheckStatus::Skip, Some(CheckReason::NotApplicable));
        let form = |write, serve| {
            let doc = json!({"supported_nips": [1]});
            (Some(Hostile::NoReadChallenge { write, serve }), Some(doc))
        };
        let lists_42 = json!({"supported_nips": [1, 42]});
        let w = World::new(vec![
            (Some(Hostile::AuthorOnly), Some(lists_42)),
            form(WriteGate::Open, true),
            form(WriteGate::Open, false),
            form(WriteGate::AfterAuth, false),
        ])
        .await;
        // The slots of a day are three `h` and one `d`: with the reads 1 h after, a day and an hour have each `h` read.
        let mut checks = w.checks();
        let rows = w.play(&mut checks, T0, T0 + DAY, HALF).await;
        let read = |relay: usize| {
            let retained = |r: &&&CheckRow| r.kind == CheckKind::Retained;
            w.of(&rows, relay).iter().filter(retained).count()
        };
        for relay in 0..4 {
            assert!((2..=3).contains(&read(relay)), "{relay}: {}", read(relay));
        }
        let ok = (CheckStatus::Ok, None);
        assert_eq!(w.results(&rows, 0), facts(None, ok, 4, read(0)));
        assert_eq!(w.results(&rows, 1), facts(None, ok, 4, read(1)));
        assert_eq!(w.results(&rows, 2), facts(None, MISSING, 4, read(2)));
        let after = Some(CheckReason::AfterAuth);
        assert_eq!(w.results(&rows, 3), facts(after, HIDDEN, 4, read(3)));
        for r in rows.iter().filter(|r| r.kind == CheckKind::Write) {
            // The row of a write after AUTH says that the relay asked for it.
            assert_eq!(r.auth_challenge, r.relay == w.ids[3].0);
        }
        // `AuthorOnly`: one `AUTH` for each read; the last relay: one for each write, none for a read.
        let auths = |i: usize| w.relays.counters(i).auths;
        assert_eq!(auths(0).len(), 4 + read(0));
        assert_eq!((auths(1).len(), auths(2).len()), (0, 0));
        assert_eq!(auths(3).len(), 4);
        for e in auths(0).iter().chain(&auths(3)) {
            assert_eq!((e.pubkey, e.kind), (signer().public_key(), Kind(22242)));
        }
        // The event goes out again after the AUTH, the same one.
        let sent = w.events(3);
        assert_eq!(sent.len(), 8);
        assert!(sent.chunks(2).all(|two| two[0] == two[1]));
    }

    // Property: in 48 h a relay gets four writes a day, 6 h apart: three of slot `h` and one of slot `d`. The `h` event
    // is read again 1 h after its write and the `d` event before the next `d` write, with the age of the event. Each
    // event is of kind 30078 with the probe key, the `d` tag of its slot and a text that names no key; it has an
    // `expiration` (3 h, 3 days) only on the relay whose NIP-11 document lists NIP-40. The relays keep one event per
    // slot. An event of another program at the address of a slot is `replaced`.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn slots() {
        let w = World::new(vec![
            (None, Some(json!({"supported_nips": [1, 40]}))),
            (None, Some(json!({"supported_nips": [1]}))),
            (None, None),
        ])
        .await;
        let mut checks = w.checks();
        let mut rows = w.play(&mut checks, T0, T0 + 2 * DAY, HALF).await;
        for relay in 0..3 {
            let of = w.of(&rows, relay);
            let at = writes(&of);
            assert_eq!(at.len(), 8, "{relay}");
            // The time of a slot is fixed; the pace of the host can move a write by the seconds before it.
            assert!(at.windows(2).all(|t| (t[1] - t[0] - SLOT).abs() < 60_000));
            let slots: Vec<ProbeSlot> = of
                .iter()
                .filter(|r| r.kind == CheckKind::Write)
                .map(|r| r.probe_slot.unwrap())
                .collect();
            let first = slots.iter().position(|s| *s == ProbeSlot::D).unwrap();
            for (i, slot) in slots.iter().enumerate() {
                assert_eq!(*slot == ProbeSlot::D, i % 4 == first, "{relay} {slots:?}");
            }
            assert!(of.iter().all(|r| r.status == CheckStatus::Ok), "{of:?}");

            // Each read names the event of an earlier write of its slot.
            let mut kept = 0;
            for r in of.iter().filter(|r| r.kind == CheckKind::Retained) {
                let of_write =
                    |x: &&&CheckRow| x.kind == CheckKind::Write && x.probe_event == r.probe_event;
                let write = of.iter().find(of_write).unwrap();
                assert_eq!(write.probe_slot, r.probe_slot);
                let age = i64::from(r.probe_age_s.unwrap()) * 1000;
                assert!((r.at_ms - write.at_ms - age).abs() < 1000);
                let after = match r.probe_slot.unwrap() {
                    ProbeSlot::H => HOUR,
                    ProbeSlot::D => {
                        // In the same minute, before the write that replaces the event.
                        assert!(at.iter().any(|t| (0..60_000).contains(&(t - r.at_ms))));
                        DAY
                    }
                };
                assert!((age - after).abs() < 60_000, "{relay}: {age}");
                kept += 1;
            }
            assert!((6..=7).contains(&kept), "{relay}: {kept}");

            let sent = w.events(relay);
            assert_eq!(sent.len(), 8);
            for (e, slot) in sent.iter().zip(&slots) {
                let (d, life) = match slot {
                    ProbeSlot::H => ("nip66-probe:h", 3 * 3_600),
                    ProbeSlot::D => ("nip66-probe:d", 3 * 86_400),
                };
                assert_eq!((e.kind, e.pubkey), (Kind(30078), signer().public_key()));
                assert_eq!(tag(e, "d"), Some(d));
                let end = (e.created_at + life).to_string();
                let want = (relay == 0).then_some(end.as_str());
                assert_eq!(tag(e, "expiration"), want);
                assert!(e.content.starts_with("BigBrotr write probe."));
                assert!(!e.content.contains("npub"));
            }
        }

        // The key of the probe writes at the address of `h` elsewhere, with a later time than the event of the slot.
        let mut now = T0 + 2 * DAY;
        while w
            .results(&rows, 1)
            .iter()
            .all(|((k, s, _), _)| (*k, *s) != (CheckKind::Retained, CheckStatus::Fail))
        {
            assert!(now < T0 + 3 * DAY, "no `h` event was read again");
            let next = w.play(&mut checks, now, now + HALF, HALF).await;
            now += HALF;
            let of = w.of(&next, 1);
            let write = of.iter().find(|r| r.kind == CheckKind::Write);
            if write.is_some_and(|r| r.probe_slot == Some(ProbeSlot::H)) {
                let other = signer().sign(
                    Template {
                        created_at: u64::try_from(now / 1000).unwrap(),
                        kind: Kind(30078),
                        tags: vec![vec!["d".to_owned(), "nip66-probe:h".to_owned()]],
                        content: "another".to_owned(),
                    },
                    [0; 32],
                );
                w.relays.publish(1, other);
            }
            rows = next;
        }
        let bad: Vec<Option<CheckReason>> = w
            .of(&rows, 1)
            .iter()
            .filter(|r| r.kind == CheckKind::Retained)
            .map(|r| r.reason)
            .collect();
        assert_eq!(bad, [Some(CheckReason::Replaced)]);
    }

    // Property: a relay that serves an event some time after its `OK` gives `stored` `missing` and then `retained`
    // `ok`: the two rows together say that it stores the event and that readers find it late.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn read_back_late() {
        let w = World::new(vec![(Some(Hostile::LateRead), None)]).await;
        let mut checks = w.checks();
        let mut rows = Vec::new();
        for started in (T0..T0 + DAY).step_by(usize::try_from(HALF).unwrap()) {
            rows.extend(w.play(&mut checks, started, started + HALF, HALF).await);
            // Every event is there for the readers at the end of the round of its write.
            w.relays.index(0);
        }
        let of = w.of(&rows, 0);
        let read = of.iter().filter(|r| r.kind == CheckKind::Retained).count();
        assert!((2..=3).contains(&read));
        let got = w.results(&rows, 0);
        assert_eq!(
            got,
            [
                ((CheckKind::Retained, CheckStatus::Ok, None), read),
                (
                    (
                        CheckKind::Stored,
                        CheckStatus::Fail,
                        Some(CheckReason::Missing)
                    ),
                    4
                ),
                ((CheckKind::Write, CheckStatus::Ok, None), 4),
            ]
        );
    }

    // Property: a census that stopped after an `h` write and starts again reads the event of that write from the store:
    // `retained` is `skip` `not-applicable` once its `expiration` passed, never `missing`, and nothing is asked; with no
    // `expiration` the read is made, with the age of the event. A slot that passed while the census was stopped, or whose
    // time came before the restart, has no write: a restart inside the hour of a slot writes no second event.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn retained_after_expiration() {
        let w = World::new(vec![
            (None, Some(json!({"supported_nips": [40]}))),
            (None, None),
        ])
        .await;
        // Up to the first `h` write of each relay, in a run of its own for each: the other relay is then paused.
        let mut at = T0;
        for relay in [0, 1] {
            let other = 1 - relay;
            w.sql("UPDATE relay SET health = 'down' WHERE id = $1", other)
                .await;
            w.sql("UPDATE relay SET health = 'up' WHERE id = $1", relay)
                .await;
            let mut checks = w.checks();
            let from = at;
            let written = loop {
                assert!(at < from + DAY, "no `h` write");
                let rows = w.play(&mut checks, at, at + HALF, HALF).await;
                at += HALF;
                let h = |r: &&CheckRow| {
                    r.kind == CheckKind::Write && r.probe_slot == Some(ProbeSlot::H)
                };
                if let Some(write) = rows.iter().find(h) {
                    break write.clone();
                }
            };
            // A restart in the next round: the slot has its write.
            let sent = w.events(relay).len();
            let mut checks = w.checks();
            assert_eq!(w.play(&mut checks, at, at + HALF, HALF).await, []);
            assert_eq!(w.events(relay).len(), sent);
            // Stopped for 4 h, with the slot of `h` still open.
            let back = at + 4 * HOUR;
            let mut checks = w.checks();
            let rows = w.play(&mut checks, back, back + HALF, HALF).await;
            assert_eq!(rows.len(), 1, "{rows:?}");
            let r = &rows[0];
            assert_eq!(
                (r.kind, r.probe_event),
                (CheckKind::Retained, written.probe_event)
            );
            if relay == 0 {
                let want = (CheckStatus::Skip, Some(CheckReason::NotApplicable));
                assert_eq!((r.status, r.reason), want);
                assert_eq!(r.probe_age_s, None);
            } else {
                assert_eq!((r.status, r.reason), (CheckStatus::Ok, None));
                let age = i64::from(r.probe_age_s.unwrap()) * 1000;
                assert!((r.at_ms - written.at_ms - age).abs() < 1000);
            }
            assert_eq!(w.events(relay).len(), sent);
            at = back + HALF;
        }
    }

    // Property: a relay that is `dormant`, `down` or refuses this installation gets no probe in a day; a `flaky` one gets
    // its four. A relay that answers a write with `rate-limited:` gets no probe for 24 h, after a restart too, and
    // then one again.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn limits() {
        let limited = Hostile::RefuseWrites("rate-limited: slow down");
        let w = World::new(vec![
            (None, None),
            (None, None),
            (None, None),
            (None, None),
            (Some(limited), None),
        ])
        .await;
        w.sql("UPDATE relay SET state = 'dormant' WHERE id = $1", 0)
            .await;
        w.sql("UPDATE relay SET health = 'down' WHERE id = $1", 1)
            .await;
        w.sql(
            "INSERT INTO relay_status (relay, at, socket, attempts, refused_since) VALUES ($1, now(), 'probe', 0, now()) \
             ON CONFLICT (relay) DO UPDATE SET refused_since = excluded.refused_since",
            2,
        )
        .await;
        w.sql("UPDATE relay SET health = 'flaky' WHERE id = $1", 3)
            .await;
        let mut rows = Vec::new();
        for half in 0..4 {
            let from = T0 + half * DAY / 2;
            let mut checks = w.checks();
            rows.extend(w.play(&mut checks, from, from + DAY / 2, HALF).await);
        }
        let written: Vec<usize> = (0..5).map(|i| w.events(i).len()).collect();
        assert_eq!(written, [0, 0, 0, 8, 2]);
        for silent in 0..3 {
            assert_eq!(w.results(&rows, silent), []);
        }
        let limited = w.of(&rows, 4);
        let why = (CheckStatus::Fail, Some(CheckReason::RateLimited));
        assert!(limited.iter().all(|r| (r.status, r.reason) == why));
        assert_eq!(limited[0].reason_text, "rate-limited: slow down");
        let at = writes(&limited);
        assert!((DAY..DAY + SLOT).contains(&(at[1] - at[0])), "{at:?}");
    }

    // Property: while the clock of this host is 61 s ahead of the hosts that it asks, no `EVENT` and no `AUTH` goes out:
    // each slot of a relay has one `write` row, `skip` `monitor`, that names no event, and no event of before is read
    // back. At 60 s the next slot of each relay has its write again. Source of truth: docs/spec/nip66.md#enable ("The
    // clock"), docs/spec/census.md#write-probe ("Limits", "Slots": one in 6 h); what the replay relays received.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn no_write_when_clock_off() {
        const RELAYS: usize = 12;
        let document = || Some(json!({"supported_nips": [1, 40]}));
        let w = World::new((0..RELAYS).map(|_| (None, document())).collect()).await;
        let behind = |off_s: i64| {
            for i in 0..RELAYS {
                let clock = w.clock.clone();
                let says = move || (clock.now() / 1_000 - off_s).cast_unsigned();
                w.relays.set_date(i, Some(Arc::new(says)));
            }
        };
        let mut checks = w.checks();
        let mut from = T0;
        // Each relay gives its document once in 6 h, so each said a time in the first `SLOT` after a change.
        for (off_s, status, reason) in [
            (61, CheckStatus::Skip, Some(CheckReason::Monitor)),
            (60, CheckStatus::Ok, None),
        ] {
            behind(off_s);
            w.play(&mut checks, from, from + SLOT, HALF).await;
            let before: Vec<usize> = (0..RELAYS).map(|i| w.events(i).len()).collect();
            from += SLOT;
            let rows = w.play(&mut checks, from, from + SLOT, HALF).await;
            from += SLOT;
            let signs = status == CheckStatus::Ok;
            for (i, before) in before.into_iter().enumerate() {
                let rows = w.of(&rows, i);
                let written: Vec<_> = rows
                    .iter()
                    .filter(|r| r.kind == CheckKind::Write)
                    .map(|r| (r.status, r.reason, r.probe_event.is_some()))
                    .collect();
                assert_eq!(written, [(status, reason, signs)], "{off_s} s, relay {i}");
                assert_eq!(rows.len() > 1, signs, "{off_s} s, relay {i}: {rows:?}");
                let events = usize::from(signs);
                assert_eq!(w.events(i).len(), before + events, "{off_s} s, relay {i}");
            }
        }
    }

    /// The hours between the `write` rows of `relay` in `rows`, in whole hours.
    fn gaps(w: &World, rows: &[CheckRow], relay: usize) -> Vec<i64> {
        let at = writes(&w.of(rows, relay));
        at.windows(2).map(|t| (t[1] - t[0] + HALF) / HOUR).collect()
    }

    const BLOCKED: Hostile = Hostile::RefuseWrites("blocked: not on the list");

    // Property: after three writes in a row that got one fixed answer a relay gets one write each 7 days; one `OK true`
    // gives it its slots back. The relay refuses each write, so nothing is read again and a round of 6 h holds what
    // its rounds of 5 min do.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn fixed_refusal_weekly() {
        let w = World::new(vec![(Some(BLOCKED), None)]).await;
        let mut checks = w.checks();
        let mut rows = w.play(&mut checks, T0, T0 + 21 * DAY, SLOT).await;
        assert_eq!(gaps(&w, &rows, 0), [6, 6, 168, 168]);
        let why = (CheckStatus::Fail, Some(CheckReason::Blocked));
        assert!(rows.iter().all(|r| (r.status, r.reason) == why));
        w.relays.set_hostile(0, None).unwrap();
        let from = T0 + 21 * DAY;
        rows.extend(w.play(&mut checks, from, from + 30 * HOUR, HALF).await);
        assert_eq!(gaps(&w, &rows, 0)[4..], [168, 6, 6]);
    }

    // Property: a census that starts again in the weekly state of a relay reads the run of refusals from the store: the
    // next write comes 7 days after the last one. So does one that starts again after two of the three refusals.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn fixed_refusal_run_from_checks() {
        let w = World::new(vec![(Some(BLOCKED), None)]).await;
        let mut rows = Vec::new();
        for (from, to) in [(0, 2), (2, 5), (5, 30), (30, 34)] {
            let mut checks = w.checks();
            let (from, to) = (T0 + from * SLOT, T0 + to * SLOT);
            rows.extend(w.play(&mut checks, from, to, SLOT).await);
        }
        assert_eq!(gaps(&w, &rows, 0), [6, 6, 168]);
    }

    // Property: only one answer that says who may write or what makes a run. `invalid:` keeps the four writes a day, and
    // so do `blocked:` and `restricted:` in turns; `rate-limited:` gives its 24 h and no week.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn other_answers_keep_slots() {
        let says = |text| (Some(Hostile::RefuseWrites(text)), None);
        let w = World::new(vec![
            says("rate-limited: slow down"),
            says("invalid: no such kind"),
            says("blocked: not on the list"),
        ])
        .await;
        let mut checks = w.checks();
        let mut rows = Vec::new();
        for i in 0..16 {
            let turn = ["blocked: not on the list", "restricted: members only"][i % 2];
            let mode = Hostile::RefuseWrites(turn);
            w.relays.set_hostile(2, Some(mode)).unwrap();
            let from = T0 + i64::try_from(i).unwrap() * SLOT;
            rows.extend(w.play(&mut checks, from, from + SLOT, SLOT).await);
        }
        // The slot 24 h after a `rate-limited:` starts in a round that began before the 24 h ended.
        assert_eq!(gaps(&w, &rows, 0), [30, 30, 30]);
        assert_eq!(gaps(&w, &rows, 1), [6; 15]);
        assert_eq!(gaps(&w, &rows, 2), [6; 15]);
    }
}

/// What a 30166 says of a relay whose probe was refused: the rows that the rounds stored go through `published_facts`
/// into the builder.
mod nip66 {
    use std::collections::HashSet;
    use std::time::{Duration, SystemTime, UNIX_EPOCH};

    use bigbrotr_census::nip66::{Observed, Publish, build};
    use bigbrotr_core::doc::{CheckStatus, Health, RelayState};
    use bigbrotr_core::relay_state::{CheckReason, Outcome, Round};
    use bigbrotr_core::sign::Template;
    use bigbrotr_core::url::canonical;
    use bigbrotr_replay::Hostile;
    use bigbrotr_store::writer::CheckKind;

    use super::probe::{HALF, HOUR, T0, World};
    use crate::clock::STILL;

    /// The event of `relay` after its newest check, with the reason of its refused `write`.
    async fn event(w: &World, relay: usize) -> (Template, Option<CheckReason>) {
        let id = w.ids[relay];
        let sql = "SELECT url, host FROM relay WHERE id = $1";
        let row = w.db.postgres().query_one(sql, &[&id.0.cast_signed()]).await;
        let row = row.unwrap();
        let (url, host) = (canonical(row.get(0)).unwrap(), row.get::<_, i32>(1));
        let host = host.cast_unsigned();
        let from: SystemTime = UNIX_EPOCH + Duration::from_millis((T0 - HOUR).cast_unsigned());
        let facts = w.store.published_facts(&[(id, host)], from, &[]).await;
        let facts = facts.unwrap();
        let of = |kind| facts.checks.iter().rev().find(move |c| c.kind == kind);
        let read = of(CheckKind::Read).unwrap();
        assert_eq!(read.status, CheckStatus::Ok);
        let write = of(CheckKind::Write).unwrap();
        assert_eq!(write.status, CheckStatus::Fail);
        let observed = Observed {
            id,
            host,
            url: &url,
            state: RelayState::Active,
            health: Health::Up,
            last: Some(Round {
                at_ms: read.at_ms,
                outcome: Outcome::Answered,
                evidence_ms: read.at_ms,
            }),
            interval: Duration::from_secs(1_800),
            socket: None,
            collect_runs: false,
            published_at: None,
            checks: &facts.checks,
            unknown_rounds: &HashSet::new(),
            docs: &facts.docs,
            certs: &facts.certs,
            asn: &[],
            geo: &[],
        };
        let publish = Publish::default();
        let report = build(&publish, STILL, &observed).unwrap();
        (report.event, write.reason)
    }

    fn requirements(event: &Template) -> Vec<&str> {
        let tags = event.tags.iter().filter(|t| t[0] == "R");
        tags.map(|t| t[1].as_str()).collect()
    }

    // Property: a relay whose reads are open and whose writes answer `auth-required:` has no `R auth` value, true or
    // false, with a NIP-11 document that says `auth_required: true`; nor has one that sends an `AUTH` challenge and an
    // empty `EOSE` to an anonymous read. Source of truth: docs/spec/nip66.md#layer-1 and the replay mode `WriteAuth`.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn r_auth_write_only() {
        let relays = [false, true].map(|challenge| Hostile::WriteAuth { challenge });
        let w = World::new(relays.map(|mode| (Some(mode), None)).to_vec()).await;
        w.play(&mut w.checks(), T0, T0 + 6 * HOUR, HALF).await;
        for relay in 0..2 {
            let (event, refused) = event(&w, relay).await;
            assert_eq!(refused, Some(CheckReason::AuthRequired), "{relay}");
            let r = requirements(&event);
            assert!(!r.contains(&"auth") && !r.contains(&"!auth"), "{r:?}");
        }
    }

    // Property: a relay that refuses the kind of the probe and takes kind 1 has `!writes` from its NIP-11 document,
    // `restricted_writes: false`, and never `writes` from the refusal. Source of truth: docs/spec/nip66.md#layer-1 and
    // the replay mode `KindAllowList`.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn r_writes_kind_refusal() {
        let w = World::new(vec![(Some(Hostile::KindAllowList), None)]).await;
        w.play(&mut w.checks(), T0, T0 + 6 * HOUR, HALF).await;
        let (event, refused) = event(&w, 0).await;
        assert_eq!(refused, Some(CheckReason::Blocked));
        let r = requirements(&event);
        assert!(r.contains(&"!writes") && !r.contains(&"writes"), "{r:?}");
    }
}
