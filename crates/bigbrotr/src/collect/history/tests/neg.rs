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
    db.clickhouse_as(&db.reader().await)
        .query(&sql)
        .fetch_one()
        .await
        .unwrap()
}

fn wanted_rows(db: &TempDb, relay: RelayId) -> impl std::future::Future<Output = i64> + '_ {
    pg_count(db, "SELECT count(*) FROM wanted WHERE relay = $1", relay)
}

/// Writes `rows` `wanted` rows of `relay`, each of an id that no relay holds.
async fn want_made_up(db: &TempDb, relay: RelayId, rows: i64) {
    db.postgres()
        .execute(
            "INSERT INTO wanted (id, relay, at) SELECT decode(md5(i::text) || md5((-i)::text), 'hex'), $1, now() \
             FROM generate_series(1, $2::bigint) i",
            &[&i32::try_from(relay.0).unwrap(), &rows],
        )
        .await
        .unwrap();
}

/// The passes of the sweep in `Tapped::pages`, each as (its first step, its last step, the ids it gave the fetch): a
/// page shorter than `SWEEP_PAGE` ends its pass.
fn passes(pages: &[(u64, u64, u64)]) -> Vec<(u64, u64, u64)> {
    let page = u64::try_from(SWEEP_PAGE).unwrap();
    let mut passes: Vec<(u64, u64, u64)> = Vec::new();
    let mut open = true;
    for &(step, rows, given) in pages {
        if open {
            passes.push((step, step, 0));
        }
        let pass = passes.last_mut().unwrap();
        pass.1 = step;
        pass.2 += given;
        open = rows < page;
    }
    passes
}

/// The pages of the sweep by plan step.
fn pages_by_step(pages: &[(u64, u64, u64)]) -> BTreeMap<u64, usize> {
    let mut by_step = BTreeMap::new();
    for (step, _, _) in pages {
        *by_step.entry(*step).or_default() += 1;
    }
    by_step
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

// neg::wanted_above_the_bound (#1783). Property: after a restart with `wanted` above the governor's bound and no open
// NEG session, collect fetches the bodies of those rows by the sweep, `wanted` goes below the bound, and NIP-77
// sessions start again; none starts before. Two NIP-77 replay relays: A holds 30 events of 2023-11, C holds them too and
// announces one made-up id that no `REQ` gets (`Hostile::Advertise`). The first role holds both NEG ends, so it fetches
// nothing, and is killed with 61 rows of A and C on disk; a row of a relay with no actor (written by the test) makes
// 62. The second role closes the open rows `interrupted` and runs with a governor of bound 1 that ticks beside the plan
// and gives the runner its `neg`. Hostile: C announces what it never serves: the sweep asks it 3 times, the third
// failure deletes its row. Restricted: the relay with no actor is asked nothing, and its row stays. Race: the governor
// and the plan steps run on their own clocks: a NEG session opens only at a plan step after the change. Oracles: the
// `neg` changes and the session opens that the tap saw, with their plan steps; the request log of C; `wanted` and
// `sightings` read with SQL of this test; docs/spec/flow.md#neg, docs/spec/collect.md#sweep.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn wanted_above_the_bound() {
    let db = TempDb::new().await;
    let events = synthetic(30);
    let net = bigbrotr_replay::Server::spawn(Config {
        corpus: events.clone(),
        relays: 1,
        rate: Rate::off(),
        hostile: vec![Hostile::Advertise {
            ids: 1,
            serve: false,
        }],
        classes: Vec::new(),
        served_log: None,
    })
    .await
    .unwrap();
    let relays = relays(&db, &net).await;
    let [a, c] = [relays[0].0, relays[1].0];
    let gone = db
        .store()
        .relay_id(&canonical("ws://gone.replay.test").unwrap(), "operator")
        .await
        .unwrap();
    let lone = EventId([7; 32]);
    db.store()
        .want(gone, SystemTime::now(), &[lone])
        .await
        .unwrap();
    let all = || {
        pg_count(
            &db,
            "SELECT count(*) FROM wanted WHERE relay >= $1",
            RelayId(0),
        )
    };

    let mut first = Role::start(&db, &relays, NOV_1).await;
    first.hold_neg_end.send_replace(true);
    let tapped = Arc::clone(&first.tapped);
    first
        .until("both NEG ends held, 62 wanted rows", || async {
            tapped.lock().unwrap().held.len() == 2 && all().await == 62
        })
        .await;
    first.kill().await;
    let made_up: Vec<EventId> = made_up(&tapped, &events).into_iter().collect();
    assert_eq!(made_up.len(), 1);

    let wiring = Wiring {
        wanted_max: Some(1),
        ..Wiring::default()
    };
    let mut second = Role::start_with(&db, &relays, NOV_1, wiring).await;
    let tapped = Arc::clone(&second.tapped);
    let db = &db;
    // The NEG session of 2023-11, not the first `ok` one: the session of the open December window ends `ok` one plan
    // step earlier, before C asks the made-up id again (#2125).
    let november_ok = |relay: RelayId| async move {
        november_neg(db, relay)
            .await
            .is_some_and(|(s, ..)| s == "ok")
    };
    second
        .until(
            "the NEG session of 2023-11 of A and of C ends ok",
            || async { november_ok(a).await && november_ok(c).await },
        )
        .await;
    second.stop().await;

    let (neg, opened) = {
        let t = tapped.lock().unwrap();
        let opened: Vec<u64> = t
            .opened
            .iter()
            .filter(|(r, _)| [a, c].contains(r))
            .map(|(_, step)| *step)
            .collect();
        (t.neg.clone(), opened)
    };
    let Some(&(governor::Neg::MayStart, open_from)) = neg.first() else {
        panic!("no change to may_start: {neg:?}");
    };
    assert!(!opened.is_empty());
    assert!(
        opened.iter().all(|step| *step >= open_from),
        "a NEG session before may_start at step {open_from}: {opened:?}"
    );
    for e in &events {
        let sightings = sightings_of(db, &e.id).await;
        assert!(
            sightings.contains(&(a.0, "req".to_owned()))
                || sightings.contains(&(c.0, "req".to_owned())),
            "{sightings:?}"
        );
    }
    // 3 asks by the sweep, then 3 by the NEG session of C that wanted the id again.
    assert_eq!(times_asked(&net, 1, &made_up[0]), 6);
    assert_eq!(all().await, 1);
    assert_eq!(
        pg_count(db, "SELECT count(*) FROM wanted WHERE relay = $1", gone).await,
        1
    );
    for i in 0..2 {
        assert_eq!(times_asked(&net, i, &lone), 0);
    }
}

