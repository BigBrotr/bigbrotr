//! The audits through the role (docs/spec/collect.md#audit; the pure part is in `scheduler::audit`), the `gone` rows of
//! the walks and the `back` rows of every session. The oracles are the events that each relay holds and lost, and the
//! record, read with SQL of these tests.

use std::sync::atomic::AtomicBool;
use std::time::SystemTime;

use bigbrotr_core::doc::{Provenance, Source};
use bigbrotr_core::sign::Signer;
use bigbrotr_core::{Access, Kind};
use bigbrotr_jobs::stats::rebuild::{self as statistics, Removed};
use bigbrotr_query::stats::{self, Range, RelayAsk};
use bigbrotr_query::{Budget, Collect, Query, Relays};
use bigbrotr_replay::fixtures;
use bigbrotr_store::dedupe::known::known_ids;
use bigbrotr_store::ops::prune;

use super::neg::canon_loader;
use super::refetch::job;
use super::samples::{fronted, samples_of};
use super::spot::{
    deletion, elsewhere, ends_ok, hidden, hidden_at, of_kinds, shown_at, targets_of,
};
use super::*;

const HOUR_S: u64 = 3_600;
const DAY_S: u64 = 24 * HOUR_S;
/// The steps of the plan of a day, and one more.
const DAY: u64 = DAY_S / STEP_S + 1;

/// The rows of the actors have the times of the plan, so an audit is due a day after the last one of the plan; and no
/// live socket, so that an event published on a relay comes only when a session asks it.
pub(super) fn on_the_plan() -> Wiring {
    Wiring {
        plan_net: true,
        runner_starts: true,
        discovered: true,
        every: Duration::from_millis(50),
        follow: Sockets {
            live: 0,
            history: 20,
        }
        .follow(),
        ..Wiring::default()
    }
}

/// `sightings_by_writer_as`: the relays gave them by NIP-77 an hour before the plan starts.
async fn given(db: &TempDb, copies: &[(&Event, RelayId)]) {
    given_before(db, copies, HOUR_S).await;
}

/// `given`, but `seconds` before the plan starts.
async fn given_before(db: &TempDb, copies: &[(&Event, RelayId)], seconds: u64) {
    let before = i64::try_from((START_S - seconds) * 1_000).unwrap();
    let copies: Vec<_> = copies.iter().map(|&(e, r)| (e, r, before)).collect();
    sightings_given(db, &copies, Method::Neg).await;
}

/// `relay` announced the event `of`, whose body the record has, to an authenticated session before the first step.
async fn announced_to_auth(db: &TempDb, relay: RelayId, of: &Event) {
    let known = known_ids(db.store(), Provenance::All, Window::EMPTY, &[of.id]).await;
    let at = i64::try_from((START_S - HOUR_S) * 1_000).unwrap();
    in_next_epoch(db, |epoch| {
        for id in known.unwrap() {
            epoch.push_announced(id, relay, Access::Auth, at);
        }
    })
    .await;
}

/// The `transitions` rows of `relay` with `state`, each once: a start leaves a second copy until a merge
/// (docs/spec/flow.md#doubt). The ids, and the sessions that wrote them.
async fn transitions(db: &TempDb, relay: RelayId, state: &str) -> Vec<(String, u64)> {
    db.clickhouse()
        .query(
            "SELECT lower(hex(id)), session FROM transitions FINAL WHERE relay = ? AND toString(state) = ? \
             ORDER BY id, at",
        )
        .bind(relay.0)
        .bind(state)
        .fetch_all()
        .await
        .unwrap()
}

/// The `retention` rows of `relay`: `t_from`, `t_min`, `n` and the session.
async fn horizons(db: &TempDb, relay: RelayId) -> Vec<(u64, u64, u64, u64)> {
    db.clickhouse()
        .query("SELECT t_from, t_min, n, session FROM retention WHERE relay = ? ORDER BY at")
        .bind(relay.0)
        .fetch_all()
        .await
        .unwrap()
}

/// A closed audit of a relay.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) struct Audit {
    id: u64,
    status: String,
    compared: u64,
    pub(super) covered: (u64, u64),
}

/// The closed audits of `relay`, oldest first.
pub(super) async fn audits(db: &TempDb, relay: RelayId) -> Vec<Audit> {
    let rows: Vec<(u64, String, u64, u64, u64)> = db
        .clickhouse()
        .query(
            "SELECT id, toString(status), toUInt64(compared), t_from, t_to FROM sessions FINAL \
             WHERE relay = ? AND status != 'open' AND JSONExtractBool(filter, 'audit') ORDER BY id",
        )
        .bind(relay.0)
        .fetch_all()
        .await
        .unwrap();
    let audit = |(id, status, compared, from, to)| Audit {
        id,
        status,
        compared,
        covered: (from, to),
    };
    rows.into_iter().map(audit).collect()
}

/// Waits until `relay` has `n` closed audits.
async fn audited(role: &mut Role, db: &TempDb, relay: RelayId, n: usize) {
    role.until(format!("{n} audits"), || async {
        audits(db, relay).await.len() >= n
    })
    .await;
}

/// Waits until history covered every second of `relay` from `since` to the start of the plan.
async fn covered(role: &mut Role, db: &TempDb, relay: RelayId, since: u64) {
    role.until("history covered", || async {
        let of = super::asks::rows(db, relay).await;
        let mut ok: Vec<(u64, u64)> = (of.into_iter())
            .filter(|(_, status, ..)| status == "ok")
            .map(|(.., from, to)| (from, to))
            .collect();
        ok.sort_unstable();
        let reached = ok.iter().fold(since, |reached, (from, to)| {
            if *from <= reached {
                reached.max(*to)
            } else {
                reached
            }
        });
        reached >= SETTLED
    })
    .await;
}

fn sorted(events: &[&Event]) -> Vec<String> {
    let mut ids: Vec<String> = events.iter().map(|e| hex::encode(e.id.0)).collect();
    ids.sort();
    ids
}

async fn replay(
    corpus: Vec<Event>,
    hostile: Vec<Hostile>,
    class: ReplayClass,
) -> bigbrotr_replay::Handle {
    let normal = usize::from(hostile.is_empty());
    let relays = normal.max(hostile.len());
    bigbrotr_replay::Server::spawn(Config {
        corpus,
        relays: normal,
        rate: Rate::off(),
        hostile,
        classes: vec![class; relays],
        served_log: None,
    })
    .await
    .unwrap()
}

// audit::walk_gone_rows. Property: an `ok` walk writes one `gone` row for each known id that it missed and that its check
// asked and the relay did not serve, and one `back` row for each id that it got and that the record says the relay lost;
// an `inconsistent` walk writes none, and an id of a restricted kind gets none. A (paged) lost 5 of its 11 known events
// of 2023-11 and a kind 1059, and serves again one whose `gone` row is in the record. B (paged, `Hostile::HideFromSet`)
// lost 5 too and hides one that it serves by id. Hostile: B. Restricted: the kind 1059. Oracles: the events that each
// relay holds; `transitions` and `sessions FINAL`, read with SQL of these tests; docs/spec/collect.md#audit.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn walk_gone_rows() {
    let db = TempDb::new().await;
    let at = |i: u64| shown_at(NOV_1 + 86_400 + 60 * i);
    let holds: Vec<Event> = (0..6).map(at).collect();
    let lost: Vec<Event> = (6..11).map(at).collect();
    let wrap = of_kinds(&[1059], NOV_1 + 2 * 86_400).remove(0);
    let hides = hidden_at(NOV_1 + 90_000);
    let a = replay(holds.clone(), Vec::new(), ReplayClass::Paged).await;
    let hide = Hostile::HideFromSet { broad_req: true };
    let corpus = holds.iter().chain([&hides]).cloned().collect();
    let b = replay(corpus, vec![hide], ReplayClass::Paged).await;
    let mut relays = Vec::new();
    for net in [&a, &b] {
        relays.push(fronted(&db, net.addr(0).port(), Class::Paged).await);
    }
    let (ra, rb) = (relays[0].0, relays[1].0);
    let known: Vec<(&Event, RelayId)> = (holds.iter().chain(&lost).chain([&wrap]))
        .flat_map(|e| [(e, ra), (e, rb)])
        .chain([(&hides, rb)])
        .collect();
    sightings_by_writer(&db, &known).await;
    // An earlier session of A did not find the first event, 5 minutes ago.
    let said = crate::date::now_ms() - 300_000;
    let gone = format!(
        "INSERT INTO transitions (created_at, id, relay, at, state, session) \
         VALUES ({}, unhex('{}'), {}, fromUnixTimestamp64Milli(toInt64({said})), 'gone', 1)",
        holds[0].created_at,
        hex::encode(holds[0].id.0),
        ra.0,
    );
    db.clickhouse().query(&gone).execute().await.unwrap();
    let mut role = Role::start(&db, &relays, NOV_1).await;
    role.until("the walks of 2023-11", || async {
        let mut all = true;
        for relay in [ra, rb] {
            let rows = super::asks::rows(&db, relay).await;
            all &= rows.iter().any(|(_, status, from, to)| {
                status == "inconsistent" || status == "ok" && *from <= NOV_1 && *to >= DEC_1
            });
        }
        all
    })
    .await;
    role.stop().await;

    let rows: Vec<(String, u64)> = transitions(&db, ra, "gone").await;
    let of_walk: Vec<&(String, u64)> = rows.iter().filter(|(_, s)| *s != 1).collect();
    let ids: Vec<String> = of_walk.iter().map(|(id, _)| id.clone()).collect();
    assert_eq!(ids, sorted(&lost.iter().collect::<Vec<_>>()));
    let back = transitions(&db, ra, "back").await;
    assert_eq!(
        back.iter().map(|(id, _)| id.clone()).collect::<Vec<_>>(),
        sorted(&[&holds[0]])
    );
    // Each row is of an `ok` walk whose window holds it.
    let (walk, compared): (u64, u64) = db
        .clickhouse()
        .query(
            "SELECT id, toUInt64(compared) FROM sessions FINAL WHERE relay = ? AND method = 'req' \
             AND status = 'ok' AND t_from <= ? AND t_to >= ?",
        )
        .bind(ra.0)
        .bind(NOV_1)
        .bind(DEC_1)
        .fetch_one()
        .await
        .unwrap();
    assert!(
        of_walk
            .iter()
            .map(|(_, s)| *s)
            .chain([back[0].1])
            .all(|s| s == walk)
    );
    assert_eq!(compared, 0, "a walk compares no set");
    assert_eq!(transitions(&db, rb, "gone").await, Vec::new());
    assert_eq!(transitions(&db, rb, "back").await, Vec::new());
}

