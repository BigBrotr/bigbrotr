//! The NIP-77 sessions through the role (docs/spec/collect.md#nip77): the bodies of their pieces, the ids that a relay
//! lists and does not serve, and what a stop leaves. The relays are replay relays, most with a host of their own
//! (`own::Own`).

use bigbrotr_core::Kind;
use bigbrotr_replay::fixtures::{self, SYNTHETIC_BASE};
use bigbrotr_store::migrations::Target;

use super::*;

/// Lets the relay map of this test's database load: the dictionary logs in as the user `canon_loader`.
pub(super) async fn canon_loader(db: &TempDb) {
    for sql in [
        "CREATE USER IF NOT EXISTS canon_loader IDENTIFIED WITH no_password HOST IP '127.0.0.1', IP '::1'".to_owned(),
        format!("GRANT SELECT ON {}.relay_canon TO canon_loader", db.name()),
        format!("SYSTEM RELOAD DICTIONARY {}.canon", db.name()),
    ] {
        db.clickhouse().query_raw(&sql).execute().await.unwrap();
    }
}

/// The answer of `bb.presence` for `id` on the relay of `url` now, read as `reader`.
pub(super) async fn presence(db: &TempDb, url: &RelayUrl, id: &EventId) -> String {
    canon_loader(db).await;
    let at = UNIX_EPOCH.elapsed().unwrap().as_millis();
    let sql = Target {
        database: db.name().to_owned(),
        reads_threads: 1,
    }
    .statement(&format!(
        "SELECT presence FROM bb.presence(relay = '{}', id = '{}', at = {at})",
        url.as_str(),
        hex::encode(id.0)
    ));
    db.clickhouse_as(&db.reader().await)
        .query(&sql)
        .fetch_one()
        .await
        .unwrap()
}

// neg::known_id_gets_neg_sighting. Property: a need id whose body the record holds when its NEG session reports it
// gets its `neg` sighting on the session's relay once the samples of the session pass, with the final row of the
// session or before it; a session that ends `inconsistent` or `violation` gives none (docs/spec/collect.md#nip77 and
// #spot-checks). A, a relay of the registry with no actor, has a sighting of
// each of 10 events of 2023-11 in one acknowledged epoch. Then three NIP-77 replay relays announce the 10: O serves
// them, so its session ends `ok`; I (`Hostile::HideFromSet`) leaves out of its set the events with an even first byte,
// which the record holds as I's own sightings, and serves them by id, so its have sample ends it `inconsistent`; V
// (`Hostile::AdvertisePopular`) serves none, so its need sample ends it `interrupted`, and the next one `violation`. Race: the final row of O and its
// `neg` sightings go to the chain in that order, so one read that sees the row sees the sightings. Hostile: I and V.
// Oracles: the 10 ids given to the replay relays, `sightings` and `sessions FINAL`, read with SQL of this test.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn known_id_gets_neg_sighting() {
    let db = TempDb::new().await;
    let events = synthetic(10);
    let net = bigbrotr_replay::Server::spawn(Config {
        corpus: events.clone(),
        relays: 1,
        rate: Rate::off(),
        hostile: vec![
            Hostile::HideFromSet { broad_req: false },
            Hostile::AdvertisePopular,
        ],
        classes: Vec::new(),
        served_log: None,
    })
    .await
    .unwrap();
    let relays = relays(&db, &net).await;
    let [o, i, v] = [relays[0].0, relays[1].0, relays[2].0];
    let a = db
        .store()
        .relay_id(&canonical("wss://a.example").unwrap(), "operator")
        .await
        .unwrap();
    let copies: Vec<(&Event, RelayId)> = events
        .iter()
        .map(|e| (e, a))
        .chain(
            events
                .iter()
                .filter(|e| e.id.0[0].is_multiple_of(2))
                .map(|e| (e, i)),
        )
        .collect();
    assert!(copies.len() > events.len(), "I has a have list");
    sightings_by_writer_as(&db, &copies, Method::Live).await;
    let all = hex_ids(&events);
    let ended_with_sightings = || async {
        db.clickhouse()
            .query(
                "SELECT \
                   assumeNotNull((SELECT count() FROM sessions FINAL \
                      WHERE relay = ? AND method = 'neg' AND status = 'ok' \
                      AND t_from = ? AND t_to = ?)), \
                   assumeNotNull((SELECT arrayStringConcat(groupUniqArray(lower(hex(id))), ',') FROM sightings \
                      WHERE relay = ? AND method = 'neg'))",
            )
            .bind(o.0)
            .bind(NOV_1)
            .bind(DEC_1)
            .bind(o.0)
            .fetch_one::<(u64, String)>()
            .await
            .unwrap()
    };
    let mut role = Role::start(&db, &relays, NOV_1).await;
    let read = Mutex::new(String::new());
    role.until("O's ok row of 2023-11", || async {
        let (rows, sighted) = ended_with_sightings().await;
        *read.lock().unwrap() = sighted;
        rows > 0
    })
    .await;
    assert_eq!(
        read.into_inner()
            .unwrap()
            .split(',')
            .map(str::to_owned)
            .collect::<BTreeSet<String>>(),
        all,
        "O's neg sightings when its final row is read"
    );
    role.until(
        "an `inconsistent` session of I, a `violation` of V",
        || async {
            let ends = |rows: Vec<(String, u64, u64)>, status: &str| {
                rows.iter().any(|(s, ..)| s == status)
            };
            ends(neg_rows(&db, i).await, "inconsistent")
                && ends(neg_rows(&db, v).await, "violation")
        },
    )
    .await;
    role.stop().await;

    for (relay, status) in [(i, "inconsistent"), (v, "violation")] {
        let rows = neg_rows(&db, relay).await;
        // Its sessions of 2023-11 end so; one of the window from 2023-12-01 on, with no id, ends `ok`.
        assert!(rows.iter().any(|(s, ..)| s == status), "{rows:?}");
        assert!(
            rows.iter().all(|(s, f, _)| s != "ok" || *f >= DEC_1),
            "{rows:?}"
        );
        let neg: Vec<String> = db
            .clickhouse()
            .query("SELECT lower(hex(id)) FROM sightings WHERE relay = ? AND method = 'neg'")
            .bind(relay.0)
            .fetch_all()
            .await
            .unwrap();
        assert!(neg.is_empty(), "{status}: {neg:?}");
    }
}

/// The requests by id that replay relay `i` got which name one of `ids`.
fn asked_with(
    net: &bigbrotr_replay::Handle,
    i: usize,
    ids: &BTreeSet<EventId>,
) -> Vec<BTreeSet<EventId>> {
    asked_by_id(net, i)
        .into_iter()
        .filter(|asked| !asked.is_disjoint(ids))
        .collect()
}

// neg::need_sample. Property: a NEG session asks by id, once when served, a sample of 20 of its need ids whose body
// is known, and no other id in that request; once it passes, each of those ids has its `neg` sighting, the 10 not
// sampled too. N holds 50 events of 2023-11; the record holds 30 of them from X, a relay with no actor, and N's
// session asks the bodies of the other 20 in requests of their own. Oracles: the 50 ids given to N and
// the 30 written for X, the request log of N, `sightings` and `sessions FINAL`, read with SQL of this test;
// docs/spec/collect.md#nip77 ("Announced is not served") and #spot-checks.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn need_sample() {
    let db = TempDb::new().await;
    let events = synthetic(50);
    let net = bigbrotr_replay::Server::spawn(Config {
        corpus: events.clone(),
        relays: 1,
        rate: Rate::off(),
        hostile: Vec::new(),
        classes: Vec::new(),
        served_log: None,
    })
    .await
    .unwrap();
    let relays = relays(&db, &net).await;
    let n = relays[0].0;
    let x = db
        .store()
        .relay_id(&canonical("wss://x.example").unwrap(), "operator")
        .await
        .unwrap();
    let (known, new) = events.split_at(30);
    let held: Vec<(&Event, RelayId)> = known.iter().map(|e| (e, x)).collect();
    sightings_by_writer(&db, &held).await;
    let known: BTreeSet<EventId> = known.iter().map(|e| e.id).collect();
    let new: BTreeSet<EventId> = new.iter().map(|e| e.id).collect();
    let mut role = Role::start(&db, &relays, NOV_1).await;
    role.until(
        "N's ok row of 2023-11, a sighting of each id on N",
        || async {
            november_neg(&db, n).await.is_some() && sighted(&db, n).await == hex_ids(&events)
        },
    )
    .await;
    role.stop().await;

    let (status, _, missing, _) = november_neg(&db, n).await.unwrap();
    assert_eq!((status.as_str(), missing), ("ok", 0));
    let sample = asked_with(&net, 0, &known);
    assert_eq!(sample.len(), 1, "one request: {sample:?}");
    assert_eq!(sample[0].len(), 20);
    assert!(sample[0].is_subset(&known));
    assert!(asked_with(&net, 0, &new).iter().all(|r| r.is_subset(&new)));
    for id in &known {
        assert!(
            sightings_of(&db, id)
                .await
                .contains(&(n.0, "neg".to_owned()))
        );
    }
}

