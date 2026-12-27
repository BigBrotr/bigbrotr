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
pub(super) fn hidden(kinds: &[u16]) -> Vec<Event> {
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

/// A replay server whose first relays announce `corpus` and serve none of it by id, each by its mode of `announcers`
/// (`AdvertisePopular`, which holds none of it, or `AuthIds`, which refuses each request by id), and whose last relay
/// holds it out of its NIP-77 set and serves on its live socket what the test publishes; the relays with their ids.
pub(super) async fn announcers_and_source(
    db: &TempDb,
    corpus: Vec<Event>,
    announcers: &[Hostile],
) -> (bigbrotr_replay::Handle, Vec<(RelayId, RelayUrl)>) {
    let mut hostile = announcers.to_vec();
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

/// Waits until the NEG session of 2023-11 of the source relay `source` (`Hostile::HideFromSet`) is over, before the
/// test publishes an event of that month there. A session that starts when the live copy is in the record has the event
/// in its local set and does not find it in the relay's, so its have sample asks it by id and gets a `req` copy of
/// `source` (docs/spec/collect.md#spot-checks).
pub(super) async fn source_reconciled(role: &mut Role, db: &TempDb, source: RelayId) {
    role.until("the final row of 2023-11 of the source relay", || async {
        november_neg(db, source).await.is_some()
    })
    .await;
}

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

pub(super) fn wanted_rows(
    db: &TempDb,
    relay: RelayId,
) -> impl std::future::Future<Output = i64> + '_ {
    pg_count(db, "SELECT count(*) FROM wanted WHERE relay = $1", relay)
}

/// A relay of the registry that no server runs.
pub(super) async fn lone(db: &TempDb) -> (RelayId, RelayUrl) {
    let url = canonical("ws://lone.replay.test").unwrap();
    (db.store().relay_id(&url, "operator").await.unwrap(), url)
}

/// Writes `rows` `wanted` rows of `relay`, each of an id that no relay holds.
pub(super) async fn want_made_up(db: &TempDb, relay: RelayId, rows: i64) {
    db.postgres()
        .execute(
            "INSERT INTO wanted (id, relay, at) SELECT decode(md5(i::text) || md5((-i)::text), 'hex'), $1, now() \
             FROM generate_series(1, $2::bigint) i",
            &[&i32::try_from(relay.0).unwrap(), &rows],
        )
        .await
        .unwrap();
}

/// Two history sockets: the sweep serves one relay at a time.
pub(super) const ONE_TURN: Sockets = Sockets {
    live: 1_000,
    history: 2,
};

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
    let (net, relays) =
        announcers_and_source(&db, vec![e.clone()], &[Hostile::AdvertisePopular]).await;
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
    source_reconciled(&mut role, &db, d).await;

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

// neg::failed_delete_races. Property: the delete of the `wanted` rows of a NEG session that failed a check takes no
// row and no sighting of the next session of the same relay: that session wants the same ids, keeps its rows, gets its
// `neg` sighting of the id whose body comes on another relay only at its end, fetches each other body from its relay,
// and ends `ok` with `missing` 0. The failed sessions get no `neg` sighting. R and V hold 3 events of 2023-11, none in
// the record; Q holds them out of its NIP-77 set and serves on its live socket what the test publishes. The tap gives
// the stage the first NEG end of R as `inconsistent` and the first two of V as `violation`. The clock of the plan then
// moves on by 20 min, past the wait of both, 15 min ± 20%; the second wait of V, 30 min ± 20%, at 1 s of plan time a
// step, outlasts the test. Race, each step set by a fact (#1886; the order of the review of #1897, round 2): the
// chain is held from the start; R's second session wants the same 3 ids and the tap holds its end, which the actor
// sends after the stage wrote its rows and answered its samples; the chain goes on, and the final rows of the failed
// sessions are in the record; then the first event is published on Q, and Q's sighting of it is in the record, which
// an epoch after the one of those final rows holds, so every item of the failed sessions has committed; then the tap
// gives the stage the held end, after the copy of Q, as the stage takes its reports one at a time. Hostile: the failed
// checks of R and V. Oracles: `wanted`, `sightings` and `sessions FINAL`, read with SQL of this test; the request log
// of R; docs/spec/collect.md#nip77 ("Unserved ids": an id counts in `missing` only after it failed 3 times; "When a
// body arrives"; "Announced is not served") and #spot-checks ("What a failed check does").
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn failed_delete_races() {
    let db = TempDb::new().await;
    let events = hidden(&[1, 1, 1]);
    let net = bigbrotr_replay::Server::spawn(Config {
        corpus: events.clone(),
        relays: 2,
        rate: Rate::off(),
        hostile: vec![Hostile::HideFromSet { broad_req: false }],
        classes: Vec::new(),
        served_log: None,
    })
    .await
    .unwrap();
    let relays = relays(&db, &net).await;
    let (r, v, q) = (relays[0].0, relays[1].0, relays[2].0);
    let wiring = Wiring {
        step_s: 1,
        fail_first: vec![
            (r, Status::Inconsistent),
            (v, Status::Violation),
            (v, Status::Violation),
        ],
        ..Wiring::default()
    };
    let mut role = Role::start_with(&db, &relays, NOV_1, wiring).await;
    role.hold_chain.send_replace(true);
    role.hold_neg_end.send_replace(true);
    let tapped = Arc::clone(&role.tapped);
    let failed = |t: &Tapped| t.ended.iter().filter(|e| e.1 != Status::Ok).count();
    role.until("the first failed ends of R and V", || async {
        failed(&tapped.lock().unwrap()) == 2
    })
    .await;
    role.skip(20 * 60);
    role.until("V's second failed end, R's second end held", || async {
        let t = tapped.lock().unwrap();
        failed(&t) == 3 && t.need.len() == 4 && t.held.len() == 1
    })
    .await;
    let ids: BTreeSet<EventId> = events.iter().map(|e| e.id).collect();
    for need in tapped.lock().unwrap().need.values() {
        assert_eq!(need.iter().copied().collect::<BTreeSet<_>>(), ids);
    }
    assert_eq!(wanted_rows(&db, r).await, 3);
    role.hold_chain.send_replace(false);
    role.until("the final rows of the failed sessions", || async {
        let failed = |rows: Vec<(String, u64, u64)>, status, n| {
            rows.iter().filter(|(s, ..)| s == status).count() == n
        };
        failed(neg_rows(&db, r).await, "inconsistent", 1)
            && failed(neg_rows(&db, v).await, "violation", 2)
    })
    .await;
    source_reconciled(&mut role, &db, q).await;
    net.publish(2, events[0].clone());
    role.until("Q's copy written", || async {
        sightings_of(&db, &events[0].id)
            .await
            .contains(&(q.0, "live".to_owned()))
    })
    .await;
    assert_eq!(
        wanted_rows(&db, r).await,
        3,
        "the delete of R's failed session took no row of its next session"
    );
    assert_eq!(wanted_rows(&db, v).await, 0);
    assert_eq!(
        sightings_of(&db, &events[0].id).await,
        BTreeSet::from([(q.0, "live".to_owned())]),
        "R's sighting waits for the end of its second session"
    );
    role.release(r);
    role.until("R's final row of 2023-11", || async {
        november_neg(&db, r).await.is_some()
    })
    .await;
    role.stop().await;

    let (status, _, missing, unserved) = november_neg(&db, r).await.unwrap();
    assert_eq!((status.as_str(), missing, unserved.as_str()), ("ok", 0, ""));
    for (relay, failed) in [(r, vec!["inconsistent"]), (v, vec!["violation"; 2])] {
        let rows = neg_rows(&db, relay).await;
        let statuses: Vec<&str> = rows.iter().map(|(s, _, _)| s.as_str()).collect();
        assert_eq!(
            statuses
                .into_iter()
                .filter(|s| *s != "ok")
                .collect::<Vec<_>>(),
            failed,
            "no other session failed"
        );
    }
    // R's second session announced the first id, whose body came while it waited for its end: its sighting.
    assert_eq!(
        sightings_of(&db, &events[0].id).await,
        BTreeSet::from([(q.0, "live".to_owned()), (r.0, "neg".to_owned())]),
        "none of V"
    );
    for e in &events[1..] {
        assert_eq!(
            sightings_of(&db, &e.id).await,
            BTreeSet::from([(r.0, "req".to_owned())])
        );
        assert_eq!(times_asked(&net, 0, &e.id), 1, "fetched once");
    }
    assert_eq!(wanted_rows(&db, r).await, 0, "no row left");
    assert_eq!(wanted_rows(&db, v).await, 0);
}

// neg::failed_delete_stopped. Property: the final row of a NEG session that failed a check goes only after the delete
// of its `wanted` rows returned, and its relay gets no session before; a body of one of those rows that comes on
// another relay meanwhile gives the relay no `neg` sighting; a stop before the delete returned ends the session
// `interrupted`, never with the status of the failed check, and the rows that the delete left stay and are fetched by
// the next run. R holds 3 events of 2023-11, none in the record; Q holds them out of its NIP-77 set and serves on its
// live socket what the test publishes. The tap gives the stage R's first NEG end as `inconsistent`. Restricted:
// PostgreSQL refuses the delete of the row of the second event, by a row trigger of the test that counts each refusal
// (PostgreSQL has one role, so no right can be revoked), so the one statement of R's 3 rows fails each time it is
// sent. Race: the stop while the delete has not returned; the body on Q while R's rows are void. Hostile: the failed
// check of R. The steps are set by facts: two refusals (the delete was sent again after a failure), then 3 plan steps,
// then Q's sighting in the record, then the stop, which writes the last epoch. Oracles: the trigger's count, `wanted`,
// `sightings` and `sessions FINAL`, read with SQL of this test; the sessions that the actors opened and the final
// rows that the runner sent, as the tap saw them; the request log of R; `Store::unwant` ("The order of the caller"),
// docs/spec/collect.md#spot-checks ("What a failed check does") and #nip77 ("When a body arrives": the row of a body
// is deleted in the epoch transaction; an `interrupted` end keeps its rows).
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn failed_delete_stopped() {
    let db = TempDb::new().await;
    let events = hidden(&[1, 1, 1]);
    let net = bigbrotr_replay::Server::spawn(Config {
        corpus: events.clone(),
        relays: 1,
        rate: Rate::off(),
        hostile: vec![Hostile::HideFromSet { broad_req: false }],
        classes: Vec::new(),
        served_log: None,
    })
    .await
    .unwrap();
    let relays = relays(&db, &net).await;
    let (r, q) = (relays[0].0, relays[1].0);
    db.postgres()
        .batch_execute(&format!(
            "CREATE SEQUENCE refused_deletes; \
             CREATE FUNCTION refuse_delete() RETURNS trigger LANGUAGE plpgsql AS \
             $$BEGIN IF OLD.id = '\\x{}'::bytea THEN PERFORM nextval('refused_deletes'); \
             RAISE EXCEPTION 'delete refused by the test'; END IF; RETURN OLD; END$$; \
             CREATE TRIGGER refuse_delete BEFORE DELETE ON wanted FOR EACH ROW EXECUTE FUNCTION refuse_delete()",
            hex::encode(events[1].id.0)
        ))
        .await
        .unwrap();
    let wiring = Wiring {
        step_s: 1,
        fail_first: vec![(r, Status::Inconsistent)],
        ..Wiring::default()
    };
    let mut role = Role::start_with(&db, &relays, NOV_1, wiring).await;
    let tapped = Arc::clone(&role.tapped);
    role.until("the delete of R's rows refused twice", || async {
        let refused: i64 = db
            .postgres()
            .query_one(
                "SELECT CASE WHEN is_called THEN last_value ELSE 0 END FROM refused_deletes",
                &[],
            )
            .await
            .unwrap()
            .get(0);
        refused >= 2
    })
    .await;
    // R's sessions of the other months ended `ok`; the one of 2023-11 has its failed end and no final row.
    let of_r = |t: &Tapped| {
        let opened = t.opened.iter().filter(|(of, _)| *of == r).count();
        let ended: Vec<Status> = t.ended.iter().filter(|e| e.0 == r).map(|e| e.1).collect();
        (opened, ended)
    };
    let before = of_r(&tapped.lock().unwrap());
    assert!(tapped.lock().unwrap().fail_first.is_empty());
    assert!(before.1.iter().all(|s| *s == Status::Ok), "{before:?}");
    asks::steps_on(&mut role, 3).await;
    net.publish(1, events[0].clone());
    role.until("Q's copy written", || async {
        sightings_of(&db, &events[0].id)
            .await
            .contains(&(q.0, "live".to_owned()))
    })
    .await;
    assert_eq!(
        of_r(&tapped.lock().unwrap()),
        before,
        "no final row and no session of R before its rows are deleted"
    );
    role.stop().await;
    let ended = of_r(&tapped.lock().unwrap()).1;
    assert_eq!(ended[before.1.len()..], [Status::Interrupted]);
    let rows = neg_rows(&db, r).await;
    let failed: Vec<&str> = rows
        .iter()
        .map(|(s, ..)| s.as_str())
        .filter(|s| *s != "ok")
        .collect();
    assert_eq!(failed, ["interrupted"]);
    // The row of the body that came went with its epoch, with no sighting of R; the two others stay.
    assert_eq!(
        sightings_of(&db, &events[0].id).await,
        BTreeSet::from([(q.0, "live".to_owned())]),
        "no sighting of the failed session"
    );
    assert_eq!(wanted_rows(&db, r).await, 2);
    for e in &events {
        assert_eq!(times_asked(&net, 0, &e.id), 0);
    }

    db.postgres()
        .batch_execute("DROP TRIGGER refuse_delete ON wanted")
        .await
        .unwrap();
    let mut role = Role::start(&db, &relays, NOV_1).await;
    role.until("R's final row of 2023-11 in the second run", || async {
        november_neg(&db, r).await.is_some()
    })
    .await;
    role.stop().await;
    let (status, _, missing, unserved) = november_neg(&db, r).await.unwrap();
    assert_eq!((status.as_str(), missing, unserved.as_str()), ("ok", 0, ""));
    // The body of the first id is known now: R announces it in a session that passes its samples.
    assert!(
        sightings_of(&db, &events[0].id)
            .await
            .is_superset(&BTreeSet::from([
                (q.0, "live".to_owned()),
                (r.0, "neg".to_owned())
            ]))
    );
    // The two rows that stayed are fetched from R, by its session or by the sweep, whichever reads them first.
    for e in &events[1..] {
        assert!(
            sightings_of(&db, &e.id)
                .await
                .contains(&(r.0, "req".to_owned()))
        );
    }
    assert_eq!(wanted_rows(&db, r).await, 0, "no row left");
}

// neg::held_body_left_by_the_sweep (the handoff of PR #1924 to PR #1897). Property: the sweep asks no body again for the
// `wanted` row of a NEG session's own need id whose body came on another relay while the session waited for its end:
// the delete of that row goes with the end of the session, and until an acknowledged epoch holds it the sweep leaves
// the rows of its relay. R announces one event of 2023-11 and serves nothing by id; Q holds it out of its NIP-77 set
// and serves on its live socket what the test publishes. The tap holds R's NEG end; the test publishes the event on
// Q; with Q's sighting in the record the stage holds the body for R's session. Then the chain is held, so no delete
// commits, and the tap gives the stage R's end: R's session has no other wanted id, so its final row leaves the
// runner at once, with no delete of its own, and R has no running session. Race: the sweep reads `wanted` after the
// session left the runner and before the delete of its row commits: the pages at two plan steps after the final row
// read the row and give the fetch no id, and R is never asked for the event. With the chain free the row goes, and R has
// its `neg` sighting. Hostile: R serves nothing by id, so a request of the sweep would also count a failed attempt.
// Oracles: the `sweep page` events of the runner; the final rows that the runner sent, as the tap saw them; the
// request log of R; `wanted` and `sightings` read with SQL of this test; docs/spec/collect.md#sweep ("it asks no body
// again for a row whose delete the stage has sent") and #nip77 ("When a body arrives").
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn held_body_left_by_the_sweep() {
    let db = TempDb::new().await;
    let e = hidden(&[1]).remove(0);
    let (net, relays) =
        announcers_and_source(&db, vec![e.clone()], &[Hostile::AdvertisePopular]).await;
    let (r, q) = (relays[0].0, relays[1].0);
    let mut role = Role::start(&db, &relays, NOV_1).await;
    role.hold_neg_end.send_replace(true);
    let tapped = Arc::clone(&role.tapped);
    role.until("R's NEG end held, its row written", || async {
        tapped.lock().unwrap().held.len() == 1 && wanted_rows(&db, r).await == 1
    })
    .await;
    source_reconciled(&mut role, &db, q).await;
    net.publish(1, e.clone());
    role.until("Q's copy written", || async {
        sightings_of(&db, &e.id)
            .await
            .contains(&(q.0, "live".to_owned()))
    })
    .await;
    role.hold_chain.send_replace(true);
    let ended = |t: &Tapped| t.ended.iter().filter(|e| e.0 == r).count();
    let before = ended(&tapped.lock().unwrap());
    role.release(r);
    role.until("the runner sent R's final row", || async {
        ended(&tapped.lock().unwrap()) > before
    })
    .await;
    let (from, read) = {
        let t = tapped.lock().unwrap();
        (role.steps(), t.pages.len())
    };
    role.until("two pages of the sweep at later steps", || async {
        let t = tapped.lock().unwrap();
        t.pages[read..].iter().filter(|p| p.0 > from).count() >= 2
    })
    .await;
    assert_eq!(
        wanted_rows(&db, r).await,
        1,
        "the delete waits in the chain"
    );
    {
        let t = tapped.lock().unwrap();
        assert!(
            t.pages.iter().all(|p| p.2 == 0),
            "a page gave the fetch an id: {:?}",
            t.pages
        );
        let later = t.pages[read..].iter().filter(|p| p.0 > from);
        let rows: Vec<u64> = later.map(|p| p.1).collect();
        assert!(rows.iter().all(|n| *n == 1), "R's row read: {rows:?}");
    }
    role.hold_chain.send_replace(false);
    role.until("R's neg sighting, its row gone", || async {
        wanted_rows(&db, r).await == 0
            && sightings_of(&db, &e.id)
                .await
                .contains(&(r.0, "neg".to_owned()))
    })
    .await;
    role.stop().await;
    assert_eq!(times_asked(&net, 0, &e.id), 0);
    assert_eq!(
        sightings_of(&db, &e.id).await,
        BTreeSet::from([(q.0, "live".to_owned()), (r.0, "neg".to_owned())])
    );
    let (status, _, missing, unserved) = november_neg(&db, r).await.unwrap();
    assert_eq!((status.as_str(), missing, unserved.as_str()), ("ok", 0, ""));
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
    let (net, relays) =
        announcers_and_source(&db, vec![e.clone()], &[Hostile::AdvertisePopular]).await;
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
    source_reconciled(&mut role, &db, d).await;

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
    let (net, relays) =
        announcers_and_source(&db, vec![e.clone()], &[Hostile::AdvertisePopular]).await;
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
    // The stop can cut a session of the newest window, whose row ends above.
    let rows = neg_rows(&db, r).await;
    let november = |(s, _, to): &&(String, u64, u64)| s == "interrupted" && *to == DEC_1;
    assert_eq!(
        rows.iter().filter(november).count(),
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
// without one; an id that no relay serves counts in the rows of all its announcers, and one that failed while the
// actor of a relay still reconciled counts for that relay only when it does not serve it either. Five NIP-77 replay
// relays: H, A and two more announce the same 6 ids
// of 2023-11 (5 of them, one of kind 1059, published later; F never) and serve none by id: H holds them and answers each
// request by id with `CLOSED auth-required:` (`Hostile::AuthIds`), the others hold none; B holds them out of its NIP-77
// set. The tap holds the ends of the four NEG sessions; the 5 bodies come on B's live socket in an order drawn from a
// seed: some while the sessions wait, some while the first body request of H's session is held, the rest after H's
// session ended. The two more end after that request, so the three attempts are of H and of them. A's session end stays
// held until then, so F and the late ids fail while A was never asked for them: A keeps the late ids and gets their
// `neg` sightings with the bodies, and fails F alone, which it is asked for. A relay gets the `neg` sighting of a body
// that comes while its session waits for its end only at that end, which passes its samples
// (docs/spec/collect.md#nip77, "Announced is not served"). As the user `collect`. Oracles: the need lists that the tap
// saw, `sightings` and `sessions FINAL`, read with SQL of this test; the rule of docs/spec/collect.md#nip77, "Unserved
// ids".
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn need_ids_sighted_or_counted() {
    let db = TempDb::new().await;
    let corpus = hidden(&[1, 1059, 7, 1, 6, 1]);
    let (xs, f) = (corpus[..5].to_vec(), corpus[5].clone());
    let announcers = [
        Hostile::AuthIds { hide: false },
        Hostile::AdvertisePopular,
        Hostile::AdvertisePopular,
        Hostile::AdvertisePopular,
    ];
    let (net, relays) = announcers_and_source(&db, corpus.clone(), &announcers).await;
    let all: [RelayId; 4] = std::array::from_fn(|i| relays[i].0);
    let ([h, a, more @ ..], b) = (all, relays[4].0);
    let wiring = Wiring {
        hold_fetched: Some((f.id, 1)),
        ..Wiring::default()
    };
    let mut role = Role::start_with(&db, &relays, NOV_1, wiring).await;
    role.hold_neg_end.send_replace(true);
    let tapped = Arc::clone(&role.tapped);
    role.until(
        "6 wanted rows of each announcer, every NEG end held",
        || async {
            let held: BTreeSet<RelayId> = tapped
                .lock()
                .unwrap()
                .held
                .iter()
                .map(|e| e.relay)
                .collect();
            for relay in all {
                if wanted_rows(&db, relay).await != 6 {
                    return false;
                }
            }
            held == BTreeSet::from(all)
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
    let announced_by = |x: &Event, relays: &[RelayId]| {
        let db = &db;
        let (id, want): (EventId, Vec<(u32, String)>) = (
            x.id,
            relays.iter().map(|r| (r.0, "neg".to_owned())).collect(),
        );
        async move {
            let s = sightings_of(db, &id).await;
            want.iter().all(|w| s.contains(w))
        }
    };
    let all_announced_by = |xs: &[Event], relays: &[RelayId]| {
        let (xs, relays) = (xs.to_vec(), relays.to_vec());
        let announced_by = &announced_by;
        async move {
            for x in &xs {
                if !announced_by(x, &relays).await {
                    return false;
                }
            }
            true
        }
    };
    let live_on_b = |xs: &[Event]| {
        let db = &db;
        let xs = xs.to_vec();
        async move {
            for x in &xs {
                if !sightings_of(db, &x.id)
                    .await
                    .contains(&(b.0, "live".to_owned()))
                {
                    return false;
                }
            }
            true
        }
    };

    role.until("B's live subscription", || async {
        net.live_subscriptions(4) == 1
    })
    .await;
    source_reconciled(&mut role, &db, b).await;
    for x in &phases[0] {
        net.publish(4, x.clone());
    }
    role.until("B's sightings of the first bodies", || {
        live_on_b(&phases[0])
    })
    .await;
    for x in &phases[0] {
        let s = sightings_of(&db, &x.id).await;
        assert!(
            !s.contains(&(h.0, "neg".to_owned())) && !s.contains(&(a.0, "neg".to_owned())),
            "seed {seed}: a neg sighting before the end of its session: {s:?}"
        );
    }
    role.release(h);
    role.until("H's neg sightings of the first bodies", || {
        all_announced_by(&phases[0], &[h])
    })
    .await;
    role.until("the end of H's first body request held", || async {
        !tapped.lock().unwrap().held_fetched.is_empty()
    })
    .await;
    for x in &phases[1] {
        net.publish(4, x.clone());
    }
    role.until("H's neg sightings of the second bodies", || {
        all_announced_by(&phases[1], &[h])
    })
    .await;
    role.release(h);
    for relay in more {
        role.release(relay);
    }
    role.until("H's final row of 2023-11", || async {
        november_neg(&db, h).await.is_some()
    })
    .await;
    for x in &phases[2] {
        net.publish(4, x.clone());
    }
    role.until("B's sightings of the last bodies", || live_on_b(&phases[2]))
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
    assert_eq!(checked, all.map(|r| r.0).into(), "seed {seed}: {rows:?}");
    // Exactly: F counts in every row, the bodies of the last phase in those of the relays that failed them before they
    // came; each earlier body is announced by all, and the last ones by A too.
    let only_f = BTreeSet::from([hex::encode(f.id.0)]);
    let mut late: BTreeSet<String> = phases[2].iter().map(|x| hex::encode(x.id.0)).collect();
    late.extend(only_f.clone());
    for relay in all {
        let late = if relay == a { &only_f } else { &late };
        let (status, found, missing, unserved) = november_neg(&db, relay).await.unwrap();
        let unserved: BTreeSet<String> = unserved.split(',').map(str::to_owned).collect();
        assert_eq!(
            (status.as_str(), found, missing, &unserved),
            ("ok", 0, u64::try_from(late.len()).unwrap(), late),
            "seed {seed}: relay {}",
            relay.0
        );
    }
    for x in phases[0].iter().chain(&phases[1]) {
        assert!(announced_by(x, &all).await, "seed {seed}");
    }
    for x in &phases[2] {
        assert!(announced_by(x, &[a]).await, "seed {seed}");
    }
    assert!(sightings_of(&db, &f.id).await.is_empty(), "seed {seed}");
}

// neg::session_end_reads_own_rows. Property: the end of a NEG session reads the `wanted` rows of its own ids only, so a
// relay with 100,000 rows costs it 10 rows (issue #1781: collect read every row of the relay at each end, and the
// kernel killed it at its memory limit). R holds 10 events of 2023-11, which its NEG session announces; with the end of
// the session held by the tap, the test writes 99,990 rows of made-up ids of R by SQL: 100,000 rows. Not before the
// session runs: the sweep fetches the rows of a relay with no running NEG session, and its failed fetches delete such
// rows (docs/spec/collect.md#sweep). The read of rows that the runner makes at an end then returns those 10 rows,
// with 0 attempts, and no other; after the release each of the 10 is fetched once, and none of the 10 rows stays. The
// made-up rows are the sweep's from the final row on, so the test counts them only before it. Hostile: the rows of R
// that the session did not announce. Oracles: the 10 ids of the corpus given to R, the request log of R, `wanted` read
// with SQL of this test; docs/spec/collect.md#nip77.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn session_end_reads_own_rows() {
    let db = TempDb::new().await;
    let events = synthetic(10);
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
    let r = relays[0].0;
    let relay = i32::try_from(r.0).unwrap();
    let mut role = Role::start(&db, &relays, NOV_1).await;
    role.hold_neg_end.send_replace(true);
    let tapped = Arc::clone(&role.tapped);
    role.until("R's NEG end held, its 10 rows written", || async {
        tapped.lock().unwrap().held.len() == 1 && wanted_rows(&db, r).await == 10
    })
    .await;
    let others = 99_990_i64;
    db.postgres()
        .execute(
            "INSERT INTO wanted (id, relay, at) \
             SELECT sha256(int8send(i)), $1, now() FROM generate_series(1, $2::bigint) AS i",
            &[&relay, &others],
        )
        .await
        .unwrap();
    assert_eq!(wanted_rows(&db, r).await, 100_000);
    let ids: Vec<EventId> = events.iter().map(|e| e.id).collect();
    // The read of the end, as the runner makes it: a read of every row of R would give 100,000.
    let read = session_rows(db.store(), r, &ids).await.unwrap();
    assert_eq!(
        read,
        ids.iter().map(|id| (*id, 0)).collect::<HashMap<_, _>>()
    );
    assert_eq!(
        wanted_rows(&db, r).await,
        100_000,
        "no row of R goes while its session runs"
    );

    role.release(r);
    let own: Vec<&[u8]> = ids.iter().map(|id| id.0.as_slice()).collect();
    role.until(
        "R's final row of 2023-11, none of its 10 rows left",
        || async {
            let left: i64 = db
                .postgres()
                .query_one(
                    "SELECT count(*) FROM wanted WHERE relay = $1 AND id = ANY($2)",
                    &[&relay, &own],
                )
                .await
                .unwrap()
                .get(0);
            november_neg(&db, r).await.is_some() && left == 0
        },
    )
    .await;
    role.stop().await;
    for id in &ids {
        assert_eq!(times_asked(&net, 0, id), 1);
    }
    let (status, found, missing, _) = november_neg(&db, r).await.unwrap();
    assert_eq!((status.as_str(), found, missing), ("ok", 10, 0));
}

// neg::known_id_gets_neg_sighting. Property: a need id whose body the record holds when its NEG session reports it
// gets its `neg` sighting on the session's relay once the samples of the session pass, with the final row of the
// session or before it, and gets no `wanted` row; a session that ends `inconsistent` or `violation` gives none (issue
// #1628, docs/spec/collect.md#nip77 and #spot-checks). A, a relay of the registry with no actor, has a sighting of
// each of 10 events of 2023-11 in one acknowledged epoch. Then three NIP-77 replay relays announce the 10: O serves
// them, so its session ends `ok`; I (`Hostile::HideFromSet`) leaves out of its set the events with an even first byte,
// which the record holds as I's own sightings, and serves them by id, so its have sample ends it `inconsistent`; V
// (`Hostile::AdvertisePopular`) serves none, so its need sample ends it `violation`. Race: the final row of O and its
// `neg` sightings go to the chain in that order, so one read that sees the row sees the sightings. Hostile: I and V.
// Oracles: the 10 ids given to the replay relays, `sightings`, `wanted` and `sessions FINAL`, read with SQL of this
// test.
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
    // The window from 2023-12-01 on is asked first and ends `ok`: only a session of 2023-11 ends in another way, or
    // `ok` below that day, which the checks after the stop refuse.
    role.until("a NEG session of 2023-11 of I and of V closed", || async {
        let closed = |rows: Vec<(String, u64, u64)>| {
            rows.iter()
                .any(|(s, f, _)| s != "open" && (s != "ok" || *f < DEC_1))
        };
        closed(neg_rows(&db, i).await) && closed(neg_rows(&db, v).await)
    })
    .await;
    role.stop().await;

    assert_eq!(
        pg_count(
            &db,
            "SELECT count(*) FROM wanted WHERE relay >= $1",
            RelayId(0)
        )
        .await,
        0
    );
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
// session wants the other 20, which the body fetch asks in requests of their own. Oracles: the 50 ids given to N and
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
    let (known, wanted) = events.split_at(30);
    let held: Vec<(&Event, RelayId)> = known.iter().map(|e| (e, x)).collect();
    sightings_by_writer(&db, &held).await;
    let known: BTreeSet<EventId> = known.iter().map(|e| e.id).collect();
    let wanted: BTreeSet<EventId> = wanted.iter().map(|e| e.id).collect();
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
    assert!(
        asked_with(&net, 0, &wanted)
            .iter()
            .all(|r| r.is_subset(&wanted))
    );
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
// `missing` 1; one that holds 90 of 100 ends `violation`, as 10 unserved ids are more than 1% of its need ids. Each
// relay has a record of its own, so no other relay announces its ids. Oracles: the request log of the relay and
// `sessions FINAL`, read with SQL of this test; docs/spec/collect.md#class ("Limits from measurement") and #nip77
// ("Unserved ids").
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn absent_ids_are_no_cut() {
    for (held, absent, status) in [(499, 1, "ok"), (90, 10, "violation")] {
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
// rule and inside the rule of unserved ids, so its session ends `ok` with `missing` 5, though the fetch asks the 5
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

// neg::wanted_above_the_bound (#1783, #2331). Property: after a restart with `wanted` above the governor's bound and no
// open NEG session, collect fetches the bodies of those rows by the sweep and deletes the rows that it can ask of no
// relay, `wanted` goes below the bound, and NIP-77 sessions start again; none starts before. Two NIP-77 replay relays:
// A holds 30 events of 2023-11, C holds them too and announces two made-up ids that no `REQ` gets
// (`Hostile::Advertise`). The first role holds both NEG ends, so it fetches nothing, and is killed with 62 rows of A
// and C on disk. Then the test writes 4 rows of D, which is `dormant`: three ids that no other relay announced, more
// than the bound, and the first event. The second role closes the open rows `interrupted` and runs with a governor of
// bound 1 that ticks beside the plan and gives the runner its `neg`. Hostile: C announces what it never serves: the
// sweep asks it 3 times, the third failure deletes its rows. Restricted: D is asked nothing; its row of the first event
// goes with the body that A or C serves, and gives D its `neg` sighting. Race: the governor and the plan steps run on
// their own clocks: a NEG session opens only at a plan step after the change. Oracles: the `neg` changes and the
// session opens that the tap saw, with their plan steps; the request log of C; `wanted` and `sightings` read with SQL
// of this test; docs/spec/flow.md#neg, docs/spec/collect.md#sweep.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn wanted_above_the_bound() {
    let db = TempDb::new().await;
    let events = synthetic(30);
    let net = bigbrotr_replay::Server::spawn(Config {
        corpus: events.clone(),
        relays: 1,
        rate: Rate::off(),
        hostile: vec![Hostile::Advertise {
            ids: 2,
            serve: false,
        }],
        classes: Vec::new(),
        served_log: None,
    })
    .await
    .unwrap();
    let mut relays = relays(&db, &net).await;
    let [a, c] = [relays[0].0, relays[1].0];
    let (d, url) = lone(&db).await;
    db.postgres()
        .execute(
            "UPDATE relay SET state = 'dormant' WHERE id = $1",
            &[&i32::try_from(d.0).unwrap()],
        )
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
    let alone = [EventId([7; 32]), EventId([8; 32]), EventId([9; 32])];
    db.store()
        .want(
            d,
            SystemTime::now(),
            &[&alone[..], &[events[0].id]].concat(),
        )
        .await
        .unwrap();
    let made_up = made_up(&tapped, &events);
    assert_eq!(made_up.len(), 2);

    let wiring = Wiring {
        wanted_max: Some(1),
        ..Wiring::default()
    };
    // The second role has D in its list, and finds it `dormant` at its first read of the registry.
    relays.push((d, url));
    let mut second = Role::start_with(&db, &relays, NOV_1, wiring).await;
    let tapped = Arc::clone(&second.tapped);
    let db = &db;
    // The NEG session of 2023-11, not the first `ok` one: the session of the open December window ends `ok` one plan
    // step earlier, before C is asked the made-up ids again (#2125).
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
    // 3 attempts by the sweep, then 3 by the NEG session of C that wanted the ids again: the 2 rows go together at the
    // third failure, and until then they are above the bound. A request that asked C other ids too, which it served,
    // counts no attempt (docs/spec/collect.md#class, "Limits from measurement").
    let asked = asked_by_id(&net, 1);
    let attempts = asked.iter().filter(|ids| **ids == made_up).count();
    assert_eq!(attempts, 6, "{asked:?}");
    assert_eq!(all().await, 0);
    for (i, id) in (0..2).flat_map(|i| alone.iter().map(move |id| (i, id))) {
        assert_eq!(times_asked(&net, i, id), 0);
    }
    for id in &alone {
        assert_eq!(sightings_of(db, id).await, BTreeSet::new());
    }
    let first = sightings_of(db, &events[0].id).await;
    assert!(first.contains(&(d.0, "neg".to_owned())), "{first:?}");
}

// neg::dropped_wanted_keys_leave (#1855). Property: a `wanted` row whose key the writer dropped at its limit leaves
// `wanted` with no request: once no key waits, the sweep finds the row, the dedupe map has its body, and the row goes
// as the rows of any body go. One NIP-77 replay relay A holds 2,000 events of 2023-11; the writer holds at most 200
// waiting keys, and its chain runs on a clock that gives each epoch transaction one statement of 500 keys. The chain is
// held until it has the deletes of all 2,000 bodies, so they go into one epoch, or two when one ends in between. The tap
// holds the session of a second relay in the same window, so the window is open and the map has the bodies. Race: the
// sweep reads `wanted` while 200 keys wait: it waits for them. Restricted: the lowered limit and one statement for each
// transaction. Oracles: the request log of A, with each id once; the `sweep page` events of the runner, of which one read
// the dropped rows; `wanted` and `sightings` read with SQL of this test; the limit rule of
// docs/spec/flow.md#wanted-delete: an epoch deletes 500, so 2,000 − 500 − 200 = 1,300 dropped by one epoch, 800 by two.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn dropped_wanted_keys_leave() {
    const EVENTS: usize = 2_000;
    const LIMIT: usize = 200;
    let db = TempDb::new().await;
    let events = synthetic(EVENTS);
    let mut own = sweep::Own::default();
    let nip77 = ReplayClass::Nip77(Nip77::default());
    let a = own.add(&db, &events, nip77, None).await;
    let other = own.add(&db, &synthetic_at(1, NOV_1), nip77, None).await;
    let wiring = Wiring {
        wanted_limit: Some(LIMIT),
        hold_from: vec![(other, Trigger::Need)],
        ..Wiring::default()
    };
    let mut role = Role::start_with(&db, &own.relays, NOV_1, wiring).await;
    role.hold_chain.send_replace(true);
    let (tapped, deletes) = (Arc::clone(&role.tapped), Arc::clone(&role.deletes));
    let seen = std::fmt::from_fn(|f| {
        let (deletes, held) = (&deletes, tapped.lock().unwrap().held_from.len());
        write!(
            f,
            "{EVENTS} deletes, the window held: {deletes:?} deletes, {held} reports held"
        )
    });
    role.until(&seen, || async {
        deletes.load(Ordering::SeqCst) == EVENTS && !tapped.lock().unwrap().held_from.is_empty()
    })
    .await;
    role.hold_chain.send_replace(false);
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
    role.release(other);
    role.stop().await;
    let mut asked: HashMap<EventId, usize> = HashMap::new();
    for id in own.asked(0).into_iter().flatten() {
        *asked.entry(id).or_default() += 1;
    }
    assert_eq!(asked.len(), EVENTS);
    assert!(asked.values().all(|n| *n == 1), "{asked:?}");
    let dropped = |epochs| u64::try_from(EVENTS - epochs * fetch::IDS_PER_REQUEST - LIMIT).unwrap();
    let pages = tapped.lock().unwrap().pages.clone();
    assert!(
        pages.iter().all(|p| p.2 == 0),
        "a page gave the fetch an id: {pages:?}"
    );
    assert!(
        pages
            .iter()
            .any(|p| (dropped(2)..=dropped(1)).contains(&p.1)),
        "no page with the rows of the dropped keys: {pages:?}"
    );
}

// neg::body_leaves_wanted_once. Property: the sweep delivers no body that is on its way to the chain. One NIP-77 replay
// relay serves 2,000 events of 2023-11: each `wanted` row is deleted once, and the relay gets no `neg` sighting beside
// its `req` one. Race: the stage takes no copy, as the queue to the chain is full, while the sweep reads two pages with
// the rows. Restricted: no copy waits for a known read
// (docs/spec/collect.md#dedupe-map). Oracles: the deletes that the stage sent; `wanted` and `sightings` read with SQL of
// this test; docs/spec/collect.md#sweep.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn body_leaves_wanted_once() {
    const EVENTS: usize = 2_000;
    let db = TempDb::new().await;
    let mut own = sweep::Own::default();
    let nip77 = ReplayClass::Nip77(Nip77::default());
    let a = own.add(&db, &synthetic(EVENTS), nip77, None).await;
    let mut role = Role::start_with(&db, &own.relays, NOV_1, Wiring::default()).await;
    role.hold_items.send_replace(true);
    let (tapped, deletes) = (Arc::clone(&role.tapped), Arc::clone(&role.deletes));
    let queued = role.queued.clone();
    let full = || *queued.borrow() >= 1_000;
    role.until("the stage waits", || async { full() }).await;
    let read = tapped.lock().unwrap().pages.len();
    role.until("two pages of the sweep", || async {
        let pages = &tapped.lock().unwrap().pages;
        pages.iter().skip(read).filter(|p| p.1 > 0).count() >= 2
    })
    .await;
    assert!(full());
    role.hold_items.send_replace(false);
    role.until("no wanted row", || async { wanted_rows(&db, a).await == 0 })
        .await;
    role.stop().await;
    assert_eq!(deletes.load(Ordering::SeqCst), EVENTS);
    let announced = db
        .clickhouse()
        .query("SELECT count() FROM sightings WHERE relay = ? AND method = 'neg'")
        .bind(a.0)
        .fetch_one::<u64>()
        .await
        .unwrap();
    assert_eq!(announced, 0);
}

// neg::sweep_reads_at_steps (review of PR #1924, must-fix 2). Property: the sweep reads `wanted` at the plan steps and
// after the reports of its own requests only, at most `SWEEP_READS` pages from one step to the next, also while the
// fetch reports of a NEG session come; and after a pass that asked no id, the next pass starts at least `SWEEP_REST` of
// plan time after its end. A relay in its host pause has 600,000 `wanted` rows (76 pages, 5 steps), which every pass
// leaves. A NIP-77 replay relay C announces 1,000 made-up ids that it never serves, so its NEG session sends fetch
// reports that bring no body, and no `wanted` key waits in the writer for them: on such a report the sweep could read.
// The plan steps only when the test wakes it, 300 s each, so the rest is 2 steps. The tap holds the reports of C from
// its need list on, which the session of the second step names (the newest window has no id); the test releases them
// when that step has read its 16 pages, so the pass stands in its middle, and wakes no step before C's session has
// ended: every fetch report of it comes in that time.
// Hostile: C announces what it never serves; rows that no pass can ask, in every page. Race: the fetch reports of C's
// session during a pass. Restricted: a paused host is asked nothing. Oracles: the `sweep page` events of the
// runner, each with the plan step then; the fetch ends and the final rows that the tap passed; `wanted` read with SQL
// of this test; docs/spec/collect.md#sweep.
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
            ids: 1_000,
            serve: false,
        }],
        classes: Vec::new(),
        served_log: None,
    })
    .await
    .unwrap();
    let mut relays = relays(&db, &net).await;
    let c = relays[0].0;
    let (paused, url) = lone(&db).await;
    relays.push((paused, url.clone()));
    want_made_up(&db, paused, LEFT).await;
    // No probe: each of the first two steps starts a session of it.
    asks::write_class(&db, c, Class::Nip77).await;
    let wiring = Wiring {
        paused: vec![url],
        step_s: STEP,
        every: Duration::from_secs(86_400),
        hold_from: vec![(c, Trigger::Need)],
        ..Wiring::default()
    };
    let mut role = Role::start_with(&db, &relays, NOV_1, wiring).await;
    let tapped = Arc::clone(&role.tapped);
    role.until(
        "the session of the newest window ended, 16 pages",
        || async {
            let t = tapped.lock().unwrap();
            t.ended.iter().any(|e| e.0 == c) && t.pages.len() >= SWEEP_READS
        },
    )
    .await;
    role.step().await;
    role.until("the need list of C held, 16 more pages", || async {
        let t = tapped.lock().unwrap();
        !t.held_from.is_empty() && t.pages.len() >= 2 * SWEEP_READS
    })
    .await;
    role.release(c);
    role.until(
        "the end of C's session, each made-up id asked 3 times",
        || async {
            let ended = &tapped.lock().unwrap().ended;
            ended.iter().filter(|(r, ..)| *r == c).count() == 2
        },
    )
    .await;
    {
        let t = tapped.lock().unwrap();
        let of_c = t.fetched.iter().filter(|(r, _)| *r == c).count();
        assert!(of_c >= 6, "3 attempts of 1,000 ids, 500 a request: {of_c}");
        assert_eq!(t.pages.len(), 2 * SWEEP_READS, "a page between steps");
        assert_eq!(role.steps(), 2);
    }
    // The third pass starts at step 13 or 14.
    while passes(&tapped.lock().unwrap().pages).len() < 3 {
        let steps = role.steps();
        assert!(steps < 20, "no third pass of the sweep after {steps} steps");
        role.step().await;
    }
    role.stop().await;

    let pages = tapped.lock().unwrap().pages.clone();
    let by_step = pages_by_step(&pages);
    assert!(
        by_step.values().all(|n| *n <= SWEEP_READS),
        "more than {SWEEP_READS} pages from one step to the next: {by_step:?}"
    );
    let passes = passes(&pages);
    assert_eq!((passes[0].0, passes[0].1), (1, 5), "76 pages, 16 a step");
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
    assert_eq!(wanted_rows(&db, paused).await, LEFT);
}

