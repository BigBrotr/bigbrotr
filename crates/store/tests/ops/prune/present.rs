//! What a removal of whole months leaves (docs/spec/data.md#present-state): the newest profile, contact list and relay
//! list of each author, and the requests that name one. The events are signed here, and SQL of this module reads what
//! stays.

use bigbrotr_core::Kind;
use bigbrotr_replay::fixtures::{keys, signed};

use super::*;

/// Versions of three authors, each with whether it stays when the months before `M` go: the newest of a kind, wherever
/// it is dated; at an equal `created_at` the one with the lowest id; the one before a version that is dated in the
/// future, which does not compete; and none of another kind with versions.
fn versions() -> Vec<(Event, bool)> {
    let authors = keys();
    let day = |m: &str, d: u64| month(m).start_s() + d * 86_400;
    let version = |author: usize, at: u64, kind: u16, content: &str| {
        signed(&authors[author], at, Kind(kind), Vec::new(), content.into())
    };
    let mut same = ["a", "b"].map(|content| version(1, day("2024-11", 9), 10_002, content));
    same.sort_by_key(|e| e.id);
    let [lowest, other] = same;
    vec![
        (version(0, day("2024-11", 3), 0, "first"), false),
        (version(0, day("2024-12", 3), 0, "newest"), true),
        (version(0, day("2024-11", 4), 3, "superseded"), false),
        (version(0, day(M, 4), 3, "in a month that stays"), true),
        (lowest, true),
        (other, false),
        (version(1, 1_500_000_000, 0, "before 2020"), true),
        (
            version(2, day("2024-12", 5), 0, "the last that competes"),
            true,
        ),
        (version(2, 2_300_000_000, 0, "dated in the future"), true),
        (
            version(2, day("2024-11", 5), 10_000, "a list of mutes"),
            false,
        ),
    ]
}

/// The ids of `table` whose event is dated before `M`, and the number of their rows.
async fn before_of(db: &TempDb, table: &str) -> (BTreeSet<String>, u64) {
    let sql = format!(
        "SELECT groupUniqArray(lower(hex(id))), count() FROM {table} WHERE created_at < {}",
        m_start()
    );
    let (ids, rows): (Vec<String>, u64) = db.clickhouse().query(&sql).fetch_one().await.unwrap();
    (ids.into_iter().collect(), rows)
}

