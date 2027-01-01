//! Readings of the past over real sockets: what each relay really has against what the reading says of it. The source of
//! truth is the store of the replay relay; the relay side of the protocol is `bigbrotr_replay`.

// clippy.toml allows these in #[test] functions only; the helpers below are test code too.
#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

mod common;

use std::collections::HashSet;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};
use std::time::Duration;

use bigbrotr_core::doc::Limitation;
use bigbrotr_core::keep::Rule;
use bigbrotr_core::path::Path;
use bigbrotr_core::policy::Selector;
use bigbrotr_core::reading::{End, Reason};
use bigbrotr_core::refusal::Closed;
use bigbrotr_core::sign::Signer;
use bigbrotr_core::{Access, Event, EventId, Kind, KindPolicy, Level, Window};
use bigbrotr_net::actor::{Handle, Report, Stop};
use bigbrotr_net::addr::Clock;
use bigbrotr_replay::fixtures::{SYNTHETIC_BASE, synthetic_at};
use bigbrotr_replay::tap::{Play, Tap, Up};
use bigbrotr_replay::{Hostile, Refusal};
use common::actor::{Read, Record, Run, Spawn, config, identity, replay};
use common::raw::{Raw, frame, number};

const DAY: u64 = 86_400;

/// The day before the clock of the tests starts.
fn day() -> Window {
    Window {
        t_from: SYNTHETIC_BASE - DAY,
        t_to: SYNTHETIC_BASE,
    }
}

/// `n` events in the last `n` seconds of `day`, some of them in the same second.
fn corpus(n: usize) -> Vec<Event> {
    synthetic_at(n, SYNTHETIC_BASE - u64::try_from(n).unwrap())
}

async fn relay_of(corpus: Vec<Event>) -> (Arc<bigbrotr_replay::Handle>, Run) {
    let net = replay(config(corpus, 1, Vec::new())).await;
    let run = Spawn::of(&net, 0).history().start();
    (Arc::new(net), run)
}

/// Every connection of the relay breaks, and it takes new ones at once.
async fn cut(net: Arc<bigbrotr_replay::Handle>) {
    net.kill(0).await;
    net.restart(0).await.unwrap();
}

fn ids<'a>(of: impl IntoIterator<Item = &'a Event>) -> HashSet<EventId> {
    of.into_iter().map(|e| e.id).collect()
}

/// `read` claims only what is true of a relay that shows `has`: each event of the time that counts as read came, or lies in
/// a second that the reading named. So does each stretch, at the moment when it was judged.
fn holds<'a>(read: &Read, has: impl Iterator<Item = &'a Event> + Clone, name: &str) {
    let named = |at: u64| {
        let mut of = read.settled.iter();
        of.any(|s| s.unread.contains(&at))
    };
    let missing = |claimed: Window, came: &HashSet<EventId>| {
        let of = has.clone().filter(|e| claimed.contains(e.created_at));
        of.filter(|e| !came.contains(&e.id) && !named(e.created_at))
            .count()
    };
    assert_eq!(missing(read.read(), &read.came), 0, "{name}");
    for (so_far, came) in &read.so_far {
        let claimed = so_far.end.read(read.began.window);
        assert_eq!(missing(claimed, came), 0, "{name}: so far");
        assert!(so_far.ended_ms <= read.ended().ended_ms, "{name}");
        assert!(so_far.received <= read.ended().received, "{name}");
    }
}

fn why(read: &Read) -> Option<Reason> {
    match read.ended().end {
        End::Complete => None,
        End::Short { reason, .. } => Some(reason),
    }
}

// Property: a reading of a time brings each event that the relay has of it once, by pages and by lists alike, and says that
// all of it was read; nothing that the relay has is called gone. Source of truth: the events that the relay was given.
#[tokio::test(start_paused = true)]
async fn a_reading_brings_all_of_its_time() {
    let corpus = corpus(1_700);
    for lists in [false, true] {
        let (_net, mut run) = relay_of(corpus.clone()).await;
        let mut record = Record::default();
        let read = run.read(record.order(day(), lists), &mut record).await;
        assert_eq!(read.ended().end, End::Complete, "lists {lists}");
        let listed = lists.then_some(u32::try_from(corpus.len()).unwrap());
        assert_eq!((read.ended().listed, read.read()), (listed, day()));
        assert_eq!(read.ended().has_lists, lists.then_some(true));
        holds(&read, corpus.iter(), "honest");
        assert!(read.ids().values().all(|n| *n == 1), "lists {lists}");
        assert!(record.gone.is_empty());
    }
}

