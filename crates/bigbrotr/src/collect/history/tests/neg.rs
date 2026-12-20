//! The unserved ids of NIP-77 sessions through the role (docs/spec/collect.md#nip77, "Unserved ids"; issue #1452): in
//! every order of a body and the third failure of its id, on every relay that announced it, each need id of an `ok`
//! `neg` session has a sighting on its relay or counts in its `missing` and `unserved`. The announcers are replay
//! relays that serve nothing by id (`Hostile::AdvertisePopular`); a body comes only on the live socket of a relay
//! whose NIP-77 set leaves the ids of the test out (`Hostile::HideFromSet`), when the test publishes it there.

use bigbrotr_core::Kind;
use bigbrotr_replay::fixtures::{self, SYNTHETIC_BASE};
use bigbrotr_store::migrations::Target;

use super::*;

/// One signed event of 2023-11 for each kind of `kinds`, each with an id that starts with an even byte, so
/// `Hostile::HideFromSet` leaves it out of its NIP-77 set (the rule of that mode); one of kind 1059 has a `p` tag, as a
/// gift wrap has. The same kinds give the same events.
fn hidden(kinds: &[u16]) -> Vec<Event> {
    let keys = fixtures::keys();
    let to = hex::encode(keys[1].x_only_public_key().0.to_byte_array());
    let mut out = Vec::new();
    let mut n = 0u64;
    for (i, &kind) in kinds.iter().enumerate() {
        let tags = if kind == 1059 {
            vec![vec!["p".to_owned(), to.clone()]]
        } else {
            Vec::new()
        };
        loop {
            n += 1;
            let e = fixtures::signed(
                &keys[i % keys.len()],
                SYNTHETIC_BASE + n,
                Kind(kind),
                tags.clone(),
                format!("unserved {n}"),
            );
            if e.id.0[0].is_multiple_of(2) {
                out.push(e);
                break;
            }
        }
    }
    out
}

/// A replay server whose first `announcers` relays announce `corpus` and serve none of it by id, and whose last relay
/// holds it out of its NIP-77 set and serves on its live socket what the test publishes; the relays with their ids.
async fn announcers_and_source(
    db: &TempDb,
    corpus: Vec<Event>,
    announcers: usize,
) -> (bigbrotr_replay::Handle, Vec<(RelayId, RelayUrl)>) {
    let mut hostile = vec![Hostile::AdvertisePopular; announcers];
    hostile.push(Hostile::HideFromSet { broad_req: false });
    let net = bigbrotr_replay::Server::spawn(Config {
        corpus,
        relays: 0,
        rate: Rate::off(),
        hostile,
        classes: Vec::new(),
        served_log: None,
    })
    .await
    .unwrap();
    let relays = relays(db, &net).await;
    (net, relays)
}

/// The answer of `bb.presence` for `id` on the relay of `url` now, read as `reader`. The relay map that the view
/// reads loads as the user `canon_loader`, which reads the map of this test's database.
async fn presence(db: &TempDb, url: &RelayUrl, id: &EventId) -> String {
    let ch = db.clickhouse();
    for sql in [
        "CREATE USER IF NOT EXISTS canon_loader IDENTIFIED WITH no_password HOST IP '127.0.0.1', IP '::1'".to_owned(),
        format!("GRANT SELECT ON {}.relay_canon TO canon_loader", db.name()),
        format!("SYSTEM RELOAD DICTIONARY {}.canon", db.name()),
    ] {
        ch.query_raw(&sql).execute().await.unwrap();
    }
    let at = UNIX_EPOCH.elapsed().unwrap().as_millis();
    let sql = Target {
        database: db.name().to_owned(),
        reads_threads: 1,
    }
    .statement(&format!(
        "SELECT presence FROM bb.presence(relay_url = '{}', id = '{}', at = {at})",
        url.as_str(),
        hex::encode(id.0)
    ));
    db.clickhouse_as("reader")
        .query(&sql)
        .fetch_one()
        .await
        .unwrap()
}

