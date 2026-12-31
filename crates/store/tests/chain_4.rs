//! The writer and the chain on the engines of compose.yaml (docs/spec/flow.md#epoch, docs/spec/data.md#write-chain).
//! The checks are SQL written here from the rules of docs/spec/data.md, never read from the writer.
//! One of the binaries `chain_1` to `chain_4` (#1586); their shared helpers are in `chain_common`.
#![allow(clippy::unwrap_used, clippy::panic)]

mod chain_common;
#[path = "../../replay/tests/common/rounds.rs"]
mod rounds;

use bigbrotr_core::session::Status;
use bigbrotr_core::{Access, Event, Level, RelayId};
use bigbrotr_replay::fixtures::synthetic;
use bigbrotr_store::dedupe::Seen;
use bigbrotr_store::testkit::{self, TempDb};
use bigbrotr_store::writer::{Change, Epoch, SessionMethod, SessionRow, Stream};
use sha2::{Digest, Sha256};

use chain_common::*;

mod chain {
    use std::collections::{BTreeMap, BTreeSet};
    use std::sync::Arc;
    use std::time::Duration;

    use bigbrotr_core::nip19::Input;
    use bigbrotr_core::{EventId, Kind};
    use bigbrotr_replay::fixtures::{keys, signed};
    use bigbrotr_store::chain::{COLD_QUOTA_MAX, Inputs, Item};
    use bigbrotr_store::dedupe::Recent;
    use bigbrotr_store::locator::Locator;
    use bigbrotr_store::lookup::{self, LookupError};
    use bigbrotr_store::ops::prune::{self, History, Month, Poorer};
    use bigbrotr_store::ops::{Hooks, LOCATORS};
    use bigbrotr_store::pg::rows::open_epoch::{self, BodyWriter};
    use bigbrotr_store::testkit::Manual;
    use bigbrotr_store::writer::{Cold, Lane, Writer};
    use proptest::prelude::*;
    use proptest::strategy::ValueTree;
    use proptest::test_runner::{Config, RngSeed, TestRunner};

    use super::*;

    /// One journal entry as docs/spec/data.md#postgresql lays out `epoch_journal.rows`: kind, pubkey, created_at, id,
    /// relay, method, first_seen (ms), the level at which the body arrives (0: it does not).
    type Journaled = (u16, [u8; 32], u64, [u8; 32], u32, i8, i64, i8);

    /// The rows of `epoch_journal`, read with SQL: epoch, ins, n, and the entries cut from the bytes here.
    async fn journal(db: &TempDb) -> Vec<(i64, i32, i32, Vec<Journaled>)> {
        let rows = db
            .postgres()
            .query(
                "SELECT epoch, ins, n, rows FROM epoch_journal ORDER BY epoch",
                &[],
            )
            .await
            .unwrap();
        rows.iter()
            .map(|r| {
                let bytes: Vec<u8> = r.get(3);
                assert_eq!(bytes.len() % 88, 0, "a row of {} bytes", bytes.len());
                let entries = bytes
                    .chunks(88)
                    .map(|b| {
                        (
                            u16::from_le_bytes(b[0..2].try_into().unwrap()),
                            b[2..34].try_into().unwrap(),
                            u64::from_le_bytes(b[34..42].try_into().unwrap()),
                            b[42..74].try_into().unwrap(),
                            u32::from_le_bytes(b[74..78].try_into().unwrap()),
                            i8::from_le_bytes(b[78..79].try_into().unwrap()),
                            i64::from_le_bytes(b[79..87].try_into().unwrap()),
                            i8::from_le_bytes(b[87..88].try_into().unwrap()),
                        )
                    })
                    .collect();
                (r.get(0), r.get(1), r.get(2), entries)
            })
            .collect()
    }

    /// The bytes of `entries` in the layout of docs/spec/data.md#postgresql, written here.
    fn journal_bytes(entries: &[Journaled]) -> Vec<u8> {
        let mut out = Vec::new();
        for (kind, pubkey, created_at, id, relay, method, first_seen, level) in entries {
            out.extend_from_slice(&kind.to_le_bytes());
            out.extend_from_slice(pubkey);
            out.extend_from_slice(&created_at.to_le_bytes());
            out.extend_from_slice(id);
            out.extend_from_slice(&relay.to_le_bytes());
            out.extend_from_slice(&method.to_le_bytes());
            out.extend_from_slice(&first_seen.to_le_bytes());
            out.extend_from_slice(&level.to_le_bytes());
        }
        out
    }

    /// A journal row of `epoch` with `entries`, written with SQL as a crash leaves it.
    async fn put_journal(db: &TempDb, epoch: i64, ins: i32, entries: &[Journaled]) {
        let n = i32::try_from(entries.len()).unwrap();
        db.postgres()
            .execute(
                "INSERT INTO epoch_journal (epoch, ins, n, rows) VALUES ($1, $2, $3, $4)",
                &[&epoch, &ins, &n, &journal_bytes(entries)],
            )
            .await
            .unwrap();
    }

    /// The sightings that `walk` gives `events` from `relays`: method `req` (2), received at its receive time, of new
    /// bodies at the level `full` (30).
    fn walked(events: &[Event], relays: &[RelayId]) -> BTreeSet<Journaled> {
        let mut out = BTreeSet::new();
        for (i, e) in events.iter().enumerate() {
            for (k, r) in relays.iter().enumerate() {
                let recv = 1_796_860_000_000 + i64::try_from(i * 10 + k).unwrap();
                out.insert((e.kind.0, e.pubkey.0, e.created_at, e.id.0, r.0, 2, recv, 30));
            }
        }
        out
    }

    /// A sighting row: created_at, id in hex, relay, method, src, first_seen (ms), ins, kind.
    type SightingOf = (u64, String, u32, i8, u16, i64, u16, u16);

    /// Every sighting after the merge.
    async fn sightings_final(db: &TempDb) -> Vec<SightingOf> {
        db.clickhouse()
            .query(
                "SELECT created_at, hex(id), relay, toInt8(method), src, toUnixTimestamp64Milli(first_seen), ins, \
                 kind FROM sightings FINAL ORDER BY ALL",
            )
            .fetch_all()
            .await
            .unwrap()
    }

    /// The sighting rows that `entries` give with the insert day `ins`, as docs/spec/collect.md#start-stop-crash
    /// (step 3.0) writes them: the journal's values, `src` 0, one row per key at its earliest `first_seen`.
    fn sighting_rows(entries: &[Journaled], ins: u16) -> Vec<SightingOf> {
        let mut first: BTreeMap<([u8; 32], u32, i8), Journaled> = BTreeMap::new();
        for e in entries {
            let old = first.entry((e.3, e.4, e.5)).or_insert(*e);
            old.6 = old.6.min(e.6);
        }
        let mut out: Vec<_> = first
            .values()
            .map(|(kind, _, created_at, id, relay, method, seen, _)| {
                (
                    *created_at,
                    hex::encode_upper(id),
                    *relay,
                    *method,
                    0,
                    *seen,
                    ins,
                    *kind,
                )
            })
            .collect();
        out.sort();
        out
    }

    // Property: with the writer held after its `events` step (INSERT on `sightings` refused), `epoch_journal` holds one
    // row of the epoch with one entry per sighting whose id has a body row in the epoch: the `events` key of the body,
    // relay, method, first_seen, the level of the body, and the epoch's `ins`; a sighting of an id stored by an earlier
    // epoch is not in it. A second try of the same epoch leaves the same one row. After the transaction no row is left,
    // and none after the epoch is sent again after its ack. An epoch with no body row, held after the same step, writes
    // none; that of an epoch with provenance `off` (bodies, no sighting) names each body once with relay 0, for its
    // `by_arrival` row. Source of truth: the layout of docs/spec/data.md#postgresql, decoded here, and the copies the
    // test made.
    #[tokio::test]
    async fn journal_row_until_acknowledged() {
        let db = TempDb::without_fsync().await;
        let relays = relays(&db, 3).await;
        let events = synthetic(60);
        let (earlier, now) = events.split_at(20);
        let mut w = db.writer().await;
        w.commit(&walk(1, earlier, &relays, 1_000)).await.unwrap();
        assert!(journal(&db).await.is_empty());

        // Epoch 2: new bodies, and a known copy of each earlier body (a sighting only).
        let mut epoch = walk(2, now, &relays, 2_000);
        for e in earlier {
            epoch.push(
                known_copy(e, relays[0], 1_796_860_900_000),
                Seen::Known { sig8: None },
            );
        }
        testkit::seal(&mut epoch, SEAL_MS, W_MS);
        refuse(&db, "sightings").await;
        for _ in 0..2 {
            assert!(w.commit(&epoch).await.is_err());
            let rows = journal(&db).await;
            assert_eq!(rows.len(), 1);
            let (number, ins, n, entries) = &rows[0];
            assert_eq!((*number, *ins), (2, i32::from(SEAL_DAY)));
            assert_eq!(usize::try_from(*n).unwrap(), entries.len());
            assert_eq!(entries.len(), now.len() * relays.len());
            let entries: BTreeSet<Journaled> = entries.iter().copied().collect();
            assert_eq!(entries, walked(now, &relays));
        }
        assert_eq!(ch_count(&db, "SELECT uniqExact(id) FROM events").await, 60);
        allow(&db, "sightings").await;
        w.commit(&epoch).await.unwrap();
        assert!(journal(&db).await.is_empty());
        // Sent again after its ack: the steps run again, and the row they write goes with the confirmation.
        w.commit(&epoch).await.unwrap();
        assert!(journal(&db).await.is_empty());

        // Epoch 3 has no body row; epoch 4 has bodies with provenance off. Both are held after `events` and
        // `sightings`, at `sessions`.
        let more = synthetic(80);
        let mut known = walk(3, &[], &relays, 3_000);
        for e in now {
            known.push(
                known_copy(e, relays[1], 1_796_860_900_000),
                Seen::Known { sig8: None },
            );
        }
        let off = walk_off(4, &more[60..], &relays, 4_000);
        refuse(&db, "sessions").await;
        assert!(w.commit(&known).await.is_err());
        assert!(journal(&db).await.is_empty());
        assert!(w.commit(&off).await.is_err());
        let rows = journal(&db).await;
        let named: Vec<_> = rows.iter().map(|r| (r.0, r.3.len())).collect();
        assert_eq!(named, [(4, 20)]);
        let bodies: BTreeSet<Journaled> = more[60..]
            .iter()
            .map(|e| (e.kind.0, e.pubkey.0, e.created_at, e.id.0, 0, 0, 0, 30))
            .collect();
        assert_eq!(rows[0].3.iter().copied().collect::<BTreeSet<_>>(), bodies);
        assert_eq!(ch_count(&db, "SELECT uniqExact(id) FROM events").await, 80);
        allow(&db, "sessions").await;
        w.commit(&known).await.unwrap();
        w.commit(&off).await.unwrap();
        assert!(journal(&db).await.is_empty());
    }

