//! The live part of an actor over real sockets: what the relay sent and when, against what the live readings say that they
//! heard. The relays are `bigbrotr_replay`; the clock is paused and moves only when everything waits.

// clippy.toml allows these in #[test] functions only; the helpers below are test code too.
#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

mod common;

use std::sync::Arc;
use std::time::Duration;

use bigbrotr_core::keep::Rule;
use bigbrotr_core::path::Path;
use bigbrotr_core::policy::LiveLists;
use bigbrotr_core::reading::{End, LooksAt, Reason};
use bigbrotr_core::refusal::{Closed, Refusal as Refused};
use bigbrotr_core::sign::Signer;
use bigbrotr_core::{Access, Event, KindPolicy, Level, Method, Window};
use bigbrotr_net::actor::status::{NoLive, ReqFilter, Socket};
use bigbrotr_net::actor::{Began, Ended, Ladder, LiveSub, OwnFault, Report, Stop, Stored, UNHEARD};
use bigbrotr_replay::fixtures::{SYNTHETIC_BASE, sized_at, synthetic_at};
use bigbrotr_replay::tap::{Play, Tap, Up};
use bigbrotr_replay::{Handle, Hostile, Refusal};
use common::actor::{BASE_MS, Record, Spawn, config, identity, replay};
use common::log;
use tokio::sync::{mpsc, watch};
use tokio::time::sleep;

const HOUR_MS: i64 = 3_600_000;

fn secs(s: u64) -> Duration {
    Duration::from_secs(s)
}

/// `n` events of now.
fn events(n: usize) -> Vec<Event> {
    synthetic_at(n, SYNTHETIC_BASE + 60)
}

/// One relay in `mode`, which has no event.
async fn relay(mode: Option<Hostile>) -> Handle {
    let normal = usize::from(mode.is_none());
    replay(config(Vec::new(), normal, mode.into_iter().collect())).await
}

/// `ended` is the reading that `began`, and it ended for `reason`.
#[track_caller]
fn ends(began: &Began, ended: &Ended, reason: Option<Reason>) {
    let why = match ended.end {
        End::Complete => None,
        End::Short { reason, .. } => Some(reason),
    };
    assert_eq!((ended.started_ms, why), (began.started_ms, reason));
    assert!(ended.ended_ms >= ended.started_ms);
}

// Property: what the relay sends after its first answer is heard, and the reading ends at the stop: whole when the program
// ends, cut when the relay leaves, and with no word when the program lost its hold on the record. Source of truth: the
// clock and the event that the relay sent.
#[tokio::test(start_paused = true)]
async fn a_live_reading() {
    for why in [Some(Stop::Clean), Some(Stop::Removed), None] {
        let net = relay(None).await;
        let mut run = Spawn::of(&net, 0).start();
        let began = run.began().await;
        let of = (began.looks_at, began.access, began.window);
        assert_eq!(of, (LooksAt::Live, Access::Anon, Window::EMPTY));
        let sent = events(1).remove(0);
        net.publish(0, sent.clone());
        let copy = run.copy().await;
        assert_eq!((copy.event(), copy.method()), (&sent, Method::Live));
        sleep(secs(90)).await;
        let now = run.now_ms();
        let Some(why) = why else {
            drop(run.actor);
            assert!(run.reports.recv().await.is_none());
            continue;
        };
        let rest = run.stop(why).await;
        let [Report::Ended(ended)] = rest.as_slice() else {
            panic!("{rest:?}");
        };
        let cut = (why == Stop::Removed).then_some(Reason::Stopped);
        ends(&began, ended, cut);
        assert_eq!((ended.ended_ms, ended.received), (now, 1));
    }
}

