//! What the silence of a relay proves is one rule (docs/spec/data.md#silence), and each place that uses it gives the
//! same answer.

use bigbrotr_core::{Access, Kind};
use bigbrotr_net::actor::{CheckedId, IdOutcome};
use bigbrotr_replay::fixtures;
use bigbrotr_store::coverage::{CoverageAt, Held};
use bigbrotr_store::dedupe;

use super::super::super::removals;
use super::super::super::scheduler::samples;
use super::super::super::spot::{AskedKinds, Named, Sampled, Stretch, Targets};
use super::neg::presence;
use super::spot::elsewhere;
use super::*;
use crate::metrics::SpotKind;

/// What a relay of its own says of the event of the case: a session that did not get it, and the horizon of its audit.
struct Case {
    name: &'static str,
    kind: u16,
    method: &'static str,
    status: &'static str,
    /// What the session covered.
    written: (u64, u64),
    /// The notes of its filter.
    note: String,
    skipped: Vec<(u16, u16)>,
    /// It names the second of the event as saturated; the event as not served.
    saturated: bool,
    unserved: bool,
    /// The record holds a newer version.
    replaced: bool,
    /// The kinds of which a horizon above the event says nothing.
    horizon: Option<Vec<(u16, u16)>>,
    /// The relay gave the event before.
    given: bool,
    /// The silence proves that the relay does not hold the event.
    proves: bool,
    /// The relay counts in `relays_covered` of the month and the kind; `None`: the line is of one id, one second or one
    /// version, and the denominators of a month do not know it.
    covers: Option<bool>,
}

impl Case {
    fn new(name: &'static str, kind: u16, proves: bool) -> Case {
        Case {
            name,
            kind,
            method: "neg",
            status: "ok",
            written: (NOV_1, DEC_1),
            note: String::new(),
            skipped: Vec::new(),
            saturated: false,
            unserved: false,
            replaced: false,
            horizon: None,
            given: false,
            proves,
            covers: Some(proves),
        }
    }

    /// The relay gave a note before, and the horizon says nothing of the kinds `skipped`.
    fn horizon(name: &'static str, skipped: &[(u16, u16)], proves: bool) -> Case {
        Case {
            horizon: Some(skipped.to_vec()),
            given: true,
            covers: Some(!proves),
            ..Case::new(name, 1, proves)
        }
    }
}

/// At least one case for each line of the table of docs/spec/data.md#silence, and what it says of the event.
fn cases() -> Vec<Case> {
    let empty = (DEC_1, DEC_1);
    vec![
        Case::new("covered", 1, true),
        Case {
            method: "req",
            ..Case::new("covered by a walk", 1, true)
        },
        Case {
            written: (NOV_1, NOV_1 + 86_400),
            status: "interrupted",
            method: "req",
            ..Case::new("the window ends below the event", 1, false)
        },
        Case {
            written: empty,
            status: "inconsistent",
            ..Case::new("two answers do not agree", 1, false)
        },
        Case {
            method: "req",
            status: "saturated",
            saturated: true,
            covers: None,
            ..Case::new("a saturated second", 1, false)
        },
        Case {
            note: r#","skipped":[[1,1]]"#.to_owned(),
            skipped: vec![(1, 1)],
            ..Case::new("a skipped kind", 1, false)
        },
        Case {
            unserved: true,
            covers: None,
            ..Case::new("an id that the relay named and did not serve", 1, false)
        },
        Case {
            replaced: true,
            covers: None,
            ..Case::new("an old version", 10_002, false)
        },
        Case::new("the newest version", 10_002, true),
        Case::new("a private message", 1_059, false),
        Case::horizon("below the horizon of the relay", &[], true),
        Case::horizon(
            "below the horizon of its kind",
            &[(0, 0), (2, u16::MAX)],
            true,
        ),
        Case::horizon(
            "the horizon of another kind",
            &[(0, 6), (8, u16::MAX)],
            false,
        ),
        // No session that asks a kind leaves such a list, so a month does not know it.
        Case {
            covers: None,
            ..Case::horizon(
                "a horizon that says nothing of its kind",
                &[(1, 1), (30, 40)],
                false,
            )
        },
    ]
}

