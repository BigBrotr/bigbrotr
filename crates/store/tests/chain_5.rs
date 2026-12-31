//! The two lanes of the writer of collect on the engines of compose.yaml (docs/spec/flow.md#lanes). The checks are SQL
//! written here from the rules of docs/spec/data.md, never read from the writer.
#![allow(clippy::unwrap_used, clippy::panic)]

mod chain_common;

use bigbrotr_core::permit::{Permit, Pool, PoolKind};
use bigbrotr_core::session::Status;
use bigbrotr_core::{Access, Event, Level, RelayId};
use bigbrotr_replay::fixtures::{synthetic, synthetic_at};
use bigbrotr_store::dedupe::Seen;
use bigbrotr_store::testkit::{self, Manual, TempDb};
use bigbrotr_store::writer::{Ack, Change, Lane, Lanes, SessionMethod, SessionRow, Stream};
use sha2::{Digest, Sha256};

use chain_common::*;

mod chain {
    use std::sync::Arc;

    use bigbrotr_store::chain::{self, Inputs, Item, Rows};
    use bigbrotr_store::dedupe::Recent;
    use bigbrotr_store::metrics::StoreMetrics;
    use bigbrotr_store::pg::rows::epoch_journal::{AT_ONCE, PART};
    use bigbrotr_store::pg::rows::open_epoch;
    use bigbrotr_store::writer::{Acked, Hot, Most, Writer};
    use tokio::sync::{mpsc, watch};

    use super::*;

    /// Both chains as `chain::run` has them, each lane with a clock of its own: a lane seals when the test says.
    struct Both {
        rows: Rows,
        acks: Lanes<watch::Receiver<Option<Ack>>>,
        clocks: Lanes<Manual>,
        metrics: StoreMetrics,
        /// What each acknowledged epoch of both lanes tells, as collect gets it.
        acked: mpsc::UnboundedReceiver<Acked>,
        run: tokio::task::JoinHandle<Result<(), bigbrotr_store::Error>>,
    }

    impl Both {
        /// The clocks start at `at_ms`.
        fn start(writers: Lanes<Writer>, at_ms: i64) -> Both {
            Both::start_with(writers, at_ms, Hot::Every)
        }

        fn start_with(writers: Lanes<Writer>, at_ms: i64, hot: Hot) -> Both {
            Both::start_most(writers, at_ms, hot, Most::default())
        }

        /// `start_with`, whose epochs have at most `most`.
        fn start_most(writers: Lanes<Writer>, at_ms: i64, hot: Hot, most: Most) -> Both {
            let clocks = Lanes::each(|_| Manual::new(at_ms));
            let metrics = StoreMetrics::default();
            let of = |w: Writer, clock: &Manual| {
                w.with_metrics(metrics.clone()).with_inputs(Inputs {
                    hot,
                    clock: Arc::new(clock.clone()),
                    most,
                    ..Inputs::default()
                })
            };
            let writers = Lanes {
                live: of(writers.live, &clocks.live),
                bulk: of(writers.bulk, &clocks.bulk),
            };
            let (rows, items) = chain::queues(&writers);
            let ends = Lanes::each(|_| watch::channel(None));
            let acks = Lanes {
                live: ends.live.1,
                bulk: ends.bulk.1,
            };
            let senders = Lanes {
                live: ends.live.0,
                bulk: ends.bulk.0,
            };
            let (told, acked) = mpsc::unbounded_channel();
            Both {
                rows,
                acks,
                clocks,
                metrics,
                acked,
                run: tokio::spawn(chain::run(items, writers, senders, told)),
            }
        }

        fn send(&self, item: Item) {
            self.rows.send(item).unwrap();
        }

        /// The open epoch of `lane` is due, with every row sent to it so far. The test runtime has one thread.
        async fn due(&self, lane: Lane) {
            while self.rows.queued(lane) > 0 {
                tokio::task::yield_now().await;
            }
            let clock = self.clocks.of(lane);
            let due = *clock.deadline().wait_for(Option::is_some).await.unwrap();
            clock.set(due.unwrap());
        }

        /// The acknowledgement of the next epoch of `lane`, which is due now.
        async fn epoch(&mut self, lane: Lane) -> Ack {
            let mut acks = self.acks.of(lane).clone();
            acks.mark_unchanged();
            self.due(lane).await;
            acks.changed().await.unwrap();
            acks.borrow().unwrap()
        }

        /// The attempts of `step` of the chain of `lane` that have ended, failed ones too.
        fn attempts(&self, lane: Lane, step: &str) -> u64 {
            let mut registry = prometheus_client::registry::Registry::default();
            registry.register("chain", "", self.metrics.chain_seconds.clone());
            let mut text = String::new();
            prometheus_client::encoding::text::encode(&mut text, &registry).unwrap();
            let series = format!("chain_count{{lane=\"{}\",step=\"{step}\"}} ", lane.as_str());
            text.lines()
                .find_map(|l| l.strip_prefix(&series)?.parse().ok())
                .unwrap_or(0)
        }

        /// The open epoch of `lane` is due, and an attempt of its `step` has failed.
        async fn fails(&self, lane: Lane, step: &str) {
            self.ends(lane, &[step]).await;
        }

        /// The open epoch of `lane` is due, and an attempt of each of its `steps` has ended, failed ones too.
        async fn ends(&self, lane: Lane, steps: &[&str]) {
            let attempts = || steps.iter().map(|step| self.attempts(lane, step));
            let before: Vec<u64> = attempts().collect();
            self.due(lane).await;
            while attempts().zip(&before).any(|(now, before)| now == *before) {
                assert!(!self.run.is_finished(), "the chains ended before {steps:?}");
                tokio::task::yield_now().await;
            }
        }

        async fn kill(self) {
            self.run.abort();
            let _ = self.run.await;
        }
    }

    /// Whether `relay` has a sighting of `e`.
    async fn sighted(db: &TempDb, e: &Event, relay: RelayId) -> bool {
        let id = hex::encode(e.id.0);
        let sql = format!(
            "SELECT count() FROM sightings WHERE id = unhex('{id}') AND relay = {}",
            relay.0
        );
        ch_count(db, &sql).await > 0
    }

    /// The final rows of the session `id`.
    async fn finals(db: &TempDb, id: u64) -> u64 {
        ch_count(
            db,
            &format!("SELECT count() FROM sessions FINAL WHERE id = {id} AND status != 'open'"),
        )
        .await
    }

    async fn events_without_sighting(db: &TempDb) -> u64 {
        ch_count(
            db,
            "SELECT count() FROM events LEFT ANTI JOIN sightings USING id",
        )
        .await
    }

    /// The permit of a copy of `lane`.
    fn permit_of(lane: Lane) -> Permit {
        let kind = match lane {
            Lane::Live => PoolKind::Live,
            Lane::Bulk => PoolKind::History,
        };
        let pool = Pool::new(1 << 20, 1 << 20, 0);
        pool.credit().set(1 << 20);
        pool.try_take(kind, 1 << 20).unwrap()
    }

    /// The stream of the sessions of `lane`.
    fn stream_of(lane: Lane) -> Stream {
        match lane {
            Lane::Live => Stream::Live,
            Lane::Bulk => Stream::History,
        }
    }

    /// The numbers that the bulk lane holds.
    async fn open_of_bulk(db: &TempDb) -> Vec<i64> {
        db.postgres()
            .query("SELECT epoch FROM open_epoch WHERE writer = 'bulk'", &[])
            .await
            .unwrap()
            .iter()
            .map(|r| r.get(0))
            .collect()
    }

    // Property: a chain of the bulk lane that is held, first in ClickHouse before its bodies and then in PostgreSQL
    // inside its transaction, holds no epoch of the live lane: for 30 s on the clock of the live lane each of its
    // epochs is acknowledged with its rows, under a number above the held one, and the walk by arrival ends below the
    // held number. The bulk epoch is acknowledged when the holds end, and the walk goes on. With one chain for both lanes no live epoch is
    // acknowledged before the first hold ends. Source of truth: the locks that this test holds, the rows of both
    // engines by SQL, docs/spec/flow.md#lanes and docs/spec/flow.md#epoch-number (rule 4).
    #[tokio::test]
    async fn live_does_not_wait_for_bulk() {
        let db = TempDb::without_fsync().await;
        let relays = relays(&db, 2).await;
        let events = synthetic(19);
        let (of_bulk, of_live) = events.split_first().unwrap();
        let held = format!("id = unhex('{}')", hex::encode(of_bulk.id.0));
        let release = hold_inserts(&db, "events", &held).await;
        let mut both = Both::start(db.writers().await, SEAL_MS);
        let body = |lane, e: &Event, relay| {
            Item::Copy(copy(e, relay, SEAL_MS), Seen::New, permit_of(lane))
        };
        both.send(body(Lane::Bulk, of_bulk, relays[0]));
        both.due(Lane::Bulk).await;
        let number = loop {
            assert!(!both.run.is_finished());
            if let [number] = open_of_bulk(&db).await[..] {
                break number;
            }
        };

        let (first, second) = of_live.split_at(15);
        let live = async |both: &mut Both, e: &Event| {
            both.send(body(Lane::Live, e, relays[1]));
            let ack = both.epoch(Lane::Live).await;
            assert!(i64::try_from(ack.epoch).unwrap() > number, "{ack:?}");
            assert_eq!(ack.rows, 2);
            assert!(sighted(&db, e, relays[1]).await);
            assert_eq!(open_of_bulk(&db).await, [number]);
            let end = open_epoch::end_of_walk(db.postgres()).await.unwrap();
            assert_eq!(end, Some(u64::try_from(number).unwrap() - 1));
            ack.epoch
        };
        for e in first {
            live(&mut both, e).await;
        }
        assert!(!sighted(&db, of_bulk, relays[0]).await);

        // The transaction of the bulk epoch waits for its journal row, after the rows that are its alone.
        let (holder, connection) =
            tokio_postgres::connect(&db.postgres_url(), tokio_postgres::NoTls)
                .await
                .unwrap();
        tokio::spawn(connection);
        holder
            .batch_execute(&format!(
                "BEGIN; SELECT FROM epoch_journal WHERE epoch = {number} FOR UPDATE"
            ))
            .await
            .unwrap();
        release.send(()).unwrap();
        waiting(&db).await;
        let mut last = 0;
        for e in second {
            last = live(&mut both, e).await;
        }

        let mut acks = both.acks.bulk.clone();
        assert!(acks.borrow().is_none());
        holder.batch_execute("COMMIT").await.unwrap();
        let ack = acks.wait_for(Option::is_some).await.unwrap().unwrap();
        assert_eq!(i64::try_from(ack.epoch).unwrap(), number);
        assert!(sighted(&db, of_bulk, relays[0]).await);
        let end = open_epoch::end_of_walk(db.postgres()).await.unwrap();
        assert_eq!(end, Some(last));
        drop(both.rows);
        both.run.await.unwrap().unwrap();
        assert_eq!(broken(&db).await, []);
    }

    // Property: live waits for no part of history, whatever number of its sightings wait for bodies of an epoch of history
    // that is held: a new live event goes out with the next epoch of its lane, the lane seals none before it is due, and
    // the sightings follow the body, in epochs inside their bound. Hostile: a relay gives old events to history and sends
    // them to live over many relays. Source of truth: the lock that this test holds, the rows of both engines by SQL,
    // docs/spec/flow.md#lanes; the bound is made small, 10 rows for the lane of live.
    #[tokio::test]
    async fn live_does_not_wait_for_the_bodies_of_history() {
        const MOST: Most = Most {
            bytes: 1 << 40,
            rows: 80,
            cold: 10,
        };
        let db = TempDb::without_fsync().await;
        let relays = relays(&db, 41).await;
        let events = synthetic(2);
        let held = format!("id = unhex('{}')", hex::encode(events[0].id.0));
        let release = hold_inserts(&db, "events", &held).await;
        let mut both = Both::start_most(db.writers().await, SEAL_MS, Hot::Every, MOST);
        let body = copy(&events[0], relays[40], SEAL_MS);
        both.send(Item::Copy(body, Seen::New, permit_of(Lane::Bulk)));
        both.due(Lane::Bulk).await;
        while open_of_bulk(&db).await.is_empty() {
            assert!(!both.run.is_finished());
        }
        for &relay in &relays[..40] {
            let known = known_copy(&events[0], relay, SEAL_MS + 1);
            let seen = Seen::Known { sig8: None };
            both.send(Item::Copy(known, seen, permit_of(Lane::Live)));
        }
        let of_live = "SELECT count(*) FROM batch WHERE writer = 'live'";
        // The chain is in the runtime of this test: each statement gives it as many turns as it wants.
        for _ in 0..50 {
            assert_eq!(pg_count(&db, of_live).await, 0, "sealed before it was due");
        }
        let new = copy(&events[1], relays[0], SEAL_MS + 2);
        both.send(Item::Copy(new, Seen::New, permit_of(Lane::Live)));
        both.epoch(Lane::Live).await;
        assert!(sighted(&db, &events[1], relays[0]).await);
        assert!(!sighted(&db, &events[0], relays[0]).await);

        release.send(()).unwrap();
        drop(both.rows);
        both.run.await.unwrap().unwrap();
        for &relay in &relays {
            assert!(sighted(&db, &events[0], relay).await);
        }
        let largest = "SELECT max(rows)::bigint FROM batch WHERE writer = 'live'";
        assert!(pg_count(&db, largest).await <= 20);
        assert_eq!(broken(&db).await, []);
    }