// neg::dropped_wanted_keys_leave (#1855). Property: a `wanted` row whose key the writer dropped at its limit leaves
// `wanted`: once no key waits, the sweep asks its body again, and the rows of the body go as the rows of any body go.
// One NIP-77 replay relay A holds 1,200 events of 2023-11; the writer holds at most 200 waiting keys, and its chain
// runs on a clock that gives each epoch transaction one statement of 500 keys. So the epoch of A's 1,200 deletes
// deletes 500, keeps 200 and drops 500, which the next epoch does not delete. Race: the sweep reads `wanted` while 200
// keys wait: it waits for them, so it asks again exactly the 500 bodies of the dropped keys, each once. Restricted: the
// lowered limit and one statement for each transaction. Oracles: the request log of A; `wanted` and `sightings` read
// with SQL of this test; the limit rule of docs/spec/flow.md#wanted-delete (1,200 − 500 − 200 = 500 dropped).
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn dropped_wanted_keys_leave() {
    const EVENTS: usize = 1_200;
    const LIMIT: usize = 200;
    let db = TempDb::new().await;
    let events = synthetic(EVENTS);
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
    let a = relays[0].0;
    let wiring = Wiring {
        wanted_limit: Some(LIMIT),
        ..Wiring::default()
    };
    let mut role = Role::start_with(&db, &relays, NOV_1, wiring).await;
    let keys = role.keys.clone();
    let ids = hex_ids(&events);
    role.until(
        "every body sighted on A, no wanted row of A, no key waiting",
        || async {
            keys.borrow().waiting == 0
                && wanted_rows(&db, a).await == 0
                && sighted(&db, a).await == ids
        },
    )
    .await;
    role.stop().await;
    let mut asked: HashMap<EventId, usize> = HashMap::new();
    for id in asked_by_id(&net, 0).into_iter().flatten() {
        *asked.entry(id).or_default() += 1;
    }
    let twice = asked.values().filter(|n| **n == 2).count();
    assert_eq!(asked.len(), EVENTS);
    assert_eq!(twice, EVENTS - fetch::IDS_PER_REQUEST - LIMIT, "{asked:?}");
    assert!(asked.values().all(|n| *n <= 2));
}