// Property: an event that the record has of the relay and the relay has no more is asked once by its id and then counts as
// gone; one that came back is there again. By pages and by lists. Source of truth: the relay, which holds the others alone.
#[tokio::test(start_paused = true)]
async fn what_a_relay_lost_is_gone() {
    let corpus = corpus(1_700);
    let (lost, kept) = corpus.split_at(40);
    for lists in [false, true] {
        let (net, mut run) = relay_of(kept.to_vec()).await;
        let mut record = Record::of(&corpus);
        let read = run.read(record.order(day(), lists), &mut record).await;
        assert_eq!(read.ended().end, End::Complete, "lists {lists}");
        assert_eq!(record.gone, ids(lost), "lists {lists}");
        net.publish(0, lost[3].clone());
        run.read(record.order(day(), lists), &mut record).await;
        assert_eq!(record.gone.len(), lost.len() - 1, "lists {lists}");
        assert!(!record.gone.contains(&lost[3].id));
    }
}

/// A relay with bad behaviour.
struct Bad {
    name: &'static str,
    mode: Hostile,
    /// Why its reading by pages, and by lists, is not complete.
    ends: [Option<Reason>; 2],
    /// Which events of the corpus it shows to a reader.
    shows: fn(usize, &Event) -> bool,
}

fn bad_relays(corpus: &[Event]) -> Vec<Bad> {
    let bad = |name, mode, reason: Option<Reason>| Bad {
        name,
        mode,
        ends: [reason, reason],
        shows: |_, _| true,
    };
    let refused = Refusal::Upgrade {
        status: 429,
        retry_after_s: None,
        headers: Vec::new(),
    };
    let withheld = corpus.iter().step_by(9).map(|e| e.id).collect();
    vec![
        bad("huge", Hostile::Huge { bytes: 600 << 10 }, None),
        bad("slow", Hostile::Slow { bytes_per_s: 9_000 }, None),
        bad("no pong", Hostile::NoPong, None),
        bad("same second", Hostile::SameSecond { events: 1_200 }, None),
        bad(
            "advertises what it has not",
            Hostile::Advertise {
                ids: 300,
                serve: false,
            },
            None,
        ),
        Bad {
            shows: |n, _| !n.is_multiple_of(9),
            ..bad("withholds", Hostile::Withhold { ids: withheld }, None)
        },
        bad(
            "its list lacks some",
            Hostile::HideFromSet { broad_req: false },
            None,
        ),
        bad("short pages", Hostile::PageCap { events: 40 }, None),
        Bad {
            // By lists nothing of it is of a page but the two proofs of a piece.
            ends: [Some(Reason::BadEvents), None],
            ..bad("malformed", Hostile::Malformed, None)
        },
        bad("forged", Hostile::ForgedCopy, Some(Reason::BadEvents)),
        bad("no end", Hostile::NoEose, Some(Reason::NoAnswer)),
        bad("empty", Hostile::EmptyAnswer, Some(Reason::GaveNothing)),
        Bad {
            // Its lists are good, and the events come by their ids.
            ends: [Some(Reason::GaveOthers), None],
            ..bad("ignores until", Hostile::IgnoreUntil, None)
        },
        bad(
            "blocks",
            Hostile::RefuseOpen,
            Some(Reason::Said(Closed::Blocked)),
        ),
        bad(
            "refuses what is old",
            Hostile::RefuseOld {
                before: SYNTHETIC_BASE - 300,
            },
            Some(Reason::Said(Closed::Restricted)),
        ),
        bad("429", Hostile::Refuse(refused), Some(Reason::Http(429))),
        bad(
            "slow down",
            Hostile::Refuse(Refusal::RateLimited { per_minute: 1 }),
            Some(Reason::Said(Closed::RateLimited)),
        ),
    ]
}

/// Reads each bad relay, with nothing known of it and with all known: it ends within the turns that it has, for the reason
/// that it gave, claims only what it brought, and nothing that the relay shows is gone.
async fn reads_bad_relays(lists: bool) {
    let corpus = corpus(600);
    for bad in bad_relays(&corpus) {
        for known in [Record::default(), Record::of(&corpus)] {
            let name = format!("{} lists {lists} known {}", bad.name, known.known.len());
            let net = replay(config(corpus.clone(), 0, vec![bad.mode.clone()])).await;
            let mut run = Spawn::of(&net, 0).history().start();
            let mut record = known;
            let order = record.order(day(), lists);
            let most = 2 * order.turn.unwrap() + Duration::from_secs(600);
            let read = run.read(order, &mut record).await;
            assert_eq!(why(&read), bad.ends[usize::from(lists)], "{name}");
            let shown = corpus.iter().enumerate();
            let shown = shown.filter(|(n, e)| (bad.shows)(*n, e)).map(|(_, e)| e);
            holds(&read, shown.clone(), &name);
            assert!(run.clock.now() <= most, "{name}: {:?}", run.clock.now());
            let shown = ids(shown);
            assert!(record.gone.is_disjoint(&shown), "{name}: gone");
        }
    }
}

