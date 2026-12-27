//! The refetch of the kinds of a level raise (docs/spec/collect.md#refetch, docs/spec/cli.md#refetch) through the role:
//! the command and the step of maintain write the rows, collect asks them of replay relays, and the record is read with
//! SQL of this test.

use bigbrotr_jobs::io::refetch::{self, Action, RefetchCmd, RefetchDoc, Step};
use bigbrotr_jobs::stats::run::Job;
use bigbrotr_store::disk::DiskFreeMin;
use bigbrotr_store::ops::prune::KindList;

use super::neg::{ids_of, of_kind, verdicts};
use super::own::Own;
use super::relays::set_state;
use super::*;

const LONG: u16 = 30_023;
/// History asks nothing of its own: it goes back to a second after the plan's clock.
pub(super) const NO_HISTORY: u64 = START_S + 200 * 86_400;
const DAY_MS: i64 = 86_400_000;

/// Writes the bodies of `copies` at `level` with a `req` sighting each, five days ago: one acknowledged epoch.
async fn store_at(db: &TempDb, copies: &[(&Event, RelayId)], level: Level) {
    let mut writer = db.writer().await;
    let pool = Pool::new(1 << 20, 1 << 20, 1 << 20);
    let mut epoch = testkit::epoch(1);
    let at = crate::date::now_ms() - 5 * DAY_MS;
    for (e, relay) in copies {
        let r = Received {
            relay: *relay,
            session: SessionId(1),
            method: Method::Req,
            raw: e.to_json().into(),
            recv_ms: at,
            permit: pool.try_take(PoolKind::Live, 1).unwrap(),
        };
        let copy = verify::admit(&r, &KindPolicy::all(level), 512 << 10, |_| None).unwrap();
        epoch.push(copy, Seen::New);
    }
    testkit::seal(&mut epoch, at, at);
    writer.commit(&epoch).await.unwrap();
}

/// collect started with every kind at `full`.
async fn raised(db: &TempDb) {
    let sql = "INSERT INTO config_log (at, provenance, levels, since) VALUES (now64(3), 'all', '{\"default\":\"full\"}', 0)";
    db.clickhouse().query(sql).execute().await.unwrap();
}

fn job<'a>(db: &'a TempDb, url: &'a str) -> Job<'a> {
    Job {
        store: db.store(),
        postgres_url: url,
        disk_free_min: DiskFreeMin::Bytes(1),
        turns: None,
    }
}

async fn command(db: &TempDb, kinds: &str, cancel: bool) -> RefetchDoc {
    let cmd = RefetchCmd {
        kinds: Some(KindList::parse(kinds).unwrap()),
        since: None,
        dry_run: false,
        cancel,
    };
    let url = db.postgres_url();
    let run = refetch::Run {
        job: job(db, &url),
        policy: &KindPolicy::all(Level::Full),
        now: SystemTime::now(),
    };
    cmd.run(run).await.unwrap()
}

/// One step of the job of maintain.
async fn step(db: &TempDb) -> Step {
    let url = db.postgres_url();
    refetch::step(job(db, &url), SystemTime::now())
        .await
        .unwrap()
}

/// The steps of maintain beside `role` until the refetch of a kind ends: its raised and not served events and those
/// with no holder.
async fn to_its_end(role: &mut Role, db: &TempDb) -> (u64, u64, u64) {
    let ended = Mutex::new(None);
    role.until("the end of the refetch", || async {
        if let Step::Ended { no_holder, end, .. } = step(db).await {
            *ended.lock().unwrap() = Some((end.raised, end.not_served, no_holder));
        }
        ended.lock().unwrap().is_some()
    })
    .await;
    ended.into_inner().unwrap().unwrap()
}

/// The stored rows of the record, one an id: its level, its content and its insert day.
async fn stored(db: &TempDb) -> BTreeMap<String, (String, String, u16)> {
    let sql = "SELECT lower(hex(id)), toString(level), content, ins FROM events FINAL";
    let rows = db.clickhouse().query(sql);
    let rows: Vec<(String, String, String, u16)> = rows.fetch_all().await.unwrap();
    let n = rows.len();
    let by_id: BTreeMap<_, _> = rows
        .into_iter()
        .map(|(id, l, c, i)| (id, (l, c, i)))
        .collect();
    assert_eq!(by_id.len(), n, "an id with two rows");
    by_id
}