// Property: a relay that sends its store on `limit: 0` gives stored events, which no live reading claims, and is asked for
// new ones alone from then on. Source of truth: 300 old events, and the filter of the next question.
#[tokio::test(start_paused = true)]
async fn a_relay_that_sends_its_store() {
    let old = synthetic_at(300, SYNTHETIC_BASE - 90_000);
    let net = replay(config(old.clone(), 1, Vec::new())).await;
    let store = Play {
        up: Box::new(|text| Up::Pass(text.replace(r#""limit":0"#, r#""limit":300"#))),
        ..Play::pass()
    };
    let tap = Tap::play(net.addr(0), store).await;
    let mut run = Spawn::at(tap.addr).start();
    for _ in &old {
        assert_eq!(run.copy().await.method(), Method::Req);
    }
    run.began().await;
    assert!(run.actor.status().limit_zero_ignored);
    net.kill(0).await;
    net.restart(0).await.unwrap();
    run.ended().await;
    let began = run.began().await;
    let reqs = net.counters(0).reqs;
    let since: Vec<_> = reqs.iter().map(|r| r.filters[0].since).collect();
    assert_eq!(since[0], None);
    assert!(since[1].unwrap() <= u64::try_from(began.started_ms / 1_000).unwrap());
}

// Property: with no end of the first answer a reading starts at the first event after 30 s, and what came before claims
// nothing. Source of truth: the times at which the relay sent its two events.
#[tokio::test(start_paused = true)]
async fn a_relay_that_never_ends_its_answer() {
    let net = relay(Some(Hostile::NoEose)).await;
    let mut run = Spawn::of(&net, 0).start();
    let sent = events(2);
    sleep(secs(10)).await;
    net.publish(0, sent[0].clone());
    assert_eq!(run.copy().await.method(), Method::Req);
    sleep(secs(40)).await;
    let now = run.now_ms();
    net.publish(0, sent[1].clone());
    assert_eq!(run.began().await.started_ms, now);
    assert_eq!(run.copy().await.method(), Method::Live);
}

// Property: a reading says every 10 minutes how far it got, ends whole after a day, and the next one follows on the same
// connection. Source of truth: the clock, and what the relay counted.
#[tokio::test(start_paused = true)]
async fn a_reading_of_a_day() {
    let net = relay(None).await;
    let mut run = Spawn::of(&net, 0).start();
    let began = run.began().await;
    let mut so_far = 0;
    let ended = loop {
        match run.next().await {
            Report::SoFar(got) => {
                so_far += 1;
                ends(&began, &got, None);
                assert_eq!(got.ended_ms, began.started_ms + so_far * 600_000);
            }
            Report::Ended(ended) => break ended,
            other => panic!("{other:?}"),
        }
    };
    ends(&began, &ended, None);
    assert_eq!(ended.ended_ms - began.started_ms, 24 * HOUR_MS);
    assert!(so_far >= 143, "{so_far}");
    assert_eq!(run.began().await.started_ms, ended.ended_ms);
    net.publish(0, events(1).remove(0));
    assert_eq!(run.copy().await.method(), Method::Live);
    let seen = net.counters(0);
    assert_eq!((seen.upgrades.len(), seen.live_closes.len()), (1, 1));
}

// Property: a reading ends when the connection breaks, and the relay is tried again, ever more seldom but at least every
// 6 hours and a fifth more, until it is back. Source of truth: the clock, and the times at which its name was looked up.
#[tokio::test(start_paused = true)]
async fn a_relay_that_goes_away() {
    let net = relay(None).await;
    let mut run = Spawn::of(&net, 0).start();
    let began = run.began().await;
    sleep(secs(1_000)).await;
    let gone = run.now_ms();
    net.kill(0).await;
    let ended = run.ended().await;
    ends(&began, &ended, Some(Reason::ConnectionLost));
    assert_eq!(ended.ended_ms, gone);
    sleep(secs(3 * 86_400)).await;
    assert_eq!(run.actor.status().socket, Socket::Backoff);
    let mut tried = Vec::new();
    while let Ok(at) = run.lookups.try_recv() {
        tried.push(at);
    }
    assert!((30..60).contains(&tried.len()), "{}", tried.len());
    let most = tried.windows(2).map(|w| w[1] - w[0]).max().unwrap();
    assert!(most <= secs(6 * 3_600 * 12 / 10 + 600), "{most:?}");
    net.restart(0).await.unwrap();
    let back = run.now_ms();
    let again = run.began().await;
    assert!(again.started_ms - back <= 7 * HOUR_MS + 600_000);
    assert_eq!(run.actor.status().attempts, 0);
}

// Property: a connection that is dead with no word ends its reading at the last frame that came, within `UNHEARD`. Source
// of truth: the time of the one event of a relay that answers no ping.
#[tokio::test(start_paused = true)]
async fn a_dead_connection() {
    let net = relay(Some(Hostile::NoPong)).await;
    let mut run = Spawn::of(&net, 0).start();
    let began = run.began().await;
    sleep(secs(50)).await;
    net.publish(0, events(1).remove(0));
    let heard = run.copy().await.recv_ms();
    let ended = run.ended().await;
    ends(&began, &ended, Some(Reason::ConnectionLost));
    assert_eq!(ended.ended_ms, heard);
    let unheard = i64::try_from(UNHEARD.as_millis()).unwrap();
    assert!(run.now_ms() - heard <= unheard);
}

// Property: time in which we did not read is not claimed. Up to 10 s in a minute a reading goes on; above that it ends where
// reading stopped first, nothing that came is lost, and the next one starts after a minute of reading. Our own hold never
// closes the subscription. Source of truth: the times of the holds and the events of the relay.
#[tokio::test(start_paused = true)]
async fn reading_is_held_by_us() {
    let net = relay(None).await;
    let mut run = Spawn::of(&net, 0).start();
    let mut began = run.began().await;
    let sent = events(6);
    for (n, sent) in sent.iter().enumerate() {
        let is_short = n == 0;
        sleep(secs(100)).await;
        let from = run.now_ms();
        run.actor.hold_reads(true);
        // The actor sees the hold before the event.
        sleep(secs(1)).await;
        net.publish(0, sent.clone());
        sleep(secs(if is_short { 4 } else { 14 })).await;
        run.actor.hold_reads(false);
        if is_short {
            assert_eq!(run.copy().await.event(), sent);
            continue;
        }
        let ended = run.ended().await;
        ends(&began, &ended, Some(Reason::Paused));
        assert_eq!(ended.ended_ms, from);
        assert_eq!(run.copy().await.event(), sent);
        began = run.began().await;
        assert_eq!(began.started_ms, from + 75_000);
    }
    assert_eq!(net.counters(0).live_closes.len(), 0);
    assert_eq!(net.counters(0).upgrades.len(), 1);
}

// Property: a relay that sends more than its share is read at our pace: no event of it is lost, no reading claims the time
// in which it was held, and after three such times in an hour it is left alone for an hour. Source of truth: the events
// that it sent, and the times of its subscriptions.
#[tokio::test(start_paused = true)]
async fn a_flood() {
    let net = relay(None).await;
    let mut spawn = Spawn::of(&net, 0);
    (spawn.limits.live_per_s, spawn.limits.burst) = (10, 20);
    let mut run = spawn.start();
    let began = run.began().await;
    let sent = events(600);
    for event in &sent {
        net.publish(0, event.clone());
    }
    let flood = run.now_ms();
    let mut copies = 0;
    let mut closed = None;
    while copies < sent.len() {
        match run.news().await {
            Report::Copy { .. } => copies += 1,
            Report::Ended(ended) => {
                ends(&began, &ended, Some(Reason::Paused));
                assert!(ended.ended_ms - flood < 2_000);
                assert!(closed.replace(ended).is_none());
            }
            other => panic!("{other:?}"),
        }
    }
    assert!(closed.is_some());
    let next = run.began().await;
    let closes = net.counters(0).live_closes.len();
    assert_eq!(closes, 1, "left alone");
    assert!(next.started_ms - flood >= HOUR_MS);
}

// Property: while collect does not take the reports, live is not read, and what came is there when collect goes on. Source
// of truth: 200 events, and a channel with room for 64.
#[tokio::test(start_paused = true)]
async fn collect_stands_still() {
    let net = relay(None).await;
    let mut run = Spawn::of(&net, 0).start();
    let began = run.began().await;
    let sent = events(200);
    for event in &sent {
        net.publish(0, event.clone());
    }
    let from = run.now_ms();
    sleep(secs(20)).await;
    let (mut copies, mut ended) = (0, None);
    while copies < sent.len() || ended.is_none() {
        match run.news().await {
            Report::Copy { .. } => copies += 1,
            Report::Ended(e) => ended = Some(e),
            other => panic!("{other:?}"),
        }
    }
    let ended = ended.unwrap();
    ends(&began, &ended, Some(Reason::Paused));
    assert_eq!(ended.ended_ms, from);
}

// Property: the governor closes live and opens it again on the same connection. Source of truth: the subscriptions that the
// relay holds.
#[tokio::test(start_paused = true)]
async fn live_is_closed_and_opened() {
    let net = relay(None).await;
    let mut run = Spawn::of(&net, 0).start();
    let began = run.began().await;
    run.actor.live(LiveSub::Close);
    let ended = run.ended().await;
    ends(&began, &ended, Some(Reason::Paused));
    sleep(secs(60)).await;
    assert_eq!(net.live_subscriptions(0), 0);
    run.actor.live(LiveSub::Open);
    run.began().await;
    assert_eq!(net.live_subscriptions(0), 1);
    assert_eq!(net.counters(0).upgrades.len(), 1);
}

// Property: a machine that slept heard nothing: the reading ends at the last frame before, on whatever comes first after it.
// A wall clock that is set back is no sleep. Source of truth: the step of the clock.
#[tokio::test(start_paused = true)]
async fn the_machine_slept() {
    let net = relay(None).await;
    let mut run = Spawn::of(&net, 0).start();
    let began = run.began().await;
    let sent = events(3);
    net.publish(0, sent[0].clone());
    let heard = run.copy().await.recv_ms();
    run.clock.step(-HOUR_MS);
    net.publish(0, sent[1].clone());
    run.copy().await;
    run.clock.step(3 * HOUR_MS);
    let ended = run.ended().await;
    ends(&began, &ended, Some(Reason::Paused));
    assert!(ended.ended_ms <= heard);
    run.began().await;
}

// Property: a relay that sends events with false signatures loses its reading, gives no copy, and is left alone for longer
// each time. Source of truth: the relay, which sends nothing else.
#[tokio::test(start_paused = true)]
async fn false_signatures() {
    let net = relay(Some(Hostile::BadSigs { per_s: 5 })).await;
    let mut run = Spawn::of(&net, 0).start();
    let mut waits = Vec::new();
    for _ in 0..3 {
        let began = run.began().await;
        let ended = run.ended().await;
        ends(&began, &ended, Some(Reason::BadEvents));
        assert_eq!(ended.rejected.get("bad_sig"), Some(&10));
        waits.push(run.now_ms());
    }
    let gaps: Vec<i64> = waits.windows(2).map(|w| w[1] - w[0]).collect();
    assert!(gaps[0] >= 720_000 && gaps[1] >= 1_440_000, "{gaps:?}");
}

// Property: an event above the limit counts and ends nothing; a message above it that is no event ends the connection, as
// nobody knows what it said. Source of truth: what the relay sent.
#[tokio::test(start_paused = true)]
async fn messages_above_the_limit() {
    let net = relay(None).await;
    let mut run = Spawn::of(&net, 0).start();
    let began = run.began().await;
    net.publish(0, sized_at(600 << 10, SYNTHETIC_BASE + 60));
    let small = events(1).remove(0);
    net.publish(0, small.clone());
    assert_eq!(run.copy().await.event(), &small);
    net.notice(0, &"x".repeat(600 << 10));
    let ended = run.ended().await;
    ends(&began, &ended, Some(Reason::BadEvents));
    assert_eq!(ended.received, 2);
    assert_eq!(ended.rejected.get("too_large"), Some(&1));
}

// Property: a server that says no is asked again after the time that it names, and it is no failure of the relay. Source of
// truth: `Retry-After` of 2 hours, and the times at which the server saw us.
#[tokio::test(start_paused = true)]
async fn a_server_that_refuses() {
    let no = Hostile::Refuse(Refusal::Upgrade {
        status: 429,
        retry_after_s: Some(7_200),
        headers: Vec::new(),
    });
    let net = relay(Some(no)).await;
    let mut run = Spawn::of(&net, 0).start();
    for _ in 0..2 {
        let Report::Refused {
            refusal,
            retry_after_s,
            ..
        } = run.news().await
        else {
            panic!("want a refusal");
        };
        assert_eq!((refusal, retry_after_s), (Refused::Http(429), Some(7_200)));
        assert_eq!(run.actor.status().socket, Socket::Refused);
    }
    let seen = net.counters(0).upgrades;
    assert!(seen[1] - seen[0] >= secs(7_200));
    net.set_hostile(0, None).unwrap();
    run.began().await;
}

// Property: a relay that says "slow down" keeps its connection and is asked again later, and one that says it to every
// question gets a few of them an hour. Source of truth: the questions that the relay got in a day.
#[tokio::test(start_paused = true)]
async fn a_relay_that_says_slow_down() {
    let net = relay(None).await;
    let mut run = Spawn::of(&net, 0).start();
    let began = run.began().await;
    net.closed(0, "rate-limited: slow down");
    let ended = run.ended().await;
    ends(&began, &ended, Some(Reason::Said(Closed::RateLimited)));
    assert!(matches!(run.news().await, Report::Refused { .. }));
    run.began().await;
    assert_eq!(net.counters(0).upgrades.len(), 1);

    let always = Hostile::Refuse(Refusal::RateLimited { per_minute: 0 });
    let net = relay(Some(always)).await;
    let run = Spawn::of(&net, 0).start();
    let mut reports = run.reports;
    tokio::spawn(async move { while reports.recv().await.is_some() {} });
    sleep(secs(86_400)).await;
    let asked = net.counters(0).requests.len();
    assert!((24..=150).contains(&asked), "{asked} questions");
}

// Property: a relay that lets nobody read is left alone until a probe finds that it does. Source of truth: the connections
// that the relay saw in two days.
#[tokio::test(start_paused = true)]
async fn a_relay_that_refuses_to_be_read() {
    for (mode, why) in [
        (Hostile::AuthRead, NoLive::AuthRequired),
        (Hostile::RefuseOpen, NoLive::Blocked),
    ] {
        let net = relay(Some(mode)).await;
        let mut run = Spawn::of(&net, 0).start();
        sleep(secs(2 * 86_400)).await;
        assert_eq!(run.actor.status().no_live, Some(why));
        assert_eq!(net.counters(0).upgrades.len(), 1);
        net.set_hostile(0, None).unwrap();
        run.actor.probe().await.unwrap();
        run.began().await;
        assert_eq!(run.actor.status().no_live, None);
    }
}

// Property: with a key the relay that asks for a login gets it and is read with it; a challenge alone gets no answer, and a
// key that the relay does not take is tried once. Source of truth: the logins that the relay saw.
#[tokio::test(start_paused = true)]
async fn a_login() {
    let key = || Some(identity(Signer::from_secret([7; 32]).unwrap(), Some(0)));
    let net = relay(Some(Hostile::AuthRead)).await;
    let mut spawn = Spawn::of(&net, 0);
    spawn.auth = key();
    let mut run = spawn.start();
    assert_eq!(run.began().await.access, Access::Auth);
    net.publish(0, events(1).remove(0));
    assert_eq!(run.copy().await.access(), Access::Auth);
    let auths = net.counters(0).auths;
    assert_eq!(auths.len(), 1);
    let tags = &auths[0].tags;
    assert!(tags.contains(&vec!["relay".to_owned(), run.url.to_string()]));

    let net = relay(Some(Hostile::AuthorOnly)).await;
    let mut spawn = Spawn::of(&net, 0);
    spawn.auth = key();
    let mut run = spawn.start();
    assert_eq!(run.began().await.access, Access::Anon);
    sleep(secs(3_600)).await;
    assert_eq!(net.counters(0).auths.len(), 0);
}

// Property: the log holds no byte of the key, and none that a relay chose: not its challenge, its refusal or its answer.
// Source of truth: words that only the relay of this test says, and the key.
#[tokio::test(start_paused = true)]
async fn a_login_leaves_nothing_in_the_log() {
    const SECRET: [u8; 32] = [7; 32];
    let text = log::Text::of_this_thread();
    let net = relay(None).await;
    for accepted in [true, false] {
        for is_live in [true, false] {
            let says = Play {
                up: Box::new(move |text| {
                    let word = text.split('"').nth(3).unwrap();
                    let answers = if text.starts_with(r#"["AUTH""#) {
                        let id = text.split(r#""id":""#).nth(1).unwrap();
                        vec![format!(
                            r#"["OK","{}",{accepted},"restricted: markok"]"#,
                            &id[..64]
                        )]
                    } else {
                        vec![
                            r#"["AUTH","markchallenge"]"#.to_owned(),
                            format!(r#"["CLOSED","{word}","auth-required: markclosed"]"#),
                        ]
                    };
                    Up::Later(answers.into_iter().map(|t| (Duration::ZERO, t)).collect())
                }),
                ..Play::pass()
            };
            let tap = Tap::play(net.addr(0), says).await;
            let mut spawn = Spawn::at(tap.addr);
            spawn.live = is_live;
            spawn.auth = Some(identity(Signer::from_secret(SECRET).unwrap(), Some(0)));
            let mut run = spawn.start();
            if !is_live {
                let mut record = Record::default();
                let window = Window {
                    t_from: 0,
                    t_to: SYNTHETIC_BASE,
                };
                run.read(record.order(window, false), &mut record).await;
            }
            sleep(secs(600)).await;
            run.stop(Stop::Clean).await;
            let sent = tap.log();
            assert!(sent.iter().any(|f| f.out && f.head().0 == "AUTH"));
        }
    }
    let said = text.take();
    assert!(!said.is_empty());
    let key: String = SECRET.iter().map(|b| format!("{b:02x}")).collect();
    for bad in ["mark", key.as_str(), &format!("{SECRET:?}")] {
        assert!(!said.contains(bad), "{bad}");
    }
}

// Property: while the clock of this host is wrong no login goes out, which is a fault of ours and none of the relay; the
// login goes out once the clock is right. Source of truth: the logins that the relay saw.
#[tokio::test(start_paused = true)]
async fn a_login_waits_for_the_clock() {
    let net = relay(Some(Hostile::AuthRead)).await;
    let (offset, watched) = watch::channel(Some(3_600));
    let mut spawn = Spawn::of(&net, 0);
    let key = Arc::new(Signer::from_secret([7; 32]).unwrap());
    spawn.auth = Some(bigbrotr_net::auth::Identity::new(key, watched));
    let mut run = spawn.start();
    sleep(secs(3_600)).await;
    assert_eq!(run.actor.own_fault(), Some(OwnFault::Clock));
    assert_eq!(run.actor.status().no_live, None);
    assert_eq!(net.counters(0).auths.len(), 0);
    offset.send_replace(Some(0));
    assert_eq!(run.began().await.access, Access::Auth);
    assert_eq!(run.actor.own_fault(), None);
}

// Property: while the network of this host takes no new connection, the relay did not fail: it is tried again as soon as the
// network works. Source of truth: the probe of the network.
#[tokio::test(start_paused = true)]
async fn our_network_is_down() {
    let net = relay(None).await;
    let mut run = Spawn::of(&net, 0).start();
    run.began().await;
    run.table.path(Some((run.now_ms(), Path::Broken)));
    let address = run.address.lock().unwrap().take();
    net.kill(0).await;
    net.restart(0).await.unwrap();
    run.ended().await;
    sleep(secs(5 * 86_400)).await;
    assert_eq!(run.actor.own_fault(), Some(OwnFault::Path));
    assert!(run.actor.status().failed_run <= 1);
    *run.address.lock().unwrap() = address;
    let works = run.now_ms();
    run.table.path(None);
    assert!(run.began().await.started_ms - works < 5_000);
}

// Property: a relay that does not take a list of kinds, or gives it no answer, is asked with the next filter on the same
// connection. Source of truth: a relay that refuses each list, and the filters that it saw.
#[tokio::test(start_paused = true)]
async fn the_filter_that_a_relay_takes() {
    let lists = LiveLists::of(&KindPolicy::new(&[], Level::Full).unwrap(), []).unwrap();
    for answers in [true, false] {
        let net = relay(None).await;
        let refuses = Play {
            up: Box::new(move |text| match text.contains(r#""kinds""#) {
                false => Up::Pass(text.to_owned()),
                true if answers => {
                    let sub = text.split('"').nth(3).unwrap();
                    Up::Answer(format!(r#"["CLOSED","{sub}","error: too many kinds"]"#))
                }
                true => Up::Later(Vec::new()),
            }),
            ..Play::pass()
        };
        let tap = Tap::play(net.addr(0), refuses).await;
        let mut spawn = Spawn::at(tap.addr);
        spawn.live_lists = Some(watch::channel(Arc::new(lists.clone())).1);
        let mut run = spawn.start();
        assert_eq!(run.began().await.kinds, None, "answers {answers}");
        assert_eq!(run.actor.status().live_filter, Some(ReqFilter::All));
        assert_eq!(net.counters(0).upgrades.len(), 1);
        let asked = tap.log();
        let lists = asked
            .iter()
            .filter(|f| f.out && f.text.contains(r#""kinds""#));
        assert_eq!(lists.count(), 2, "the known kinds, then the public ones");
    }
}

// Property: live waits for no history: it hears every event while the reading of the past stands still, with no room in
// memory and with nobody who takes its reports. Source of truth: the events that the relay sent.
#[tokio::test(start_paused = true)]
async fn live_waits_for_no_history() {
    let past = synthetic_at(900, SYNTHETIC_BASE - 900);
    let net = replay(config(past, 1, Vec::new())).await;
    for has_room in [true, false] {
        let (sink, _full) = mpsc::channel(1);
        let mut spawn = Spawn::of(&net, 0);
        spawn.past = Some(sink);
        let mut run = spawn.start();
        run.began().await;
        let window = Window {
            t_from: 0,
            t_to: SYNTHETIC_BASE,
        };
        if !has_room {
            run.pool.let_history(false);
        }
        run.actor.read(Record::default().order(window, false));
        sleep(secs(5)).await;
        for event in events(100) {
            net.publish(0, event.clone());
            assert_eq!(run.copy().await.event(), &event);
        }
        sleep(secs(3_600)).await;
        while let Ok(report) = run.reports.try_recv() {
            assert!(matches!(report, Report::SoFar(_)), "{report:?}");
        }
    }
}

// Property: a start goes on where the process before stood: a relay that failed waits for its time, but no longer than the
// longest wait there is, when the clock was set back. Source of truth: the time of the first lookup.
#[tokio::test(start_paused = true)]
async fn a_start_keeps_the_wait() {
    let net = relay(None).await;
    for (left_ms, waits) in [(600_000, 600), (30 * 24 * HOUR_MS, 6 * 3_600), (-5, 0)] {
        let mut spawn = Spawn::of(&net, 0);
        spawn.stored = Stored {
            ladder: Ladder {
                failures: 3,
                next_attempt_ms: Some(BASE_MS + left_ms),
            },
            ..Stored::default()
        };
        let mut run = spawn.start();
        let from = tokio::time::Instant::now();
        let first = run.lookups.recv().await.unwrap();
        assert_eq!((first - from).as_secs(), waits);
    }
}

// Property: with no kind to keep there is no live connection at all. Source of truth: what the relay saw.
#[tokio::test(start_paused = true)]
async fn no_kind_to_keep() {
    let net = relay(None).await;
    let mut spawn = Spawn::of(&net, 0);
    spawn.rule = Rule::of_kinds(KindPolicy::all(Level::Skip));
    let _run = spawn.start();
    sleep(secs(3_600)).await;
    assert_eq!(net.counters(0).upgrades.len(), 0);
}