// Property: a walk proves the absence of a known id for its own reader. Two paged relays hold the same 6 events and
// lost 2: one that they gave to a session with no key, and one that they gave behind a login alone. The first relay
// refuses every request before an `AUTH`: its walk behind the login misses both, and each gets a `gone` row. The second
// one asks for no login: its walk counts and samples the first alone, and says nothing of the other one. The walk that
// the first relay refused writes no row. Oracles: the events that each relay holds; `sessions FINAL`, `transitions` and
// `samples`, read with SQL of these tests; docs/spec/data.md#silence ("Absence holds for one access class only").
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_walk_proves_for_its_own_reader() {
    let db = TempDb::new().await;
    let at = |i: u64| shown_at(NOV_1 + 86_400 + 60 * i);
    let holds: Vec<Event> = (0..6).map(at).collect();
    let (open, behind) = (at(6), at(7));
    let login = replay(holds.clone(), vec![Hostile::AuthRead], ReplayClass::Paged).await;
    let none = replay(holds.clone(), Vec::new(), ReplayClass::Paged).await;
    let mut relays = Vec::new();
    for net in [&login, &none] {
        relays.push(fronted(&db, net.addr(0).port(), Class::Paged).await);
    }
    let [a, b] = [relays[0].0, relays[1].0];
    let known: Vec<(&Event, RelayId)> = (holds.iter().chain([&open]))
        .flat_map(|e| [(e, a), (e, b)])
        .chain([(&behind, elsewhere(&db).await)])
        .collect();
    sightings_by_writer(&db, &known).await;
    for relay in [a, b] {
        announced_to_auth(&db, relay, &behind).await;
    }
    let signer = Signer::from_secret([200; 32]).unwrap();
    let (_offset, offset) = watch::channel(Some(0));
    let wiring = Wiring {
        auth: Some(Identity::new(Arc::new(signer), offset)),
        ..Wiring::default()
    };
    let mut role = Role::start_with(&db, &relays, NOV_1, wiring).await;
    let walk = async |relay: RelayId| -> Option<(u64, String, u64)> {
        db.clickhouse()
            .query(
                "SELECT id, toString(access), missing_known FROM sessions FINAL WHERE relay = ? AND method = 'req' \
                 AND status = 'ok' AND t_from <= ? AND t_to >= ?",
            )
            .bind(relay.0)
            .bind(NOV_1)
            .bind(DEC_1)
            .fetch_optional()
            .await
            .unwrap()
    };
    role.until("the walks of 2023-11", || async {
        walk(a).await.is_some() && walk(b).await.is_some()
    })
    .await;
    role.stop().await;
    for (relay, access, lost) in [(a, "auth", vec![&open, &behind]), (b, "anon", vec![&open])] {
        let (session, by, missing) = walk(relay).await.unwrap();
        let count = u64::try_from(lost.len()).unwrap();
        assert_eq!((by.as_str(), missing), (access, count), "{relay:?}");
        let want: Vec<(String, u64)> = sorted(&lost).into_iter().map(|id| (id, session)).collect();
        assert_eq!(transitions(&db, relay, "gone").await, want, "{relay:?}");
        let mut asked: Vec<String> = (samples_of(&db, relay).await.iter())
            .filter(|s| s.claim == "known")
            .map(|s| hex::encode(s.id.0))
            .collect();
        asked.sort();
        assert_eq!(asked, sorted(&lost), "{relay:?}");
    }
}

// audit::horizon_hole_return. Property: the first audit of a NIP-77 relay that lost every id below T and 3 ids above it
// writes one horizon, whose `t_min` is the oldest `created_at` that the relay holds and whose `n` is the ids of the
// local set below it, and a `gone` row for each of the 3; the session of history before it writes none. The relay holds
// one of the 3 again: the audit of the next day writes its `back` row, no second horizon and no other row; the audit
// after it writes nothing. `compared` is the size of the local set each time. Neither a kind 1059, below T or above it,
// nor an old version of a replaceable event whose newer one the record holds counts or gets a row. Restricted: the kinds
// 1059. Oracles: the events that the relay holds and lost; `retention`, `transitions` and `sessions FINAL`, read with
// SQL of these tests; docs/spec/collect.md#audit.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn horizon_hole_return() {
    let db = TempDb::new().await;
    let t = DEC_1 + 2 * DAY_S;
    let holds: Vec<Event> = (0..10).map(|i| shown_at(t + 600 * i)).collect();
    let below: Vec<Event> = (1..=8).map(|i| shown_at(t - 60 * i)).collect();
    let list = |at: u64| {
        let keys = fixtures::keys();
        fixtures::signed(&keys[0], at, Kind(10_002), Vec::new(), String::new())
    };
    let (old, newest) = (list(t + 1_000), list(t + 1_100));
    let lost = [shown_at(t + 30), shown_at(t + 700), newest];
    let mut wraps = of_kinds(&[1059], t - 1_000);
    wraps.extend(of_kinds(&[1059], t + 1_500));
    let net = replay(
        holds.clone(),
        Vec::new(),
        ReplayClass::Nip77(Nip77::default()),
    )
    .await;
    let relays = vec![fronted(&db, net.addr(0).port(), Class::Nip77).await];
    let r = relays[0].0;
    let known: Vec<(&Event, RelayId)> = (holds.iter().chain(&below).chain(&lost))
        .chain(wraps.iter().chain([&old]))
        .map(|e| (e, r))
        .collect();
    given(&db, &known).await;

    let mut role = Role::start_with(&db, &relays, DEC_1, on_the_plan()).await;
    covered(&mut role, &db, r, DEC_1).await;
    assert_eq!(horizons(&db, r).await, []);
    assert_eq!(transitions(&db, r, "gone").await, []);
    role.skip(DAY);
    audited(&mut role, &db, r, 1).await;
    net.publish(0, lost[0].clone());
    role.skip(DAY);
    audited(&mut role, &db, r, 2).await;
    role.skip(DAY);
    audited(&mut role, &db, r, 3).await;
    role.stop().await;

    let audits = audits(&db, r).await;
    assert!(
        audits
            .iter()
            .all(|a| a.status == "ok" && a.covered.0 == DEC_1),
        "{audits:?}"
    );
    let first = audits[0].id;
    assert_eq!(horizons(&db, r).await, [(DEC_1, t, 8, first)]);
    let gone: Vec<(String, u64)> = (sorted(&lost.iter().collect::<Vec<_>>()).into_iter())
        .map(|id| (id, first))
        .collect();
    assert_eq!(transitions(&db, r, "gone").await, gone);
    assert_eq!(
        transitions(&db, r, "back").await,
        [(hex::encode(lost[0].id.0), audits[1].id)]
    );
    // Every known event, then what is left above T with both kinds 1059, whose absence nothing proves, then the returned
    // one too.
    let compared: Vec<u64> = audits.iter().take(3).map(|a| a.compared).collect();
    let size = |n: usize| u64::try_from(n).unwrap();
    let left = size(holds.len()) + 3;
    assert_eq!(compared, [size(known.len()), left, left + 1]);
}