fn hex_of(e: &Event) -> String {
    hex::encode(e.id.0)
}

/// The rows of `refetch` that name `relay`.
pub(super) async fn refetch_rows(db: &TempDb, relay: RelayId) -> i64 {
    let rows = "SELECT count(*) FROM refetch WHERE $1 = ANY (relays)";
    pg_count(db, rows, relay).await
}

/// A job asks the bodies of `events` of `relay`: their rows in `refetch`.
pub(super) async fn ask(db: &TempDb, relay: RelayId, events: &[Event]) {
    let ids: Vec<Vec<u8>> = events.iter().map(|e| e.id.0.to_vec()).collect();
    let relay = i32::try_from(relay.0).unwrap();
    let rows = "INSERT INTO refetch (job, id, relays) SELECT $1::int8, id, ARRAY[$1::int4] FROM unnest($2::bytea[]) AS id";
    let rows = rows.replace("$1::int4", "$3::int4");
    let of: [&(dyn tokio_postgres::types::ToSql + Sync); 3] = [&i64::from(relay), &ids, &relay];
    db.postgres().execute(rows.as_str(), &of).await.unwrap();
}

/// A wiring in which nothing but the refetch has work.
async fn refetch_only(db: &TempDb, relays: &[(RelayId, RelayUrl)]) -> Role {
    Role::start(db, relays, NO_HISTORY).await
}