    // Property: `complete_journal` writes the sightings of the bodies that `events` holds, with the journaled `ins`,
    // relay, method and first_seen, one row per key at its earliest first_seen (the row holds one key twice), and none
    // of a body not stored, and gives each locator the rows of the stored bodies, which the cut epoch did not write; it
    // returns per epoch the sightings written and the bodies not found, and the row is gone.
    // The same row completed again (a crash inside the completion) writes the same keys: `sightings FINAL` is equal.
    // It runs as the user `collect`, with its grants. Source of truth: the entries written here with SQL, and
    // docs/spec/collect.md#start-stop-crash, step 3.0.
    #[tokio::test]
    async fn complete_journal_writes_stored_bodies_only() {
        let db = TempDb::without_fsync().await;
        let relays = relays(&db, 2).await;
        let events = synthetic(40);
        // The first 20 bodies are written by an epoch whose `sightings` step was refused: its own journal row goes, the
        // row of this test replaces it.
        refuse(&db, "sightings").await;
        assert!(
            db.writer()
                .await
                .commit(&walk(7, &events[..20], &relays, 1_000))
                .await
                .is_err()
        );
        allow(&db, "sightings").await;
        assert_eq!(sightings_final(&db).await, []);
        let whole = locators(&db).await;
        for table in LOCATORS {
            let sql = format!("TRUNCATE TABLE {}", table.as_str());
            db.clickhouse().query(&sql).execute().await.unwrap();
        }
        db.postgres()
            .execute("DELETE FROM epoch_journal", &[])
            .await
            .unwrap();

        let ins = SEAL_DAY + 5;
        let mut entries: Vec<Journaled> = walked(&events, &relays)
            .into_iter()
            .map(|mut e| {
                e.6 += 7;
                e
            })
            .collect();
        // The first key twice, the copy with the later first_seen first.
        let mut late = entries[0];
        late.6 += 1_000;
        entries.insert(0, late);
        put_journal(&db, 7, i32::from(ins), &entries).await;
        let stored: Vec<Journaled> = entries
            .iter()
            .filter(|e| events[..20].iter().any(|b| b.id.0 == e.3))
            .copied()
            .collect();
        let want = sighting_rows(&stored, ins);
        assert_eq!(want.len(), 40);

        for run in 0..2 {
            let mut w = db.writer().await;
            let done = w.complete_journal().await.unwrap();
            assert_eq!(done.len(), 1, "run {run}");
            assert_eq!(
                (done[0].epoch, done[0].sightings, done[0].not_found),
                (7, 40, 20),
                "run {run}"
            );
            assert!(journal(&db).await.is_empty(), "run {run}");
            assert_eq!(sightings_final(&db).await, want, "run {run}");
            assert_eq!(locators(&db).await, whole, "run {run}");
            assert_eq!(sightings_without_event(&db).await, 0);
            put_journal(&db, 7, i32::from(ins), &entries).await;
        }
        db.postgres()
            .execute("DELETE FROM epoch_journal", &[])
            .await
            .unwrap();
        // With no row the completion reads one empty table and writes nothing.
        assert_eq!(db.writer().await.complete_journal().await.unwrap(), []);
        assert_eq!(sightings_final(&db).await, want);
    }

    // Property: each body that an epoch stored before a kill (its `id_index` rows refused, then the writer dropped)
    // arrives above every number that a walk by arrival has passed: under the number of the epoch while it is open, and
    // under a new one once maintain released it and a later epoch was acknowledged. A completion that stops at
    // `by_arrival` keeps the journal row under an open number, so the next one ends the work. The same with provenance
    // `off`, where the bodies have no sighting. Source of truth: the ids of the epoch, `end_of_walk` read before the
    // completion, and `by_arrival`, `events`, `sightings` and `open_epoch` read by SQL.
    #[tokio::test]
    async fn cut_epoch_arrives_on_the_walk() {
        const BODIES: usize = 10;
        let db = TempDb::without_fsync().await;
        let relays = relays(&db, 1).await;
        let live = BodyWriter::Collect(Lane::Live);
        let start = async || {
            db.writer().await.with_inputs(Inputs {
                clock: Arc::new(Manual::new(SEAL_MS)),
                ..Inputs::default()
            })
        };
        let events = synthetic(4 * BODIES);
        let cases = [(false, false), (true, false), (false, true), (true, true)];
        for ((released, off), events) in cases.into_iter().zip(events.chunks(BODIES)) {
            let case = format!("released {released}, provenance off {off}");
            let number = open_epoch::take(db.postgres(), live, SEAL_MS)
                .await
                .unwrap();
            let mut epoch = testkit::epoch(number);
            if off {
                testkit::provenance_off(&mut epoch);
            }
            for e in events {
                epoch.push(known_copy_at(e, relays[0], 1, Level::Full), Seen::New);
            }
            testkit::seal(&mut epoch, SEAL_MS, W_MS);
            refuse(&db, "id_index").await;
            assert!(db.writer().await.commit(&epoch).await.is_err());
            allow(&db, "id_index").await;
            if released {
                open_epoch::release(db.postgres(), live).await.unwrap();
                let mut later = testkit::epoch(number + 5);
                testkit::seal(&mut later, SEAL_MS, W_MS);
                db.writers().await.bulk.commit(&later).await.unwrap();
            }
            let passed = open_epoch::end_of_walk(db.postgres()).await.unwrap();
            assert_eq!(passed.unwrap_or(0) > number, released, "{case}");

            let cut = "SELECT count(*) FROM epoch_journal JOIN open_epoch USING (epoch)";
            refuse(&db, "by_arrival").await;
            assert!(start().await.complete_journal().await.is_err(), "{case}");
            assert_eq!(
                pg_count(&db, cut).await,
                1,
                "{case}: the row and its number"
            );
            allow(&db, "by_arrival").await;
            let done = start().await.complete_journal().await.unwrap();
            assert_eq!(done.len(), 1, "{case}");
            let sightings = if off { 0 } else { BODIES };
            assert_eq!(
                done[0].sightings,
                u64::try_from(sightings).unwrap(),
                "{case}"
            );
            assert_eq!(pg_count(&db, "SELECT count(*) FROM open_epoch").await, 0);
            assert_eq!(pg_count(&db, "SELECT count(*) FROM epoch_journal").await, 0);

            let mut ids: Vec<String> = events
                .iter()
                .map(|e| hex::encode_upper(&e.id.0[..8]))
                .collect();
            ids.sort();
            let arrived: Vec<String> = db
                .clickhouse()
                .query("SELECT hex(id8) FROM by_arrival FINAL WHERE epoch > ? ORDER BY id8")
                .bind(passed.unwrap_or(0))
                .fetch_all()
                .await
                .unwrap();
            assert_eq!(arrived, ids, "{case}");
            assert_eq!(sightings_without_event(&db).await, 0, "{case}");
            // The walk goes on to them with the next acknowledged epoch.
            let next = open_epoch::take(db.postgres(), live, SEAL_MS)
                .await
                .unwrap();
            let mut after = testkit::epoch(next);
            testkit::seal(&mut after, SEAL_MS, W_MS);
            db.writer().await.commit(&after).await.unwrap();
            let end = open_epoch::end_of_walk(db.postgres()).await.unwrap();
            assert_eq!(end, Some(next), "{case}");
        }
        // A body of a released number arrived under it, and arrives again under the new one.
        for (table, times) in [("events", 4), ("by_arrival", 6)] {
            let rows = format!("SELECT count() FROM {table} FINAL");
            assert_eq!(ch_count(&db, &rows).await, times * 10, "{table}");
        }
    }

    // Property: the end of a cut epoch counts the bodies that made a stored row richer, by kind and once: not a new body, nor
    // one whose row did not land. Else no table with the tags of these events is ever built again, and its numbers stay too
    // low. Source of truth: docs/spec/statistics.md#richer-rows, and the bodies that the test sent.
    #[tokio::test]
    async fn a_cut_epoch_counts_its_richer_rows() {
        let db = TempDb::without_fsync().await;
        let relay = relays(&db, 1).await[0];
        let mut events = synthetic(5);
        for (e, kind) in events.iter_mut().zip([5, 5, 7, 62, 5]) {
            e.kind = Kind(kind);
            e.id = e.computed_id();
        }
        let mut poorer = testkit::epoch(0);
        for e in &events[..4] {
            poorer.push(known_copy_at(e, relay, 1, Level::Meta), Seen::New);
        }
        testkit::seal(&mut poorer, SEAL_MS, W_MS);
        let mut w = db.writers().await.bulk;
        testkit::commit(&mut w, &mut poorer).await.unwrap();

        // A richer body of three of them, and one new body, on the day after. The locators are refused, then the process
        // is gone.
        let mut richer = testkit::epoch(0);
        for e in &events[..3] {
            richer.push_stored(known_copy_at(e, relay, 1, Level::Full), SEAL_DAY);
        }
        richer.push(known_copy_at(&events[4], relay, 1, Level::Full), Seen::New);
        testkit::seal(&mut richer, SEAL_MS + 86_400_000, W_MS);
        refuse(&db, "id_index").await;
        assert!(testkit::commit(&mut w, &mut richer).await.is_err());
        drop(w);
        allow(&db, "id_index").await;
        let counted = async || -> Vec<(i32, i64)> {
            let sql = "SELECT kind, rows FROM richer_rows ORDER BY kind";
            let rows = db.postgres().query(sql, &[]).await.unwrap();
            rows.iter().map(|r| (r.get(0), r.get(1))).collect()
        };
        assert_eq!(counted().await, []);
        for ended in [1, 0] {
            let done = db.writers().await.bulk.complete_journal().await.unwrap();
            assert_eq!(done.len(), ended);
            assert_eq!(counted().await, [(5, 2), (7, 1)]);
        }
    }

    // Property: the end of a cut epoch reads the bodies of the epoch by key: no statement opens more of `events` than the
    // months of its bodies, one at a time, have. Source of truth: the granules in the query log of ClickHouse, and those of
    // the parts.
    #[tokio::test]
    async fn the_end_of_a_cut_epoch_follows_what_it_held() {
        let db = TempDb::without_fsync().await;
        let relay = relays(&db, 1).await[0];
        a_year_of_others(&db).await;
        let tags = vec![vec!["t".to_owned(), "cut".to_owned()]];
        let mut epoch = testkit::epoch(0);
        for (n, month) in (0..20).zip([1_790_000_000, 1_780_000_000].into_iter().cycle()) {
            let e = signed(&keys()[0], month + n, Kind(1), tags.clone(), n.to_string());
            epoch.push(known_copy_at(&e, relay, 1, Level::Full), Seen::New);
        }
        testkit::seal(&mut epoch, SEAL_MS, W_MS);
        refuse(&db, "tags").await;
        let cut = testkit::commit(&mut db.writers().await.bulk, &mut epoch).await;
        cut.unwrap_err();
        allow(&db, "tags").await;

        let from = clock_us(&db).await;
        let mut start = db.writers().await.bulk;
        assert_eq!(start.complete_journal().await.unwrap().len(), 1);
        let (most, month, all) = marks_of_events(&db, from).await;
        assert!(most <= month && month < all / 2, "{most} {month} {all}");
        let tags = "SELECT count() FROM tags FINAL WHERE name = 't' AND value = 'cut'";
        assert_eq!(ch_count(&db, tags).await, 20);
    }

    // Property: a body that a prune lowered between the cut of its epoch and the next start is a stored body as the others:
    // it gets its row in each locator. Source of truth: the events of this test, the locators by SQL.
    #[tokio::test]
    async fn a_lowered_body_of_a_cut_epoch_gets_its_locators() {
        let db = TempDb::without_fsync().await;
        let relay = relays(&db, 1).await[0];
        let events = small_events();
        let mut epoch = testkit::epoch(0);
        for e in &events {
            epoch.push(known_copy_at(e, relay, 1, Level::Full), Seen::New);
        }
        testkit::seal(&mut epoch, SEAL_MS, W_MS);
        for locator in LOCATORS {
            refuse(&db, locator.as_str()).await;
        }
        let mut cut = db.writers().await.bulk;
        assert!(testkit::commit(&mut cut, &mut epoch).await.is_err());
        drop(cut);
        for locator in LOCATORS {
            allow(&db, locator.as_str()).await;
        }
        db.lower_to(&[events[0].id], Poorer::Meta).await;
        // As the last step of the prune, or a merge: the lowered row alone stays.
        let merge = "OPTIMIZE TABLE events FINAL";
        db.clickhouse().query(merge).execute().await.unwrap();
        let mut start = db.writers().await.bulk;
        assert_eq!(start.complete_journal().await.unwrap().len(), 1);
        for locator in ["id_index", "by_time", "by_author"] {
            let rows = format!("SELECT count() FROM {locator} FINAL");
            assert_eq!(ch_count(&db, &rows).await, 4, "{locator}");
        }
    }

