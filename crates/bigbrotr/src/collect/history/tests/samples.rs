//! The `samples` rows through the role (docs/spec/data.md#samples): one for each id that a check asked, with the final
//! row of its session. The oracles are the record, read with SQL of these tests, and the events of each test.

use bigbrotr_core::Kind;
use bigbrotr_core::refusal::Refusal;
use bigbrotr_replay::fixtures::SYNTHETIC_BASE;

use super::asks::write_class;
use super::spot::{elsewhere, hidden_at, of_kinds, shown_at};
use super::*;

/// A row of `samples`, every version of it.
#[derive(Clone, Debug)]
pub(super) struct Sampled {
    pub(super) session: u64,
    pub(super) id: EventId,
    created_at: u64,
    kind: u16,
    pub(super) claim: String,
    pub(super) outcome: String,
    asked_ms: i64,
}

/// The rows of `relay`, by session, as they are stored: a row written twice is there twice.
pub(super) async fn samples_of(db: &TempDb, relay: RelayId) -> Vec<Sampled> {
    type Row = (u64, String, u64, u16, String, String, i64);
    let rows: Vec<Row> = db
        .clickhouse()
        .query(
            "SELECT session, lower(hex(id)), created_at, kind, toString(claim), toString(outcome), \
             toUnixTimestamp64Milli(asked_at) FROM samples WHERE relay = ? ORDER BY session, id",
        )
        .bind(relay.0)
        .fetch_all()
        .await
        .unwrap();
    rows.into_iter()
        .map(
            |(session, hex, created_at, kind, claim, outcome, asked_ms)| {
                let mut id = [0; 32];
                hex::decode_to_slice(hex, &mut id).unwrap();
                Sampled {
                    session,
                    id: EventId(id),
                    created_at,
                    kind,
                    claim,
                    outcome,
                    asked_ms,
                }
            },
        )
        .collect()
}

/// Each of `rows` is the only one of its id in its session, whose final row is there and says that it ran when the id was
/// asked.
pub(super) async fn one_each(db: &TempDb, rows: &[Sampled]) {
    let once: BTreeSet<(u64, EventId)> = rows.iter().map(|s| (s.session, s.id)).collect();
    assert_eq!(once.len(), rows.len(), "{rows:?}");
    for s in rows {
        let ran: u64 = db
            .clickhouse()
            .query(
                "SELECT count() FROM sessions FINAL WHERE id = ? AND status != 'open' \
                 AND toUnixTimestamp64Milli(started) <= ? AND toUnixTimestamp64Milli(ended) >= ?",
            )
            .bind(s.session)
            .bind(s.asked_ms)
            .bind(s.asked_ms)
            .fetch_one()
            .await
            .unwrap();
        assert_eq!(ran, 1, "{s:?}");
    }
}

/// The relay of the front at `port`, of `class`.
pub(super) async fn fronted(db: &TempDb, port: u16, class: Class) -> (RelayId, RelayUrl) {
    let url = canonical(&format!("ws://r{port}.replay.test:{port}")).unwrap();
    let relay = db.store().relay_id(&url, "operator").await.unwrap();
    write_class(db, relay, class).await;
    (relay, url)
}