// neg::sweep_waits_for_credit (review of PR #1924, round 2, must-fix 1). Property: while the history credit is 0, the
// sweep reads no page of `wanted` and no request of it reaches a relay; a request that credit 0 stops reads no page and
// counts no attempt; and with the credit back the pass goes on, and each row leaves by the fetch rules. A paged replay
// relay A has 16,500 `wanted` rows of ids that it does not hold, each at 2 failed attempts, so the next failure of an
// id deletes its row: 3 pages. With 2 history sockets the sweep has one turn, that of A, and reads no further page
// while A has its room of rows. Restricted: the role starts at credit 0 and stays there for 4 plan steps. Race: the
// credit comes back and the first page is read; the tap holds the end of the first request, so the pass stands in its
// middle with one request out; the test sets the credit to 0 and releases that end, so the next request meets credit 0
// in the actor and comes back unsent (`no_credit`). After 4 more plan steps the credit comes back in the middle of the
// pass. Hostile: every id is one that the relay never serves. The host table runs on the plan clock, so its request
// ceiling does not hold the 33 requests back. Oracles: the `sweep page` events of the runner; the request log of A (one
// request while the credit is 0, the one sent before; at the end each id once); the fetch ends that the tap saw;
// `wanted` and its `attempts` read with SQL of this test; docs/spec/collect.md#sweep, docs/spec/collect.md#scheduler
// ("Budget"). A walks no history (`Class::Live`): while an actor walks, its rows wait and its turn is free for others.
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
    asks::write_class(&db, a, Class::Live).await;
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
        sockets: ONE_TURN,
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
    assert_eq!((pages(), ends()), (1, 1));
    role.credit.set(0);
    role.release(a);
    role.until("the request that credit 0 stops", || async { ends() == 2 })
        .await;
    role.until("4 plan steps at credit 0 in the pass", after(4))
        .await;
    assert_eq!((pages(), ends()), (1, 2), "a page or a request at credit 0");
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
// table is one whose request comes back unsent: 20,000 `wanted` rows (3 pages) of a relay with an actor whose name does
// not resolve, so each request of it ends at the dial. With 2 history sockets the sweep has one turn, so its first page
// is the last one while that relay has its turn. The relay has its class: a probe would hold the one place of the turn
// till its dial ends, and the sweep would read all 3 pages with no relay to give them to. Restricted: the relay takes no
// request. Race: the end of an unsent request comes between two plan steps: the tap holds the first one, so the pass
// stands at 1 page, and the test reads the plan step before it releases that end: the second page must come at a later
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
    asks::write_class(&db, down, Class::Live).await;
    want_made_up(&db, down, ROWS).await;
    let wiring = Wiring {
        step_s: STEP,
        down: BTreeSet::from([relays[0].1.host().to_owned()]),
        hold_from: vec![(down, Trigger::Fetched)],
        sockets: ONE_TURN,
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
        assert_eq!(t.pages.len(), 1);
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
        pages[1].0 > released_at,
        "a page at the end of a request that did not go out, in step {released_at}: {pages:?}"
    );
    let by_step = pages_by_step(&pages);
    assert!(
        by_step.values().all(|n| *n <= 3),
        "more pages in a step than a pass has: {by_step:?}"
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

// neg::forged_body_counted (#2046, the record review of `verification` on #612). Property: the rejects of a NIP-77 body
// fetch reach each counter of docs/spec/collect.md#verification ("Where counters go") once. One NIP-77 replay relay F
// in `Hostile::ForgedCopy` holds one event E of 2023-11, so its `neg` session of 2023-11 wants E and asks F for it; F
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

// neg::forged_sweep_counted (#2046). Property: the rejects of a request of the sweep reach the metric and the day of
// the relay that served them, and no session row (the sweep has none); a forged body is no body, so the `wanted` rows
// of its id stay until a valid body comes, then go after its sightings. Event E has a `wanted` row on two replay
// relays: G holds only E with a false signature, F plays `Hostile::ForgedCopy` and holds E. No session of history runs,
// as a relay in a session has no turn of the sweep: `since` is after the plan's clock, and both are of class `paged`,
// which has no hourly revisit. So the sweep asks G first (the lower relay id, no bytes served), then F; the tap holds
// F's reports from its copy of E. Hostile: G serves a forged body of an asked id, F a forged copy after the valid one.
// Race: the test reads the record while F's body is on its way. Oracles: the metric, the board of the stage, `wanted`,
// `events`, `sightings` and `sessions FINAL` read with SQL of this test; docs/spec/collect.md#sweep, #verification
// ("Where counters go"); the mode text of `Hostile::ForgedCopy`.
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
        super::asks::write_class(&db, relay, Class::Paged).await;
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
    let mut role = Role::start_with(&db, &relays, super::refetch::NO_HISTORY, wiring).await;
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
    assert_eq!(verdicts(&role.verdicts, "bad_sig"), 1);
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
    assert_eq!(verdicts(&role.verdicts, "bad_sig"), 2);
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
        assert!(super::asks::rows(&db, relay).await.is_empty());
    }
    assert_eq!(
        (times_asked(&net, 0, &e.id), times_asked(&net, 1, &e.id)),
        (1, 1)
    );
}

