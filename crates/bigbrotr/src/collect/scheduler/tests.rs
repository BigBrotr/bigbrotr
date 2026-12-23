//! The plan of the scheduler end to end, as tests: `plan::next` picks the windows, the actors walk or reconcile them
//! with replay relays, and the admission stage and the chain write them with the grants of the SQL user `collect`
//! (the wiring of `collect::neg_tests::Harness`).
#![allow(clippy::unwrap_used, clippy::panic)]

use std::collections::{BTreeSet, HashSet};

use bigbrotr_core::url::canonical;
use bigbrotr_core::{Class, Event, EventId, Window};
use bigbrotr_replay::fixtures::synthetic_at;
use bigbrotr_replay::{Config, Nip77, Rate};
use bigbrotr_store::coverage::Held;
use bigbrotr_store::testkit::TempDb;

use super::plan::{self, Assign, CLOSE_AFTER_S, Inputs, Open};
use super::ways::Ways;
use crate::collect::neg_tests::{Harness, ids_of};

/// 2020-01-01 00:00 UTC: the end of partition 0 (docs/spec/data.md#partitions).
const Y2020: u64 = 1_577_836_800;
/// 2020-02-01 and 2020-02-15 00:00 UTC, and 2020-02-06 12:00 UTC.
const FEB_1: u64 = 1_580_515_200;
const FEB_15: u64 = 1_581_724_800;
const FEB_6: u64 = 1_580_990_400;

/// The bounds of each `REQ` filter of the replay request log: `(since, until)`.
fn bounds(reqs: &[bigbrotr_replay::Req]) -> Vec<(Option<u64>, Option<u64>)> {
    reqs.iter()
        .flat_map(|r| r.filters.iter().map(|f| (f.since, f.until)))
        .collect()
}