fn wanted_rows(db: &TempDb, relay: RelayId) -> impl std::future::Future<Output = i64> + '_ {
    pg_count(db, "SELECT count(*) FROM wanted WHERE relay = $1", relay)
}

// neg::unserved_race_end_to_end. Property: a body that comes on another relay while the third failure of its id waits,
// and whose epoch commits after that failure, finds no announcer: the announcer has no sighting of the id, its `ok` row
// counts it in `missing` and `unserved`, and `bb.presence` does not call the id absent there. R announces E and serves
// nothing by id; D holds E out of its NIP-77 set. The tap holds the end of the third body request (its `EOSE` came
// without E; the request log shows the request went out); then E comes on D's live socket, and the tap holds D's
// reports from that copy on. With the acks held, the test gives the stage the end of the request, waits until the
// third failure deleted R's row, then gives it D's copy and lets the epochs commit. Hostile: R announces what it never
// serves. Race: the body is on the wire while the failure waits; the failure is first in the record. Oracles: the
// request log of R, `wanted`, `sightings`, `sessions FINAL` and `bb.presence`, read with SQL of this test; the rule of
// docs/spec/collect.md#nip77, "Unserved ids".
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn unserved_race_end_to_end() {
    let db = TempDb::new().await;
    let e = hidden(&[1]).remove(0);
    let (net, relays) = announcers_and_source(&db, vec![e.clone()], 1).await;
    let (r, d) = (relays[0].0, relays[1].0);
    let wiring = Wiring {
        hold_fetched: Some((e.id, 3)),
        hold_from: vec![(d, Trigger::Copy(e.id))],
        ..Wiring::default()
    };
    let mut role = Role::start_with(&db, &relays, NOV_1, wiring).await;
    let tapped = Arc::clone(&role.tapped);
    role.until("the end of the third body request held", || async {
        !tapped.lock().unwrap().held_fetched.is_empty()
    })
    .await;
    assert_eq!(times_asked(&net, 0, &e.id), 3);

    role.hold_chain.send_replace(true);
    net.publish(1, e.clone());
    role.until("D's copy of E held", || async {
        tapped
            .lock()
            .unwrap()
            .held_from
            .iter()
            .any(|(of, r)| *of == d && matches!(r, Report::Copy { .. }))
    })
    .await;
    role.release(r);
    role.until("the third failure deleted R's row", || async {
        wanted_rows(&db, r).await == 0
    })
    .await;
    role.release(d);
    role.hold_chain.send_replace(false);
    role.until("R's final row of 2023-11 and D's sighting of E", || async {
        november_neg(&db, r).await.is_some() && !sightings_of(&db, &e.id).await.is_empty()
    })
    .await;
    let presence = presence(&db, &relays[0].1, &e.id).await;
    role.stop().await;
    assert_eq!(
        november_neg(&db, r).await.unwrap(),
        ("ok".to_owned(), 0, 1, hex::encode(e.id.0))
    );
    assert_eq!(
        sightings_of(&db, &e.id).await,
        BTreeSet::from([(d.0, "live".to_owned())]),
        "E's epoch has no announcer"
    );
    assert_ne!(presence, "absent");
    assert_eq!(times_asked(&net, 0, &e.id), 3);
}