    // Property: the ids that relays list while their body is in an epoch of live that is held wait in the lane of history up to
    // its bound, 10 rows here; the others stay in its queue, so with the session that hands them over. The lane seals no
    // epoch before it is due meanwhile, and each id goes out after the body. Restricted: such a row has no permit, so
    // nothing else holds its sender back. Source of truth: the lock that this test holds, the rows that wait in the queue,
    // those of both engines by SQL, docs/spec/flow.md#cold-quota (rule 3).
    #[tokio::test]
    async fn announced_ids_wait_inside_their_bound() {
        const MOST: Most = Most {
            bytes: 1 << 40,
            rows: 80,
            cold: 10,
        };
        let db = TempDb::without_fsync().await;
        let relays = relays(&db, 41).await;
        let event = &synthetic(1)[0];
        let held = format!("id = unhex('{}')", hex::encode(event.id.0));
        let release = hold_inserts(&db, "events", &held).await;
        let both = Both::start_most(db.writers().await, SEAL_MS, Hot::Every, MOST);
        let body = copy(event, relays[40], SEAL_MS);
        let mut map = Recent::default();
        map.enter(&body, 0);
        let id = map.known_id(&event.id).unwrap();
        both.send(Item::Copy(body, Seen::New, permit_of(Lane::Live)));
        both.due(Lane::Live).await;
        let of_live = "SELECT count(*) FROM open_epoch WHERE writer = 'live'";
        while pg_count(&db, of_live).await == 0 {
            assert!(!both.run.is_finished());
        }
        for &relay in &relays[..40] {
            both.send(Item::Announced {
                id,
                relay,
                access: Access::Anon,
                recv_ms: SEAL_MS + 1,
            });
        }
        let of_bulk = "SELECT count(*) FROM batch WHERE writer = 'bulk'";
        // The chain is in the runtime of this test: each statement gives it as many turns as it wants.
        for _ in 0..50 {
            assert_eq!(pg_count(&db, of_bulk).await, 0, "sealed before it was due");
        }
        assert_eq!(both.rows.queued(Lane::Bulk), 30);

        release.send(()).unwrap();
        drop(both.rows);
        both.run.await.unwrap().unwrap();
        for &relay in &relays {
            assert!(sighted(&db, event, relay).await);
        }
        assert_eq!(broken(&db).await, []);
    }

    // Property: while the journal row of an epoch of history is written, which takes the longer the more bodies it has,
    // live takes its numbers and acknowledges its epochs; no body of the bulk epoch is stored before that row is. A row
    // written in the transaction of the number holds the lock of the numbers, and the live epoch waits. Source of
    // truth: the hold of this test on each journal row of two bodies, and the rows of both engines by SQL.
    #[tokio::test]
    async fn live_does_not_wait_for_the_journal_of_bulk() {
        let db = TempDb::without_fsync().await;
        let relays = relays(&db, 2).await;
        let events = synthetic(3);
        let (of_live, of_bulk) = events.split_first().unwrap();
        let pg = db.postgres();
        pg.batch_execute(
            "CREATE FUNCTION hold() RETURNS trigger LANGUAGE plpgsql AS $$ BEGIN \
               IF NEW.n = 2 THEN PERFORM pg_advisory_xact_lock(7); END IF; RETURN NEW; END $$; \
             CREATE TRIGGER hold BEFORE INSERT ON epoch_journal FOR EACH ROW EXECUTE FUNCTION hold(); \
             SELECT pg_advisory_lock(7)",
        )
        .await
        .unwrap();
        let mut both = Both::start(db.writers().await, SEAL_MS);
        for e in of_bulk {
            let copy = copy(e, relays[0], SEAL_MS);
            both.send(Item::Copy(copy, Seen::New, permit_of(Lane::Bulk)));
        }
        both.due(Lane::Bulk).await;
        waiting(&db).await;
        let copy = copy(of_live, relays[1], SEAL_MS);
        both.send(Item::Copy(copy, Seen::New, permit_of(Lane::Live)));
        both.epoch(Lane::Live).await;
        assert_eq!(ch_count(&db, "SELECT count() FROM events").await, 1);
        assert_eq!(open_of_bulk(&db).await.len(), 1);

        pg.batch_execute("SELECT pg_advisory_unlock(7)")
            .await
            .unwrap();
        let mut acks = both.acks.bulk.clone();
        acks.wait_for(Option::is_some).await.unwrap();
        drop(both.rows);
        both.run.await.unwrap().unwrap();
        assert_eq!(ch_count(&db, "SELECT count() FROM events").await, 3);
        assert_eq!(broken(&db).await, []);
    }

    // Property: a sighting of a body that the other lane has not acknowledged goes out only after that acknowledgement,
    // with the final row of its session; and a kill at each step of the chain of the body, or of the chain of the
    // sighting, leaves neither a sighting without its body nor a body without a sighting, once the next start has
    // completed the journal. A sighting that such a kill loses is asked again: its live cursor holds at or before the
    // sighting, or its history session has no final row. Both directions: the body in the live lane and in the bulk
    // lane. Source of truth: the anti-joins of docs/spec/data.md#write-chain, the `cursor`, `batch` and `sessions` rows
    // by SQL, and docs/spec/flow.md#lanes.
    #[tokio::test]
    async fn sighting_follows_its_body_across_lanes() {
        let db = TempDb::without_fsync().await;
        // (the lane of the body, whether its own chain is killed, else that of the sighting, the step)
        let mut cases = Vec::new();
        for lane in Lane::ALL {
            cases.extend(STEPS.map(|step| (lane, true, step)));
            cases.extend(["relays", "sightings", "sessions", "batch"].map(|s| (lane, false, s)));
        }
        // Each with a row in `tags`, so every step has something to insert.
        let mut events = synthetic(20 * cases.len());
        events.retain(|e| e.tags.iter().any(|t| t.len() > 1 && t[0].len() == 1));
        assert!(events.len() >= cases.len());
        let mut map = Recent::default();
        for (n, (&(of_body, in_body, step), e)) in cases.iter().zip(&events).enumerate() {
            let case = format!("the body in {of_body:?}, its own chain {in_body}, {step}");
            let at = SEAL_MS + 100_000 * i64::try_from(n).unwrap();
            let recv = at - 1_000;
            let of_sighting = match of_body {
                Lane::Live => Lane::Bulk,
                Lane::Bulk => Lane::Live,
            };
            let relays = relays_of(&db, &format!("case{n}.example.com"), 2).await;
            let id = 10 * u64::try_from(n).unwrap();
            let ended = |lane, id, relay| {
                let row = SessionRow {
                    ended_ms: recv + 2,
                    ..session(id, relay, 1, 2, Status::Ok)
                };
                Item::Session(row, stream_of(lane), Change::Keep)
            };
            let body = copy(e, relays[0], recv);
            let known = known_copy(e, relays[1], recv + 1);
            let new = map.enter(&body, 0);
            let seen = map.enter(&known, 0);
            assert!(matches!((new, seen), (Seen::New, Seen::Known { .. })));
            let send = |both: &Both, new: Seen| {
                let body = copy(e, relays[0], recv);
                let known = known_copy(e, relays[1], recv + 1);
                both.send(Item::Copy(body, new, permit_of(of_body)));
                both.send(ended(of_body, id + 1, relays[0]));
                both.send(Item::Copy(known, seen, permit_of(of_sighting)));
                both.send(ended(of_sighting, id + 2, relays[1]));
                both.send(Item::Watermark(recv + 2));
            };
            let metric = if step == "batch" { "postgres" } else { step };

            let mut both = Both::start(db.writers().await, at);
            send(&both, new);
            let before;
            if in_body {
                before = None;
                refuse(&db, step).await;
                both.fails(of_body, metric).await;
                // The epoch of the other lane goes on without the sighting.
                if step != "batch" {
                    both.epoch(of_sighting).await;
                }
            } else {
                before = Some(both.epoch(of_sighting).await.epoch);
                assert_eq!(finals(&db, id + 2).await, 0, "{case}");
                both.epoch(of_body).await;
                assert!(sighted(&db, e, relays[0]).await, "{case}");
                refuse(&db, step).await;
                both.fails(of_sighting, metric).await;
            }
            let killed = if in_body { of_body } else { of_sighting };
            let acked = both.acks.of(killed).borrow().map(|a| a.epoch);
            assert_eq!(acked, before, "{case}: acknowledged");
            assert_eq!(sightings_without_event(&db).await, 0, "{case}");
            if in_body {
                assert!(!sighted(&db, e, relays[1]).await, "{case}");
                assert_eq!(finals(&db, id + 2).await, 0, "{case}");
            }
            both.kill().await;
            allow(&db, step).await;

            let mut writers = db.writers().await;
            writers.live.complete_journal().await.unwrap();
            assert_eq!(sightings_without_event(&db).await, 0, "{case}: start");
            assert_eq!(events_without_sighting(&db).await, 0, "{case}: start");
            if !sighted(&db, e, relays[1]).await {
                match of_sighting {
                    Lane::Live => {
                        let w = "SELECT coalesce((extract(epoch FROM max(w)) * 1000)::bigint, 0) \
                                 FROM batch WHERE writer = 'live'";
                        let pinned = pinned_of(&db, relays[1]).await;
                        assert!(
                            pg_count(&db, w).await <= recv || pinned.is_some_and(|p| p <= recv + 1),
                            "{case}: pinned {pinned:?}"
                        );
                    }
                    Lane::Bulk => assert_eq!(finals(&db, id + 2).await, 0, "{case}"),
                }
            }

            // The next run asks both again, and nothing is killed.
            let mut both = Both::start(writers, at + 50_000);
            send(&both, Seen::Unsure);
            both.epoch(of_sighting).await;
            both.epoch(of_body).await;
            assert_eq!(finals(&db, id + 1).await, 1, "{case}: again");
            both.epoch(of_sighting).await;
            assert!(sighted(&db, e, relays[1]).await, "{case}: again");
            assert!(finals(&db, id + 2).await > 0, "{case}: again");
            assert_eq!(pinned_of(&db, relays[1]).await, None, "{case}: again");
            both.kill().await;
            assert_eq!(sightings_without_event(&db).await, 0, "{case}: again");
        }
        db.known_by_the_rule().await;
        assert_eq!(broken(&db).await, []);
    }

    // Property: the closed sessions of an epoch of either lane go out once it is acknowledged, before its
    // acknowledgement, and those of a lane that waits stay behind: history plans from them, and a session that it never
    // sees is asked again. Source of truth: the sessions sent here, docs/spec/collect.md#coverage-ram.
    #[tokio::test]
    async fn each_lane_gives_its_closed_sessions() {
        let db = TempDb::without_fsync().await;
        let relay = relays(&db, 1).await[0];
        let mut both = Both::start(db.writers().await, SEAL_MS);
        for (n, lane) in (0_u64..).zip(Lane::ALL) {
            let row = |id, status| session(id, relay, 1, 2, status);
            for item in [
                row(10 * n + 1, Status::Ok),
                row(10 * n + 2, Status::Open),
                row(10 * n + 3, Status::Interrupted),
            ] {
                both.send(Item::Session(item, stream_of(lane), Change::Keep));
            }
        }
        for (n, lane) in [(1_u64, Lane::Bulk), (0, Lane::Live)] {
            assert!(both.acked.try_recv().is_err(), "before the {lane:?} epoch");
            both.epoch(lane).await;
            let ids: Vec<u64> = std::iter::from_fn(|| both.acked.try_recv().ok())
                .flat_map(|a| a.closed)
                .map(|c| c.id.0)
                .collect();
            assert_eq!(ids, [10 * n + 1, 10 * n + 3], "{lane:?}");
        }
        both.kill().await;
    }