// Property: the reading of every relay with bad behaviour ends, claims only what it brought, and calls nothing gone that the
// relay shows. Source of truth: the events that the relay was given, and the mode that it was started in.
#[tokio::test(start_paused = true)]
async fn a_bad_relay_is_read_by_pages() {
    reads_bad_relays(false).await;
}

// As above, by the lists of the relay.
#[tokio::test(start_paused = true)]
async fn a_bad_relay_is_read_by_lists() {
    reads_bad_relays(true).await;
}

// Property: a relay that shows a part of an old answer gets as far by lists as by pages. Source of truth: the second below
// which the relay refuses.
#[tokio::test(start_paused = true)]
async fn a_refusal_by_lists_reads_what_pages_read() {
    let corpus = corpus(600);
    let before = SYNTHETIC_BASE - 300;
    let mode = Hostile::RefuseOld { before };
    let net = replay(config(corpus.clone(), 0, vec![mode])).await;
    let mut from = Vec::new();
    for lists in [false, true] {
        let mut run = Spawn::of(&net, 0).history().start();
        let mut record = Record::default();
        let read = run.read(record.order(day(), lists), &mut record).await;
        from.push(read.read().t_from);
    }
    assert!(from[0] < day().t_to && from[0] == from[1], "{from:?}");
}

/// What a relay refuses.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Refuses {
    /// A question that begins before this second.
    Since(u64),
    /// One that ends before it.
    Until(u64),
    All,
}

// Property: a relay that refuses some questions is read with the others, whatever its word: whole, where it refuses only an old
// first second; down to where it begins to refuse what is old, and then the reading ends with the word. One that refuses all is
// left after four questions. Source of truth: what the relay refuses, its events, and the questions that it got.
#[tokio::test(start_paused = true)]
async fn a_refusal_is_of_its_question() {
    let corpus = corpus(600);
    let words = [
        Closed::Restricted,
        Closed::AuthRequired,
        Closed::Blocked,
        Closed::Invalid,
        Closed::Error,
    ];
    let old = SYNTHETIC_BASE - 300;
    let cases = [
        (Refuses::Since(old), 10),
        (Refuses::Until(old), 10),
        (Refuses::All, 4),
    ];
    for word in words {
        for ((refuses, most), lists) in cases.iter().flat_map(|c| [(*c, false), (*c, true)]) {
            let asked = Arc::new(AtomicU32::new(0));
            let counts = Arc::clone(&asked);
            let play = Play {
                up: Box::new(move |text| {
                    let sub = text.split('"').nth(3).unwrap_or_default();
                    counts.fetch_add(u32::from(!text.contains("CLOSE")), Ordering::Relaxed);
                    let is_old = |key, before| number(text, key).is_some_and(|at| at < before);
                    let is_old = match refuses {
                        Refuses::Since(before) => is_old("since", before),
                        Refuses::Until(before) => is_old("until", before),
                        Refuses::All => true,
                    };
                    let no = match &text[..6] {
                        r#"["REQ""# if is_old => "CLOSED",
                        r#"["NEG-"# if is_old && text.contains("OPEN") => "NEG-ERR",
                        _ => return Up::Pass(text.to_owned()),
                    };
                    let no = format!(r#"["{no}","{sub}","{}: not for you"]"#, word.label());
                    Up::Later(vec![(Duration::ZERO, no)])
                }),
                ..Play::pass()
            };
            let net = replay(config(corpus.clone(), 1, Vec::new())).await;
            let tap = Tap::play(net.addr(0), play).await;
            let mut run = Spawn::at(tap.addr).history().start();
            let mut record = Record::default();
            let read = run.read(record.order(day(), lists), &mut record).await;
            let case = format!("{word:?}, {refuses:?}, lists {lists}");
            let (reached, ends) = match refuses {
                Refuses::Since(_) => (day().t_from, None),
                Refuses::Until(before) => (before, Some(Reason::Said(word))),
                Refuses::All => (day().t_to, Some(Reason::Said(word))),
            };
            assert_eq!(why(&read), ends, "{case}");
            assert!(read.read().t_from <= reached, "{case}");
            holds(&read, corpus.iter(), &case);
            // `blocked` is the word of a list that is too large, so shorter ones are tried, down to a minute.
            let (asked, most) = (asked.load(Ordering::Relaxed), most + 20 * u32::from(lists));
            assert!(asked <= most, "{case}: {asked} questions");
        }
    }
}

// Property: a second with more events than an answer holds is read by kind; where one kind alone is too many, that second is
// named and the reading goes on below it. Source of truth: 1,200 and 2,400 events of 4 kinds in one second.
#[tokio::test(start_paused = true)]
async fn a_second_that_is_too_large() {
    let corpus = corpus(300);
    let at = SYNTHETIC_BASE - 1;
    for (events, is_read) in [(1_200, true), (2_400, false)] {
        let mode = Hostile::SameSecond { events };
        let net = replay(config(corpus.clone(), 0, vec![mode])).await;
        let mut run = Spawn::of(&net, 0).history().start();
        let mut record = Record::default();
        let read = run.read(record.order(day(), false), &mut record).await;
        assert_eq!(why(&read), None);
        let of_second = read.copies.iter().filter(|c| c.event().created_at == at);
        let came = ids(of_second.map(|c| c.event()));
        let here = corpus.iter().filter(|e| e.created_at == at).count();
        assert_eq!(came.len() == events + here, is_read, "{events}");
        let named: Vec<u64> = read.settled.iter().flat_map(|s| s.unread.clone()).collect();
        assert_eq!(named, [at], "{events}");
        holds(&read, corpus.iter(), "one second");
    }
}

/// What ends a reading half way.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Break {
    /// The program stops.
    Stop,
    /// The relay closes the connection.
    Cut,
    /// The memory of history is taken away.
    Room,
}

