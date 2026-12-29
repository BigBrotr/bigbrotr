//! The ranges of many months (docs/spec/collect.md#ranges), and the relays that go on beside a slow one.

use super::asks::{write_class, write_class_at};
use super::spot::elsewhere;
use super::*;

/// 2026-12-15 12:00 and 2026-12-01 00:00: 84 months from the bottom of the calendar ones.
const DEC_15_2026: u64 = 1_797_336_000;
const DEC_2026: u64 = 1_796_083_200;
/// 2025-10-01 00:00, 15 months below the end of the month of `DEC_15_2026`.
const OCT_2025: u64 = 1_759_276_800;
/// 2022-02-01, 2022-03-01, 2022-04-01, 2024-07-01 and 2024-08-01 00:00.
const FEB_2022: u64 = 1_643_673_600;
const MAR_2022: u64 = 1_646_092_800;
const APR_2022: u64 = 1_648_771_200;
const JUL_2024: u64 = 1_719_792_000;
const AUG_2024: u64 = 1_722_470_400;

/// Each closed session of history of `relay` that is no revisit, in order: its status, the window that it asked and the
/// one that it covers.
pub(super) async fn sessions(db: &TempDb, relay: RelayId) -> Vec<(String, (u64, u64), (u64, u64))> {
    let rows: Vec<(String, u64, u64, u64, u64)> = db
        .clickhouse()
        .query(
            "SELECT toString(status), JSONExtractUInt(filter, 'since'), JSONExtractUInt(filter, 'until') + 1, t_from, t_to \
             FROM sessions FINAL WHERE relay = ? AND method IN ('req', 'neg') AND status != 'open' \
               AND NOT JSONExtractBool(filter, 'revisit') ORDER BY id",
        )
        .bind(relay.0)
        .fetch_all()
        .await
        .unwrap();
    let row = |(status, since, until, from, to)| (status, (since, until), (from, to));
    rows.into_iter().map(row).collect()
}

/// Waits until the `ok` sessions of history of each of `relays` reach down to `bottom`, and returns the windows that
/// each of them asked. They leave nothing out and ask nothing twice.
async fn down_to(
    db: &TempDb,
    role: &mut Role,
    relays: &[RelayId],
    bottom: u64,
) -> Vec<Vec<(u64, u64)>> {
    role.until("every relay down to the bottom", || async {
        let mut all = true;
        for r in relays {
            let rows = sessions(db, *r).await;
            all &= rows.iter().any(|(s, _, w)| s == "ok" && w.0 == bottom);
        }
        all
    })
    .await;
    let mut out = Vec::new();
    for r in relays {
        let mut asked = Vec::new();
        for (status, window, covered) in sessions(db, *r).await {
            assert_eq!((status.as_str(), window), ("ok", covered), "{r:?}");
            asked.push(window);
        }
        for pair in asked.windows(2) {
            assert_eq!(pair[1].1, pair[0].0, "{r:?}: {asked:?}");
        }
        out.push(asked);
    }
    out
}

/// A paged and a NIP-77 replay relay with `corpus`, and `relays` of the registry.
async fn both(
    db: &TempDb,
    corpus: Vec<Event>,
    nip77: Nip77,
    at: u64,
) -> (bigbrotr_replay::Handle, Vec<(RelayId, RelayUrl)>) {
    let net = bigbrotr_replay::Server::spawn(Config {
        corpus,
        relays: 2,
        rate: Rate::off(),
        hostile: Vec::new(),
        classes: vec![ReplayClass::Paged, ReplayClass::Nip77(nip77)],
        served_log: None,
    })
    .await
    .unwrap();
    let relays = relays(db, &net).await;
    write_class_at(db, relays[0].0, Class::Paged, at).await;
    write_class_at(db, relays[1].0, Class::Nip77, at).await;
    (net, relays)
}

