//! The probe of a relay (`Handle::probe`) over real sockets: what the relay can do against what the probe says of it, and no
//! word where nothing was measured.

// clippy.toml allows these in #[test] functions only; the helpers below are test code too.
#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

mod common;

use std::sync::Arc;
use std::time::Duration;

use bigbrotr_core::policy::LiveLists;
use bigbrotr_core::sign::Signer;
use bigbrotr_core::{Access, Class as Speaks, KindPolicy, Level};
use bigbrotr_net::actor::status::{NoLive, ReqFilter};
use bigbrotr_net::actor::{Report, Stop};
use bigbrotr_net::probe::{End, Probed, Step};
use bigbrotr_replay::fixtures::synthetic_at;
use bigbrotr_replay::{Class, Config, Handle, Hostile, Refusal};
use common::actor::{BASE_MS, Spawn, config, identity, replay};
use tokio::sync::watch;

/// Now, in seconds, by the clock of the tests.
const NOW: u64 = BASE_MS.unsigned_abs() / 1_000;

/// A relay in `mode` with 100 events of a day ago and 50 of the last minutes.
async fn relay(class: Option<Class>, mode: Option<Hostile>) -> Handle {
    let old = synthetic_at(100, NOW - 86_400);
    let new = synthetic_at(50, NOW - 600);
    let normal = usize::from(mode.is_none());
    replay(Config {
        classes: class.into_iter().collect(),
        ..config([old, new].concat(), normal, mode.into_iter().collect())
    })
    .await
}

async fn probe(net: &Handle, change: impl FnOnce(&mut Spawn)) -> (Option<Probed>, Vec<Report>) {
    let mut spawn = Spawn::of(net, 0).history();
    change(&mut spawn);
    let run = spawn.start();
    let ids = synthetic_at(100, NOW - 86_400)
        .iter()
        .map(|e| e.id)
        .collect();
    let probed = run.actor.probe(ids).await.ok();
    (probed, run.stop(Stop::Clean).await)
}

// Property: the probe says how a relay can be read, by what the relay did and never by what it states, and sends nothing of
// it to collect. Source of truth: the class and the mode in which the relay was started.
#[tokio::test(start_paused = true)]
async fn what_a_relay_can_do() {
    let paged = Some(Class::Paged);
    for (name, class, mode, want) in [
        ("lists", None, None, Speaks::Nip77),
        ("pages", paged, None, Speaks::Paged),
        (
            "ignores until",
            paged,
            Some(Hostile::IgnoreUntil),
            Speaks::Live,
        ),
        ("never ends", paged, Some(Hostile::NoEose), Speaks::Live),
        (
            "wants a login",
            None,
            Some(Hostile::AuthRead),
            Speaks::Nip77,
        ),
        ("empty", paged, Some(Hostile::EmptyAnswer), Speaks::Live),
        (
            "lists for members",
            None,
            Some(Hostile::AuthNeg),
            Speaks::Paged,
        ),
        ("forges", paged, Some(Hostile::Malformed), Speaks::Paged),
    ] {
        let net = relay(class, mode).await;
        let (probed, reports) = probe(&net, |_| ()).await;
        let probed = probed.unwrap();
        assert_eq!(probed.probe.class, want, "{name}: {:?}", probed.steps);
        let of = (
            probed.probe.auth_required,
            probed.probe.broad_filters_refused,
        );
        assert_eq!(of, (name == "wants a login", name == "empty"), "{name}");
        assert!(reports.is_empty(), "{name}: {reports:?}");
        assert!(net.counters(0).requests.len() <= 4, "{name}");
    }
}

// Property: nothing measured is no result: a refusal, no way to the relay, no room in memory, or a stop. Source of truth:
// each of them alone, on a relay that answers.
#[tokio::test(start_paused = true)]
async fn nothing_measured_is_no_result() {
    let refused = Refusal::Upgrade {
        status: 429,
        retry_after_s: None,
        headers: Vec::new(),
    };
    let slow = Refusal::RateLimited { per_minute: 0 };
    for mode in [refused, slow] {
        let net = relay(None, Some(Hostile::Refuse(mode))).await;
        assert_eq!(probe(&net, |_| ()).await.0, None);
    }
    let net = relay(None, None).await;
    assert_eq!(probe(&net, |s| s.at = None).await.0, None);
    let no_room = |s: &mut Spawn| _ = s.pool.credit().set(0);
    assert_eq!(probe(&net, no_room).await.0, None);
    let net = relay(None, Some(Hostile::NoEose)).await;
    let run = Spawn::of(&net, 0).history().start();
    let probed = run.actor.probe(Vec::new());
    tokio::time::sleep(Duration::from_secs(5)).await;
    run.actor.stop(Stop::Clean);
    assert!(probed.await.is_err());
}