// Property: `prune --before` and `keep` leave the newest profile, contact list and relay list of each author with its
// sightings and transitions, and nothing else of the months that go. A run that was killed after any step ends with the
// same record. The months read `removed`, and a second run finds nothing to remove, until another event of them comes: it
// goes, and the newest versions stay again. `prune --kinds` takes them, as the file skips the kind. No table of the run is
// left. Source of truth: docs/spec/data.md#present-state, and the versions marked by hand (`versions`).
#[tokio::test]
async fn the_present_state_stays() {
    let versions = versions();
    let all: Vec<Event> = (versions.iter().map(|(e, _)| e.clone()))
        .chain(events())
        .collect();
    let stays: Vec<&Event> = (versions.iter().filter(|(_, stays)| *stays))
        .map(|(e, _)| e)
        .filter(|e| e.created_at < m_start())
        .collect();
    let want: BTreeSet<String> = stays.iter().map(|e| hex::encode(e.id.0)).collect();
    assert_eq!(want.len(), 4);
    let made = async || {
        let db = TempDb::with_views().await;
        let (relays, _) = record(&db, &all).await;
        let of_each: Vec<(&Event, u64)> = all.iter().map(|e| (e, 1)).collect();
        audited(&db, relays[0], &of_each).await;
        (db, relays)
    };
    let holds = async |db: &TempDb, name: &str| {
        for (table, each) in [("events", 1), ("sightings", 2), ("transitions", 1)] {
            let left = before_of(db, table).await;
            assert_eq!(left, (want.clone(), 4 * each), "{name}: {table}");
        }
        let tables = "SELECT count() FROM system.tables WHERE database = currentDatabase() AND endsWith(name, '_next')";
        let tables: u64 = db.clickhouse().query(tables).fetch_one().await.unwrap();
        assert_eq!(tables, 0, "{name}");
        doctor_clean(db).await;
    };

    let (db, relays) = made().await;
    let rows = |of: &[(BTreeSet<String>, u64)]| of.iter().map(|t| t.1).sum::<u64>();
    let count = async |db: &TempDb| {
        let mut of = Vec::new();
        for table in ["events", "sightings", "transitions"] {
            of.push(before_of(db, table).await);
        }
        rows(&of)
    };
    let before = count(&db).await;
    let done = prune_m(db.store()).await.unwrap();
    assert_eq!((done.id, done.rows), (Some(1), before - 16));
    // The partition before 2020 holds a version that stays, and nothing else.
    assert_eq!(done.months, [202_411, 202_412]);
    holds(&db, "--before").await;

    let again = prune_m(db.store()).await.unwrap();
    assert_eq!((again.id, again.months), (None, Vec::<u32>::new()));
    let note = synthetic_at(1, month("2024-11").start_s() + 50_000).remove(0);
    let mut writer = db.writer().await;
    commit(&mut writer, 2, &[(&note, relays[0], Seen::New)]).await;
    // Of the months before `M` only that of the note has a row that goes, and the months of a plan run without a hole up to
    // `M`. What stays is not in its rows, an estimate: the 2 that go at least, and less than the 6 of the month.
    let plan = prune::before(db.store(), month(M), History::LiveOnly, None, true).await;
    let plan = plan.unwrap();
    assert_eq!(plan.months, [202_411, 202_412]);
    assert!((2..6).contains(&plan.rows), "{}", plan.rows);
    let kept = prune::keep(db.store(), month("2024-11")).await.unwrap();
    assert_eq!((kept.id, kept.rows), (Some(2), 2));
    holds(&db, "keep of a month that came again").await;

    let list = KindList::parse("0,10002").unwrap();
    let stores = vec![Level::Skip; 2];
    let kinds = Action::Kinds {
        list,
        to: None,
        before: Some(month(M)),
        stores,
    };
    let confirm = kinds.name();
    let gone = prune::apply(db.store(), kinds, Some(&confirm), false).await;
    assert_eq!(gone.unwrap().events, Some(4));
    assert_eq!(count(&db).await, 0);

    for stop in [1u8, 2, 3] {
        let (db, _) = made().await;
        let killed = Hooks::killed(stop);
        prune::before_with(db.store(), month(M), History::LiveOnly, killed)
            .await
            .unwrap();
        assert_eq!(prune::finish_running(db.store()).await.unwrap(), [1]);
        holds(&db, &format!("killed after step {stop}")).await;
    }
}

/// The ids of the profiles before `M` that the record holds.
async fn profiles(db: &TempDb) -> BTreeSet<String> {
    let sql = format!(
        "SELECT DISTINCT lower(hex(id)) FROM events WHERE kind = 0 AND created_at < {}",
        m_start()
    );
    let ids: Vec<String> = db.clickhouse().query(&sql).fetch_all().await.unwrap();
    ids.into_iter().collect()
}

fn profile(author: usize, at: u64, text: &str) -> Event {
    signed(&keys()[author], at, Kind(0), Vec::new(), text.into())
}

// Property: a profile that collect writes after a stop of the run stays, as the newest one of its author. Failing input: a
// prune stopped after step 1 or 2, a newer profile of a removed month, then the start that finishes it.
#[tokio::test]
async fn a_newer_version_after_a_stop_stays() {
    for stop in [1u8, 2] {
        let db = TempDb::with_views().await;
        let day = |d: u64| month("2024-12").start_s() + d * 86_400;
        let old = profile(0, day(1), "old");
        let all: Vec<Event> = events().into_iter().chain([old]).collect();
        let (relays, _) = record(&db, &all).await;
        prune::before_with(db.store(), month(M), History::LiveOnly, Hooks::killed(stop))
            .await
            .unwrap();
        let (newer, first) = (profile(0, day(2), "newer"), profile(1, day(3), "first"));
        let mut writer = db.writer().await;
        let copies = [
            (&newer, relays[0], Seen::New),
            (&first, relays[0], Seen::New),
        ];
        commit(&mut writer, 2, &copies).await;
        assert_eq!(prune::finish_running(db.store()).await.unwrap(), [1]);
        let want: BTreeSet<String> = [&newer, &first].map(|e| hex::encode(e.id.0)).into();
        let left = profiles(&db).await;
        assert!(want.is_subset(&left), "step {stop}: {left:?} of {want:?}");
        doctor_clean(&db).await;
    }
}