// neg::absent_ids_are_no_cut. Property: ids that a relay announces and does not hold get their 3 attempts,
// though its first answer gave the others and can be a cut: that answer counts no attempt, and the ids left are asked
// alone, in the same attempt, then in two more. A relay that holds 499 of the 500 ids it announces ends `ok` with
// `missing` 1; the first session of one that holds 90 of 100 ends `interrupted`, as 10 unserved ids are more than 1% of
// its need ids. Each relay has a record of its own, so no other relay announces its ids. Oracles: the request log of the relay and
// `sessions FINAL`, read with SQL of this test; docs/spec/collect.md#class ("Limits from measurement") and #nip77
// ("Unserved ids").
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn absent_ids_are_no_cut() {
    for (held, absent, status) in [(499, 1, "ok"), (90, 10, "interrupted")] {
        let db = TempDb::new().await;
        let net = bigbrotr_replay::Server::spawn(Config {
            corpus: synthetic(held),
            relays: 0,
            rate: Rate::off(),
            hostile: vec![Hostile::Advertise {
                ids: absent,
                serve: false,
            }],
            classes: Vec::new(),
            served_log: None,
        })
        .await
        .unwrap();
        let relays = relays(&db, &net).await;
        let n = relays[0].0;
        let mut role = Role::start(&db, &relays, NOV_1).await;
        role.until("the final row of the session with need ids", || async {
            missing_of(&db, n).await.is_some()
        })
        .await;
        role.stop().await;

        let row = missing_of(&db, n).await.unwrap();
        assert_eq!(row, (status.to_owned(), u64::try_from(absent).unwrap()));
        let asked: Vec<usize> = asked_by_id(&net, 0).iter().map(BTreeSet::len).collect();
        assert_eq!(asked[..4], [held + absent, absent, absent, absent]);
    }
}

// neg::bad_bodies_inside_the_rule. Property: a relay with 5 bad signatures in the 500 bodies of a window is inside the 1%
// rule and inside the rule of unserved ids, so its session ends `ok` with `missing` 5, though it asks the 5
// again after the first answer, which can be a cut, and gets the same bodies. Oracles: the request log of the relay and
// `sessions FINAL`, read with SQL of this test; the bounds (more than 1% and at least 10) of
// docs/spec/collect.md#verification and #nip77 ("Unserved ids").
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn bad_bodies_inside_the_rule() {
    let db = TempDb::new().await;
    let mut corpus = synthetic(500);
    for e in &mut corpus[..5] {
        e.sig[0] ^= 1;
    }
    let net = bigbrotr_replay::Server::spawn(Config {
        corpus,
        relays: 1,
        rate: Rate::off(),
        hostile: Vec::new(),
        classes: Vec::new(),
        served_log: None,
    })
    .await
    .unwrap();
    let relays = relays(&db, &net).await;
    let n = relays[0].0;
    let mut role = Role::start(&db, &relays, NOV_1).await;
    role.until("the final row of the session with need ids", || async {
        missing_of(&db, n).await.is_some()
    })
    .await;
    role.stop().await;

    assert_eq!(missing_of(&db, n).await, Some(("ok".to_owned(), 5)));
    let asked: Vec<usize> = asked_by_id(&net, 0).iter().map(BTreeSet::len).collect();
    assert_eq!(asked[..4], [500, 5, 5, 5]);
}

/// The status and `missing` of the first closed `neg` session of the relay that has unserved ids.
async fn missing_of(db: &TempDb, relay: RelayId) -> Option<(String, u64)> {
    db.clickhouse()
        .query(
            "SELECT toString(status), missing FROM sessions FINAL WHERE relay = ? AND method = 'neg' \
             AND status != 'open' AND missing > 0 ORDER BY id LIMIT 1",
        )
        .bind(relay.0)
        .fetch_optional()
        .await
        .unwrap()
}

// neg::have_sample. Property: a NEG session asks by id, once, a sample of 20 of its have ids, and no other id in that
// request; none is served, so the session ends `ok` and covers its window. The record holds 30 events of 2023-11 as
// sightings of H that H no longer has (its have list); H holds 10 other events, which its session fetches. Oracles:
// the ids written for H and given to it, the request log of H and `sessions FINAL`, read with SQL of this test;
// docs/spec/collect.md#spot-checks (the row "NIP-77 have").
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn have_sample() {
    let db = TempDb::new().await;
    let events = synthetic(10);
    let gone = fixtures::synthetic_at(30, SYNTHETIC_BASE + 86_400);
    let net = bigbrotr_replay::Server::spawn(Config {
        corpus: events.clone(),
        relays: 1,
        rate: Rate::off(),
        hostile: Vec::new(),
        classes: Vec::new(),
        served_log: None,
    })
    .await
    .unwrap();
    let relays = relays(&db, &net).await;
    let h = relays[0].0;
    let held: Vec<(&Event, RelayId)> = gone.iter().map(|e| (e, h)).collect();
    sightings_by_writer(&db, &held).await;
    let gone: BTreeSet<EventId> = gone.iter().map(|e| e.id).collect();
    let mut role = Role::start(&db, &relays, NOV_1).await;
    role.until("H's ok row of 2023-11", || async {
        november_neg(&db, h).await.is_some()
    })
    .await;
    role.stop().await;

    let (status, found, missing, _) = november_neg(&db, h).await.unwrap();
    assert_eq!((status.as_str(), found, missing), ("ok", 10, 0));
    let sample = asked_with(&net, 0, &gone);
    assert_eq!(sample.len(), 1, "asked once: {sample:?}");
    assert_eq!(sample[0].len(), 20);
    assert!(sample[0].is_subset(&gone));
}

/// The `bb_collect_admitted_total` count of `result`.
pub(super) fn verdicts(verdicts: &metrics::AdmitMetrics, result: &str) -> u64 {
    verdicts
        .admitted
        .get_or_create(&metrics::Verdict {
            result: result.to_owned(),
        })
        .get()
}

/// The method and the `rejected` map, as `reason=count` joined by commas, of each closed session row of `relay` that
/// counts a reject.
async fn rejected_by_method(db: &TempDb, relay: RelayId) -> Vec<(String, String)> {
    db.clickhouse()
        .query(
            "SELECT toString(method), arrayStringConcat(arraySort(arrayMap((k, n) -> concat(k, '=', toString(n)), \
             mapKeys(rejected), mapValues(rejected))), ',') FROM sessions FINAL \
             WHERE relay = ? AND status != 'open' AND notEmpty(rejected) ORDER BY id",
        )
        .bind(relay.0)
        .fetch_all()
        .await
        .unwrap()
}

/// The signature, in hex, of each row of `id` in `events`: the rows as stored, with no `FINAL`, so a second copy of
/// the id shows as a second row.
async fn body_sigs(db: &TempDb, id: &EventId) -> Vec<String> {
    db.clickhouse()
        .query("SELECT lower(hex(sig)) FROM events WHERE id = unhex(?)")
        .bind(hex::encode(id.0))
        .fetch_all()
        .await
        .unwrap()
}

// neg::forged_body_counted. Property: the rejects of the bodies of a NIP-77 session reach each counter of docs/spec/collect.md#verification ("Where counters go") once. One NIP-77 replay relay F
// in `Hostile::ForgedCopy` holds one event E of 2023-11, so its `neg` session of 2023-11 asks E of it; F
// sends E, then E with another, invalid signature. Hostile: the forged copy of an asked id. Oracles: `bad_sig` 1 in
// `bb_collect_admitted_total`, in F's `invalid` of the day (the board of the stage) and in the `rejected` of F's `neg`
// row of 2023-11, the one row of F with a count; E has one body row, with its valid signature (the raw rows, no FINAL,
// so a second one would show), and one sighting, on F by `req`; the mode text of `Hostile::ForgedCopy`; the record
// read with SQL of this test.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn forged_body_counted() {
    let db = TempDb::new().await;
    let e = synthetic(1).remove(0);
    let net = bigbrotr_replay::Server::spawn(Config {
        corpus: vec![e.clone()],
        relays: 0,
        rate: Rate::off(),
        hostile: vec![Hostile::ForgedCopy],
        classes: Vec::new(),
        served_log: None,
    })
    .await
    .unwrap();
    let relays = relays(&db, &net).await;
    let f = relays[0].0;
    let before = crate::date::now_ms();
    let mut role = Role::start(&db, &relays, NOV_1).await;
    let db = &db;
    role.until("F's neg row of 2023-11", || async {
        november_neg(db, f).await.is_some()
    })
    .await;
    let after = crate::date::now_ms();
    assert_eq!(verdicts(&role.verdicts, "bad_sig"), 1);
    assert_eq!(
        role.board.invalid_between(before, after),
        HashMap::from([(f, BTreeMap::from([("bad_sig".to_owned(), 1)]))])
    );
    role.stop().await;

    assert_eq!(
        november_neg(db, f).await,
        Some(("ok".to_owned(), 1, 0, String::new()))
    );
    assert_eq!(
        rejected_by_method(db, f).await,
        [("neg".to_owned(), "bad_sig=1".to_owned())]
    );
    assert_eq!(body_sigs(db, &e.id).await, [hex::encode(e.sig)]);
    assert_eq!(
        sightings_of(db, &e.id).await,
        BTreeSet::from([(f.0, "req".to_owned())])
    );
}

