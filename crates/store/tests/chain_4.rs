//! The writer and the chain on the engines of compose.yaml (docs/spec/flow.md#epoch, docs/spec/data.md#write-chain).
//! The checks are SQL written here from the rules of docs/spec/data.md, never read from the writer.
//! One of the binaries `chain_1` to `chain_4` (#1586); their shared helpers are in `chain_common`.
#![allow(clippy::unwrap_used, clippy::panic)]

mod chain_common;
#[path = "../../replay/tests/common/rounds.rs"]
mod rounds;

use std::collections::HashSet;

use bigbrotr_core::session::Status;
use bigbrotr_core::{Access, Event, RelayId};
use bigbrotr_replay::fixtures::synthetic;
use bigbrotr_store::dedupe::Seen;
use bigbrotr_store::testkit::{self, TempDb};
use bigbrotr_store::writer::{Change, CursorMove, Epoch, SessionMethod, SessionRow, Stream};
use sha2::{Digest, Sha256};

use chain_common::*;

mod chain {
    use std::collections::{BTreeMap, BTreeSet};
    use std::time::Duration;

    use bigbrotr_store::chain::{COLD_QUOTA_MAX, Inputs, Item};
    use bigbrotr_store::dedupe::Map;
    use bigbrotr_store::pg::rows::wanted;
    use bigbrotr_store::testkit::Manual;
    use bigbrotr_store::writer::{Hot, Writer};
    use proptest::prelude::*;
    use proptest::strategy::ValueTree;
    use proptest::test_runner::{Config, RngSeed, TestRunner};

    use super::*;