// Property: a request to delete that names nothing loses its sightings to a run that stops after step 2; the profile that
// it names comes then, so the start that finishes the run lets both stay, and `doctor` finds nothing wrong and counts the
// request as one that a prune left with no sighting. Failing input: that arrival, after which `doctor` exited 3 for good.
// Source of truth: the profile and the request signed here.
#[tokio::test]
async fn a_request_whose_profile_comes_after_a_stop() {
    let db = TempDb::with_views().await;
    let day = |m: &str, d: u64| month(m).start_s() + d * 86_400;
    let late = profile(0, day("2024-11", 2), "comes after the stop");
    let address = format!("0:{}:", hex::encode(late.pubkey.0));
    let tags = vec![vec!["a".to_owned(), address]];
    let request = signed(&keys()[0], day("2024-12", 3), Kind(5), tags, String::new());
    let all: Vec<Event> = events().into_iter().chain([request.clone()]).collect();
    let (relays, _) = record(&db, &all).await;
    prune::before_with(db.store(), month(M), History::LiveOnly, Hooks::killed(2))
        .await
        .unwrap();
    commit(&mut db.writer().await, 2, &[(&late, relays[0], Seen::New)]).await;
    assert_eq!(prune::finish_running(db.store()).await.unwrap(), [1]);
    let left = "SELECT lower(hex(id)) FROM events WHERE created_at < {M} ORDER BY created_at";
    let left = left.replace("{M}", &m_start().to_string());
    let left: Vec<String> = db.clickhouse().query(&left).fetch_all().await.unwrap();
    assert_eq!(left, [&late, &request].map(|e| hex::encode(e.id.0)));
    doctor_clean(&db).await;
    let kept = "SELECT lower(hex(id)) FROM prune_kept FINAL";
    let kept: Vec<String> = db.clickhouse().query(kept).fetch_all().await.unwrap();
    assert_eq!(kept, [hex::encode(request.id.0)]);
}

// Property: a run whose keys are gone (`prune_keys` is in no backup, and a restore gives the row `running`) still leaves
// the newest versions.
#[tokio::test]
async fn a_run_without_its_keys() {
    let db = TempDb::with_views().await;
    let newest = profile(0, month("2024-12").start_s() + 86_400, "newest");
    let all: Vec<Event> = events().into_iter().chain([newest.clone()]).collect();
    record(&db, &all).await;
    prune::before_with(db.store(), month(M), History::LiveOnly, Hooks::killed(1))
        .await
        .unwrap();
    db.clickhouse()
        .query("TRUNCATE TABLE prune_keys")
        .execute()
        .await
        .unwrap();
    assert_eq!(prune::finish_running(db.store()).await.unwrap(), [1]);
    assert_eq!(
        profiles(&db).await,
        BTreeSet::from([hex::encode(newest.id.0)])
    );
}