// neg::forged_bodies_end_violation. Property: a NEG session whose body request gets too many bad signatures ends
// `violation`, covers nothing, and asks nothing more. One NIP-77 replay relay F holds only forged copies, each with an
// invalid signature, of 10 events of 2023-11: its session of 2023-11 asks the 10 ids, and its one body request gets 10
// bad signatures in 10 copies, past the 1% rule. Hostile: no body of F is valid. The violation wait of 15 min, at 1 s of
// plan time a step, outlasts the test, so no second session of F asks the ids again. Oracles: `sessions FINAL`, read
// with SQL of this test; the request log of F; the bound of the rule (more than 1% and at least 10,
// docs/spec/collect.md#verification).
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn forged_bodies_end_violation() {
    let db = TempDb::new().await;
    let events = synthetic(10);
    let net = bigbrotr_replay::Server::spawn(Config {
        corpus: Vec::new(),
        relays: 1,
        rate: Rate::off(),
        hostile: Vec::new(),
        classes: Vec::new(),
        served_log: None,
    })
    .await
    .unwrap();
    for e in &events {
        let mut forged = e.clone();
        forged.sig[0] ^= 1;
        net.publish(0, forged);
    }
    let relays = relays(&db, &net).await;
    let f = relays[0].0;
    let wiring = Wiring {
        step_s: 1,
        ..Wiring::default()
    };
    let mut role = Role::start_with(&db, &relays, NOV_1, wiring).await;
    let violations = || async {
        let mut rows = neg_rows(&db, f).await;
        rows.retain(|(status, ..)| status == "violation");
        rows
    };
    role.until("F's violation row", || async {
        !violations().await.is_empty()
    })
    .await;
    role.stop().await;

    assert_eq!(violations().await, [("violation".to_owned(), DEC_1, DEC_1)]);
    assert_eq!(
        rejected_by_method(&db, f).await,
        [("neg".to_owned(), "bad_sig=10".to_owned())]
    );
    for e in &events {
        assert_eq!(times_asked(&net, 0, &e.id), 1);
        assert!(body_sigs(&db, &e.id).await.is_empty());
    }
}

// neg::remote_ids (#2154). Property: the final row of a session holds the `remote_ids` and the `pages` that its actor
// counted (docs/spec/data.md#sessions). N, a NIP-77 replay relay, and P, a paged one that cuts each answer at 7 events
// (`Hostile::PageCap`), hold the 30 events of 2023-11 of the corpus. The record holds a sighting on N of 10 of them and
// of 5 events of 2023-11 that no relay holds, so N's session of 2023-11 has 15 local ids, 20 need ids and 5 have ids:
// its set is 15 - 5 + 20. Oracles: the corpus counted by its `created_at`; the request log of P, where each request of
// its walks of 2023-11 and each request by id is one `REQ` answered with `EOSE`; `sessions FINAL`, read with SQL of
// this test.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn remote_ids() {
    let db = TempDb::new().await;
    let events = synthetic(30);
    let gone = fixtures::synthetic_at(5, NOV_1 + 86_400);
    let net = bigbrotr_replay::Server::spawn(Config {
        corpus: events.clone(),
        relays: 1,
        rate: Rate::off(),
        hostile: vec![Hostile::PageCap { events: 7 }],
        classes: vec![ReplayClass::Nip77(Nip77::default()), ReplayClass::Paged],
        served_log: None,
    })
    .await
    .unwrap();
    let relays = relays(&db, &net).await;
    let (n, p) = (relays[0].0, relays[1].0);
    let held: Vec<(&Event, RelayId)> = events[..10].iter().chain(&gone).map(|e| (e, n)).collect();
    sightings_by_writer(&db, &held).await;
    let mut role = Role::start(&db, &relays, NOV_1).await;
    role.until("N's ok row and P's covered walk of 2023-11", || async {
        november_neg(&db, n).await.is_some() && covered_by_walk(&db, p).await
    })
    .await;
    role.stop().await;

    let in_window = events
        .iter()
        .filter(|e| (NOV_1..DEC_1).contains(&e.created_at))
        .count();
    let neg: Vec<(String, u64)> = db
        .clickhouse()
        .query(
            "SELECT toString(status), remote_ids FROM sessions FINAL WHERE relay = ? AND method = 'neg' \
             AND t_from = ? AND t_to = ?",
        )
        .bind(n.0)
        .bind(NOV_1)
        .bind(DEC_1)
        .fetch_all()
        .await
        .unwrap();
    assert_eq!(neg, [("ok".to_owned(), u64::try_from(in_window).unwrap())]);
    assert_eq!(in_window, 30);

    let pages: u64 = db
        .clickhouse()
        .query(
            "SELECT sum(pages) FROM sessions FINAL WHERE relay = ? AND method = 'req' \
             AND JSONExtractUInt(filter, 'since') = ?",
        )
        .bind(p.0)
        .bind(NOV_1)
        .fetch_one()
        .await
        .unwrap();
    let asked = net
        .counters(1)
        .reqs
        .into_iter()
        .filter(|q| {
            q.filters
                .iter()
                .any(|f| f.ids.is_some() || f.since == Some(NOV_1))
        })
        .count();
    assert!(
        asked > 30 / 7,
        "the walk takes a page per 7 events: {asked}"
    );
    assert_eq!(pages, u64::try_from(asked).unwrap());
}

/// A `req` row of `relay` covers 2023-11.
async fn covered_by_walk(db: &TempDb, relay: RelayId) -> bool {
    let n: u64 = db
        .clickhouse()
        .query(
            "SELECT count() FROM sessions FINAL WHERE relay = ? AND method = 'req' AND status != 'open' \
             AND t_from <= ? AND t_to >= ?",
        )
        .bind(relay.0)
        .bind(NOV_1)
        .bind(DEC_1)
        .fetch_one()
        .await
        .unwrap();
    n > 0
}

/// `n` signed events of `kind` of 2023-11, one a second from `base`, each with its own content.
pub(super) fn of_kind(n: u64, kind: u16, base: u64) -> Vec<Event> {
    let keys = fixtures::keys();
    (0..n)
        .map(|i| {
            fixtures::signed(
                &keys[usize::try_from(i).unwrap() % keys.len()],
                base + i,
                Kind(kind),
                Vec::new(),
                format!("kind {kind} event {i}"),
            )
        })
        .collect()
}

/// The ids of `events`.
pub(super) fn ids_of(events: &[Event]) -> BTreeSet<EventId> {
    events.iter().map(|e| e.id).collect()
}

// neg::skipped_kind_present (#2150). Property: an id of a kind at `skip` that a NIP-77 relay lists is fetched at most
// once and is present for 48 h after: its body that came is no failed attempt, and a later need split counts it as
// present (docs/spec/collect.md#skipped-id). The policy keeps every
// kind at `full` but kind 7 at `skip`. A and B, NIP-77 replay relays, hold 100 events of kind 7 and 100 of kind 1 of
// 2023-11, none in the record. The tap holds every report of B from its need list on, so A's session asks all 200 and
// ends first; then B's need list reaches the stage. Oracles: the request logs of A and B
// and `sessions FINAL`, read with SQL of this test; the kinds of the events given to the relays.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn skipped_kind_present() {
    let db = TempDb::new().await;
    let skipped = of_kind(100, 7, NOV_1 + 86_400);
    let kept = of_kind(100, 1, NOV_1 + 2 * 86_400);
    let net = bigbrotr_replay::Server::spawn(Config {
        corpus: skipped.iter().chain(&kept).cloned().collect(),
        relays: 2,
        rate: Rate::off(),
        hostile: Vec::new(),
        classes: Vec::new(),
        served_log: None,
    })
    .await
    .unwrap();
    let relays = relays(&db, &net).await;
    let (a, b) = (relays[0].0, relays[1].0);
    let policy = KindPolicy::new(
        &[(bigbrotr_core::policy::Selector::Kind(Kind(7)), Level::Skip)],
        Level::Full,
    )
    .unwrap();
    let wiring = Wiring {
        hold_from: vec![(b, Trigger::Need)],
        policy,
        ..Wiring::default()
    };
    let mut role = Role::start_with(&db, &relays, NOV_1, wiring).await;
    role.until("A's final row of 2023-11", || async {
        november_neg(&db, a).await.is_some()
    })
    .await;
    let (status, found, missing, _) = november_neg(&db, a).await.unwrap();
    assert_eq!((status.as_str(), found, missing), ("ok", 100, 0));
    role.release(b);
    role.until("B's final row of 2023-11", || async {
        november_neg(&db, b).await.is_some()
    })
    .await;
    role.stop().await;

    let (status, _, missing, _) = november_neg(&db, b).await.unwrap();
    assert_eq!((status.as_str(), missing), ("ok", 0));
    for id in ids_of(&skipped) {
        assert_eq!(times_asked(&net, 0, &id), 1, "A fetched the body once");
        assert_eq!(
            times_asked(&net, 1, &id),
            0,
            "B's session counts it present"
        );
    }
    for id in ids_of(&kept) {
        assert_eq!(times_asked(&net, 0, &id), 1);
    }
    let held: u64 = db
        .clickhouse()
        .query("SELECT count() FROM events FINAL WHERE kind = 7")
        .fetch_one()
        .await
        .unwrap();
    assert_eq!(held, 0, "no body of a skipped kind");
}