// neg::sweep_reads_at_steps (review of PR #1924, must-fix 2). Property: the sweep reads `wanted` at the plan steps and
// after the reports of its own requests only, at most `SWEEP_READS` pages from one step to the next, also while the
// fetch reports of a NEG session come; and after a pass that asked no id, the next pass starts at least `SWEEP_REST` of
// plan time after its end. A relay with no actor has 600,000 `wanted` rows (75 pages, 5 steps), which every pass
// leaves. A NIP-77 replay relay C announces 2,000 made-up ids that it never serves, so its NEG session sends fetch
// reports that bring no body, and no `wanted` key waits in the writer for them: on such a report the sweep could read.
// The tap holds the reports of C from its need list on, and the test releases them when a pass is at its first step:
// C's fetch runs while that pass has 4 more steps of 2 s. The plan moves 300 s a step, so the rest is 2 steps.
// Hostile: C announces what it never serves; rows that no pass can ask, in every page. Race: the fetch reports of C's
// session during a pass. Restricted: a relay with no actor is asked nothing. Oracles: the `sweep page` events of the
// runner, each with the plan step then; the fetch ends that the tap passed; `wanted` read with SQL of this test;
// docs/spec/collect.md#sweep.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn sweep_reads_at_steps() {
    const LEFT: i64 = 600_000;
    const STEP: u64 = 300;
    let db = TempDb::new().await;
    let net = bigbrotr_replay::Server::spawn(Config {
        corpus: synthetic(10),
        relays: 0,
        rate: Rate::off(),
        hostile: vec![Hostile::Advertise {
            ids: 2_000,
            serve: false,
        }],
        classes: Vec::new(),
        served_log: None,
    })
    .await
    .unwrap();
    let relays = relays(&db, &net).await;
    let c = relays[0].0;
    let gone = db
        .store()
        .relay_id(&canonical("ws://gone.replay.test").unwrap(), "operator")
        .await
        .unwrap();
    want_made_up(&db, gone, LEFT).await;
    let wiring = Wiring {
        step_s: STEP,
        every: Duration::from_secs(2),
        hold_from: vec![(c, Trigger::Need)],
        ..Wiring::default()
    };
    let mut role = Role::start_with(&db, &relays, NOV_1, wiring).await;
    let tapped = Arc::clone(&role.tapped);
    let steps = Arc::clone(&role.steps);
    role.until(
        "the need list of C held, and a pass at its first step",
        || async {
            let t = tapped.lock().unwrap();
            let began = passes(&t.pages).last().map(|p| p.0);
            !t.held_from.is_empty() && began == Some(steps.load(Ordering::SeqCst))
        },
    )
    .await;
    role.release(c);
    role.until("a page of the third pass", || async {
        passes(&tapped.lock().unwrap().pages).len() >= 3
    })
    .await;
    role.stop().await;

    let (pages, fetched) = {
        let t = tapped.lock().unwrap();
        let fetched: Vec<u64> = t
            .fetched
            .iter()
            .filter(|(r, _)| *r == c)
            .map(|(_, step)| *step)
            .collect();
        (t.pages.clone(), fetched)
    };
    let by_step = pages_by_step(&pages);
    assert!(
        by_step.values().all(|n| *n <= SWEEP_READS),
        "more than {SWEEP_READS} pages from one step to the next: {by_step:?}"
    );
    let passes = passes(&pages);
    assert!(
        fetched
            .iter()
            .any(|step| passes.iter().any(|p| (p.0..p.1).contains(step))),
        "no fetch report of C while a pass ran: {passes:?}, {fetched:?}"
    );
    let rest = SWEEP_REST.as_secs().div_ceil(STEP);
    let rested: Vec<_> = passes
        .windows(2)
        .filter(|w| w[0].2 == 0)
        .map(|w| (w[0].1, w[1].0))
        .collect();
    assert!(!rested.is_empty(), "no pass asked nothing: {passes:?}");
    assert!(
        rested.iter().all(|(end, next)| next - end >= rest),
        "a pass less than {rest} steps after a pass that asked nothing: {passes:?}"
    );
    assert_eq!(wanted_rows(&db, gone).await, LEFT);
}