/// The sessions of the walks so far read what the relays gave of `months` months, each once, in `statements` statements, and
/// nothing of one relay alone.
async fn months_read_once(db: &TempDb, statements: usize, months: usize) {
    let log = "FROM system.query_log WHERE current_database = ? AND type = 'QueryFinish'";
    // The known ids of a relay, those that it gave of a list, its horizons and its transitions.
    let of_a_relay = [
        "SELECT created_at, id FROM sightings",
        "SELECT created_at, id, any(kind) AS held_kind",
        "SELECT greatest(t_from",
        "SELECT 1::UInt8 FROM transitions",
    ]
    .map(|begins| format!("startsWith(query, '{begins}')"))
    .join(" OR ");
    let of_months: Vec<String> = db
        .query_log(
            &format!(
                "SELECT arrayStringConcat(arraySort(extractAll(query, '\\'(\\\\d+)\\'')), ' ') {log} \
                 AND startsWith(query, 'SELECT relay, toUInt32(_partition_id) AS month')"
            ),
            statements,
        )
        .await;
    let read: Vec<&str> = of_months.iter().flat_map(|m| m.split(' ')).collect();
    let once: BTreeSet<&&str> = read.iter().collect();
    assert_eq!((read.len(), once.len()), (months, months), "{of_months:?}");
    let reads: Vec<String> = db
        .query_log(&format!("SELECT query {log} AND ({of_a_relay})"), 0)
        .await;
    assert_eq!(reads, [""; 0]);
}

// walk::empty_months_are_asked_together. Property: a relay with 46 events in 2 months of 84, and none in the partition
// before them, is done in 7 history sessions, of 1, 2, 4, 8, 16, 32 and 22 months, by pages and by NIP-77 alike, and
// gives every event, also those in the first and in the last second of a month. An installation that asks one month at
// a time takes 85. Restricted: the record holds events of another relay in an empty month, so the check of the range
// asks them, each once. Each of the 85 months is read once for both relays, and no session asks the record what its relay
// gave or lost, as the relay gave nothing before it (docs/spec/collect.md#given-months). Source of truth:
// docs/spec/collect.md#ranges; the months counted by hand; `sessions FINAL`, the request logs, `system.query_log`.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn empty_months_are_asked_together() {
    let db = TempDb::new().await;
    let mut corpus = Vec::new();
    for (from, to) in [(MAR_2022, APR_2022), (JUL_2024, AUG_2024)] {
        corpus.extend(synthetic_at(1, from));
        corpus.extend(synthetic_at(21, from + 10 * 86_400));
        corpus.extend(synthetic_at(1, to - 1));
    }
    assert_eq!(corpus.len(), 46);
    let (net, relays) = both(&db, corpus.clone(), Nip77::default(), DEC_15_2026).await;
    let of: Vec<RelayId> = relays.iter().map(|(r, _)| *r).collect();
    let other = elsewhere(&db).await;
    let held = super::spot::of_kinds(&[1; 30], FEB_2022 + 86_400);
    let given: Vec<(&Event, RelayId)> = held.iter().map(|e| (e, other)).collect();
    sightings_by_writer(&db, &given).await;
    let wiring = Wiring {
        first_step: (DEC_15_2026 - START_S).div_ceil(STEP_S),
        ..Wiring::default()
    };
    let mut role = Role::start_with(&db, &relays, 0, wiring).await;
    let asked = down_to(&db, &mut role, &of, 0).await;
    let ids = hex_ids(&corpus);
    role.until("a sighting of each event on each relay", || async {
        sighted(&db, of[0]).await == ids && sighted(&db, of[1]).await == ids
    })
    .await;
    role.stop().await;
    for (i, asked) in asked.iter().enumerate() {
        let lengths: Vec<usize> = asked
            .iter()
            .map(|&(t_from, t_to)| Window { t_from, t_to }.months().count())
            .collect();
        assert_eq!(lengths, [1, 2, 4, 8, 16, 32, 22], "{i}");
        assert_eq!(asked[0].0, DEC_2026);
        // The 30 ids of one month: 20 of them were asked, once.
        let held: BTreeSet<EventId> = held.iter().map(|e| e.id).collect();
        let of_held = asked_by_id(&net, i);
        let of_held: Vec<&EventId> = of_held
            .iter()
            .flatten()
            .filter(|id| held.contains(id))
            .collect();
        assert_eq!(of_held.len(), 20, "{i}");
        assert_eq!(of_held.iter().collect::<BTreeSet<_>>().len(), 20, "{i}");
    }
    months_read_once(&db, 7, 85).await;
}