// neg::known_ids_of_a_kind_at_skip (docs/spec/collect.md#spot-checks, the NIP-77 rows). Property: no check of a NIP-77
// session asks an id of a kind that is at `skip` now and was kept before, as collect keeps no copy that would say that
// the relay served it: a relay that serves all that it lists ends `ok` with no `missing`. The record holds 100 events
// of kind 7 and 25 of kind 1 of 2023-11, the relay lists and serves these 125, and kind 7 is at `skip`. The record
// also says that the relay had 25 more of kind 7 and 2 of kind 1, which it left out since: the have sample asks the 2.
// Hostile: a relay that withholds 10 of the 25 of kind 1 still covers nothing, so the ids of kind 7 hide nothing: a
// sample of 20 always holds 5 of the 10, so the session asks the other ids too.
// Sources of truth: the request logs of the relays; `sessions FINAL` by SQL; the kinds of the events made here.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn known_ids_of_a_kind_at_skip() {
    let db = TempDb::new().await;
    let skipped = of_kind(100, 7, NOV_1 + 86_400);
    let kept = of_kind(25, 1, NOV_1 + 2 * 86_400);
    let left_skipped = of_kind(25, 7, NOV_1 + 3 * 86_400);
    let left_kept = of_kind(2, 1, NOV_1 + 4 * 86_400);
    let listed: Vec<Event> = skipped.iter().chain(&kept).cloned().collect();
    let nip77 = ReplayClass::Nip77(Nip77::default());
    let mut own = own::Own::default();
    let a = own.add(&db, &listed, nip77, None).await;
    let withhold = Hostile::Withhold {
        ids: kept[..10].iter().map(|e| e.id).collect(),
    };
    let b = own.add(&db, &listed, nip77, Some(withhold)).await;
    let x = super::spot::elsewhere(&db).await;
    let copies: Vec<(&Event, RelayId)> = listed
        .iter()
        .map(|e| (e, x))
        .chain(left_skipped.iter().chain(&left_kept).map(|e| (e, a)))
        .collect();
    sightings_by_writer(&db, &copies).await;
    let policy = KindPolicy::new(
        &[(bigbrotr_core::policy::Selector::Kind(Kind(7)), Level::Skip)],
        Level::Full,
    )
    .unwrap();
    let wiring = Wiring {
        policy,
        ..Wiring::default()
    };
    let mut role = Role::start_with(&db, &own.relays, NOV_1, wiring).await;
    let ended = async |relay| super::spot::asked_november(&db, relay, "neg").await;
    role.until("a final row of 2023-11 on each", || async {
        !ended(a).await.is_empty() && !ended(b).await.is_empty()
    })
    .await;
    role.stop().await;

    let (status, .., missing, _) = ended(a).await.remove(0);
    assert_eq!((status.as_str(), missing), ("ok", 0));
    let (status, .., missing, _) = ended(b).await.remove(0);
    assert_eq!((status.as_str(), missing), ("violation", 10));
    let of_skip: BTreeSet<EventId> = ids_of(&skipped)
        .into_iter()
        .chain(ids_of(&left_skipped))
        .collect();
    for net in &own.nets {
        let asked: BTreeSet<EventId> = asked_by_id(net, 0).into_iter().flatten().collect();
        assert!(asked.is_disjoint(&of_skip), "a kind at `skip` is asked");
    }
    let asked: BTreeSet<EventId> = asked_by_id(&own.nets[0], 0).into_iter().flatten().collect();
    assert_eq!(asked.intersection(&ids_of(&kept)).count(), 20);
    assert!(asked.is_superset(&ids_of(&left_kept)));
}

// neg::skipped_bodies_are_served (docs/spec/collect.md#nip77, "Unserved ids"). Property: a body that came answers its
// id, whatever collect does with it then. A lists 500 ids of 2023-11, 450 of an ephemeral kind, which the default policy
// has at `skip`, and B lists the same: with all served, no relay is asked an id twice, none is `missing`, and both end
// `ok`. Hostile: with ids that A alone lists and does not serve, only those count, and from 10 on A's session covers
// nothing. Race: the sessions of A and B ask the same ids at the same time. Source of truth: the ids that A withholds;
// the request logs of the relays; `sessions FINAL` by SQL.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn skipped_bodies_are_served() {
    let mut events = of_kind(450, 20_001, NOV_1 + 86_400);
    events.extend(of_kind(50, 1, NOV_1 + 2 * 86_400));
    let nip77 = ReplayClass::Nip77(Nip77::default());
    for n in [0, 9, 12] {
        let db = TempDb::new().await;
        let mut own = own::Own::default();
        // Ephemeral ones but the last two.
        let ids = if n == 0 {
            Vec::new()
        } else {
            some_of(&events, 41, n)
        };
        let withhold = (n > 0).then(|| Hostile::Withhold { ids: ids.clone() });
        let a = own.add(&db, &events, nip77, withhold).await;
        let served: Vec<Event> = events
            .iter()
            .filter(|e| !ids.contains(&e.id))
            .cloned()
            .collect();
        let b = own.add(&db, &served, nip77, None).await;
        let wiring = Wiring {
            policy: KindPolicy::new(&[], Level::Full).unwrap(),
            step_s: 1,
            ..Wiring::default()
        };
        let mut role = Role::start_with(&db, &own.relays, NOV_1, wiring).await;
        role.until("a final row of A and of B", || async {
            !november(&db, a).await.is_empty() && !november(&db, b).await.is_empty()
        })
        .await;
        role.stop().await;

        let ended = async |relay| {
            let rows = november(&db, relay).await;
            assert_eq!(rows.len(), 1, "{rows:?}");
            (rows[0].status.clone(), rows[0].missing)
        };
        let status = if n >= 10 { "interrupted" } else { "ok" };
        assert_eq!(
            ended(a).await,
            (status.to_owned(), u64::try_from(n).unwrap())
        );
        assert_eq!(ended(b).await, ("ok".to_owned(), 0));
        for e in &events {
            let asked: Vec<usize> = own
                .nets
                .iter()
                .map(|net| times_asked(net, 0, &e.id))
                .collect();
            if ids.contains(&e.id) {
                assert!(asked[0] >= 3, "{asked:?}: A does not serve it");
            } else {
                assert!(asked.iter().all(|n| *n <= 1), "{asked:?}");
                assert_ne!(asked, [0, 0]);
            }
        }
    }
}

// neg::rejected_bodies_answer_nothing (docs/spec/collect.md#class: an event that fails its verification gives no id;
// #verification: a kind at `skip` is no error). Property: the id of a body that fails a check is not served, so the
// relay is asked three times and it counts in `missing`, and the row of the session counts the bad body once: here a false signature, and an event above the size limit.
// Hostile: the relay sends both at each request, and 20 good bodies beside them. Source of truth: the two bodies, made
// here; the request log of the relay; `sessions FINAL` by SQL.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn rejected_bodies_answer_nothing() {
    let db = TempDb::new().await;
    let good = synthetic(20);
    let net = bigbrotr_replay::Server::spawn(Config {
        corpus: good.clone(),
        relays: 1,
        rate: Rate::off(),
        hostile: Vec::new(),
        classes: Vec::new(),
        served_log: None,
    })
    .await
    .unwrap();
    let mut forged = of_kind(1, 1, NOV_1 + 3 * 86_400).remove(0);
    forged.sig[0] ^= 1;
    let key = &fixtures::keys()[0];
    // Its canonical size is above 512 KiB, and its message below the limit of a message, 1 KiB more.
    let content = "x".repeat(512 << 10);
    let huge = fixtures::signed(key, NOV_1 + 4 * 86_400, Kind(1), Vec::new(), content);
    net.publish(0, forged.clone());
    net.publish(0, huge.clone());
    let relays = relays(&db, &net).await;
    let n = relays[0].0;
    let mut role = Role::start(&db, &relays, NOV_1).await;
    role.until("the final row of 2023-11", || async {
        !november(&db, n).await.is_empty()
    })
    .await;
    role.stop().await;

    let rows = november(&db, n).await;
    assert_eq!(
        (rows[0].status.as_str(), rows[0].missing),
        ("ok", 2),
        "{rows:?}"
    );
    for e in &good {
        assert_eq!(times_asked(&net, 0, &e.id), 1);
    }
    for id in [&forged.id, &huge.id] {
        assert!(times_asked(&net, 0, id) >= 3);
        assert!(body_sigs(&db, id).await.is_empty());
    }
    let rejected = rejected_by_method(&db, n).await;
    assert_eq!(rejected.len(), 1, "{rejected:?}");
    assert_eq!(rejected[0].1, "bad_sig=1,too_large:1=1");
}