// Property: every event of the raised kind that a relay still serves is `full` with its content and its first insert
// day, and counts as no new event: the rows of the record are as many, and none has the insert day of now; each counts
// in `late` of a rebuild that is done, the others not. The others stay as they are: two that no relay serves any more
// (counted not served, and in no session's `missing`), one that only an import brought (no holder), one that a mark
// lowered (no row), one of a kind that is not in the list. History runs beside it and loads the window, so the ids are
// known to the map. Kind 30078 has no stored event and ends too. Source of truth: the events given to the three replay
// relays, and the rows that this test wrote.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn raise_then_refetch() {
    let db = TempDb::new().await;
    let events = of_kind(14, LONG, NOV_1 + 100);
    let (served, rest) = events.split_at(10);
    let [gone, gone_too, imported, lowered] = rest else {
        unreachable!()
    };
    let other = of_kind(1, 1, NOV_1 + 50).remove(0);
    let corpus: Vec<Event> = served
        .iter()
        .chain([imported, lowered, &other])
        .cloned()
        .collect();
    let net = bigbrotr_replay::Server::spawn(Config {
        corpus,
        relays: 3,
        rate: Rate::off(),
        hostile: Vec::new(),
        classes: Vec::new(),
        served_log: None,
    })
    .await
    .unwrap();
    let relays = relays(&db, &net).await;
    let [a, b, c] = [0, 1, 2].map(|i| relays[i].0);
    let row = "INSERT INTO relay (url, norm_version, network, state, state_at, discovered_at, discovered_source) \
               VALUES ('import:x', 1, 'import', 'active', now(), now(), 'import:1') RETURNING id";
    let pseudo: i32 = db.postgres().query_one(row, &[]).await.unwrap().get(0);
    let pseudo = RelayId(u32::try_from(pseudo).unwrap());
    let holders = [a, b, c].into_iter().cycle();
    let copies: Vec<(&Event, RelayId)> = served
        .iter()
        .chain([gone, gone_too, lowered, &other])
        .zip(holders)
        .chain([(imported, pseudo)])
        .collect();
    store_at(&db, &copies, Level::Lean).await;
    db.lower(&lowered.id).await;
    let before = stored(&db).await;
    assert_eq!(before.len(), 15);
    assert!(
        before
            .values()
            .all(|(level, content, _)| level != "full" && content.is_empty())
    );

    raised(&db).await;
    let doc = command(&db, "30023,30078", false).await;
    let plans: Vec<_> = doc
        .kinds
        .iter()
        .map(|k| (k.kind, k.events, k.no_holder))
        .collect();
    assert_eq!(
        plans,
        [(LONG, Some(13), Some(1)), (30_078, Some(0), Some(0))]
    );
    let done = "INSERT INTO level_raise (tbl, kind, raised, state, rebuilt_at) \
                SELECT 'facet_month', kind, now(), 'done', now() FROM unnest(ARRAY[1, 30023]) AS kind";
    db.postgres().execute(done, &[]).await.unwrap();
    // The marked event and the other kind have no row: collect asks none for them.
    assert_eq!(step(&db).await, Step::Runs(Kind(LONG)));
    let rows = "SELECT encode(id, 'hex') FROM refetch";
    let rows = db.postgres().query(rows, &[]).await.unwrap();
    let asked: BTreeSet<String> = rows.iter().map(|row| row.get(0)).collect();
    let of: Vec<Event> = served.iter().chain([gone, gone_too]).cloned().collect();
    assert_eq!(asked, hex_ids(&of));
    let mut role = Role::start(&db, &relays, NOV_1).await;
    assert_eq!(to_its_end(&mut role, &db).await, (10, 2, 1));
    assert_eq!(to_its_end(&mut role, &db).await, (0, 0, 0), "kind 30078");
    assert_eq!(step(&db).await, Step::Idle);
    role.stop().await;

    let mut want = before;
    for e in served {
        let row = want.get_mut(&hex_of(e)).unwrap();
        (row.0, row.1) = ("full".to_owned(), e.content.clone());
    }
    assert_eq!(stored(&db).await, want);
    let new =
        "SELECT count() FROM events WHERE ins >= toUInt16(toUnixTimestamp(now()) / 86400) - 1";
    assert_eq!(
        db.clickhouse().query(new).fetch_one::<u64>().await.unwrap(),
        0
    );
    let late = "SELECT kind, late FROM level_raise ORDER BY kind";
    let late = db.postgres().query(late, &[]).await.unwrap();
    let late: Vec<(i32, i64)> = late.iter().map(|row| (row.get(0), row.get(1))).collect();
    assert_eq!(late, [(1, 0), (30_023, 10)]);
    let missing = "SELECT sum(missing) FROM sessions FINAL";
    assert_eq!(
        db.clickhouse()
            .query(missing)
            .fetch_one::<u64>()
            .await
            .unwrap(),
        0
    );
    let open = "SELECT count(*) FROM refetch WHERE $1 >= 0";
    assert_eq!(pg_count(&db, open, RelayId(0)).await, 0);
}