// neg::unserved_reverse_order. Property: a body that comes on another relay while its id waits on its third body
// request gives the announcer its `neg` sighting and deletes its row (docs/spec/collect.md#nip77, "When a body
// arrives"), so the `EOSE` of the third request that comes after counts nothing: the announcer's `ok` row has
// `missing` 0, and `bb.presence` calls the id announced there. The relays of `unserved_race_end_to_end`; the tap holds
// the end of the third body request, the test publishes E on D, waits until R's `neg` sighting of E is acknowledged,
// then gives the stage that end. Race: the body first, the third failure after. Oracles: the request log of R,
// `wanted`, `sightings`, `sessions FINAL` and `bb.presence`, read with SQL of this test; the rule of
// docs/spec/collect.md#nip77.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn unserved_reverse_order() {
    let db = TempDb::new().await;
    let e = hidden(&[1]).remove(0);
    let (net, relays) = announcers_and_source(&db, vec![e.clone()], 1).await;
    let (r, d) = (relays[0].0, relays[1].0);
    let wiring = Wiring {
        hold_fetched: Some((e.id, 3)),
        ..Wiring::default()
    };
    let mut role = Role::start_with(&db, &relays, NOV_1, wiring).await;
    let tapped = Arc::clone(&role.tapped);
    role.until("the end of the third body request held", || async {
        !tapped.lock().unwrap().held_fetched.is_empty()
    })
    .await;
    assert_eq!(times_asked(&net, 0, &e.id), 3);

    net.publish(1, e.clone());
    role.until(
        "R's neg sighting of E acknowledged, its row gone",
        || async {
            sightings_of(&db, &e.id)
                .await
                .contains(&(r.0, "neg".to_owned()))
                && wanted_rows(&db, r).await == 0
        },
    )
    .await;
    role.release(r);
    role.until("R's final row of 2023-11", || async {
        november_neg(&db, r).await.is_some()
    })
    .await;
    let presence = presence(&db, &relays[0].1, &e.id).await;
    role.stop().await;
    assert_eq!(
        november_neg(&db, r).await.unwrap(),
        ("ok".to_owned(), 0, 0, String::new())
    );
    assert_eq!(
        sightings_of(&db, &e.id).await,
        BTreeSet::from([(r.0, "neg".to_owned()), (d.0, "live".to_owned())])
    );
    assert_eq!(presence, "announced");
    assert_eq!(times_asked(&net, 0, &e.id), 3);
}

// neg::unserved_kept_row. Property: a wanted row outlives the session that wrote it with its failed attempts, and the
// session that holds the id when its third attempt fails counts it: R's first session of 2023-11 ends `interrupted`
// with E at 2 failed attempts, and R's next session, of a new run, asks E once more and ends `ok` with E in `unserved`.
// R announces E and serves nothing by id. The tap holds the end of the third body request of the first run, which
// then stops: the request went out, its failure is never counted. Oracles: the request log of R, the `wanted` rows
// and `sessions FINAL`, read with SQL of this test; docs/spec/collect.md#nip77 ("a session holds every need id without
// a body, also one whose wanted row an earlier session left").
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn unserved_kept_row() {
    let db = TempDb::new().await;
    let e = hidden(&[1]).remove(0);
    let (net, relays) = announcers_and_source(&db, vec![e.clone()], 1).await;
    let r = relays[0].0;
    let wiring = Wiring {
        hold_fetched: Some((e.id, 3)),
        ..Wiring::default()
    };
    let mut role = Role::start_with(&db, &relays, NOV_1, wiring).await;
    let tapped = Arc::clone(&role.tapped);
    role.until("the end of the third body request held", || async {
        !tapped.lock().unwrap().held_fetched.is_empty()
    })
    .await;
    role.stop().await;
    assert_eq!(times_asked(&net, 0, &e.id), 3);
    assert_eq!(attempts(&db, r).await, [2]);
    assert_eq!(november_neg(&db, r).await, None);

    let mut role = Role::start(&db, &relays, NOV_1).await;
    role.until("R's final row of 2023-11 in the second run", || async {
        november_neg(&db, r).await.is_some()
    })
    .await;
    role.stop().await;
    assert_eq!(
        november_neg(&db, r).await.unwrap(),
        ("ok".to_owned(), 0, 1, hex::encode(e.id.0))
    );
    assert_eq!(times_asked(&net, 0, &e.id), 4);
    assert!(attempts(&db, r).await.is_empty());
    let rows = neg_rows(&db, r).await;
    assert_eq!(
        rows.iter().filter(|(s, ..)| s == "interrupted").count(),
        1,
        "the session of the first run: {rows:?}"
    );
}