    /// One journal entry as docs/spec/data.md#postgresql lays out `epoch_journal.rows`: kind, pubkey, created_at, id,
    /// relay, method, first_seen (ms).
    type Journaled = (u16, [u8; 32], u64, [u8; 32], u32, i8, i64);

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
                assert_eq!(bytes.len() % 87, 0, "a row of {} bytes", bytes.len());
                let entries = bytes
                    .chunks(87)
                    .map(|b| {
                        (
                            u16::from_le_bytes(b[0..2].try_into().unwrap()),
                            b[2..34].try_into().unwrap(),
                            u64::from_le_bytes(b[34..42].try_into().unwrap()),
                            b[42..74].try_into().unwrap(),
                            u32::from_le_bytes(b[74..78].try_into().unwrap()),
                            i8::from_le_bytes(b[78..79].try_into().unwrap()),
                            i64::from_le_bytes(b[79..87].try_into().unwrap()),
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
        for (kind, pubkey, created_at, id, relay, method, first_seen) in entries {
            out.extend_from_slice(&kind.to_le_bytes());
            out.extend_from_slice(pubkey);
            out.extend_from_slice(&created_at.to_le_bytes());
            out.extend_from_slice(id);
            out.extend_from_slice(&relay.to_le_bytes());
            out.extend_from_slice(&method.to_le_bytes());
            out.extend_from_slice(&first_seen.to_le_bytes());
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

    /// The sightings that `walk` gives `events` from `relays`: method `req` (2), received at its receive time.
    fn walked(events: &[Event], relays: &[RelayId]) -> BTreeSet<Journaled> {
        let mut out = BTreeSet::new();
        for (i, e) in events.iter().enumerate() {
            for (k, r) in relays.iter().enumerate() {
                let recv = 1_796_860_000_000 + i64::try_from(i * 10 + k).unwrap();
                out.insert((e.kind.0, e.pubkey.0, e.created_at, e.id.0, r.0, 2, recv));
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
            .map(|(kind, _, created_at, id, relay, method, seen)| {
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
    // relay, method, first_seen, and the epoch's `ins`; a sighting of an id stored by an earlier epoch is not in it. A
    // second try of the same epoch leaves the same one row. After the transaction no row is left, and none after the
    // epoch is sent again after its ack. An epoch with no body row, and an epoch with provenance `off` (bodies, no
    // sighting), held after the same step, write none.
    // Source of truth: the layout of docs/spec/data.md#postgresql, decoded here, and the copies the test made.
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
        for epoch in [&known, &off] {
            assert!(w.commit(epoch).await.is_err());
            assert!(journal(&db).await.is_empty(), "epoch {}", epoch.number());
        }
        assert_eq!(ch_count(&db, "SELECT uniqExact(id) FROM events").await, 80);
        allow(&db, "sessions").await;
        w.commit(&known).await.unwrap();
        w.commit(&off).await.unwrap();
        assert!(journal(&db).await.is_empty());
    }

    // Property: `complete_journal` writes the sightings of the bodies that `events` holds, with the journaled `ins`,
    // relay, method and first_seen, one row per key at its earliest first_seen (the row holds one key twice), and none
    // of a body not stored; it returns per epoch the sightings written and the bodies not found, and the row is gone.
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
                bytes[..170].to_vec(),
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
        // A relay that the registry does not hold: the rows before it complete, its row stays.
        put_journal(&db, 14, i32::from(SEAL_DAY), &[stray]).await;
        let e = db.writer().await.complete_journal().await.unwrap_err();
        assert!(
            matches!(e, bigbrotr_store::Error::NoRelay { relay: 999 }),
            "{e}"
        );
        assert_eq!(
            journal(&db).await.iter().map(|r| r.0).collect::<Vec<_>>(),
            [14]
        );
        assert_eq!(ch_count(&db, "SELECT count() FROM sightings").await, 2);
        assert_eq!(sightings_without_event(&db).await, 0);
    }

    async fn journal_count(db: &TempDb) -> i64 {
        pg_count(db, "SELECT count(*) FROM epoch_journal").await
    }

    /// The number of the one epoch that `chain::run` of `w` seals at `at`, with a copy of `e` in it.
    async fn one_epoch(w: Writer, e: &Event, relay: RelayId, at: i64) -> u64 {
        let w = w.with_inputs(Inputs {
            clock: std::sync::Arc::new(Manual::new(at)),
            ..Inputs::default()
        });
        let (tx, rx) = tokio::sync::mpsc::channel(4);
        let (acks, ack) = tokio::sync::watch::channel(None);
        let chain = tokio::spawn(bigbrotr_store::chain::run(rx, w, acks));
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
            .execute("INSERT INTO open_epoch VALUES ($1, 'collect')", &[&cut])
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
                (1, pubkey, 1_700_000_000 + i, id, relays[0].0, 1, seen)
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
        let landed = ch_count(&db, "SELECT count() FROM events").await;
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
    // its commit of an epoch with bodies and its completion both end with `CollectLocked`, no body of that epoch is in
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
            .collect_writer(collect.collect_lock().await.unwrap())
            .await
            .unwrap();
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
        assert!(matches!(e, bigbrotr_store::Error::CollectLocked), "{e}");
        let e = a.complete_journal().await.unwrap_err();
        assert!(matches!(e, bigbrotr_store::Error::CollectLocked), "{e}");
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
             AND database = (SELECT oid FROM pg_database WHERE datname = current_database())",
        )
        .await
    }

    /// The writer of collect of a new process: the user `collect` with its grants, and the collect lock.
    async fn collect_process(db: &TempDb) -> (bigbrotr_store::Store, Writer) {
        let store = db.store_as("collect").await;
        let writer = store
            .collect_writer(store.collect_lock().await.unwrap())
            .await
            .unwrap();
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

    /// The epoch 2 of the stale writer A in the foreign-row tests: with a journal row of its own (`Bodies`), with none
    /// because it has no row at all (`Idle`, the epoch of an idle writer), or with none because its bodies have no
    /// sighting (`ProvenanceOff`).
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
    // B took before C wrote a row of that number, or has none (the idle epoch, and bodies with no sighting). Source of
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
            let own = usize::from(matches!(stale, Stale::Bodies));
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
                .collect_writer(collect.collect_lock().await.unwrap())
                .await
                .unwrap();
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
        }
    }

    /// The months of the random epochs: two hot, five cold.
    const RANDOM_MONTHS: [u32; 7] = [
        202_612, 202_611, 202_301, 202_302, 202_303, 202_304, 202_305,
    ];
    /// The steps that a random epoch can refuse.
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
        /// The hot history month becomes this cold month, or none.
        Hot(Option<usize>),
    }

    fn op() -> impl Strategy<Value = Op> {
        prop_oneof![
            3 => (0..3usize, 0..RANDOM_MONTHS.len()).prop_map(|(k, m)| Op::Copy(k, m)),
            3 => (any::<prop::sample::Index>(), 1..3usize, any::<bool>())
                .prop_map(|(i, off, neg)| Op::Again(i, off, neg)),
            2 => prop::option::of(2..RANDOM_MONTHS.len()).prop_map(Op::Hot),
        ]
    }

    #[derive(Clone, Debug)]
    struct Random {
        ops: Vec<Op>,
        /// Per relay: 1 opens a session, 2 ends the open one, 0 neither.
        sessions: Vec<u8>,
        advance_ms: i64,
        fault: Option<usize>,
        crash: bool,
    }

    fn random() -> impl Strategy<Value = Random> {
        (
            prop::collection::vec(op(), 0..20),
            prop::collection::vec(0..3u8, 3),
            prop_oneof![Just(2_000i64), 0..400_000i64],
            prop::option::weighted(0.3, 0..FAULTS.len()),
            prop::bool::weighted(0.03),
        )
            .prop_map(|(ops, sessions, advance_ms, fault, crash)| Random {
                ops,
                sessions,
                advance_ms,
                fault,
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

    /// The checks of a random epoch, after a refused commit and after an acknowledged one: no final row before a row
    /// of its relay received in its window; each `neg` announcement `(id, relay)` keeps its `wanted` row or has its
    /// sighting; after an acknowledgement, each `pinned` is the oldest row of its relay that is neither in the record
    /// nor lost; `doctor` finds no session beyond data, no cursor beyond acknowledged data, no sighting without its
    /// body.
    async fn random_checks(
        db: &TempDb,
        relays: &[RelayId],
        sent: &[Sent],
        announced: &[(String, usize)],
        acked: bool,
        at: &str,
    ) {
        let present: HashSet<(String, u32)> = db
            .clickhouse()
            .query("SELECT DISTINCT hex(id), relay FROM sightings")
            .fetch_all()
            .await
            .unwrap()
            .into_iter()
            .collect();
        let finals: Vec<(u32, i64, i64)> = db
            .clickhouse()
            .query(
                "SELECT relay, toUnixTimestamp64Milli(started), toUnixTimestamp64Milli(ended) FROM sessions FINAL \
                 WHERE status != 'open'",
            )
            .fetch_all()
            .await
            .unwrap();
        let wanted = wanted_keys(db).await;
        for (id, k) in announced {
            let key = (id.clone(), relays[*k].0);
            assert!(
                wanted.contains(&key) || present.contains(&key),
                "{at}: the announcement {key:?} has neither its wanted row nor its sighting"
            );
        }
        for (relay, started, ended) in finals {
            for s in sent.iter().filter(|s| relays[s.relay].0 == relay) {
                if (started..ended).contains(&s.recv) {
                    assert!(
                        present.contains(&(s.id.clone(), relay)),
                        "{at}: a final row of relay {relay} ending at {ended} before its row at {}",
                        s.recv
                    );
                }
            }
        }
        if acked {
            for (k, &relay) in relays.iter().enumerate() {
                let oldest = sent
                    .iter()
                    .filter(|s| {
                        s.relay == k && !s.lost && !present.contains(&(s.id.clone(), relay.0))
                    })
                    .map(|s| s.recv)
                    .min();
                assert_eq!(pinned_of(db, relay).await, oldest, "{at}: relay {k}");
            }
        }
        // A final row of an epoch whose transaction failed ends after the W committed: doctor counts it until the
        // retry commits, as it counts any session of an open epoch transaction.
        let invariants = invariants(db).await;
        let names: &[&str] = if acked {
            &[
                "sessions_beyond_data",
                "cursors_beyond_acknowledged",
                "sightings_without_event",
            ]
        } else {
            &["cursors_beyond_acknowledged", "sightings_without_event"]
        };
        for &name in names {
            assert!(
                invariants.contains(&(name, 0)),
                "{at}: {name}: {invariants:?}"
            );
        }
    }

    // Property: the order of `cold_flush_and_session_order` over 200 random epochs (`rounds::rounds`) of hot and cold
    // rows, known copies and `neg` announcements of earlier events, sessions and moves, with a hot month that turns on
    // and off inside an epoch, a refused step or none and some crashes: a final row is never in the record before a
    // row of its relay received in its window, `pinned` is the receive time of the oldest row of its relay not in the
    // record, and `doctor` finds no session beyond data, no cursor beyond acknowledged data and no sighting without
    // its body. Source of truth: the rows the test sent, the rows read by SQL, and the invariants of `bigbrotr doctor`
    // (lane store-ops).
    #[tokio::test]
    async fn random_epochs() {
        let db = TempDb::without_fsync().await;
        let relays = relays(&db, 3).await;
        let starts = month_starts(&db, &RANDOM_MONTHS).await;
        let base = synthetic(1).remove(0);
        let (mut w, mut cold) = random_writer(&db).await;
        let mut runner = draws();
        let strategy = random();
        let mut sent: Vec<Sent> = Vec::new();
        // Each `neg` announcement `(id, relay)`: its `wanted` row, written first, is deleted by a move after it.
        let mut announced: Vec<(String, usize)> = Vec::new();
        // Each event sent new, and the relay that brought it.
        let mut bodies: Vec<(Event, usize)> = Vec::new();
        let mut map = Map::new();
        let mut open: [Option<(u64, i64)>; 3] = [None; 3];
        let (mut now, mut recv, mut number, mut next_session) = (CLOCK0, RECV0, 0, 300);
        // Not 50: two seeded bugs of the cold buffers (a buffer that waits while its month is hot, a `pinned` time that
        // no epoch clears after a crash) each got through 50 rounds in 2 runs of 8.
        let rounds = rounds::rounds(200);
        for step in 0..rounds {
            let c = strategy.new_tree(&mut runner).unwrap().current();
            let at = format!("step {step}: {c:?}");
            let before = sent.len();
            number += 1;
            now += c.advance_ms;
            let mut epoch = testkit::epoch(number);
            for op in &c.ops {
                let (e, k, neg) = match op {
                    &Op::Copy(k, m) => {
                        let e = month_event(&base, starts[m], bodies.len(), 40);
                        bodies.push((e.clone(), k));
                        (e, k, false)
                    }
                    Op::Again(i, off, neg) if !bodies.is_empty() => {
                        let (e, first) = &bodies[bodies.len() - 1 - i.index(bodies.len().min(4))];
                        (e.clone(), (first + off) % 3, *neg)
                    }
                    Op::Again(..) => continue,
                    Op::Hot(m) => {
                        let m = m.map(|m| RANDOM_MONTHS[m]);
                        cold.set_hot(Hot::History(m.into_iter().collect()));
                        continue;
                    }
                };
                // A relay that already has a sighting of the id, not lost, adds no row.
                let id = id_hex(&e);
                if sent.iter().any(|s| s.id == id && s.relay == k && !s.lost) {
                    continue;
                }
                recv += 1;
                if neg {
                    let Some(known) = map.known_id(&e.id) else {
                        continue;
                    };
                    let relay = relays[k];
                    wanted::insert(
                        db.postgres(),
                        i32::try_from(relay.0).unwrap(),
                        std::time::SystemTime::UNIX_EPOCH,
                        &[e.id.0],
                    )
                    .await
                    .unwrap();
                    cold.announced(&mut epoch, known, relay, Access::Anon, recv, now);
                    cold.cursor(
                        &mut epoch,
                        CursorMove {
                            relay,
                            stream: Stream::History,
                            pos: Change::Keep,
                            pinned: Change::Keep,
                            wanted: vec![e.id],
                        },
                    );
                    announced.push((id.clone(), k));
                } else {
                    let a = known_copy(&e, relays[k], recv);
                    let seen = map.enter(&a, number, bigbrotr_store::dedupe::Hold::Arrival);
                    cold.copy(&mut epoch, a, seen, permit(), now);
                }
                sent.push(Sent {
                    id,
                    relay: k,
                    recv,
                    lost: false,
                });
            }
            for (k, &what) in c.sessions.iter().enumerate() {
                match (what, open[k]) {
                    (1, None) => {
                        recv += 1;
                        next_session += 1;
                        open[k] = Some((next_session, recv));
                        cold.session(
                            &mut epoch,
                            SessionRow {
                                started_ms: recv,
                                ..session(next_session, relays[k], 0, 1, Status::Open)
                            },
                            Change::Keep,
                        );
                    }
                    (2, Some((id, started))) => {
                        recv += 1;
                        let t_from = 1_700_000_000 + id;
                        cold.session(
                            &mut epoch,
                            SessionRow {
                                started_ms: started,
                                ended_ms: recv,
                                ..session(id, relays[k], t_from, t_from + 1, Status::Ok)
                            },
                            Change::Keep,
                        );
                        cold.cursor(&mut epoch, history(relays[k], t_from));
                        open[k] = None;
                    }
                    _ => {}
                }
            }
            cold.fill(&mut epoch, now, false);
            testkit::seal(&mut epoch, now, recv);
            if let Some(f) = c.fault {
                refuse_step(&db, FAULTS[f], true).await;
                let _ = w.commit(&epoch).await;
                random_checks(&db, &relays, &sent, &announced, false, &at).await;
                refuse_step(&db, FAULTS[f], false).await;
            }
            // One run of 440 draws no crash, and a crash can lose no row: until one did, the first epoch of the second
            // half that has rows of its own and no refused step crashes too.
            let due = step >= rounds / 2 && !sent.iter().any(|s| s.lost);
            if c.crash || due && c.fault.is_none() && sent.len() > before {
                // The writer dies with the sealed epoch and the cold rows: what the record lacks now is lost.
                let present: HashSet<(String, u32)> = db
                    .clickhouse()
                    .query("SELECT DISTINCT hex(id), relay FROM sightings")
                    .fetch_all()
                    .await
                    .unwrap()
                    .into_iter()
                    .collect();
                for s in &mut sent {
                    s.lost = !present.contains(&(s.id.clone(), relays[s.relay].0));
                }
                drop((w, cold));
                (w, cold) = random_writer(&db).await;
                map = Map::new();
                w.close_open_sessions().await.unwrap();
                open = [None; 3];
                random_checks(&db, &relays, &sent, &announced, false, &at).await;
                // Above the last `batch` and `epoch_journal` row: this writer completes no journal row of the cut epoch,
                // and no writer commits an epoch of its number.
                number = u64::try_from(
                    pg_count(
                        &db,
                        "SELECT greatest((SELECT coalesce(max(epoch), 0) FROM batch), \
                         (SELECT coalesce(max(epoch), 0) FROM epoch_journal))",
                    )
                    .await,
                )
                .unwrap();
                continue;
            }
            w.commit(&epoch).await.unwrap();
            map.confirm(number);
            random_checks(&db, &relays, &sent, &announced, true, &at).await;
        }
        // At least one epoch: after a crash in the last round, the first epoch of the new writer clears `pinned`.
        loop {
            number += 1;
            let mut epoch = testkit::epoch(number);
            cold.fill(&mut epoch, now, true);
            testkit::seal(&mut epoch, now, recv);
            w.commit(&epoch).await.unwrap();
            if cold.is_empty() {
                break;
            }
        }
        random_checks(&db, &relays, &sent, &announced, true, "drained").await;
        assert!(sent.iter().any(|s| s.lost), "no crash lost a row");
        assert!(sent.len() > bodies.len(), "no event came again");
        assert!(!announced.is_empty(), "no neg announcement");
    }

    /// The live `pos` of `relay` by SQL: `None` with no position or no cursor row.
    async fn live_pos(db: &TempDb, relay: RelayId) -> Option<i64> {
        db.postgres()
            .query_opt(
                "SELECT pos FROM cursor WHERE relay = $1 AND stream = 'live'",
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
    // t1, not past the clear's), t1 is written and t2 is not; the clean stop then writes the clear and t2, and `pos`
    // is t2. A history row of the relay, held by the same cold row, does not hold its live rows, and its own history
    // move waits for it. Race: the cold wait ends in another order than the reports, and the stop comes while two
    // rows are held. Restricted: the writer is the user `collect`; the sessions are read as the user `reader`.
    // Source of truth: the order of the rows that the test sent (docs/spec/flow.md#move-order), the `cursor` rows
    // read by SQL, and the invariants of `bigbrotr doctor` (lane store-ops).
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
                run.send(Item::Session(live_open(id, relay), Change::Keep))
                    .await;
                run.send(Item::Session(live_final(id, relay, ended), pos))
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
        run.send(Item::Session(history_row(Status::Open), Change::Keep))
            .await;
        run.send(Item::Session(history_row(Status::Ok), Change::Keep))
            .await;
        run.send(Item::Cursor(history(r[2], t_from))).await;
        for (id, ended, pos) in [
            (41, x1 + 20, Change::Set(t1)),
            (42, x2 + 10, Change::Clear),
            (43, x1 + 10, Change::Set(t2)),
        ] {
            run.send(Item::Session(live_open(id, r[2]), Change::Keep))
                .await;
            run.send(Item::Session(live_final(id, r[2], ended), pos))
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
        assert_eq!(
            db.store().cursor(r[2], Stream::History).await.unwrap(),
            None
        );

        run.stop().await;
        assert_eq!(live_pos(&db, r[2]).await, Some(t2));
        assert_eq!(pinned_of(&db, r[2]).await, None);
        for id in 40..44 {
            assert_eq!(status_read(&db, id).await, "ok", "{id}");
        }
        assert_eq!(
            db.store().cursor(r[2], Stream::History).await.unwrap(),
            Some(i64::try_from(t_from).unwrap())
        );
        assert_eq!(broken(&db).await, []);
    }

    /// The changes that the test sent for one cursor column, in order, after the value before any change (`None`),
    /// and the place of the committed one.
    struct Column {
        sent: Vec<Option<i64>>,
        at: usize,
    }

    impl Column {
        fn new() -> Column {
            Column {
                sent: vec![None],
                at: 0,
            }
        }

        /// The committed value: a change at or after the one committed before, never an earlier one. A NULL takes the
        /// first clear that fits, so a later set that went back would find no place.
        fn committed(&mut self, value: Option<i64>, what: &str) {
            let at = (self.at..self.sent.len())
                .find(|&i| self.sent[i] == value)
                .unwrap_or_else(|| {
                    panic!(
                        "{what}: {value:?} is not a change at or after {} of {:?}",
                        self.at, self.sent
                    )
                });
            self.at = at;
        }

        /// A crash: the changes after the committed one are lost.
        fn crashed(&mut self) {
            self.sent.truncate(self.at + 1);
        }
    }

    /// The final rows of a random epoch: (relay, what, how far its `ended` lies before the newest receive time). What:
    /// 0 a live gap start, 1 a live clear, 2 a history session and its history move.
    #[derive(Clone, Debug)]
    struct Moves {
        ops: Vec<Op>,
        finals: Vec<(usize, u8, i64)>,
        advance_ms: i64,
        fault: Option<usize>,
        crash: bool,
    }

    fn moves() -> impl Strategy<Value = Moves> {
        (
            prop::collection::vec(op(), 0..12),
            prop::collection::vec((0..3usize, 0..3u8, 0..40i64), 0..6),
            prop_oneof![Just(2_000i64), 0..400_000i64],
            prop::option::weighted(0.3, 0..FAULTS.len()),
            prop::bool::weighted(0.03),
        )
            .prop_map(|(ops, finals, advance_ms, fault, crash)| Moves {
                ops,
                finals,
                advance_ms,
                fault,
                crash,
            })
    }

    // Property: over 200 random epochs (`rounds::rounds`) of hot and cold rows, with a refused step or none and some
    // crashes, final rows that move the live `pos` (each set with its own value, or a clear) or a history cursor,
    // whose `ended` lies up to 40 ms before the newest row (so a later row often has the earlier `ended`, and rows
    // wait for cold rows), the committed value of each cursor column never goes back to an earlier change; after the
    // last epoch, with no row held, it is the last change sent. A crash loses only the changes after the committed
    // one. After each acknowledgement `doctor` finds no session beyond data and no cursor beyond acknowledged data.
    // Restricted: the writer is the user `collect`. Source of truth: the list of changes that the test sent, in its
    // order (docs/spec/flow.md#move-order), against the `cursor` rows read by SQL; the invariants of `bigbrotr
    // doctor`.
    #[tokio::test]
    async fn moves_never_go_back() {
        let db = TempDb::without_fsync().await;
        let relays = relays(&db, 3).await;
        let starts = month_starts(&db, &RANDOM_MONTHS).await;
        let base = synthetic(1).remove(0);
        let (mut w, mut cold) = random_writer(&db).await;
        let mut runner = draws();
        let strategy = moves();
        let mut live: Vec<Column> = (0..3).map(|_| Column::new()).collect();
        let mut hist: Vec<Column> = (0..3).map(|_| Column::new()).collect();
        let mut last_end = [i64::MIN; 3];
        let (mut bodies, mut crashes, mut passed, mut behind) = (Vec::new(), 0, 0, 0);
        let (mut now, mut recv, mut number, mut next_session, mut t_from) =
            (CLOCK0, RECV0, 0, 300, 1_700_000_000);

        // Reads each column by SQL and checks it against the changes sent.
        async fn check(
            db: &TempDb,
            relays: &[RelayId],
            live: &mut [Column],
            hist: &mut [Column],
            at: &str,
        ) {
            for (k, &relay) in relays.iter().enumerate() {
                live[k].committed(live_pos(db, relay).await, &format!("{at}: live {k}"));
                let h = db.store().cursor(relay, Stream::History).await.unwrap();
                hist[k].committed(h, &format!("{at}: history {k}"));
            }
        }

        // Not 50: a held row that passes an earlier one of its cursor (two seeded bugs) got through 50 rounds in 2 runs
        // of 6.
        let rounds = rounds::rounds(200);
        for step in 0..rounds {
            let c = strategy.new_tree(&mut runner).unwrap().current();
            let at = format!("step {step}: {c:?}");
            number += 1;
            now += c.advance_ms;
            let mut epoch = testkit::epoch(number);
            for op in &c.ops {
                let (e, k) = match op {
                    &Op::Copy(k, m) => {
                        let e = month_event(&base, starts[m], bodies.len(), 40);
                        bodies.push((e.clone(), k));
                        (e, k)
                    }
                    Op::Again(i, off, _) if !bodies.is_empty() => {
                        let (e, first) = &bodies[bodies.len() - 1 - i.index(bodies.len().min(4))];
                        (e.clone(), (first + off) % 3)
                    }
                    Op::Again(..) => continue,
                    Op::Hot(m) => {
                        let m = m.map(|m| RANDOM_MONTHS[m]);
                        cold.set_hot(Hot::History(m.into_iter().collect()));
                        continue;
                    }
                };
                recv += 1;
                cold.copy(
                    &mut epoch,
                    known_copy(&e, relays[k], recv),
                    Seen::New,
                    permit(),
                    now,
                );
            }
            for &(k, what, back) in &c.finals {
                recv += 1;
                next_session += 1;
                let ended = recv - back;
                if what == 2 {
                    t_from += 1;
                    let row = SessionRow {
                        started_ms: ended - 1,
                        ended_ms: ended,
                        ..session(next_session, relays[k], t_from, t_from + 1, Status::Ok)
                    };
                    cold.session(&mut epoch, row, Change::Keep);
                    cold.cursor(&mut epoch, history(relays[k], t_from));
                    hist[k].sent.push(Some(i64::try_from(t_from).unwrap()));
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
                cold.session(
                    &mut epoch,
                    SessionRow {
                        started_ms: ended - 1,
                        ..live_final(next_session, relays[k], ended)
                    },
                    pos,
                );
                live[k].sent.push((what == 0).then_some(recv));
            }
            cold.fill(&mut epoch, now, false);
            testkit::seal(&mut epoch, now, recv);
            if let Some(f) = c.fault {
                refuse_step(&db, FAULTS[f], true).await;
                let _ = w.commit(&epoch).await;
                check(&db, &relays, &mut live, &mut hist, &at).await;
                refuse_step(&db, FAULTS[f], false).await;
            }
            // One run of 440 draws no crash, so one crash is sure.
            if c.crash || crashes == 0 && step == rounds / 2 {
                // The writer dies with the sealed epoch and its held rows: the changes not committed are lost.
                check(&db, &relays, &mut live, &mut hist, &at).await;
                for col in live.iter_mut().chain(hist.iter_mut()) {
                    col.crashed();
                }
                crashes += 1;
                drop((w, cold));
                (w, cold) = random_writer(&db).await;
                number = u64::try_from(
                    pg_count(
                        &db,
                        "SELECT greatest((SELECT coalesce(max(epoch), 0) FROM batch), \
                         (SELECT coalesce(max(epoch), 0) FROM epoch_journal))",
                    )
                    .await,
                )
                .unwrap();
                continue;
            }
            w.commit(&epoch).await.unwrap();
            check(&db, &relays, &mut live, &mut hist, &at).await;
            behind += live
                .iter()
                .chain(&hist)
                .filter(|col| col.at + 1 < col.sent.len())
                .count();
            let invariants = invariants(&db).await;
            for name in ["sessions_beyond_data", "cursors_beyond_acknowledged"] {
                assert!(
                    invariants.contains(&(name, 0)),
                    "{at}: {name}: {invariants:?}"
                );
            }
        }
        // At least one epoch: after a crash in the last round, the first epoch of the new writer clears `pinned`.
        loop {
            number += 1;
            let mut epoch = testkit::epoch(number);
            cold.fill(&mut epoch, now, true);
            testkit::seal(&mut epoch, now, recv);
            w.commit(&epoch).await.unwrap();
            if cold.is_empty() {
                break;
            }
        }
        check(&db, &relays, &mut live, &mut hist, "drained").await;
        for (k, col) in live.iter().chain(&hist).enumerate() {
            assert_eq!(
                col.sent[col.at],
                *col.sent.last().unwrap(),
                "column {k}: {:?}",
                col.sent
            );
        }
        assert_eq!(broken(&db).await, []);
        assert!(crashes > 0, "no crash");
        assert!(
            passed > 0,
            "no live row with an earlier end than a row sent before it"
        );
        assert!(behind > 0, "no acknowledgement with a change still held");
    }
}