// Property: a cancel in the middle ends the job, leaves no row of it and keeps the bodies that came; no later step of
// collect or of maintain asks or writes more. Then a new refetch brings the rest. The relay serves 500 ids a request, one request a step of the plan, so the cancel after the first answer finds
// 700 ids open. Source of truth: the level of each stored row, `refetch`, `job` and the request log.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn cancel_stops() {
    let db = TempDb::new().await;
    let events = of_kind(1_200, LONG, NOV_1);
    let mut own = Own::default();
    let relay = own.add(&db, &events, ReplayClass::Paged, None).await;
    let copies: Vec<(&Event, RelayId)> = events.iter().map(|e| (e, relay)).collect();
    store_at(&db, &copies, Level::Lean).await;
    raised(&db).await;
    command(&db, "30023", false).await;
    assert_eq!(step(&db).await, Step::Runs(Kind(LONG)));
    assert_eq!(refetch_rows(&db, relay).await, 1_200);

    let full = || async {
        stored(&db)
            .await
            .values()
            .filter(|(level, ..)| level == "full")
            .count()
    };
    let wiring = Wiring {
        every: Duration::from_secs(86_400),
        ..Wiring::default()
    };
    let mut role = Role::start_with(&db, &own.relays, NO_HISTORY, wiring).await;
    while full().await == 0 {
        assert!(role.steps() < 100, "no richer row");
        role.step_and_epoch().await;
    }
    let doc = command(&db, "30000-30100", true).await;
    assert_eq!((doc.action, doc.kinds.len()), (Action::Cancelled, 1));
    assert_eq!(refetch_rows(&db, relay).await, 0);
    let asked = || own.asked(0).iter().map(BTreeSet::len).sum::<usize>();
    let at_cancel = asked();
    for _ in 0..4 {
        role.step_and_epoch().await;
        assert_eq!(step(&db).await, Step::Idle);
    }
    role.until("a body on its way at the cancel is written too", || async {
        full().await == at_cancel
    })
    .await;
    let asked = asked();
    assert_eq!(asked, at_cancel);
    assert!((500..1_200).contains(&asked), "{asked} asked");
    assert_eq!(refetch_rows(&db, relay).await, 0);

    command(&db, "30023", false).await;
    let mut end = None;
    while end.is_none() {
        assert!(role.steps() < 100, "the second refetch does not end");
        if let Step::Ended { end: e, .. } = step(&db).await {
            end = Some((e.raised, e.not_served));
        }
        role.step_and_epoch().await;
    }
    assert_eq!(end, Some((u64::try_from(1_200 - asked).unwrap(), 0)));
    assert_eq!(full().await, 1_200);
    role.stop().await;
}

// Property: a stop of collect and of maintain in the middle loses nothing and leaves no wait: the rows stay, the next
// start asks the ids whose body did not come, and the refetch ends with every event at `full` and its first insert day.
// Race: the kill comes with a body request on its way. Source of truth: the stored rows and `refetch`.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_restart_goes_on() {
    let db = TempDb::new().await;
    let events = of_kind(700, LONG, NOV_1);
    let mut own = Own::default();
    let relay = own.add(&db, &events, ReplayClass::Paged, None).await;
    let copies: Vec<(&Event, RelayId)> = events.iter().map(|e| (e, relay)).collect();
    store_at(&db, &copies, Level::Lean).await;
    let before = stored(&db).await;
    raised(&db).await;
    command(&db, "30023", false).await;
    step(&db).await;
    let mut first = refetch_only(&db, &own.relays).await;
    first
        .until("a request", || async { !own.asked(0).is_empty() })
        .await;
    first.kill().await;
    assert!(refetch_rows(&db, relay).await > 0);

    let mut second = refetch_only(&db, &own.relays).await;
    assert_eq!(to_its_end(&mut second, &db).await, (700, 0, 0));
    second.stop().await;
    let after = stored(&db).await;
    assert!(
        after
            .values()
            .all(|(level, content, _)| level == "full" && !content.is_empty())
    );
    let days = |rows: &BTreeMap<String, (String, String, u16)>| -> Vec<u16> {
        rows.values().map(|(.., ins)| *ins).collect()
    };
    assert_eq!(days(&after), days(&before));
}

// Property: a relay that serves another body under the id of a stored event changes nothing: the copy is rejected, the
// stored row keeps its level and its content, and after three asks the event counts as not served. When an honest relay
// holds the event too, its body comes from there. Source of truth: the two events that the honest relay has, and the
// verdicts of the stage.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn another_body_for_the_id_changes_nothing() {
    let db = TempDb::new().await;
    let events = of_kind(2, LONG, NOV_1);
    let forged = events.iter().map(|e| {
        let mut forged = e.clone();
        forged.content = "another body".to_owned();
        forged
    });
    let net = bigbrotr_replay::Server::spawn(replay(2)).await.unwrap();
    for e in forged {
        net.publish(0, e);
    }
    net.publish(1, events[1].clone());
    let relays = relays(&db, &net).await;
    for (relay, _) in &relays {
        asks::write_class(&db, *relay, Class::Live).await;
    }
    let (hostile, honest) = (relays[0].0, relays[1].0);
    let copies = [
        (&events[0], hostile),
        (&events[1], hostile),
        (&events[1], honest),
    ];
    store_at(&db, &copies, Level::Lean).await;
    raised(&db).await;
    command(&db, "30023", false).await;
    let mut role = refetch_only(&db, &relays).await;
    assert_eq!(to_its_end(&mut role, &db).await, (1, 1, 0));
    assert!(verdicts(&role.verdicts, "bad_id") >= 3);
    role.stop().await;
    assert_eq!(times_asked(&net, 0, &events[0].id), 3);
    let rows = stored(&db).await;
    let of = |e: &Event| {
        let (level, content, _) = &rows[&hex_of(e)];
        (level.clone(), content.clone())
    };
    assert_eq!(of(&events[0]), ("lean".to_owned(), String::new()));
    assert_eq!(
        of(&events[1]),
        ("full".to_owned(), events[1].content.clone())
    );
}