// Property: a reading that ends half way, at any report, claims only what it brought and judged, says why, and the next one
// goes on from there: together they bring all, and call gone only what the relay lost. Source of truth: the relay's events.
async fn ends_half_way(lists: bool) {
    let corpus = corpus(700);
    let (lost, kept) = corpus.split_at(30);
    let known: Vec<Event> = corpus.iter().step_by(2).cloned().collect();
    let gone = ids(lost.iter().step_by(2));
    for how in [Break::Stop, Break::Cut, Break::Room] {
        for at in [1, 90, 500, 502, 585, 674] {
            let name = format!("{how:?} at {at} lists {lists}");
            let (net, mut run) = relay_of(kept.to_vec()).await;
            let mut record = Record::of(&known);
            let mut left = day();
            let mut came = HashSet::new();
            let mut reports = 0;
            for n in 0.. {
                assert!(n < 5, "{name}: it never ends");
                let order = record.order(left, lists);
                let pool = run.pool.clone();
                let breaks = |actor: &Handle, _: &Report| {
                    reports += 1;
                    if reports == at {
                        match how {
                            Break::Stop => actor.stop(Stop::Clean),
                            Break::Cut => drop(tokio::spawn(cut(net.clone()))),
                            Break::Room => pool.let_history(false),
                        }
                    }
                };
                let read = run.read_while(order, &mut record, breaks).await;
                holds(&read, kept.iter(), &name);
                came.extend(read.ids().into_keys());
                left.t_to = read.read().t_from;
                match (why(&read), how) {
                    (None, _) => break,
                    (Some(Reason::Stopped), Break::Stop) => {
                        run = Spawn::of(&net, 0).history().start();
                    }
                    (Some(Reason::Paused), Break::Room) => {
                        run.pool.let_history(true);
                    }
                    (Some(Reason::ConnectionLost), Break::Cut) => {}
                    (reason, _) => panic!("{name}: {reason:?}"),
                }
            }
            let lacks = ids(kept).difference(&ids(&known)).copied().collect();
            assert!(came.is_superset(&lacks), "{name}");
            assert_eq!(record.gone, gone, "{name}");
        }
    }
}

#[tokio::test(start_paused = true)]
async fn what_ends_half_way_is_read_on_by_pages() {
    ends_half_way(false).await;
}

#[tokio::test(start_paused = true)]
async fn what_ends_half_way_is_read_on_by_lists() {
    ends_half_way(true).await;
}