/// What collect says: an id of its local set that this session did not get is one that the relay no longer holds.
async fn collect_says(store: &Store, holder: RelayId, case: &Case, e: &Event) -> bool {
    let window = Window {
        t_from: case.written.0,
        t_to: case.written.1,
    };
    let stretch = Stretch {
        window,
        started: unix_s(SystemTime::now()),
        saturated: case.saturated.then_some(e.created_at).into_iter().collect(),
        kinds: AskedKinds {
            asked: None,
            skipped: case.skipped.clone(),
        },
        named: Named::walked(case.unserved.then_some((e.id, e.created_at))),
    };
    let mut held = vec![Held {
        id: e.id,
        kind: e.kind,
        created_at: e.created_at,
        copies: 1,
    }];
    stretch.absent(&mut held);
    let ids: Vec<(u64, EventId)> = held.iter().map(|h| (h.created_at, h.id)).collect();
    let claims = (Access::Anon, &stretch.kinds, 0);
    let mut audited = Audited::default();
    audited.holds(window.t_from);
    let proved = removals::gone(store, holder, window, &ids, audited.held, claims);
    let says = !proved.await.unwrap().gone.is_empty();
    assert!(
        says || held.iter().all(|h| !samples::checked(h.kind)),
        "{}: a check would ask an id whose absence says nothing",
        case.name
    );
    says
}

// Property (#2655): the relay holds a target of a deletion request that it serves by id, also one that the record says it
// lost, which is in no have list: the horizon of the audit lies at it and not above it, and an event that is gone from
// after it has a row of its own. A target below the window of the audit moves nothing. Source of truth:
// docs/spec/data.md#transitions ("Horizon", "Holes") and the times written here.
#[tokio::test]
async fn a_served_target_is_held() {
    let db = TempDb::new().await;
    let relay = elsewhere(&db).await;
    let store = db.store_as("collect").await;
    let key = &fixtures::keys()[0];
    let of = |day: u64| {
        fixtures::signed(
            key,
            NOV_1 + day * 86_400,
            Kind(1),
            Vec::new(),
            String::new(),
        )
    };
    let (older, target, lost) = (of(1), of(2), of(3));
    let below = fixtures::signed(key, NOV_1 - 86_400, Kind(1), Vec::new(), String::new());
    let given: Vec<(&Event, RelayId)> = [&older, &target, &lost].map(|e| (e, relay)).into();
    sightings_by_writer(&db, &given).await;

    let mut audited = Audited::default();
    audited.holds(NOV_1 + 4 * 86_400);
    audited.have(older.created_at, older.id);
    audited.have(lost.created_at, lost.id);
    let known = |e: &Event| samples::Known {
        id: e.id,
        kind: e.kind,
        created_at: e.created_at,
    };
    let targets = Targets {
        sampled: Sampled(vec![(
            SpotKind::DeletedTarget,
            vec![known(&target), known(&below)],
        )]),
        to_ms: None,
        served: HashSet::new(),
        missed: HashSet::new(),
        lost: HashSet::from([target.id]),
    };
    let came = [target.id, below.id].map(|id| CheckedId {
        id,
        outcome: IdOutcome::Served,
        asked_ms: 0,
    });
    assert!(!audited.targets(&targets, &came));
    let window = Window {
        t_from: NOV_1,
        t_to: DEC_1,
    };
    let kinds = AskedKinds::default();
    let claims = (Access::Anon, &kinds, 0);
    let proved = removals::gone(&store, relay, window, &audited.have, audited.held, claims);
    let proved = proved.await.unwrap();
    assert_eq!(proved.gone, [(lost.created_at, lost.id)]);
    let horizons: Vec<(u64, u64)> = proved.horizons.iter().map(|h| (h.t_min, h.n)).collect();
    assert_eq!(horizons, [(target.created_at, 1)]);
}

