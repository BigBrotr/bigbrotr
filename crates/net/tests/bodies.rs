//! `Handle::fetch` over real sockets: the bodies of ids that a relay is known to have. What it did not give because it lacks
//! it is never mixed with what nobody could ask.

// clippy.toml allows these in #[test] functions only; the helpers below are test code too.
#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

mod common;

use std::collections::{BTreeMap, HashSet};
use std::net::SocketAddr;

use bigbrotr_core::policy::Selector;
use bigbrotr_core::reading::Reason;
use bigbrotr_core::refusal::Closed;
use bigbrotr_core::{Event, EventId, Kind, KindPolicy, Level};
use bigbrotr_net::actor::{Report, Stop};
use bigbrotr_replay::Hostile;
use bigbrotr_replay::fixtures::{signed, synthetic};
use bigbrotr_replay::tap::{Play, Tap, Up};
use common::actor::{Run, Spawn, config, replay};

fn ids<'a>(of: impl IntoIterator<Item = &'a Event>) -> HashSet<EventId> {
    of.into_iter().map(|e| e.id).collect()
}

/// The reports of one fetch.
#[derive(Debug, Default)]
struct Fetched {
    copies: Vec<EventId>,
    skipped: HashSet<EventId>,
    missed: HashSet<EventId>,
    unsent: HashSet<EventId>,
    broken: Option<Reason>,
    rejected: BTreeMap<String, u32>,
}

async fn fetch(run: &mut Run, asks: Vec<EventId>) -> Fetched {
    run.actor.fetch(asks);
    let mut got = Fetched::default();
    loop {
        match run.next().await {
            Report::Copy { copy, .. } => got.copies.push(copy.event().id),
            Report::Skipped(skipped) => _ = got.skipped.insert(skipped.event.id),
            Report::Refused { .. } => {}
            Report::Fetched {
                missed,
                unsent,
                broken,
                rejected,
                ..
            } => {
                got.missed = missed.into_iter().collect();
                got.unsent = unsent.into_iter().collect();
                (got.broken, got.rejected) = (broken, rejected);
                return got;
            }
            other => panic!("{other:?}"),
        }
    }
}

// Property: each id gives its body once or is named as one that the relay lacks, however many are asked, and an id that is
// asked twice counts once. Source of truth: the events that the relay was given.
#[tokio::test(start_paused = true)]
async fn each_id_has_its_answer() {
    let corpus = synthetic(1_200);
    let (lacks, has) = corpus.split_at(150);
    let net = replay(config(has.to_vec(), 1, Vec::new())).await;
    let mut run = Spawn::of(&net, 0).history().start();
    let got = fetch(&mut run, Vec::new()).await;
    assert_eq!((got.copies.len(), got.broken), (0, None));
    assert_eq!(net.counters(0).requests.len(), 0);
    let twice = corpus.iter().chain(&corpus).map(|e| e.id).collect();
    let got = fetch(&mut run, twice).await;
    assert_eq!(got.copies.len(), has.len());
    assert_eq!(got.copies.into_iter().collect::<HashSet<_>>(), ids(has));
    assert_eq!((got.missed, got.broken), (ids(lacks), None));
    assert!(got.unsent.is_empty());
}