// Property: what a prune took leaves the target with the backups from before it, also of a month in which a profile stays:
// the next backup copies that partition whole. So it is after a prune that stopped between the change of a partition and
// its mark, and went on. Failing input: a backup, `prune --before`, a backup, and one that keeps none before it; PostgreSQL
// refuses the mark of the second month, which has its place already.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn what_went_leaves_the_target() {
    use super::super::backup::{clean, manifest, plan, start, target, today_alone};

    for stops in [false, true] {
        let db = TempDb::with_views().await;
        let stays = |author, of| profile(author, month(of).start_s() + 86_400, "stays");
        let kept = [stays(1, "2024-11"), stays(0, "2024-12")];
        let all: Vec<Event> = events().into_iter().chain(kept).collect();
        record(&db, &all).await;
        let target = target(&db).await;
        let t0 = start();
        let first = run(db.store(), &target, plan(t0)).await.unwrap();
        if stops {
            let refuse = "CREATE FUNCTION refuse() RETURNS trigger LANGUAGE plpgsql AS \
                          $$ BEGIN RAISE EXCEPTION 'no mark'; END $$; \
                          CREATE TRIGGER refuse BEFORE INSERT ON repeats FOR EACH ROW \
                          WHEN (NEW.part = 202412) EXECUTE FUNCTION refuse()";
            db.postgres().batch_execute(refuse).await.unwrap();
            prune_m(db.store()).await.unwrap_err();
            let goes_on = "DROP TRIGGER refuse ON repeats";
            db.postgres().batch_execute(goes_on).await.unwrap();
            assert_eq!(prune::finish_running(db.store()).await.unwrap(), [1]);
        } else {
            prune_m(db.store()).await.unwrap();
        }
        run(db.store(), &target, plan(t0 + 60)).await.unwrap();
        let last = run(db.store(), &target, today_alone(t0 + 86_400)).await;
        let last = last.unwrap();
        let last = manifest(&target, &last.id).await;
        let mut of_old = Vec::new();
        for t in last
            .tables
            .iter()
            .filter(|t| t.partition.starts_with("2024"))
        {
            if t.chain.iter().any(|piece| piece.contains(&first.id)) {
                of_old.push(t.table.clone());
            }
        }
        clean(&target).await;
        assert!(
            of_old.is_empty(),
            "stops {stops}: the pieces from before the prune stay for {of_old:?}"
        );
    }
}

// Property: a version that a newer one replaced after its month went goes with the next prune, and a month in which every
// row stays is in no plan. Failing input: `prune --before M`, a newer profile of the author after `M`, the same prune.
#[tokio::test]
async fn a_replaced_version_goes_with_the_next_prune() {
    let db = TempDb::with_views().await;
    let old = profile(0, month("2024-12").start_s() + 86_400, "old");
    let stays = profile(1, month("2024-11").start_s() + 86_400, "stays");
    let all: Vec<Event> = (events().into_iter())
        .chain([old.clone(), stays.clone()])
        .collect();
    let (relays, _) = record(&db, &all).await;
    prune_m(db.store()).await.unwrap();
    let ids =
        |of: &[&Event]| -> BTreeSet<String> { of.iter().map(|e| hex::encode(e.id.0)).collect() };
    assert_eq!(profiles(&db).await, ids(&[&old, &stays]));

    let newer = profile(0, m_start() + 40 * 86_400, "newer");
    let mut writer = db.writer().await;
    commit(&mut writer, 2, &[(&newer, relays[0], Seen::New)]).await;
    drop(writer);
    let again = prune_m(db.store()).await.unwrap();
    // The event and its two sightings; `record` commits each event of two relays.
    assert_eq!((again.months, again.rows), (vec![202_412], 3));
    assert_eq!(profiles(&db).await, ids(&[&stays]));
    assert_eq!(prune_m(db.store()).await.unwrap().id, None);
}