    // Property: the rows of 30 old months that have waited 300 s go out at the same pace in both lanes, 2 parts a
    // second: 4 months in each epoch of 2 s of live, 20 in one of 10 s of history. Before the 300 s an epoch of live
    // takes none and one of history 4; the rows that wait after it pin the cursor of their relay in live, never in
    // history. Source of truth: the months of the stored bodies and the cursor by SQL, docs/spec/flow.md#epoch ("Hot
    // and cold months"), docs/spec/flow.md#lanes (only the live lane writes a cursor).
    #[tokio::test]
    async fn cold_parts_follow_the_length_of_the_epoch() {
        let db = TempDb::without_fsync().await;
        let relays = relays(&db, 2).await;
        // 31 days apart: each in a month of its own.
        let old: Vec<Event> = (0..30)
            .map(|i| synthetic_at(1, 1_609_459_200 + i * 31 * 86_400).remove(0))
            .collect();
        let months = "SELECT uniqExact(toYYYYMM(toDateTime(created_at, 'UTC'))) FROM events";
        for (relay, lane, after, pinned) in [
            (relays[0], Lane::Live, [0, 4, 8], Some(SEAL_MS)),
            (relays[1], Lane::Bulk, [4, 24, 30], None),
        ] {
            let cold = Hot::Recent;
            let mut both = Both::start_with(db.writers().await, SEAL_MS, cold);
            for e in &old {
                both.send(Item::Copy(
                    copy(e, relay, SEAL_MS),
                    Seen::New,
                    permit_of(lane),
                ));
            }
            both.epoch(lane).await;
            assert_eq!(ch_count(&db, months).await, after[0], "{lane:?}");
            assert_eq!(pinned_of(&db, relay).await, pinned, "{lane:?}");
            let mut acks = both.acks.of(lane).clone();
            acks.mark_unchanged();
            both.clocks.of(lane).set(SEAL_MS + 300_000);
            acks.changed().await.unwrap();
            assert_eq!(ch_count(&db, months).await, after[1], "{lane:?}");
            both.epoch(lane).await;
            assert_eq!(ch_count(&db, months).await, after[2], "{lane:?}");
            both.kill().await;
            db.clickhouse()
                .query("TRUNCATE TABLE events")
                .execute()
                .await
                .unwrap();
        }
    }

    // Property: at a close of both queues each lane writes the rows that wait for a body of the other lane, also when
    // each has a sighting of a body of the other, with no epoch in between that has nothing to write; the run then
    // ends. Source of truth: the `sightings` rows, and the number of `batch` rows by hand: a lane has one epoch at the
    // close and one after the acknowledgement of the other lane.
    #[tokio::test]
    async fn close_writes_what_waits_for_the_other_lane() {
        let db = TempDb::without_fsync().await;
        let relays = relays(&db, 2).await;
        let events = synthetic(2);
        let mut map = Recent::default();
        let both = Both::start(db.writers().await, SEAL_MS);
        for (lane, e) in Lane::ALL.into_iter().zip(&events) {
            let body = copy(e, relays[0], SEAL_MS);
            let new = map.enter(&body, 0);
            both.send(Item::Copy(body, new, permit_of(lane)));
        }
        for (lane, e) in Lane::ALL.into_iter().zip(events.iter().rev()) {
            let known = known_copy(e, relays[1], SEAL_MS + 1);
            let seen = map.enter(&known, 0);
            both.send(Item::Copy(known, seen, permit_of(lane)));
        }
        drop(both.rows);
        both.run.await.unwrap().unwrap();
        for e in &events {
            for relay in &relays {
                assert!(sighted(&db, e, *relay).await);
            }
        }
        assert_eq!(broken(&db).await, []);
        assert_eq!(pg_count(&db, "SELECT count(*) FROM batch").await, 4);
    }

    // Property: the producer waits for room only in the lane that it asks: a bulk queue past its bound, whose chain is
    // held, gives no room, and the live queue gives it at once; the bulk queue gives it again when its chain takes
    // rows, and both answer when the chains have ended, where a send is an error. Source of truth:
    // docs/spec/flow.md#lanes and the number of rows sent here.
    #[tokio::test]
    async fn a_full_bulk_queue_leaves_room_for_live() {
        let db = TempDb::without_fsync().await;
        let writers = db.writers().await;
        let (rows, items) = chain::queues(&writers);
        let relay = relays(&db, 1).await[0];
        let of = |lane| {
            let row = session(1, relay, 0, 0, Status::Open);
            Item::Session(row, stream_of(lane), Change::Keep)
        };
        for _ in 0..5_000 {
            rows.send(of(Lane::Bulk)).unwrap();
        }
        let now = std::time::Duration::ZERO;
        rows.room(Lane::Live).await;
        let full = tokio::time::timeout(now, rows.room(Lane::Bulk)).await;
        assert!(full.is_err(), "{} queued", rows.queued(Lane::Bulk));
        let acks = Lanes::each(|_| watch::channel(None).0);
        let told = mpsc::unbounded_channel().0;
        let run = tokio::spawn(chain::run(items, writers, acks, told));
        rows.room(Lane::Bulk).await;
        run.abort();
        let _ = run.await;
        for lane in Lane::ALL {
            rows.room(lane).await;
            assert!(rows.send(of(lane)).is_err());
        }
    }

    // Property: an epoch above `PART` journal entries is journaled in rows of at most `PART`, in both lanes, all rows or
    // none: while the session of the writer ends between two of them no row is there, and once it does not, the epoch
    // is acknowledged with every copy and no row stays. After a kill before the sightings, a start with one of the rows
    // gone writes nothing and names the epoch; with all of them it writes each sighting of a stored body, counts each
    // body that is not stored once, though ten relays gave it to several rows, and gives no body a second arrival.
    // Source of truth: the copies sent here, and the tables read with SQL.
    #[tokio::test]
    async fn epoch_of_many_journal_rows() {
        const RELAYS: usize = 10;
        // One row more than the start reads at once.
        const EVENTS: usize = AT_ONCE * PART / RELAYS + 100;
        const LOST: usize = 50;
        let db = TempDb::without_fsync().await;
        let relays = relays(&db, RELAYS).await;
        let base = synthetic(1).remove(0);
        let events: Vec<Event> = (0..3 * EVENTS)
            .map(|n| month_event(&base, base.created_at, n, 0))
            .collect();
        let serve = |both: &Both, lane, events: &[Event]| {
            for e in events {
                for (k, &relay) in relays.iter().enumerate() {
                    let seen = if k == 0 {
                        Seen::New
                    } else {
                        Seen::Known { sig8: None }
                    };
                    let copy = known_copy(e, relay, SEAL_MS);
                    both.send(Item::Copy(copy, seen, permit_of(lane)));
                }
            }
        };
        let rows = async || -> Vec<(i64, i64, i64)> {
            db.postgres()
                .query(
                    "SELECT count(*), max(n)::bigint, sum(n)::bigint FROM epoch_journal GROUP BY epoch ORDER BY epoch",
                    &[],
                )
                .await
                .unwrap()
                .iter()
                .map(|r| (r.get(0), r.get(1), r.get(2)))
                .collect()
        };
        let sightings = "SELECT uniqExact(id, relay) FROM sightings";
        let of = |n: usize| u64::try_from(n).unwrap();

        db.postgres()
            .batch_execute(
                "CREATE FUNCTION cut_session() RETURNS trigger LANGUAGE plpgsql AS \
                 'BEGIN PERFORM pg_terminate_backend(pg_backend_pid()); PERFORM pg_sleep(60); RETURN NEW; END'; \
                 CREATE TRIGGER cut_session BEFORE INSERT ON epoch_journal FOR EACH ROW WHEN (NEW.part = 1) \
                 EXECUTE FUNCTION cut_session()",
            )
            .await
            .unwrap();
        let both = Both::start(db.writers().await, SEAL_MS);
        // The step of each lane that writes the rows.
        let lanes = [
            (Lane::Live, "open_epoch", &events[..EVENTS]),
            (Lane::Bulk, "journal", &events[EVENTS..2 * EVENTS]),
        ];
        for (lane, step, events) in lanes {
            serve(&both, lane, events);
            both.fails(lane, step).await;
        }
        assert_eq!(rows().await, []);
        let acks = Lanes::each(|lane| both.acks.of(lane).clone());
        db.postgres()
            .batch_execute("DROP TRIGGER cut_session ON epoch_journal")
            .await
            .unwrap();
        for lane in Lane::ALL {
            let mut acks = acks.of(lane).clone();
            acks.wait_for(Option::is_some).await.unwrap();
        }
        assert_eq!(rows().await, []);
        assert_eq!(ch_count(&db, sightings).await, of(2 * EVENTS * RELAYS));

        refuse(&db, "sightings").await;
        let events = &events[2 * EVENTS..];
        serve(&both, Lane::Live, events);
        both.fails(Lane::Live, "sightings").await;
        both.kill().await;
        allow(&db, "sightings").await;
        let (part, all) = (
            i64::try_from(PART).unwrap(),
            i64::try_from(EVENTS * RELAYS).unwrap(),
        );
        let count = i64::try_from(AT_ONCE + 1).unwrap();
        assert_eq!(rows().await, [(count, part, all)]);

        db.postgres()
            .batch_execute(
                "CREATE TABLE aside AS SELECT * FROM epoch_journal WHERE part = 1; \
                 DELETE FROM epoch_journal WHERE part = 1",
            )
            .await
            .unwrap();
        let epoch = pg_count(&db, "SELECT max(epoch) FROM epoch_journal").await;
        let e = db.writers().await.live.complete_journal().await;
        let e = e.unwrap_err().to_string();
        assert!(e.contains(&format!("epoch {epoch}")), "{e}");
        assert_eq!(ch_count(&db, sightings).await, of(2 * EVENTS * RELAYS));
        db.postgres()
            .batch_execute("INSERT INTO epoch_journal SELECT * FROM aside")
            .await
            .unwrap();

        let lost: Vec<String> = events[..LOST]
            .iter()
            .map(|e| format!("unhex('{}')", hex::encode(e.id.0)))
            .collect();
        db.clickhouse()
            .query(&format!(
                "ALTER TABLE events DELETE WHERE id IN ({}) SETTINGS mutations_sync = 2",
                lost.join(", ")
            ))
            .execute()
            .await
            .unwrap();
        let done = db.writers().await.live.complete_journal().await.unwrap();
        let written = (EVENTS - LOST) * RELAYS;
        assert_eq!(
            done.iter()
                .map(|d| (d.sightings, d.not_found))
                .collect::<Vec<_>>(),
            [(of(written), of(LOST))]
        );
        assert_eq!(
            ch_count(&db, sightings).await,
            of(2 * EVENTS * RELAYS + written)
        );
        assert_eq!(sightings_without_event(&db).await, 0);
        assert_eq!(events_without_sighting(&db).await, 0);
        let twice = "SELECT count() FROM (SELECT id8 FROM by_arrival GROUP BY id8 HAVING uniqExact(epoch) > 1)";
        assert_eq!(ch_count(&db, twice).await, 0);
        assert_eq!(rows().await, []);
        assert_eq!(pg_count(&db, "SELECT count(*) FROM open_epoch").await, 0);
    }