fn replay(relays: usize) -> Config {
    Config {
        corpus: Vec::new(),
        relays,
        rate: Rate::off(),
        hostile: Vec::new(),
        classes: Vec::new(),
        served_log: None,
    }
}

// Property: an event that a prune removed after its row was written stays removed: its body writes no event row, and
// its row in `refetch` goes. One that a mark lowered meanwhile stays lowered. Race: both come between the page of maintain
// and the request of collect. Source of truth: the rows that this test deleted and lowered.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_prune_beside_it_brings_nothing_back() {
    let db = TempDb::new().await;
    let events = of_kind(3, LONG, NOV_1);
    let mut own = Own::default();
    let relay = own.add(&db, &events, ReplayClass::Paged, None).await;
    let copies: Vec<(&Event, RelayId)> = events.iter().map(|e| (e, relay)).collect();
    store_at(&db, &copies, Level::Lean).await;
    raised(&db).await;
    command(&db, "30023", false).await;
    step(&db).await;
    assert_eq!(refetch_rows(&db, relay).await, 3);
    db.lower(&events[1].id).await;
    let deleted = "DELETE FROM events WHERE id = unhex(?) SETTINGS lightweight_deletes_sync = 2";
    let deleted = db.clickhouse().query(deleted).bind(hex_of(&events[0]));
    deleted.execute().await.unwrap();

    let mut role = refetch_only(&db, &own.relays).await;
    to_its_end(&mut role, &db).await;
    role.stop().await;
    assert_eq!(
        own.asked(0).into_iter().flatten().collect::<BTreeSet<_>>(),
        ids_of(&events)
    );
    let levels = stored(&db)
        .await
        .into_iter()
        .map(|(id, (level, ..))| (id, level));
    let want = [(&events[1], "meta"), (&events[2], "full")];
    assert_eq!(
        levels.collect::<BTreeMap<_, _>>(),
        want.map(|(e, level)| (hex_of(e), level.to_owned())).into()
    );
    assert_eq!(refetch_rows(&db, relay).await, 0);
}

// Property: no body of a refetch goes above the level of collect, and at credit 0 nothing is asked and no wait ends.
// Restricted: collect runs with the kind at `lean`, as after a file that went back. The relay is asked once for the
// event, the row stays `lean` with its first insert day, and the event counts as not served. Source of truth: the
// request log, and `refetch` while the credit is 0, for longer on the plan's clock than an id waits for a relay.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn credit_and_level_of_collect_hold() {
    let db = TempDb::new().await;
    let events = of_kind(1, LONG, NOV_1);
    let mut own = Own::default();
    let relay = own.add(&db, &events, ReplayClass::Paged, None).await;
    store_at(&db, &[(&events[0], relay)], Level::Lean).await;
    let before = stored(&db).await;
    raised(&db).await;
    command(&db, "30023", false).await;
    step(&db).await;
    let wiring = Wiring {
        credit: 0,
        policy: KindPolicy::all(Level::Lean),
        ..Wiring::default()
    };
    let mut role = Role::start_with(&db, &own.relays, NO_HISTORY, wiring).await;
    asks::steps_on(&mut role, 10).await;
    assert!(own.asked(0).is_empty());
    assert_eq!(refetch_rows(&db, relay).await, 1);

    role.credit.set(CREDIT);
    assert_eq!(to_its_end(&mut role, &db).await, (0, 1, 0));
    role.stop().await;
    assert_eq!(own.asked(0), [ids_of(&events)]);
    assert_eq!(stored(&db).await, before);
}