// walk::a_walk_reads_its_months_before_its_first_copy. Property: a relay that is read by pages, with 21 events in the first
// and in the last of 15 months, is done in 4 sessions, and none of their checks reads what the relay gave: each month was
// read when the session began, so the copies of the session itself are none that it gave before. No other relay read these
// months for it. Source of truth: docs/spec/collect.md#given-months; `system.query_log`; the months counted by hand.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_walk_reads_its_months_before_its_first_copy() {
    let db = TempDb::new().await;
    let mut corpus = synthetic_at(21, DEC_2026 + 86_400);
    corpus.extend(synthetic_at(21, OCT_2025 + 86_400));
    let ids = hex_ids(&corpus);
    let (_net, relays) = both(&db, corpus, Nip77::default(), DEC_15_2026).await;
    let paged = &relays[..1];
    let wiring = Wiring {
        first_step: (DEC_15_2026 - START_S).div_ceil(STEP_S),
        ..Wiring::default()
    };
    let mut role = Role::start_with(&db, paged, OCT_2025, wiring).await;
    let asked = down_to(&db, &mut role, &[paged[0].0], OCT_2025).await;
    role.until("a sighting of each event", || async {
        sighted(&db, paged[0].0).await == ids
    })
    .await;
    role.stop().await;
    assert_eq!(asked[0].len(), 4, "{asked:?}");
    months_read_once(&db, 4, 15).await;
}

// walk::event_in_the_first_second_of_a_month. Property: a relay whose only event lies in the first second of a month is
// done with that month in one session of history, as with the empty months below it, by pages and by NIP-77 alike: a second
// at the start of a window has nothing below that could show a cut. Source of truth: docs/spec/collect.md#ranges; the
// months counted by hand; `sessions FINAL`.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn event_in_the_first_second_of_a_month() {
    let db = TempDb::new().await;
    let corpus = synthetic_at(1, DEC_2026);
    let (_net, relays) = both(&db, corpus.clone(), Nip77::default(), DEC_15_2026).await;
    let of: Vec<RelayId> = relays.iter().map(|(r, _)| *r).collect();
    let wiring = Wiring {
        first_step: (DEC_15_2026 - START_S).div_ceil(STEP_S),
        ..Wiring::default()
    };
    let mut role = Role::start_with(&db, &relays, OCT_2025, wiring).await;
    let asked = down_to(&db, &mut role, &of, OCT_2025).await;
    let ids = hex_ids(&corpus);
    role.until("a sighting of each event on each relay", || async {
        sighted(&db, of[0]).await == ids && sighted(&db, of[1]).await == ids
    })
    .await;
    role.stop().await;
    for (i, asked) in asked.iter().enumerate() {
        let lengths: Vec<usize> = asked
            .iter()
            .map(|&(t_from, t_to)| Window { t_from, t_to }.months().count())
            .collect();
        assert_eq!(lengths, [1, 2, 4, 8], "{i}");
    }
}