/// A seed for the order of a test, from the clock: the failure message names it, so the order can be run again.
fn seed() -> u64 {
    let n = UNIX_EPOCH.elapsed().unwrap().as_nanos();
    u64::try_from(n % u128::from(u64::MAX)).unwrap()
}

/// The next draw of `state` (splitmix64).
fn draw(state: &mut u64) -> u64 {
    *state = state.wrapping_add(0x9e37_79b9_7f4a_7c15);
    let mut z = *state;
    z = (z ^ (z >> 30)).wrapping_mul(0xbf58_476d_1ce4_e5b9);
    z = (z ^ (z >> 27)).wrapping_mul(0x94d0_49bb_1331_11eb);
    z ^ (z >> 31)
}

/// One `ok` `neg` row of `sessions FINAL`: session, relay, `missing`, `unserved` in hex.
type OkNeg = (u64, u32, u64, BTreeSet<String>);

async fn ok_neg_rows(db: &TempDb) -> Vec<OkNeg> {
    let rows: Vec<(u64, u32, u64, String)> = db
        .clickhouse()
        .query(
            "SELECT id, relay, missing, arrayStringConcat(arrayMap(x -> lower(hex(x)), unserved), ',') \
             FROM sessions FINAL WHERE method = 'neg' AND status = 'ok' ORDER BY id",
        )
        .fetch_all()
        .await
        .unwrap();
    rows.into_iter()
        .map(|(s, r, m, u)| {
            (
                s,
                r,
                m,
                u.split(',')
                    .filter(|x| !x.is_empty())
                    .map(str::to_owned)
                    .collect(),
            )
        })
        .collect()
}

