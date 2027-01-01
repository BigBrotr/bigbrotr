//! Acts A and B on the engines: what a person removes leaves every table and stays away, whatever stops the work, and
//! nothing of anybody else goes with it.

#![allow(clippy::unwrap_used, clippy::panic)]

mod chain_common;

use std::net::SocketAddr;
use std::num::NonZeroU16;
use std::sync::Arc;
use std::sync::atomic::{AtomicI64, Ordering};
use std::time::UNIX_EPOCH;

use bigbrotr_core::{Access, Event, EventId, Kind, Method, PubKey, RelayId, Window};
use bigbrotr_store::coordination::Coordination;
use bigbrotr_store::dedupe::Seen;
use bigbrotr_store::door::{self, Removal, What};
use bigbrotr_store::testkit::{self, TempDb};
use bigbrotr_store::upkeep::{Turn, Waits};
use bigbrotr_store::writer::{Block, Checkpoint, PresenceChange, ReadingRows, Writer};
use bigbrotr_store::{Error, Store};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::{TcpListener, TcpStream};

use chain_common::{SEAL_MS, W_MS, known_copy, reading, relays};

/// A second of 2024-03, and one of before 2020.
const MARCH: u64 = 1_710_000_000;
const OLD: u64 = 1_500_000_000;

/// The tables that name an event, each with the condition of the rows of the pubkey `{P}` (hex), or of an id.
const OF_PUBKEY: [(&str, &str); 7] = [
    ("events", "pubkey = unhex('{P}')"),
    ("tray_events", "pubkey = unhex('{P}')"),
    (
        "copy_changes",
        "first.pubkey8 = substring(unhex('{P}'), 1, 8)",
    ),
    (
        "tray_copy_changes",
        "first.pubkey8 = substring(unhex('{P}'), 1, 8)",
    ),
    ("ids", "pk4 = substring(unhex('{P}'), 1, 4)"),
    ("lists", "pk4 = substring(unhex('{P}'), 1, 4)"),
    ("by_arrival", "pk4 = substring(unhex('{P}'), 1, 4)"),
];

/// The last byte of each start of an id or a pubkey that an index holds. Here it is zero: ClickHouse cuts it off where it
/// makes a text of a start, so one pubkey and one event in 256 are the first that a wrong statement misses.
const ENDS: [usize; 2] = [3, 7];

/// A pubkey whose first bytes say `n`.
fn pubkey(n: u16) -> PubKey {
    let mut key = [7; 32];
    key[..2].copy_from_slice(&n.to_be_bytes());
    for end in ENDS {
        key[end] = 0;
    }
    PubKey(key)
}

/// The start of the id of a kind 1 that `lists` holds ends in a zero, and that of any other kind which `ids` holds.
fn event(pubkey: PubKey, kind: u16, created_at: u64, content: &str) -> Event {
    let event = |n: u32| {
        let mut event = Event {
            id: EventId([0; 32]),
            pubkey,
            created_at,
            kind: Kind(kind),
            tags: vec![vec!["t".to_owned(), "x".to_owned()]],
            content: format!("{content} {n}"),
            sig: [0; 64],
        };
        event.id = event.computed_id();
        event
    };
    let end = ENDS[usize::from(kind != 1)];
    (0..).map(event).find(|e| e.id.0[end] == 0).unwrap()
}

/// A note of a month, and a reaction from before the months.
fn events_of(pubkey: PubKey) -> [Event; 2] {
    [(1, MARCH), (7, OLD)].map(|(kind, at)| event(pubkey, kind, at, "a text"))
}

/// An epoch of collect with a copy of each of `events` on each of `relays`.
async fn commits(writer: &mut Writer, events: &[Event], relays: &[RelayId], seen: Seen) {
    let mut epoch = testkit::epoch(0);
    for e in events {
        for relay in relays {
            epoch.push(known_copy(e, *relay, SEAL_MS - 1_000), seen);
        }
    }
    testkit::seal(&mut epoch, SEAL_MS, W_MS);
    testkit::commit(writer, &mut epoch).await.unwrap();
}

async fn collected(db: &TempDb, events: &[Event], relays: &[RelayId]) {
    commits(&mut db.writer().await, events, relays, Seen::New).await;
}

/// An event that the record has.
const KNOWN: Seen = Seen::Known { sig8: None };