// Property: when the turn of a relay is over its reading ends there, and the next one goes on from that second. Source of
// truth: a relay that writes one frame a second, so a turn of 100 s has room for no more than 100 events and the last
// question.
#[tokio::test(start_paused = true)]
async fn a_turn_ends() {
    let corpus = corpus(400);
    let mode = Hostile::Slow { bytes_per_s: 9_000 };
    let net = replay(config(corpus.clone(), 0, vec![mode])).await;
    let mut run = Spawn::of(&net, 0).history().start();
    let (mut record, mut left) = (Record::default(), day());
    let mut turns = 0;
    loop {
        let mut order = record.order(left, false);
        (order.turn, order.events) = (Some(Duration::from_secs(100)), 50);
        let from = run.clock.now();
        let read = run.read(order, &mut record).await;
        assert!(run.clock.now() - from <= Duration::from_secs(200));
        holds(&read, corpus.iter(), "a turn");
        left.t_to = read.read().t_from;
        match why(&read) {
            None => break,
            reason => assert_eq!(reason, Some(Reason::TurnOver)),
        }
        turns += 1;
    }
    assert!((2..=8).contains(&turns), "{turns}");
    assert_eq!(record.known.len(), corpus.len());
}

// Property: a reading whose turn has no end, or one after the end of the clock, goes on until all is read, also beside a relay
// that needs hours for it. Source of truth: a relay that writes one frame in ten seconds.
#[tokio::test(start_paused = true)]
async fn a_turn_can_have_no_end() {
    let corpus = corpus(400);
    let mode = Hostile::Slow { bytes_per_s: 90 };
    let net = replay(config(corpus.clone(), 0, vec![mode])).await;
    for turn in [None, Some(Duration::MAX)] {
        let mut run = Spawn::of(&net, 0).history().start();
        let mut record = Record::default();
        let mut order = record.order(day(), false);
        (order.turn, order.events) = (turn, 50);
        let read = run.read(order, &mut record).await;
        assert_eq!(why(&read), None);
        assert_eq!(record.known.len(), corpus.len());
    }
}

// Property: an event that a relay lists was seen there, whether it gives it, gives others alone, or gives none at all: the time
// is read, and the reading says how many it listed and did not give. That one is gone takes an event that the relay gives
// instead, so of a relay that gives none nothing is gone. Source of truth: the relay, which lists 30 events and keeps some back.
#[tokio::test(start_paused = true)]
async fn what_a_relay_lists_was_seen() {
    let corpus = corpus(31);
    let (lost, listed) = corpus.split_first().unwrap();
    // `known`: their bodies came from another relay, so this one is not asked for them.
    for (gives, known) in [(28, 1), (0, 1), (0, 30)] {
        let ids = listed[gives..].iter().map(|e| e.id).collect();
        let mode = Hostile::Withhold { ids };
        let net = replay(config(listed.to_vec(), 0, vec![mode])).await;
        let mut run = Spawn::of(&net, 0).history().start();
        // This one was seen there, and is on no list any more.
        let mut record = Record::of(std::slice::from_ref(lost));
        record
            .bodies
            .extend(listed[30 - known..].iter().map(|e| e.id));
        let read = run.read(record.order(day(), true), &mut record).await;
        let ended = read.ended();
        let case = format!("gives {gives}, {known} known");
        assert_eq!(ended.end, End::Complete, "{case}");
        assert_eq!(ended.listed, Some(30), "{case}");
        let unserved = usize::try_from(ended.unserved).unwrap();
        assert_eq!(unserved, 30 - gives - known, "{case}");
        assert_eq!(read.copies.len(), gives, "{case}");
        assert_eq!(record.gone.contains(&lost.id), gives > 0, "{case}");
        assert!(net.counters(0).reqs.len() <= 8, "{case}");
    }
}

// Property: a relay that closes the connection after every few events that it gives by id is read to its end, as each
// reading asks only for what is still missing. Source of truth: 60 events a connection, 400 in all.
#[tokio::test(start_paused = true)]
async fn a_relay_that_breaks_off_is_read_on() {
    let corpus = corpus(400);
    let mode = Hostile::CloseAfter { bodies: 60 };
    let net = replay(config(corpus.clone(), 0, vec![mode])).await;
    let mut run = Spawn::of(&net, 0).history().start();
    let mut record = Record::default();
    for n in 1.. {
        let read = run.read(record.order(day(), true), &mut record).await;
        if why(&read).is_none() {
            break;
        }
        assert_eq!(record.known.len(), (60 * n).min(corpus.len()));
        assert!(n < 9);
    }
    assert_eq!(record.known.len(), corpus.len());
}

