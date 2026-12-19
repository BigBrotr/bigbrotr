//! The writer and the chain on the engines of compose.yaml (docs/spec/flow.md#epoch, docs/spec/data.md#write-chain).
//! The checks are SQL written here from the rules of docs/spec/data.md, never read from the writer.
//! One of the binaries `chain_1` to `chain_4` (#1586); their shared helpers are in `chain_common`.
#![allow(clippy::unwrap_used, clippy::panic)]

mod chain_common;

use bigbrotr_core::{Event, RelayId};
use bigbrotr_replay::fixtures::synthetic;
use bigbrotr_store::dedupe::Seen;
use bigbrotr_store::testkit::{self, TempDb};
use bigbrotr_store::writer::Epoch;
use sha2::{Digest, Sha256};

use chain_common::*;

mod chain {
    use std::collections::{BTreeMap, BTreeSet};
    use std::time::Duration;

    use bigbrotr_store::chain::Item;
    use bigbrotr_store::writer::Writer;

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
        let mut off = walk(4, &more[60..], &relays, 4_000);
        testkit::provenance_off(&mut off);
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

    // Property: a journal row of epoch n with no `batch` row n makes the next writer start above n, also when the
    // highest `batch` row is below it; with a `batch` row above the journal, above that. Source of truth: the epoch of
    // the first `Ack` of `chain::run`, and the rows written here.
    #[tokio::test]
    async fn epoch_number_above_journal() {
        let db = TempDb::without_fsync().await;
        let relays = relays(&db, 1).await;
        let events = synthetic(4);
        db.writer()
            .await
            .commit(&walk(2, &events[..1], &relays, 1_000))
            .await
            .unwrap();
        let entries: Vec<Journaled> = walked(&events[1..2], &relays).into_iter().collect();
        put_journal(&db, 9, i32::from(SEAL_DAY), &entries).await;
        for (want, copy_of) in [(10, &events[2]), (11, &events[3])] {
            let (tx, rx) = tokio::sync::mpsc::channel(4);
            let (acks, ack) = tokio::sync::watch::channel(None);
            let chain = tokio::spawn(bigbrotr_store::chain::run(rx, db.writer().await, acks));
            tx.send(Item::Copy(
                copy(copy_of, relays[0], 1_796_860_000_000),
                Seen::New,
                permit(),
            ))
            .await
            .unwrap();
            drop(tx);
            chain.await.unwrap().unwrap();
            assert_eq!(ack.borrow().unwrap().epoch, want);
            // The row of epoch 9 is not touched by the epochs above it.
            assert_eq!(journal(&db).await.len(), 1);
        }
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
                Stale::ProvenanceOff => {
                    let mut e = walk(2, events, relays, 3_000);
                    testkit::provenance_off(&mut e);
                    e
                }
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
}