    // Property: the start stops an insert that a killed run left on the server in either lane before it reads a key:
    // when the completion returns, that insert runs no more, and each body it landed has its sighting and its
    // `by_arrival` row. Source of truth: `system.processes` as the admin user, and `events`, `sightings` and
    // `by_arrival` by SQL.
    #[tokio::test]
    async fn start_stops_an_insert_of_either_lane() {
        const ROWS: u64 = 4_000;
        for lane in Lane::ALL {
            let db = TempDb::without_fsync().await;
            let relay = relays(&db, 1).await[0];
            let id = format!(
                "chain:{}:events:{}:{}",
                db.name(),
                lane.as_str(),
                token(&db).await
            );
            // The keys of the insert below: SHA256 of the same strings, the same created_at.
            let mut entries = Vec::new();
            for i in 0..ROWS {
                entries.extend(1u16.to_le_bytes());
                entries.extend(Sha256::digest(b"author"));
                entries.extend((1_700_000_000 + i).to_le_bytes());
                entries.extend(Sha256::digest(i.to_string()));
                entries.extend(relay.0.to_le_bytes());
                entries.push(1);
                entries.extend((1_796_860_000_000 + i).to_le_bytes());
                entries.push(10);
            }
            let n = i32::try_from(ROWS).unwrap();
            let journal =
                "INSERT INTO epoch_journal (epoch, ins, n, rows) VALUES (4, 20796, $1, $2)";
            db.postgres()
                .execute(journal, &[&n, &entries])
                .await
                .unwrap();
            let open = "INSERT INTO open_epoch (epoch, writer) VALUES (4, $1)";
            db.postgres()
                .execute(open, &[&lane.as_str()])
                .await
                .unwrap();
            let ch = db.clickhouse_as("collect");
            let query = id.clone();
            let insert = tokio::spawn(async move {
                // One part per block of 100 rows, one block each 0.3 s: rows land while it runs.
                ch.query(&format!(
                    "INSERT INTO events (kind, pubkey, created_at, id, sig, tags, content, content_len, level, ins) \
                     SELECT 1, SHA256('author'), 1700000000 + number, SHA256(toString(number)), \
                     toFixedString('', 64), [], '', 0, 'meta', 20796 FROM numbers({ROWS}) \
                     WHERE sleepEachRow(0.003) = 0 \
                     SETTINGS max_block_size = 100, min_insert_block_size_rows = 100, min_insert_block_size_bytes = 0"
                ))
                .with_setting("query_id", query)
                .execute()
                .await
            });
            until_running(&db, &id, &insert).await;
            while ch_count(&db, "SELECT count() FROM events").await == 0 {}
            insert.abort();
            assert!(insert.await.unwrap_err().is_cancelled());
            assert_eq!(earlier_running(&db, &id).await, 1, "{lane:?}");

            let done = db.writers().await.live.complete_journal().await.unwrap();
            assert_eq!(earlier_running(&db, &id).await, 0, "{lane:?}");
            let landed = ch_count(&db, "SELECT uniqExact(id) FROM events").await;
            assert!(landed < ROWS, "{lane:?}: {landed} bodies landed");
            assert_eq!(done[0].sightings, landed, "{lane:?}");
            assert_eq!(events_without_sighting(&db).await, 0, "{lane:?}");
            let arrived = "SELECT uniqExact(id8) FROM by_arrival";
            assert_eq!(ch_count(&db, arrived).await, landed, "{lane:?}");
        }
    }

    // Property: the completion of a cut epoch gives an arrival to each body that the epoch brought, and none to one
    // that the store held before it: an `Unsure` copy at the stored level, and a richer one that did not land. The
    // epoch is cut before its bodies land, and after. Source of truth: `by_arrival` by SQL; docs/spec/api.md#arrival
    // ("What an arrival is": the first body of an id, and a richer body of a stored id).
    #[tokio::test]
    async fn completion_gives_a_stored_body_no_second_arrival() {
        for landed in [false, true] {
            let db = TempDb::without_fsync().await;
            let relay = relays(&db, 1).await[0];
            let events = synthetic(3);
            let [same, richer, new] = &events[..] else {
                panic!("three events");
            };
            let mut both = Both::start(db.writers().await, SEAL_MS);
            for (e, level) in [(same, Level::Full), (richer, Level::Meta)] {
                let permit = permit_of(Lane::Live);
                both.send(Item::Copy(copy_at(e, relay, level), Seen::New, permit));
            }
            both.epoch(Lane::Live).await;

            let refused = if landed { "sightings" } else { "events" };
            refuse(&db, refused).await;
            for e in &events {
                let permit = permit_of(Lane::Live);
                let again = copy_at(e, relay, Level::Full);
                both.send(Item::Copy(again, Seen::Unsure, permit));
            }
            // Each insert has its answer: a kill ends none that is under way, and it lands once the right is back.
            both.ends(Lane::Live, &["events", refused]).await;
            both.kill().await;
            allow(&db, refused).await;
            // The epoch named its bodies before they landed. What is there from here on is of the completion.
            let truncate = "TRUNCATE TABLE by_arrival";
            db.clickhouse().query(truncate).execute().await.unwrap();

            let mut live = db.writers().await.live;
            assert_eq!(live.complete_journal().await.unwrap().len(), 1);
            let mut arrivals = Vec::new();
            for e in [same, richer, new] {
                let id = hex::encode(e.id.0);
                let of =
                    format!("SELECT count() FROM by_arrival WHERE id8 = unhex(left('{id}', 16))");
                arrivals.push(ch_count(&db, &of).await);
            }
            let want = if landed { [0, 1, 1] } else { [0, 0, 0] };
            assert_eq!(arrivals, want, "landed: {landed}");
            db.known_by_the_rule().await;
        }
    }

    // Property: after a crash with W of the bulk lane behind that of the live one, the start closes an open NIP-77
    // session at the W of its own lane and a live one at the W of the live lane, and no invariant of `doctor` is broken
    // before the first epoch of the next run. Source of truth: the W of the epochs made here, `sessions` by SQL,
    // docs/spec/collect.md#start-stop-crash (step 3.2).
    #[tokio::test]
    async fn start_closes_each_session_at_the_w_of_its_lane() {
        let db = TempDb::without_fsync().await;
        let relay = relays(&db, 1).await[0];
        let mut writers = db.writers().await;
        let mut ids = writers.live.session_ids();
        let mut want = Vec::new();
        for (n, lane, method, w) in [
            (1, Lane::Bulk, SessionMethod::Neg, W_MS + 1_000),
            (2, Lane::Live, SessionMethod::Live, W_MS + 9_000),
        ] {
            let id = ids.next().await.unwrap();
            let mut epoch = testkit::epoch(n);
            epoch.push_session(SessionRow {
                method,
                started_ms: W_MS,
                ..session(id.0, relay, 1, 2, Status::Open)
            });
            testkit::seal(&mut epoch, SEAL_MS + 10_000, w);
            let writer = match lane {
                Lane::Live => &mut writers.live,
                Lane::Bulk => &mut writers.bulk,
            };
            writer.commit(&epoch).await.unwrap();
            want.push((id.0, w, "interrupted".to_owned()));
        }
        drop(writers);

        let mut writers = db.writers().await;
        assert_eq!(writers.live.close_open_sessions().await.unwrap(), 2);
        let closed: Vec<(u64, i64, String)> = db
            .clickhouse()
            .query("SELECT id, toUnixTimestamp64Milli(ended), toString(status) FROM sessions FINAL ORDER BY id")
            .fetch_all()
            .await
            .unwrap();
        assert_eq!(closed, want);
        assert_eq!(broken(&db).await, []);
    }

    /// The numbers under which `e` arrived.
    async fn arrivals(db: &TempDb, e: &Event) -> u64 {
        let id = hex::encode(e.id.0);
        let of =
            format!("SELECT uniqExact(epoch) FROM by_arrival WHERE id8 = unhex(left('{id}', 16))");
        ch_count(db, &of).await
    }

    // Property: an epoch with no crash gives the same arrivals as the completion of a cut one: none to an `Unsure` copy
    // of a body that is stored at its level, one to a richer body and one to a new one. Source of truth: `by_arrival`
    // by SQL; docs/spec/api.md#arrival ("What an arrival is").
    #[tokio::test]
    async fn stored_body_arrives_once() {
        let db = TempDb::without_fsync().await;
        let relays = relays(&db, 2).await;
        let events = synthetic(3);
        let mut both = Both::start(db.writers().await, SEAL_MS);
        for (e, level) in events.iter().zip([Level::Full, Level::Meta]) {
            both.send(Item::Copy(
                copy_at(e, relays[0], level),
                Seen::New,
                permit_of(Lane::Live),
            ));
        }
        both.epoch(Lane::Live).await;
        for e in &events {
            let again = copy_at(e, relays[1], Level::Full);
            both.send(Item::Copy(again, Seen::Unsure, permit_of(Lane::Live)));
        }
        both.epoch(Lane::Live).await;
        both.kill().await;
        let mut got = Vec::new();
        for e in &events {
            assert!(sighted(&db, e, relays[1]).await);
            got.push(arrivals(&db, e).await);
        }
        assert_eq!(got, [1, 2, 1]);
        assert_eq!(broken(&db).await, []);
    }

    // Property: while the read of the `Unsure` keys fails, the epoch has no number, no journal row and no body, so the
    // walk by arrival and the other lane go on; once it answers, the epoch gets a number above those that the other
    // lane took meanwhile, and the stored body has no second arrival. Source of truth: `events` renamed here, and
    // `open_epoch`, `epoch_journal`, `by_arrival` and the end of the walk by SQL.
    #[tokio::test]
    async fn failed_read_of_unsure_keys_holds_no_number() {
        let db = TempDb::without_fsync().await;
        let relays = relays(&db, 2).await;
        let e = &synthetic(1)[0];
        let mut both = Both::start(db.writers().await, SEAL_MS);
        both.send(Item::Copy(
            copy_at(e, relays[0], Level::Full),
            Seen::New,
            permit_of(Lane::Live),
        ));
        both.epoch(Lane::Live).await;
        let ch = db.clickhouse();
        ch.query("RENAME TABLE events TO events_away")
            .execute()
            .await
            .unwrap();
        let again = copy_at(e, relays[1], Level::Full);
        both.send(Item::Copy(again, Seen::Unsure, permit_of(Lane::Live)));
        both.fails(Lane::Live, "unsure").await;
        assert_eq!(pg_count(&db, "SELECT count(*) FROM open_epoch").await, 0);
        assert_eq!(pg_count(&db, "SELECT count(*) FROM epoch_journal").await, 0);
        let beside = both.epoch(Lane::Bulk).await.epoch;
        let end = open_epoch::end_of_walk(db.postgres()).await.unwrap();
        assert_eq!(end, Some(beside));
        let mut acks = both.acks.live.clone();
        acks.mark_unchanged();
        ch.query("RENAME TABLE events_away TO events")
            .execute()
            .await
            .unwrap();
        acks.changed().await.unwrap();
        let late = acks.borrow().unwrap().epoch;
        assert!(late > beside, "{late} after {beside}");
        assert!(sighted(&db, e, relays[1]).await);
        assert_eq!(arrivals(&db, e).await, 1);
        both.kill().await;
    }
}

/// Live waits for no sync of the disk (docs/spec/flow.md#one-sync). The test answers each call, and a table that it
/// empties is what a power cut took: the rows that no call had covered.
mod one_sync {
    use std::sync::atomic::{AtomicU32, Ordering};
    use std::sync::{Arc, mpsc};
    use std::time::{Duration, UNIX_EPOCH};

    use bigbrotr_core::doc::TransitionState;
    use bigbrotr_core::nip19::Input;
    use bigbrotr_store::Error;
    use bigbrotr_store::chain::Item;
    use bigbrotr_store::disk_sync;
    use bigbrotr_store::lookup::{self, LookupError};
    use bigbrotr_store::ops::doctor::broken_parts;
    use bigbrotr_store::ops::repair;
    use bigbrotr_store::writer::{Claim, Epoch, SampleOutcome, SampleRow, whole_journal};

    use super::*;

    const EPOCHS: &str = "SELECT count(DISTINCT epoch) FROM live_journal";
    const BATCHES: &str = "SELECT count(*) FROM batch";
    const TABLES: [&str; 14] = [
        "relays",
        "events",
        "sightings",
        "sessions",
        "transitions",
        "samples",
        "id_index",
        "tags",
        "by_time",
        "by_author",
        "by_arrival",
        "collect_span",
        "session_span",
        "check_day",
    ];

    struct Disk {
        answer: mpsc::Sender<Result<(), String>>,
        calls: Arc<AtomicU32>,
    }

    impl Disk {
        fn answers(&self, answer: Result<(), &str>) {
            self.answer.send(answer.map_err(str::to_owned)).unwrap();
        }

        /// The two good calls of an epoch of history.
        fn takes_an_epoch(&self) {
            self.answers(Ok(()));
            self.answers(Ok(()));
        }

        async fn call(&self, number: u32) {
            while self.calls() < number {
                tokio::task::yield_now().await;
            }
        }

        fn calls(&self) -> u32 {
            self.calls.load(Ordering::SeqCst)
        }
    }

    async fn setup() -> (TempDb, Disk, Vec<RelayId>) {
        let mut db = TempDb::without_fsync().await;
        let (answer, answers) = mpsc::channel();
        let calls = Arc::new(AtomicU32::new(0));
        let called = Arc::clone(&calls);
        db.sync_with(move || {
            called.fetch_add(1, Ordering::SeqCst);
            answers.recv().unwrap()
        });
        // A merge would make one row of the two copies that an epoch sent again leaves (`sent`).
        let stop = "SYSTEM STOP MERGES events";
        db.clickhouse().query(stop).execute().await.unwrap();
        let relays = relays(&db, 2).await;
        (db, Disk { answer, calls }, relays)
    }

    /// An epoch with a row for each table of live: the bodies of `events`, their sightings, a session of each relay, a
    /// transition and a sample.
    fn whole(events: &[Event], relays: &[RelayId], first_session: u64) -> Epoch {
        let mut epoch = walk(0, events, relays, first_session);
        let of = &events[0];
        epoch.push_transition(transition(
            of,
            relays[0],
            first_session,
            ENDED_MS,
            TransitionState::Gone,
        ));
        let sample = SampleRow {
            relay: relays[0],
            session: bigbrotr_core::SessionId(first_session),
            id: of.id,
            created_at: of.created_at,
            kind: of.kind,
            claim: Claim::Known,
            outcome: SampleOutcome::Served,
            asked_at_ms: ENDED_MS,
        };
        epoch.push_sample(sample).unwrap();
        testkit::seal(&mut epoch, SEAL_MS, W_MS);
        epoch
    }