// neg::kept_kinds_listed (#2150). Property: with `default = "skip"` and a list of kept kinds, the `COUNT` and the
// `NEG-OPEN` of a NIP-77 session list the kept kinds, and its local set holds only them, so an honest relay's session
// ends `ok` with no fetch of a skipped kind (docs/spec/config.md#filters). The policy keeps kind 1 only. N, a NIP-77
// replay relay, holds 50 events of kind 1 and 50 of kind 7 of 2023-11; the record holds a sighting on N of 10 of each,
// as kind 7 was kept before. Its set for the asked kinds is the 50 of kind 1: a local id of kind 7 in the session would
// be a `have` id that N serves when the have sample asks it, so `inconsistent`. Oracles: the request log of N,
// `sessions FINAL` (`remote_ids`, the filter), read with SQL of this test; the kinds of the events given to N.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn kept_kinds_listed() {
    let db = TempDb::new().await;
    let skipped = of_kind(50, 7, NOV_1 + 86_400);
    let kept = of_kind(50, 1, NOV_1 + 2 * 86_400);
    let net = bigbrotr_replay::Server::spawn(Config {
        corpus: skipped.iter().chain(&kept).cloned().collect(),
        relays: 1,
        rate: Rate::off(),
        hostile: Vec::new(),
        classes: Vec::new(),
        served_log: None,
    })
    .await
    .unwrap();
    let relays = relays(&db, &net).await;
    let n = relays[0].0;
    let held: Vec<(&Event, RelayId)> = skipped[..10]
        .iter()
        .chain(&kept[..10])
        .map(|e| (e, n))
        .collect();
    sightings_by_writer(&db, &held).await;
    let policy = KindPolicy::new(
        &[(bigbrotr_core::policy::Selector::Kind(Kind(1)), Level::Full)],
        Level::Skip,
    )
    .unwrap();
    let wiring = Wiring {
        policy,
        ..Wiring::default()
    };
    let mut role = Role::start_with(&db, &relays, NOV_1, wiring).await;
    role.until("N's final row of 2023-11", || async {
        november_neg(&db, n).await.is_some()
    })
    .await;
    role.stop().await;

    let (status, found, missing, _) = november_neg(&db, n).await.unwrap();
    assert_eq!((status.as_str(), found, missing), ("ok", 40, 0));
    let (remote_ids, filter): (u64, String) = db
        .clickhouse()
        .query(
            "SELECT remote_ids, filter FROM sessions FINAL WHERE relay = ? AND method = 'neg' AND t_from = ? \
             AND t_to = ?",
        )
        .bind(n.0)
        .bind(NOV_1)
        .bind(DEC_1)
        .fetch_one()
        .await
        .unwrap();
    assert_eq!(remote_ids, 50, "the set of kind 1");
    let asked: serde_json::Value = serde_json::from_str(&filter).unwrap();
    assert_eq!(asked["kinds"], serde_json::json!([1]), "{filter}");
    let skipped = ids_of(&skipped);
    assert!(
        asked_by_id(&net, 0).iter().all(|q| q.is_disjoint(&skipped)),
        "no id of kind 7 asked"
    );
}

/// Each session finishes one piece, the first of about `ids` ids. The ceiling of the requests of a host counts the
/// minutes of the plan: short sessions send many.
fn a_piece_each(ids: u64, first_step: u64) -> Wiring {
    Wiring {
        step_s: 60,
        plan_net: true,
        first_step,
        visit: Duration::ZERO,
        piece_first: ids,
        ..Wiring::default()
    }
}

/// A closed NEG session of 2023-11.
#[derive(Debug)]
struct Ended {
    status: String,
    t_from: u64,
    t_to: u64,
    missing: u64,
}

/// The closed NEG sessions of `relay` in 2023-11, in the order of their starts.
async fn november(db: &TempDb, relay: RelayId) -> Vec<Ended> {
    db.clickhouse()
        .query(
            "SELECT toString(status), t_from, t_to, missing FROM sessions FINAL \
             WHERE relay = ? AND method = 'neg' AND status != 'open' AND t_from >= ? AND t_to <= ? \
             ORDER BY id",
        )
        .bind(relay.0)
        .bind(NOV_1)
        .bind(DEC_1)
        .fetch_all::<(String, u64, u64, u64)>()
        .await
        .unwrap()
        .into_iter()
        .map(|(status, t_from, t_to, missing)| Ended {
            status,
            t_from,
            t_to,
            missing,
        })
        .collect()
}

/// `rows` cover 2023-11: each stretch starts right below the last, and only the final one is `ok`.
fn assert_chain(rows: &[Ended]) {
    let mut top = DEC_1;
    let covers: Vec<&Ended> = rows.iter().filter(|r| r.t_from < r.t_to).collect();
    for r in &covers {
        assert_eq!(r.t_to, top, "a stretch that is not right below: {rows:?}");
        top = r.t_from;
        let last = r.t_from == NOV_1;
        assert_eq!(r.status, if last { "ok" } else { "no_credit" }, "{rows:?}");
    }
    assert_eq!(top, NOV_1, "{rows:?}");
}

/// The seconds of 2023-11 below the lowest stretch of `relay` that a row covers; `None` when nothing is covered.
fn lowest(rows: &[Ended]) -> Option<u64> {
    rows.iter()
        .filter(|r| r.t_from < r.t_to)
        .map(|r| r.t_from)
        .min()
}

/// Every `n`-th of `events`, `take` of them.
fn some_of(events: &[Event], n: usize, take: usize) -> Vec<EventId> {
    let ids: Vec<EventId> = events.iter().step_by(n).take(take).map(|e| e.id).collect();
    assert_eq!(ids.len(), take);
    ids
}

// neg::cut_session_covers_its_pieces (docs/spec/collect.md#nip77, "Pieces"). Property: a window that a relay does not
// serve in one visit comes to its end over sessions that each cover the pieces they finished, with and without `COUNT`
// and over a restart: each stretch starts right below the last, the final session is `ok`, and each body is asked once, but
// for two reasons that the record gives: a check sampled the id, or the stop cut the request that asked it, so its body
// was not stored then. The stop comes when a body request has just gone out. With `COUNT` the relay names at most half
// again as many ids as it has. The events lie in 84 minutes of the month, so the first cuts by length do not split them.
// Source of truth: the 5,000 ids of the corpus, the request log of the relay, and the rows of `sessions FINAL`,
// `sightings` and `samples`.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn cut_session_covers_its_pieces() {
    let events = synthetic(5_000);
    for count in [true, false] {
        let db = TempDb::new().await;
        let mut own = own::Own::default();
        let class = ReplayClass::Nip77(Nip77 {
            count,
            ..Nip77::default()
        });
        let a = own.add(&db, &events, class, None).await;
        // From the 7th question on nothing of the relay reaches the stage: a session or more has ended, and at 500 ids a
        // request the month has more than half to go.
        let wiring = Wiring {
            hold_from: vec![(a, Trigger::Bodies(7))],
            ..a_piece_each(500, 0)
        };
        let mut role = Role::start_with(&db, &own.relays, NOV_1, wiring).await;
        let tapped = Arc::clone(&role.tapped);
        role.until("a session in its piece, another before it", || async {
            !tapped.lock().unwrap().held_from.is_empty() && !november(&db, a).await.is_empty()
        })
        .await;
        let steps = role.steps();
        let mut named = named(&role);
        role.stop().await;
        let before = november(&db, a).await;
        assert!(
            lowest(&before).is_some_and(|t| t > NOV_1),
            "count {count}: {before:?}"
        );
        let ids = || own.asked(0).into_iter().flatten().collect::<Vec<EventId>>();
        let (first_run, came) = (ids().len(), own::seen(&db, a, "req").await);

        let wiring = a_piece_each(500, steps);
        let mut role = Role::start_with(&db, &own.relays, NOV_1, wiring).await;
        role.until("2023-11 covered", || async {
            lowest(&november(&db, a).await) == Some(NOV_1)
        })
        .await;
        named += self::named(&role);
        role.stop().await;
        assert_chain(&november(&db, a).await);
        assert_eq!(own::seen(&db, a, "req").await, hex_ids(&events));
        let mut may: HashMap<EventId, usize> = HashMap::new();
        for sample in samples::samples_of(&db, a).await {
            *may.entry(sample.id).or_default() += 1;
        }
        let asked = ids();
        let of_first: BTreeSet<EventId> = asked[..first_run].iter().copied().collect();
        for id in of_first {
            if !came.contains(&hex::encode(id.0)) {
                *may.entry(id).or_default() += 1;
            }
        }
        let mut times: HashMap<EventId, usize> = HashMap::new();
        for id in &asked {
            *times.entry(*id).or_default() += 1;
        }
        times.retain(|id, n| *n > 1 + may.get(id).copied().unwrap_or(0));
        assert!(times.is_empty(), "count {count}: asked again: {times:?}");
        assert!(!count || named <= 7_500, "{named} ids named");
    }
}

/// The `created_at` ranges that a closed history session of `relay` covers, by method.
async fn covers(db: &TempDb, relay: RelayId, method: &str) -> Vec<(String, u64, u64)> {
    db.clickhouse()
        .query(
            "SELECT toString(status), t_from, t_to FROM sessions FINAL \
             WHERE relay = ? AND toString(method) = ? AND status != 'open' ORDER BY id",
        )
        .bind(relay.0)
        .bind(method)
        .fetch_all()
        .await
        .unwrap()
}

// neg::a_cut_relay_is_read_whole (docs/spec/collect.md#neg-cut). Property: a relay that compares its newest 500 events
// alone, and says nothing of it, gives every event of 2023-11 before a session covers the month; a relay with the same
// events and whole sets does so with the same rows of its events. The audits of a day later find nothing gone on either.
// Source of truth: the 1,800 ids of the corpus; the set, cut by the replay relay; `sessions FINAL`, `sightings` and
// `transitions`, read with SQL.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_cut_relay_is_read_whole() {
    let events = synthetic(1_800);
    let db = TempDb::new().await;
    let mut own = own::Own::default();
    let mut relays = Vec::new();
    for newest in [500, usize::MAX] {
        let class = ReplayClass::Nip77(Nip77 {
            newest,
            ..Nip77::default()
        });
        relays.push(own.add(&db, &events, class, None).await);
    }
    let mut role = Role::start_with(&db, &own.relays, NOV_1, audit::on_the_plan()).await;
    let audited = async |relay: RelayId| {
        db.clickhouse()
            .query(
                "SELECT count() FROM sessions FINAL WHERE relay = ? AND method = 'neg' AND status = 'ok' \
                 AND JSONExtractBool(filter, 'audit') AND t_from <= ? AND t_to > ?",
            )
            .bind(relay.0)
            .bind(NOV_1)
            .bind(events[0].created_at)
            .fetch_one::<u64>()
            .await
            .unwrap()
            > 0
    };
    role.until("an audit of 2023-11 on both", || async {
        audited(relays[0]).await && audited(relays[1]).await
    })
    .await;
    role.stop().await;
    for relay in relays {
        let mut seen = own::seen(&db, relay, "req").await;
        seen.extend(own::seen(&db, relay, "neg").await);
        assert_eq!(seen, hex_ids(&events), "{relay:?}");
        let covered = covers(&db, relay, "neg").await;
        assert!(
            covered.iter().all(|(status, ..)| status != "inconsistent"),
            "{covered:?}"
        );
        let gone: u64 = db
            .clickhouse()
            .query("SELECT count() FROM transitions WHERE relay = ? AND state = 'gone'")
            .bind(relay.0)
            .fetch_one()
            .await
            .unwrap();
        assert_eq!(gone, 0, "{relay:?}");
    }
}