// audit::horizon_of_a_kind. Property: a relay that drops its notes after some days and keeps an old list gets one
// horizon for the notes, up to the oldest note that it holds, also when the audit itself found that note on it, and no
// `gone` row for them; a kind that it dropped whole gets one up to the end of the window. A kind with 9 ids gone, one
// of which the relay holds an older event, and a note above the horizon get `gone` rows. The horizon of the whole relay
// counts the other kinds alone. The next audit has none of them in its local set and writes nothing. Oracles: the
// events that the relay holds and lost; docs/spec/data.md#transitions ("The horizon of a kind"); `retention`,
// `transitions` and `sessions FINAL`, read with SQL of these tests.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn horizon_of_a_kind() {
    let db = TempDb::new().await;
    canon_loader(&db).await;
    // Below every recent window, so that no revisit brings `early` before the audit.
    let t = DEC_1 + DAY_S;
    let list = fixtures::signed(
        &fixtures::keys()[0],
        DEC_1 + HOUR_S,
        Kind(10_002),
        Vec::new(),
        String::new(),
    );
    let mut holds: Vec<Event> = (0..10).map(|i| shown_at(t + 600 * i)).collect();
    holds.push(list);
    holds.extend(of_kinds(&[6], DEC_1 + 2 * HOUR_S));
    // The relay gets it after its history.
    let early = shown_at(t - 30);
    let notes: Vec<Event> = (1..=14).map(|i| shown_at(t - 600 * i)).collect();
    let whole = of_kinds(&[16; 10], t);
    let under = [shown_at(DEC_1 + 60), of_kinds(&[7], DEC_1 + 70).remove(0)];
    let mut holes = of_kinds(&[6; 11], t + 100);
    holes.extend(of_kinds(&[7; 9], t + 200));
    holes.push(shown_at(t + 700));

    let net = replay(
        holds.clone(),
        Vec::new(),
        ReplayClass::Nip77(Nip77::default()),
    )
    .await;
    let relays = vec![fronted(&db, net.addr(0).port(), Class::Nip77).await];
    let r = relays[0].0;
    let mut known: Vec<(&Event, RelayId)> = (holds.iter().chain(&notes))
        .chain(whole.iter().chain(&under).chain(&holes))
        .map(|e| (e, r))
        .collect();
    known.push((&early, elsewhere(&db).await));
    given(&db, &known).await;
    let mut role = Role::start_with(&db, &relays, DEC_1, on_the_plan()).await;
    covered(&mut role, &db, r, DEC_1).await;
    net.publish(0, early.clone());
    role.skip(DAY);
    audited(&mut role, &db, r, 1).await;
    role.skip(DAY);
    audited(&mut role, &db, r, 2).await;
    role.stop().await;

    let audits = audits(&db, r).await;
    let (first, second) = (&audits[0], &audits[1]);
    assert_eq!(
        (first.status.as_str(), second.status.as_str()),
        ("ok", "ok")
    );
    type Row = (Option<u16>, u64, u64, u64, u64, String);
    let rows: Vec<Row> = db
        .clickhouse()
        .query(
            "SELECT kind, session, t_from, t_min, n, toString(skipped) FROM retention WHERE relay = ? ORDER BY kind",
        )
        .bind(r.0)
        .fetch_all()
        .await
        .unwrap();
    // Of the whole relay: every kind but those two and the ephemeral ones, which history does not ask.
    let want = [
        (Some(1), t - 30, 15, "[(0,0),(2,65535)]"),
        (Some(16), first.covered.1, 10, "[(0,15),(17,65535)]"),
        (None, DEC_1 + HOUR_S, 1, "[(1,1),(16,16),(20000,29999)]"),
    ];
    let want =
        want.map(|(kind, t_min, n, skipped)| (kind, first.id, DEC_1, t_min, n, skipped.to_owned()));
    assert_eq!(rows, want);
    let gone: Vec<(String, u64)> = (sorted(&holes.iter().collect::<Vec<_>>()).into_iter())
        .map(|id| (id, first.id))
        .collect();
    assert_eq!(transitions(&db, r, "gone").await, gone);
    let size = |n: usize| u64::try_from(n).unwrap();
    assert_eq!(first.compared, size(known.len() - 1));
    assert_eq!(second.compared, size(holds.len() + 1));
}

// audit::replaced_in_the_same_audit. Property: a version of a replaceable event that the relay replaced since the last
// session gets no `gone` row, though its newer one comes in the audit that misses it; a note that the relay lost gets
// one. Oracles: the events that the relay holds and lost; docs/spec/data.md#silence; `transitions` read with SQL of
// these tests.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn replaced_in_the_same_audit() {
    let db = TempDb::new().await;
    // Below every recent window, so that no revisit brings `new` before the audit.
    let t = DEC_1 + DAY_S;
    let list = |at: u64| {
        let keys = fixtures::keys();
        fixtures::signed(&keys[0], at, Kind(10_002), Vec::new(), String::new())
    };
    let holds: Vec<Event> = (0..10).map(|i| shown_at(t + 600 * i)).collect();
    let (old, new, lost) = (list(t + 1_000), list(t + 1_100), shown_at(t + 700));
    let net = replay(
        holds.clone(),
        Vec::new(),
        ReplayClass::Nip77(Nip77::default()),
    )
    .await;
    let relays = vec![fronted(&db, net.addr(0).port(), Class::Nip77).await];
    let r = relays[0].0;
    let known: Vec<(&Event, RelayId)> = (holds.iter())
        .chain([&old, &lost])
        .map(|e| (e, r))
        .collect();
    given(&db, &known).await;

    let mut role = Role::start_with(&db, &relays, DEC_1, on_the_plan()).await;
    covered(&mut role, &db, r, DEC_1).await;
    net.publish(0, new.clone());
    role.skip(DAY);
    audited(&mut role, &db, r, 1).await;
    role.stop().await;

    let audit = audits(&db, r).await[0].clone();
    assert_eq!((audit.status.as_str(), audit.compared), ("ok", 12));
    let gone = [(hex::encode(lost.id.0), audit.id)];
    assert_eq!(transitions(&db, r, "gone").await, gone);
    let came: u64 = db
        .clickhouse()
        .query("SELECT count() FROM sightings WHERE relay = ? AND id = unhex(?)")
        .bind(r.0)
        .bind(hex::encode(new.id.0))
        .fetch_one()
        .await
        .unwrap();
    assert!(came > 0, "the audit got the newer version");
}

// Property: an audit that its visit ends is whole, and the next one goes on below it: the audits of a month lie end to end
// down to its bottom, each `ok`, also over a restart that stops one of them once its bodies came. `compared` is the size
// of the local set in the window of the audit, which holds what the stopped one brought. An id that the relay lost gets
// its `gone` row from the audit whose window holds it, or is in the horizon of that audit when it is older than all that
// the relay has there. The bodies that the audit itself got count as held: the relay gets 60 old events after history
// covered the month, and nothing asks it for them before the audits. Hostile: a visit of 0, so each audit has one piece;
// a stop in the middle of an audit; a plan that is 1 h and 7 h on at its start, which moves the windows, as a slow host
// does. Oracles: the events that the relay holds and lost, and those of the relay that the
// first role left in `events`; `sessions FINAL`, `retention` and `transitions`, read with SQL of these tests;
// docs/spec/collect.md#audit.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_visit_leaves_the_rest_of_the_month() {
    for lag in [HOUR_S, 7 * HOUR_S] {
        a_visit_leaves_the_rest(lag).await;
    }
}

/// The case of a plan that is `lag` seconds on when history starts.
async fn a_visit_leaves_the_rest(lag: u64) {
    // A pass that takes over a day begins again at its top: with these steps a day of the plan takes over a minute.
    const STEP: u64 = 60;
    let db = TempDb::new().await;
    let at = |halves: u64| shown_at(DEC_1 + 900 * halves);
    let held: Vec<Event> = [80, 120].into_iter().map(at).collect();
    let lost: Vec<Event> = [1, 41, 111].into_iter().map(at).collect();
    let late: Vec<Event> = (1..=60)
        .map(|n| at(2 * n + 1))
        .filter(|e| lost.iter().all(|l| l.id != e.id))
        .collect();
    let net = replay(
        held.clone(),
        Vec::new(),
        ReplayClass::Nip77(Nip77::default()),
    )
    .await;
    // While `cuts`: from the second audit that asks an id on, the first one that asks bodies and samples gets its bodies
    // and no answer about its samples. The last window of the month always asks both, so there is one.
    let (cuts, is_cut) = (
        Arc::new(AtomicBool::new(false)),
        Arc::new(AtomicBool::new(false)),
    );
    let (on, cut) = (Arc::clone(&cuts), Arc::clone(&is_cut));
    let (asked, asking) = (AtomicU64::new(0), AtomicU64::new(0));
    let port = front(net.addr(0), move |text| {
        if !on.load(Ordering::SeqCst) {
            return Up::Pass(text.to_owned());
        }
        if text.starts_with(r#"["NEG-OPEN""#) {
            asked.store(0, Ordering::SeqCst);
        } else if by_id(text) {
            let first = asked.fetch_add(1, Ordering::SeqCst) == 0;
            let audits = asking.fetch_add(u64::from(first), Ordering::SeqCst) + u64::from(first);
            if !first && audits >= 2 {
                cut.store(true, Ordering::SeqCst);
                return Up::Later(Vec::new());
            }
        }
        Up::Pass(text.to_owned())
    })
    .await;
    let relays = vec![fronted(&db, port, Class::Nip77).await];
    let r = relays[0].0;
    let known: Vec<(&Event, RelayId)> = held.iter().chain(&lost).map(|e| (e, r)).collect();
    given(&db, &known).await;
    let wiring = || Wiring {
        visit: Duration::ZERO,
        piece_first: 20,
        step_s: STEP,
        ..on_the_plan()
    };
    let mut role = Role::start_with(&db, &relays, DEC_1, wiring()).await;
    role.skip(lag / STEP);
    covered(&mut role, &db, r, DEC_1).await;
    for e in &late {
        net.publish(0, e.clone());
    }
    cuts.store(true, Ordering::SeqCst);
    role.skip(DAY_S / STEP + 1);
    role.until(
        "the samples of an audit after the first with bodies",
        || async { is_cut.load(Ordering::SeqCst) },
    )
    .await;
    let first_step = role.steps();
    role.stop().await;
    cuts.store(false, Ordering::SeqCst);
    let first = audits(&db, r).await;
    let (stopped, before) = first.split_last().unwrap();
    assert_eq!(stopped.status, "interrupted", "{first:?}");
    assert!(before.iter().all(|a| a.status == "ok") && !before.is_empty());
    // The bodies of the stopped audit are in the record, so in the local set of the next one.
    let ids: Vec<String> = late.iter().map(|e| hex::encode(e.id.0)).collect();
    let stored: Vec<String> = db
        .clickhouse()
        .query("SELECT DISTINCT lower(hex(id)) FROM events WHERE has(?, lower(hex(id)))")
        .bind(ids)
        .fetch_all()
        .await
        .unwrap();
    let came: Vec<&Event> = (late.iter())
        .filter(|e| stored.contains(&hex::encode(e.id.0)))
        .collect();
    let mut role = Role::start_with(
        &db,
        &relays,
        DEC_1,
        Wiring {
            first_step,
            ..wiring()
        },
    )
    .await;
    role.until("the audits of the month", || async {
        audits(&db, r).await.iter().any(|a| a.covered.0 == DEC_1)
    })
    .await;
    role.stop().await;

    let mut audits = audits(&db, r).await;
    // A stop ends one, which covers nothing.
    audits.retain(|a| a.covered.0 < a.covered.1);
    let bottom = audits.iter().position(|a| a.covered.0 == DEC_1).unwrap();
    audits.truncate(bottom + 1);
    assert!(audits.len() > 1, "{audits:?}");
    let mut top = audits[0].covered.1;
    let (mut gone, mut below) = (Vec::new(), Vec::new());
    let known: Vec<&Event> = held.iter().chain(&lost).collect();
    let mut brought = 0;
    for a in &audits {
        assert_eq!((a.status.as_str(), a.covered.1), ("ok", top), "{audits:?}");
        top = a.covered.0;
        let within = |events: &[&Event]| -> Vec<Event> {
            let of = events
                .iter()
                .filter(|e| (a.covered.0..a.covered.1).contains(&e.created_at));
            of.map(|e| (*e).clone()).collect()
        };
        let mut local = known.clone();
        if a.id > stopped.id {
            local.extend(&came);
        }
        let compared = within(&local).len();
        assert_eq!(a.compared, u64::try_from(compared).unwrap(), "{a:?}");
        brought += compared - within(&known).len();
        let holds = within(&held.iter().chain(&late).collect::<Vec<_>>());
        let oldest = holds.iter().map(|e| e.created_at).min();
        let t_min = oldest.unwrap_or(a.covered.1);
        let (under, holes): (Vec<Event>, Vec<Event>) = (within(&lost.iter().collect::<Vec<_>>())
            .into_iter())
        .partition(|e| e.created_at < t_min);
        if !under.is_empty() {
            below.push((
                a.covered.0,
                t_min,
                u64::try_from(under.len()).unwrap(),
                a.id,
            ));
        }
        gone.extend(holes.iter().map(|e| (hex::encode(e.id.0), a.id)));
    }
    assert!(brought > 0, "the stopped audit brought bodies: {audits:?}");
    gone.sort();
    let of_these = |id: &u64| audits.iter().any(|a| a.id == *id);
    let mut horizons = horizons(&db, r).await;
    horizons.retain(|(.., id)| of_these(id));
    let mut rows = transitions(&db, r, "gone").await;
    rows.retain(|(_, id)| of_these(id));
    assert_eq!((horizons, rows), (below, gone));
}