    /// The rows of each table of live after the merge, without what differs between two sends of one epoch: the number
    /// of the epoch in `by_arrival`, and the time of a relay copy.
    async fn rows(db: &TempDb) -> Vec<(&'static str, Vec<u8>)> {
        let mut out = Vec::new();
        for table in TABLES {
            let columns = match table {
                "relays" => "* EXCEPT (discovered_at)",
                "by_arrival" => "DISTINCT * EXCEPT (epoch)",
                "session_span" => "* REPLACE (arraySort(spans) AS spans)",
                _ => "*",
            };
            let sql = format!("SELECT {columns} FROM {table} FINAL ORDER BY ALL");
            let read = db.clickhouse().query(&sql).fetch_bytes("TSV");
            out.push((table, read.unwrap().collect().await.unwrap().to_vec()));
        }
        out
    }

    async fn cut(db: &TempDb) {
        for table in TABLES {
            let sql = format!("TRUNCATE TABLE {table}");
            db.clickhouse().query(&sql).execute().await.unwrap();
        }
    }

    async fn sent(db: &TempDb, e: &Event) -> u64 {
        let id = hex::encode(e.id.0);
        let sql = format!("SELECT count() FROM events WHERE id = unhex('{id}')");
        ch_count(db, &sql).await
    }

    // Property: live acknowledges epochs with no call at all, and each stays in the journal; an epoch of history is
    // acknowledged only after its second call, and that one also frees the epochs of live before it, at the next epoch of live.
    // Source of truth: `live_journal` and `batch` by SQL, and the calls counted here.
    #[tokio::test]
    async fn live_waits_for_no_sync_and_history_does() {
        let (db, disk, relays) = setup().await;
        let events = synthetic(50);
        let Lanes { mut live, mut bulk } = db.writers().await;
        for (i, part) in events[..30].chunks(10).enumerate() {
            let mut epoch = walk(0, part, &relays, 1_000 + 10 * u64::try_from(i).unwrap());
            testkit::commit(&mut live, &mut epoch).await.unwrap();
        }
        assert_eq!(disk.calls(), 0);
        assert_eq!(pg_count(&db, BATCHES).await, 3);
        assert_eq!(pg_count(&db, &format!("{EPOCHS} WHERE acked")).await, 3);
        assert_eq!(pg_count(&db, "SELECT count(*) FROM open_epoch").await, 0);

        let mut of_history = walk(0, &events[30..40], &relays, 2_000);
        let commit = tokio::spawn(async move {
            testkit::commit(&mut bulk, &mut of_history).await.unwrap();
        });
        for call in 1..=2 {
            disk.call(call).await;
            assert_eq!(pg_count(&db, BATCHES).await, 3, "{call}");
            disk.answers(Ok(()));
        }
        commit.await.unwrap();
        assert_eq!(pg_count(&db, BATCHES).await, 4);

        let mut next = walk(0, &events[40..], &relays, 3_000);
        testkit::commit(&mut live, &mut next).await.unwrap();
        assert_eq!(pg_count(&db, EPOCHS).await, 1);
        assert_eq!(disk.calls(), 2);
    }

    // Property: one call of history covers the epochs of live that ended before it began, and none that ended while it
    // ran: that one stays in the journal until a later call. Source of truth: the numbers in `batch` and `live_journal`,
    // and the calls that the test holds.
    #[tokio::test]
    async fn a_call_covers_no_epoch_that_ended_while_it_ran() {
        let (db, disk, relays) = setup().await;
        let events = synthetic(60);
        let Lanes { mut live, mut bulk } = db.writers().await;
        let last = "SELECT max(epoch) FROM batch WHERE writer = 'live'";
        let kept = "SELECT coalesce(string_agg(DISTINCT epoch::text, ' '), '') FROM live_journal";
        let kept = async || -> String { db.postgres().query_one(kept, &[]).await.unwrap().get(0) };
        let mut before = walk(0, &events[..10], &relays, 1_000);
        testkit::commit(&mut live, &mut before).await.unwrap();

        let mut of_history = walk(0, &events[10..20], &relays, 2_000);
        let history = tokio::spawn(async move {
            testkit::commit(&mut bulk, &mut of_history).await.unwrap();
            bulk
        });
        disk.answers(Ok(()));
        disk.call(2).await;
        let mut beside = walk(0, &events[20..30], &relays, 3_000);
        testkit::commit(&mut live, &mut beside).await.unwrap();
        let beside = pg_count(&db, last).await;
        disk.answers(Ok(()));
        let mut bulk = history.await.unwrap();

        let mut after = walk(0, &events[30..40], &relays, 4_000);
        testkit::commit(&mut live, &mut after).await.unwrap();
        let after = pg_count(&db, last).await;
        assert_eq!(kept().await, format!("{beside} {after}"));

        disk.takes_an_epoch();
        let mut of_history = walk(0, &events[40..50], &relays, 5_000);
        testkit::commit(&mut bulk, &mut of_history).await.unwrap();
        let mut end = walk(0, &events[50..], &relays, 6_000);
        testkit::commit(&mut live, &mut end).await.unwrap();
        assert_eq!(kept().await, pg_count(&db, last).await.to_string());
        assert_eq!(disk.calls(), 4);
    }

    // Property: after a power cut the next start gives back every row of each acknowledged epoch of live that no call had
    // covered, in every table, and moves no cursor; the walk by arrival gets them under a new number. Source of truth:
    // the rows before the cut.
    #[tokio::test]
    async fn a_power_cut_takes_no_row_of_live() {
        let (db, disk, relays) = setup().await;
        let events = synthetic(40);
        let mut w = db.writer().await;
        for (i, part) in events.chunks(20).enumerate() {
            let mut epoch = whole(part, &relays, 1_000 + 10 * u64::try_from(i).unwrap());
            testkit::commit(&mut w, &mut epoch).await.unwrap();
        }
        let before = rows(&db).await;
        assert!(
            before
                .iter()
                .all(|(table, rows)| !rows.is_empty() || *table == "check_day")
        );
        let last = pg_count(&db, "SELECT max(epoch) FROM batch").await;
        let cursors = "SELECT string_agg(relay || ' ' || pos, ',' ORDER BY relay) FROM cursor";
        let cursor =
            async || -> String { db.postgres().query_one(cursors, &[]).await.unwrap().get(0) };
        let moved = cursor().await;
        drop(w);
        cut(&db).await;

        disk.answers(Ok(()));
        let done = db.writer().await.complete_journal().await.unwrap();
        assert_eq!(done.len(), 2);
        for (table, now) in rows(&db).await {
            let then = &before.iter().find(|(t, _)| *t == table).unwrap().1;
            assert!(now == *then, "{table}");
        }
        assert_eq!(cursor().await, moved);
        assert!(
            ch_count(&db, "SELECT min(epoch) FROM by_arrival").await > u64::try_from(last).unwrap()
        );
        assert_eq!(pg_count(&db, EPOCHS).await, 0);
        assert_eq!(pg_count(&db, "SELECT count(*) FROM open_epoch").await, 0);
        assert_eq!(pg_count(&db, BATCHES).await, 2);
    }

    // Property: an epoch of live that a stop cut before its acknowledgement ends at the next start as its chain would
    // have: every row, its `batch` row and its cursors, under its own number, or under a new one once that was freed.
    // Source of truth: the events and the relays of the epoch, and the rows in both engines.
    #[tokio::test]
    async fn a_cut_epoch_of_live_ends_at_the_next_start() {
        for freed in [false, true] {
            let (db, disk, relays) = setup().await;
            let events = synthetic(20);
            let mut epoch = whole(&events, &relays, 1_000);
            let mut w = db.writer().await;
            refuse(&db, "batch").await;
            testkit::commit(&mut w, &mut epoch).await.unwrap_err();
            allow(&db, "batch").await;
            assert_eq!(db.store().cursor(relays[0]).await.unwrap(), None);
            let number = pg_count(&db, "SELECT epoch FROM open_epoch").await;
            drop(w);
            cut(&db).await;
            if freed {
                let free = "DELETE FROM open_epoch";
                db.postgres().batch_execute(free).await.unwrap();
            }

            disk.answers(Ok(()));
            db.writer().await.complete_journal().await.unwrap();
            assert_eq!(ch_count(&db, "SELECT count() FROM events FINAL").await, 20);
            assert_eq!(
                ch_count(&db, "SELECT count() FROM sightings FINAL").await,
                40
            );
            assert_eq!(
                ch_count(&db, "SELECT count() FROM id_index FINAL").await,
                20
            );
            assert_eq!(ch_count(&db, "SELECT count() FROM samples FINAL").await, 1);
            let first = events.iter().map(|e| e.created_at).min().unwrap();
            let first = i64::try_from(first).unwrap();
            assert_eq!(db.store().cursor(relays[0]).await.unwrap(), Some(first));
            let acknowledged = pg_count(&db, "SELECT epoch FROM batch").await;
            assert_eq!(acknowledged == number, !freed);
            assert_eq!(pg_count(&db, EPOCHS).await, 0);
        }
    }

    /// The tables that a start of collect trusts, or writes again from the journal of history.
    const TRUSTED: [&str; 10] = [
        "relays",
        "hosts",
        "events",
        "sightings",
        "sessions",
        "transitions",
        "samples",
        "by_arrival",
        "collect_span",
        "session_span",
    ];

    async fn stop_merges(db: &TempDb) {
        for table in TRUSTED {
            let stop = format!("SYSTEM STOP MERGES {}.{table}", db.name());
            db.clickhouse().query(&stop).execute().await.unwrap();
        }
    }

    async fn parts(db: &TempDb) -> Vec<(String, String)> {
        db.clickhouse()
            .query(
                "SELECT table, name FROM system.parts WHERE database = currentDatabase() AND active \
                 AND has(?, table) ORDER BY table, name",
            )
            .bind(TRUSTED.as_slice())
            .fetch_all()
            .await
            .unwrap()
    }

    /// What is left of `parts` on a disk that refused them, once the page cache lets them go: nothing.
    async fn lose(db: &TempDb, parts: &[(String, String)]) {
        for (table, part) in parts {
            let sql = format!("ALTER TABLE {table} DROP PART '{part}'");
            db.clickhouse().query(&sql).execute().await.unwrap();
        }
    }

    /// `rows` of the tables of `TRUSTED`.
    async fn trusted(db: &TempDb) -> Vec<(&'static str, Vec<u8>)> {
        let mut rows = rows(db).await;
        rows.retain(|(table, _)| TRUSTED.contains(table));
        rows
    }

    // Property: a process that ends between a failed call and the next good one, by a stop or by a kill in the middle of
    // the call, leaves an epoch of history that ClickHouse still shows and that the disk does not have. The next start on
    // the same boot writes each row again that it takes for stored. In the first call these are the bodies and the
    // removals: with the parts of before gone they are all there, with their arrivals and sightings, and history asks their
    // window again. After the second one the samples and the sessions are too, and the window is covered. The repeated bodies are
    // counted for the compaction. Source of truth: the rows before the start, and the parts that this test takes away.
    #[tokio::test]
    async fn a_start_writes_again_what_a_failed_sync_lost() {
        for (call, killed) in [(1, false), (1, true), (2, false), (2, true)] {
            let case = format!("call {call}, killed {killed}");
            let (db, disk, relays) = setup().await;
            stop_merges(&db).await;
            let events = synthetic(20);
            let mut epoch = whole(&events, &relays, 1_000);
            let mut bulk = db.writers().await.bulk;
            for _ in 1..call {
                disk.answers(Ok(()));
            }
            if killed {
                let commit = tokio::spawn(async move {
                    let _ = testkit::commit(&mut bulk, &mut epoch).await;
                });
                disk.call(call).await;
                commit.abort();
                assert!(commit.await.unwrap_err().is_cancelled());
                disk.answers(Err("a test disk that fails"));
            } else {
                disk.answers(Err("a test disk that fails"));
                let failed = testkit::commit(&mut bulk, &mut epoch).await;
                assert!(matches!(failed, Err(Error::DiskSync { .. })), "{failed:?}");
                drop(bulk);
            }
            let (before, lost) = (trusted(&db).await, parts(&db).await);
            let arrivals = "SELECT DISTINCT epoch FROM by_arrival";
            let number = ch_count(&db, arrivals).await;

            for _ in 0..8 {
                disk.answers(Ok(()));
            }
            let mut next = db.writers().await.live;
            let done = next.complete_journal().await.unwrap();
            assert_eq!((done.len(), done[0].not_found), (1, 0), "{case}");
            assert_eq!(next.close_open_sessions().await.unwrap(), 0);
            lose(&db, &lost).await;
            let now = trusted(&db).await;
            for (table, then) in &before {
                let has = |rows: &[(&str, Vec<u8>)]| {
                    let of = rows.iter().find(|(t, _)| t == table).unwrap();
                    of.1.clone()
                };
                // The first call stands before every row that speaks for a body or a removal.
                let first = ["relays", "hosts", "events", "by_arrival", "transitions"];
                let is_later = call == 1 && !first.contains(table);
                assert_eq!(then.is_empty(), is_later, "{case}: {table}");
                if !is_later {
                    assert_eq!(has(&now), *then, "{case}: {table}");
                }
            }
            let covered = usize::from(call == 2);
            let taken = taken_for_stored(&db, &events, relays[0]).await;
            assert_eq!(taken, (20, covered), "{case}");
            assert_eq!(ch_count(&db, arrivals).await, number, "{case}");
            let repeats = "SELECT sum(rows)::bigint FROM repeats WHERE tbl = 'events'";
            assert_eq!(pg_count(&db, repeats).await, 20, "{case}");
        }
    }