// neg::need_ids_sighted_or_counted. Property, hostile and restricted: for every `ok` `neg` row of `sessions FINAL`
// each need id of its session has a sighting on its relay or is in `unserved`, and `missing` is at least the need ids
// without one; an id that no relay serves counts in the rows of both its announcers, also in the row of a session
// whose actor still reconciled when the id failed. Three NIP-77 replay relays: H and A announce the same 6 ids of
// 2023-11 (5 of them, one of kind 1059, published later; F never) and serve none by id; B holds them out of its NIP-77
// set. The tap holds the ends of both NEG sessions; the 5 bodies come on B's live socket in an order drawn from a
// seed: some while both sessions wait, some while the first body request of H's session is held, the rest after H's
// session ended. A's session end stays held until then, so F and the late ids fail while its actor has ended and its
// runner holds nothing of it in the fetch. As the user `collect`. Oracles: the need lists that the tap saw,
// `sightings` and `sessions FINAL`, read with SQL of this test; the rule of docs/spec/collect.md#nip77.
//
// Not here: a relay that answers the by-id requests with `CLOSED auth-required:`; the replay server has no such mode,
// and the actor reports that answer as an `EOSE` without the ids (`missed`), so the role sees the same report.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn need_ids_sighted_or_counted() {
    let db = TempDb::new().await;
    let corpus = hidden(&[1, 1059, 7, 1, 6, 1]);
    let (xs, f) = (corpus[..5].to_vec(), corpus[5].clone());
    let (net, relays) = announcers_and_source(&db, corpus.clone(), 2).await;
    let (h, a, b) = (relays[0].0, relays[1].0, relays[2].0);
    let wiring = Wiring {
        hold_fetched: Some((f.id, 1)),
        ..Wiring::default()
    };
    let mut role = Role::start_with(&db, &relays, NOV_1, wiring).await;
    role.hold_neg_end.send_replace(true);
    let tapped = Arc::clone(&role.tapped);
    role.until(
        "6 wanted rows of H and of A, both NEG ends held",
        || async {
            let held: BTreeSet<RelayId> = tapped
                .lock()
                .unwrap()
                .held
                .iter()
                .map(|e| e.relay)
                .collect();
            wanted_rows(&db, h).await == 6
                && wanted_rows(&db, a).await == 6
                && held == BTreeSet::from([h, a])
        },
    )
    .await;

    // The order of the bodies: each phase gets one at least, the rest a phase each by the seed.
    let seed = seed();
    let mut state = seed;
    let mut order = xs.clone();
    for i in (1..order.len()).rev() {
        let j = usize::try_from(draw(&mut state) % u64::try_from(i + 1).unwrap()).unwrap();
        order.swap(i, j);
    }
    let mut phases: [Vec<Event>; 3] = Default::default();
    for (i, x) in order.into_iter().enumerate() {
        let p = if i < 3 {
            i
        } else {
            usize::try_from(draw(&mut state) % 3).unwrap()
        };
        phases[p].push(x);
    }
    let announced_by_both = |x: &Event| {
        let db = &db;
        let id = x.id;
        async move {
            let s = sightings_of(db, &id).await;
            s.contains(&(h.0, "neg".to_owned())) && s.contains(&(a.0, "neg".to_owned()))
        }
    };

    for x in &phases[0] {
        net.publish(2, x.clone());
    }
    role.until("the neg sightings of the first bodies", || async {
        for x in &phases[0] {
            if !announced_by_both(x).await {
                return false;
            }
        }
        true
    })
    .await;
    role.release(h);
    role.until("the end of H's first body request held", || async {
        !tapped.lock().unwrap().held_fetched.is_empty()
    })
    .await;
    for x in &phases[1] {
        net.publish(2, x.clone());
    }
    role.until("the neg sightings of the second bodies", || async {
        for x in &phases[1] {
            if !announced_by_both(x).await {
                return false;
            }
        }
        true
    })
    .await;
    role.release(h);
    role.until("H's final row of 2023-11", || async {
        november_neg(&db, h).await.is_some()
    })
    .await;
    for x in &phases[2] {
        net.publish(2, x.clone());
    }
    role.until("B's sightings of the last bodies", || async {
        for x in &phases[2] {
            if !sightings_of(&db, &x.id)
                .await
                .contains(&(b.0, "live".to_owned()))
            {
                return false;
            }
        }
        true
    })
    .await;
    role.release(a);
    role.until("A's final row of 2023-11", || async {
        november_neg(&db, a).await.is_some()
    })
    .await;
    role.stop().await;

    let need: HashMap<SessionId, Vec<EventId>> = tapped.lock().unwrap().need.clone();
    let rows = ok_neg_rows(&db).await;
    let mut checked = BTreeSet::new();
    for (session, relay, missing, unserved) in &rows {
        let Some(ids) = need.get(&SessionId(*session)) else {
            continue;
        };
        let mut without = 0;
        for id in ids {
            let on_relay = sightings_of(&db, id).await.iter().any(|(r, _)| r == relay);
            if !on_relay {
                without += 1;
                assert!(
                    unserved.contains(&hex::encode(id.0)),
                    "seed {seed}: need id {} of session {session} on relay {relay}: no sighting, not unserved",
                    hex::encode(id.0)
                );
            }
        }
        assert!(
            *missing >= without,
            "seed {seed}: session {session}: missing {missing} < {without}"
        );
        checked.insert(*relay);
    }
    assert_eq!(checked, BTreeSet::from([h.0, a.0]), "seed {seed}: {rows:?}");
    // Exactly: F and the bodies of the last phase count in both rows; every earlier body is announced by both.
    let late: BTreeSet<String> = phases[2]
        .iter()
        .map(|x| hex::encode(x.id.0))
        .chain([hex::encode(f.id.0)])
        .collect();
    for relay in [h, a] {
        let (status, found, missing, unserved) = november_neg(&db, relay).await.unwrap();
        let unserved: BTreeSet<String> = unserved.split(',').map(str::to_owned).collect();
        assert_eq!(
            (status.as_str(), found, missing, &unserved),
            ("ok", 0, u64::try_from(late.len()).unwrap(), &late),
            "seed {seed}: relay {}",
            relay.0
        );
    }
    for x in phases[0].iter().chain(&phases[1]) {
        assert!(announced_by_both(x).await, "seed {seed}");
    }
    assert!(sightings_of(&db, &f.id).await.is_empty(), "seed {seed}");
}