// samples::one_row_per_asked_id. Property: the samples of a session are one row for each id asked, with its claim, its
// outcome, its `created_at` and kind, and the time of the last request for it. R (NIP-77) leaves 20 events of 2023-12
// out of its set and its broad answers, which the record holds as its sightings, and serves 5 of them by id; it announces 1 event whose body
// the record has from X, and never serves it; it answers a request for 2 events of 2023-11, which X alone gave, with
// `CLOSED auth-required:`. The session of 2023-12 has 21 rows; it fails, so the next one is of one month
// (docs/spec/collect.md#ranges): 2023-11, with 2 rows. Hostile: a relay that denies what it serves and serves not what
// it announces. Oracles: `samples` and `sessions FINAL`, read with SQL of these tests; docs/spec/data.md#samples (the
// tables of `claim` and `outcome`).
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn one_row_per_asked_id() {
    let db = TempDb::new().await;
    let minutes = |from: u64, n: u64| (0..n).map(move |i| from + 60 * i);
    let have: Vec<Event> = minutes(DEC_1 + 3_600, 20).map(hidden_at).collect();
    let need = shown_at(DEC_1 + 86_400);
    let refused: Vec<Event> = minutes(SYNTHETIC_BASE, 2).map(hidden_at).collect();
    let net = bigbrotr_replay::Server::spawn(Config {
        corpus: have[..5].iter().chain([&need]).cloned().collect(),
        relays: 0,
        rate: Rate::off(),
        hostile: vec![Hostile::HideFromSet { broad_req: true }],
        classes: vec![ReplayClass::Nip77(Nip77::default())],
        served_log: None,
    })
    .await
    .unwrap();
    let of = |e: &Event| hex::encode(e.id.0);
    let (denied, members) = (of(&need), refused.iter().map(of).collect::<Vec<_>>());
    let port = front(net.addr(0), move |text| {
        if !by_id(text) {
            Up::Pass(text.to_owned())
        } else if members.iter().any(|id| text.contains(id)) {
            closed(text, "auth-required: members only")
        } else {
            Up::Pass(text.replace(&denied, &"0".repeat(64)))
        }
    })
    .await;
    let relays = vec![fronted(&db, port, Class::Nip77).await];
    let r = relays[0].0;
    let x = elsewhere(&db).await;
    let held: Vec<(&Event, RelayId)> = (have.iter().map(|e| (e, r)))
        .chain(refused.iter().chain([&need]).map(|e| (e, x)))
        .collect();
    sightings_by_writer_as(&db, &held, Method::Live).await;
    let mut role = Role::start(&db, &relays, OCT_1).await;
    role.until("a row of an id of each month", || async {
        let rows = samples_of(&db, r).await;
        [&need, &refused[0]]
            .iter()
            .all(|e| rows.iter().any(|s| s.id == e.id))
    })
    .await;
    role.stop().await;

    let rows = samples_of(&db, r).await;
    one_each(&db, &rows).await;
    let first_with = |e: &Event| -> Vec<&Sampled> {
        let session = rows.iter().find(|s| s.id == e.id).unwrap().session;
        rows.iter().filter(|s| s.session == session).collect()
    };
    let as_asked = |rows: &[&Sampled]| -> BTreeSet<(EventId, u64, u16, String, String)> {
        let of = |s: &&Sampled| {
            let said = (s.claim.clone(), s.outcome.clone());
            (s.id, s.created_at, s.kind, said.0, said.1)
        };
        rows.iter().map(of).collect()
    };
    let row = |e: &Event, claim: &str, outcome: &str| {
        (e.id, e.created_at, 1, claim.to_owned(), outcome.to_owned())
    };
    let december = first_with(&need);
    let want: BTreeSet<_> = (have.iter().enumerate())
        .map(|(i, e)| row(e, "known", if i < 5 { "served" } else { "not_served" }))
        .chain([row(&need, "announced", "not_served")])
        .collect();
    assert_eq!(as_asked(&december), want);
    let asked_at = |e: &Event| december.iter().find(|s| s.id == e.id).unwrap().asked_ms;
    assert!(
        have.iter().all(|e| asked_at(e) <= asked_at(&need)),
        "the need id has its third request"
    );
    let want: BTreeSet<_> = (refused.iter())
        .map(|e| row(e, "elsewhere", "not_checkable"))
        .collect();
    assert_eq!(as_asked(&first_with(&refused[0])), want);
}

/// A paged relay with 6 events of 2023-11 that no longer has a seventh, which the record holds as its sighting: the
/// check of its walk asks that one. With its event.
async fn lost_one(db: &TempDb) -> (bigbrotr_replay::Handle, Vec<(RelayId, RelayUrl)>, Event) {
    let net = bigbrotr_replay::Server::spawn(Config {
        corpus: synthetic(6),
        relays: 1,
        rate: Rate::off(),
        hostile: Vec::new(),
        classes: vec![ReplayClass::Paged],
        served_log: None,
    })
    .await
    .unwrap();
    let relays = relays(db, &net).await;
    write_class(db, relays[0].0, Class::Paged).await;
    let gone = shown_at(SYNTHETIC_BASE + 86_400);
    sightings_by_writer_as(db, &[(&gone, relays[0].0)], Method::Live).await;
    (net, relays, gone)
}

/// The closed `req` sessions of `relay` that asked 2023-11: their ids and status.
async fn november(db: &TempDb, relay: RelayId) -> Vec<(u64, String)> {
    db.clickhouse()
        .query(
            "SELECT id, toString(status) FROM sessions FINAL WHERE relay = ? AND method = 'req' AND status != 'open' \
             AND JSONExtractUInt(filter, 'since') = ? ORDER BY id",
        )
        .bind(relay.0)
        .bind(NOV_1)
        .fetch_all()
        .await
        .unwrap()
}

// samples::written_with_final_row. Property: the samples of a session are there with its final row, and a crash before
// that row leaves neither. The chain is held while the walk of 2023-11 ends, and the role is killed then: no final row of
// it and no sample. The next role closes nothing with samples of the first one; it walks the month again, and its row
// comes with the final row of that walk. Race: the crash between the end of the session and its epoch. That both rows are
// in one epoch follows from the order of the items, `Sample` before the final row (`admit::tests::samples_before_final`),
// and the chain, which holds a sample for that row (`bigbrotr-store::chain_3 samples_with_final_row`). Oracles:
// `samples` and `sessions FINAL`, read with SQL of these tests.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn written_with_final_row() {
    let db = TempDb::new().await;
    let (_net, relays, gone) = lost_one(&db).await;
    let relay = relays[0].0;
    let wiring = Wiring {
        credit: 0,
        ..Wiring::default()
    };
    let mut role = Role::start_with(&db, &relays, NOV_1, wiring).await;
    role.hold_chain.send_replace(true);
    role.credit.set(CREDIT);
    let tapped = Arc::clone(&role.tapped);
    role.until("the end of the walk of 2023-11", || async {
        let tapped = tapped.lock().unwrap();
        (tapped.log.iter())
            .any(|(_, m, f)| m == "history session ends" && f.get("t_from") == Some(&NOV_1))
    })
    .await;
    role.kill().await;
    assert_eq!(november(&db, relay).await, []);
    assert!(samples_of(&db, relay).await.is_empty());

    let mut role = Role::start(&db, &relays, NOV_1).await;
    role.until("a sample", || async {
        !samples_of(&db, relay).await.is_empty()
    })
    .await;
    role.stop().await;
    let rows = samples_of(&db, relay).await;
    one_each(&db, &rows).await;
    let walks = november(&db, relay).await;
    assert_eq!(walks.len(), 1, "{walks:?}");
    let got: Vec<_> = (rows.iter())
        .map(|s| (s.session, s.id, s.claim.as_str(), s.outcome.as_str()))
        .collect();
    assert_eq!(got, [(walks[0].0, gone.id, "known", "not_served")]);
}