// Property: while the ids that an audit proves gone are read, its relay gets no other audit: with them read, the next one
// goes on below it, and with a read that failed none starts, as its own part is asked again in an hour. So no part of a
// month is left out of its pass or counts twice. The end of the audit is that of a visit that stopped a day above the
// bottom of the month. Source of truth: docs/spec/collect.md#audit-schedule; the places of the reads, which this test
// holds.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn an_audit_waits_for_the_rows_of_the_one_above() {
    for fails in [false, true] {
        let db = TempDb::new().await;
        let net = replay(Vec::new(), Vec::new(), ReplayClass::Nip77(Nip77::default())).await;
        let (mut runner, mut reports, relays) = asks::runner_alone(&db, &net, Some(DEC_1)).await;
        let r = relays[0];
        asks::write_class(&db, r, Class::Nip77).await;
        asks::covered_by(
            &db,
            1,
            r,
            &[(DEC_1, START_S)],
            (START_S, SessionMethod::Req),
        )
        .await;
        runner.setup.clock = Arc::new(|| UNIX_EPOCH + Duration::from_secs(START_S));
        runner.parts.credit.set(64 << 20);
        let audits = |runner: &Runner| -> Vec<(SessionId, Window)> {
            let audit = |r: &Run| {
                r.revisit
                    .as_ref()
                    .filter(|r| r.is_audit())
                    .map(|r| r.window)
            };
            let runs = runner.runs.iter();
            runs.filter_map(|(id, r)| Some((*id, audit(r)?))).collect()
        };
        asks::whole_step(&mut runner).await;
        let first = audits(&runner);
        let [(session, asked)] = first[..] else {
            panic!("one audit, got {first:?}")
        };
        assert_eq!(asked.t_from, DEC_1);
        let mut end = loop {
            match asks::next_report(&mut reports).await {
                // Its one piece has no id.
                Report::Bodies { reply, .. } => {
                    let _ = reply.send(bigbrotr_net::actor::Next::Done(None));
                }
                Report::SessionEnd(e) if e.session == session => break e,
                _ => {}
            }
        };
        assert_eq!((end.status, end.window), (Status::Ok, asked));
        end.window.t_from = DEC_1 + DAY_S;

        let places = Arc::clone(&runner.gone_reads);
        let held = places
            .acquire_many(u32::try_from(GONE_READS).unwrap())
            .await
            .unwrap();
        runner.parts.hub.audited(session, Audited::default());
        runner.ended(end, false).await;
        asks::whole_step(&mut runner).await;
        assert_eq!(audits(&runner), [], "the rows are not read");

        let next = if fails {
            runner.proved(session, None).await;
            None
        } else {
            drop(held);
            let (of, proved) = runner.gone_rx.recv().await.unwrap();
            assert!(of == session && proved.is_some());
            runner.proved(of, proved).await;
            Some(Window {
                t_from: DEC_1,
                t_to: DEC_1 + DAY_S,
            })
        };
        asks::whole_step(&mut runner).await;
        let got = audits(&runner).into_iter().map(|(_, w)| w);
        assert_eq!(got.collect::<Vec<_>>(), Vec::from_iter(next));
        for a in read_actors(&runner.parts.actors).values() {
            a.stop(Stop::Removed);
        }
    }
}