// Property: a relay that refuses a filter with no kinds is asked by a list of kinds, and the next readings of the past keep
// what it took. Source of truth: the questions that the relay got.
#[tokio::test(start_paused = true)]
async fn the_filter_that_a_relay_takes() {
    let net = relay(Some(Class::Paged), Some(Hostile::RefuseOpen)).await;
    let lists = LiveLists::of(&KindPolicy::new(&[], Level::Full).unwrap(), []).unwrap();
    let mut spawn = Spawn::of(&net, 0).history();
    spawn.live_lists = Some(watch::channel(Arc::new(lists)).1);
    let run = spawn.start();
    let part = bigbrotr_net::actor::Part::All;
    assert_eq!(run.actor.asks(part), None);
    let probed = run.actor.probe(Vec::new()).await.unwrap();
    assert_eq!(probed.probe.filter, ReqFilter::Known);
    assert_eq!(probed.probe.class, Speaks::Paged);
    let kinds = run.actor.asks(part).unwrap();
    assert!(kinds.iter().all(|k| !(20_000..30_000).contains(&k.0)));
}

// Property: a relay that shows nothing on a wide question but serves an id gets no live subscription, until a probe finds
// that it changed. Source of truth: the relay, and the subscriptions that it holds.
#[tokio::test(start_paused = true)]
async fn a_relay_that_hides_what_it_has() {
    let net = relay(Some(Class::Paged), Some(Hostile::EmptyAnswer)).await;
    let mut run = Spawn::of(&net, 0).start();
    run.began().await;
    let ids: Vec<_> = synthetic_at(100, NOW - 86_400)
        .iter()
        .map(|e| e.id)
        .collect();
    let probed = run.actor.probe(ids.clone()).await.unwrap();
    let served = probed
        .steps
        .iter()
        .any(|s| matches!(s, Step::Ids { served, .. } if *served > 0));
    assert!(served && probed.probe.broad_filters_refused);
    run.ended().await;
    tokio::time::sleep(Duration::from_secs(3_600)).await;
    let hides = Some(NoLive::BroadFiltersRefused);
    assert_eq!(
        (net.live_subscriptions(0), run.actor.status().no_live),
        (0, hides)
    );
    net.set_hostile(0, None).unwrap();
    let probed = run.actor.probe(ids).await.unwrap();
    assert!(!probed.probe.broad_filters_refused);
    run.began().await;
}

// Property: with a key the probe says what the relay lets it read after a login, and that without one it lets nobody.
// Source of truth: the relay, which answers a connection that logged in alone.
#[tokio::test(start_paused = true)]
async fn behind_a_login() {
    let net = relay(Some(Class::Paged), Some(Hostile::AuthRead)).await;
    let key = |s: &mut Spawn| {
        s.auth = Some(identity(Signer::from_secret([7; 32]).unwrap(), Some(0)));
    };
    let probed = probe(&net, key).await.0.unwrap();
    assert!(probed.probe.auth_required);
    assert_eq!(probed.probe.class, Speaks::Paged);
    let lives = probed.steps.iter().filter_map(|s| match s {
        Step::Live { asks, end, .. } => Some((asks.access, *end)),
        _ => None,
    });
    let refused = End::Closed {
        access: true,
        blocked: false,
    };
    assert_eq!(
        lives.collect::<Vec<_>>(),
        [(Access::Anon, refused), (Access::Auth, End::Eose)]
    );
    // A clock that is wrong keeps the login from going out: then nobody knows.
    let late = |s: &mut Spawn| {
        s.auth = Some(identity(Signer::from_secret([7; 32]).unwrap(), Some(9_999)));
    };
    assert_eq!(probe(&net, late).await.0, None);
}