// samples::no_row_without_request. Property: an id whose request did not go out has no row. The tap holds the walk of
// 2023-11 at its check; the host of its relay is refused meanwhile, so the check goes out to no one: the session ends
// `refused`, with no sample. Race: the pause of the host begins between the last page and the check. Oracles: the request
// log of the relay, `samples` and `sessions FINAL`, read with SQL of these tests; docs/spec/data.md#samples ("Rules").
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn no_row_without_request() {
    let db = TempDb::new().await;
    let (net, relays, gone) = lost_one(&db).await;
    let (relay, url) = relays[0].clone();
    let wiring = Wiring {
        hold_from: vec![(relay, Trigger::Check(gone.created_at))],
        ..Wiring::default()
    };
    let mut role = Role::start_with(&db, &relays, NOV_1, wiring).await;
    let tapped = Arc::clone(&role.tapped);
    role.until("the check of 2023-11", || async {
        !tapped.lock().unwrap().held_from.is_empty()
    })
    .await;
    role.table
        .refused(&url, Refusal::ClosedRateLimited, None, 0);
    role.release(relay);
    role.until("the end of the walk", || async {
        !november(&db, relay).await.is_empty()
    })
    .await;
    role.stop().await;
    let walks = november(&db, relay).await;
    assert_eq!(walks[0].1, "refused", "{walks:?}");
    assert!(samples_of(&db, relay).await.is_empty());
    let asked = asked_by_id(&net, 0);
    assert!(asked.is_empty(), "{asked:?}");
}

// samples::restricted_never_written, anonymous sessions. Property: no row holds an id of the kinds 4, 78, 1059 and
// 30078, while the checks of the same sessions write their rows. Two `Hostile::AuthorOnly` relays, one NIP-77 and one
// paged, keep those kinds from an anonymous reader. The record holds one event of each, and one of kind 1 that neither
// relay has, as sightings of both, and as many from X only: each session writes the two events of kind 1 and nothing
// else. Restricted: the sessions are anonymous. Oracles: `samples`, read with SQL of these tests; the kinds of
// docs/spec/collect.md#restricted written out here.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn restricted_never_written() {
    let db = TempDb::new().await;
    let kinds = [4, 78, 1059, 30078, 1];
    let (own, others) = (of_kinds(&kinds, OCT_15), of_kinds(&kinds, OCT_15 + 3_600));
    let kept = own[..4].iter().chain(&others[..4]).cloned();
    let net = bigbrotr_replay::Server::spawn(Config {
        corpus: kept.collect(),
        relays: 0,
        rate: Rate::off(),
        hostile: vec![Hostile::AuthorOnly; 2],
        classes: vec![ReplayClass::Nip77(Nip77::default()), ReplayClass::Paged],
        served_log: None,
    })
    .await
    .unwrap();
    let relays = relays(&db, &net).await;
    let [n, p] = [relays[0].0, relays[1].0];
    write_class(&db, n, Class::Nip77).await;
    write_class(&db, p, Class::Paged).await;
    let x = elsewhere(&db).await;
    let held: Vec<(&Event, RelayId)> = (own.iter().flat_map(|e| [(e, n), (e, p)]))
        .chain(others.iter().map(|e| (e, x)))
        .collect();
    sightings_by_writer_as(&db, &held, Method::Live).await;
    let mut role = Role::start(&db, &relays, OCT_1).await;
    role.until("the samples of both relays", || async {
        !samples_of(&db, n).await.is_empty() && !samples_of(&db, p).await.is_empty()
    })
    .await;
    role.stop().await;
    let of = |e: &Event, claim| (e.id, 1, claim, "not_served");
    let want = BTreeSet::from([of(&own[4], "known"), of(&others[4], "elsewhere")]);
    for relay in [n, p] {
        let rows = samples_of(&db, relay).await;
        assert!(rows.iter().all(|s| !Kind(s.kind).is_restricted()));
        let got: BTreeSet<_> = (rows.iter())
            .map(|s| (s.id, s.kind, s.claim.as_str(), s.outcome.as_str()))
            .collect();
        assert_eq!(got, want, "relay {}", relay.0);
    }
}