// neg::a_passed_second_is_in_no_sample (docs/spec/collect.md#neg-cut). Property: a relay that compares its newest 500 events
// alone, with 900 events in one second, is covered by its sets: the session claims nothing in that second, so no sample of
// the ids held elsewhere has one of it, though another relay gave them all. Source of truth: the events of the relay;
// `sessions FINAL` and `samples`, read with SQL.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_passed_second_is_in_no_sample() {
    let key = &bigbrotr_replay::fixtures::keys()[0];
    let at = |t: u64, n: u64| {
        bigbrotr_replay::fixtures::signed(key, t, Kind(1), Vec::new(), format!("{t} {n}"))
    };
    let second = NOV_1 + 12 * 86_400;
    let flood: Vec<Event> = (0..900).map(|n| at(second, n)).collect();
    let beside = (1..=300).flat_map(|n| [at(second + 60 * n, n), at(second - 60 * n, n)]);
    let events: Vec<Event> = beside.chain(flood.iter().cloned()).collect();
    let db = TempDb::new().await;
    let mut own = own::Own::default();
    let class = ReplayClass::Nip77(Nip77 {
        newest: 500,
        ..Nip77::default()
    });
    let relay = own.add(&db, &events, class, None).await;
    let a = db
        .store()
        .relay_id(&canonical("wss://a.example").unwrap(), "operator")
        .await
        .unwrap();
    let held: Vec<(&Event, RelayId)> = flood.iter().map(|e| (e, a)).collect();
    sightings_by_writer_as(&db, &held, Method::Live).await;
    let mut role = Role::start(&db, &own.relays, NOV_1).await;
    role.until("a session of 2023-11", || async {
        let ended = covers(&db, relay, "neg").await;
        let covered = |(status, from, to): &(String, u64, u64)| {
            status == "inconsistent" || status == "ok" && *from <= second && *to > second
        };
        ended.iter().any(covered)
    })
    .await;
    role.stop().await;
    let ended = covers(&db, relay, "neg").await;
    assert!(
        ended.iter().all(|(status, ..)| status != "inconsistent"),
        "{ended:?}"
    );
    let sampled: u64 = db
        .clickhouse()
        .query("SELECT count() FROM samples WHERE relay = ? AND created_at = ? AND toString(claim) = 'elsewhere'")
        .bind(relay.0)
        .bind(second)
        .fetch_one()
        .await
        .unwrap();
    assert_eq!(sampled, 0);
}

// neg::short_sets_leave_the_months_to_pages (docs/spec/collect.md#neg-cut). Property: a relay whose sets have 100 events
// covers nothing by them: its sessions end `inconsistent`, and after three in a row its class is `paged` and its months are
// covered by walks, with every event; no session asks its sets again before the next probe. Source of truth: the ids of the
// corpus; `sessions FINAL`, `sightings` and the class in `relay_status`.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn short_sets_leave_the_months_to_pages() {
    let events = synthetic(1_800);
    let db = TempDb::new().await;
    let mut own = own::Own::default();
    let class = ReplayClass::Nip77(Nip77 {
        newest: 100,
        ..Nip77::default()
    });
    let relay = own.add(&db, &events, class, None).await;
    let mut role = Role::start(&db, &own.relays, NOV_1).await;
    role.until("2023-11 by pages", || async {
        let walks = covers(&db, relay, "req").await;
        walks
            .iter()
            .any(|(status, from, to)| status == "ok" && *from <= NOV_1 && *to >= DEC_1)
    })
    .await;
    // The class goes into its row with the tick.
    role.tick_rows(&db).await;
    role.stop().await;
    let of_set = covers(&db, relay, "neg").await;
    let failed: Vec<_> = of_set
        .iter()
        .filter(|(s, ..)| s == "inconsistent")
        .collect();
    // A range of several months that fails says nothing of one of them, and does not count (docs/spec/collect.md#ranges).
    let of_a_month: u64 = db
        .clickhouse()
        .query(
            "SELECT count() FROM sessions FINAL WHERE relay = ? AND method = 'neg' AND status = 'inconsistent' \
             AND asked_to - asked_from < 31 * 86400",
        )
        .bind(relay.0)
        .fetch_one()
        .await
        .unwrap();
    // One that ran when the third was judged ends too.
    assert!((3..=4).contains(&of_a_month), "{of_set:?}");
    assert!(failed.iter().all(|(_, from, to)| from == to), "{of_set:?}");
    assert_eq!(own::seen(&db, relay, "req").await, hex_ids(&events));
    let (class, _) = probe_row(&db, relay).await.unwrap();
    assert_eq!(class.as_deref(), Some("paged"));
}

// neg::closed_socket_keeps_the_window (docs/spec/collect.md#nip77, "An open piece"). Property: a relay that closes each
// connection after 300 bodies, so the connections of its budget give fewer bodies than a piece has, comes to the end of
// the window all the same. A session whose relay has no connection left covers nothing, and the next one goes on with
// the ids that have no body yet: the relay sends no body twice, but the samples of a check, and names no more than half
// again as many ids as it has. Source of truth: the 4,000 ids of the corpus, the served log of the relay, and the rows
// of `sessions FINAL` and `samples`.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn closed_socket_keeps_the_window() {
    let events = synthetic(4_000);
    let db = TempDb::new().await;
    let log =
        std::env::temp_dir().join(format!("bigbrotr-closed-socket-{}.log", std::process::id()));
    let net = bigbrotr_replay::Server::spawn(Config {
        corpus: events.clone(),
        relays: 0,
        rate: Rate::off(),
        hostile: vec![Hostile::CloseAfter { bodies: 300 }],
        classes: vec![ReplayClass::Nip77(Nip77::default())],
        served_log: Some(bigbrotr_replay::ServedLog::create(&log).unwrap()),
    })
    .await
    .unwrap();
    let relays = relays(&db, &net).await;
    let relay = relays[0].0;
    let wiring = Wiring {
        step_s: 60,
        plan_net: true,
        ..Wiring::default()
    };
    let mut role = Role::start_with(&db, &relays, NOV_1, wiring).await;
    role.until("2023-11 covered", || async {
        lowest(&november(&db, relay).await) == Some(NOV_1)
    })
    .await;
    let named = named(&role);
    role.stop().await;

    assert!(named <= 6_000, "{named} ids named");
    assert_chain(&november(&db, relay).await);
    assert_eq!(own::seen(&db, relay, "req").await, hex_ids(&events));

    let lines = std::fs::read_to_string(&log).unwrap();
    std::fs::remove_file(&log).unwrap();
    let (mut served, mut twice) = (BTreeSet::new(), BTreeSet::new());
    for line in lines.lines() {
        let of: Vec<&str> = line.split('\t').collect();
        if of[2] != "req" {
            continue;
        }
        let mut id = [0; 32];
        hex::decode_to_slice(of[1], &mut id).unwrap();
        if !served.insert(EventId(id)) {
            twice.insert(EventId(id));
        }
    }
    let samples = samples::samples_of(&db, relay).await;
    let sampled: BTreeSet<EventId> = samples.iter().map(|s| s.id).collect();
    assert!(
        twice.is_subset(&sampled),
        "{} bodies asked twice, {} of them samples",
        twice.len(),
        twice.intersection(&sampled).count()
    );

    let rows = november(&db, relay).await;
    assert!(
        rows.iter().any(|r| r.t_from == r.t_to),
        "one session had connections for all: {rows:?}"
    );
}