// walk::ranges_behind_a_login. Property: a relay that refuses each request before its AUTH is done in ranges as long as
// those of an open one: each range is asked with no key, refused, and asked once more as it is with `access = auth`;
// the refusal shortens no range and starts no wait. The history starts 15 months back, as each range behind a login
// takes a new connection of the budget of the relay. Source of truth: docs/spec/collect.md#ranges and #auth; the months
// counted by hand; `sessions FINAL`.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn ranges_behind_a_login() {
    let db = TempDb::new().await;
    let net = bigbrotr_replay::Server::spawn(Config {
        corpus: synthetic_at(21, OCT_2025 + 10 * 86_400),
        relays: 0,
        rate: Rate::off(),
        hostile: vec![Hostile::AuthReadOwn],
        classes: vec![ReplayClass::Paged],
        served_log: None,
    })
    .await
    .unwrap();
    let relays = relays(&db, &net).await;
    let r = relays[0].0;
    write_class_at(&db, r, Class::Paged, DEC_15_2026).await;
    let signer = bigbrotr_core::sign::Signer::from_secret([200; 32]).unwrap();
    let (_offset, offset) = watch::channel(Some(0));
    let wiring = Wiring {
        first_step: (DEC_15_2026 - START_S).div_ceil(STEP_S),
        auth: Some(Identity::new(Arc::new(signer), offset)),
        ..Wiring::default()
    };
    let mut role = Role::start_with(&db, &relays, OCT_2025, wiring).await;
    role.until("the relay down to 2025-10", || async {
        let rows = sessions(&db, r).await;
        rows.iter().any(|(s, _, w)| s == "ok" && w.0 == OCT_2025)
    })
    .await;
    role.stop().await;
    let mut lengths = Vec::new();
    for pair in sessions(&db, r).await.chunks(2) {
        let [(refused, first, nothing), (ok, again, covered)] = pair else {
            panic!("{pair:?}");
        };
        assert_eq!((refused.as_str(), ok.as_str()), ("refused_auth", "ok"));
        assert_eq!((first, first), (again, covered));
        assert_eq!(nothing.0, nothing.1);
        let (t_from, t_to) = *first;
        lengths.push(Window { t_from, t_to }.months().count());
    }
    assert_eq!(lengths, [1, 2, 4, 8]);
}

// walk::range_falls_back_to_a_month. Property: a full month after many empty ones is read whole, no event lost and none
// asked for beside the pages of its range, and the next range is one month again. The month 2022-03 holds 1,200 events
// on 4 days, above the page of 500 of the walk and above the largest set of the NIP-77 relay (1,000), the last second
// of 2022-02 one more. By pages the range of 16 months that meets it ends at its first second; by NIP-77 a range that holds it is
// refused `blocked` and ends at its own newest month, each time, until the month is asked alone or as the newest one,
// and is cut. Source of truth: docs/spec/collect.md#ranges, #req-walk (rule 12), #nip77 ("Windows"); the ranges by
// hand.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn range_falls_back_to_a_month() {
    let db = TempDb::new().await;
    let mut corpus: Vec<Event> = [3, 9, 15, 21]
        .into_iter()
        .flat_map(|day| synthetic_at(300, MAR_2022 + day * 86_400))
        .collect();
    corpus.extend(synthetic_at(1, FEB_2022 + 28 * 86_400 - 1));
    let nip77 = Nip77 {
        max_sync: 1_000,
        ..Nip77::default()
    };
    let (_net, relays) = both(&db, corpus.clone(), nip77, START_S).await;
    let of: Vec<RelayId> = relays.iter().map(|(r, _)| *r).collect();
    let mut role = Role::start(&db, &relays, 0).await;
    let asked = down_to(&db, &mut role, &of, 0).await;
    let ids = hex_ids(&corpus);
    role.until("a sighting of each event on each relay", || async {
        sighted(&db, of[0]).await == ids && sighted(&db, of[1]).await == ids
    })
    .await;
    role.stop().await;
    let lengths = asked.iter().map(|asked| {
        let months = |&(t_from, t_to): &(u64, u64)| Window { t_from, t_to }.months().count();
        asked.iter().map(months).collect::<Vec<usize>>()
    });
    // From 2023-12 back: 15 months down to 2022-10, then 7 down to 2022-03, and 27 more.
    let by_pages = vec![1, 2, 4, 8, 7, 1, 2, 4, 8, 12];
    // The range of 16 leaves 2022-09, that of 4 below it 2022-05, that of 2 below it 2022-03, which is cut.
    let by_lists = vec![1, 2, 4, 8, 1, 1, 2, 1, 1, 1, 1, 2, 4, 8, 12];
    assert_eq!(lengths.collect::<Vec<_>>(), [by_pages, by_lists]);
    assert!(
        asked
            .iter()
            .all(|a| a.iter().any(|(from, _)| *from == MAR_2022))
    );
}