// Property: a relay that cuts its answer is asked for the rest until an answer brings nothing. Source of truth: a relay that
// reads 40 ids of a question.
#[tokio::test(start_paused = true)]
async fn an_answer_that_is_cut() {
    let corpus = synthetic(300);
    let (lacks, has) = corpus.split_at(20);
    let net = replay(config(has.to_vec(), 1, Vec::new())).await;
    let cuts = Play {
        up: Box::new(|text| {
            let Some((head, list)) = text.split_once(r#""ids":["#) else {
                return Up::Pass(text.to_owned());
            };
            let first: Vec<&str> = list.split([']', ',']).filter(|id| id.len() == 66).collect();
            let first = first[..first.len().min(40)].join(",");
            Up::Pass(format!(r#"{head}"ids":[{first}]}}]"#))
        }),
        ..Play::pass()
    };
    let tap: SocketAddr = Tap::play(net.addr(0), cuts).await.addr;
    let mut run = Spawn::at(tap).history().start();
    let got = fetch(&mut run, corpus.iter().map(|e| e.id).collect()).await;
    let came: HashSet<EventId> = got.copies.into_iter().collect();
    assert_eq!(got.broken, None);
    assert_eq!(came.len() + got.missed.len(), corpus.len());
    assert!(got.missed.is_superset(&ids(lacks)));
    assert!(came.len() > 200, "{}", came.len());
}

// Property: when an answer breaks, what did not come was not asked to its end, and none of it counts as lacking. Source of
// truth: how many bodies the relay gives before it closes, or that it gives none.
#[tokio::test(start_paused = true)]
async fn an_answer_that_breaks() {
    let corpus = synthetic(900);
    for (mode, given, broken) in [
        (
            Hostile::CloseAfter { bodies: 120 },
            120,
            Reason::ConnectionLost,
        ),
        (
            Hostile::AuthIds { hide: false },
            0,
            Reason::Said(Closed::AuthRequired),
        ),
        (Hostile::NoEose, 500, Reason::NoAnswer),
    ] {
        let net = replay(config(corpus.clone(), 0, vec![mode])).await;
        let mut run = Spawn::of(&net, 0).history().start();
        let got = fetch(&mut run, corpus.iter().map(|e| e.id).collect()).await;
        assert_eq!((got.copies.len(), got.broken), (given, Some(broken)));
        assert!(got.missed.is_empty(), "{broken:?}");
        assert_eq!(got.unsent.len(), corpus.len() - given, "{broken:?}");
    }
}

// Property: a body that is not valid is no copy and counts once, though the question goes out again; one of a kind that is
// not kept goes to collect as such. Source of truth: the bodies that the relay was given.
#[tokio::test(start_paused = true)]
async fn bodies_that_are_no_copies() {
    let corpus = synthetic(40);
    let mut forged = corpus[0].clone();
    forged.sig = corpus[1].sig;
    let key = bigbrotr_replay::fixtures::keys().remove(0);
    let other = signed(
        &key,
        1_700_000_000,
        Kind(30_078),
        Vec::new(),
        "x".to_owned(),
    );
    let has = [vec![forged, other.clone()], corpus[1..].to_vec()].concat();
    let net = replay(config(has.clone(), 1, Vec::new())).await;
    let mut spawn = Spawn::of(&net, 0).history();
    let skips = [(Selector::Kind(Kind(30_078)), Level::Skip)];
    spawn.policy = KindPolicy::new(&skips, Level::Full).unwrap();
    let mut run = spawn.start();
    let got = fetch(&mut run, has.iter().map(|e| e.id).collect()).await;
    assert_eq!(got.copies.len(), corpus.len() - 1);
    let counted = ["bad_sig", "skipped"].map(|reason| (reason.to_owned(), 1));
    assert_eq!(got.rejected, counted.into());
    assert_eq!(got.skipped, HashSet::from([other.id]));
    assert_eq!(got.missed, HashSet::from([corpus[0].id]));
}

// Property: after a stop no fetch says what became of its ids. Source of truth: a relay that never answers.
#[tokio::test(start_paused = true)]
async fn a_stop_says_nothing() {
    let net = replay(config(synthetic(9), 0, vec![Hostile::NoEose])).await;
    let run = Spawn::of(&net, 0).history().start();
    run.actor.fetch(synthetic(9).iter().map(|e| e.id).collect());
    tokio::time::sleep(std::time::Duration::from_secs(5)).await;
    let rest = run.stop(Stop::Clean).await;
    assert!(rest.iter().all(|r| matches!(r, Report::Copy { .. })));
}