// audit::failed_sessions_write_nothing. Property: an audit that does not end `ok` writes no `gone`, `back` or `retention`
// row and has `compared` 0: `interrupted` (the socket closes at each `NEG-OPEN` for the month, not at one for the recent window: a relay with no
// NIP-77 at all changes its class), `violation` (12 announced ids of the
// record that no request gets) and `inconsistent` (an id that the relay leaves out of its set and serves), each with a
// known id that the relay lost and one that is back; and one of the same relay that ends `ok` writes them. With
// provenance `off` no audit runs. Hostile: the three relays. Oracles: `sessions FINAL`, `transitions` and `retention`,
// read with SQL of these tests; docs/spec/collect.md#audit.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn failed_sessions_write_nothing() {
    let db = TempDb::new().await;
    let at = |i: u64| DEC_1 + DAY_S + 60 * i;
    let holds: Vec<Event> = (0..12).map(|i| shown_at(at(i))).collect();
    let (lost, hides) = (shown_at(at(20)), hidden_at(at(21)));
    let class = ReplayClass::Nip77(Nip77::default());
    let mut nets = Vec::new();
    let mut relays = Vec::new();
    let fails = Arc::new(AtomicBool::new(false));
    for how in 0..4 {
        let net = match how {
            2 => {
                let corpus = holds.iter().chain([&hides]).cloned().collect();
                let hide = Hostile::HideFromSet { broad_req: false };
                replay(corpus, vec![hide], class).await
            }
            _ => replay(holds.clone(), Vec::new(), class).await,
        };
        let on = Arc::clone(&fails);
        let month = format!(r#""since":{DEC_1}"#);
        let port = front(net.addr(0), move |text| match how {
            0 if on.load(Ordering::SeqCst)
                && text.starts_with(r#"["NEG-OPEN""#)
                && text.contains(&month) =>
            {
                Up::Close
            }
            1 if on.load(Ordering::SeqCst) && by_id(text) => {
                let sub = text.split('"').nth(3).unwrap();
                Up::Answer(format!(r#"["EOSE","{sub}"]"#))
            }
            _ => Up::Pass(text.to_owned()),
        })
        .await;
        relays.push(fronted(&db, port, Class::Nip77).await);
        nets.push(net);
    }
    let mut role = Role::start_with(&db, &relays, DEC_1, on_the_plan()).await;
    for (relay, _) in &relays {
        covered(&mut role, &db, *relay, DEC_1).await;
    }
    let first_step = role.steps();
    role.stop().await;

    // Between the two roles each relay lost one id and holds 12 new ones of the record; one is back.
    let x = elsewhere(&db).await;
    let new: Vec<Event> = (0..12).map(|i| shown_at(at(30 + i))).collect();
    let mut known: Vec<(&Event, RelayId)> = new.iter().map(|e| (e, x)).collect();
    for ((relay, _), net) in relays.iter().zip(&nets) {
        known.extend([(&lost, *relay), (&hides, *relay)]);
        for e in &new {
            net.publish(0, e.clone());
        }
        let said = i64::try_from(role_ms(first_step)).unwrap();
        let gone = format!(
            "INSERT INTO transitions (created_at, id, relay, at, state, session) \
             VALUES ({}, unhex('{}'), {}, fromUnixTimestamp64Milli(toInt64({said})), 'gone', 1)",
            holds[0].created_at,
            hex::encode(holds[0].id.0),
            relay.0,
        );
        db.clickhouse().query(&gone).execute().await.unwrap();
    }
    given(&db, &known).await;
    fails.store(true, Ordering::SeqCst);
    let off = Wiring {
        first_step: first_step + DAY,
        provenance: false,
        ..on_the_plan()
    };
    let mut role = Role::start_with(&db, &relays, DEC_1, off).await;
    super::asks::steps_on(&mut role, 20).await;
    let first_step = role.steps();
    role.stop().await;
    for (relay, _) in &relays {
        assert_eq!(audits(&db, *relay).await, []);
    }
    let on = Wiring {
        first_step,
        ..on_the_plan()
    };
    let mut role = Role::start_with(&db, &relays, DEC_1, on).await;
    for (relay, _) in &relays {
        audited(&mut role, &db, *relay, 1).await;
    }
    role.stop().await;

    let ends = ["interrupted", "violation", "inconsistent", "ok"];
    for ((relay, _), end) in relays.iter().zip(ends) {
        let audits = audits(&db, *relay).await;
        assert_eq!(audits[0].status, end, "{audits:?}");
        let gone = transitions(&db, *relay, "gone").await;
        let back = transitions(&db, *relay, "back").await;
        let horizons = horizons(&db, *relay).await;
        if end == "ok" {
            // Its own set does not hold what it lost before: the 12 less one, and the two that it no longer lists.
            assert_eq!(audits[0].compared, 13);
            let ids: Vec<String> = (gone.iter().filter(|(_, s)| *s != 1))
                .map(|(id, _)| id.clone())
                .collect();
            assert_eq!(ids, sorted(&[&lost, &hides]));
            assert_eq!(back.len(), 1);
        } else {
            let nothing = |a: &Audit| a.status != "ok" && a.compared == 0;
            assert!(audits.iter().all(nothing), "{audits:?}");
            assert_eq!((gone.len(), back.len()), (1, 0), "{end}");
        }
        assert_eq!(horizons, [], "{end}");
    }
}

/// The plan's clock at the read of step `n`, in Unix ms.
fn role_ms(n: u64) -> u64 {
    (START_S + n.saturating_sub(1) * STEP_S) * 1_000
}

// Property (of `audit::schedule_by_age`, "audit windows take credit before backlog"): the audit of a month that history
// covered a day ago starts before the first session of a month that history never asked. Oracle: `sessions FINAL`, in the
// order of the session ids, read with SQL of this test; docs/spec/collect.md#scheduler, "Revisits and audit".
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn an_audit_goes_before_the_backlog() {
    let db = TempDb::new().await;
    let net = replay(
        one_a_month(),
        Vec::new(),
        ReplayClass::Nip77(Nip77::default()),
    )
    .await;
    let relays = vec![fronted(&db, net.addr(0).port(), Class::Nip77).await];
    let r = relays[0].0;
    let mut role = Role::start_with(&db, &relays, DEC_1, on_the_plan()).await;
    covered(&mut role, &db, r, DEC_1).await;
    let first_step = role.steps() + DAY;
    role.stop().await;
    let wiring = Wiring {
        first_step,
        ..on_the_plan()
    };
    let mut role = Role::start_with(&db, &relays, OCT_1, wiring).await;
    covered(&mut role, &db, r, OCT_1).await;
    role.stop().await;
    let order: Vec<(bool, u64)> = db
        .clickhouse()
        .query(
            "SELECT JSONExtractBool(filter, 'audit'), JSONExtractUInt(filter, 'since') FROM sessions FINAL \
             WHERE relay = ? AND method = 'neg' AND (JSONExtractBool(filter, 'audit') \
               OR JSONExtractUInt(filter, 'until') < ?) ORDER BY id",
        )
        .bind(r.0)
        .bind(DEC_1)
        .fetch_all()
        .await
        .unwrap();
    assert_eq!(order[..2], [(true, DEC_1), (false, NOV_1)], "{order:?}");
}

// Property: a session of history over several months is a pass over each of them, so none is audited again at once: a day
// after history went down to 2023-06, in sessions of 1, 2 and 4 months, the first audit is of 2023-12, the month of the
// clock, and so is the first one of a new start, which reads the sessions from the record. Source of truth:
// docs/spec/collect.md#audit-schedule (one that began over 30 days ago waits a week); `sessions FINAL`.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn one_session_is_a_pass_over_its_months() {
    let db = TempDb::new().await;
    let net = replay(
        one_a_month(),
        Vec::new(),
        ReplayClass::Nip77(Nip77::default()),
    )
    .await;
    let relays = vec![fronted(&db, net.addr(0).port(), Class::Nip77).await];
    let r = relays[0].0;
    let since = HISTORY[4];
    let mut role = Role::start_with(&db, &relays, since, on_the_plan()).await;
    covered(&mut role, &db, r, since).await;
    let of_history = super::asks::rows(&db, r).await;
    let longest = of_history
        .iter()
        .map(|&(.., t_from, t_to)| Window { t_from, t_to }.month_count());
    assert_eq!(longest.max(), Some(4), "{of_history:?}");
    role.skip(DAY);
    audited(&mut role, &db, r, 1).await;
    let steps = role.steps();
    role.stop().await;
    let first = audits(&db, r).await.len();
    let wiring = Wiring {
        first_step: steps + DAY,
        ..on_the_plan()
    };
    let mut role = Role::start_with(&db, &relays, since, wiring).await;
    audited(&mut role, &db, r, first + 1).await;
    role.stop().await;
    let audits = audits(&db, r).await;
    assert!(audits.iter().all(|a| a.covered.0 == DEC_1), "{audits:?}");
}

// Property: while history has a backlog on some relay, the audits of all relays together take at most half of the history
// pool, those that run already too, and the backlog gets its place in the same step; with no backlog they take the whole
// pool. Every month of 6 relays is due, as after the first start of a version that audits: walks covered them. Source of
// truth: docs/spec/collect.md#audit-schedule; the pool of 4 places, set here.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn audits_leave_half_of_the_pool() {
    for (from, audits, history) in [(NOV_1, 2, 1), (OCT_1, 4, 0)] {
        let db = TempDb::new().await;
        let net = bigbrotr_replay::Server::spawn(Config {
            corpus: one_a_month(),
            relays: 7,
            rate: Rate::off(),
            hostile: Vec::new(),
            classes: vec![ReplayClass::Nip77(Nip77::default()); 7],
            served_log: None,
        })
        .await
        .unwrap();
        let (mut runner, _reports, relays) = asks::runner_alone(&db, &net, Some(OCT_1)).await;
        for (n, relay) in (1..).zip(&relays) {
            asks::write_class(&db, *relay, Class::Nip77).await;
            let from = if n == 7 { from } else { OCT_1 };
            let by_pages = (START_S, SessionMethod::Req);
            asks::covered_by(&db, n, *relay, &[(from, START_S)], by_pages).await;
        }
        runner.parts.follow = Sockets {
            live: 0,
            history: 4,
        }
        .follow();
        runner.setup.clock = Arc::new(|| UNIX_EPOCH + Duration::from_secs(START_S));
        runner.parts.credit.set(64 << 20);
        for step in 1..=2 {
            asks::whole_step(&mut runner).await;
            let of = |audit: bool| {
                let runs = runner.runs.values();
                runs.filter(|r| r.revisit.as_ref().is_some_and(Revisit::is_audit) == audit)
                    .count()
            };
            assert_eq!((of(true), of(false)), (audits, history), "step {step}");
        }
        for a in read_actors(&runner.parts.actors).values() {
            a.stop(Stop::Removed);
        }
    }
}

// Property: an audit whose check of the have ids got no answer about them (`CLOSED auth-required:`) writes no `gone` row
// and no horizon, and has `compared` 0: the relay hides one id that it holds and lost another one, and nothing tells the
// two apart. Hostile: the relay. Oracles: the events that it holds; docs/spec/collect.md#audit, #spot-checks ("Not
// checkable").
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn an_unchecked_have_list_proves_nothing() {
    let db = TempDb::new().await;
    let at = |i: u64| DEC_1 + DAY_S + 60 * i;
    let holds: Vec<Event> = (0..12).map(|i| shown_at(at(i))).collect();
    let (hides, first) = (hidden_at(at(21)), hidden_at(at(0) - 600));
    let corpus = holds.iter().chain([&hides, &first]).cloned().collect();
    let hide = Hostile::HideFromSet { broad_req: false };
    let net = replay(corpus, vec![hide], ReplayClass::Nip77(Nip77::default())).await;
    let port = front(net.addr(0), move |text| {
        if by_id(text) {
            closed(text, "auth-required: sign in to read by id")
        } else {
            Up::Pass(text.to_owned())
        }
    })
    .await;
    let relays = vec![fronted(&db, port, Class::Nip77).await];
    let r = relays[0].0;
    let known: Vec<(&Event, RelayId)> = (holds.iter().chain([&hides, &first]))
        .map(|e| (e, r))
        .collect();
    given(&db, &known).await;
    let mut role = Role::start_with(&db, &relays, DEC_1, on_the_plan()).await;
    covered(&mut role, &db, r, DEC_1).await;
    role.skip(DAY);
    audited(&mut role, &db, r, 1).await;
    role.stop().await;
    let audits = audits(&db, r).await;
    let gone = transitions(&db, r, "gone").await;
    assert_eq!((gone, horizons(&db, r).await), (vec![], vec![]));
    assert!(audits.iter().all(|a| a.compared == 0), "{audits:?}");
}

// Property: an id of a kind that history does not ask, here an ephemeral one that live gave, gets no `gone` row and makes
// no horizon. Oracles: docs/spec/data.md#silence, the line of the kind; docs/spec/config.md#kinds.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_kind_not_asked_is_not_gone() {
    let db = TempDb::new().await;
    let at = |i: u64| DEC_1 + DAY_S + 60 * i;
    let holds: Vec<Event> = (0..12).map(|i| shown_at(at(i))).collect();
    let mut short = of_kinds(&[20_001], at(0) - 600);
    short.extend(of_kinds(&[20_001], at(5) + 1));
    let net = replay(
        holds.clone(),
        Vec::new(),
        ReplayClass::Nip77(Nip77::default()),
    )
    .await;
    let relays = vec![fronted(&db, net.addr(0).port(), Class::Nip77).await];
    let r = relays[0].0;
    let known: Vec<(&Event, RelayId)> = holds.iter().map(|e| (e, r)).collect();
    given(&db, &known).await;
    let before = i64::try_from((START_S - HOUR_S) * 1_000).unwrap();
    let live: Vec<_> = short.iter().map(|e| (e, r, before)).collect();
    sightings_given(&db, &live, Method::Live).await;
    let mut role = Role::start_with(&db, &relays, DEC_1, on_the_plan()).await;
    covered(&mut role, &db, r, DEC_1).await;
    role.skip(DAY);
    audited(&mut role, &db, r, 1).await;
    role.stop().await;
    let gone = transitions(&db, r, "gone").await;
    assert_eq!((gone, horizons(&db, r).await), (vec![], vec![]));
}