// walk::range_ends_where_our_set_ends. Property: a relay with nothing makes no list longer than one session may hold,
// however much we have of it: it gave 4,000 events of 2023-11 and as many of 2023-10 before, and has none now. A
// session with the least memory has a set of 6,400 ids (`memory::FIRST`), so the range of these two months ends inside
// 2023-10, at the newest second below which ours do not fit, and the next one is one month, the rest of 2023-10.
// Hostile: the relay lists nothing. Restricted: no memory for the lists of the sessions but the first bytes of each.
// Source of truth: docs/spec/collect.md#ranges ("Our own list"), docs/spec/flow.md#history-memory (rule 4); the events
// of the test counted.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn range_ends_where_our_set_ends() {
    let db = TempDb::new().await;
    let (_net, relays) = both(&db, Vec::new(), Nip77::default(), START_S).await;
    let relay = relays[1].clone();
    let mut own = synthetic_at(4_000, NOV_1 + 10 * 86_400);
    own.extend(synthetic_at(4_000, OCT_1 + 10 * 86_400));
    let given: Vec<(&Event, RelayId)> = own.iter().map(|e| (e, relay.0)).collect();
    sightings_by_writer(&db, &given).await;
    let wiring = Wiring {
        room: 0,
        ..Wiring::default()
    };
    let bottom = HISTORY[4];
    let mut role = Role::start_with(&db, std::slice::from_ref(&relay), bottom, wiring).await;
    let asked = down_to(&db, &mut role, &[relay.0], bottom).await.remove(0);
    role.stop().await;
    let (from, to) = asked[1];
    assert!(from > OCT_1 && from < NOV_1 && to == DEC_1, "{asked:?}");
    let below = |t: u64| {
        own.iter()
            .filter(|e| (t..DEC_1).contains(&e.created_at))
            .count()
    };
    assert!(below(from) <= 6_400 && below(from - 1) > 6_400, "{asked:?}");
    let aug = HISTORY[2];
    assert_eq!(asked[2..], [(OCT_1, from), (aug, OCT_1), (bottom, aug)]);
}

// walk::false_ids_in_the_month_that_was_left. Property: a NIP-77 range of 2 months that does not fit is judged as its
// newest month alone: 90 known ids that the relay announces there and does not serve end it `violation` and give no `neg`
// sighting, and only that month waits as a failed one, so the next session asks the month below it. Hostile: the relay
// serves none of the ids that it lists (`Hostile::AdvertisePopular`), and refuses a list of more than 100. Source of
// truth: docs/spec/collect.md#ranges, #nip77 ("Unserved ids"), #history-wait; the windows by hand; `sightings` and
// `sessions FINAL` by SQL.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn false_ids_in_the_month_that_was_left() {
    let db = TempDb::new().await;
    let mut corpus = synthetic_at(90, NOV_1 + 10 * 86_400);
    corpus.extend(synthetic_at(90, OCT_1 + 10 * 86_400));
    let nip77 = Nip77 {
        max_sync: 100,
        ..Nip77::default()
    };
    let net = bigbrotr_replay::Server::spawn(Config {
        corpus: corpus.clone(),
        relays: 0,
        rate: Rate::off(),
        hostile: vec![Hostile::AdvertisePopular],
        classes: vec![ReplayClass::Nip77(nip77)],
        served_log: None,
    })
    .await
    .unwrap();
    let relays = relays(&db, &net).await;
    let relay = relays[0].0;
    write_class(&db, relay, Class::Nip77).await;
    let other = elsewhere(&db).await;
    let given: Vec<(&Event, RelayId)> = corpus.iter().map(|e| (e, other)).collect();
    sightings_by_writer(&db, &given).await;
    let mut role = Role::start(&db, &relays, OCT_1).await;
    role.until("two failed sessions", || async {
        sessions(&db, relay).await.len() >= 3
    })
    .await;
    role.stop().await;
    let rows = sessions(&db, relay).await;
    let asked = |n: usize| (rows[n].0.as_str(), rows[n].1);
    assert_eq!(
        super::spot::sightings_by(&db, relay, "neg").await.len(),
        0,
        "{rows:?}"
    );
    assert_eq!(asked(1), ("violation", (NOV_1, DEC_1)), "{rows:?}");
    assert_eq!(asked(2), ("violation", (OCT_1, NOV_1)), "{rows:?}");
}