    // Property (fault injection): an epoch that stopped after its bodies stays in the journal while a locator lacks a row of
    // one of them, also when ClickHouse took the insert: the start says which locator, and the next one ends the epoch.
    // Source of truth: a table that keeps no row, `epoch_journal` and the locator by SQL.
    #[tokio::test]
    async fn an_epoch_whose_locator_lacks_a_row_stays_in_the_journal() {
        let db = TempDb::without_fsync().await;
        let relay = relays(&db, 1).await[0];
        let mut epoch = testkit::epoch(0);
        for e in &small_events() {
            epoch.push(known_copy_at(e, relay, 1, Level::Full), Seen::New);
        }
        testkit::seal(&mut epoch, SEAL_MS, W_MS);
        refuse(&db, "by_author").await;
        let mut cut = db.writers().await.bulk;
        assert!(testkit::commit(&mut cut, &mut epoch).await.is_err());
        drop(cut);
        allow(&db, "by_author").await;
        let journal = "SELECT count(*) FROM epoch_journal";

        swallow(&db, "by_author").await;
        let mut start = db.writers().await.bulk;
        let ended = start.complete_journal().await;
        assert!(
            matches!(
                ended,
                Err(bigbrotr_store::Error::LocatorRows {
                    table: "by_author",
                    lacks: 4
                })
            ),
            "{ended:?}"
        );
        assert_eq!(pg_count(&db, journal).await, 1);
        drop(start);

        keep(&db, "by_author").await;
        let mut start = db.writers().await.bulk;
        assert_eq!(start.complete_journal().await.unwrap().len(), 1);
        assert_eq!(pg_count(&db, journal).await, 0);
        assert_eq!(ch_count(&db, "SELECT count() FROM by_author").await, 4);
    }

    // Property: what the end of a cut epoch reads follows what the epoch held, not what others stored beside it: with 20
    // events of more than 1 MB between the keys of its bodies, the statement that writes the `tags` rows of the epoch reads
    // less than one of them. Source of truth: docs/spec/data.md#unclean-stop, the events written here, `system.query_log`.
    #[tokio::test]
    async fn a_cut_epoch_reads_the_tags_of_its_own_bodies() {
        let db = TempDb::without_fsync().await;
        let relay = relays(&db, 1).await[0];
        let events = small_events();
        let mut epoch = testkit::epoch(0);
        for e in &events {
            epoch.push(known_copy_at(e, relay, 1, Level::Full), Seen::New);
        }
        testkit::seal(&mut epoch, SEAL_MS, W_MS);
        refuse(&db, "tags").await;
        let mut cut = db.writers().await.bulk;
        assert!(testkit::commit(&mut cut, &mut epoch).await.is_err());
        drop(cut);
        allow(&db, "tags").await;
        large_neighbours(&db, &events[0]).await;
        let mut start = db.writers().await.bulk;
        assert_eq!(start.complete_journal().await.unwrap().len(), 1);
        assert_eq!(ch_count(&db, "SELECT count() FROM tags").await, 4);
        let read = read_for_tags(&db).await;
        assert!(read < 1_000_000, "{read} bytes");
    }

    // Property: a kill between `events` and any of the four locators, in either lane, leaves no body without its locator
    // rows once the next start has completed the epoch, and no row of a body that is not stored: each locator equals that of
    // a second installation whose epochs were never cut. The epochs have new bodies, a body at a higher level than the
    // stored one, which brings tags, and one of a stored id. Between the kill and the start an id of the epoch is answered
    // "index incomplete", never "not found", when `id_index` lacks it, and an id that nobody sent is not found. Source of
    // truth: the rows of the second installation, read by SQL.
    #[tokio::test]
    async fn a_cut_epoch_gets_its_locators() {
        const EACH: usize = 4;
        const DAY_MS: i64 = 86_400_000;
        let (db, uncut) = (TempDb::without_fsync().await, TempDb::without_fsync().await);
        canon_loader(&db).await;
        let mut relay = Vec::new();
        for db in [&db, &uncut] {
            relay.push(relays(db, 1).await[0]);
        }
        let answer = async |e: &Event| {
            let got = lookup::event(db.store(), &Input::Event(e.id), None, SEAL_MS).await;
            got.map(|_| ())
        };
        let mut unknown = synthetic(1).remove(0);
        unknown.id = EventId([0xab; 32]);
        let cuts = Lane::ALL
            .into_iter()
            .flat_map(|lane| LOCATORS.map(|table| (lane, table)));
        // each with a tag, so that each cut epoch has rows for each table
        let mut events = synthetic(400);
        events.retain(|e| e.tags.iter().any(|t| t.len() > 1 && t[0].len() == 1));
        events.truncate(8 * EACH);
        assert_eq!(events.len(), 8 * EACH);
        for ((lane, table), bodies) in cuts.zip(events.chunks(EACH)) {
            let case = format!("{lane:?} {table:?}");
            let [raised, stored, new @ ..] = bodies else {
                panic!("{case}")
            };
            for (db, relay, cut) in [(&db, relay[0], true), (&uncut, relay[1], false)] {
                let mut w = db.writers().await;
                let w = if lane == Lane::Live {
                    &mut w.live
                } else {
                    &mut w.bulk
                };
                let mut first = testkit::epoch(0);
                first.push(known_copy_at(raised, relay, 1, Level::Meta), Seen::New);
                first.push(known_copy_at(stored, relay, 1, Level::Full), Seen::New);
                testkit::seal(&mut first, SEAL_MS - DAY_MS, W_MS - DAY_MS);
                testkit::commit(w, &mut first).await.unwrap();
                let mut epoch = testkit::epoch(0);
                epoch.push(known_copy_at(raised, relay, 1, Level::Full), Seen::Unsure);
                epoch.push(known_copy_at(stored, relay, 1, Level::Full), Seen::Unsure);
                for e in new {
                    epoch.push(known_copy_at(e, relay, 1, Level::Full), Seen::New);
                }
                testkit::seal(&mut epoch, SEAL_MS, W_MS);
                if cut {
                    refuse(db, table.as_str()).await;
                }
                assert_eq!(testkit::commit(w, &mut epoch).await.is_err(), cut, "{case}");
            }
            allow(&db, table.as_str()).await;
            let lacks = ch_count(&db, "SELECT uniqExact(id) FROM events").await
                - ch_count(&db, "SELECT uniqExact(id8) FROM id_index").await;
            assert_eq!(lacks > 0, table == Locator::IdIndex, "{case}");
            for e in bodies {
                let got = answer(e).await;
                let waits = matches!(&got, Err(LookupError::IndexIncomplete(gap)) if gap.progress.is_none());
                assert!(got.is_ok() || (lacks > 0 && waits), "{case}: {got:?}");
            }
            let got = answer(&unknown).await;
            assert!(matches!(got, Err(LookupError::NotFound)), "{case}: {got:?}");

            let mut start = db.writers().await;
            let w = if lane == Lane::Live {
                &mut start.live
            } else {
                &mut start.bulk
            };
            assert_eq!(w.complete_journal().await.unwrap().len(), 1, "{case}");
            assert_eq!(locators(&db).await, locators(&uncut).await, "{case}");
            for e in bodies {
                answer(e).await.unwrap();
            }
        }
    }