// Property: a relay that asks for a login is read again with it, and that reading says so; the next one begins without it,
// on a new connection. Without a key the reading ends with what the relay said. Source of truth: the relay, which gives an
// event only to a connection that logged in.
#[tokio::test(start_paused = true)]
async fn a_relay_that_wants_a_login() {
    let corpus = corpus(300);
    for lists in [false, true] {
        let net = replay(config(corpus.clone(), 0, vec![Hostile::AuthRead])).await;
        let mut run = Spawn::of(&net, 0).history();
        run.auth = Some(identity(Signer::from_secret([7; 32]).unwrap(), Some(0)));
        let mut run = run.start();
        let mut record = Record::default();
        for n in 1..=2 {
            let read = run.read(record.order(day(), lists), &mut record).await;
            let refused = Reason::Said(Closed::AuthRequired);
            assert_eq!(read.began.access, Access::Anon);
            assert_eq!(why(&read), Some(refused), "lists {lists}");
            assert!(read.copies.is_empty() && !read.ended().is_last);
            let first = read.began;
            let read = run.reading(&mut record, |_, _| ()).await;
            assert_eq!((read.began.access, why(&read)), (Access::Auth, None));
            assert_ne!(read.began.started_ms, first.started_ms);
            assert!(read.copies.iter().all(|c| c.access() == Access::Auth));
            assert_eq!(ids(read.copies.iter().map(|c| c.event())), ids(&corpus));
            assert_eq!(net.counters(0).upgrades.len(), n);
        }
        let mut run = Spawn::of(&net, 0).history().start();
        let read = run.read(record.order(day(), lists), &mut record).await;
        let refused = Reason::Said(Closed::AuthRequired);
        assert_eq!((why(&read), read.read().is_empty()), (Some(refused), true));
        assert!(read.ended().is_last);
        assert_eq!(net.counters(0).auths.len(), 2);
    }
}