// neg::sweep_waits_for_credit (review of PR #1924, round 2, must-fix 1). Property: while the history credit is 0, the
// sweep reads no page of `wanted` and no request of it reaches a relay; a request that credit 0 stops reads no page and
// counts no attempt; and with the credit back the pass goes on, and each row leaves by the fetch rules. A paged replay
// relay A has 16,500 `wanted` rows of ids that it does not hold, each at 2 failed attempts, so the next failure of an
// id deletes its row: 3 pages, of which a call reads 2 (the open rows of the first are below a page by the id that its
// cut leaves). Restricted: the role starts at credit 0 and stays there for 4 plan steps. Race: the credit comes back
// and the first 2 pages are read; the tap holds the end of the first request, so the pass stands in its middle with
// one request out; the test sets the credit to 0 and releases that end, so the next request meets credit 0 in the
// actor and comes back unsent (`budget`). After 4 more plan steps the credit comes back in the middle of the pass.
// Hostile: every id is one that the relay never serves. The host table runs on the plan clock, so its request
// ceiling does not hold the 33 requests back. Oracles: the `sweep page` events of the runner; the request log of A
// (one request while the credit is 0, the one sent before; at the end each id once); the fetch ends that the tap saw;
// `wanted` and its `attempts` read with SQL of this test; docs/spec/collect.md#sweep, docs/spec/collect.md#scheduler
// ("Budget").
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn sweep_waits_for_credit() {
    const ROWS: i64 = 16_500;
    let db = TempDb::new().await;
    let net = bigbrotr_replay::Server::spawn(Config {
        corpus: synthetic(10),
        relays: 1,
        rate: Rate::off(),
        hostile: Vec::new(),
        classes: vec![ReplayClass::Paged],
        served_log: None,
    })
    .await
    .unwrap();
    let relays = relays(&db, &net).await;
    let a = relays[0].0;
    want_made_up(&db, a, ROWS).await;
    db.postgres()
        .execute("UPDATE wanted SET attempts = 2", &[])
        .await
        .unwrap();
    let first: Vec<u8> = db
        .postgres()
        .query_one("SELECT id FROM wanted ORDER BY id LIMIT 1", &[])
        .await
        .unwrap()
        .get(0);
    let first = EventId(first.try_into().unwrap());
    let wiring = Wiring {
        credit: 0,
        hold_fetched: Some((first, 1)),
        plan_net: true,
        ..Wiring::default()
    };
    let mut role = Role::start_with(&db, &relays, NOV_1, wiring).await;
    let tapped = Arc::clone(&role.tapped);
    let pages = || tapped.lock().unwrap().pages.len();
    let ends = || {
        let t = tapped.lock().unwrap();
        t.fetched.iter().filter(|(r, _)| *r == a).count()
    };
    let steps = Arc::clone(&role.steps);
    let after = |n: u64| {
        let (steps, from) = (Arc::clone(&steps), steps.load(Ordering::SeqCst));
        move || {
            let steps = Arc::clone(&steps);
            async move { steps.load(Ordering::SeqCst) >= from + n }
        }
    };
    role.until("4 plan steps at credit 0 from the start", after(4))
        .await;
    assert_eq!(pages(), 0);
    assert!(asked_by_id(&net, 0).is_empty());

    role.credit.set(CREDIT);
    role.until("the end of the first request held", || async {
        !tapped.lock().unwrap().held_fetched.is_empty()
    })
    .await;
    assert_eq!((pages(), ends()), (2, 1));
    role.credit.set(0);
    role.release(a);
    role.until("the request that credit 0 stops", || async { ends() == 2 })
        .await;
    role.until("4 plan steps at credit 0 in the pass", after(4))
        .await;
    assert_eq!((pages(), ends()), (2, 2), "a page or a request at credit 0");
    assert_eq!(asked_by_id(&net, 0).len(), 1);
    // The third failure of the ids of the first request deleted their rows; the unsent request counted nothing.
    let left = ROWS - i64::try_from(fetch::IDS_PER_REQUEST).unwrap();
    assert_eq!(wanted_rows(&db, a).await, left);
    let counted = pg_count(
        &db,
        "SELECT count(*) FROM wanted WHERE relay = $1 AND attempts <> 2",
        a,
    );
    assert_eq!(counted.await, 0);

    role.credit.set(CREDIT);
    role.until("no wanted row of A", || async {
        wanted_rows(&db, a).await == 0
    })
    .await;
    role.stop().await;
    let mut asked: HashMap<EventId, usize> = HashMap::new();
    for id in asked_by_id(&net, 0).into_iter().flatten() {
        *asked.entry(id).or_default() += 1;
    }
    assert_eq!(asked.len(), usize::try_from(ROWS).unwrap());
    assert!(asked.values().all(|n| *n == 1));
}