// Property: a request to delete or to vanish stays with a version that it names and that stays: by its id, by its address,
// or as all events of its author up to a time, wherever the version is. It goes when it names none, when it is older than
// what it names by address or as a whole, and when it is of another author. Without it a deleted profile would show as
// live after the next rebuild of the marks. Source of truth: docs/spec/data.md#current-state (the rows "deletion" and
// "vanish"), and the requests marked by hand.
#[tokio::test]
async fn the_requests_of_what_stays() {
    let db = TempDb::with_views().await;
    let day = |m: &str, d: u64| month(m).start_s() + d * 86_400;
    let authors = keys();
    let request = |author: usize, at: u64, kind: u16, tags: &[[&str; 2]]| {
        let tags = tags.iter().map(|t| t.map(str::to_owned).to_vec()).collect();
        signed(&authors[author], at, Kind(kind), tags, String::new())
    };
    let (deleted, vanished) = (
        profile(0, day("2024-11", 2), "asked to delete"),
        profile(1, day("2024-11", 2), "asked to vanish"),
    );
    let long_ago = profile(2, day("2023-05", 2), "asked long after");
    let (of_deleted, of_long_ago) = (hex::encode(deleted.id.0), hex::encode(long_ago.id.0));
    let address = format!("0:{}:", hex::encode(deleted.pubkey.0));
    let another = "ab".repeat(32);
    let requests = [
        (
            request(0, day("2024-12", 3), 5, &[["k", "0"], ["e", &of_deleted]]),
            true,
        ),
        // no time cut for an id
        (
            request(
                0,
                day("2024-11", 1),
                5,
                &[["e", &another], ["e", &of_deleted]],
            ),
            true,
        ),
        (request(0, day("2024-12", 4), 5, &[["a", &address]]), true),
        (request(0, day("2024-11", 1), 5, &[["a", &address]]), false),
        (request(0, day("2024-12", 5), 5, &[["e", &another]]), false),
        // no id, by the rule of a mark: docs/spec/statistics.md#deletion
        (
            request(
                0,
                day("2024-12", 6),
                5,
                &[["e", &of_deleted.to_uppercase()]],
            ),
            false,
        ),
        (
            request(1, day("2024-12", 3), 5, &[["e", &of_deleted]]),
            false,
        ),
        (
            request(1, day("2024-12", 4), 62, &[["relay", "ALL_RELAYS"]]),
            true,
        ),
        (
            request(1, day("2024-12", 5), 62, &[["relay", "wss://a.example"]]),
            true,
        ),
        (
            request(1, day("2024-11", 1), 62, &[["relay", "ALL_RELAYS"]]),
            false,
        ),
        (
            request(2, day("2024-12", 6), 5, &[["e", &of_long_ago]]),
            true,
        ),
    ];
    let all: Vec<Event> = (events().into_iter())
        .chain([deleted.clone(), vanished.clone(), long_ago.clone()])
        .chain(requests.iter().map(|(e, _)| e.clone()))
        .chain(synthetic_at(1, day("2023-05", 3)))
        .collect();
    let (relays, _) = record(&db, &all).await;
    let held = async || -> BTreeSet<String> {
        let sql = format!(
            "SELECT DISTINCT lower(hex(id)) FROM events WHERE kind IN (5, 62) AND created_at < {}",
            m_start()
        );
        let ids: Vec<String> = db.clickhouse().query(&sql).fetch_all().await.unwrap();
        ids.into_iter().collect()
    };
    let want: BTreeSet<String> = (requests.iter().filter(|(_, stays)| *stays))
        .map(|(e, _)| hex::encode(e.id.0))
        .collect();
    // The month of `long_ago` goes first, and that of its request later.
    for before in ["2024-01", M] {
        let since = History::LiveOnly;
        let done = prune::before(db.store(), month(before), since, Some(before), false).await;
        assert!(done.unwrap().id.is_some(), "{before}");
    }
    assert_eq!(held().await, want);
    let kept = [&deleted, &vanished, &long_ago].map(|e| hex::encode(e.id.0));
    assert_eq!(profiles(&db).await, BTreeSet::from(kept));
    assert_eq!(prune_m(db.store()).await.unwrap().id, None);
    doctor_clean(&db).await;

    // A newer profile takes the place of the deleted one, so its requests name nothing that stays.
    let newer = profile(0, m_start() + 86_400, "newer");
    let mut writer = db.writer().await;
    commit(&mut writer, 2, &[(&newer, relays[0], Seen::New)]).await;
    drop(writer);
    prune_m(db.store()).await.unwrap();
    let of_others: BTreeSet<String> = (requests.iter())
        .filter(|(e, stays)| *stays && e.pubkey != deleted.pubkey)
        .map(|(e, _)| hex::encode(e.id.0))
        .collect();
    assert_eq!(held().await, of_others);
}