// neg::bodies_of_one_connection_at_a_time (docs/spec/collect.md#nip77, "An open piece"). Property: a relay
// that closes each connection after 100 bodies gets, after its first 6 connections of history, one at a time, and comes
// to the end of its window all the same: no connection goes for nothing but the live one and one for each session, and no
// body comes twice but the samples of a check and the oldest event of a piece, once more, as the question below the set
// begins with it (docs/spec/collect.md#neg-cut). Source of truth: the 2,000 ids of the corpus, so 20 connections; the
// connections and the bodies that the relay counted; the rows of `sessions FINAL` and `samples`.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn bodies_of_one_connection_at_a_time() {
    const IDS: usize = 2_000;
    const BODIES: usize = 100;
    let events = synthetic(IDS);
    let db = TempDb::new().await;
    let log =
        std::env::temp_dir().join(format!("bigbrotr-one-at-a-time-{}.log", std::process::id()));
    let net = bigbrotr_replay::Server::spawn(Config {
        corpus: events.clone(),
        relays: 0,
        rate: Rate::off(),
        hostile: vec![Hostile::CloseAfter { bodies: BODIES }],
        classes: vec![ReplayClass::Nip77(Nip77::default())],
        served_log: Some(bigbrotr_replay::ServedLog::create(&log).unwrap()),
    })
    .await
    .unwrap();
    let relays = relays(&db, &net).await;
    let relay = relays[0].0;
    let wiring = Wiring {
        step_s: 60,
        plan_net: true,
        ..Wiring::default()
    };
    let mut role = Role::start_with(&db, &relays, NOV_1, wiring).await;
    role.until("2023-11 covered", || async {
        lowest(&november(&db, relay).await) == Some(NOV_1)
    })
    .await;
    let pieces = role.tapped.lock().unwrap().pieces.len();
    role.stop().await;
    let connections = net.counters(0).upgrades.len();

    assert_chain(&november(&db, relay).await);
    assert_eq!(own::seen(&db, relay, "req").await, hex_ids(&events));
    let sessions: u64 = db
        .clickhouse()
        .query("SELECT count() FROM sessions FINAL WHERE relay = ? AND method = 'neg'")
        .bind(relay.0)
        .fetch_one()
        .await
        .unwrap();
    let most = IDS / BODIES + 1 + usize::try_from(sessions).unwrap();
    assert!(
        connections <= most,
        "{connections} connections, {sessions} sessions"
    );

    let lines = std::fs::read_to_string(&log).unwrap();
    std::fs::remove_file(&log).unwrap();
    let mut times: HashMap<String, usize> = HashMap::new();
    for line in lines.lines() {
        let of: Vec<&str> = line.split('\t').collect();
        if of[2] == "req" {
            *times.entry(of[1].to_owned()).or_default() += 1;
        }
    }
    for sample in samples::samples_of(&db, relay).await {
        if let Some(n) = times.get_mut(&hex::encode(sample.id.0)) {
            *n -= 1;
        }
    }
    times.retain(|_, n| *n > 1);
    assert!(
        times.len() <= pieces && times.values().all(|n| *n == 2),
        "asked again: {times:?} in {pieces} pieces"
    );
}

/// The ids that the relays named in the need lists of `role`.
fn named(role: &Role) -> usize {
    role.tapped
        .lock()
        .unwrap()
        .need
        .values()
        .map(Vec::len)
        .sum()
}

// neg::a_second_is_one_piece (docs/spec/collect.md#nip77, "Pieces"). Property: one second has no smaller piece, so a
// session takes it past the pace of its relay, and up to the 4,000 ids that a session always has memory for; a larger
// one is walked by pages. Restricted: no memory for the lists of the sessions. Source of truth: the events of the one
// second of each relay.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_second_is_one_piece() {
    let keys = fixtures::keys();
    for (ids, paged) in [(3_000, false), (5_000, true)] {
        // Twenty kinds: the walk of a second with more than a page of events goes by kind.
        let events: Vec<Event> = (0..ids)
            .map(|i| {
                let kind = Kind(1_000 + u16::try_from(i % 20).unwrap());
                let content = format!("one second {i}");
                fixtures::signed(&keys[0], SYNTHETIC_BASE, kind, Vec::new(), content)
            })
            .collect();
        let db = TempDb::new().await;
        let mut own = own::Own::default();
        let nip77 = ReplayClass::Nip77(Nip77::default());
        let a = own.add(&db, &events, nip77, None).await;
        let wiring = Wiring {
            room: 0,
            ..a_piece_each(500, 0)
        };
        let mut role = Role::start_with(&db, &own.relays, NOV_1, wiring).await;
        role.until("each event of the second", || async {
            own::seen(&db, a, "req").await == hex_ids(&events)
        })
        .await;
        role.until("2023-11 covered", || async {
            let bottom: u64 = db
                .clickhouse()
                .query(
                    "SELECT min(t_from) FROM sessions FINAL WHERE relay = ? AND method IN ('neg', 'req') \
                     AND status != 'open' AND t_from < t_to AND t_to <= ?",
                )
                .bind(a.0)
                .bind(DEC_1)
                .fetch_one()
                .await
                .unwrap();
            bottom == NOV_1
        })
        .await;
        role.stop().await;
        let rows = november(&db, a).await;
        let refused = rows.iter().any(|r| r.status == "refused_size");
        assert_eq!(refused, paged, "{rows:?}");
        assert_eq!(lowest(&rows) == Some(NOV_1), !paged, "{rows:?}");
    }
}

// neg::a_stopped_session_goes_on (docs/spec/collect.md#nip77, "An open piece"). Property: a session that a pause or credit
// 0 stops in the middle of its piece covers nothing, and the next one goes on from there: the relay names its ids once,
// no id is asked twice, and the window is then covered whole. The piece has 1,200 ids; the stop comes when the bodies of
// the first request are there. The row of the second says when the first one began, as it stands on the list of that time
// (#2655). Source of truth: the corpus, the request log of the relay, and `sessions FINAL`.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_stopped_session_goes_on() {
    let events = synthetic(1_200);
    for (by, status) in [("credit", "no_credit"), ("pause", "refused")] {
        let db = TempDb::new().await;
        let mut own = own::Own::default();
        let nip77 = ReplayClass::Nip77(Nip77::default());
        let a = own.add(&db, &events, nip77, None).await;
        let wiring = Wiring {
            hold_from: vec![(a, Trigger::Bodies(2))],
            visit: Duration::from_secs(900),
            ..a_piece_each(u64::MAX, 0)
        };
        let mut role = Role::start_with(&db, &own.relays, NOV_1, wiring).await;
        let tapped = Arc::clone(&role.tapped);
        role.until("the bodies of the first request", || async {
            !tapped.lock().unwrap().held_from.is_empty()
        })
        .await;
        if by == "credit" {
            role.credit.set(0);
        } else {
            // Ten steps of the plan.
            let until_s = role.plan_s(role.steps()) + 600;
            let pause = Pause {
                until_ms: i64::try_from(until_s * 1_000).unwrap(),
                wait_s: 600,
            };
            role.table.pause(&own.relays[0].1, pause);
        }
        role.release(a);
        role.until("the final row", || async {
            !november(&db, a).await.is_empty()
        })
        .await;
        role.credit.set(CREDIT);
        role.until(format!("2023-11 covered after {by}"), || async {
            lowest(&november(&db, a).await) == Some(NOV_1)
        })
        .await;
        let named = named(&role);
        role.stop().await;
        let rows = november(&db, a).await;
        assert_eq!(rows[0].status, status, "{rows:?}");
        assert_eq!(rows[0].t_from, rows[0].t_to, "{by}: {rows:?}");
        assert_chain(&rows);
        let lists: Vec<(i64, i64)> = db
            .clickhouse()
            .query(
                "SELECT toUnixTimestamp64Milli(started), JSONExtractInt(filter, 'lists_ms') FROM sessions FINAL \
                 WHERE relay = ? AND method = 'neg' AND asked_from = ? ORDER BY id",
            )
            .bind(a.0)
            .bind(NOV_1)
            .fetch_all()
            .await
            .unwrap();
        let (first, second) = (lists[0], lists[1]);
        assert_eq!((first.1, second.1), (0, first.0), "{by}: {lists:?}");
        assert_eq!(own::seen(&db, a, "req").await, hex_ids(&events), "{by}");
        assert_eq!(named, 1_200, "{by}");
        let asked: Vec<EventId> = own.asked(0).into_iter().flatten().collect();
        assert_eq!(asked.len(), 1_200, "{by}: an id asked twice");
    }
}

/// Two relays that list the same 500 events of 2023-11 and serve all but 20 of them, more than the rule allows, with
/// what else the test gives them: the first on the host 0, the second on `host`.
async fn two_that_withhold(db: &TempDb, host: usize) -> own::Own {
    let events = synthetic(500);
    let ids = some_of(&events, 20, 20);
    let mut own = own::Own::default();
    for host in [0, host] {
        let nip77 = ReplayClass::Nip77(Nip77::default());
        let withhold = Hostile::Withhold { ids: ids.clone() };
        own.add_on(db, host, &events, nip77, Some(withhold)).await;
    }
    own
}

/// The status and `missing` of each closed session of `relay` in 2023-11.
async fn ends(db: &TempDb, relay: RelayId) -> Vec<(String, u64)> {
    let rows = november(db, relay).await;
    rows.into_iter().map(|r| (r.status, r.missing)).collect()
}

// neg::unserved_by_two_hosts_is_no_violation (docs/spec/collect.md#nip77, "Unserved ids"). Property: an id that relays of
// two hosts list and do not serve counts against none of them, whichever comes first: the first one covers nothing, as
// nobody else listed the ids yet, the second one is `ok`, and so is the next session of the first. The rows have the
// full number. Hostile: two honest relays with the same expired events. Race: the second one compares its set once the
// first has its row, in both orders. Source of truth: the 20 ids that both withhold; `sessions FINAL`.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn unserved_by_two_hosts_is_no_violation() {
    for order in [[0, 1], [1, 0]] {
        let db = TempDb::new().await;
        let own = two_that_withhold(&db, 1).await;
        let [first, second] = order.map(|i| own.relays[i].0);
        let wiring = Wiring {
            hold_from: vec![(second, Trigger::Need)],
            ..Wiring::default()
        };
        let mut role = Role::start_with(&db, &own.relays, NOV_1, wiring).await;
        role.until("the first session of the first relay", || async {
            !ends(&db, first).await.is_empty()
        })
        .await;
        role.release(second);
        role.until("2023-11 covered on both", || async {
            lowest(&november(&db, first).await) == Some(NOV_1)
                && lowest(&november(&db, second).await) == Some(NOV_1)
        })
        .await;
        role.stop().await;
        let (interrupted, ok) = (("interrupted".to_owned(), 20), ("ok".to_owned(), 20));
        assert_eq!(ends(&db, first).await[0], interrupted, "{order:?}");
        assert_eq!(
            ends(&db, second).await,
            std::slice::from_ref(&ok),
            "{order:?}"
        );
        assert_eq!(ends(&db, first).await.last(), Some(&ok), "{order:?}");
    }
}

