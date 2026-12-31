//! `bandwidth` bounds what the past costs, and nothing else: all relays share it, live is outside it, and a wait for it is
//! ours. Source of truth: a meter in front of each relay, which counts the bytes that the kernel gave to the actor.

// clippy.toml allows these in #[test] functions only; the helpers below are test code too.
#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

mod common;

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use bigbrotr_core::Window;
use bigbrotr_core::reading::End;
use bigbrotr_net::bandwidth::Bandwidth;
use bigbrotr_replay::fixtures::{SYNTHETIC_BASE, synthetic_at};
use bigbrotr_replay::tap::{Play, Tap, Up};
use common::actor::{Paused, Record, Spawn, config, replay};
use common::meter::Meter;
use futures_util::future::join_all;
use tokio::time::{Instant, sleep};

const EVENTS: usize = 1_500;

fn window() -> Window {
    Window {
        t_from: SYNTHETIC_BASE,
        t_to: SYNTHETIC_BASE + u64::try_from(EVENTS).unwrap(),
    }
}

fn budget(rate: u64) -> Bandwidth {
    Bandwidth::new(rate, Arc::new(Paused::new())).unwrap()
}

/// Readings of four relays, by pages and by lists, take no more in all than the budget gives since the start, at each
/// moment; a live relay beside them is heard at once.
#[tokio::test(start_paused = true)]
async fn the_past_stays_under_it() {
    const RATE: u64 = 100_000;
    let net = replay(config(synthetic_at(EVENTS, SYNTHETIC_BASE), 4, Vec::new())).await;
    let quiet = replay(config(Vec::new(), 1, Vec::new())).await;
    let budget = budget(RATE);
    let start = Instant::now();
    let (mut meters, mut runs) = (Vec::new(), Vec::new());
    for relay in 0..4 {
        let meter = Meter::spawn(net.addr(relay)).await;
        let mut spawn = Spawn::at(meter.addr).history();
        spawn.bandwidth = Some(budget.clone());
        runs.push(spawn.start());
        meters.push(meter);
    }
    let mut live = Spawn::of(&quiet, 0);
    live.bandwidth = Some(budget.clone());
    let mut live = live.start();
    live.began().await;

    let is_done = AtomicBool::new(false);
    let readings = async {
        let readings = runs.iter_mut().enumerate().map(async |(n, run)| {
            let mut record = Record::default();
            let order = record.order(window(), n % 2 == 1);
            run.read(order, &mut record).await
        });
        let reads = join_all(readings).await;
        is_done.store(true, Ordering::Relaxed);
        reads
    };
    let watch = async {
        for event in synthetic_at(3_600, SYNTHETIC_BASE + 60) {
            if is_done.load(Ordering::Relaxed) {
                return;
            }
            let from = live.now_ms();
            quiet.publish(0, event);
            live.copy().await;
            assert_eq!(live.now_ms(), from, "live waited");
            let read = Meter::read_all(&meters.iter().collect::<Vec<_>>());
            let http: u64 = meters.iter().map(Meter::http).sum();
            let given = start.elapsed().as_millis() * u128::from(RATE) / 1_000;
            assert!(u128::from(read - http) <= given, "{read} of {given}");
            sleep(Duration::from_millis(250)).await;
        }
        panic!("no end of the readings");
    };
    let (reads, ()) = tokio::join!(readings, watch);
    for read in &reads {
        assert_eq!(
            (read.ended().end, read.ids().len()),
            (End::Complete, EVENTS)
        );
    }
    let sent: u64 = meters.iter().map(Meter::sent).sum();
    let least = Duration::from_millis(sent * 1_000 / RATE);
    assert!(start.elapsed() >= least);
    assert!(start.elapsed() < least * 2, "the budget is not used");
}

/// An answer that waits 35 s for the budget, more than a relay may be silent, is read to its end.
#[tokio::test(start_paused = true)]
async fn a_wait_for_it_is_no_silence() {
    const RATE: u64 = 100_000;
    for lists in [false, true] {
        let net = replay(config(synthetic_at(300, SYNTHETIC_BASE), 1, Vec::new())).await;
        let budget = budget(RATE);
        let last: Arc<Mutex<Option<Instant>>> = Arc::default();
        let (others, at) = (budget.clone(), last.clone());
        let (is_first, head) = (
            AtomicBool::new(true),
            if lists { "[\"NEG-MSG\"" } else { "[\"EVENT\"" },
        );
        // The first frame of the answer is larger than one take, and 35 s of takes come before the next one.
        let play = Play {
            down: Box::new(move |text| {
                if !text.starts_with(head) || !is_first.swap(false, Ordering::Relaxed) {
                    return Some(text.to_owned());
                }
                let takes: Vec<_> = (0..35).map(|_| others.take(others.size())).collect();
                let at = at.clone();
                tokio::spawn(async move {
                    for take in takes {
                        let mut take = take.await;
                        take.spend(take.bytes());
                        *at.lock().unwrap() = Some(Instant::now());
                    }
                });
                Some(format!("[{}{}", " ".repeat(300_000), &text[1..]))
            }),
            up: Box::new(|text| Up::Pass(text.to_owned())),
        };
        let tap = Tap::play(net.addr(0), play).await;
        let mut spawn = Spawn::at(tap.addr).history();
        spawn.bandwidth = Some(budget);
        let mut run = spawn.start();
        let start = Instant::now();
        let mut record = Record::default();
        let read = run.read(record.order(window(), lists), &mut record).await;
        assert_eq!((read.ended().end, read.ids().len()), (End::Complete, 300));
        let waited = last.lock().unwrap().unwrap() - start;
        assert!(waited > Duration::from_secs(34), "{waited:?}");
    }
}
