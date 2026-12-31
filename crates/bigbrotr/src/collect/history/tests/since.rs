//! `since` bounds what happened, and not how a person stands now (docs/spec/collect.md#present-state).

use bigbrotr_core::Kind;
use bigbrotr_query::Budget;
use bigbrotr_replay::fixtures::{keys, signed};

use super::asks::{covered_from, steps_on, write_class};
use super::*;

/// 2021-11-15 and 2023-11-20, 00:00.
const TWO_YEARS_AGO: u64 = 1_636_934_400;
const NOV_20: u64 = 1_700_438_400;
/// 30 days before the clock of the plan.
const SINCE: u64 = START_S - 30 * 86_400;
/// What history asks below `since`: the three kinds of the present state, and the requests to vanish.
const BELOW: [u16; 4] = [0, 3, 62, 10_002];

/// The session rows of history: the relay, the window asked and the window covered, whether the row says `present`, and
/// the kinds of its `filter`.
async fn rows(db: &TempDb) -> Vec<(u32, u64, u64, u64, bool, String)> {
    let sql = "SELECT relay, JSONExtractUInt(filter, 'since'), t_from, t_to, JSONExtractBool(filter, 'present'), \
                 JSONExtractRaw(filter, 'kept') \
               FROM sessions FINAL WHERE method IN ('req', 'neg') AND status = 'ok' AND JSONHas(filter, 'until') \
                 AND toInt128(t_to) * 1000 <= toUnixTimestamp64Milli(started) ORDER BY relay, t_from";
    let rows = db.clickhouse().query(sql).fetch_all().await;
    rows.unwrap()
}