// neg::two_addresses_of_one_host_are_one_witness (docs/spec/collect.md#nip77, "Unserved ids"). Property: the ids that a
// relay lists and does not serve count against it also when another relay of its host lists them and does not serve them:
// each of the two ends `violation` at its second session. Hostile: one operator with two addresses. Source of truth: the
// 20 ids that both withhold; `sessions FINAL`.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn two_addresses_of_one_host_are_one_witness() {
    let db = TempDb::new().await;
    let own = two_that_withhold(&db, 0).await;
    let relays: Vec<RelayId> = own.relays.iter().map(|(r, _)| *r).collect();
    let mut role = Role::start(&db, &own.relays, NOV_1).await;
    for relay in &relays {
        role.until("a violation", || async {
            let ends = ends(&db, *relay).await;
            ends.iter().any(|(s, _)| s == "violation")
        })
        .await;
    }
    role.stop().await;
    for relay in relays {
        let ends = ends(&db, relay).await;
        let of: Vec<(&str, u64)> = ends.iter().map(|(s, n)| (s.as_str(), *n)).collect();
        assert_eq!(of[..2], [("interrupted", 20), ("violation", 20)], "{of:?}");
        assert!(!of.iter().any(|(s, _)| *s == "ok"), "{of:?}");
    }
}

// neg::made_up_ids_end_violation (docs/spec/collect.md#nip77, "Unserved ids"). Property: a relay that makes up one id in
// ten covers its true pieces, and never the window: its session on the made-up ids covers nothing, the relay waits an
// hour of the plan's clock, and the second one ends `violation`, whatever the revisits of its recent window cover meanwhile.
// Source of truth: 1,800 events and 200 made-up ids below
// them; the rule by hand; `sessions FINAL`.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn made_up_ids_end_violation() {
    let events = synthetic(1_800);
    let db = TempDb::new().await;
    let mut own = own::Own::default();
    let nip77 = ReplayClass::Nip77(Nip77::default());
    let mode = Hostile::Advertise {
        ids: 200,
        serve: false,
    };
    let a = own.add(&db, &events, nip77, Some(mode)).await;
    let wiring = Wiring {
        step_s: 600,
        ..a_piece_each(500, 0)
    };
    let mut role = Role::start_with(&db, &own.relays, NOV_1, wiring).await;
    role.until("a violation", || async {
        let rows = november(&db, a).await;
        assert_ne!(lowest(&rows), Some(NOV_1), "{rows:?}");
        rows.iter().any(|r| r.status == "violation")
    })
    .await;
    let started = room::lines(&role, "history session starts");
    role.stop().await;
    let rows = november(&db, a).await;
    let failed = rows.iter().position(|r| r.status == "interrupted").unwrap();
    assert!(failed > 0, "{rows:?}");
    assert!(
        rows[..failed].iter().all(|r| r.status == "no_credit"),
        "{rows:?}"
    );
    assert_eq!(rows[failed + 1].status, "violation", "{rows:?}");
    assert!(rows[failed].missing >= 10, "{rows:?}");
    let steps: Vec<u64> = started.iter().map(|(step, _)| *step).collect();
    let longest = steps.windows(2).map(|w| w[1] - w[0]).max();
    assert!(longest.is_some_and(|steps| steps >= 6), "{steps:?}");
}

// neg::second_relay_brings_the_bodies (docs/spec/collect.md#nip77, "Unserved ids"). Property: a relay that lists 12 ids
// of 1,212 which it does not serve is judged the same when the record has their bodies from another relay: its window is
// covered, and no id that it did not serve when asked counts as seen there. The other relay brings the 12, or the whole
// window: then a sample of 20 can miss the unserved ids, and one that it misses is a sighting. Source of truth: the 12
// ids that the relay withholds.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn second_relay_brings_the_bodies() {
    let events = synthetic(1_212);
    let ids = some_of(&events, 90, 12);
    let withheld: BTreeSet<String> = ids.iter().map(|id| hex::encode(id.0)).collect();
    for whole in [false, true] {
        let db = TempDb::new().await;
        let mut own = own::Own::default();
        let nip77 = ReplayClass::Nip77(Nip77::default());
        let mode = Hostile::Withhold { ids: ids.clone() };
        let a = own.add(&db, &events, nip77, Some(mode)).await;
        let x = super::spot::elsewhere(&db).await;
        let brings = events.iter().filter(|e| whole || ids.contains(&e.id));
        let brings: Vec<(&Event, RelayId)> = brings.map(|e| (e, x)).collect();
        sightings_by_writer(&db, &brings).await;
        let mut role = Role::start(&db, &own.relays, NOV_1).await;
        role.until("2023-11 covered", || async {
            lowest(&november(&db, a).await) == Some(NOV_1)
        })
        .await;
        role.stop().await;
        let rows = november(&db, a).await;
        assert_chain(&rows);
        let covering = rows.iter().filter(|r| r.t_from < r.t_to);
        let missing = usize::try_from(covering.map(|r| r.missing).sum::<u64>()).unwrap();
        let sighted = sighted(&db, a).await.intersection(&withheld).count();
        assert_eq!(missing + sighted, 12, "whole {whole}: {rows:?}");
        assert!(
            whole || sighted == 0,
            "{sighted} unserved ids seen: {rows:?}"
        );
    }
}

// neg::newest_bodies_first (docs/spec/collect.md#nip77, "Bodies"). Property: the bodies of a session come newest piece
// first, so events that expire soon after they are written are stored: the first request has the 30 newest of 3,000
// events of 2023-11, which expire a minute after the start. Source of truth: the `created_at` of the corpus, the request
// log of the relay, and `events` by SQL.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn newest_bodies_first() {
    let mut events = synthetic(2_970);
    let expires = UNIX_EPOCH.elapsed().unwrap().as_secs() + 60;
    let tag = vec!["expiration".to_owned(), expires.to_string()];
    let newest: Vec<Event> = (0..30)
        .map(|n| {
            let key = &fixtures::keys()[0];
            let content = format!("expires {n}");
            fixtures::signed(key, DEC_1 - 100 + n, Kind(1), vec![tag.clone()], content)
        })
        .collect();
    events.extend(newest.iter().cloned());
    let db = TempDb::new().await;
    let mut own = own::Own::default();
    let nip77 = ReplayClass::Nip77(Nip77::default());
    let a = own.add(&db, &events, nip77, None).await;
    let mut role = Role::start_with(&db, &own.relays, NOV_1, a_piece_each(500, 0)).await;
    role.until("2023-11 covered", || async {
        lowest(&november(&db, a).await) == Some(NOV_1)
    })
    .await;
    role.stop().await;
    let asked = own.asked(0);
    assert!(asked[0].is_superset(&ids_of(&newest)));
    assert!(
        asked.len() >= 6
            && !asked[1..]
                .iter()
                .any(|ids| !ids.is_disjoint(&ids_of(&newest)))
    );
    for e in &newest {
        assert_eq!(body_sigs(&db, &e.id).await.len(), 1);
    }
}

// neg::claimed_id_waits_for_nobody (docs/spec/collect.md#nip77, "Bodies"). Property: a session asks an id that another
// one asks now too, at the end of its piece, and does not wait for it: B covers its month while A, which asked the same
// 700 ids first, has given no body. Hostile: A never answers. Race: B's need list comes with A's request in flight.
// Source of truth: the request logs of the relays, `sessions FINAL`.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn claimed_id_waits_for_nobody() {
    let events = synthetic(700);
    let db = TempDb::new().await;
    let mut own = own::Own::default();
    let nip77 = ReplayClass::Nip77(Nip77::default());
    let a = own.add(&db, &events, nip77, None).await;
    let b = own.add(&db, &events, nip77, None).await;
    let mut hold_from: Vec<(RelayId, Trigger)> =
        events.iter().map(|e| (a, Trigger::Copy(e.id))).collect();
    hold_from.push((b, Trigger::Need));
    let wiring = Wiring {
        hold_from,
        ..Wiring::default()
    };
    let mut role = Role::start_with(&db, &own.relays, NOV_1, wiring).await;
    let tapped = Arc::clone(&role.tapped);
    role.until("A's request out, B's need list held", || async {
        let held = &tapped.lock().unwrap().held_from;
        [a, b].iter().all(|r| held.iter().any(|(of, _)| of == r))
    })
    .await;
    let of_a = own.asked(0).remove(0);
    role.release(b);
    role.until("2023-11 covered on B", || async {
        lowest(&november(&db, b).await) == Some(NOV_1)
    })
    .await;
    assert!(november(&db, a).await.is_empty(), "A still waits");
    role.release(a);
    role.stop().await;
    let of_b = own.asked(1);
    assert!(of_b[0].is_disjoint(&of_a), "the ids of A come last");
    assert_eq!(of_b.iter().map(BTreeSet::len).sum::<usize>(), 700);
    assert_eq!(own::seen(&db, b, "req").await, hex_ids(&events));
}

// neg::replaced_version_is_no_violation: the property and the source of truth are at its twin,
// `spot::walk_replaced_version_is_no_violation`.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn replaced_version_is_no_violation() {
    Box::pin(super::spot::set_of_the_newest()).await;
}