// Property: an audit whose have list has versions alone, here the newest list of an author, writes no `gone` row and no
// horizon, as no check asks a version by id; `compared` is the size of the local set. The next audit, whose have list
// has a note too, writes the row of both, and the horizon counts both when the relay holds nothing as old. Oracles: the
// events that the relay holds and lost; docs/spec/collect.md#audit, #spot-checks ("Only kinds without versions").
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn versions_alone_are_not_gone() {
    let db = TempDb::new().await;
    let at = |i: u64| DEC_1 + DAY_S + 60 * i;
    let holds: Vec<Event> = (0..12).map(|i| shown_at(at(i))).collect();
    let list = |of: usize, at: u64| {
        let keys = fixtures::keys();
        fixtures::signed(&keys[of], at, Kind(10_002), Vec::new(), String::new())
    };
    let (above, below) = (list(0, at(30)), list(1, at(0) - 60));
    let notes = [shown_at(at(31)), shown_at(at(0) - 30)];
    let net = replay(
        holds.clone(),
        Vec::new(),
        ReplayClass::Nip77(Nip77::default()),
    )
    .await;
    let relays = vec![fronted(&db, net.addr(0).port(), Class::Nip77).await];
    let r = relays[0].0;
    let known: Vec<(&Event, RelayId)> = (holds.iter().chain([&above, &below]))
        .map(|e| (e, r))
        .collect();
    given(&db, &known).await;
    let mut role = Role::start_with(&db, &relays, DEC_1, on_the_plan()).await;
    covered(&mut role, &db, r, DEC_1).await;
    role.skip(DAY);
    audited(&mut role, &db, r, 1).await;
    let first = audits(&db, r).await[0].clone();
    assert_eq!((first.status.as_str(), first.compared), ("ok", 14));
    let gone = transitions(&db, r, "gone").await;
    assert_eq!((gone, horizons(&db, r).await), (vec![], vec![]));

    let notes: Vec<_> = notes.iter().map(|e| (e, r)).collect();
    given(&db, &notes).await;
    role.skip(DAY);
    audited(&mut role, &db, r, 2).await;
    role.stop().await;
    let second = audits(&db, r).await[1].id;
    let gone: Vec<(String, u64)> = (sorted(&[&above, notes[0].0]).into_iter())
        .map(|id| (id, second))
        .collect();
    assert_eq!(transitions(&db, r, "gone").await, gone);
    assert_eq!(horizons(&db, r).await, [(DEC_1, at(0), 2, second)]);
}

// Property: an event that only an authenticated session got is not gone by an anonymous audit. Oracle:
// docs/spec/collect.md#audit ("with the same access as the sightings they refer to").
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn what_auth_alone_gave_is_not_gone() {
    let db = TempDb::new().await;
    let at = |i: u64| DEC_1 + DAY_S + 60 * i;
    let holds: Vec<Event> = (0..12).map(|i| shown_at(at(i))).collect();
    let secret = shown_at(at(30));
    let net = replay(
        holds.clone(),
        Vec::new(),
        ReplayClass::Nip77(Nip77::default()),
    )
    .await;
    let relays = vec![fronted(&db, net.addr(0).port(), Class::Nip77).await];
    let r = relays[0].0;
    let known: Vec<(&Event, RelayId)> = holds.iter().map(|e| (e, r)).collect();
    given(&db, &known).await;
    given(&db, &[(&secret, elsewhere(&db).await)]).await;
    announced_to_auth(&db, r, &secret).await;
    let mut role = Role::start_with(&db, &relays, DEC_1, on_the_plan()).await;
    covered(&mut role, &db, r, DEC_1).await;
    role.skip(DAY);
    audited(&mut role, &db, r, 1).await;
    role.stop().await;
    assert_eq!(transitions(&db, r, "gone").await, vec![]);
}

// Property: what `prune --author` and `prune --id` removed is no removal by the relay, which still lists it. An audit saw
// it there before; the next one brings nothing of it back, and writes no `gone` row and no horizon for it. The relay
// document has no horizon, and the statistics of the month have the one event that the relay did drop. The audits end
// `ok` over the month, and an event of another author that the relay got since then comes in. Sources of truth: the events that the relay holds and dropped; docs/spec/data.md#stays-removed; the record,
// read with SQL of this test.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_pruned_author_stays_removed() {
    let db = TempDb::new().await;
    let at = |i: u64| DEC_1 + DAY_S + 60 * i;
    let author = &fixtures::keys()[1];
    let of = |i: u64| fixtures::signed(author, at(i), Kind(1), Vec::new(), format!("bad {i}"));
    let mut bad: Vec<Event> = (0..5).map(of).collect();
    let holds: Vec<Event> = (10..22).map(|i| shown_at(at(i))).collect();
    let (named, dropped) = (shown_at(at(30)), shown_at(at(25)));
    let corpus: Vec<Event> = holds.iter().chain(&bad).chain([&named]).cloned().collect();
    let net = replay(corpus, Vec::new(), ReplayClass::Nip77(Nip77::default())).await;
    let relays = vec![fronted(&db, net.addr(0).port(), Class::Nip77).await];
    let r = relays[0].0;
    given(&db, &[(&dropped, r)]).await;
    let mut role = Role::start_with(&db, &relays, DEC_1, on_the_plan()).await;
    covered(&mut role, &db, r, DEC_1).await;
    role.skip(DAY);
    audited(&mut role, &db, r, 1).await;
    let first_step = role.steps();
    role.stop().await;
    let removals = [
        prune::Action::Author(bad[0].pubkey),
        prune::Action::Id(named.id),
    ];
    bad.push(named);
    let ids: Vec<String> = bad.iter().map(|e| hex::encode(e.id.0)).collect();
    let held = async |table: &str, ids: &[String]| -> u64 {
        db.clickhouse()
            .query(&format!(
                "SELECT uniqExact(id) FROM {table} WHERE has(?, lower(hex(id)))"
            ))
            .bind(ids)
            .fetch_one()
            .await
            .unwrap()
    };
    let of_bad = async || (held("events", &ids).await, held("sightings", &ids).await);
    assert_eq!(of_bad().await, (6, 6));
    for action in removals {
        let name = action.name();
        let done = prune::apply(db.store(), action, Some(&name), false).await;
        done.unwrap();
    }
    let late = shown_at(at(31));
    net.publish(0, late.clone());
    let wiring = Wiring {
        first_step: first_step + DAY,
        ..on_the_plan()
    };
    let mut role = Role::start_with(&db, &relays, DEC_1, wiring).await;
    audited(&mut role, &db, r, 2).await;
    role.stop().await;
    assert_eq!(of_bad().await, (0, 0));
    assert_eq!(held("events", &[hex::encode(late.id.0)]).await, 1);
    let audits = audits(&db, r).await;
    let two = [&audits[0], &audits[1]].map(|a| (a.status.as_str(), a.compared, a.covered.0));
    assert_eq!(two, [("ok", 19, DEC_1), ("ok", 12, DEC_1)]);
    let gone = transitions(&db, r, "gone").await;
    assert_eq!(gone, [(hex::encode(dropped.id.0), audits[0].id)]);
    assert_eq!(horizons(&db, r).await, []);

    canon_loader(&db).await;
    let url = db.postgres_url();
    let closed = SystemTime::now() + Duration::from_secs(2 * DAY_S);
    let first = ["current", "deletion", "relay_day", "relay_kind_month"];
    for tables in [&first[..], &["relay_removal_month"]] {
        let run = statistics::run(job(&db, &url), tables, Removed::Keep, closed, 1_000_000_u64);
        let ran = run.await.unwrap().unwrap();
        assert!(ran.failed.is_empty(), "{:?}", ran.failed);
    }
    let q = reader(&db).await;
    let ask = RelayAsk {
        url: relays[0].1.clone(),
        range: Range::month(202_312),
        as_of: None,
    };
    let of_month = stats::relay(&q, &ask, Budget::OPERATOR).await.unwrap();
    let months = of_month.removals.unwrap();
    assert_eq!(months.len(), 1, "{months:?}");
    let by = &months[0];
    assert_eq!(by.deleted, Some(0), "{by:?}");
    let causes = [by.retention, by.superseded, by.expired, by.unexplained];
    assert_eq!((causes, by.back), ([0, 0, 0, 1], 0), "{by:?}");
    let keeps = q.relay(&ask.url, Budget::OPERATOR).await.unwrap().keeps;
    let keeps = keeps.unwrap();
    assert!(keeps.audited_ms.is_some(), "{keeps:?}");
    assert_eq!((keeps.horizon_s, keeps.kinds), (None, vec![]));
}