    // Property (race): a start of collect that dies while it writes the bodies of a cut epoch again leaves an insert that
    // ClickHouse goes on with, and the locks are free. A prune finds the insert by its id and waits, so no removed event
    // comes back. Source of truth: the insert that this test holds, and `events` by SQL.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn a_prune_waits_for_the_insert_of_a_dead_start() {
        let db = TempDb::without_fsync().await;
        let relays = relays(&db, 1).await;
        refuse(&db, "batch").await;
        let epoch = walk(1, &synthetic(4), &relays, 1);
        assert!(db.writer().await.commit(&epoch).await.is_err());
        let hold = hold_landing(&db, "events", "kind").await;
        let mut writer = db.writer().await;
        let mut start = tokio::spawn(async move { writer.complete_journal().await.map(drop) });
        tokio::select! {
            _ = waiting(&db) => {}
            ended = &mut start => panic!("the start wrote no body again: {ended:?}"),
        }
        start.abort();
        assert!(start.await.unwrap_err().is_cancelled());
        let remove = async |hooks| {
            let month = Month::parse("2024-01").unwrap();
            prune::before_with(db.store(), month, History::LiveOnly, hooks).await
        };
        assert_eq!(
            remove(Hooks::bounded(Duration::ZERO))
                .await
                .unwrap_err()
                .to_string(),
            "a statement that writes stored rows again, of collect, an import, maintain or a prune that was stopped, did \
             not end in 0 s; the prune removed nothing more"
        );
        drop(hold);
        assert!(remove(Hooks::default()).await.unwrap().rows >= 4);
        assert_eq!(ch_count(&db, "SELECT count() FROM events").await, 0);
    }

    // Property: a kill between the journal and the acknowledgement (the `batch` INSERT refused, then the writer
    // dropped) leaves the row with the sightings already written; the next writer's completion writes the same keys
    // again and deletes the row. Source of truth: `sightings FINAL` before and after, and the `batch` rows read by SQL.
    #[tokio::test]
    async fn crash_before_ack_completes_again() {
        let db = TempDb::without_fsync().await;
        let relays = relays(&db, 2).await;
        let events = synthetic(30);
        refuse(&db, "batch").await;
        assert!(
            db.writer()
                .await
                .commit(&walk(3, &events, &relays, 1_000))
                .await
                .is_err()
        );
        allow(&db, "batch").await;
        let before = sightings_final(&db).await;
        assert_eq!(before.len(), 60);
        assert_eq!(journal(&db).await.len(), 1);

        let mut w = db.writer().await;
        let done = w.complete_journal().await.unwrap();
        assert_eq!(
            (done[0].epoch, done[0].sightings, done[0].not_found),
            (3, 60, 0)
        );
        assert_eq!(sightings_final(&db).await, before);
        assert!(journal(&db).await.is_empty());
        assert_eq!(pg_count(&db, "SELECT count(*) FROM batch").await, 0);
        db.known_by_the_rule().await;
    }

    // Property: a journal row that cannot be read is an error before any write, and every row stays: a count that
    // disagrees with its bytes, bytes that are not whole entries, a negative epoch, an `ins` above UInt16; each error
    // names the epoch of the row. A row with an entry of a relay that the registry does not hold is an error at that
    // row: the rows before it complete, it stays.
    // Source of truth: the rows written here with SQL, and `sightings` and `epoch_journal` read with SQL.
    #[tokio::test]
    async fn torn_journal_row_is_refused() {
        let db = TempDb::without_fsync().await;
        let relays = relays(&db, 1).await;
        let events = synthetic(2);
        let entries: Vec<Journaled> = walked(&events, &relays).into_iter().collect();
        let mut stray = entries[0];
        stray.4 = 999;
        let bytes = journal_bytes(&entries);
        // Epoch 1 is whole: nothing of it may be written while a later row is torn.
        put_journal(&db, 1, i32::from(SEAL_DAY), &entries).await;
        db.writer()
            .await
            .commit(&walk(9, &events, &relays, 1_000))
            .await
            .unwrap();
        db.clickhouse()
            .query("TRUNCATE TABLE sightings")
            .execute()
            .await
            .unwrap();
        let torn: [(i64, i32, i32, Vec<u8>, &str); 4] = [
            (11, i32::from(SEAL_DAY), 3, bytes.clone(), "epoch 11"),
            (
                12,
                i32::from(SEAL_DAY),
                2,
                bytes[..171].to_vec(),
                "epoch 12",
            ),
            (-5, i32::from(SEAL_DAY), 2, bytes.clone(), "epoch -5"),
            (13, 70_000, 2, bytes.clone(), "epoch 13"),
        ];
        for (epoch, ins, n, rows, named) in torn {
            db.postgres()
                .execute(
                    "INSERT INTO epoch_journal (epoch, ins, n, rows) VALUES ($1, $2, $3, $4)",
                    &[&epoch, &ins, &n, &rows],
                )
                .await
                .unwrap();
            let e = db.writer().await.complete_journal().await.unwrap_err();
            assert!(matches!(e, bigbrotr_store::Error::Postgres { .. }), "{e}");
            assert!(e.to_string().contains(named), "{e}");
            assert_eq!(e.exit_code(), 1);
            assert_eq!(journal_count(&db).await, 2);
            assert_eq!(ch_count(&db, "SELECT count() FROM sightings").await, 0);
            db.postgres()
                .execute("DELETE FROM epoch_journal WHERE epoch = $1", &[&epoch])
                .await
                .unwrap();
        }
        // A relay that the registry does not hold: the rows before it complete, its row stays, under an open number.
        put_journal(&db, 14, i32::from(SEAL_DAY), &[stray]).await;
        let e = db.writer().await.complete_journal().await.unwrap_err();
        assert!(
            matches!(e, bigbrotr_store::Error::NoRelay { relay: 999 }),
            "{e}"
        );
        let left: Vec<_> = journal(&db).await.into_iter().map(|r| r.3).collect();
        assert_eq!(left, [vec![stray]]);
        let open = "SELECT count(*) FROM epoch_journal JOIN open_epoch USING (epoch)";
        assert_eq!(pg_count(&db, open).await, 1);
        assert_eq!(ch_count(&db, "SELECT count() FROM sightings").await, 2);
        assert_eq!(sightings_without_event(&db).await, 0);
    }

    async fn journal_count(db: &TempDb) -> i64 {
        pg_count(db, "SELECT count(*) FROM epoch_journal").await
    }

    /// The number of the one epoch that `chain::run` of `w` seals at `at`, with a copy of `e` in it.
    async fn one_epoch(w: Writer, e: &Event, relay: RelayId, at: i64) -> u64 {
        let w = w.with_inputs(Inputs {
            clock: Arc::new(Manual::new(at)),
            ..Inputs::default()
        });
        let (tx, rx) = tokio::sync::mpsc::channel(4);
        let (acks, ack) = tokio::sync::watch::channel(None);
        let chain = tokio::spawn(testkit::one_lane(rx, w, acks));
        tx.send(Item::Copy(
            copy(e, relay, 1_796_860_000_000),
            Seen::New,
            permit(),
        ))
        .await
        .unwrap();
        drop(tx);
        chain.await.unwrap().unwrap();
        ack.borrow().unwrap().epoch
    }

    // Property: no epoch of a new writer meets the journal row of a cut epoch n. A writer that seals after n numbers
    // above n, though the highest `batch` row is below it, and leaves the row. After a clock that went back, the start
    // of collect completes the row and releases n before the first take: an epoch sealed in the millisecond n then has
    // that number, the next one in the same millisecond n + 1. Source of truth: the epoch of each `Ack` of
    // `chain::run`, the clock of the test, and the rows of `batch`, `open_epoch` and `epoch_journal` by SQL.
    #[tokio::test]
    async fn epoch_number_above_journal() {
        let db = TempDb::without_fsync().await;
        let relays = relays(&db, 1).await;
        let events = synthetic(6);
        db.writer()
            .await
            .commit(&walk(2, &events[..1], &relays, 1_000))
            .await
            .unwrap();
        let cut = SEAL_MS - 1;
        let entries: Vec<Journaled> = walked(&events[1..2], &relays).into_iter().collect();
        put_journal(&db, cut, i32::from(SEAL_DAY), &entries).await;
        for (want, copy_of) in [(SEAL_MS, &events[2]), (SEAL_MS + 1, &events[3])] {
            let number = one_epoch(db.writer().await, copy_of, relays[0], SEAL_MS).await;
            assert_eq!(number, u64::try_from(want).unwrap());
            assert_eq!(journal(&db).await.len(), 1);
        }

        let db = TempDb::without_fsync().await;
        let relays = self::relays(&db, 1).await;
        put_journal(&db, cut, i32::from(SEAL_DAY), &entries).await;
        db.postgres()
            .execute("INSERT INTO open_epoch VALUES ($1, 'live')", &[&cut])
            .await
            .unwrap();
        for (want, copy_of) in [(cut, &events[4]), (cut + 1, &events[5])] {
            let mut w = db.writer().await;
            w.complete_journal().await.unwrap();
            assert_eq!(pg_count(&db, "SELECT count(*) FROM open_epoch").await, 0);
            let number = one_epoch(w, copy_of, relays[0], cut).await;
            assert_eq!(number, u64::try_from(want).unwrap());
        }
        assert_eq!(journal(&db).await.len(), 0);
        assert_eq!(pg_count(&db, "SELECT count(*) FROM batch").await, 2);
    }

    // Property: a large `events` INSERT of the journaled bodies with the chain id of `events`, whose client died while
    // the server runs it, is stopped by the completion before it reads a key: when `complete_journal` returns, that
    // insert runs no more and `chain_inserts_running` reaches 0 with no new query of the writer, and every body in
    // `events` (some landed before the stop) has its sighting. Source of truth: `system.processes` as the admin user
    // (the insert by its text), the ids and the token read by SQL, and `events` and `sightings` read by SQL.
    #[tokio::test]
    async fn completion_waits_for_a_running_insert() {
        let db = TempDb::without_fsync().await;
        let relays = relays(&db, 1).await;
        let id = chain_id(&db, "events", &token(&db).await);
        const ROWS: u64 = 20_000;
        // The keys of the insert below: SHA256 of the same strings, the same created_at.
        let pubkey: [u8; 32] = Sha256::digest(b"author").into();
        let entries: Vec<Journaled> = (0..ROWS)
            .map(|i| {
                let id: [u8; 32] = Sha256::digest(i.to_string()).into();
                let seen = 1_796_860_000_000 + i64::try_from(i).unwrap();
                (1, pubkey, 1_700_000_000 + i, id, relays[0].0, 1, seen, 10)
            })
            .collect();
        put_journal(&db, 4, i32::from(SEAL_DAY), &entries).await;
        let ch = db.clickhouse_as("collect");
        let insert = tokio::spawn({
            let id = id.clone();
            async move {
                // One part per block of 100 rows, one block each 0.1 s: rows land while it runs.
                ch.query(&format!(
                    "INSERT INTO events (kind, pubkey, created_at, id, sig, tags, content, content_len, level, ins) \
                     SELECT 1, SHA256('author'), 1700000000 + number, SHA256(toString(number)), \
                     toFixedString('', 64), [], '', 0, 'meta', 20796 FROM numbers({ROWS}) \
                     WHERE sleepEachRow(0.001) = 0 \
                     SETTINGS max_block_size = 100, min_insert_block_size_rows = 100, min_insert_block_size_bytes = 0"
                ))
                .with_setting("query_id", id)
                .execute()
                .await
            }
        });
        until_running(&db, &id, &insert).await;
        while ch_count(&db, "SELECT count() FROM events").await == 0 {}
        insert.abort();
        assert!(insert.await.unwrap_err().is_cancelled());
        assert_eq!(earlier_running(&db, &id).await, 1);

        let done = db.writer().await.complete_journal().await.unwrap();
        assert_eq!(running_insert(&db, &id).await, 0);
        let collect = db.store_as("collect").await;
        // The stop's own `SELECT 1` and the completion's inserts are listed until a moment after their answer (#1518):
        // they end with no new request of the writer.
        while collect.chain_inserts_running().await.unwrap() > 0 {}
        let landed = ch_count(&db, "SELECT uniqExact(id) FROM events").await;
        assert!(landed > 0 && landed < ROWS, "{landed} bodies landed");
        assert_eq!(
            (done[0].sightings, done[0].not_found),
            (landed, ROWS - landed)
        );
        assert_eq!(
            ch_count(
                &db,
                "SELECT count() FROM events LEFT ANTI JOIN sightings USING id"
            )
            .await,
            0
        );
        assert_eq!(sightings_without_event(&db).await, 0);
        assert!(journal(&db).await.is_empty());
    }

    /// The insert with the id `id` that runs, by its text, as the admin user reads `system.processes`.
    async fn running_insert(db: &TempDb, id: &str) -> u64 {
        db.clickhouse()
            .query("SELECT count() FROM system.processes WHERE query_id = ? AND position(query, 'INSERT') = 1")
            .bind(id)
            .fetch_one()
            .await
            .unwrap()
    }

    // Property: a writer of collect whose lock session ended while another process took the lock writes nothing more:
    // its commit of an epoch with bodies and its completion both end with `CollectFenced`, no body of that epoch is in
    // `events`, it writes no journal row, and its earlier cut epoch keeps its row and gets no sighting. Source of
    // truth: `pg_terminate_backend`, the lock taken here by a second store, and `events`, `sightings` and
    // `epoch_journal` read with SQL.
    #[tokio::test]
    async fn lost_lock_writes_nothing() {
        let db = TempDb::without_fsync().await;
        let relays = relays(&db, 1).await;
        let events = synthetic(10);
        let collect = db.store_as("collect").await;
        let mut a = collect
            .collect_writers(collect.collect_lock().await.unwrap())
            .await
            .unwrap()
            .live;
        refuse(&db, "sightings").await;
        assert!(
            a.commit(&walk(1, &events[..5], &relays, 1_000))
                .await
                .is_err()
        );
        allow(&db, "sightings").await;
        db.postgres()
            .query(
                "SELECT pg_terminate_backend(pid) FROM pg_stat_activity \
                 WHERE datname = current_database() AND pid <> pg_backend_pid()",
                &[],
            )
            .await
            .unwrap();
        let other = db.store_as("collect").await;
        let _held = other.collect_lock().await.unwrap();

        let e = a
            .commit(&walk(2, &events[5..], &relays, 2_000))
            .await
            .unwrap_err();
        assert!(matches!(e, bigbrotr_store::Error::CollectFenced), "{e}");
        let e = a.complete_journal().await.unwrap_err();
        assert!(matches!(e, bigbrotr_store::Error::CollectFenced), "{e}");
        assert_eq!(ch_count(&db, "SELECT uniqExact(id) FROM events").await, 5);
        assert_eq!(ch_count(&db, "SELECT count() FROM sightings").await, 0);
        assert_eq!(
            journal(&db).await.iter().map(|r| r.0).collect::<Vec<_>>(),
            [1]
        );
    }

    /// The holders of the collect lock in the database of `db`: an ended session leaves the list when its backend exits,
    /// which is after `pg_terminate_backend` or the close of its client answers.
    async fn lock_holders(db: &TempDb) -> i64 {
        pg_count(
            db,
            "SELECT count(*) FROM pg_locks WHERE locktype = 'advisory' AND granted \
             AND database = (SELECT oid FROM pg_database WHERE datname = current_database()) \
             AND (classid::bigint << 32) | objid::bigint = x'6262636f6c6c6563'::bigint",
        )
        .await
    }

    /// The writer of collect of a new process: the user `collect` with its grants, and the collect lock.
    async fn collect_process(db: &TempDb) -> (bigbrotr_store::Store, Writer) {
        let store = db.store_as("collect").await;
        let writer = store
            .collect_writers(store.collect_lock().await.unwrap())
            .await
            .unwrap()
            .live;
        (store, writer)
    }

    /// The token of the collect fence, read with SQL.
    async fn fence_token(db: &TempDb) -> String {
        db.postgres()
            .query_one("SELECT token::text FROM collect_fence", &[])
            .await
            .unwrap()
            .get(0)
    }

    /// The answer of a stale writer A's commit after other writers took the lock and wrote a journal row of its epoch
    /// number. Each start wrote a new fence token, so A is `CollectFenced` and frees the lock on its new session
    /// (docs/spec/collect.md#collect-fence). With `token` (A's token, written back here, as no start had written
    /// one) the fence lets A through, and the journal row of the other writer is what refuses it: `CollectLocked`.
    async fn stale_refused(
        db: &TempDb,
        a: &mut Writer,
        epoch: &bigbrotr_store::writer::Epoch,
        token: Option<&str>,
    ) {
        if let Some(t) = token {
            db.postgres()
                .execute("UPDATE collect_fence SET token = $1::text::uuid", &[&t])
                .await
                .unwrap();
        }
        let e = a.commit(epoch).await.unwrap_err();
        if token.is_some() {
            assert!(matches!(e, bigbrotr_store::Error::CollectLocked), "{e}");
        } else {
            assert!(matches!(e, bigbrotr_store::Error::CollectFenced), "{e}");
            // A took the lock again and freed it when it found the new token.
            assert_eq!(lock_holders(db).await, 0);
        }
    }

    /// Ends the process of `writer`, and returns when its backend has left the collect lock.
    async fn end_process(db: &TempDb, process: (bigbrotr_store::Store, Writer)) {
        drop(process);
        while lock_holders(db).await > 0 {
            tokio::task::yield_now().await;
        }
    }

    /// The epoch 2 of the stale writer A in the foreign-row tests: with bodies and their sightings, with no row at all
    /// and so no journal row (`Idle`, the epoch of an idle writer), or with bodies that have no sighting
    /// (`ProvenanceOff`).
    #[derive(Clone, Copy, Debug)]
    enum Stale {
        Bodies,
        Idle,
        ProvenanceOff,
    }

    impl Stale {
        fn epoch(self, events: &[Event], relays: &[RelayId]) -> Epoch {
            match self {
                Stale::Bodies => walk(2, events, relays, 3_000),
                Stale::Idle => testkit::epoch(2),
                Stale::ProvenanceOff => walk_off(2, events, relays, 3_000),
            }
        }
    }

    /// The foreign journal row of epoch 2 is whole, and the completion of a new process writes the sightings of its 4
    /// bodies with the journaled values and deletes it.
    async fn foreign_row_completes(db: &TempDb, foreign: &[(i64, i32, i32, Vec<Journaled>)]) {
        assert_eq!(journal(db).await, foreign);
        let mut c = collect_process(db).await;
        let done = c.1.complete_journal().await.unwrap();
        assert_eq!(
            done.iter()
                .map(|d| (d.epoch, d.sightings, d.not_found))
                .collect::<Vec<_>>(),
            [(2, 4, 0)]
        );
        assert!(journal(db).await.is_empty());
        let written = sightings_final(db).await;
        let ins = u16::try_from(foreign[0].1).unwrap();
        for s in sighting_rows(&foreign[0].3, ins) {
            assert!(written.contains(&s), "{s:?}");
        }
    }

    // Property: a writer that opened before another writer journaled an epoch of the number it is about to write never
    // replaces or deletes that row, whether its own epoch has a journal row, is the empty epoch of an idle writer, or
    // has bodies with no sighting: once the other writer has ended and the lock is free again, its commit of that
    // epoch is refused (`stale_refused`: by the fence, or by the foreign row when the fence lets it through), no body
    // of its epoch sent and no `batch` row, the foreign row stays whole, and the completion writes the sightings of
    // its bodies. Source of truth: `pg_terminate_backend`, the lock taken by a second store, and `events`,
    // `sightings`, `batch`, `epoch_journal` and `pg_locks` read with SQL.
    #[tokio::test]
    async fn stale_writer_keeps_a_foreign_journal_row() {
        for (stale, kept) in [Stale::Bodies, Stale::Idle, Stale::ProvenanceOff]
            .into_iter()
            .flat_map(|s| [(s, false), (s, true)])
        {
            let db = TempDb::without_fsync().await;
            let relays = relays(&db, 1).await;
            let events = synthetic(10);
            let mut a = collect_process(&db).await;
            let token = kept.then_some(fence_token(&db).await);
            a.1.commit(&walk(1, &events[..3], &relays, 1_000))
                .await
                .unwrap();
            db.postgres()
                .query(
                    "SELECT pg_terminate_backend(pid) FROM pg_stat_activity \
                     WHERE datname = current_database() AND pid <> pg_backend_pid()",
                    &[],
                )
                .await
                .unwrap();

            // B opens after A's epoch 1, so it numbers its first epoch 2, as A does.
            let mut b = collect_process(&db).await;
            refuse(&db, "sightings").await;
            assert!(
                b.1.commit(&walk(2, &events[3..7], &relays, 2_000))
                    .await
                    .is_err()
            );
            allow(&db, "sightings").await;
            let foreign = journal(&db).await;
            assert_eq!(
                foreign.iter().map(|r| (r.0, r.2)).collect::<Vec<_>>(),
                [(2, 4)]
            );
            end_process(&db, b).await;

            stale_refused(
                &db,
                &mut a.1,
                &stale.epoch(&events[7..], &relays),
                token.as_deref(),
            )
            .await;
            if kept {
                // A took the lock again: the refusal is the journal row, not the lock.
                assert_eq!(lock_holders(&db).await, 1, "{stale:?}");
            }
            assert_eq!(
                ch_count(&db, "SELECT uniqExact(id) FROM events").await,
                7,
                "{stale:?}"
            );
            assert_eq!(
                pg_count(&db, "SELECT count(*) FROM batch").await,
                1,
                "{stale:?}"
            );
            end_process(&db, a).await;
            foreign_row_completes(&db, &foreign).await;
            assert_eq!(
                ch_count(
                    &db,
                    "SELECT count() FROM events LEFT ANTI JOIN sightings USING id"
                )
                .await,
                0,
                "{stale:?}"
            );
            assert_eq!(
                ch_count(&db, "SELECT count() FROM sightings FINAL").await,
                7,
                "{stale:?}"
            );
        }
    }

    // Property: a writer whose epoch transaction failed, and that sends only the transaction again, never deletes a
    // journal row of that epoch number that another writer wrote between its two tries, and does not acknowledge the
    // epoch: its retry is refused (`stale_refused`), there is no `batch` row of the epoch, the foreign row stays whole,
    // and the completion writes the sightings of its bodies. A's epoch has a journal row of its own, which the completion of
    // B took before C wrote a row of that number, or has none (the idle epoch). Source of
    // truth: the `batch` INSERT refused here, the processes B and C that take the lock after A's connection closed,
    // and `events`, `sightings`, `batch` and `epoch_journal` read with SQL.
    #[tokio::test]
    async fn transaction_retry_keeps_a_foreign_journal_row() {
        for (stale, kept) in [Stale::Bodies, Stale::Idle, Stale::ProvenanceOff]
            .into_iter()
            .flat_map(|s| [(s, false), (s, true)])
        {
            let db = TempDb::without_fsync().await;
            let relays = relays(&db, 1).await;
            let events = synthetic(10);
            let mut a = collect_process(&db).await;
            let token = kept.then_some(fence_token(&db).await);
            a.1.commit(&walk(1, &events[..3], &relays, 1_000))
                .await
                .unwrap();
            // Every ClickHouse step of A's epoch 2 is done, so its next try is the transaction alone. The failed
            // transaction closes A's connection, and with it the lock.
            let second = stale.epoch(&events[7..], &relays);
            let own = usize::from(!matches!(stale, Stale::Idle));
            refuse(&db, "batch").await;
            assert!(a.1.commit(&second).await.is_err());
            allow(&db, "batch").await;
            assert_eq!(journal(&db).await.len(), own, "{stale:?}");
            while lock_holders(&db).await > 0 {
                tokio::task::yield_now().await;
            }

            // B completes A's row, if there is one. It numbers above that row, so only C, which opens after the
            // completion, numbers its first epoch 2.
            let mut b = collect_process(&db).await;
            assert_eq!(
                b.1.complete_journal().await.unwrap().len(),
                own,
                "{stale:?}"
            );
            end_process(&db, b).await;
            let mut c = collect_process(&db).await;
            refuse(&db, "sightings").await;
            assert!(
                c.1.commit(&walk(2, &events[3..7], &relays, 2_000))
                    .await
                    .is_err()
            );
            allow(&db, "sightings").await;
            let foreign = journal(&db).await;
            assert_eq!(
                foreign.iter().map(|r| (r.0, r.2)).collect::<Vec<_>>(),
                [(2, 4)]
            );
            end_process(&db, c).await;

            stale_refused(&db, &mut a.1, &second, token.as_deref()).await;
            assert_eq!(
                pg_count(&db, "SELECT max(epoch) FROM batch").await,
                1,
                "{stale:?}"
            );
            end_process(&db, a).await;
            foreign_row_completes(&db, &foreign).await;
        }
    }

    // Property: the completion deletes only the journal row that it read. A row of that epoch number whose content
    // changed after the read (another writer took the old row and wrote its own) stays, and the completion ends with
    // `CollectLocked`; a new completion takes the row that is there. Source of truth: a second PostgreSQL session
    // that holds the row locked until the completion waits at its delete (`pg_stat_activity`), changes the row and
    // commits; `epoch_journal` read with SQL.
    #[tokio::test]
    async fn completion_keeps_a_row_written_after_its_read() {
        let db = TempDb::without_fsync().await;
        let relays = relays(&db, 1).await;
        let entries: Vec<Journaled> = walked(&synthetic(4), &relays).into_iter().collect();
        put_journal(&db, 5, i32::from(SEAL_DAY), &entries).await;
        let (other, connection) =
            tokio_postgres::connect(&db.postgres_url(), tokio_postgres::NoTls)
                .await
                .unwrap();
        tokio::spawn(connection);
        other
            .batch_execute("BEGIN; SELECT 1 FROM epoch_journal WHERE epoch = 5 FOR UPDATE")
            .await
            .unwrap();
        let mut w = collect_process(&db).await;
        let replace = async {
            while pg_count(
                &db,
                "SELECT count(*) FROM pg_stat_activity \
                 WHERE datname = current_database() AND wait_event_type = 'Lock'",
            )
            .await
                == 0
            {
                tokio::task::yield_now().await;
            }
            other
                .batch_execute("UPDATE epoch_journal SET ins = ins + 1 WHERE epoch = 5; COMMIT")
                .await
                .unwrap();
        };
        let (done, ()) = tokio::join!(w.1.complete_journal(), replace);
        let e = done.unwrap_err();
        assert!(matches!(e, bigbrotr_store::Error::CollectLocked), "{e}");
        assert_eq!(
            journal(&db).await,
            [(5, i32::from(SEAL_DAY) + 1, 4, entries)]
        );
        let done = w.1.complete_journal().await.unwrap();
        assert_eq!(
            done.iter()
                .map(|d| (d.epoch, d.sightings, d.not_found))
                .collect::<Vec<_>>(),
            [(5, 0, 4)]
        );
        assert!(journal(&db).await.is_empty());
    }

    // Property: a `prune --before` beside the completion leaves no sighting without its body and no body without its
    // sighting in the pruned month. Completed between the prune's steps 2 and 3 (the bodies still there), the
    // completion writes their sightings; the finish of the prune then pauses collect (it holds `prune_pause` and
    // writes a new fence token; that it removes nothing while the writer holds its lock is the property of
    // `ops::prune::pauses_collect`); once the writer stopped, step 3 drops the bodies and the end removes those
    // sightings. Completed after the prune, it finds no body and writes nothing. Source of truth: docs/spec/data.md#prune-restart and docs/spec/collect.md#prune-pause (the steps run after the writer
    // of collect has stopped), and `events`, `sightings`, `collect_fence` and `epoch_journal` read with SQL.
    #[tokio::test]
    async fn prune_beside_the_completion() {
        use bigbrotr_store::ops::Hooks;
        use bigbrotr_store::ops::prune::{self, History, Month};
        let month = Month::parse("2023-12").unwrap();
        for between in [true, false] {
            let db = TempDb::without_fsync().await;
            let relays = relays(&db, 2).await;
            let events = synthetic(20);
            refuse(&db, "sightings").await;
            assert!(
                db.writer()
                    .await
                    .commit(&walk(1, &events, &relays, 1_000))
                    .await
                    .is_err()
            );
            allow(&db, "sightings").await;
            // Collect is stopped while the prune starts: with the lock held its end would wait for an epoch.
            if between {
                prune::before_with(db.store(), month, History::LiveOnly, Hooks::killed(2))
                    .await
                    .unwrap();
            } else {
                prune::before(db.store(), month, History::LiveOnly, Some("2023-12"), false)
                    .await
                    .unwrap();
            }
            let collect = db.store_as("collect").await;
            let mut w = collect
                .collect_writers(collect.collect_lock().await.unwrap())
                .await
                .unwrap()
                .live;
            let done = if between {
                let done = w.complete_journal().await.unwrap();
                let token = fence_token(&db).await;
                let store = db.store_as("bigbrotr").await;
                let mut run = tokio::spawn(async move { prune::finish_running(&store).await });
                let paused = async {
                    while !(prune::pause_held(db.store()).await.unwrap()
                        && fence_token(&db).await != token)
                    {}
                };
                tokio::select! {
                    r = tokio::time::timeout(Duration::from_secs(600), paused) => r.unwrap(),
                    r = &mut run => panic!("the finish ended beside a writer that holds its lock: {r:?}"),
                }
                // Collect closes its writer at the pause, which frees the lock.
                drop(w);
                assert_eq!(run.await.unwrap().unwrap().len(), 1);
                done
            } else {
                w.complete_journal().await.unwrap()
            };
            let (written, not_found) = if between { (40, 0) } else { (0, 20) };
            assert_eq!(
                (done[0].sightings, done[0].not_found),
                (written, not_found),
                "between {between}"
            );
            assert_eq!(ch_count(&db, "SELECT count() FROM events").await, 0);
            assert_eq!(ch_count(&db, "SELECT count() FROM sightings").await, 0);
            assert!(journal(&db).await.is_empty());
            db.known_by_the_rule().await;
        }
    }

    /// The relays of the random epochs.
    const RELAYS: usize = 10;
    /// The months of the random epochs: two hot, five cold.
    const RANDOM_MONTHS: [u32; 7] = [
        202_612, 202_611, 202_301, 202_302, 202_303, 202_304, 202_305,
    ];
    /// The steps that a random epoch can refuse, in the order of the chain.
    const FAULTS: [&str; 7] = [
        "by_arrival",
        "events",
        "sightings",
        "id_index",
        "tags",
        "sessions",
        "batch",
    ];

    /// The draws of the random epochs, other ones in each run (`rounds::seed`).
    fn draws() -> TestRunner {
        TestRunner::new(Config {
            rng_seed: RngSeed::Fixed(rounds::seed()),
            ..Config::default()
        })
    }

    /// A step of a random epoch, in the order the chain receives it.
    #[derive(Clone, Debug)]
    enum Op {
        /// A new event of a month, from a relay.
        Copy(usize, usize),
        /// One of the 4 newest events again, often still in a cold buffer, from the relay this many places after the
        /// one that brought it: a copy, or a `neg` announcement when true.
        Again(prop::sample::Index, usize, bool),
        /// The clock goes into this month, which is hot then, or back.
        Hot(Option<usize>),
    }

    fn op() -> impl Strategy<Value = Op> {
        prop_oneof![
            3 => (0..RELAYS, 0..RANDOM_MONTHS.len()).prop_map(|(k, m)| Op::Copy(k, m)),
            3 => (any::<prop::sample::Index>(), 1..RELAYS, any::<bool>())
                .prop_map(|(i, off, neg)| Op::Again(i, off, neg)),
            2 => prop::option::of(2..RANDOM_MONTHS.len()).prop_map(Op::Hot),
        ]
    }

    /// One random epoch. An insert costs the same for one row as for many, so an epoch carries several bursts of rows
    /// and refuses several steps; an epoch with no burst shows what the epoch before it, or a crash, left.
    #[derive(Clone, Debug)]
    struct Random<T> {
        /// Each burst: its steps, then its session rows, each drawn as a `T`.
        bursts: Vec<(Vec<Op>, Vec<T>)>,
        advance_ms: i64,
        faults: Vec<&'static str>,
        crash: bool,
    }

    fn random<T: Clone + std::fmt::Debug>(
        sessions: impl Strategy<Value = Vec<T>>,
    ) -> impl Strategy<Value = Random<T>> {
        let burst = (prop::collection::vec(op(), 0..20), sessions);
        (
            prop_oneof![1 => Just(Vec::new()), 3 => prop::collection::vec(burst, 0..6)],
            prop_oneof![Just(2_000i64), 0..400_000i64],
            prop::sample::subsequence(FAULTS.to_vec(), 0..=3),
            prop::bool::weighted(0.2),
        )
            .prop_map(|(bursts, advance_ms, faults, crash)| Random {
                bursts,
                advance_ms,
                faults,
                crash,
            })
    }

    /// A row that the random epochs sent: its id, relay, receive time, and whether a crash lost it.
    struct Sent {
        id: String,
        relay: usize,
        recv: i64,
        lost: bool,
    }

    async fn refuse_step(db: &TempDb, step: &str, on: bool) {
        match (step, on) {
            ("batch", true) => db.refuse_insert_postgres("batch").await,
            ("batch", false) => db.allow_insert_postgres("batch").await,
            (table, true) => db
                .clickhouse()
                .query(&format!(
                    "ALTER TABLE {table} ADD CONSTRAINT refuse CHECK 0"
                ))
                .execute()
                .await
                .unwrap(),
            (table, false) => db
                .clickhouse()
                .query(&format!("ALTER TABLE {table} DROP CONSTRAINT refuse"))
                .execute()
                .await
                .unwrap(),
        }
    }

    /// A final row of `sessions`, its times in Unix ms.
    #[derive(clickhouse::Row, serde::Deserialize)]
    struct Final {
        id: u64,
        relay: u32,
        started_ms: i64,
        ended_ms: i64,
    }

    /// A row of `cursor`: relay, `pos`, `pinned`.
    type CursorRow = (u32, Option<i64>, Option<i64>);

    /// What the random epochs left on the engines, read at once, with no writer at work.
    struct Facts {
        /// The keys `(id, relay)` of `sightings`, the id as upper hex, each with whether `events` holds its body.
        present: BTreeMap<(String, u32), bool>,
        finals: Vec<Final>,
        cursors: Vec<CursorRow>,
        /// The `w` of the newest `batch` row, 0 before the first.
        w: i64,
    }

    impl Facts {
        async fn read(db: &TempDb) -> Facts {
            let present = db
                .clickhouse()
                .query(
                    "SELECT DISTINCT hex(id), relay, (created_at, id) IN (SELECT created_at, id FROM events) \
                     FROM sightings",
                )
                .fetch_all::<(String, u32, bool)>();
            let finals = db
                .clickhouse()
                .query(
                    "SELECT id, relay, toUnixTimestamp64Milli(started) AS started_ms, \
                       toUnixTimestamp64Milli(ended) AS ended_ms \
                     FROM sessions FINAL WHERE status != 'open'",
                )
                .fetch_all::<Final>();
            let cursors = async {
                db.postgres()
                    .query("SELECT relay, pos, pinned FROM cursor", &[])
                    .await
                    .unwrap()
                    .iter()
                    .map(|r| {
                        let relay = u32::try_from(r.get::<_, i32>(0)).unwrap();
                        (relay, r.get(1), r.get(2))
                    })
                    .collect()
            };
            let w = pg_count(
                db,
                "SELECT coalesce((SELECT (extract(epoch FROM w) * 1000)::bigint FROM batch \
                 ORDER BY epoch DESC LIMIT 1), 0)",
            );
            let (present, finals, cursors, w) = tokio::join!(present, finals, cursors, w);
            let present = present.unwrap().into_iter();
            Facts {
                present: present
                    .map(|(id, relay, body)| ((id, relay), body))
                    .collect(),
                finals: finals.unwrap(),
                cursors,
                w,
            }
        }

        fn cursor(&self, relay: RelayId) -> (Option<i64>, Option<i64>) {
            self.cursors
                .iter()
                .find(|c| c.0 == relay.0)
                .map_or((None, None), |c| (c.1, c.2))
        }

        /// Three invariants of docs/spec/data.md#write-chain: each sighting has its body; a `pos` lies at or before W;
        /// no final row ends after W. The
        /// last one only when the newest epoch is acknowledged: its final rows are written before its W.
        fn assert_invariants(&self, acked: bool, at: &str) {
            for (key, body) in &self.present {
                assert!(*body, "{at}: the sighting {key:?} has no body");
            }
            for (relay, pos, _) in &self.cursors {
                assert!(
                    pos.is_none_or(|pos| pos <= self.w),
                    "{at}: the cursor of relay {relay} at {pos:?} is after W {}",
                    self.w
                );
            }
            for f in &self.finals {
                assert!(
                    !acked || f.ended_ms <= self.w,
                    "{at}: the final row {} ends at {}, after W {}",
                    f.id,
                    f.ended_ms,
                    self.w
                );
            }
        }
    }

    /// Sends `epoch` once for each step of `faults`, refused at that step, with `check` after each try and whether it
    /// was acknowledged all the same: a step with no row refuses nothing. The next try goes on where the last one was
    /// refused. Returns how many tries failed.
    async fn refused(
        db: &TempDb,
        w: &mut Writer,
        epoch: &Epoch,
        faults: &[&str],
        mut check: impl FnMut(&Facts, bool),
    ) -> usize {
        let mut failed = 0;
        for step in faults {
            refuse_step(db, step, true).await;
            let acked = w.commit(epoch).await.is_ok();
            check(&Facts::read(db).await, acked);
            refuse_step(db, step, false).await;
            failed += usize::from(!acked);
        }
        failed
    }

    /// The highest epoch number that a dead writer used. Above it, the next writer completes no journal row of the cut
    /// epoch, and no writer commits an epoch of its number.
    async fn last_number(db: &TempDb) -> u64 {
        let last = pg_count(
            db,
            "SELECT greatest((SELECT coalesce(max(epoch), 0) FROM batch), \
             (SELECT coalesce(max(epoch), 0) FROM epoch_journal))",
        );
        u64::try_from(last.await).unwrap()
    }

    /// Commits epochs from `number` on until no row is cold or held. At least one: after a crash in the last round, the
    /// first epoch of the new writer clears `pinned`.
    async fn drain(w: &mut Writer, cold: &mut Cold, mut number: u64, now: i64, recv: i64) {
        loop {
            let mut epoch = testkit::epoch(number);
            cold.fill(&mut epoch, now, true);
            testkit::seal(&mut epoch, now, recv);
            w.commit(&epoch).await.unwrap();
            if cold.is_empty() {
                break;
            }
            number += 1;
        }
    }

    /// The checks of a random epoch, after a refused commit and after an acknowledged one: no final row before a row
    /// of its relay received in its window; after an acknowledgement, each `pinned` is the oldest row of its relay that is neither in the record
    /// nor lost; and the invariants of `Facts`.
    fn random_checks(facts: &Facts, relays: &[RelayId], sent: &[Sent], acked: bool, at: &str) {
        // The receive times of the rows of each relay that are not in the record, each with whether a crash lost it.
        let mut absent: Vec<Vec<(i64, bool)>> = vec![Vec::new(); relays.len()];
        for s in sent {
            let key = (s.id.clone(), relays[s.relay].0);
            if !facts.present.contains_key(&key) {
                absent[s.relay].push((s.recv, s.lost));
            }
        }
        for (relay, rows) in relays.iter().zip(&absent) {
            for f in facts.finals.iter().filter(|f| f.relay == relay.0) {
                for (recv, _) in rows {
                    assert!(
                        !(f.started_ms..f.ended_ms).contains(recv),
                        "{at}: the final row {} of {relay:?}, which ends at {}, before its row at {recv}",
                        f.id,
                        f.ended_ms
                    );
                }
            }
            if acked {
                let oldest = rows.iter().filter(|r| !r.1).map(|r| r.0).min();
                let pinned = facts.cursor(*relay).1;
                assert_eq!(pinned, oldest, "{at}: the pinned time of {relay:?}");
            }
        }
        facts.assert_invariants(acked, at);
    }

    // Property: the order of `cold_flush_and_session_order` over random epochs (`rounds::rounds`) of hot and cold rows,
    // known copies and `neg` announcements of earlier events, sessions and moves, with months that the clock turns hot
    // and cold inside an epoch, up to three refused steps and some crashes: a final row is never in the record before a
    // row of its relay received in its window, `pinned` is the receive time of the oldest row of its relay not in the
    // record, no session ends beyond W, no cursor is beyond the record and no sighting is without its body; at the end
    // `doctor` finds nothing broken. Source of truth: the rows the test sent, the rows read by SQL with the rules of
    // docs/spec/data.md#write-chain, and `bigbrotr doctor` (lane store-ops).
    #[tokio::test]
    async fn random_epochs() {
        let db = TempDb::without_fsync().await;
        let relays = relays(&db, RELAYS).await;
        let starts = month_starts(&db, &RANDOM_MONTHS).await;
        let base = synthetic(1).remove(0);
        let (mut w, mut cold) = random_writer(&db).await;
        let mut runner = draws();
        // Per relay: whether its open session ends, or one opens.
        let strategy = random(prop::collection::vec(any::<bool>(), RELAYS));
        let mut sent: Vec<Sent> = Vec::new();
        // The `neg` announcements.
        let mut announced = 0;
        // Each event sent new, and the relay that brought it.
        let mut bodies: Vec<(Event, usize)> = Vec::new();
        let mut map = Recent::default();
        let mut open: [Option<(u64, i64)>; RELAYS] = [None; RELAYS];
        // As collect takes them: `doctor` holds the ids of `sessions` against the sequence.
        let mut ids = w.session_ids();
        let (mut now, mut recv, mut number) = (CLOCK0, RECV0, 0);
        let mut failed = 0;
        // Not 40: the rarest seeded bug, a `pinned` time that no epoch clears after a crash, comes up once in 10 rounds
        // (16 seeds, the latest in round 20); a buffer that waits while its month is hot, once in 5.
        let rounds = rounds::rounds(80);
        for step in 0..rounds {
            let c = strategy.new_tree(&mut runner).unwrap().current();
            let at = format!("step {step}: {c:?}");
            let before = sent.len();
            number += 1;
            now += c.advance_ms;
            let mut clock = now;
            let mut epoch = testkit::epoch(number);
            for (ops, sessions) in &c.bursts {
                for op in ops {
                    let (e, k, neg) = match op {
                        &Op::Copy(k, m) => {
                            let e = month_event(&base, starts[m], bodies.len(), 40);
                            bodies.push((e.clone(), k));
                            (e, k, false)
                        }
                        Op::Again(i, off, neg) if !bodies.is_empty() => {
                            let (e, first) =
                                &bodies[bodies.len() - 1 - i.index(bodies.len().min(4))];
                            (e.clone(), (first + off) % RELAYS, *neg)
                        }
                        Op::Again(..) => continue,
                        &Op::Hot(month) => {
                            clock = month.map_or(now, |m| second_ms(starts[m]));
                            continue;
                        }
                    };
                    // A relay that already has a sighting of the id, not lost, adds no row.
                    let id = id_hex(&e);
                    if sent.iter().any(|s| s.id == id && s.relay == k && !s.lost) {
                        continue;
                    }
                    let relay = relays[k];
                    recv += 1;
                    if neg {
                        let Some(known) = map.known_id(&e.id) else {
                            continue;
                        };
                        cold.announced(&mut epoch, known, relay, Access::Anon, recv, clock);
                        announced += 1;
                    } else {
                        let a = known_copy(&e, relay, recv);
                        let seen = map.enter(&a, number);
                        cold.copy(&mut epoch, a, seen, permit(), clock);
                    }
                    sent.push(Sent {
                        id,
                        relay: k,
                        recv,
                        lost: false,
                    });
                }
                for k in (0..RELAYS).filter(|&k| sessions[k]) {
                    recv += 1;
                    let Some((id, started)) = open[k].take() else {
                        let id = ids.next().await.unwrap().0;
                        open[k] = Some((id, recv));
                        let row = SessionRow {
                            started_ms: recv,
                            ..session(id, relays[k], 0, 1, Status::Open)
                        };
                        cold.session(&mut epoch, row, Change::Keep);
                        continue;
                    };
                    let t_from = 1_700_000_000 + id;
                    let row = SessionRow {
                        started_ms: started,
                        ended_ms: recv,
                        ..session(id, relays[k], t_from, t_from + 1, Status::Ok)
                    };
                    cold.session(&mut epoch, row, Change::Keep);
                }
            }
            cold.fill(&mut epoch, now, false);
            testkit::seal(&mut epoch, now, recv);
            failed += refused(&db, &mut w, &epoch, &c.faults, |facts, acked| {
                random_checks(facts, &relays, &sent, acked, &at);
            })
            .await;
            // A run can draw no crash, and a crash can lose no row: until one did, the first epoch of the second half
            // that has rows of its own and no refused step crashes too.
            let due = step >= rounds / 2 && !sent.iter().any(|s| s.lost);
            if c.crash || due && c.faults.is_empty() && sent.len() > before {
                // The writer dies with the sealed epoch and the cold rows: what the record lacks now is lost.
                let present = Facts::read(&db).await.present;
                for s in &mut sent {
                    s.lost = !present.contains_key(&(s.id.clone(), relays[s.relay].0));
                }
                drop((w, cold));
                (w, cold) = random_writer(&db).await;
                ids = w.session_ids();
                map = Recent::default();
                w.close_open_sessions().await.unwrap();
                open = [None; RELAYS];
                let facts = Facts::read(&db).await;
                random_checks(&facts, &relays, &sent, false, &at);
                number = last_number(&db).await;
                continue;
            }
            w.commit(&epoch).await.unwrap();
            let facts = Facts::read(&db).await;
            random_checks(&facts, &relays, &sent, true, &at);
        }
        drain(&mut w, &mut cold, number + 1, now, recv).await;
        let facts = Facts::read(&db).await;
        random_checks(&facts, &relays, &sent, true, "drained");
        assert_eq!(broken(&db).await, []);
        assert!(sent.iter().any(|s| s.lost), "no crash lost a row");
        assert!(sent.len() > bodies.len(), "no event came again");
        assert!(announced > 0, "no neg announcement");
        assert!(failed > 0, "no refused step");
    }

    /// The live `pos` of `relay` by SQL: `None` with no position or no cursor row.
    async fn live_pos(db: &TempDb, relay: RelayId) -> Option<i64> {
        db.postgres()
            .query_opt(
                "SELECT pos FROM cursor WHERE relay = $1",
                &[&i32::try_from(relay.0).unwrap()],
            )
            .await
            .unwrap()
            .and_then(|r| r.get(0))
    }

    /// The status of session `id` by SQL as the user `reader`; "none" before its first row.
    async fn status_read(db: &TempDb, id: u64) -> String {
        db.clickhouse_as(&db.reader().await)
            .query("SELECT toString(status) FROM sessions FINAL WHERE id = ?")
            .bind(id)
            .fetch_optional::<String>()
            .await
            .unwrap()
            .unwrap_or_else(|| "none".to_owned())
    }

    /// The open row of live session `id` of `relay`.
    fn live_open(id: u64, relay: RelayId) -> SessionRow {
        SessionRow {
            method: SessionMethod::Live,
            started_ms: RECV0 - 10_000,
            ..session(id, relay, 0, 0, Status::Open)
        }
    }

    /// The final row of live session `id` of `relay`, ended at `ended`.
    fn live_final(id: u64, relay: RelayId, ended: i64) -> SessionRow {
        SessionRow {
            ended_ms: ended,
            status: Status::Ok,
            ..live_open(id, relay)
        }
    }

    // Property: the moves of one live `pos` that wait for the cold rows of their relay are written in the order in
    // which collect sent them, not in the order of their `ended`. A gap start t1, its answer (a clear) and a new gap
    // start t2 with the earliest `ended`, held by one cold row and released in one epoch, leave `pos` = t2; t1 and the
    // clear alone leave NULL. When the cold wait of t2 ends first (`pinned` moves past its `ended` and past the one of
    // t1, not past the clear's), t1 is written and t2 is not; the clean stop then writes the clear and t2, and `pos` is
    // t2. A history row of the relay, held by the same cold row, does not hold its live rows. Race: the cold wait ends
    // in another order than the reports, and the stop comes while two rows are held. Restricted: the writer is the user
    // `collect`; the sessions are read as the user `reader`. Source of truth: the order of the rows that the test sent
    // (docs/spec/flow.md#move-order), the `cursor` rows read by SQL, and the invariants of `bigbrotr doctor` (lane
    // store-ops).
    #[tokio::test]
    async fn held_moves_keep_order() {
        let db = TempDb::without_fsync().await;
        let r = relays(&db, 3).await;
        let months = vec![202_305, 202_304];
        let mut f = Feed {
            starts: month_starts(&db, &months).await,
            months,
            base: synthetic(1).remove(0),
            n: 0,
            recv: RECV0,
        };
        let mut run = Run::start(&db, CLOCK0, COLD_QUOTA_MAX).await;
        let t0 = run.clock.now();
        let (t1, t2) = (RECV0 - 2_000, RECV0 - 1_000);

        // One epoch: r[0] sends t1, a clear and t2, whose end is the earliest; r[1] sends t1 and a clear. A cold row
        // of each relay, received before every end, holds them.
        for &relay in &r[..2] {
            run.send(f.copy(relay, 202_305, 10).0).await;
        }
        let ends = [f.recv + 30, f.recv + 20, f.recv + 10];
        let moves = [Change::Set(t1), Change::Clear, Change::Set(t2)];
        let mut ids = Vec::new();
        for (k, &relay) in r[..2].iter().enumerate() {
            for (i, (&ended, &pos)) in ends.iter().zip(&moves).enumerate().take(3 - k) {
                let id = 10 * (u64::try_from(k).unwrap() + 1) + u64::try_from(i).unwrap();
                run.send(Item::Session(
                    live_open(id, relay),
                    Stream::Live,
                    Change::Keep,
                ))
                .await;
                run.send(Item::Session(
                    live_final(id, relay, ended),
                    Stream::Live,
                    pos,
                ))
                .await;
                ids.push(id);
            }
        }
        run.send(Item::Watermark(f.recv + 1_000)).await;
        run.epoch().await;
        for &relay in &r[..2] {
            assert_eq!(live_pos(&db, relay).await, None);
        }
        for &id in &ids {
            assert_eq!(status_read(&db, id).await, "open");
        }
        run.epoch_at(t0 + 300_000).await;
        assert_eq!(live_pos(&db, r[0]).await, Some(t2));
        assert_eq!(live_pos(&db, r[1]).await, None);
        for &id in &ids {
            assert_eq!(status_read(&db, id).await, "ok");
        }

        // r[2]: x1 in a month that goes out first, x2 in one that goes out 100 s later. The history row ends after
        // x2, then t1 ends between x1 and x2, the clear after x2, t2 between x1 and t1.
        let t = run.clock.now();
        let (first, x1) = f.copy(r[2], 202_305, 10);
        run.send(first).await;
        run.epoch_at(t + 100_000).await;
        f.recv += 100;
        let (second, x2) = f.copy(r[2], 202_304, 10);
        run.send(second).await;
        let t_from = 1_700_000_000;
        let history_row = |status| SessionRow {
            started_ms: x1 - 1,
            ended_ms: if status == Status::Open { 0 } else { x2 + 5 },
            ..session(40, r[2], t_from, t_from + 10, status)
        };
        run.send(Item::Session(
            history_row(Status::Open),
            Stream::History,
            Change::Keep,
        ))
        .await;
        run.send(Item::Session(
            history_row(Status::Ok),
            Stream::History,
            Change::Keep,
        ))
        .await;
        for (id, ended, pos) in [
            (41, x1 + 20, Change::Set(t1)),
            (42, x2 + 10, Change::Clear),
            (43, x1 + 10, Change::Set(t2)),
        ] {
            run.send(Item::Session(
                live_open(id, r[2]),
                Stream::Live,
                Change::Keep,
            ))
            .await;
            run.send(Item::Session(
                live_final(id, r[2], ended),
                Stream::Live,
                pos,
            ))
            .await;
        }
        run.send(Item::Watermark(x2 + 1_000)).await;
        run.epoch_at(t + 300_000).await;
        assert_eq!(pinned_of(&db, r[2]).await, Some(x2));
        assert_eq!(live_pos(&db, r[2]).await, Some(t1));
        let statuses = [
            status_read(&db, 40).await,
            status_read(&db, 41).await,
            status_read(&db, 42).await,
            status_read(&db, 43).await,
        ];
        assert_eq!(statuses, ["open", "ok", "open", "open"]);

        run.stop().await;
        assert_eq!(live_pos(&db, r[2]).await, Some(t2));
        assert_eq!(pinned_of(&db, r[2]).await, None);
        for id in 40..44 {
            assert_eq!(status_read(&db, id).await, "ok", "{id}");
        }
        assert_eq!(broken(&db).await, []);
    }

    /// The changes that the test sent for the `pos` of one relay, in order, each with the session whose final row brings it,
    /// and how many of them are committed.
    #[derive(Default)]
    struct Column {
        sent: Vec<(u64, Option<i64>)>,
        committed: usize,
    }

    impl Column {
        /// The committed value `value` is the last committed change, NULL before the first. An acknowledged epoch
        /// (`acked`) commits the changes of the final rows it wrote, so then the final rows in the record are an
        /// unbroken first part of those sent.
        fn check(&mut self, finals: &BTreeSet<u64>, value: Option<i64>, acked: bool, what: &str) {
            if acked {
                let written = |c: &(u64, Option<i64>)| finals.contains(&c.0);
                self.committed = self.sent.iter().take_while(|c| written(c)).count();
                if let Some(c) = self.sent[self.committed..].iter().find(|c| written(c)) {
                    let first = self.sent[self.committed];
                    panic!("{what}: the change {c:?} passed {first:?}, sent before it");
                }
            }
            let last = self.sent[..self.committed].last().and_then(|c| c.1);
            assert_eq!(value, last, "{what}, after {} changes", self.committed);
        }

        /// A crash: the changes after the committed one are lost.
        fn crashed(&mut self) {
            self.sent.truncate(self.committed);
        }
    }

    /// A final row of a random epoch: (relay, what, how far its `ended` lies before the newest receive time). What: 0 a
    /// live gap start, 1 a live clear, 2 a history session, which changes nothing.
    fn finals() -> impl Strategy<Value = Vec<(usize, u8, i64)>> {
        prop::collection::vec((0..RELAYS, 0..3u8, 0..40i64), 0..16)
    }

    // Property: over random epochs (`rounds::rounds`) of hot and cold rows, with up to three refused steps and some
    // crashes, final rows that change the live `pos` (each set with its own value, or a clear) beside rows of history,
    // whose `ended` lies up to 40 ms before the newest row (so a later row often has the earlier `ended`, and rows wait
    // for cold rows), the final rows in the record that change a `pos` are for each relay an unbroken first part of
    // those sent, and its committed value is the change of the last of them, so it never goes back to an earlier
    // change; after the last epoch, with no row held, it is the last change sent. A crash loses only the changes after
    // the committed one. No session ends beyond W, no cursor is beyond the record and no sighting is without its body;
    // at the end `doctor` finds nothing broken. Restricted: the writer is the user `collect`. Source of truth: the list
    // of changes that the test sent, in its order (docs/spec/flow.md#move-order), against the `sessions` and `cursor`
    // rows read by SQL; the rows read by SQL with the rules of docs/spec/data.md#write-chain, and `bigbrotr doctor`
    // (lane store-ops).
    #[tokio::test]
    async fn moves_never_go_back() {
        let db = TempDb::without_fsync().await;
        let relays = relays(&db, RELAYS).await;
        let starts = month_starts(&db, &RANDOM_MONTHS).await;
        let base = synthetic(1).remove(0);
        let (mut w, mut cold) = random_writer(&db).await;
        let mut runner = draws();
        let strategy = random(finals());
        let mut live: [Column; RELAYS] = Default::default();
        let mut last_end = [i64::MIN; RELAYS];
        let (mut bodies, mut crashes, mut passed, mut behind, mut failed) =
            (Vec::new(), 0, 0, 0, 0);
        let mut ids = w.session_ids();
        let (mut now, mut recv, mut number, mut t_from) = (CLOCK0, RECV0, 0, 1_700_000_000);

        // Checks each column against the changes sent, and the invariants of `Facts`.
        let check = |facts: &Facts, live: &mut [Column], acked: bool, at: &str| {
            let finals = facts.finals.iter().map(|f| f.id).collect();
            for (k, &relay) in relays.iter().enumerate() {
                let (pos, _) = facts.cursor(relay);
                live[k].check(&finals, pos, acked, &format!("{at}: live {k}"));
            }
            facts.assert_invariants(acked, at);
        };

        // Not 40: a held live row that passes an earlier one of its cursor, seeded, comes up once in 8 rounds (16 seeds,
        // the latest in round 21).
        let rounds = rounds::rounds(80);
        for step in 0..rounds {
            let c = strategy.new_tree(&mut runner).unwrap().current();
            let at = format!("step {step}: {c:?}");
            number += 1;
            now += c.advance_ms;
            let mut clock = now;
            let mut epoch = testkit::epoch(number);
            for (ops, finals) in &c.bursts {
                for op in ops {
                    let (e, k) = match op {
                        &Op::Copy(k, m) => {
                            let e = month_event(&base, starts[m], bodies.len(), 40);
                            bodies.push((e.clone(), k));
                            (e, k)
                        }
                        Op::Again(i, off, _) if !bodies.is_empty() => {
                            let (e, first) =
                                &bodies[bodies.len() - 1 - i.index(bodies.len().min(4))];
                            (e.clone(), (first + off) % RELAYS)
                        }
                        Op::Again(..) => continue,
                        &Op::Hot(month) => {
                            clock = month.map_or(now, |m| second_ms(starts[m]));
                            continue;
                        }
                    };
                    recv += 1;
                    let a = known_copy(&e, relays[k], recv);
                    cold.copy(&mut epoch, a, Seen::New, permit(), clock);
                }
                for &(k, what, back) in finals {
                    recv += 1;
                    let id = ids.next().await.unwrap().0;
                    let ended = recv - back;
                    if what == 2 {
                        t_from += 1;
                        let row = SessionRow {
                            started_ms: ended - 1,
                            ended_ms: ended,
                            ..session(id, relays[k], t_from, t_from + 1, Status::Ok)
                        };
                        cold.session(&mut epoch, row, Change::Keep);
                        continue;
                    }
                    if ended < last_end[k] {
                        passed += 1;
                    }
                    last_end[k] = last_end[k].max(ended);
                    let pos = if what == 0 {
                        Change::Set(recv)
                    } else {
                        Change::Clear
                    };
                    let row = SessionRow {
                        started_ms: ended - 1,
                        ..live_final(id, relays[k], ended)
                    };
                    cold.session(&mut epoch, row, pos);
                    live[k].sent.push((id, (what == 0).then_some(recv)));
                }
            }
            cold.fill(&mut epoch, now, false);
            testkit::seal(&mut epoch, now, recv);
            failed += refused(&db, &mut w, &epoch, &c.faults, |facts, acked| {
                check(facts, &mut live, acked, &at);
            })
            .await;
            // A run can draw no crash, so one crash is sure.
            if c.crash || crashes == 0 && step == rounds / 2 {
                // The writer dies with the sealed epoch and its held rows: the changes not committed are lost.
                let facts = Facts::read(&db).await;
                check(&facts, &mut live, false, &at);
                for col in &mut live {
                    col.crashed();
                }
                crashes += 1;
                drop((w, cold));
                (w, cold) = random_writer(&db).await;
                ids = w.session_ids();
                number = last_number(&db).await;
                continue;
            }
            w.commit(&epoch).await.unwrap();
            let facts = Facts::read(&db).await;
            check(&facts, &mut live, true, &at);
            behind += live
                .iter()
                .filter(|col| col.committed < col.sent.len())
                .count();
        }
        drain(&mut w, &mut cold, number + 1, now, recv).await;
        let facts = Facts::read(&db).await;
        check(&facts, &mut live, true, "drained");
        for (k, col) in live.iter().enumerate() {
            assert_eq!(col.committed, col.sent.len(), "column {k}: {:?}", col.sent);
        }
        assert_eq!(broken(&db).await, []);
        assert!(crashes > 0, "no crash");
        assert!(failed > 0, "no refused step");
        assert!(
            passed > 0,
            "no live row with an earlier end than a row sent before it"
        );
        assert!(behind > 0, "no acknowledgement with a change still held");
    }
}
