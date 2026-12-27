//! What a removal of whole months leaves (docs/spec/data.md#present-state): the newest profile, contact list and relay
//! list of each author. The versions are signed here, and SQL of this module reads what stays.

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
        let db = TempDb::new().await;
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
    assert_eq!((done.months[0], done.months.last()), (0, Some(&202_412)));
    holds(&db, "--before").await;

    let again = prune_m(db.store()).await.unwrap();
    assert_eq!((again.id, again.months), (None, Vec::<u32>::new()));
    let note = synthetic_at(1, month("2024-11").start_s() + 50_000).remove(0);
    let mut writer = db.writer().await;
    commit(&mut writer, 2, &[(&note, relays[0], Seen::New)]).await;
    let plan = prune::before(db.store(), month(M), History::LiveOnly, None, true).await;
    assert_eq!(plan.unwrap().rows, 2);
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
        let db = TempDb::new().await;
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

// Property: a run whose keys are gone (`prune_keys` is in no backup, and a restore gives the row `running`) still leaves
// the newest versions.
#[tokio::test]
async fn a_run_without_its_keys() {
    let db = TempDb::new().await;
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
// the next backup copies that partition whole. Failing input: a backup, `prune --before`, a backup, and one 36 days later.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn what_went_leaves_the_target() {
    use super::super::backup::{clean, manifest, plan, start, target};

    let db = TempDb::new().await;
    let kept = profile(0, month("2024-12").start_s() + 86_400, "stays");
    let all: Vec<Event> = events().into_iter().chain([kept]).collect();
    record(&db, &all).await;
    let target = target(&db).await;
    let t0 = start();
    let first = run(db.store(), &target, plan(t0)).await.unwrap();
    prune_m(db.store()).await.unwrap();
    run(db.store(), &target, plan(t0 + 60)).await.unwrap();
    let last = run(db.store(), &target, plan(t0 + 36 * 86_400))
        .await
        .unwrap();
    let last = manifest(&target, &last.id).await;
    let mut of_old = Vec::new();
    for t in last.tables.iter().filter(|t| t.partition == "202412") {
        if t.chain.iter().any(|piece| piece.contains(&first.id)) {
            of_old.push(t.table.clone());
        }
    }
    clean(&target).await;
    assert!(
        of_old.is_empty(),
        "the pieces from before the prune stay for {of_old:?}"
    );
}
