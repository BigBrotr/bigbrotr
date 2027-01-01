//! Readings by the lists of the relay (NIP-77) where something is too small for them: what the relay compares, what it takes
//! in a frame, the memory of this installation. Source of truth: the events that the replay relay was given.

// clippy.toml allows these in #[test] functions only; the helpers below are test code too.
#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

mod common;

use std::collections::HashSet;
use std::time::Duration;

use bigbrotr_core::reading::{End, Reason};
use bigbrotr_core::{Event, EventId, RelayId, Window};
use bigbrotr_net::actor::{Report, Stop};
use bigbrotr_net::neg::ListRoom;
use bigbrotr_replay::fixtures::{SYNTHETIC_BASE, synthetic_at};
use bigbrotr_replay::tap::{Play, Tap, Up};
use bigbrotr_replay::{Class, Handle, Nip77};
use common::actor::{Read, Record, Spawn, config, replay};
use tokio::time::sleep;

/// The bytes of one id in the room of the lists.
const ID_BYTES: u64 = 40;

/// The last `n` seconds, with one event each.
fn window(n: usize) -> (Window, Vec<Event>) {
    let from = SYNTHETIC_BASE - u64::try_from(n).unwrap();
    let window = Window {
        t_from: from,
        t_to: SYNTHETIC_BASE,
    };
    (window, synthetic_at(n, from))
}

async fn relay_of(corpus: &[Event], nip77: Nip77) -> Handle {
    let mut config = config(corpus.to_vec(), 1, Vec::new());
    config.classes = vec![Class::Nip77(nip77)];
    replay(config).await
}

fn why(read: &Read) -> Option<Reason> {
    match read.ended().end {
        End::Complete => None,
        End::Short { reason, .. } => Some(reason),
    }
}

/// A set above what the relay compares, or above what we keep, is cut into pieces that cover all of it: what the relay has
/// is there, what it lost is gone, and no id counts twice.
#[tokio::test(start_paused = true)]
async fn a_set_too_large_is_cut() {
    let (window, corpus) = window(1_700);
    let (lost, kept) = corpus.split_at(40);
    for (max_sync, kept_max) in [(300, 65_536), (1_000_000, 200)] {
        let nip77 = Nip77 {
            max_sync,
            ..Nip77::default()
        };
        let net = relay_of(kept, nip77).await;
        let mut spawn = Spawn::of(&net, 0).history();
        spawn.limits.neg_kept_max = kept_max;
        let mut run = spawn.start();
        let half: Vec<Event> = corpus.iter().step_by(2).cloned().collect();
        let mut record = Record::of(&half);
        let read = run.read(record.order(window, true), &mut record).await;
        assert_eq!((why(&read), read.read()), (None, window));
        assert_eq!(read.ended().listed, u32::try_from(kept.len()).ok());
        let there: HashSet<EventId> = record.there(window).collect();
        assert_eq!(there, kept.iter().map(|e| e.id).collect());
        assert_eq!(record.gone.len(), lost.len() / 2);
        assert_eq!(run.lists.in_use(), 0);
    }
}

/// A relay that closes the connection at a large frame gets smaller ones, until it takes them.
#[tokio::test(start_paused = true)]
async fn a_frame_that_the_relay_does_not_take() {
    let (window, corpus) = window(2_400);
    let (theirs, ours): (Vec<_>, Vec<_>) =
        (corpus.iter().enumerate()).partition(|(n, _)| n.is_multiple_of(2));
    let of = |events: Vec<(usize, &Event)>| -> Vec<Event> {
        events.into_iter().map(|(_, e)| e.clone()).collect()
    };
    let (theirs, ours) = (of(theirs), of(ours));
    let net = relay_of(&theirs, Nip77::default()).await;
    let small = Play {
        up: Box::new(
            |text| match text.starts_with(r#"["NEG-"#) && text.len() > 50_000 {
                true => Up::Close,
                false => Up::Pass(text.to_owned()),
            },
        ),
        ..Play::pass()
    };
    let tap = Tap::play(net.addr(0), small).await;
    let mut run = Spawn::at(tap.addr).history().start();
    let mut has_lists = Vec::new();
    for _ in 0..6 {
        let mut record = Record::of(&ours);
        record.bodies.extend(theirs.iter().map(|e| e.id));
        let read = run.read(record.order(window, true), &mut record).await;
        has_lists.push(read.ended().has_lists);
    }
    assert_eq!((has_lists[0], has_lists[5]), (None, Some(true)));
}