// neg::forged_fetch_voids_rows (#2046, the review of 2e1e9228). Property: a NEG session that a body request to its own
// relay ends `violation` leaves no `wanted` row of its relay: the rows go before its final row, so nothing asks the
// relay for those ids again (docs/spec/collect.md#sessions, the status `violation`: "its wanted rows are deleted").
// One NIP-77 replay relay F holds only forged copies, each with an invalid signature, of 10 events of 2023-11: its
// `neg` session of 2023-11 wants the 10 ids, and its one body request gets 10 bad signatures in 10 copies, past the 1%
// rule. Hostile: no body of F is valid. Race: the test reads `wanted` when the final row is in the record; the
// violation wait of 15 min, at 1 s of plan time a step, outlasts the test, so no second session of F wants the ids
// again. Oracles: `sessions FINAL` and `wanted`, read with SQL of this test; the request log of F; the bound of the
// rule (more than 1% and at least 10, docs/spec/collect.md#verification).
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn forged_fetch_voids_rows() {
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
    assert_eq!(wanted_rows(&db, f).await, 0);
    role.stop().await;

    assert_eq!(violations().await, [("violation".to_owned(), DEC_1, DEC_1)]);
    assert_eq!(
        rejected_by_method(&db, f).await,
        [("neg".to_owned(), "bad_sig=10".to_owned())]
    );
    assert_eq!(wanted_rows(&db, f).await, 0);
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

// neg::stopped_relay_frees_holder (#2152). Property: the end of a body request frees its holder also when the session
// that asked has ended, so the holder serves the next body request. A, a NIP-77 relay, announces 10 events and serves
// none (`Hostile::AdvertisePopular`); B holds them and 3 more, walks no history, and has `wanted` rows of all, those of
// the 10 while A's session compares its window, so the sweep leaves them to it. A's session asks A for its 10 ids,
// which A misses, then B, which serves them; the tap holds the end of that request and every later report of B. The
// registry blocks A: its session ends `interrupted` while its request at B is open. The 3 other ids of B then wait in
// the sweep for the end of that request, and go out after it. Race: the registry change while the request of the
// stopped relay's session is open at another relay. Oracles: the request log of B, `wanted`, `sightings` and `sessions
// FINAL`, read with SQL of this test.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn stopped_relay_frees_holder() {
    let db = TempDb::new().await;
    let events = synthetic(13);
    let (shared, rest) = events.split_at(10);
    let mut own = sweep::Own::default();
    let nip77 = ReplayClass::Nip77(Nip77::default());
    let a = own
        .add(&db, shared, nip77, Some(Hostile::AdvertisePopular))
        .await;
    let b = own.add(&db, &events, ReplayClass::Paged, None).await;
    let wiring = Wiring {
        hold_from: vec![(b, Trigger::Fetched)],
        ..Wiring::default()
    };
    let mut role = Role::start_with(&db, &own.relays, NOV_1, wiring).await;
    role.hold_neg_end.send_replace(true);
    let tapped = Arc::clone(&role.tapped);
    role.until("the NEG end of 2023-11 held, A's 10 rows", || async {
        tapped.lock().unwrap().held.len() == 1 && wanted_rows(&db, a).await == 10
    })
    .await;
    sweep::want(&db, b, shared).await;
    role.release(a);
    role.until("A's request at B ended, held", || async {
        tapped
            .lock()
            .unwrap()
            .held_from
            .iter()
            .any(|(of, r)| *of == b && matches!(r, Report::Fetched { .. }))
    })
    .await;
    assert_eq!(own.asked(1), [ids_of(shared)]);
    db.postgres()
        .execute(
            "UPDATE relay SET state = 'blocked' WHERE id = $1",
            &[&i32::try_from(a.0).unwrap()],
        )
        .await
        .unwrap();
    role.until("A's session of 2023-11 ended", || async {
        neg_rows(&db, a)
            .await
            .iter()
            .any(|(s, ..)| s == "interrupted")
    })
    .await;
    sweep::want(&db, b, rest).await;
    role.steps_on().await;
    assert_eq!(
        own.asked(1).len(),
        1,
        "a second request beside the open one"
    );
    role.release(b);
    role.until("no row of B", || async { wanted_rows(&db, b).await == 0 })
        .await;
    role.stop().await;

    assert_eq!(own.asked(1), [ids_of(shared), ids_of(rest)]);
    assert_eq!(sighted(&db, b).await, hex_ids(&events));
}