// since::present_state_goes_to_the_bottom. Property: with `since` 30 days ago the profile, the contact list and the relay
// list that a person wrote two years ago come from each relay, and a request to vanish: paged, NIP-77, and one that
// refuses each filter with no kinds. The profile is that of the author document. A note of two years ago is asked of no
// relay and is not in the record. Below `since` each request names these four kinds alone, and each such row says so and
// covers every second once:
// a second run of the role asks nothing again. A policy that skips the three kinds asks nothing there, and with
// `since = "none"` no history request leaves. Source of truth: the events that this test signs, the request logs of the
// replay relays, `sessions FINAL` and `sightings` by SQL.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn present_state_goes_to_the_bottom() {
    let db = TempDb::new().await;
    let author = &keys()[0];
    let old = |n: u64, kind: u16, content: &str| {
        let tags = match kind {
            3 => vec![vec!["p".to_owned(), hex::encode([7; 32])]],
            10_002 => vec![vec!["r".to_owned(), "wss://relay.example.com".to_owned()]],
            62 => vec![vec![
                "relay".to_owned(),
                "wss://relay.example.com".to_owned(),
            ]],
            _ => Vec::new(),
        };
        signed(author, TWO_YEARS_AGO + n, Kind(kind), tags, content.into())
    };
    let profile = old(0, 0, r#"{"name":"of two years ago"}"#);
    let corpus = vec![
        profile.clone(),
        old(1, 3, ""),
        old(2, 62, ""),
        old(3, 10_002, ""),
        old(4, 1, "a note of two years ago"),
        signed(author, NOV_20, Kind(1), Vec::new(), "a note of now".into()),
    ];
    let net = bigbrotr_replay::Server::spawn(Config {
        corpus,
        relays: 3,
        rate: Rate::off(),
        hostile: vec![Hostile::RefuseOpen],
        classes: vec![
            ReplayClass::Paged,
            ReplayClass::Nip77(Nip77::default()),
            ReplayClass::Paged,
            ReplayClass::Paged,
        ],
        served_log: None,
    })
    .await
    .unwrap();
    let relays = relays(&db, &net).await;
    for (i, (relay, _)) in relays.iter().enumerate() {
        let class = if i == 1 { Class::Nip77 } else { Class::Paged };
        write_class(&db, *relay, class).await;
    }
    // Its range above `since` was read: what is left names the kinds.
    let refuses_open = relays[3].0;
    covered_from(&db, 2, refuses_open, SINCE).await;

    // The third relay is read with a policy that skips the three kinds.
    let (asked, skips) = ([0, 1, 3].map(|i| relays[i].clone()), &relays[2..3]);
    let wiring = || Wiring {
        present: true,
        ..Wiring::default()
    };
    let mut role = Role::start_with(&db, &asked, SINCE, wiring()).await;
    let covered = async |relay: RelayId| {
        let mut rows = rows(&db).await;
        rows.retain(|r| r.0 == relay.0 && r.4);
        let windows: Vec<(u64, u64)> = rows.iter().map(|r| (r.2, r.3)).collect();
        holds(&windows, 0, SINCE)
    };
    for (relay, _) in &asked {
        role.until(format!("the present state of {relay:?}"), || {
            covered(*relay)
        })
        .await;
    }
    let steps = role.steps();
    role.stop().await;

    let found = rows(&db).await;
    for (relay, since, _, t_to, present, kept) in &found {
        if *present {
            assert!(*t_to <= SINCE, "{relay}: {t_to}");
            assert_eq!(kept, "[[0,0],[3,3],[62,62],[10002,10002]]");
        } else if *relay != refuses_open.0 {
            assert!(*since >= SINCE, "{relay} is asked every kind from {since}");
        }
    }
    let below = |i: usize| -> Vec<Vec<u16>> {
        let filters = net.counters(i).reqs.into_iter().flat_map(|q| q.filters);
        let below = filters.filter(|f| f.ids.is_none() && f.until.is_some_and(|u| u < SINCE));
        let kinds = below.map(|f| f.kinds.unwrap_or_default().iter().map(|k| k.0).collect());
        kinds.collect()
    };
    for i in [0, 3] {
        let below = below(i);
        assert!(!below.is_empty() && below.iter().all(|kinds| *kinds == BELOW));
    }
    let given: Vec<(u32, u64, u16)> = db
        .clickhouse()
        .query(
            "SELECT DISTINCT relay, created_at, kind FROM sightings \
             WHERE method NOT IN ('neg', 'neg_auth') ORDER BY relay, created_at",
        )
        .fetch_all()
        .await
        .unwrap();
    let present: Vec<(u64, u16)> = (TWO_YEARS_AGO..).zip(BELOW).collect();
    let all = [&present[..], &[(NOV_20, 1)]].concat();
    let want = [(0, &all), (1, &all), (3, &present)]
        .into_iter()
        .flat_map(|(i, of)| of.iter().map(move |(at, kind)| (i, *at, *kind)))
        .map(|(i, at, kind)| (relays[i].0.0, at, kind));
    assert_eq!(given, want.collect::<Vec<_>>());

    let file = "[collect]\nrelays = [\"wss://relay.damus.io\"]\nsince = \"30d\"\n\n[resources]\nmemory = \"8GB\"\n";
    let (config, _) = crate::collect::tests::checked_of("since", file);
    let url = db.postgres_url();
    let core = crate::read::on(db.store_as(&db.reader().await).await, &url, &config);
    let document = core
        .await
        .unwrap()
        .author(&profile.pubkey, Budget::OPERATOR)
        .await;
    assert_eq!(
        document.unwrap().profile.unwrap().id,
        hex::encode(profile.id.0)
    );

    let goes_on = Wiring {
        first_step: steps,
        ..wiring()
    };
    let mut role = Role::start_with(&db, &asked, SINCE, goes_on).await;
    steps_on(&mut role, 8).await;
    role.stop().await;
    let again = rows(&db).await;
    let of_present =
        |rows: &[(u32, u64, u64, u64, bool, String)]| rows.iter().filter(|r| r.4).count();
    assert_eq!(of_present(&again), of_present(&found));

    let mut role = Role::start_with(&db, skips, SINCE, Wiring::default()).await;
    role.until("the range above `since`", || async {
        let written = written(&db).await;
        (written.get(&skips[0].0.0)).is_some_and(|w| holds(w, SINCE, START_S))
    })
    .await;
    steps_on(&mut role, 8).await;
    role.stop().await;
    assert_eq!(below(2), Vec::<Vec<u16>>::new());

    let asked = net.counters(2).reqs.len();
    let mut role = Role::start_with(&db, skips, NO_HISTORY, wiring()).await;
    steps_on(&mut role, 8).await;
    role.stop().await;
    let reqs = net.counters(2).reqs.split_off(asked);
    let of_history = reqs.iter().flat_map(|q| &q.filters);
    assert_eq!(of_history.filter(|f| f.until.is_some()).count(), 0);
}