// walk::hole_in_one_month_of_a_range. Property: a range of 4 months with one month whose events the relay hides from
// pages and lists, and serves by id, ends `inconsistent` and covers no month. The month of the served ids is then asked
// alone. By NIP-77 the others beside it are covered while it still fails. By pages the `ok` months above it make its
// top the depth limit, as with any month that fails, and from then on the relay gets no request below it. Hostile: the
// relay hides half of its events (`Hostile::HideFromSet`), all of them in 2023-08. Source of truth:
// docs/spec/collect.md#ranges, #spot-checks ("What a failed check does", "Depth limit"), #history-wait; the ranges by
// hand; the requests that the relay got.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn hole_in_one_month_of_a_range() {
    let db = TempDb::new().await;
    let [_, sep, aug, jul, jun] = HISTORY;
    let day = 10 * 86_400;
    let hides = |e: &Event| e.id.0[0].is_multiple_of(2);
    let of_kind_1 = |at| super::spot::of_kinds(&[1; 60], at + day);
    let mut corpus: Vec<Event> = [sep, jul, jun].into_iter().flat_map(of_kind_1).collect();
    corpus.retain(|e| !hides(e));
    corpus.extend(of_kind_1(aug).into_iter().filter(hides));
    let net = bigbrotr_replay::Server::spawn(Config {
        corpus: corpus.clone(),
        relays: 0,
        rate: Rate::off(),
        hostile: vec![Hostile::HideFromSet { broad_req: true }; 2],
        classes: vec![ReplayClass::Paged, ReplayClass::Nip77(Nip77::default())],
        served_log: None,
    })
    .await
    .unwrap();
    let relays = relays(&db, &net).await;
    let [paged, nip77] = [relays[0].0, relays[1].0];
    write_class(&db, paged, Class::Paged).await;
    write_class(&db, nip77, Class::Nip77).await;
    let other = elsewhere(&db).await;
    let given: Vec<(&Event, RelayId)> = corpus.iter().map(|e| (e, other)).collect();
    sightings_by_writer(&db, &given).await;

    // Short steps: the test reads the rows before the month fails 3 times in a row, so the relay keeps its class.
    let wiring = Wiring {
        step_s: 60,
        ..Wiring::default()
    };
    let mut role = Role::start_with(&db, &relays, jun, wiring).await;
    role.until("the months beside the hole by NIP-77", || async {
        let rows = sessions(&db, nip77).await;
        rows.iter().any(|(s, _, w)| s == "ok" && w.0 == jun)
    })
    .await;
    role.until("the hole by pages", || async {
        let rows = sessions(&db, paged).await;
        rows.iter().any(|(_, w, _)| *w == (aug, sep))
    })
    .await;
    let want = [
        ("ok", (OCT_1, DEC_1)),
        ("inconsistent", (jun, OCT_1)),
        ("ok", (sep, OCT_1)),
        ("inconsistent", (aug, sep)),
        ("ok", (jul, aug)),
        ("ok", (jun, jul)),
    ];
    for (relay, asked) in [(paged, 4), (nip77, 6)] {
        let rows = sessions(&db, relay).await;
        let got: Vec<(&str, (u64, u64))> = rows.iter().map(|(s, w, _)| (s.as_str(), *w)).collect();
        assert_eq!(got[1..=asked], want[..asked], "{relay:?}");
        let failed = rows.iter().filter(|(s, ..)| s == "inconsistent");
        assert!(
            failed.clone().all(|(_, _, w)| w.0 == w.1),
            "{relay:?}: covers nothing"
        );
        // Alone from then on.
        assert!(
            failed.skip(1).all(|(_, w, _)| *w == (aug, sep)),
            "{relay:?}"
        );
    }
    let board = role.board.clone();
    let want = After {
        class: Class::Paged,
        depth_limit: Some(sep),
    };
    role.until("the depth limit", || async {
        board.judged_of(paged) == Some(want)
    })
    .await;
    // The record gets the failed end after some steps, which can start a session below the limit: it ends first.
    super::asks::steps_on(&mut role, 5).await;
    let below = || {
        let reqs = super::asks::walk_reqs(&net, 0).into_iter();
        reqs.filter(|(_, until)| *until < sep).count()
    };
    let before = below();
    super::asks::steps_on(&mut role, 20).await;
    role.stop().await;
    assert_eq!(below(), before, "nothing below the depth limit");
}