/// A process of collect that runs, past its start.
async fn collect_runs(db: &TempDb) -> Writer {
    let lock = db.store().collect_lock().await.unwrap();
    let mut writer = db.store().collect_writers(lock).await.unwrap().live;
    writer.complete_journal().await.unwrap();
    writer
}

/// How many rows of each table `filter` names.
async fn rows(db: &TempDb, tables: impl Iterator<Item = (&'static str, String)>) -> Vec<String> {
    let of = tables.map(|(table, filter)| {
        format!("SELECT '{table}' AS t, count() AS n FROM {table} WHERE {filter}")
    });
    let sql = format!(
        "SELECT concat(t, ' ', toString(n)) FROM ({}) WHERE n > 0 ORDER BY t",
        Vec::from_iter(of).join(" UNION ALL ")
    );
    db.clickhouse().query(&sql).fetch_all().await.unwrap()
}

async fn rows_of(db: &TempDb, pubkey: PubKey) -> Vec<String> {
    let hex = hex::encode(pubkey.0);
    let of = OF_PUBKEY.map(|(table, of)| (table, of.replace("{P}", &hex)));
    rows(db, of.into_iter()).await
}

/// ClickHouse behind a socket that is cut: after `left` statements that write, one goes to the engine and its answer is
/// lost, and from then on nobody is there, as after a kill. A kill at a read leaves what the write before it left.
struct Cut {
    addr: SocketAddr,
    left: Arc<AtomicI64>,
}

impl Cut {
    async fn of(db: &TempDb) -> Cut {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let left = Arc::new(AtomicI64::new(i64::MAX));
        let (to, count) = (db.clickhouse_addr().to_owned(), Arc::clone(&left));
        tokio::spawn(async move {
            while let Ok((from, _)) = listener.accept().await {
                tokio::spawn(pass(from, to.clone(), Arc::clone(&count)));
            }
        });
        Cut { addr, left }
    }

    fn after(&self, statements: i64) {
        self.left.store(statements, Ordering::SeqCst);
    }

    /// Whether the cut came.
    fn came(&self) -> bool {
        self.left.load(Ordering::SeqCst) < 0
    }
}

/// The first words of the statements that write.
const WRITES: [&str; 5] = [
    "INSERT INTO",
    "INSERT%20INTO",
    "INSERT+INTO",
    "ALTER TABLE",
    "DELETE FROM",
];

async fn pass(mut from: TcpStream, to: String, left: Arc<AtomicI64>) -> std::io::Result<()> {
    let mut engine = TcpStream::connect(to).await?;
    let (mut asked, mut answer) = (vec![0; 65_536], vec![0; 65_536]);
    let (mut is_lost, mut is_counted) = (false, false);
    loop {
        tokio::select! {
            n = from.read(&mut asked) => {
                let bytes = &asked[..n?];
                if bytes.is_empty() || left.load(Ordering::SeqCst) < 0 {
                    return Ok(());
                }
                // A request comes in one piece or in some; its statement stands in its address or begins its body.
                is_counted &= !bytes.starts_with(b"POST ");
                let text = String::from_utf8_lossy(bytes);
                if !is_counted && WRITES.iter().any(|words| text.contains(words)) {
                    is_counted = true;
                    is_lost = left.fetch_sub(1, Ordering::SeqCst) == 0;
                }
                engine.write_all(bytes).await?;
            }
            n = engine.read(&mut answer) => {
                let bytes = &answer[..n?];
                if bytes.is_empty() || is_lost {
                    return Ok(());
                }
                from.write_all(bytes).await?;
            }
        }
    }
}

/// Goes on until each removal is done, as the worker does: a statement of a dead process can run for a while yet, and the
/// removal waits for it. `Err`: what stopped it, or what else it waits for.
async fn goes_on(store: &Store) -> Result<(), String> {
    for _ in 0..1_000 {
        match door::go_on(store).await {
            Ok(Turn::Done) => return Ok(()),
            Ok(Turn::More | Turn::Waits(Waits::Writers(_))) => {}
            Ok(Turn::Waits(why)) => return Err(format!("{why:?}")),
            Err(e) => return Err(e.to_string()),
        }
    }
    panic!("a removal that does not end");
}

/// Removes `what(n)` with the work cut after its write `n`, for each write that the work has, and then goes on
/// without a cut. Returns how many there were: 13 for a pubkey and 19 for an import. So the stories that call it take half a
/// minute: each cut needs a removal of its own, of some forty statements.
async fn cut_at_each_step(
    db: &TempDb,
    what: impl Fn(u16) -> What,
    after: impl AsyncFn(u16, &Removal),
) -> u16 {
    let cut = Cut::of(db).await;
    let through = db.store_through("bigbrotr", cut.addr).await;
    for n in 0.. {
        let removal = door::ask(db.store(), what(n)).await.unwrap();
        cut.after(n.into());
        let stopped = goes_on(&through).await;
        let is_cut = cut.came();
        assert_eq!(stopped.is_err(), is_cut, "write {n}: {stopped:?}");
        cut.after(i64::MAX);
        goes_on(db.store()).await.unwrap();
        after(n, &removal).await;
        if !is_cut {
            return n;
        }
    }
    unreachable!("more steps than numbers")
}

/// More than the writes of one removal.
const MOST: u16 = 25;

// Property: a pubkey that a person removed is in no table once the removal is done, wherever a kill stopped the work; the
// rows of its copies are kept for the counts, each once by its key; and nothing of another pubkey goes, one that begins
// with the same bytes included. Source of truth: the rows that were written here.
#[tokio::test(flavor = "multi_thread")]
async fn a_kill_leaves_nothing_of_a_removed_pubkey() {
    let db = TempDb::new().await;
    let relays = relays(&db, 2).await;
    let stays = pubkey(u16::MAX);
    // The index names its first four bytes, which are those of the pubkey 0.
    let alike = PubKey(std::array::from_fn(
        |n| if n < 4 { pubkey(0).0[n] } else { 1 },
    ));
    let mut all: Vec<Event> = (0..MOST).flat_map(|n| events_of(pubkey(n))).collect();
    all.extend(events_of(stays));
    all.extend(events_of(alike));
    collected(&db, &all, &relays).await;
    let before = (rows_of(&db, stays).await, rows_of(&db, pubkey(1)).await);
    assert_eq!(before.0, before.1, "each pubkey has the same rows");
    assert_eq!(before.0.len(), OF_PUBKEY.len(), "in each table");

    let left = async |n: u16, removal: &Removal| {
        if n > 0 {
            assert_eq!(
                rows_of(&db, pubkey(n)).await,
                [""; 0],
                "after the write {n}"
            );
        }
        // Each with the time at which it was noticed, by which the counts take it out of its share.
        let sql = "SELECT uniqExact(created_at, id, relay_url_id) FROM removed_copies \
                   WHERE removal = ? AND noticed_at = fromUnixTimestamp64Milli(?)";
        let kept: u64 = (db.clickhouse().query(sql).bind(removal.rules))
            .bind(SEAL_MS - 1_000)
            .fetch_one()
            .await
            .unwrap();
        assert_eq!(kept, 4, "the copies for the counts, after the write {n}");
    };
    let steps = cut_at_each_step(&db, |n| What::Pubkey(pubkey(n)), left).await;
    assert!(steps < MOST, "a removal of more than {MOST} writes");
    assert_eq!(rows_of(&db, stays).await, before.0);
    // Also in the tables that name only the start that it shares.
    assert_eq!(rows_of(&db, alike).await, before.0);

    // It stays away, whoever brings it again.
    collected(&db, &events_of(pubkey(1)), &relays).await;
    assert_eq!(rows_of(&db, pubkey(1)).await, [""; 0]);
}

// Property: a reading that knew events by their ids when a person removed their pubkey leaves nothing of them in the record,
// while the removal goes on and after it; nor does an epoch whose first read of the rule failed, when it goes out again. What
// such an epoch says of the events of somebody else is written. Source of truth: the ids written here.
#[tokio::test]
async fn a_reading_that_knew_a_removed_pubkey_says_nothing_of_it() {
    let db = TempDb::new().await;
    let relays = relays(&db, 1).await;
    let (goes, stays) = (events_of(pubkey(1)), events_of(pubkey(2)));
    let mut writer = collect_runs(&db).await;
    commits(&mut writer, &goes, &relays, Seen::New).await;
    commits(&mut writer, &stays, &relays, Seen::New).await;
    let late = event(pubkey(1), 1, MARCH + 5, "on its way");
    // It looked for an event of each of the two and did not find them, and brings one more.
    let mut looked = async |n: usize| {
        let gone = [&goes[n], &stays[n]].map(|e| PresenceChange {
            created_at: e.created_at,
            id: e.id,
            kind: e.kind,
            pubkey: None,
            seq: 1,
            method: Method::Req,
            noticed_ms: SEAL_MS - 500,
        });
        let time = Window {
            t_from: goes[n].created_at,
            t_to: goes[n].created_at + 1,
        };
        let nth = i64::try_from(n).unwrap();
        let mut epoch = testkit::epoch(0);
        epoch.push(known_copy(&late, relays[0], SEAL_MS - 1_000), Seen::New);
        epoch.push_reading(ReadingRows::new(&reading(relays[0], time, nth), &gone).unwrap());
        testkit::seal(&mut epoch, SEAL_MS, W_MS);
        let pg = db.postgres();
        let (away, back) = (
            "ALTER TABLE rules_version RENAME TO away",
            "ALTER TABLE away RENAME TO rules_version",
        );
        pg.batch_execute(away).await.unwrap();
        testkit::commit(&mut writer, &mut epoch).await.unwrap_err();
        pg.batch_execute(back).await.unwrap();
        testkit::commit(&mut writer, &mut epoch).await.unwrap();
    };
    door::ask(db.store(), What::Pubkey(pubkey(1)))
        .await
        .unwrap();
    looked(0).await;
    goes_on(db.store()).await.unwrap();
    looked(1).await;
    let of = |events: &[Event]| {
        let ids: Vec<String> = (events.iter().map(|e| hex::encode(e.id.0)))
            .map(|id| format!("unhex('{id}')"))
            .collect();
        let filter = format!("id IN ({})", ids.join(", "));
        ["events", "copy_changes", "tray_events", "tray_copy_changes"].map(|t| (t, filter.clone()))
    };
    let all: Vec<Event> = goes.iter().chain([&late]).cloned().collect();
    assert_eq!(rows(&db, of(&all).into_iter()).await, [""; 0]);
    let others = rows(&db, of(&stays).into_iter()).await;
    assert_eq!(
        others,
        [
            "copy_changes 4",
            "events 2",
            "tray_copy_changes 4",
            "tray_events 2"
        ]
    );
}

// Property: an event goes with its copies and the rows of its indexes, but for a row that another event gives too: an index
// holds the start of an id, so two events can have one row of it. Source of truth: the two events, written by hand, as
// nobody can sign two such ids.
#[tokio::test]
async fn a_row_of_an_index_stays_for_the_event_that_shares_it() {
    let db = TempDb::new().await;
    let relay = relays(&db, 1).await[0];
    let goes = event(pubkey(1), 1, MARCH, "a text");
    collected(&db, std::slice::from_ref(&goes), &[relay]).await;
    let stays = Event {
        id: EventId(std::array::from_fn(|n| goes.id.0[n] ^ u8::from(n == 31))),
        ..goes.clone()
    };
    for (table, columns) in [
        (
            "events",
            "kind, pubkey, created_at, id, sig, tags, content, content_len, insert_day",
        ),
        (
            "copy_changes",
            "created_at, id, relay_url_id, change_number, method, with_auth, import_id, first, kind",
        ),
    ] {
        let of_other = columns.replacen(" id, ", " unhex({other:String}), ", 1);
        let sql = format!("INSERT INTO {table} ({columns}) SELECT {of_other} FROM {table}");
        let other = db
            .clickhouse()
            .query(&sql)
            .param("other", hex::encode(stays.id.0));
        other.execute().await.unwrap();
    }

    let key = door::find(db.store(), goes.id).await.unwrap().unwrap();
    assert_eq!((key.id, key.pubkey), (goes.id, goes.pubkey));
    door::ask(db.store(), What::Event(key)).await.unwrap();
    goes_on(db.store()).await.unwrap();
    let names = |e: &Event, tables: &[&'static str]| {
        let id = hex::encode(e.id.0);
        let of = tables
            .iter()
            .map(|table| (*table, format!("id = unhex('{id}')")));
        Vec::from_iter(of)
    };
    let whole = ["events", "copy_changes", "tray_events", "tray_copy_changes"];
    assert_eq!(rows(&db, names(&goes, &whole).into_iter()).await, [""; 0]);
    let of_index = ["ids", "lists", "by_arrival"];
    let left = rows(
        &db,
        of_index.iter().map(|table| (*table, "true".to_owned())),
    )
    .await;
    let left: Vec<&str> = left
        .iter()
        .filter_map(|row| row.split(' ').next())
        .collect();
    assert_eq!(left, ["by_arrival", "ids", "lists"]);
    let of_other = rows(&db, names(&stays, &whole).into_iter()).await;
    assert_eq!(of_other, ["copy_changes 1", "events 1"]);
}

/// What the record says that it holds, and what it holds.
async fn numbers(db: &TempDb) -> (u64, u64) {
    let coordination = Coordination::connect(&db.postgres_url()).await.unwrap();
    let said = coordination.stored().await.unwrap().unwrap_or(0);
    let sql = "SELECT uniqExact(created_at, id) FROM events";
    (said, db.clickhouse().query(sql).fetch_one().await.unwrap())
}

/// The events that the import `n` brings: those of a pubkey that nobody else has, one that collect had before it, and one
/// that collect gets after it.
fn of_import(n: u16) -> ([Event; 2], [Event; 2]) {
    let (before, after) = (pubkey(1_000 + n), pubkey(2_000 + n));
    let shared = [
        event(before, 1, MARCH, "before"),
        event(after, 1, OLD, "after"),
    ];
    (events_of(pubkey(n)), shared)
}

/// Reads the source `n` on `store` as one block. `Err`: what stopped it.
async fn imports(store: &Store, n: u16, armed: impl FnOnce()) -> (NonZeroU16, Result<(), Error>) {
    imports_file(store, &format!("file{n}"), n, armed).await
}

/// `imports` of a file `name` that has the events of the source `n`.
async fn imports_file(
    store: &Store,
    name: &str,
    n: u16,
    armed: impl FnOnce(),
) -> (NonZeroU16, Result<(), Error>) {
    let mut writer = store.import_named(name, false).await.unwrap();
    let (run, own) = (writer.run(), writer.own());
    let (alone, shared) = of_import(n);
    let mut block = Block::default();
    for e in alone.iter().chain(&shared) {
        block.push_body(&known_copy(e, own, SEAL_MS));
        let change = PresenceChange {
            created_at: e.created_at,
            id: e.id,
            kind: e.kind,
            pubkey: Some(e.pubkey),
            seq: 0,
            method: Method::Import,
            noticed_ms: SEAL_MS,
        };
        block.push_change(change, own, Access::Anon);
    }
    armed();
    let written = writer.block(block, |_| Checkpoint::new(), |_| ()).await;
    let ended = match written {
        Ok(_) => writer.finish().await,
        Err(e) => Err(e),
    };
    (run, ended)
}

/// The ticks of the worker until no import has a block open: a statement of a dead process can run for a while yet.
async fn blocks_are_finished(db: &TempDb) {
    let open = "SELECT count(*) FROM open_epoch WHERE starts_with(writer, 'import:')";
    while chain_common::pg_count(db, open).await > 0 {
        for (_, closed) in db.store().free_stopped_writers(UNIX_EPOCH).await.unwrap() {
            closed.unwrap();
        }
    }
}

/// What collect has of the sources: the events of all of them that it had before them, and that of `n` that it gets after.
async fn collect_has(db: &TempDb, relay: RelayId) {
    let of: Vec<Event> = (0..MOST).map(|n| of_import(n).1[0].clone()).collect();
    collected(db, &of, &[relay]).await;
}

// Property: an import that a person undoes leaves nothing that it alone brought, wherever a kill stopped the undoing; what
// somebody else has too stays, whole; and the number of stored events follows. Source of truth: the rows that were
// written here.
#[tokio::test(flavor = "multi_thread")]
async fn a_kill_leaves_nothing_of_an_undone_import() {
    let db = TempDb::new().await;
    let relay = relays(&db, 1).await[0];
    collect_has(&db, relay).await;
    let mut runs = Vec::new();
    for n in 0..MOST {
        let (run, ended) = imports(db.store(), n, || ()).await;
        ended.unwrap();
        runs.push(run);
    }
    let after: Vec<Event> = (0..MOST).map(|n| of_import(n).1[1].clone()).collect();
    commits(&mut db.writer().await, &after, &[relay], KNOWN).await;
    let whole = numbers(&db).await;
    assert_eq!(whole, (u64::from(MOST) * 4, u64::from(MOST) * 4));

    let left = async |n: u16, _: &Removal| {
        assert_eq!(
            rows_of(&db, pubkey(n)).await,
            [""; 0],
            "after the write {n}"
        );
        for of in [1_000, 2_000] {
            let rows = rows_of(&db, pubkey(of + n)).await;
            assert!(
                rows.iter().any(|row| row == "events 1"),
                "{of} {n}: {rows:?}"
            );
            assert!(
                rows.iter().any(|row| row == "copy_changes 1"),
                "{of} {n}: {rows:?}"
            );
        }
        let gone = (u64::from(n) + 1) * 2;
        assert_eq!(
            numbers(&db).await,
            (whole.0 - gone, whole.1 - gone),
            "after {n}"
        );
    };
    let steps = cut_at_each_step(&db, |n| What::Import(runs[usize::from(n)]), left).await;
    assert!(steps < MOST, "an undoing of more than {MOST} writes");
}

// Property: an import that a kill stopped at any write of a block can be undone, and then nothing of it is left, whether the
// worker finished the block before or the removal does: also an event that came into the record with no copy, which only the
// tray names. Source of truth: the rows that were written here.
#[tokio::test(flavor = "multi_thread")]
async fn a_block_that_a_kill_cut_is_undone() {
    let db = TempDb::new().await;
    let relay = relays(&db, 1).await[0];
    collect_has(&db, relay).await;
    let cut = Cut::of(&db).await;
    let through = db.store_through("bigbrotr", cut.addr).await;
    let has = u64::from(MOST);
    for n in 0..MOST {
        let (run, ended) = imports(&through, n, || cut.after(n.into())).await;
        let is_cut = cut.came();
        assert_eq!(ended.is_err(), is_cut, "write {n}: {ended:?}");
        cut.after(i64::MAX);
        if n % 2 == 1 {
            blocks_are_finished(&db).await;
        }
        door::ask(db.store(), What::Import(run)).await.unwrap();
        goes_on(db.store()).await.unwrap();
        assert_eq!(
            rows_of(&db, pubkey(n)).await,
            [""; 0],
            "after the write {n}"
        );
        assert_eq!(numbers(&db).await, (has, has), "after the write {n}");
        if !is_cut {
            return;
        }
    }
    panic!("a block of more than {MOST} writes");
}

// Property: a removal goes past what it took only once the disk has it, as a power cut brings the rows back and nobody looks
// for them again. Source of truth: the calls of the disk, which this test refuses one after the other.
#[tokio::test(flavor = "multi_thread")]
async fn a_removal_is_done_once_the_disk_has_it() {
    let mut db = TempDb::new().await;
    let relay = relays(&db, 1).await[0];
    collected(&db, &[of_import(1).1[0].clone()], &[relay]).await;
    let (run, ended) = imports(db.store(), 0, || ()).await;
    ended.unwrap();
    let good = Arc::new(AtomicI64::new(0));
    let left = Arc::clone(&good);
    db.sync_with(move || match left.fetch_sub(1, Ordering::SeqCst) > 0 {
        true => Ok(()),
        false => Err("refused".to_owned()),
    });
    // The copies, then the events and all else; an import keeps the list of its events until these are gone.
    for (what, calls) in [
        (What::Pubkey(of_import(1).1[0].pubkey), 2),
        (What::Import(run), 2),
    ] {
        let id = door::ask(db.store(), what).await.unwrap().id;
        for call in 0..=calls {
            good.store(i64::from(call > 0), Ordering::SeqCst);
            let end = loop {
                match door::go_on(db.store()).await {
                    Ok(Turn::More | Turn::Waits(Waits::Writers(_))) => {}
                    end => break end,
                }
            };
            let removals = door::removals(db.store()).await.unwrap();
            let is_done = removals.iter().any(|r| r.id == id && r.done_at.is_some());
            let is_refused = matches!(end, Err(Error::DiskSync { .. }));
            assert_eq!(
                (is_refused, is_done),
                (call < calls, call == calls),
                "{call}: {end:?}"
            );
        }
    }
    assert_eq!(numbers(&db).await.1, 0);
}

// Property: an event that two imports brought stays when one of them is undone, and goes with the other one, also out of the
// tray, where only the first one wrote it. Source of truth: the two files, which have the same four events.
#[tokio::test(flavor = "multi_thread")]
async fn an_event_of_two_imports_goes_with_the_second() {
    let (db, mut runs) = (TempDb::new().await, Vec::new());
    for name in ["one", "two"] {
        let (run, ended) = imports_file(db.store(), name, 0, || ()).await;
        ended.unwrap();
        runs.push(run);
    }
    for (run, left) in runs.into_iter().zip([4, 0]) {
        door::ask(db.store(), What::Import(run)).await.unwrap();
        goes_on(db.store()).await.unwrap();
        assert_eq!(numbers(&db).await, (left, left));
    }
    let tray = "SELECT count() FROM tray_events";
    assert_eq!(chain_common::ch_count(&db, tray).await, 0);
}

// Property: an event of an import that is undone stays when a relay lists it before the next start of collect, which knows it
// by its id alone: also where a pubkey was removed, so that each copy is asked whose it is. Source of truth: the rows that
// were written here.
#[tokio::test(flavor = "multi_thread")]
async fn a_listed_event_outlives_the_import_that_brought_it() {
    let db = TempDb::new().await;
    let relay = relays(&db, 1).await[0];
    let mut collect = collect_runs(&db).await;
    let (run, ended) = imports(db.store(), 0, || ()).await;
    ended.unwrap();
    let ([listed, other], _) = of_import(0);
    for what in [What::Pubkey(pubkey(9)), What::Import(run)] {
        door::ask(db.store(), what).await.unwrap();
    }
    let waits = goes_on(db.store()).await;
    assert_eq!(waits, Err("CollectStart".to_owned()));

    let change = PresenceChange {
        created_at: listed.created_at,
        id: listed.id,
        kind: listed.kind,
        pubkey: None,
        seq: 0,
        method: Method::Neg,
        noticed_ms: SEAL_MS - 500,
    };
    let time = Window {
        t_from: listed.created_at,
        t_to: listed.created_at + 1,
    };
    let mut epoch = testkit::epoch(0);
    epoch.push_reading(ReadingRows::new(&reading(relay, time, 0), &[change]).unwrap());
    testkit::seal(&mut epoch, SEAL_MS, W_MS);
    testkit::commit(&mut collect, &mut epoch).await.unwrap();
    drop(collect);
    let _next = collect_runs(&db).await;
    goes_on(db.store()).await.unwrap();
    let left = "SELECT DISTINCT concat(lower(hex(id)), ' ', toString(relay_url_id)) FROM copy_changes \
                WHERE (created_at, id) IN (SELECT created_at, id FROM events)";
    let left: Vec<String> = db.clickhouse().query(left).fetch_all().await.unwrap();
    assert_eq!(left, [format!("{} {}", hex::encode(listed.id.0), relay.0)]);
    assert_eq!(
        numbers(&db).await.1,
        1,
        "and not {}",
        hex::encode(other.id.0)
    );
}

// Property: an import is undone while collect runs: its copies go at once, and the events that it alone brought wait for the
// next start of collect, which may call them known until then; one that a relay gives meanwhile stays. Source of truth: the
// rows that were written here.
#[tokio::test(flavor = "multi_thread")]
async fn an_undone_import_waits_for_the_next_start_of_collect() {
    let db = TempDb::new().await;
    let relay = relays(&db, 1).await[0];
    let mut collect = collect_runs(&db).await;
    let (run, ended) = imports(db.store(), 0, || ()).await;
    ended.unwrap();
    let ([given, lost], _) = of_import(0);
    door::ask(db.store(), What::Import(run)).await.unwrap();
    let waits = goes_on(db.store()).await;
    assert_eq!(waits, Err("CollectStart".to_owned()));
    let copies = "SELECT count() FROM copy_changes WHERE import_id > 0";
    assert_eq!(chain_common::ch_count(&db, copies).await, 0);

    commits(&mut collect, std::slice::from_ref(&given), &[relay], KNOWN).await;
    drop(collect);
    let _next = collect_runs(&db).await;
    goes_on(db.store()).await.unwrap();
    let left = "SELECT lower(hex(id)) FROM events ORDER BY id";
    let left: Vec<String> = db.clickhouse().query(left).fetch_all().await.unwrap();
    assert_eq!(
        left,
        [hex::encode(given.id.0)],
        "and not {}",
        hex::encode(lost.id.0)
    );
}