// Property: the reading with a login goes on below the time that the one without it read: no time is read twice, each copy
// that the relay lost is found once, and only the second one is the last. Source of truth: a relay that gives the newest
// 500 events to all, and what is older after a login.
#[tokio::test(start_paused = true)]
async fn a_login_reads_on() {
    let corpus = corpus(1_400);
    let kept: Vec<Event> = corpus.iter().skip(1).step_by(2).cloned().collect();
    let open_from = SYNTHETIC_BASE - 900;
    let is_in = AtomicBool::new(false);
    let members = Play {
        up: Box::new(move |text| {
            let sub = text.split('"').nth(3).unwrap_or_default();
            if text.starts_with(r#"["AUTH""#) {
                is_in.store(true, Ordering::Relaxed);
                let id = &text.split(r#""id":""#).nth(1).unwrap()[..64];
                let ok = format!(r#"["OK","{id}",true,""]"#);
                return Up::Later(vec![(Duration::ZERO, ok)]);
            }
            let is_old = number(text, "until").is_some_and(|until| until < open_from);
            if !text.starts_with(r#"["REQ""#) || !is_old || is_in.load(Ordering::Relaxed) {
                return Up::Pass(text.to_owned());
            }
            let no = format!(r#"["CLOSED","{sub}","auth-required: members only"]"#);
            let challenge = r#"["AUTH","who are you"]"#.to_owned();
            Up::Later(vec![(Duration::ZERO, challenge), (Duration::ZERO, no)])
        }),
        ..Play::pass()
    };
    let net = replay(config(kept.clone(), 1, Vec::new())).await;
    let tap = Tap::play(net.addr(0), members).await;
    let mut run = Spawn::at(tap.addr).history();
    run.auth = Some(identity(Signer::from_secret([7; 32]).unwrap(), Some(0)));
    let mut run = run.start();
    let mut record = Record::of(&corpus);
    let first = run.read(record.order(day(), false), &mut record).await;
    assert_eq!(why(&first), Some(Reason::Said(Closed::AuthRequired)));
    assert!(!first.ended().is_last);
    let reached = first.read().t_from;
    assert!((SYNTHETIC_BASE - 1_000..open_from).contains(&reached));
    let lost = |from| {
        corpus
            .iter()
            .step_by(2)
            .filter(move |e| e.created_at >= from)
    };
    assert_eq!(record.gone, ids(lost(reached)));

    let second = run.reading(&mut record, |_, _| ()).await;
    assert_eq!((why(&second), second.ended().is_last), (None, true));
    assert_eq!(
        second.began.window,
        Window {
            t_to: reached,
            ..day()
        }
    );
    assert_eq!(record.gone, ids(lost(0)));
    let came = |read: &Read, is_of: fn(u64, u64) -> bool| {
        let of = read.copies.iter().map(|c| c.event());
        ids(of.filter(|e| is_of(e.created_at, reached)))
    };
    // The last second of an answer can be cut, so it is of the second reading; and that one asks once more for the newest
    // event, as the proof that the relay answers.
    let (upper, lower) = (
        came(&first, |at, to| at >= to),
        came(&second, |at, to| at < to),
    );
    assert_eq!(upper.len() + lower.len(), kept.len());
    assert!(came(&second, |at, to| at >= to).len() <= 1);
}

// Property: a fault of our own is none of the relay: with no way out of this host a reading ends as held back by us, and
// one whose name has no address as a lost connection. Source of truth: the answer of the resolver and of the canary.
#[tokio::test(start_paused = true)]
async fn our_own_fault_is_none_of_the_relay() {
    let mut run = Spawn::of(&replay(config(Vec::new(), 1, Vec::new())).await, 0)
        .history()
        .start();
    *run.address.lock().unwrap() = None;
    for (path, reason) in [
        (Path::Works, Reason::ConnectionLost),
        (Path::Broken, Reason::Paused),
    ] {
        run.table.path(Some((run.clock.unix_ms(), path)));
        let mut record = Record::default();
        let read = run.read(record.order(day(), false), &mut record).await;
        assert_eq!(why(&read), Some(reason), "{path:?}");
        assert!(read.read().is_empty());
    }
}

// Property: a relay that never ends its answer holds no other: the reading of its neighbour is complete before the first
// one gives up. Source of truth: the clock, and the relay's events.
#[tokio::test(start_paused = true)]
async fn a_relay_in_trouble_holds_no_other() {
    let corpus = corpus(700);
    let net = replay(config(corpus.clone(), 1, vec![Hostile::NoEose])).await;
    let mut silent = Spawn::of(&net, 1).history().start();
    let mut honest = Spawn {
        relay: bigbrotr_core::RelayId(8),
        ..Spawn::of(&net, 0).history()
    }
    .beside(&silent);
    let (mut a, mut b) = (Record::default(), Record::default());
    let (first, second) = (a.order(day(), false), b.order(day(), false));
    let (silent, honest) = tokio::join!(silent.read(first, &mut a), honest.read(second, &mut b));
    assert_eq!((why(&silent), why(&honest)), (Some(Reason::NoAnswer), None));
    assert_eq!(honest.copies.len(), corpus.len());
    assert!(honest.ended().ended_ms < silent.ended().ended_ms);
}

// Property: the connection stays for the next reading, and one that the relay closed meanwhile costs a new connection and
// no reading. Source of truth: the upgrades that the relay saw.
#[tokio::test(start_paused = true)]
async fn a_connection_closed_between_two_readings() {
    let corpus = corpus(300);
    let (net, mut run) = relay_of(corpus.clone()).await;
    let mut record = Record::default();
    for upgrades in [1, 1, 2] {
        if upgrades == 2 {
            cut(net.clone()).await;
        }
        let read = run.read(record.order(day(), false), &mut record).await;
        assert_eq!((why(&read), read.copies.len()), (None, corpus.len()));
        assert_eq!(net.counters(0).upgrades.len(), upgrades);
    }
}

// Property: only the question that is out has an answer: an event and an end of an earlier one change nothing. Source of
// truth: a relay with one event, whose late frames carry another one and an end before the answer.
#[tokio::test(start_paused = true)]
async fn a_late_frame_answers_nothing() {
    let corpus = corpus(2);
    let relay = Raw::bind().await;
    let mut run = Spawn::at(relay.addr).history().start();
    let mut record = Record::default();
    let has = corpus[1].clone();
    let late = corpus[0].clone();
    let serves = async {
        let mut c = relay.accept().await;
        let mut before = "h0".to_owned();
        while let Some(message) = c.next().await {
            let ask = message.into_text().unwrap();
            let Some(sub) = ask.strip_prefix(r#"["REQ",""#) else {
                continue;
            };
            let sub = sub.split('"').next().unwrap().to_owned();
            let event = |sub: &str, e: &Event| {
                let json = String::from_utf8(e.to_json()).unwrap();
                format!(r#"["EVENT","{sub}",{json}]"#)
            };
            let end = |sub: &str| format!(r#"["EOSE","{sub}"]"#);
            let mut frames = vec![event(&before, &late), end(&before)];
            let asked = number(&ask, "since").unwrap_or(0)..=number(&ask, "until").unwrap();
            if asked.contains(&has.created_at) {
                frames.push(event(&sub, &has));
            }
            frames.push(end(&sub));
            for text in frames {
                c.send(&frame(true, 1, text.as_bytes())).await;
            }
            before = sub;
        }
    };
    let read = tokio::select! {
        read = run.read(record.order(day(), false), &mut record) => read,
        () = serves => panic!("the connection ended"),
    };
    assert_eq!(why(&read), None);
    assert_eq!(read.ids(), [(has.id, 1)].into());
}

// Property: an event of a kind that this installation does not keep says as much of the time as any other, is counted, and
// is no copy. Source of truth: the kinds of the relay's events.
#[tokio::test(start_paused = true)]
async fn kinds_that_are_not_kept() {
    let corpus = corpus(700);
    let net = replay(config(corpus.clone(), 1, Vec::new())).await;
    let mut run = Spawn::of(&net, 0).history();
    run.rule = Rule::of_kinds(
        KindPolicy::new(&[(Selector::Kind(Kind(7)), Level::Skip)], Level::Full).unwrap(),
    );
    let mut run = run.start();
    let mut record = Record::default();
    let read = run.read(record.order(day(), false), &mut record).await;
    let kept: Vec<&Event> = corpus.iter().filter(|e| e.kind != Kind(7)).collect();
    assert_eq!((why(&read), read.read()), (None, day()));
    assert_eq!(read.ids().len(), kept.len());
    let skipped = u32::try_from(corpus.len() - kept.len()).unwrap();
    assert_eq!(read.ended().rejected.get("skipped"), Some(&skipped));
}

// Property: a relay that states its limits is asked for no more than that. Source of truth: the limits of its document
// against the questions that it got.
#[tokio::test(start_paused = true)]
async fn stated_limits_are_kept() {
    let corpus = corpus(700);
    let (net, mut run) = relay_of(corpus.clone()).await;
    let limits = Limitation {
        max_limit: Some(90),
        max_message_length: Some(4_000),
        ..Limitation::default()
    };
    run.actor.stated(limits);
    for lists in [false, true] {
        let mut record = Record::default();
        let read = run.read(record.order(day(), lists), &mut record).await;
        assert_eq!((why(&read), read.ids().len()), (None, corpus.len()));
    }
    // The known events that did not come are asked by id, in questions of the same size.
    let (lost, kept) = corpus.split_at(200);
    let (small, mut run) = relay_of(kept.to_vec()).await;
    run.actor.stated(limits);
    for lists in [false, true] {
        let mut record = Record::of(&corpus);
        let read = run.read(record.order(day(), lists), &mut record).await;
        assert_eq!(
            (why(&read), &record.gone),
            (None, &ids(lost)),
            "lists {lists}"
        );
    }
    let small = small.counters(0).reqs;
    let by_id = small.iter().filter(|req| req.filters[0].ids.is_some());
    assert!(by_id.count() > 2);
    for req in net.counters(0).reqs.into_iter().chain(small) {
        let ids = req.filters[0].ids.as_ref().map_or(0, |ids| ids.len());
        assert!(ids <= (4_000 - 1_024) / 67, "{ids} ids");
        assert!(req.filters[0].limit.is_none_or(|limit| limit <= 90));
    }
}

// Property: while collect holds the history of a relay no question goes out, and all of them go out when the hold ends.
// Source of truth: the questions that the relay got in 100 s.
#[tokio::test(start_paused = true)]
async fn a_hold_stops_the_questions() {
    let (net, mut run) = relay_of(corpus(1_200)).await;
    let mut record = Record::default();
    run.actor.hold_history(true);
    run.actor.read(record.order(day(), false));
    tokio::time::sleep(Duration::from_secs(100)).await;
    assert_eq!(net.counters(0).requests.len(), 0);
    run.actor.hold_history(false);
    let read = run.reading(&mut record, |_, _| ()).await;
    assert_eq!((why(&read), read.copies.len()), (None, 1_200));
}

// Property: an answer that goes on past what was asked ends there, and the reading brings all the same what the relay has.
// Source of truth: the relay's events, and that no question reaches it with its limit.
#[tokio::test(start_paused = true)]
async fn a_relay_that_ignores_the_limit_floods_nothing() {
    let corpus = corpus(1_700);
    let net = replay(config(corpus.clone(), 1, Vec::new())).await;
    let ignores = Play {
        up: Box::new(|text| Up::Pass(text.replace(r#""limit":500"#, r#""limit":5000"#))),
        ..Play::pass()
    };
    let tap = Tap::play(net.addr(0), ignores).await.addr;
    let mut run = Spawn::at(tap).history().start();
    let mut record = Record::default();
    let read = run.read(record.order(day(), false), &mut record).await;
    assert_eq!(read.ended().end, End::Complete);
    holds(&read, corpus.iter(), "ignores the limit");
    // Three answers of 1,700, 1,180 and 660 events, cut at 520.
    assert_eq!(read.ended().rejected.get("over_limit"), Some(&3));
}