// walk::slow_relays_hold_no_month. Property: no relay waits for the month of another. Four slow paged relays are each
// inside one month, 2023-10 to 2023-07: the tap holds each from the spot check of its walk on, so its session never
// ends. A fifth paged relay, with one event in each of these months and in 2023-06, gets all of them meanwhile, in
// ranges of 1, 2 and 2 months. Hostile: the slow relays. Sources of truth: `sessions FINAL`; the calendar by hand.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn slow_relays_hold_no_month() {
    let db = TempDb::new().await;
    let net = bigbrotr_replay::Server::spawn(Config {
        corpus: one_a_month(),
        relays: 5,
        rate: Rate::off(),
        hostile: Vec::new(),
        classes: vec![ReplayClass::Paged; 5],
        served_log: None,
    })
    .await
    .unwrap();
    let relays = relays(&db, &net).await;
    let slow: Vec<RelayId> = relays[..4].iter().map(|(r, _)| *r).collect();
    let fast = relays[4].0;
    asks_one_month_each(&db, &slow, Class::Paged).await;
    write_class(&db, fast, Class::Paged).await;
    super::asks::covered_from(&db, 6, fast, NOV_1).await;
    let wiring = Wiring {
        hold_from: slow
            .iter()
            .zip(HISTORY)
            .map(|(&relay, start)| (relay, Trigger::Check(start + 86_400)))
            .collect(),
        ..Wiring::default()
    };
    let mut role = Role::start_with(&db, &relays, HISTORY[4], wiring).await;
    let of_history = |w: &BTreeMap<u32, Vec<(u64, u64)>>, relay: RelayId| -> Vec<(u64, u64)> {
        let rows = w.get(&relay.0).into_iter().flatten();
        let below = rows.filter(|(from, to)| *from < NOV_1 && *to <= NOV_1);
        let mut windows: Vec<(u64, u64)> = below.copied().collect();
        windows.sort_unstable_by(|a, b| b.cmp(a));
        windows
    };
    let ranges = [
        (HISTORY[0], NOV_1),
        (HISTORY[2], HISTORY[0]),
        (HISTORY[4], HISTORY[2]),
    ];
    role.until("the fifth relay down to the bottom", || async {
        of_history(&written(&db).await, fast) == ranges
    })
    .await;
    let rows = written(&db).await;
    for relay in &slow {
        assert_eq!(of_history(&rows, *relay), [], "{relay:?} is not held");
        role.release(*relay);
    }
    role.stop().await;
}