// neg::ids_of_a_relay_never_asked_do_not_fail. Property: no relay that announces ids and serves none makes another relay
// lose them. B announces the 10 events of A and serves none; its session takes its ids while only B has rows of them.
// Then A, honest, names them too, and B misses them for the third time while A's session compares its window. B's
// session ends `violation`; the rows of A stay with one attempt left, A is asked for the 10 once, and its session ends
// `ok` with each body. When the third failure counted for A too, honest A ended `violation`. Hostile: B. Race: the rows
// of A come after the session of B read who has its ids. Source of truth: docs/spec/collect.md#nip77 ("Unserved ids");
// `wanted`, `sightings` and `sessions FINAL`, read with SQL of this test; the requests that the relays count.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn ids_of_a_relay_never_asked_do_not_fail() {
    let db = TempDb::new().await;
    let events = synthetic(10);
    let mut own = sweep::Own::default();
    let nip77 = || ReplayClass::Nip77(Nip77::default());
    let b = own
        .add(&db, &events, nip77(), Some(Hostile::AdvertisePopular))
        .await;
    let a = own.add(&db, &events, nip77(), None).await;
    relays::set_state(&db, a, "dormant").await;
    let wiring = Wiring {
        hold_from: vec![(b, Trigger::Fetched)],
        discovered: true,
        ..Wiring::default()
    };
    let mut role = Role::start_with(&db, &own.relays, NOV_1, wiring).await;
    let tapped = Arc::clone(&role.tapped);
    role.until("the end of B's first request held", || async {
        !tapped.lock().unwrap().held_from.is_empty()
    })
    .await;
    role.hold_neg_end.send_replace(true);
    relays::set_state(&db, a, "active").await;
    role.until("the NEG end of A held, its 10 rows", || async {
        tapped.lock().unwrap().held.len() == 1 && wanted_rows(&db, a).await == 10
    })
    .await;
    role.release(b);
    role.until("B's session ended", || async {
        neg_rows(&db, b)
            .await
            .iter()
            .any(|(s, ..)| s == "violation")
    })
    .await;
    // Each session of B asks it up to 3 times: the next one can be open.
    assert_eq!(own.asked(0)[..3], vec![ids_of(&events); 3]);
    assert_eq!(own.asked(1), []);
    let last: i64 = db
        .postgres()
        .query_one(
            "SELECT count(*) FROM wanted WHERE relay = $1 AND attempts = 2",
            &[&i32::try_from(a.0).unwrap()],
        )
        .await
        .unwrap()
        .get(0);
    assert_eq!(last, 10);

    role.release(a);
    role.until("A's session of 2023-11 ended", || async {
        neg_rows(&db, a)
            .await
            .iter()
            .any(|(s, _, to)| s != "open" && *to == DEC_1)
    })
    .await;
    role.stop().await;
    let (status, found, missing, _) = november_neg(&db, a).await.unwrap();
    assert_eq!((status.as_str(), found, missing), ("ok", 10, 0));
    assert_eq!(own.asked(1), [ids_of(&events)]);
    assert_eq!(sighted(&db, a).await, hex_ids(&events));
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
// once and is present for 48 h after: its body that a fetch returned is no failed attempt and leaves no `wanted` row,
// and a later need split counts it as present (docs/spec/collect.md#skipped-id). The policy keeps every
// kind at `full` but kind 7 at `skip`. A and B, NIP-77 replay relays, hold 100 events of kind 7 and 100 of kind 1 of
// 2023-11, none in the record. The tap holds every report of B from its need list on, so A's session wants all 200,
// fetches them from A and ends first; then B's need list reaches the stage. Oracles: the request logs of A and B,
// `wanted` and `sessions FINAL`, read with SQL of this test; the kinds of the events given to the relays.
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
    role.until("B's final row of 2023-11, no row left", || async {
        november_neg(&db, b).await.is_some()
            && wanted_rows(&db, a).await == 0
            && wanted_rows(&db, b).await == 0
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
// Hostile: a relay that withholds 10 of the 25 of kind 1 still ends `violation`, so the ids of kind 7 hide nothing: a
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
    let mut own = sweep::Own::default();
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
// has at `skip`, and B lists the same: with all served, each id is asked once over both, none is `missing`, both end
// `ok`, and no `wanted` row stays. Hostile: with ids that A alone announces and does not serve, only those count, and
// from 10 on they end A's session `violation`. Race: the sessions of A and B want the same ids at the same time. Source
// of truth: the ids that A withholds; the request logs of the relays; `sessions FINAL` and `wanted` by SQL.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn skipped_bodies_are_served() {
    let mut events = of_kind(450, 20_001, NOV_1 + 86_400);
    events.extend(of_kind(50, 1, NOV_1 + 2 * 86_400));
    let nip77 = ReplayClass::Nip77(Nip77::default());
    for n in [0, 9, 12] {
        let db = TempDb::new().await;
        let mut own = sweep::Own::default();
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
        role.until("no wanted row", || async {
            wanted_rows(&db, a).await + wanted_rows(&db, b).await == 0
        })
        .await;
        role.stop().await;

        let ended = async |relay| {
            let rows = november(&db, relay).await;
            assert_eq!(rows.len(), 1, "{rows:?}");
            (rows[0].status.clone(), rows[0].missing)
        };
        let status = if n >= 10 { "violation" } else { "ok" };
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
            } else if e.kind == Kind(20_001) {
                assert_eq!(asked.iter().sum::<usize>(), 1, "{asked:?}");
            } else {
                // Once at the relay that gave its body; the spot check of the other one can ask it there too.
                assert!(matches!(asked[..], [1, 0 | 1] | [0, 1]), "{asked:?}");
            }
        }
    }
}