    // Property: each start writes the rows of `sessions` and `transitions` that no merge has taken once more, however many
    // copies are there, so the rows never double; a merge ends that, and the starts after it write nothing and make no
    // call. Source of truth: the parts and the rows of the two tables after each start.
    #[tokio::test]
    async fn a_merge_ends_the_copies_of_a_start() {
        let (db, disk, relays) = setup().await;
        stop_merges(&db).await;
        let Lanes { mut live, mut bulk } = db.writers().await;
        disk.takes_an_epoch();
        let mut epoch = whole(&synthetic(10), &relays, 1_000);
        testkit::commit(&mut bulk, &mut epoch).await.unwrap();
        let counts = async || {
            let mut counts = Vec::new();
            for table in ["sessions", "transitions"] {
                let of = parts(&db).await.iter().filter(|(t, _)| t == table).count();
                let rows = format!("SELECT count() FROM {table}");
                counts.push((of, ch_count(&db, &rows).await));
            }
            counts
        };
        assert_eq!(counts().await, [(1, 2), (1, 1)]);
        disk.answers(Err("a test disk that fails"));
        let failed = live.complete_journal().await;
        assert!(matches!(failed, Err(Error::DiskSync { .. })), "{failed:?}");
        assert_eq!(counts().await, [(2, 4), (2, 2)]);
        for start in 3..8 {
            disk.answers(Ok(()));
            live.complete_journal().await.unwrap();
            let parts = usize::try_from(start).unwrap();
            assert_eq!(counts().await, [(parts, 2 * start), (parts, start)]);
        }

        for table in ["sessions", "transitions"] {
            let sql = format!("SYSTEM START MERGES {}.{table}", db.name());
            db.clickhouse().query(&sql).execute().await.unwrap();
            let sql = format!("OPTIMIZE TABLE {table} FINAL");
            db.clickhouse().query(&sql).execute().await.unwrap();
        }
        let calls = disk.calls();
        for _ in 0..20 {
            live.complete_journal().await.unwrap();
            assert_eq!(counts().await, [(1, 2), (1, 1)]);
        }
        assert_eq!(disk.calls(), calls);
    }

    /// Longer than the longest wait between two looks for damaged parts, in seconds.
    const HOUR: u64 = 3_600;

    /// The parts that a tick of `maintain` takes out, `s` seconds after the first one of the test.
    async fn tick(db: &TempDb, s: u64) -> Vec<String> {
        let now = std::time::UNIX_EPOCH + Duration::from_secs(1_800_000_000 + s);
        let boot = repair::boot_id().unwrap();
        let done = repair::run(db.store(), &boot, None, now).await.unwrap();
        done.took
    }

    // Property: after a look that took nothing `maintain` looks again 10 s later at the earliest, whatever errors come
    // meanwhile, and takes the part that broke in the wait then; a look that took a part is followed by no wait. Source of
    // truth: docs/spec/data.md#unclean-stop, the bytes that this test overwrites, the times that it gives.
    #[tokio::test]
    async fn a_look_that_took_nothing_waits_before_the_next() {
        let (db, disk, relays) = setup().await;
        stop_merges(&db).await;
        assert_eq!(tick(&db, 0).await, [""; 0]);
        disk.takes_an_epoch();
        let mut epoch = whole(&synthetic(20), &relays, 1_000);
        testkit::commit(&mut db.writers().await.bulk, &mut epoch)
            .await
            .unwrap();

        // A wrong statement of a person gives such an error too.
        let ch = db.clickhouse();
        let wrong = ch.query("SELECT toUInt8('')").execute().await;
        wrong.unwrap_err();
        assert_eq!(tick(&db, HOUR).await, [""; 0]);
        for (table, in_the_wait) in [("by_arrival", true), ("id_index", false)] {
            let part = damage(&db, table, CODEC).await;
            let read = format!("SELECT * FROM {table} FORMAT Null");
            let took = loop {
                // An error in the same second as the last one that a tick read is not new.
                ch.query(&read).execute().await.unwrap_err();
                if in_the_wait {
                    assert_eq!(tick(&db, HOUR + 9).await, [""; 0]);
                }
                let took = tick(&db, HOUR + 10).await;
                if !took.is_empty() {
                    break took;
                }
            };
            assert_eq!(took, [format!("{table}/{part}")]);
        }
    }

    // Property: a part of an insert that ClickHouse can no longer read, as a page that the disk refused is out of the
    // cache, ends each start of collect; `maintain` takes it out of its table at a tick, names it and counts it as lost,
    // and the next start goes on: the bodies of the epoch are not found, so nothing of it is acknowledged and the relay
    // is asked again. It does so also when ClickHouse keeps an error with no name of a file, and takes every such part
    // at once, not only that of the error. A damaged part that a merge made was on the disk: it stays for a person.
    // Source of truth: the bytes that this test overwrites, and `system.parts`.
    #[tokio::test]
    async fn a_damaged_part_holds_no_start_for_ever() {
        let (db, disk, relays) = setup().await;
        stop_merges(&db).await;
        let mut hours = 0..;
        let mut later = async || tick(&db, HOUR * hours.next().unwrap()).await;
        later().await;
        let events = synthetic(20);
        let mut epoch = whole(&events, &relays, 1_000);
        let mut bulk = db.writers().await.bulk;
        disk.answers(Err("a test disk that fails"));
        testkit::commit(&mut bulk, &mut epoch).await.unwrap_err();
        drop(bulk);
        let arrivals = damage(&db, "by_arrival", CODEC).await;
        let part = damage(&db, "events", SIZE).await;

        for _ in 0..8 {
            disk.answers(Ok(()));
        }
        let took = loop {
            // Another test of this server can make a newer error of the same name in between.
            let start = db.writers().await.live.complete_journal().await;
            let told = start.unwrap_err().to_string();
            assert!(told.contains("Too large size_compressed"), "{told}");
            let took = later().await;
            if !took.is_empty() {
                break took;
            }
        };
        assert_eq!(
            took,
            [format!("by_arrival/{arrivals}"), format!("events/{part}")]
        );
        assert_eq!(broken_parts(db.store()).await.unwrap(), 1);
        let done = db.writers().await.live.complete_journal().await.unwrap();
        assert_eq!((done.len(), done[0].not_found), (1, 20));
        assert_eq!(pg_count(&db, BATCHES).await, 0);
        assert_eq!(later().await, [""; 0]);
        assert_eq!(broken_parts(db.store()).await.unwrap(), 1);

        let mut again = walk(0, &events, &relays, 2_000);
        testkit::commit(&mut db.writers().await.bulk, &mut again)
            .await
            .unwrap();
        assert_eq!(ch_count(&db, "SELECT count() FROM events").await, 20);

        let start = format!("SYSTEM START MERGES {}.sessions", db.name());
        db.clickhouse().query(&start).execute().await.unwrap();
        let merge = "OPTIMIZE TABLE sessions FINAL";
        db.clickhouse().query(merge).execute().await.unwrap();
        damage(&db, "sessions", CODEC).await;
        for _ in 0..3 {
            let read = "SELECT * FROM sessions FORMAT Null";
            db.clickhouse().query(read).execute().await.unwrap_err();
            assert_eq!(later().await, [""; 0]);
        }
    }

    /// A block of a column begins with 16 bytes of checksum, 1 of codec and 4 of size. A codec that does not exist, or a size
    /// that is too large: ClickHouse keeps the name of the file in its error for the first, and not for the second.
    const CODEC: (u8, &str) = (0, r"\0\0\0\0\0\0\0\0\0\0\0\0\0\0\0\0\0\0\0\0\0");
    const SIZE: (u8, &str) = (17, r"\377\377\377\343");

    /// Writes `bytes` over the columns of the one part of `table`, from the byte `at` on; returns its name.
    async fn damage(db: &TempDb, table: &str, (at, bytes): (u8, &str)) -> String {
        let (host, name, path): (String, String, String) = db
            .clickhouse()
            .query(
                "SELECT hostName(), name, path FROM system.parts \
                 WHERE database = currentDatabase() AND table = ? AND active",
            )
            .bind(table)
            .fetch_one()
            .await
            .unwrap();
        let write = format!(
            "for f in {path}*.bin; do printf '{bytes}' | dd of=\"$f\" bs=1 seek={at} conv=notrunc 2>/dev/null; done"
        );
        let done = std::process::Command::new("docker")
            .args(["exec", &host, "sh", "-c", &write])
            .status()
            .unwrap();
        assert!(done.success(), "docker exec {host}");
        name
    }

    // Property: after a failed call live sends its unsynced epochs again before its next one, also when a good call came
    // between, as that one says nothing of the pages that the kernel dropped; and only a call after that frees them.
    // Source of truth: the raw copies of an event in ClickHouse, and `live_journal`.
    #[tokio::test]
    async fn a_failed_sync_sends_live_again() {
        let (db, disk, relays) = setup().await;
        let events = synthetic(60);
        let Lanes { mut live, mut bulk } = db.writers().await;
        let mut first = walk(0, &events[..10], &relays, 1_000);
        testkit::commit(&mut live, &mut first).await.unwrap();

        disk.answers(Err("a test disk that fails"));
        let mut of_history = walk(0, &events[10..20], &relays, 2_000);
        let failed = testkit::commit(&mut bulk, &mut of_history).await;
        assert!(matches!(failed, Err(Error::DiskSync { .. })), "{failed:?}");
        disk.takes_an_epoch();
        testkit::commit(&mut bulk, &mut of_history).await.unwrap();
        assert_eq!(
            (sent(&db, &events[0]).await, sent(&db, &events[10]).await),
            (1, 2)
        );

        let mut second = walk(0, &events[20..30], &relays, 3_000);
        testkit::commit(&mut live, &mut second).await.unwrap();
        assert_eq!(
            (sent(&db, &events[0]).await, sent(&db, &events[20]).await),
            (2, 1)
        );
        assert_eq!(pg_count(&db, EPOCHS).await, 2);
        assert_eq!(pg_count(&db, "SELECT count(*) FROM open_epoch").await, 0);

        disk.takes_an_epoch();
        let mut of_history = walk(0, &events[30..40], &relays, 4_000);
        testkit::commit(&mut bulk, &mut of_history).await.unwrap();
        let mut third = walk(0, &events[40..50], &relays, 5_000);
        testkit::commit(&mut live, &mut third).await.unwrap();
        assert_eq!(sent(&db, &events[0]).await, 2);
        assert_eq!(pg_count(&db, EPOCHS).await, 1);
    }