// Property: an id none of whose relays can be asked holds the job for an hour of the plan's clock and no longer: its
// row goes, and it counts as not served. The row of an id with a second relay goes with the body from there. The first
// relay is no active one any more, so it has no actor. Source of truth: `refetch` before and after that hour.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_relay_that_left_ends_the_wait() {
    let db = TempDb::new().await;
    let events = of_kind(2, LONG, NOV_1);
    let mut own = Own::default();
    let up = own.add(&db, &events, ReplayClass::Paged, None).await;
    let left = db
        .store()
        .relay_id(&canonical("ws://left.test").unwrap(), "operator")
        .await
        .unwrap();
    let copies = [(&events[0], left), (&events[1], left), (&events[1], up)];
    store_at(&db, &copies, Level::Lean).await;
    raised(&db).await;
    command(&db, "30023", false).await;
    step(&db).await;
    set_state(&db, left, "dormant").await;
    assert_eq!(
        (refetch_rows(&db, left).await, refetch_rows(&db, up).await),
        (2, 1)
    );
    let wiring = Wiring {
        every: Duration::from_secs(86_400),
        ..Wiring::default()
    };
    let mut role = Role::start_with(&db, &own.relays, NO_HISTORY, wiring).await;
    // 3,000 s of the plan's clock.
    while role.steps() < 6 {
        role.step_and_epoch().await;
    }
    role.until("the body from the second relay", || async {
        (refetch_rows(&db, left).await, refetch_rows(&db, up).await) == (1, 0)
    })
    .await;
    assert_eq!(step(&db).await, Step::Runs(Kind(LONG)));
    while role.steps() < 9 {
        role.step_and_epoch().await;
    }
    role.until("the rows of the other id go", || async {
        refetch_rows(&db, left).await == 0
    })
    .await;
    assert_eq!(to_its_end(&mut role, &db).await, (1, 1, 0));
    role.stop().await;
}

// Property: the time at credit 0 is no part of the hour that an id waits for a relay, and it does not start that hour
// again: with every third step at credit 0 the row stays for 3,000 s with credit, 4,200 s of the plan's clock, and goes
// at 3,600 s with credit, so the job ends. The one relay of the event is dormant. Source of truth: the step of the
// runner's line that drops the row, by the steps of the plan, 600 s each, and `refetch` after it.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn credit_0_stops_the_hour_of_an_id() {
    let db = TempDb::new().await;
    let events = of_kind(1, LONG, NOV_1);
    let mut own = Own::default();
    own.add(&db, &[], ReplayClass::Paged, None).await;
    let left = db
        .store()
        .relay_id(&canonical("ws://left.test").unwrap(), "operator")
        .await
        .unwrap();
    store_at(&db, &[(&events[0], left)], Level::Lean).await;
    raised(&db).await;
    command(&db, "30023", false).await;
    step(&db).await;
    set_state(&db, left, "dormant").await;
    let wiring = Wiring {
        every: Duration::from_secs(86_400),
        credit_at: Some(|step| if step % 3 == 0 { 0 } else { CREDIT }),
        ..Wiring::default()
    };
    let mut role = Role::start_with(&db, &own.relays, NO_HISTORY, wiring).await;
    // At the read of step 11 step 10 has ended.
    while role.steps() < 11 {
        role.step().await;
    }
    let dropped: Vec<u64> = {
        let tapped = role.tapped.lock().unwrap();
        let line = "no relay to ask for these ids of a refetch";
        let of_it = tapped.log.iter().filter(|(_, message, _)| message == line);
        of_it.map(|(step, ..)| *step).collect()
    };
    assert_eq!(dropped, [10]);
    assert_eq!(refetch_rows(&db, left).await, 0);
    assert_eq!(to_its_end(&mut role, &db).await, (0, 1, 0));
    role.stop().await;
}