/// The core as the reader of `db`, for a collect that reads every relay.
async fn reader(db: &TempDb) -> Query {
    let collect = Collect {
        runs: true,
        networks: bigbrotr_core::url::Network::ALL.to_vec(),
        own_hosts: OwnHosts::default(),
        relays: Relays::Discovered,
    };
    let source = Source {
        name: None,
        npub: None,
    };
    let store = db.store_as(&db.reader().await).await;
    let coordination = Coordination::connect(&db.postgres_url()).await.unwrap();
    let core = Query::new(
        store,
        coordination,
        collect,
        KindPolicy::all(Level::Full),
        source,
    );
    core.await.unwrap()
}

// Property: a relay that drops a kind goes on dropping it: the few ids of the kind that it lost since the audit that
// found the horizon of the kind are below the next horizon, and no holes. Oracles: the events that the relay holds and
// lost; docs/spec/data.md#transitions ("The horizon of a kind").
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_horizon_of_a_kind_goes_on() {
    let db = TempDb::new().await;
    canon_loader(&db).await;
    let t = DEC_1 + 3 * DAY_S;
    let holds: Vec<Event> = (0..12).map(|i| shown_at(DEC_1 + 600 * i)).collect();
    let first = of_kinds(&[16; 12], t);
    let later = of_kinds(&[16; 5], t + 100);
    let class = ReplayClass::Nip77(Nip77::default());
    let net = replay(holds.clone(), Vec::new(), class).await;
    let relays = vec![fronted(&db, net.addr(0).port(), Class::Nip77).await];
    let r = relays[0].0;
    let known: Vec<(&Event, RelayId)> = holds.iter().chain(&first).map(|e| (e, r)).collect();
    given(&db, &known).await;
    let mut role = Role::start_with(&db, &relays, DEC_1, on_the_plan()).await;
    covered(&mut role, &db, r, DEC_1).await;
    role.skip(DAY);
    audited(&mut role, &db, r, 1).await;
    // The relay gave 5 more of the kind the day after, and holds none of them any more.
    let after = i64::try_from((START_S + DAY_S + DAY_S / 2) * 1_000).unwrap();
    let copies: Vec<_> = later.iter().map(|e| (e, r, after)).collect();
    sightings_given(&db, &copies, Method::Neg).await;
    role.skip(DAY);
    audited(&mut role, &db, r, 2).await;
    role.stop().await;
    let rows = horizons(&db, r).await;
    assert_eq!(rows[0].2, 12);
    assert_eq!(transitions(&db, r, "gone").await, Vec::new());
}

// Property: events that their author let expire are no horizon of their kind: the relay keeps the kind. Oracles: the
// expiration of each event; docs/spec/statistics.md#removal-causes.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn what_expired_is_no_horizon() {
    let db = TempDb::new().await;
    canon_loader(&db).await;
    let t = DEC_1 + 3 * DAY_S;
    let holds: Vec<Event> = (0..12).map(|i| shown_at(DEC_1 + 600 * i)).collect();
    let key = &fixtures::keys()[0];
    let expired: Vec<Event> = (0..12)
        .map(|i| {
            let tags = vec![vec!["expiration".to_owned(), (t + i + 60).to_string()]];
            fixtures::signed(key, t + i, Kind(16), tags, String::new())
        })
        .collect();
    let class = ReplayClass::Nip77(Nip77::default());
    let net = replay(holds.clone(), Vec::new(), class).await;
    let relays = vec![fronted(&db, net.addr(0).port(), Class::Nip77).await];
    let r = relays[0].0;
    let known: Vec<(&Event, RelayId)> = holds.iter().chain(&expired).map(|e| (e, r)).collect();
    given(&db, &known).await;
    let mut role = Role::start_with(&db, &relays, DEC_1, on_the_plan()).await;
    covered(&mut role, &db, r, DEC_1).await;
    role.skip(DAY);
    audited(&mut role, &db, r, 1).await;
    role.stop().await;
    assert_eq!(horizons(&db, r).await, Vec::new());
    assert_eq!(transitions(&db, r, "gone").await.len(), 12);
}

// Property: an event that expired before the relay said what it holds is no loss: the cause of its `gone` row is `expired`,
// also when it expired while the audit ran. Oracles: the expiration of each event and the end of the audit in
// `sessions FINAL`; docs/spec/statistics.md#removal-causes.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn what_expires_during_an_audit_is_no_loss() {
    let db = TempDb::new().await;
    canon_loader(&db).await;
    let t = DEC_1 + 3 * DAY_S;
    let holds: Vec<Event> = (0..12).map(|i| shown_at(DEC_1 + 600 * i)).collect();
    let key = &fixtures::keys()[0];
    let first = START_S + DAY_S;
    let lost: Vec<(Event, u64)> = (0..288)
        .map(|i| {
            let at = first + 300 * i;
            let tags = vec![vec!["expiration".to_owned(), at.to_string()]];
            (
                fixtures::signed(key, t + i, Kind(1), tags, String::new()),
                at,
            )
        })
        .collect();
    let class = ReplayClass::Nip77(Nip77::default());
    let net = replay(holds.clone(), Vec::new(), class).await;
    let relays = vec![fronted(&db, net.addr(0).port(), Class::Nip77).await];
    let r = relays[0].0;
    let known: Vec<(&Event, RelayId)> = holds
        .iter()
        .chain(lost.iter().map(|(e, _)| e))
        .map(|e| (e, r))
        .collect();
    given(&db, &known).await;
    let mut role = Role::start_with(&db, &relays, DEC_1, on_the_plan()).await;
    covered(&mut role, &db, r, DEC_1).await;
    role.skip(DAY);
    audited(&mut role, &db, r, 1).await;
    role.stop().await;
    assert_eq!(horizons(&db, r).await, Vec::new());
    let (started, ended): (i64, i64) = db
        .clickhouse()
        .query(
            "SELECT toUnixTimestamp64Milli(started), toUnixTimestamp64Milli(ended) FROM sessions FINAL \
             WHERE id = ?",
        )
        .bind(audits(&db, r).await[0].id)
        .fetch_one()
        .await
        .unwrap();
    // Each row has both times of its session.
    let rows: Vec<(i64, i64, u64)> = db
        .clickhouse()
        .query(
            "SELECT toUnixTimestamp64Milli(at), toUnixTimestamp64Milli(ended), count() FROM transitions FINAL \
             GROUP BY ALL",
        )
        .fetch_all()
        .await
        .unwrap();
    assert_eq!(rows, [(started, ended, 288)]);
    let causes: Vec<(String, String)> = db
        .clickhouse()
        .query(&format!(
            "SELECT lower(hex(id)), toString(cause) FROM gone_causes(a = {DEC_1}, b = {}, i = '{}', j = '{}', d1 = 0, d2 = 65535)",
            t + 1_000,
            "00".repeat(32),
            "ff".repeat(32)
        ))
        .fetch_all()
        .await
        .unwrap();
    let causes: BTreeMap<String, String> = causes.into_iter().collect();
    assert_eq!(causes.len(), 288);
    let passed = |at: u64| i64::try_from(at * 1_000).unwrap() <= ended;
    let during = lost
        .iter()
        .filter(|(_, at)| passed(*at) && i64::try_from(at * 1_000).unwrap() > started);
    assert!(during.count() > 0, "none expired while the audit ran");
    let wrong: Vec<(u64, &str)> = lost
        .iter()
        .filter(|(_, at)| passed(*at))
        .map(|(e, at)| (*at, causes[&hex::encode(e.id.0)].as_str()))
        .filter(|(_, cause)| *cause != "expired")
        .collect();
    assert_eq!(wrong, [], "{started} to {ended}");
}

// Property: a relay that kept the events that their author asked to delete, and that later drops the kind whole, has the
// horizon of the kind, also when an audit can not ask for each of them: one that waits for its turn is not an event that
// the relay holds, and no other event of the kind is a hole for it. Oracles: the relay holds none of the kind;
// docs/spec/data.md#transitions ("The horizon of a kind"); `retention`, `transitions` and `samples`, read with SQL of
// these tests.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_target_that_waits_ends_no_horizon() {
    let db = TempDb::new().await;
    canon_loader(&db).await;
    // Below the 48 h of the hourly revisits: one of them would ask some of the targets before the audit.
    let t = DEC_1 + DAY_S;
    let holds: Vec<Event> = (0..12).map(|i| shown_at(DEC_1 + 600 * i)).collect();
    let targets = of_kinds(&[16; 25], t);
    let others = of_kinds(&[16; 15], t + 100);
    let class = ReplayClass::Nip77(Nip77::default());
    let net = replay(holds.clone(), Vec::new(), class).await;
    let relays = vec![fronted(&db, net.addr(0).port(), Class::Nip77).await];
    let r = relays[0].0;
    let known: Vec<(&Event, RelayId)> = (holds.iter().chain(&targets).chain(&others))
        .map(|e| (e, r))
        .collect();
    given(&db, &known).await;
    let mut role = Role::start_with(&db, &relays, DEC_1, on_the_plan()).await;
    covered(&mut role, &db, r, DEC_1).await;
    // Each was served by id after the request to delete it.
    let served: Vec<String> = (targets.iter())
        .map(|e| {
            let (id, at) = (hex::encode(e.id.0), e.created_at);
            format!("({}, 1, unhex('{id}'), {at}, 16, 'deleted_target', 'served', toDateTime64({START_S}, 3), 20000)", r.0)
        })
        .collect();
    let served = format!("INSERT INTO samples VALUES {}", served.join(", "));
    db.clickhouse().query(&served).execute().await.unwrap();
    role.skip(DAY);
    audited(&mut role, &db, r, 1).await;
    role.stop().await;

    let audit = audits(&db, r).await[0].clone();
    assert_eq!(audit.status, "ok");
    let asked = "SELECT count() FROM samples WHERE relay = ? AND session = ? AND outcome = 'not_served' AND claim = 'deleted_target'";
    let asked = db.clickhouse().query(asked).bind(r.0).bind(audit.id);
    assert_eq!(asked.fetch_one::<u64>().await.unwrap(), 20);
    let rows: Vec<(u64, u64)> = (horizons(&db, r).await.iter())
        .map(|&(_, t_min, _, session)| (t_min, session))
        .collect();
    assert_eq!(rows, [(audit.covered.1, audit.id)]);
    assert_eq!(transitions(&db, r, "gone").await, Vec::new());
}