    // Property: an epoch that a call has covered is never asked of the journal again: its rows go with an epoch
    // transaction whose answer is lost, then a call fails, and live goes on; the epoch after it, which no call had
    // covered, is sent again. Source of truth: the raw copies of an event in ClickHouse, `live_journal` and `batch`.
    #[tokio::test]
    async fn a_lost_answer_before_a_failed_sync() {
        let (db, disk, relays) = setup().await;
        let events = synthetic(60);
        let Lanes { mut live, mut bulk } = db.writers().await;
        let mut covered = walk(0, &events[..10], &relays, 1_000);
        testkit::commit(&mut live, &mut covered).await.unwrap();
        disk.takes_an_epoch();
        let mut of_history = walk(0, &events[10..20], &relays, 2_000);
        testkit::commit(&mut bulk, &mut of_history).await.unwrap();

        let hold = "CREATE FUNCTION hold_commit() RETURNS trigger LANGUAGE plpgsql AS \
                    $$BEGIN PERFORM pg_advisory_xact_lock(7); RETURN NULL; END$$; \
                    CREATE CONSTRAINT TRIGGER hold_commit AFTER INSERT ON batch DEFERRABLE INITIALLY DEFERRED \
                    FOR EACH ROW EXECUTE FUNCTION hold_commit(); SELECT pg_advisory_lock(7)";
        db.postgres().batch_execute(hold).await.unwrap();
        let mut second = walk(0, &events[20..30], &relays, 3_000);
        tokio::select! {
            r = testkit::commit(&mut live, &mut second) => panic!("the held transaction answered: {r:?}"),
            _ = waiting(&db) => {}
        }
        let free = "SELECT pg_advisory_unlock(7)";
        db.postgres().batch_execute(free).await.unwrap();

        disk.answers(Err("a test disk that fails"));
        let mut of_history = walk(0, &events[30..40], &relays, 4_000);
        let failed = testkit::commit(&mut bulk, &mut of_history).await;
        assert!(matches!(failed, Err(Error::DiskSync { .. })), "{failed:?}");
        disk.takes_an_epoch();
        testkit::commit(&mut bulk, &mut of_history).await.unwrap();

        live.commit(&second).await.unwrap();
        let mut third = walk(0, &events[40..50], &relays, 5_000);
        testkit::commit(&mut live, &mut third).await.unwrap();
        assert_eq!(
            (sent(&db, &events[0]).await, sent(&db, &events[20]).await),
            (1, 2)
        );
        assert_eq!(pg_count(&db, EPOCHS).await, 2);
        assert_eq!(pg_count(&db, BATCHES).await, 5);
    }

    // Property: while a journal of collect holds an epoch, an id of it that `id_index` lacks is answered "index incomplete",
    // never "not found", with no open number too: a power cut took the row of an acknowledged epoch of live, and maintain
    // freed the number of an epoch of history that a collect left before its locators. An import took later numbers. After
    // the next start each id is found, and one that nobody sent is not. Source of truth: the events of this test.
    #[tokio::test]
    async fn a_miss_in_an_epoch_of_a_journal_is_index_incomplete() {
        let (db, disk, relays) = setup().await;
        canon_loader(&db).await;
        let events = synthetic(21);
        let answer = async |e: &Event| {
            let got = lookup::event(db.store(), &Input::Event(e.id), None, SEAL_MS).await;
            got.map(|_| ())
        };
        let Lanes { mut live, mut bulk } = db.writers().await;
        let mut of_live = walk(0, &events[..10], &relays, 1_000);
        testkit::commit(&mut live, &mut of_live).await.unwrap();
        refuse(&db, "id_index").await;
        disk.answers(Ok(()));
        let mut of_history = walk(0, &events[10..20], &relays, 2_000);
        assert!(testkit::commit(&mut bulk, &mut of_history).await.is_err());
        drop((live, bulk));
        allow(&db, "id_index").await;
        let cut = "TRUNCATE TABLE id_index";
        db.clickhouse().query(cut).execute().await.unwrap();
        // The session of the writer that was dropped ends a moment later.
        let freed = loop {
            let freed = db.store().free_stopped_writers(UNIX_EPOCH).await.unwrap();
            if !freed.is_empty() {
                break freed;
            }
        };
        assert!(matches!(freed[..], [(_, Ok(1))]), "{freed:?}");
        let later = format!(
            "INSERT INTO batch (epoch, writer, w, ins, rows, chain_ms) \
             VALUES ({SEAL_MS} + 60000, 'import:1', now(), 20796, 1, 1)"
        );
        db.postgres().batch_execute(&later).await.unwrap();

        for e in [&events[0], &events[10]] {
            let got = answer(e).await;
            assert!(
                matches!(&got, Err(LookupError::IndexIncomplete(gap)) if gap.progress.is_none()),
                "{got:?}"
            );
        }
        for _ in 0..4 {
            disk.takes_an_epoch();
        }
        let Lanes { mut live, bulk: _ } = db.writers().await;
        assert_eq!(live.complete_journal().await.unwrap().len(), 2);
        for e in [&events[0], &events[10]] {
            let got = answer(e).await;
            assert!(got.is_ok(), "{got:?}");
        }
        let got = answer(&events[20]).await;
        assert!(matches!(got, Err(LookupError::NotFound)), "{got:?}");
    }

    // Property: the epochs of a journal that a run with the call left are sent again, and the journal is empty, also by a
    // start that has no call: the data moved to a disk that no folder is on. Source of truth: the rows before the cut,
    // and `live_journal`.
    #[tokio::test]
    async fn a_start_with_no_call_empties_the_journal() {
        let mut db = TempDb::new().await;
        db.sync_with(|| panic!("no epoch waits for a call"));
        let relays = relays(&db, 2).await;
        let events = synthetic(40);
        let mut w = db.writer().await;
        for (i, part) in events.chunks(20).enumerate() {
            let mut epoch = whole(part, &relays, 1_000 + 10 * u64::try_from(i).unwrap());
            testkit::commit(&mut w, &mut epoch).await.unwrap();
        }
        let before = rows(&db).await;
        assert_eq!(pg_count(&db, EPOCHS).await, 2);
        drop(w);
        cut(&db).await;

        db.sync_each_insert().await.unwrap();
        let mut w = db.writer().await;
        assert_eq!(w.complete_journal().await.unwrap().len(), 2);
        assert_eq!(pg_count(&db, EPOCHS).await, 0);
        for (table, now) in rows(&db).await {
            let then = &before.iter().find(|(t, _)| *t == table).unwrap().1;
            assert!(now == *then, "{table}");
        }
        let mut next = walk(0, &synthetic_at(5, 1_700_000_000), &relays, 3_000);
        testkit::commit(&mut w, &mut next).await.unwrap();
        assert_eq!(pg_count(&db, EPOCHS).await, 0);
        assert_eq!(pg_count(&db, BATCHES).await, 3);
    }

    // Property: a process that has no call acknowledges nothing from the moment that `migrate` turned the synced inserts
    // off beside it: a lane of collect ends and does not start again without a call; one with a call goes on. Source of
    // truth: `batch` and the settings of the tables.
    #[tokio::test]
    async fn no_epoch_without_a_sync_of_either_form() {
        let mut db = TempDb::new().await;
        let relays = relays(&db, 2).await;
        let events = synthetic(60);
        db.sync_each_insert().await.unwrap();
        let Lanes { mut live, mut bulk } = db.writers().await;
        for (w, part) in [(&mut live, &events[..10]), (&mut bulk, &events[10..20])] {
            let mut epoch = walk(0, part, &relays, 1_000);
            testkit::commit(w, &mut epoch).await.unwrap();
        }

        db.sync_with(|| Ok(()));
        disk_sync::set_form(db.store()).await.unwrap();
        let mut of_history = walk(0, &events[20..30], &relays, 2_000);
        let refused = testkit::commit(&mut bulk, &mut of_history).await;
        assert!(
            matches!(refused, Err(Error::NotSynced { .. })),
            "{refused:?}"
        );

        let (tx, rx) = tokio::sync::mpsc::channel(16);
        let (acks, ack) = tokio::sync::watch::channel(None);
        let a = copy(&events[30], relays[0], 1_796_860_000_000);
        let permit = Pool::new(1, 0, 0).try_take(PoolKind::Live, 1).unwrap();
        tx.send(Item::Copy(a, Seen::New, permit)).await.unwrap();
        drop(tx);
        let ended = testkit::one_lane(rx, live, acks).await;
        assert!(matches!(ended, Err(Error::NotSynced { .. })));
        assert!(ack.borrow().is_none());
        assert_eq!(pg_count(&db, BATCHES).await, 2);

        let again = db.sync_each_insert().await;
        assert!(matches!(again, Err(Error::NotSynced { .. })), "{again:?}");
        let mut with_call = db.writers().await.bulk;
        testkit::commit(
            &mut with_call,
            &mut walk(0, &events[40..50], &relays, 3_000),
        )
        .await
        .unwrap();
        assert_eq!(pg_count(&db, BATCHES).await, 3);
    }

    // Property: at the bound of the journal the next epoch of live waits for a call, and goes on after it. Source of
    // truth: the calls counted here, and `batch`.
    #[tokio::test]
    async fn a_full_journal_makes_live_wait() {
        let (db, disk, relays) = setup().await;
        let events = synthetic(20);
        let mut w = testkit::keep_at_most(db.writer().await, 0);
        let mut first = walk(0, &events[..10], &relays, 1_000);
        testkit::commit(&mut w, &mut first).await.unwrap();
        assert_eq!(disk.calls(), 0);

        let mut second = walk(0, &events[10..], &relays, 2_000);
        let commit = tokio::spawn(async move {
            testkit::commit(&mut w, &mut second).await.unwrap();
        });
        while disk.calls() == 0 {
            tokio::task::yield_now().await;
        }
        assert_eq!(pg_count(&db, BATCHES).await, 1);
        disk.answers(Ok(()));
        commit.await.unwrap();
        assert_eq!(pg_count(&db, BATCHES).await, 2);
        assert_eq!(pg_count(&db, EPOCHS).await, 1);
    }

    // Property: `migrate` refuses while the journal of live holds an epoch that this build cannot read, by its number and
    // the way back; not one that it can read, nor one that a running collect frees between the list and its read, nor an
    // empty database. Source of truth: an epoch that the writer of this build left there, a view that shows one more epoch
    // to the first question alone, and a row of other bytes.
    #[tokio::test]
    async fn an_epoch_of_another_version_stops_migrate() {
        let empty = TempDb::unmigrated().await;
        whole_journal(empty.store()).await.unwrap();
        let (db, _disk, relays) = setup().await;
        let mut epoch = walk(0, &synthetic(5), &relays, 1_000);
        testkit::commit(&mut db.writer().await, &mut epoch)
            .await
            .unwrap();
        assert_eq!(pg_count(&db, EPOCHS).await, 1);
        whole_journal(db.store()).await.unwrap();
        let freed = "ALTER TABLE live_journal RENAME TO kept; CREATE SEQUENCE asked; CREATE VIEW live_journal AS \
                     SELECT epoch, part, parts, ins, acked, whole FROM kept UNION ALL \
                     SELECT 6, 0, 1, 20796, true, 'x'::bytea WHERE nextval('asked') = 1";
        db.postgres().batch_execute(freed).await.unwrap();
        whole_journal(db.store()).await.unwrap();
        assert!(pg_count(&db, "SELECT last_value FROM asked").await > 1);
        let other = "INSERT INTO kept (epoch, part, parts, ins, acked, whole) VALUES (7, 0, 1, 20796, true, 'x')";
        db.postgres().batch_execute(other).await.unwrap();
        match whole_journal(db.store()).await.unwrap_err() {
            Error::MigrateRefused { reason, fix } => {
                assert!(reason.contains("epoch 7 "), "{reason}");
                assert!(fix.contains("compose.yaml.<version>"), "{fix}");
            }
            e => panic!("{e}"),
        }
    }

    // Property: a lane whose rows are all acknowledged ends its acks before it waits for the disk, so a stop that gives up
    // on a disk that hangs knows that no row is left. Source of truth: the ack of the one epoch, the end of the acks, and
    // the call that has no answer.
    #[tokio::test]
    async fn the_acks_end_before_the_last_sync() {
        let (db, disk, relays) = setup().await;
        let (tx, rx) = tokio::sync::mpsc::channel(16);
        let (acks, mut ack) = tokio::sync::watch::channel(None);
        let chain = tokio::spawn(testkit::one_lane(rx, db.writer().await, acks));
        let a = copy(&synthetic(1)[0], relays[0], 1_796_860_000_000);
        let permit = Pool::new(1, 0, 0).try_take(PoolKind::Live, 1).unwrap();
        tx.send(Item::Copy(a, Seen::New, permit)).await.unwrap();
        drop(tx);
        ack.changed().await.unwrap();
        assert!(ack.borrow_and_update().is_some());
        ack.changed().await.unwrap_err();
        assert!(!chain.is_finished());
        disk.answers(Ok(()));
        chain.await.unwrap().unwrap();
    }