// neg::sweep_rests_after_unsent (review of PR #1924, round 2, must-fix 1). Property: a request of the sweep that does
// not go out reads no page and does not count as asked: the pass goes on at the next plan step, and a pass of which no
// id went out is followed by the next one `SWEEP_REST` of plan time or more after its end. Hostile: every row of the
// table is one whose request comes back unsent: 20,000 `wanted` rows (3 pages, of which a call reads 2) of a relay
// with an actor whose name does not resolve, so each request of it ends at the dial. Restricted: the relay takes no
// request. Race: the end of an unsent request comes between two plan steps: the tap holds the first one, so the pass
// stands at 2 pages, and the test reads the plan step before it releases that end: the third page must come at a later
// step. The credit is above 0, so only the end of the request can stop the reads. The plan moves 300 s a step, so the
// rest is 2 steps. Oracles: the `sweep page` events of the runner, each with the plan step then; the held end of the
// request; the request log of the replay relay; `wanted` and its `attempts` read with SQL of this test;
// docs/spec/collect.md#sweep.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn sweep_rests_after_unsent() {
    const ROWS: i64 = 20_000;
    const STEP: u64 = 300;
    let db = TempDb::new().await;
    let net = bigbrotr_replay::Server::spawn(Config {
        corpus: synthetic(10),
        relays: 1,
        rate: Rate::off(),
        hostile: Vec::new(),
        classes: vec![ReplayClass::Paged],
        served_log: None,
    })
    .await
    .unwrap();
    let relays = relays(&db, &net).await;
    let down = relays[0].0;
    want_made_up(&db, down, ROWS).await;
    let wiring = Wiring {
        step_s: STEP,
        down: BTreeSet::from([relays[0].1.host().to_owned()]),
        hold_from: vec![(down, Trigger::Fetched)],
        ..Wiring::default()
    };
    let mut role = Role::start_with(&db, &relays, NOV_1, wiring).await;
    let tapped = Arc::clone(&role.tapped);
    role.until("the end of the first request held", || async {
        !tapped.lock().unwrap().held_from.is_empty()
    })
    .await;
    {
        let t = tapped.lock().unwrap();
        assert_eq!(t.pages.len(), 2);
        // The held ends as (missed, unsent, refused, budget): one request, none of its ids sent, by no refusal and
        // not by the credit.
        let ends: Vec<(usize, usize, bool, bool)> = t
            .held_from
            .iter()
            .filter_map(|(_, r)| match r {
                Report::Fetched {
                    missed,
                    unsent,
                    refused,
                    budget,
                    ..
                } => Some((missed.len(), unsent.len(), *refused, *budget)),
                _ => None,
            })
            .collect();
        assert_eq!(ends, [(0, fetch::IDS_PER_REQUEST, false, false)]);
    }
    let released_at = role.steps();
    role.release(down);
    role.until("a page of the fourth pass", || async {
        passes(&tapped.lock().unwrap().pages).len() >= 4
    })
    .await;
    role.stop().await;

    let pages = tapped.lock().unwrap().pages.clone();
    assert!(
        pages[2].0 > released_at,
        "a page at the end of a request that did not go out, in step {released_at}: {pages:?}"
    );
    let by_step = pages_by_step(&pages);
    assert!(
        by_step.values().all(|n| *n <= 2),
        "more pages in a step than fill the open rows: {by_step:?}"
    );
    let passes = passes(&pages);
    assert!(passes.iter().all(|p| p.2 > 0), "{passes:?}");
    let rest = SWEEP_REST.as_secs().div_ceil(STEP);
    assert!(
        passes.windows(2).all(|w| w[1].0 - w[0].1 >= rest),
        "a pass less than {rest} steps after a pass of which no id went out: {passes:?}"
    );
    assert!(asked_by_id(&net, 0).is_empty());
    assert_eq!(wanted_rows(&db, down).await, ROWS);
    let counted = pg_count(
        &db,
        "SELECT count(*) FROM wanted WHERE relay = $1 AND attempts > 0",
        down,
    );
    assert_eq!(counted.await, 0);
}