// presence::rule_is_one. Property: what collect samples and marks as gone, the word of `bb.presence` and the
// denominator `relays_covered` give one answer on one table of cases, with a case for each line of the rule. Each case
// is a relay with one closed session over 2023-11 that did not get an event which another relay gave. Restricted: the
// private message. Where the relay gave the event before, a horizon alone proves that it is gone: the word, the local set
// of the next session and the denominator say the same of its kind. Source of truth: the table of
// docs/spec/data.md#silence, and the answer written beside each case.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn rule_is_one() {
    let db = TempDb::new().await;
    let config = "INSERT INTO config_log (at, provenance, levels, since) VALUES (now64(3), 'all', '{\"default\":\"full\"}', 0)";
    db.clickhouse().query(config).execute().await.unwrap();
    let holder = elsewhere(&db).await;
    let collect = db.store_as("collect").await;
    let keys = fixtures::keys();
    let cases = cases();
    let mut relays = Vec::new();
    let mut copies = Vec::new();
    for (case, i) in cases.iter().zip(0_usize..) {
        let url = canonical(&format!("wss://silent{i}.example")).unwrap();
        let relay = db.store().relay_id(&url, "operator").await.unwrap();
        // The copy of the registry that a role makes when it starts.
        let copy = format!(
            "INSERT INTO relays VALUES ({}, '{}', 'clearnet', {}, 1, 0, now64(3), 'operator')",
            relay.0,
            url.as_str(),
            relay.0
        );
        db.clickhouse().query(&copy).execute().await.unwrap();
        relays.push((relay, url));
        // An author for each case with versions: the versions of one replace no other one.
        let key = &keys[if case.replaced { 1 } else { 0 }];
        let at = NOV_1 + 10 * 86_400 + 60 * u64::try_from(i).unwrap();
        let of = |at: u64| {
            let tags = if case.kind == 1_059 {
                vec![vec!["p".to_owned(), "aa".repeat(32)]]
            } else {
                Vec::new()
            };
            fixtures::signed(key, at, Kind(case.kind), tags, String::new())
        };
        copies.push((of(at), case.replaced.then(|| of(at + 1))));
    }
    let given: Vec<(&Event, RelayId)> = (copies.iter())
        .flat_map(|(e, newer)| std::iter::once(e).chain(newer))
        .map(|e| (e, holder))
        .collect();
    sightings_by_writer(&db, &given).await;
    let hour_ago = unix_ms(SystemTime::now()) - 3_600_000;
    let before: Vec<(&Event, RelayId, i64)> = (cases.iter().zip(&relays).zip(&copies))
        .filter(|((case, _), _)| case.given)
        .map(|((_, (relay, _)), (e, _))| (e, *relay, hour_ago))
        .collect();
    sightings_given(&db, &before, Method::Neg).await;
    for (case, (relay, _)) in cases.iter().zip(&relays) {
        let Some(skipped) = &case.horizon else {
            continue;
        };
        let runs: Vec<String> = skipped.iter().map(|(a, b)| format!("({a}, {b})")).collect();
        let sql = format!(
            "INSERT INTO retention (relay, at, session, access, t_from, t_min, n, skipped) \
             VALUES ({}, now64(3), {}, 'anon', {NOV_1}, {DEC_1}, 1, [{}])",
            relay.0,
            1_000 + relay.0,
            runs.join(", ")
        );
        db.clickhouse().query(&sql).execute().await.unwrap();
    }
    let rows: Vec<String> = (cases.iter().zip(&relays))
        .zip(&copies)
        .map(|((case, (relay, _)), (e, _))| {
            let id = hex::encode(e.id.0);
            let saturated = format!(r#","saturated":[{{"second":{},"kinds":[1]}}]"#, e.created_at);
            let note = format!("{}{}", case.note, if case.saturated { &saturated } else { "" });
            let unserved = if case.unserved { format!("unhex('{id}')") } else { String::new() };
            format!(
                "({}, {}, 'anon', '{}', '{{\"since\":{NOV_1},\"until\":{}{note}}}', {}, {}, now64(3) - 60, now64(3), \
                 1, {}, [{unserved}], '{}')",
                1_000 + relay.0,
                relay.0,
                case.method,
                DEC_1 - 1,
                case.written.0,
                case.written.1,
                u8::from(case.unserved),
                case.status
            )
        })
        .collect();
    let sql = format!(
        "INSERT INTO sessions (id, relay, access, method, filter, t_from, t_to, started, ended, found, missing, \
         unserved, status) VALUES {}",
        rows.join(", ")
    );
    db.clickhouse().query_raw(&sql).execute().await.unwrap();

    for ((case, (relay, url)), (e, _)) in cases.iter().zip(&relays).zip(&copies) {
        let name = case.name;
        let word = presence(&db, url, &e.id).await;
        let want = match (case.proves, case.given) {
            (true, _) => "absent",
            (_, true) => "announced",
            _ => "unknown",
        };
        assert_eq!(word, want, "bb.presence: {name}");
        let says = if case.given {
            let of = (*relay, Access::Anon);
            let set = dedupe::relay_ids(&collect, (NOV_1, DEC_1), of, None, usize::MAX).await;
            set.unwrap().ids.unwrap().is_empty()
        } else {
            collect_says(&collect, holder, case, e).await
        };
        assert_eq!(says, case.proves, "collect: {name}");
        // from the windows of the whole time, as `serve` keeps them
        let (all, now) = ((0, u64::MAX), SystemTime::now());
        let windows = CoverageAt::read(db.store(), all, None, now, usize::MAX);
        let windows = windows.await.unwrap().unwrap();
        let month = (NOV_1, DEC_1 - 1);
        let covered = windows.covered(month, &[case.kind], Some(relay.0));
        let covered = covered.unwrap();
        assert_eq!(covered.relays_collected, 1, "{name}");
        if let Some(covers) = case.covers {
            assert_eq!(
                covered.relays_covered,
                u64::from(covers),
                "coverage: {name}"
            );
        }
    }
}