/// The request to delete `targets`, one that `Hostile::HideFromSet` does not leave out.
fn listed_deletion(targets: &[&Event]) -> Event {
    let newest = targets.iter().map(|e| e.created_at).max().unwrap();
    let at = newest + 60..;
    at.map(|at| deletion(0, at, targets))
        .find(|e| !hidden(e))
        .unwrap()
}

/// A relay of `class` that leaves the hidden events of `corpus` out of its lists and serves them by id, and `drops` once
/// `dropped` is set.
async fn hiding(
    db: &TempDb,
    corpus: Vec<Event>,
    (class, of): (ReplayClass, Class),
    drops: &Event,
    dropped: &Arc<AtomicBool>,
) -> (bigbrotr_replay::Handle, (RelayId, RelayUrl)) {
    let broad_req = matches!(of, Class::Paged);
    let net = replay(corpus, vec![Hostile::HideFromSet { broad_req }], class).await;
    let (id, dropped) = (hex::encode(drops.id.0), Arc::clone(dropped));
    let port = front(net.addr(0), move |text| {
        // It has no event of the other id.
        let asked = match dropped.load(Ordering::Relaxed) {
            true => text.replace(&id, &"f".repeat(64)),
            false => text.to_owned(),
        };
        Up::Pass(asked)
    })
    .await;
    (net, fronted(db, port, of).await)
}

/// Waits until the record has `n` answers of `relay` for targets of deletion requests.
async fn answers(role: &mut Role, db: &TempDb, relay: RelayId, n: usize) {
    role.until(format!("{n} answers"), || async {
        targets_of(db, relay).await.len() >= n
    })
    .await;
}

// Property: a relay that leaves a deleted event out of its NIP-77 set and still serves it by id has it: no session says
// that it is gone, the audits of the next days ask it again by id and end `ok`, and one says that it is gone once the
// relay does not serve it either. An event that the record says removed and that the relay serves when it is asked for as
// a target is back. An event that the relay deleted is gone. Hostile: the relay leaves out of its set what it holds.
// Oracles: the events that the relay serves by id; `transitions`, `samples`, `sessions FINAL` and `bb.presence`, read with
// SQL of these tests; docs/spec/collect.md#spot-checks ("Deleted targets").
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_deleted_event_that_is_served_is_not_gone() {
    let db = TempDb::new().await;
    canon_loader(&db).await;
    let at = |i: u64| DEC_1 + 2 * DAY_S + 60 * i;
    let holds: Vec<Event> = (0..12).map(|i| shown_at(at(i))).collect();
    let (served, returned, deleted) = (hidden_at(at(20)), hidden_at(at(21)), hidden_at(at(22)));
    let request = listed_deletion(&[&served, &returned, &deleted]);
    let corpus: Vec<Event> = (holds.iter().chain([&served, &returned, &request]))
        .cloned()
        .collect();
    let dropped = Arc::new(AtomicBool::new(false));
    let class = (ReplayClass::Nip77(Nip77::default()), Class::Nip77);
    let (_net, relay) = hiding(&db, corpus, class, &served, &dropped).await;
    let (r, url) = relay.clone();
    let known: Vec<(&Event, RelayId)> = (holds.iter())
        .chain([&served, &returned, &deleted])
        .map(|e| (e, r))
        .collect();
    given_before(&db, &known, 2 * HOUR_S).await;
    given(&db, &[(&request, r)]).await;
    // An audit between the request and the first session that asks for its targets did not find it.
    let gone = format!(
        "INSERT INTO transitions (created_at, id, relay, at, state, session) \
         VALUES ({}, unhex('{}'), {}, toDateTime64({}, 3), 'gone', 1)",
        returned.created_at,
        hex::encode(returned.id.0),
        r.0,
        START_S - HOUR_S / 2,
    );
    db.clickhouse().query(&gone).execute().await.unwrap();

    let mut role = Role::start_with(&db, &[relay], DEC_1, on_the_plan()).await;
    covered(&mut role, &db, r, DEC_1).await;
    answers(&mut role, &db, r, 3).await;
    for n in 1..=2 {
        role.skip(DAY);
        audited(&mut role, &db, r, n).await;
        answers(&mut role, &db, r, 3 + 2 * n).await;
    }
    let ids = async |state: &str| -> Vec<String> {
        let rows = transitions(&db, r, state).await;
        rows.into_iter().map(|(id, _)| id).collect()
    };
    assert_eq!(ids("gone").await, sorted(&[&returned, &deleted]));
    assert_eq!(ids("back").await, sorted(&[&returned]));
    for (e, says) in [
        (&served, "served"),
        (&returned, "served"),
        (&deleted, "absent"),
    ] {
        assert_eq!(super::neg::presence(&db, &url, &e.id).await, says);
    }
    dropped.store(true, Ordering::Relaxed);
    role.skip(DAY);
    let id = hex::encode(served.id.0);
    role.until("the event is gone", || async {
        let gone = transitions(&db, r, "gone").await;
        gone.iter().any(|(of, _)| *of == id)
    })
    .await;
    role.stop().await;

    let audits = audits(&db, r).await;
    assert!(audits.iter().all(|a| a.status == "ok"), "{audits:?}");
    ends_ok(&db, r).await;
    let gone = transitions(&db, r, "gone").await;
    // The reads above can take longer than a day of the plan, so it is not always the third one.
    let says = |a: &Audit| gone.contains(&(id.clone(), a.id));
    let before = audits.iter().position(says).unwrap();
    assert!(before >= 2, "{audits:?}");
    assert_eq!(gone.len(), 3);
    assert_eq!(horizons(&db, r).await, Vec::new());
    assert_eq!(super::neg::presence(&db, &url, &served.id).await, "absent");
    let of = |e: &Event| {
        let rows = targets_of(&db, r);
        let id = e.id;
        async move {
            let rows = rows.await.into_iter().filter(|(of, _)| *of == id);
            rows.map(|(_, outcome)| outcome).collect::<Vec<_>>()
        }
    };
    let mut of_served = of(&served).await;
    of_served.sort();
    // The first session, then each audit up to the one that says it.
    let mut want = vec!["served"; 1 + before];
    want.insert(0, "not_served");
    assert_eq!(of_served, want);
    assert_eq!(of(&deleted).await, ["not_served"]);
}

// Property: a walk that misses a deleted event which its relay served by id asks it again as a target and ends `ok`, and
// writes its `gone` row when the relay does not serve it by id any more. Hostile: the relay leaves out of its pages what it
// holds. Oracles: the events that the relay serves by id; `transitions`, `samples` and `sessions FINAL`, read with SQL of
// these tests; docs/spec/collect.md#spot-checks ("Deleted targets").
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_walk_asks_for_a_deleted_event_again() {
    let db = TempDb::new().await;
    canon_loader(&db).await;
    // In the hour that the walk of the next day asks again.
    let at = |i: u64| START_S - HOUR_S + 30 + 30 * i;
    let (served, lost) = (hidden_at(at(0)), hidden_at(at(1)));
    let request = listed_deletion(&[&served, &lost]);
    let dropped = Arc::new(AtomicBool::new(false));
    let corpus = vec![
        shown_at(at(2)),
        served.clone(),
        lost.clone(),
        request.clone(),
    ];
    let class = (ReplayClass::Paged, Class::Paged);
    let (_net, relay) = hiding(&db, corpus, class, &lost, &dropped).await;
    let r = relay.0;
    // The first session of the walk asks the targets of a request that the relay gave over an hour before it.
    given_before(&db, &[(&served, r), (&lost, r)], HOUR_S + 120).await;
    given_before(&db, &[(&request, r)], HOUR_S + 60).await;
    let mut role = Role::start_with(&db, &[relay], DEC_1, on_the_plan()).await;
    covered(&mut role, &db, r, DEC_1).await;
    answers(&mut role, &db, r, 2).await;
    assert_eq!(transitions(&db, r, "gone").await, Vec::new());
    dropped.store(true, Ordering::Relaxed);
    role.skip(DAY);
    answers(&mut role, &db, r, 4).await;
    role.stop().await;

    ends_ok(&db, r).await;
    let gone = transitions(&db, r, "gone").await;
    assert_eq!(gone.len(), 1);
    assert_eq!(gone[0].0, hex::encode(lost.id.0));
    let mut rows = targets_of(&db, r).await;
    rows.sort();
    let says = |e: &Event, outcome: &str| (e.id, outcome.to_owned());
    let mut want = [
        says(&served, "served"),
        says(&served, "served"),
        says(&lost, "served"),
        says(&lost, "not_served"),
    ];
    want.sort();
    assert_eq!(rows, want);
}