    // Property: a clean end of the chain waits for a call, and leaves no epoch in the journal; a failed one sends the
    // epochs again first. Source of truth: `live_journal`, the clean-stop mark and the calls counted here.
    #[tokio::test]
    async fn a_clean_end_leaves_no_epoch_of_live() {
        let (db, disk, relays) = setup().await;
        disk.answers(Err("a test disk that fails"));
        disk.answers(Ok(()));
        let (tx, rx) = tokio::sync::mpsc::channel(16);
        let (acks, ack) = tokio::sync::watch::channel(None);
        let chain = tokio::spawn(testkit::one_lane(rx, db.writer().await, acks));
        let event = &synthetic(1)[0];
        let a = copy(event, relays[0], 1_796_860_000_000);
        let permit = Pool::new(1, 0, 0).try_take(PoolKind::Live, 1).unwrap();
        tx.send(Item::Copy(a, Seen::New, permit)).await.unwrap();
        drop(tx);
        chain.await.unwrap().unwrap();
        assert!(ack.borrow().is_some());
        assert_eq!((disk.calls(), sent(&db, event).await), (2, 2));
        assert_eq!(pg_count(&db, EPOCHS).await, 0);
        assert!(db.store().collect_clean().await.unwrap());
    }

    // Property: the call of an epoch of history fails and its process ends; later ClickHouse can no longer read the part of
    // its bodies, and `maintain` takes it out. The start that follows leaves nothing that says that the relay gave them:
    // no window is covered and no id is known, so history asks again and a copy of another relay is stored. Source of
    // truth: the coverage and the known read, those that history itself asks.
    #[tokio::test]
    async fn bodies_of_a_damaged_part_are_asked_again() {
        let (db, disk, relays) = setup().await;
        stop_merges(&db).await;
        let mut hours = 0..;
        let mut later = async || tick(&db, HOUR * hours.next().unwrap()).await;
        later().await;
        let events = synthetic(20);
        let mut epoch = whole(&events, &relays, 1_000);
        let mut bulk = db.writers().await.bulk;
        disk.answers(Err("a test disk that fails"));
        testkit::commit(&mut bulk, &mut epoch).await.unwrap_err();
        drop(bulk);
        damage(&db, "events", SIZE).await;
        for _ in 0..8 {
            disk.answers(Ok(()));
        }
        loop {
            let start = db.writers().await.live.complete_journal().await;
            assert!(matches!(start, Err(Error::ClickHouse { .. })), "{start:?}");
            if !later().await.is_empty() {
                break;
            }
        }
        let mut next = db.writers().await.live;
        next.complete_journal().await.unwrap();
        next.close_open_sessions().await.unwrap();
        assert_eq!(taken_for_stored(&db, &events, relays[0]).await, (0, 0));
    }

    // Property: a power cut in the middle of the call of history. The kernel writes the files in its own order, so the small
    // parts of the epoch can be on the disk and those of its bodies not. The start that follows takes no window of that
    // epoch for covered and none of its ids for known. Source of truth: the coverage and the known read, those that
    // history itself asks.
    #[tokio::test]
    async fn bodies_that_a_cut_in_the_call_took_are_asked_again() {
        let of_bodies = [
            "events",
            "by_arrival",
            "id_index",
            "tags",
            "by_time",
            "by_author",
        ];
        for sightings_too in [false, true] {
            let (db, disk, relays) = setup().await;
            let events = synthetic(20);
            let mut epoch = whole(&events, &relays, 1_000);
            let mut bulk = db.writers().await.bulk;
            let commit = tokio::spawn(async move {
                let _ = testkit::commit(&mut bulk, &mut epoch).await;
            });
            disk.call(1).await;
            commit.abort();
            assert!(commit.await.unwrap_err().is_cancelled());
            disk.answers(Err("the machine is off"));
            let lost = of_bodies
                .iter()
                .chain(sightings_too.then_some(&"sightings"));
            for table in lost {
                let sql = format!("TRUNCATE TABLE {table}");
                db.clickhouse().query(&sql).execute().await.unwrap();
            }
            for _ in 0..8 {
                disk.answers(Ok(()));
            }
            let mut next = db.writers().await.live;
            next.complete_journal().await.unwrap();
            next.close_open_sessions().await.unwrap();
            let taken = taken_for_stored(&db, &events, relays[0]).await;
            assert_eq!(taken, (0, 0), "{sightings_too}");
        }
    }

    // Property: the start that ends a cut epoch keeps the same order: at its call no sighting stands for a body that this
    // call covers, so a power cut in it leaves no known id without a body. Source of truth: `sightings` at the call of the
    // start and after it, by SQL.
    #[tokio::test]
    async fn a_start_writes_no_sighting_before_its_bodies_are_on_the_disk() {
        let (db, disk, relays) = setup().await;
        stop_merges(&db).await;
        let events = synthetic(20);
        let mut epoch = whole(&events, &relays, 1_000);
        let mut bulk = db.writers().await.bulk;
        disk.answers(Err("a test disk that fails"));
        testkit::commit(&mut bulk, &mut epoch).await.unwrap_err();
        drop(bulk);
        let sightings = "SELECT count() FROM sightings FINAL";
        assert_eq!(ch_count(&db, sightings).await, 0);
        // The removals of the epoch, then its bodies.
        disk.answers(Ok(()));
        let mut next = db.writers().await.live;
        let calls = disk.calls();
        let start = tokio::spawn(async move { next.complete_journal().await.map(|_| ()) });
        while disk.calls() < calls + 2 {
            assert!(!start.is_finished());
            tokio::task::yield_now().await;
        }
        assert_eq!(ch_count(&db, "SELECT count() FROM events").await, 40);
        assert_eq!(ch_count(&db, sightings).await, 0);
        disk.answers(Ok(()));
        disk.answers(Ok(()));
        start.await.unwrap().unwrap();
        assert_eq!(ch_count(&db, sightings).await, 40);
    }

    // Property: at the first call of an epoch of history no row stands that speaks for a body or a removal, and every body,
    // arrival and removal does. So a power cut in the second call, which takes all that came after the first, leaves each
    // of them, and the window of the session is asked again: no journal has a removal. Source of truth: the rows at the
    // first call, by SQL, and the coverage.
    #[tokio::test]
    async fn a_session_speaks_only_for_what_is_on_the_disk() {
        let (db, disk, relays) = setup().await;
        stop_merges(&db).await;
        let events = synthetic(20);
        let mut epoch = whole(&events, &relays, 1_000);
        let mut bulk = db.writers().await.bulk;
        let commit = tokio::spawn(async move {
            let _ = testkit::commit(&mut bulk, &mut epoch).await;
        });
        disk.call(1).await;
        let counts = async |tables: &[&str]| {
            let mut counts = Vec::new();
            for table in tables {
                counts.push(ch_count(&db, &format!("SELECT count() FROM {table}")).await);
            }
            counts
        };
        let data = ["events", "by_arrival", "transitions", "relays"];
        assert_eq!(counts(&data).await, [20, 20, 1, 2]);
        let speak = ["sightings", "sessions", "samples", "id_index", "by_time"];
        assert_eq!(counts(&speak).await, [0; 5]);
        let on_the_disk = parts(&db).await;
        disk.answers(Ok(()));
        disk.call(2).await;
        assert!(counts(&speak).await.iter().all(|&n| n > 0));
        commit.abort();
        assert!(commit.await.unwrap_err().is_cancelled());
        disk.answers(Err("the machine is off"));
        let mut lost = parts(&db).await;
        lost.retain(|part| !on_the_disk.contains(part));
        lose(&db, &lost).await;

        for _ in 0..8 {
            disk.answers(Ok(()));
        }
        let mut next = db.writers().await.live;
        next.complete_journal().await.unwrap();
        next.close_open_sessions().await.unwrap();
        let removals = "SELECT count() FROM transitions FINAL";
        assert_eq!(ch_count(&db, removals).await, 1);
        let taken = taken_for_stored(&db, &events, relays[0]).await;
        assert_eq!(taken, (20, 0));
    }

    // Property: ClickHouse gives the block numbers of the highest parts again once these are gone and it has started again
    // (here DETACH and ATTACH, which count from the parts that are left, as a start does). An epoch that gets such a
    // number, after `prune --before` took the month of the last parts away, and whose call failed, still goes in again at
    // the start that follows. Source of truth: the parts of the table before and after it.
    #[tokio::test]
    async fn rows_with_the_number_of_a_dropped_part_are_in_doubt() {
        use bigbrotr_store::ops::prune::{self, History, Month};
        let (mut db, disk, relays) = setup().await;
        db.make_views().await;
        let ch = db.clickhouse().clone();
        let run = async |sql: &str| ch.query(sql).execute().await.unwrap();
        run(
            "ALTER TABLE transitions MODIFY SETTING old_parts_lifetime = 1, cleanup_delay_period = 1, \
             cleanup_delay_period_random_add = 0, cleanup_thread_preferred_points_per_iteration = 0",
        )
        .await;
        stop_merges(&db).await;
        for _ in 0..40 {
            disk.answers(Ok(()));
        }
        let events = synthetic(40);
        for (part, session) in events[..30].chunks(10).zip([1_000, 1_010, 1_020]) {
            let mut epoch = whole(part, &relays, session);
            let mut bulk = db.writers().await.bulk;
            testkit::commit(&mut bulk, &mut epoch).await.unwrap();
        }
        let mut live = db.writers().await.live;
        live.complete_journal().await.unwrap();
        live.close_open_sessions().await.unwrap();
        drop(live);

        let month = Month::parse("2023-12").unwrap();
        prune::before(db.store(), month, History::LiveOnly, Some("2023-12"), false)
            .await
            .unwrap();
        let left = "SELECT count() FROM system.parts WHERE database = currentDatabase() AND table = 'transitions'";
        while ch_count(&db, left).await > 0 {}
        run("DETACH TABLE transitions").await;
        run("ATTACH TABLE transitions").await;
        run(&format!("SYSTEM STOP MERGES {}.transitions", db.name())).await;

        db.sync_with(|| Err("a test disk that fails".to_owned()));
        let mut epoch = whole(&events[30..], &relays, 2_000);
        let mut bulk = db.writers().await.bulk;
        testkit::commit(&mut bulk, &mut epoch).await.unwrap_err();
        drop(bulk);
        let parts = "SELECT count() FROM system.parts WHERE database = currentDatabase() AND table = 'transitions' \
                     AND active AND rows > 0";
        assert_eq!(ch_count(&db, parts).await, 1);
        db.sync_with(|| Ok(()));
        db.writers().await.live.complete_journal().await.unwrap();
        let again = ch_count(&db, parts).await;
        assert_eq!(again, 2, "the removals go in again");
    }

    /// Of `events`, how many ids the known read takes for stored, and the number of windows of `relay` that history does
    /// not ask again.
    async fn taken_for_stored(db: &TempDb, events: &[Event], relay: RelayId) -> (usize, usize) {
        use bigbrotr_core::doc::Provenance;
        use bigbrotr_store::dedupe::{fallback::Key, known};
        let keys: Vec<Key> = events.iter().map(Key::of).collect();
        let known = known::stored(db.store(), Provenance::All, &keys).await;
        let coverage = db.store().coverage(std::time::SystemTime::now()).await;
        let covered = coverage.unwrap().of(relay, []).covered(None).len();
        (known.unwrap().len(), covered)
    }

    // Property: an epoch of live beside an open block of an import is acknowledged whatever number of its copies the record
    // has: their ids do not have to fit into one statement of ClickHouse (262,144 bytes). A body of the open block goes in
    // again, also the last one of them. Source of truth: the acknowledgement, and `by_arrival` by SQL, which gets no second
    // row of another stored body.
    #[tokio::test]
    async fn an_open_block_holds_no_live_epoch_of_many_stored_copies() {
        let (db, disk, relays) = setup().await;
        disk.takes_an_epoch();
        let events = synthetic(14_000);
        let mut stored = walk(0, &events, &relays, 1_000);
        let mut bulk = db.writers().await.bulk;
        testkit::commit(&mut bulk, &mut stored).await.unwrap();
        let open = "INSERT INTO open_epoch (epoch, writer) VALUES (1, 'import:1')";
        db.postgres().execute(open, &[]).await.unwrap();
        let theirs = "INSERT INTO by_arrival (epoch, id8, kind, created_at, pk4) \
                      SELECT 1, id8, kind, created_at, pk4 FROM by_arrival ORDER BY id8 LIMIT 7";
        db.clickhouse().query(theirs).execute().await.unwrap();
        let mut epoch = testkit::epoch(0);
        for e in &events {
            epoch.push(known_copy_at(e, relays[1], 1, Level::Full), Seen::Unsure);
        }
        let mut live = db.writers().await.live;
        testkit::commit(&mut live, &mut epoch).await.unwrap();
        let of_live =
            "SELECT count() FROM by_arrival WHERE epoch = (SELECT max(epoch) FROM by_arrival)";
        assert_eq!(ch_count(&db, of_live).await, 7);
        let all = "SELECT uniqExact(id8) FROM by_arrival";
        assert_eq!(ch_count(&db, all).await, 14_000);
    }
}