/// The lists of all readings share one room, and a relay that says nothing holds it for as long as an answer may take. Who
/// finds it full waits behind the others and is read when it is free; a stop, and a governor that says wait, end the wait.
#[tokio::test(start_paused = true)]
async fn the_room_of_the_lists() {
    let (window, corpus) = window(900);
    let net = relay_of(&corpus, Nip77::default()).await;
    let silent = Play {
        up: Box::new(|_| Up::Later(Vec::new())),
        ..Play::pass()
    };
    let tap = Tap::play(net.addr(0), silent).await;
    let lists = ListRoom::new(1_000 * ID_BYTES);
    let spawn = |relay: u32, at| Spawn {
        relay: RelayId(relay),
        lists: lists.clone(),
        ..Spawn::at(at).history()
    };
    let order = Record::default().order(window, true);
    let mut first = spawn(1, tap.addr).start();
    first.actor.read(order.clone());
    first.began().await;
    while lists.in_use() == 0 {
        sleep(Duration::from_millis(100)).await;
    }
    let from = first.now_ms();

    let mut stopped = spawn(2, net.addr(0)).beside(&first);
    let mut poor = spawn(3, net.addr(0)).beside(&first);
    for run in [&mut stopped, &mut poor] {
        run.actor.read(order.clone());
        run.began().await;
    }
    sleep(Duration::from_secs(5)).await;
    stopped.actor.stop(Stop::Clean);
    poor.pool.let_history(false);
    for (run, reason) in [(&mut stopped, Reason::Stopped), (&mut poor, Reason::Paused)] {
        let ended = run.ended().await;
        assert!(matches!(ended.end, End::Short { reason: r, .. } if r == reason));
        assert!(ended.ended_ms - from < 10_000, "{reason:?}");
    }

    let mut a = spawn(4, net.addr(0)).beside(&first);
    let mut b = spawn(5, net.addr(0)).beside(&first);
    let (mut of_a, mut of_b) = (Record::default(), Record::default());
    let reads = tokio::join!(a.read(order.clone(), &mut of_a), b.read(order, &mut of_b));
    for read in [&reads.0, &reads.1] {
        assert_eq!((why(read), read.ids().len()), (None, corpus.len()));
        assert!(read.ended().ended_ms - from > 25_000);
    }
}

/// Collect holds every id of a list until the time of it is judged, so a long list is judged in parts: however many ids the
/// relay announces, and however few of them come, no more than those of a stretch and of one more piece wait.
#[tokio::test(start_paused = true)]
async fn a_long_list_is_judged_in_parts() {
    const PIECE: usize = 100;
    const STRETCH: usize = 500;
    let (window, corpus) = window(3_000);
    let nip77 = Nip77 {
        max_sync: PIECE,
        ..Nip77::default()
    };
    let net = relay_of(&corpus, nip77).await;
    let mut spawn = Spawn::of(&net, 0).history();
    spawn.limits.stretch = u64::try_from(STRETCH).unwrap();
    let mut run = spawn.start();
    let mut record = Record {
        bodies: corpus.iter().map(|e| e.id).collect(),
        ..Record::default()
    };
    let mut order = record.order(window, true);
    order.events = 5;
    let (mut held, mut most, mut all) = (0, 0, 0);
    let read = run.read_while(order, &mut record, |_, report| match report {
        Report::Announced { ids, .. } => {
            held += ids.len();
            all += ids.len();
            most = most.max(held);
        }
        Report::Judge { .. } => held = 0,
        _ => {}
    });
    assert_eq!(why(&read.await), None);
    assert_eq!(all, corpus.len());
    assert!((PIECE..=STRETCH + PIECE).contains(&most), "{most}");
}