// Property: history reaches `created_at` 0 in one window. A `paged` and a `nip77` replay relay hold events at
// `created_at` 0, 946,684,800 (2000-01-01), 1,577,836,799 (the last second of 2019) and 2020-02-06; `since = "all"`,
// the clock 2020-02-15. Through `plan::next`, `Handle::history` and the store writer, as the SQL user `collect`, each
// relay gets 3 sessions, all `ok`: 2020-02 to the clock (NIP-77: to 10 minutes before it), 2020-01, and
// `[0, 2020-01-01)`; every replay id is in
// `events`; and no `REQ` of either relay asks a window that ends below 2020 but those of its session of partition 0,
// whose paged walk asks down to `since` 0.
// Source of truth: docs/spec/collect.md#scheduler rule 2 and docs/spec/data.md#partitions; the dates by hand; the corpus
// given to the replay relays; the replay request log; the record read as the admin user, with SQL of this test.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn overflow_window_covers() {
    let db = TempDb::new().await;
    let corpus: Vec<Event> = [0, 946_684_800, Y2020 - 1, FEB_6]
        .iter()
        .flat_map(|&t| synthetic_at(1, t))
        .collect();
    let seconds: Vec<u64> = corpus.iter().map(|e| e.created_at).collect();
    assert_eq!(seconds, [0, 946_684_800, Y2020 - 1, FEB_6]);
    let net = bigbrotr_replay::Server::spawn(Config {
        corpus: corpus.clone(),
        relays: 2,
        rate: Rate::off(),
        hostile: Vec::new(),
        classes: vec![
            bigbrotr_replay::Class::Paged,
            bigbrotr_replay::Class::Nip77(Nip77::default()),
        ],
        served_log: None,
    })
    .await
    .unwrap();
    let mut run = Harness::new(&db).await;
    let mut relays = Vec::new();
    let mut handles = Vec::new();
    for (i, class) in [Class::Paged, Class::Nip77].into_iter().enumerate() {
        let url = canonical(&format!("ws://replay{i}.test:{}", net.addr(i).port())).unwrap();
        let id = db.store().relay_id(&url, "operator").await.unwrap();
        handles.push(run.actor(id, url));
        relays.push((id, class));
    }
    // The archive's ids from other relays, for the spot checks of the walk.
    let held: Vec<Held> = corpus
        .iter()
        .map(|e| Held {
            id: e.id,
            kind: e.kind,
            created_at: e.created_at,
            copies: 1,
        })
        .collect();

    let mut clock = FEB_15;
    let mut open: Vec<Open> = Vec::new();
    // Per relay index: the windows asked, and the part of the request log of its session of partition 0.
    let mut asked: Vec<Vec<Window>> = vec![Vec::new(); 2];
    let mut bottom: Vec<Option<(usize, usize)>> = vec![None; 2];
    for _ in 0..20 {
        let mut state = Vec::new();
        for &(id, class) in &relays {
            let covered = run.covered(id).await;
            state.push(plan::Relay {
                id,
                class,
                cursor: covered.iter().map(|c| c.t_from).min(),
                served: 0,
                room: true,
                depth_limit: None,
                covered,
                broad_filters: false,
                probed_at: None,
                refused: Vec::new(),
                recovered: Vec::new(),
                walks_history: true,
            });
        }
        let steps = plan::next(&Inputs {
            clock,
            since: 0,
            relays: state,
            open: open.clone(),
            credit: 1,
            ways: Ways::free(2),
            nip77: true,
            memory: u64::MAX,
            floor: 0,
            density: Vec::new(),
        });
        if open.is_empty() && steps.is_empty() {
            break;
        }
        for step in steps {
            match step {
                Assign::Close(c) => open.retain(|o| o.window != c),
                Assign::Open(window) => open.push(Open {
                    window,
                    relays: Vec::new(),
                    idle_since: clock,
                }),
                Assign::History {
                    relay,
                    window,
                    class,
                } => {
                    let i = relays.iter().position(|(id, _)| *id == relay).unwrap();
                    let before = net.counters(i).reqs.len();
                    let status = match class {
                        Class::Nip77 => run.nip77(&handles[i], relay, window).await.0,
                        _ => run.paged(&handles[i], window, &held).await,
                    };
                    assert_eq!(status, bigbrotr_core::session::Status::Ok, "{window:?}");
                    if window.t_to <= Y2020 {
                        assert!(bottom[i].is_none(), "a second session below 2020");
                        bottom[i] = Some((before, net.counters(i).reqs.len()));
                    }
                    asked[i].push(window);
                    let o = open
                        .iter_mut()
                        .find(|o| o.window.t_from <= window.t_from && window.t_to <= o.window.t_to)
                        .unwrap();
                    o.idle_since = clock;
                }
            }
        }
        clock += CLOSE_AFTER_S;
    }
    run.finish(handles).await;

    let want = [
        Window {
            t_from: FEB_1,
            t_to: FEB_15,
        },
        Window {
            t_from: Y2020,
            t_to: FEB_1,
        },
        Window {
            t_from: 0,
            t_to: Y2020,
        },
    ];
    // By NIP-77 up to 10 minutes before the clock.
    let mut by_neg = want;
    by_neg[0].t_to -= 600;
    assert_eq!(asked, [want, by_neg]);
    let rows: Vec<(u32, String, u64, u64, String)> = db
        .clickhouse()
        .query(
            "SELECT relay, toString(method), t_from, t_to, toString(status) FROM sessions FINAL \
             WHERE method != 'live' ORDER BY relay, t_to DESC",
        )
        .fetch_all()
        .await
        .unwrap();
    let mut expected = Vec::new();
    for &(id, class) in &relays {
        let (method, windows) = match class {
            Class::Nip77 => ("neg", by_neg),
            _ => ("req", want),
        };
        for w in windows {
            expected.push((id.0, method.to_owned(), w.t_from, w.t_to, "ok".to_owned()));
        }
    }
    assert_eq!(rows, expected);
    let stored = ids_of(
        db.clickhouse()
            .query("SELECT lower(hex(id)) FROM events FINAL")
            .fetch_all()
            .await
            .unwrap(),
    );
    let replayed: HashSet<EventId> = corpus.iter().map(|e| e.id).collect();
    assert!(replayed.is_subset(&stored), "{stored:?}");

    for i in 0..2 {
        let reqs = net.counters(i).reqs;
        let (from, to) = bottom[i].unwrap();
        let below: BTreeSet<usize> = reqs
            .iter()
            .enumerate()
            .filter(|(_, r)| r.filters.iter().any(|f| f.until.is_some_and(|u| u < Y2020)))
            .map(|(k, _)| k)
            .collect();
        assert!(
            below.iter().all(|k| (from..to).contains(k)),
            "relay {i}: a window below 2020 outside its session of partition 0: {:?}",
            bounds(&reqs)
        );
        if relays[i].1 == Class::Paged {
            assert!(
                bounds(&reqs[from..to])
                    .iter()
                    .any(|&(since, until)| since == Some(0) && until.is_some_and(|u| u < Y2020)),
                "the walk of partition 0 asks no page down to 0: {:?}",
                bounds(&reqs[from..to])
            );
        }
    }
}