/// The `bb_bigbrotr_admitted_total` count of `result`.
fn verdicts(role: &Role, result: &str) -> u64 {
    role.verdicts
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

// neg::forged_body_counted (#2046, the record review of `verification` on #612). Property: the rejects of a NIP-77 body
// fetch reach each counter of docs/spec/collect.md#verification ("Where counters go") once. One NIP-77 replay relay F
// in `Hostile::ForgedCopy` holds one event E of 2023-11, so its `neg` session of 2023-11 wants E and asks F for it; F
// sends E, then E with another, invalid signature. Hostile: the forged copy of an asked id. Oracles: `bad_sig` 1 in
// `bb_bigbrotr_admitted_total`, in F's `invalid` of the day (the board of the stage) and in the `rejected` of F's `neg`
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
    assert_eq!(verdicts(&role, "bad_sig"), 1);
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

// neg::forged_sweep_counted (#2046). Property: the rejects of a request of the sweep reach the metric and the day of
// the relay that served them, and no session row (the sweep has none); a forged body is no body, so the `wanted` rows
// of its id stay until a valid body comes, then go after its sightings. Event E of 2023-10, below `since`, so no NEG
// session wants it, has a `wanted` row on two NIP-77 replay relays: G holds only E with a false signature, F plays
// `Hostile::ForgedCopy` and holds E. The sweep asks G first (the lower relay id, no bytes served on the plan's clock),
// then F; the tap holds F's reports from its copy of E. Hostile: G serves a forged body of an asked id, F a forged
// copy after the valid one. Race: the test reads the record while F's body is on its way. Oracles: the metric, the
// board of the stage, `wanted`, `events`, `sightings` and `sessions FINAL` read with SQL of this test;
// docs/spec/collect.md#sweep, #verification ("Where counters go"); the mode text of `Hostile::ForgedCopy`.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn forged_sweep_counted() {
    let db = TempDb::new().await;
    let e = synthetic_at(1, OCT_15).remove(0);
    let mut forged = e.clone();
    forged.sig[0] ^= 1;
    let net = bigbrotr_replay::Server::spawn(Config {
        corpus: Vec::new(),
        relays: 1,
        rate: Rate::off(),
        hostile: vec![Hostile::ForgedCopy],
        classes: Vec::new(),
        served_log: None,
    })
    .await
    .unwrap();
    net.publish(0, forged);
    net.publish(1, e.clone());
    let relays = relays(&db, &net).await;
    let (g, f) = (relays[0].0, relays[1].0);
    assert!(g < f, "the fetch asks G first only when its id is lower");
    for relay in [g, f] {
        db.store()
            .want(relay, SystemTime::now(), &[e.id])
            .await
            .unwrap();
    }
    let rows = || async { (wanted_rows(&db, g).await, wanted_rows(&db, f).await) };
    let wiring = Wiring {
        hold_from: vec![(f, Trigger::Copy(e.id))],
        ..Wiring::default()
    };
    let before = crate::date::now_ms();
    let mut role = Role::start_with(&db, &relays, NOV_1, wiring).await;
    let tapped = Arc::clone(&role.tapped);
    role.until("F's copy of E held", || async {
        !tapped.lock().unwrap().held_from.is_empty()
    })
    .await;
    // G's answer came before F was asked: its count is in, and both rows stay.
    assert_eq!(
        (times_asked(&net, 0, &e.id), times_asked(&net, 1, &e.id)),
        (1, 1)
    );
    assert_eq!(verdicts(&role, "bad_sig"), 1);
    assert_eq!(
        role.board.invalid_between(before, crate::date::now_ms()),
        HashMap::from([(g, BTreeMap::from([("bad_sig".to_owned(), 1)]))])
    );
    assert_eq!(rows().await, (1, 1));
    assert!(sightings_of(&db, &e.id).await.is_empty());

    role.release(f);
    role.until("E's rows gone after its sightings", || async {
        rows().await == (0, 0) && sightings_of(&db, &e.id).await.len() == 2
    })
    .await;
    let after = crate::date::now_ms();
    assert_eq!(verdicts(&role, "bad_sig"), 2);
    let one = BTreeMap::from([("bad_sig".to_owned(), 1)]);
    assert_eq!(
        role.board.invalid_between(before, after),
        HashMap::from([(g, one.clone()), (f, one)])
    );
    role.stop().await;

    assert_eq!(
        sightings_of(&db, &e.id).await,
        BTreeSet::from([(f.0, "req".to_owned()), (g.0, "neg".to_owned())])
    );
    assert_eq!(body_sigs(&db, &e.id).await, [hex::encode(e.sig)]);
    for relay in [g, f] {
        assert!(rejected_by_method(&db, relay).await.is_empty());
    }
    assert_eq!(
        (times_asked(&net, 0, &e.id), times_asked(&net, 1, &e.id)),
        (1, 1)
    );
}