// neg::rejected_bodies_answer_nothing (docs/spec/collect.md#class: an event that fails its verification gives no id;
// #verification: a kind at `skip` is no error). Property: the id of a body that fails a check is not served, so the
// relay is asked three times and it counts in `missing`: here a false signature, and an event above the size limit.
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
    assert!(
        rejected[0].1.contains("bad_sig=3") && rejected[0].1.contains("too_large:1=3"),
        "{rejected:?}"
    );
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

/// The bounds of `wanted` that give each relay `per_relay` rows, and no late request. The ceiling of the requests of a
/// host counts the minutes of the plan: the sessions of a narrow room send many.
fn narrow(per_relay: u64, first_step: u64) -> Wiring {
    let total = 5 * per_relay;
    Wiring {
        step_s: 60,
        slow: Duration::MAX,
        plan_net: true,
        first_step,
        wanted_max: Some(total),
        wanted: WantedRows { total, per_relay },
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
    remote_ids: u64,
}

/// The closed NEG sessions of `relay` in 2023-11, in the order of their starts.
async fn november(db: &TempDb, relay: RelayId) -> Vec<Ended> {
    db.clickhouse()
        .query(
            "SELECT toString(status), t_from, t_to, missing, remote_ids FROM sessions FINAL \
             WHERE relay = ? AND method = 'neg' AND status != 'open' AND t_from >= ? AND t_to <= ? \
             ORDER BY id",
        )
        .bind(relay.0)
        .bind(NOV_1)
        .bind(DEC_1)
        .fetch_all::<(String, u64, u64, u64, u64)>()
        .await
        .unwrap()
        .into_iter()
        .map(|(status, t_from, t_to, missing, remote_ids)| Ended {
            status,
            t_from,
            t_to,
            missing,
            remote_ids,
        })
        .collect()
}

/// `rows` cover 2023-11: each stretch starts right below the last, and only the final one is `ok`.
fn assert_chain(rows: &[Ended]) {
    let mut top = DEC_1;
    let covers: Vec<&Ended> = rows.iter().filter(|r| r.t_from < r.t_to).collect();
    for (i, r) in covers.iter().enumerate() {
        assert_eq!(r.t_to, top, "a stretch that is not right below: {rows:?}");
        top = r.t_from;
        let last = i + 1 == covers.len();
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

/// Holds `relay` from the copy of the oldest event that it serves on: only its last session asks that one, so a role
/// that stops after a cut session never has the whole month, however late the test sees the cut.
fn before_its_last(
    relay: RelayId,
    events: &[Event],
    withheld: &[EventId],
) -> Vec<(RelayId, Trigger)> {
    let served = events.iter().filter(|e| !withheld.contains(&e.id));
    let oldest = served.min_by_key(|e| e.created_at).unwrap();
    vec![(relay, Trigger::Copy(oldest.id))]
}

/// Every `n`-th of `events`, `take` of them.
fn some_of(events: &[Event], n: usize, take: usize) -> Vec<EventId> {
    let ids: Vec<EventId> = events.iter().step_by(n).take(take).map(|e| e.id).collect();
    assert_eq!(ids.len(), take);
    ids
}

// neg::cut_session_covers_its_pieces (docs/spec/collect.md#nip77, "Pieces"). Property: a window of ten times the room of
// `wanted` comes to its end over sessions that each cover the pieces they finished, with and without `COUNT` and over a
// restart: each stretch starts right below the last, the final session is `ok`, and each body is asked once, but for two
// reasons that the record gives: a check sampled the id, or the stop cut the request that asked it, so its body was not
// stored then. The stop comes when a body request has just gone out. With `COUNT` the relay names at most half again as
// many ids as it has. The events lie in 84 minutes of the month, so the first cuts by length do not split them. Source
// of truth: the 5,000 ids of the corpus, the request log of the relay, and the rows of `sessions FINAL`, `sightings` and
// `samples`.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn cut_session_covers_its_pieces() {
    const ROOM: u64 = 500;
    let events = synthetic(5_000);
    for count in [true, false] {
        let db = TempDb::new().await;
        let mut own = sweep::Own::default();
        let class = ReplayClass::Nip77(Nip77 {
            count,
            ..Nip77::default()
        });
        let a = own.add(&db, &events, class, None).await;
        let mut role = Role::start_with(&db, &own.relays, NOV_1, narrow(ROOM, 0)).await;
        role.until("two cut sessions", || async {
            november(&db, a).await.len() >= 2
        })
        .await;
        let requests = own.asked(0).len();
        role.until("one more body request", || async {
            own.asked(0).len() > requests
        })
        .await;
        let steps = role.steps();
        let mut named = named(&role);
        role.stop().await;
        let before = november(&db, a).await;
        assert_ne!(lowest(&before), Some(NOV_1), "count {count}: {before:?}");
        let ids = || own.asked(0).into_iter().flatten().collect::<Vec<EventId>>();
        let (first_run, came) = (ids().len(), sweep::seen(&db, a, "req").await);

        let mut role = Role::start_with(&db, &own.relays, NOV_1, narrow(ROOM, steps)).await;
        role.until("2023-11 covered", || async {
            lowest(&november(&db, a).await) == Some(NOV_1)
        })
        .await;
        named += self::named(&role);
        role.stop().await;
        assert_chain(&november(&db, a).await);
        assert_eq!(sweep::seen(&db, a, "req").await, hex_ids(&events));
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

/// A closed NEG session of 2023-11: the bodies that came for it, its samples among them, and the ids without a body that
/// collect took from its lists.
#[derive(Debug)]
struct Asked {
    status: String,
    covers: bool,
    found: u64,
    wanted: u64,
}

/// The closed NEG sessions of `relay` in 2023-11, in the order of their starts; `took` is `Tapped::took`.
async fn asked_by_session(
    db: &TempDb,
    relay: RelayId,
    took: &HashMap<SessionId, u64>,
) -> Vec<Asked> {
    let rows = db
        .clickhouse()
        .query(
            "SELECT id, toString(status), t_from < t_to, found FROM sessions FINAL \
             WHERE relay = ? AND method = 'neg' AND status != 'open' AND t_from >= ? AND t_to <= ? \
             ORDER BY id",
        )
        .bind(relay.0)
        .bind(NOV_1)
        .bind(DEC_1)
        .fetch_all::<(u64, String, bool, u64)>()
        .await
        .unwrap();
    rows.into_iter()
        .map(|(id, status, covers, found)| Asked {
            status,
            covers,
            found,
            wanted: took.get(&SessionId(id)).copied().unwrap_or(0),
        })
        .collect()
}

// neg::closed_socket_keeps_the_window (docs/spec/collect.md#nip77, "What the relay can serve"). Property: a relay that
// closes each connection after 300 bodies, so the connections of its budget give fewer bodies than the window has, comes to
// the end of the window all the same. A session whose relay has no connection left covers nothing, and the next one wants
// at most half of what came for it, 50 in any case; each session that this room cut and that got its bodies doubles it.
// The relay sends no body twice, but the samples of a check. Source of truth: the 4,000 ids of the corpus, the served log
// of the relay, the ids that collect took from its lists, and the rows of `sessions FINAL` and `samples`.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn closed_socket_keeps_the_window() {
    const IDS: u64 = 4_000;
    let events = synthetic(usize::try_from(IDS).unwrap());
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
    // Its part of `wanted` has room for all: only what the relay serves cuts a session.
    let mut role = Role::start_with(&db, &relays, NOV_1, narrow(5 * IDS, 0)).await;
    role.until("2023-11 covered", || async {
        lowest(&november(&db, relay).await) == Some(NOV_1)
    })
    .await;
    let took = role.tapped.lock().unwrap().took.clone();
    role.stop().await;

    assert_chain(&november(&db, relay).await);
    assert_eq!(sweep::seen(&db, relay, "req").await, hex_ids(&events));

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

    let sessions = asked_by_session(&db, relay, &took).await;
    let mut room = u64::MAX;
    for s in &sessions {
        assert!(s.wanted <= room, "a room of {room}: {sessions:?}");
        match s.status.as_str() {
            "interrupted" => {
                assert!(!s.covers, "{sessions:?}");
                // With no body, as when its lists were cut, the room is at most what it was.
                if s.found > 0 {
                    room = (s.found / 2).max(50);
                }
            }
            // `assert_chain` holds the others: `no_credit` with a stretch, and `ok` at the end.
            _ => room = room.saturating_mul(2),
        }
    }
    assert_eq!((sessions[0].covers, sessions[0].wanted), (false, IDS));
    let cut = sessions.iter().filter(|s| s.covers).count();
    assert!(
        cut > 1,
        "no session cut by what the relay serves: {sessions:?}"
    );
}

// neg::bodies_of_one_connection_at_a_time (docs/spec/collect.md#nip77, "What the relay can serve"). Property: a relay
// that closes each connection after 100 bodies gets, after its first 6 connections of history, one at a time, and comes
// to the end of its window all the same: no connection goes for nothing but the live one and one for each session, and no
// body comes twice but the samples of a check. Source of truth: the 2,000 ids of the corpus, so 20 connections; the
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
    let mut role = Role::start_with(&db, &relays, NOV_1, narrow(100_000, 0)).await;
    role.until("2023-11 covered", || async {
        lowest(&november(&db, relay).await) == Some(NOV_1)
    })
    .await;
    role.stop().await;
    let connections = net.counters(0).upgrades.len();

    assert_chain(&november(&db, relay).await);
    assert_eq!(sweep::seen(&db, relay, "req").await, hex_ids(&events));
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
    assert!(times.is_empty(), "asked again: {times:?}");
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

// neg::a_second_past_the_room (docs/spec/collect.md#nip77, "Pieces"). Property: one second has no smaller piece, so a
// session takes it past its room of 500 up to 2,500 ids, and a larger one is walked by pages. Source of truth: the
// events of the one second of each relay.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_second_past_the_room() {
    let keys = fixtures::keys();
    for (ids, paged) in [(2_000, false), (3_000, true)] {
        // Ten kinds: the walk of a second with more than a page of events goes by kind.
        let events: Vec<Event> = (0..ids)
            .map(|i| {
                let kind = Kind(1_000 + u16::try_from(i % 10).unwrap());
                let content = format!("one second {i}");
                fixtures::signed(&keys[0], SYNTHETIC_BASE, kind, Vec::new(), content)
            })
            .collect();
        let db = TempDb::new().await;
        let mut own = sweep::Own::default();
        let nip77 = ReplayClass::Nip77(Nip77::default());
        let a = own.add(&db, &events, nip77, None).await;
        let mut role = Role::start_with(&db, &own.relays, NOV_1, narrow(500, 0)).await;
        role.until("each event of the second", || async {
            sweep::seen(&db, a, "req").await == hex_ids(&events)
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

/// How the bodies of a session stop to come.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Stopped {
    Credit,
    HostPause,
    CleanStop,
}

// neg::cut_session_without_its_bodies (docs/spec/collect.md#nip77, "Pieces"). Property: a cut session whose bodies stop
// before their end covers nothing, whatever stops them, and its stretch is asked again: the next session starts at the
// top of the window. The tap holds the end of the first session, with its need ids asked of nobody, or for the clean stop
// the end of its first body request. Source of truth:
// the corpus and `sessions FINAL`.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn cut_session_without_its_bodies() {
    let events = synthetic(1_200);
    for by in [Stopped::Credit, Stopped::HostPause, Stopped::CleanStop] {
        let db = TempDb::new().await;
        let mut own = sweep::Own::default();
        let nip77 = ReplayClass::Nip77(Nip77::default());
        let a = own.add(&db, &events, nip77, None).await;
        let mut wiring = narrow(500, 0);
        if by == Stopped::CleanStop {
            wiring.hold_from = vec![(a, Trigger::Fetched)];
        }
        let mut role = Role::start_with(&db, &own.relays, NOV_1, wiring).await;
        role.hold_neg_end.send_replace(by != Stopped::CleanStop);
        let tapped = Arc::clone(&role.tapped);
        role.until("the cut session waits for its bodies", || async {
            let t = tapped.lock().unwrap();
            !t.held.is_empty() || !t.held_from.is_empty()
        })
        .await;
        if let Some(e) = tapped.lock().unwrap().held.first() {
            assert_eq!(e.status, Status::Ok, "{by:?}");
            assert!(
                NOV_1 < e.window.t_from && e.window.t_from < DEC_1,
                "{by:?}: {e:?}"
            );
        }
        let one = || async { !november(&db, a).await.is_empty() };
        match by {
            Stopped::Credit => {
                role.credit.set(0);
                role.release(a);
                role.until("the final row", one).await;
                role.credit.set(CREDIT);
            }
            Stopped::HostPause => {
                // Ten steps of the plan.
                let until_s = role.plan_s(role.steps()) + 600;
                let pause = Pause {
                    until_ms: i64::try_from(until_s * 1_000).unwrap(),
                    wait_s: 600,
                };
                role.table.pause(&own.relays[0].1, pause);
                role.release(a);
                role.until("the final row", one).await;
            }
            Stopped::CleanStop => {
                let steps = role.steps();
                role.stop().await;
                role = Role::start_with(&db, &own.relays, NOV_1, narrow(500, steps)).await;
            }
        }
        role.until(&format!("2023-11 covered after {by:?}"), || async {
            lowest(&november(&db, a).await) == Some(NOV_1)
        })
        .await;
        role.stop().await;
        let rows = november(&db, a).await;
        assert_eq!(rows[0].t_from, rows[0].t_to, "{by:?}: {rows:?}");
        assert_chain(&rows);
        assert_eq!(sweep::seen(&db, a, "req").await, hex_ids(&events), "{by:?}");
    }
}

/// How the sessions of one window come to an end.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Chain {
    /// One session.
    Whole,
    /// Cut by the room, with a restart after the first.
    Restart,
    /// Cut by the room, and no final row is in the record before the last session ends: each waits for a cold row.
    RowsWait,
}

// neg::one_verdict_over_sessions (docs/spec/collect.md#nip77, "Unserved ids"). Property: the ids that a relay announces
// and does not serve are judged over the sessions of a window as over one: 12 of 1,212 are no violation, and count in
// `missing` once; 13 of 1,213 are one, in the last session. The same in one session, in cut ones over a restart, and
// in cut ones whose rows above are not in the record yet. Source of truth: the ids that the relay withholds, 1% by
// hand.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn one_verdict_over_sessions() {
    for (chain, unserved) in [
        (Chain::Whole, 12),
        (Chain::Whole, 13),
        (Chain::Restart, 12),
        (Chain::Restart, 13),
        (Chain::RowsWait, 12),
        (Chain::RowsWait, 13),
    ] {
        let what = format!("{chain:?}, {unserved} unserved");
        let events = synthetic(1_200 + unserved);
        let ids = some_of(&events, 90, unserved);
        let db = TempDb::new().await;
        let mut own = sweep::Own::default();
        let nip77 = ReplayClass::Nip77(Nip77::default());
        let mode = Hostile::Withhold { ids: ids.clone() };
        let a = own.add(&db, &events, nip77, Some(mode)).await;
        let room = if chain == Chain::Whole { 100_000 } else { 600 };
        let mut wiring = narrow(room, 0);
        if chain == Chain::Restart {
            wiring.hold_from = before_its_last(a, &events, &ids);
        }
        let mut role = Role::start_with(&db, &own.relays, NOV_1, wiring).await;
        if chain == Chain::RowsWait {
            role.hold_finals.send_replace(true);
        }
        if chain == Chain::Restart {
            role.until("a cut session", || async {
                lowest(&november(&db, a).await).is_some()
            })
            .await;
            let steps = role.steps();
            role.stop().await;
            assert_ne!(lowest(&november(&db, a).await), Some(NOV_1), "{what}");
            role = Role::start_with(&db, &own.relays, NOV_1, narrow(room, steps)).await;
        }
        let covered = unserved == 12;
        if chain == Chain::RowsWait {
            let tapped = Arc::clone(&role.tapped);
            let last = if covered {
                Status::Ok
            } else {
                Status::Violation
            };
            role.until("the last session", || async {
                let t = tapped.lock().unwrap();
                let cut = t.ended.iter().filter(|e| e.1 == Status::NoCredit).count();
                cut > 0 && t.ended.last().is_some_and(|e| e.1 == last)
            })
            .await;
            assert!(
                november(&db, a).await.is_empty(),
                "{what}: a row in the record"
            );
            role.hold_finals.send_replace(false);
        }
        role.until("the verdict", || async {
            let rows = november(&db, a).await;
            lowest(&rows) == Some(NOV_1) || rows.iter().any(|r| r.status == "violation")
        })
        .await;
        role.stop().await;
        let rows = november(&db, a).await;
        if covered {
            assert_chain(&rows);
            // Each stretch counts its own part of the relay's set. A session that a stop interrupted counts the pieces
            // that it finished, and the next one asks them again.
            let covering = || rows.iter().filter(|r| r.t_from < r.t_to);
            let sums: (u64, u64) = (
                covering().map(|r| r.missing).sum(),
                covering().map(|r| r.remote_ids).sum(),
            );
            assert_eq!(sums, (12, 1_212), "{what}: {rows:?}");
        } else {
            let at = rows.iter().position(|r| r.status == "violation").unwrap();
            assert!(
                rows[..at]
                    .iter()
                    .all(|r| r.status == "no_credit" || r.t_from == r.t_to),
                "{what}: {rows:?}"
            );
            assert_ne!(lowest(&rows), Some(NOV_1), "{what}: {rows:?}");
        }
        let cut = rows.iter().any(|r| r.status == "no_credit");
        assert_eq!(cut, chain != Chain::Whole, "{what}: {rows:?}");
        let ids: BTreeSet<String> = ids.iter().map(|id| hex::encode(id.0)).collect();
        assert!(sighted(&db, a).await.is_disjoint(&ids), "{what}");
    }
}

// neg::second_relay_brings_the_bodies (docs/spec/collect.md#nip77, "Unserved ids"). Property: a relay that announces 12
// ids which it does not serve is judged the same when the record gets their bodies from another relay between two of
// its sessions: its window is covered, and no id that it did not serve when asked counts as seen there. The other
// relay brings the 12, or the whole window: then a sample of 20 can miss the unserved ids, and one that it misses is a
// sighting. Source of truth: the 12 ids that the relay withholds.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn second_relay_brings_the_bodies() {
    let events = synthetic(1_212);
    let ids = some_of(&events, 90, 12);
    let withheld: BTreeSet<String> = ids.iter().map(|id| hex::encode(id.0)).collect();
    for whole in [false, true] {
        let db = TempDb::new().await;
        let mut own = sweep::Own::default();
        let nip77 = ReplayClass::Nip77(Nip77::default());
        let mode = Hostile::Withhold { ids: ids.clone() };
        let a = own.add(&db, &events, nip77, Some(mode)).await;
        let brings: Vec<Event> = events
            .iter()
            .filter(|e| whole || ids.contains(&e.id))
            .cloned()
            .collect();
        let b = own.add(&db, &brings, nip77, None).await;
        let wiring = Wiring {
            hold_from: before_its_last(a, &events, &ids),
            ..narrow(600, 0)
        };
        let mut role = Role::start_with(&db, &own.relays[..1], NOV_1, wiring).await;
        role.until("a cut session", || async {
            lowest(&november(&db, a).await).is_some()
        })
        .await;
        let steps = role.steps();
        role.stop().await;
        assert_ne!(lowest(&november(&db, a).await), Some(NOV_1));

        let mut role = Role::start_with(&db, &own.relays[1..], NOV_1, narrow(100_000, steps)).await;
        role.until("the bodies of the other relay", || async {
            sweep::seen(&db, b, "req").await.is_superset(&withheld)
                && november_neg(&db, b).await.is_some()
        })
        .await;
        let steps = role.steps();
        role.stop().await;

        let mut role = Role::start_with(&db, &own.relays, NOV_1, narrow(600, steps)).await;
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

// neg::made_up_ids_end_violation (docs/spec/collect.md#nip77, "Unserved ids"). Property: a relay that makes up one id in
// ten ends `violation` once 100 of them are unserved, however small the room: a cut session with fewer covers its
// pieces, and never the window. Source of truth: 1,800 events and 200 made-up ids; the rule by hand.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn made_up_ids_end_violation() {
    let events = synthetic(1_800);
    let db = TempDb::new().await;
    let mut own = sweep::Own::default();
    let nip77 = ReplayClass::Nip77(Nip77::default());
    let mode = Hostile::Advertise {
        ids: 200,
        serve: false,
    };
    let a = own.add(&db, &events, nip77, Some(mode)).await;
    let mut role = Role::start_with(&db, &own.relays, NOV_1, narrow(500, 0)).await;
    role.until("a violation", || async {
        let rows = november(&db, a).await;
        assert_ne!(lowest(&rows), Some(NOV_1), "{rows:?}");
        rows.iter().any(|r| r.status == "violation")
    })
    .await;
    role.stop().await;
    let rows = november(&db, a).await;
    let at = rows.iter().position(|r| r.status == "violation").unwrap();
    let above: u64 = rows[..at].iter().map(|r| r.missing).sum();
    assert!(at > 0 && above < 100, "{rows:?}");
    assert!(above + rows[at].missing >= 100, "{rows:?}");
    assert!(
        rows[..at].iter().all(|r| r.status == "no_credit"),
        "{rows:?}"
    );
}

// neg::replaced_version_is_no_violation: the property and the source of truth are at its twin,
// `spot::walk_replaced_version_is_no_violation`.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn replaced_version_is_no_violation() {
    Box::pin(super::spot::set_of_the_newest()).await;
}
