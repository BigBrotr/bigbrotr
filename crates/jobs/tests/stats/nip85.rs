//! The NIP-85 assertions of the runs (docs/spec/nip85.md#signing) on real engines. The runs are rows written here, so
//! what an assertion must say of a key is known without a computation; every stored event is checked by its signature.

use std::collections::BTreeMap;
use std::num::NonZeroUsize;
use std::time::{Duration, SystemTime};

use bigbrotr_core::nip19::{self, Input};
use bigbrotr_core::policy::Selector;
use bigbrotr_core::rank::Stop;
use bigbrotr_core::sign::{Nip85Secret, seeds_hash};
use bigbrotr_core::url::canonical;
use bigbrotr_core::{Event, Kind, KindPolicy, Level, PubKey, parse, verify};
use bigbrotr_jobs::graph::View;
use bigbrotr_jobs::nip85::{self, Publishing, Signed};
use bigbrotr_jobs::stats::run::{InTurns, Job, Session};
use bigbrotr_store::governor::Turns;
use bigbrotr_store::pg::rows::own_events::{self, OwnEvent, Publication};

use crate::rig::{D, DAY, Rig, T, after, hex32};

/// The first second after the insert day `D`.
const CUT: u64 = T + DAY;
/// The path of the second one is a credential.
const RELAYS: [&str; 2] = [
    "wss://one.example",
    "wss://two.example/3f9a7c1e5b2d4860a1c3e5f7092b4d6e",
];
/// `rank_runs.first_ca` of a key with no stored event.
const NONE: u64 = u64::MAX;

/// The view of `seeds`, which publishes to `relays` with the secret `[secret; 32]`.
fn view(seeds: &[u8], secret: u8, relays: &[&str]) -> View {
    View {
        seeds: seeds.iter().map(|&seed| PubKey([seed; 32])).collect(),
        publish: Some(Publishing {
            secret: Nip85Secret::from_bytes([secret; 32]),
            relays: relays.iter().map(|r| canonical(r).unwrap()).collect(),
            controller: Some(PubKey([0xcc; 32])),
            name: Some("Example Observatory".to_owned()),
            kinds: KindPolicy::all(Level::Full),
        }),
        bound: 1 << 30,
        threads: NonZeroUsize::MIN,
        stop: Stop::RUN,
    }
}

fn service(view: &View) -> [u8; 32] {
    view.service_key().unwrap().0
}

/// One key of a run: its bytes, `rank`, `followers` and `first_ca`.
type Key = (String, u8, u32, u64);

/// Writes the converged run `run` of `view` at the insert day `as_of`: `keys` are the first positions, all of them above
/// the floor, and one more key is below it.
async fn write(rig: &Rig, view: &View, run: u32, as_of: i32, keys: &[Key]) {
    let seeds: Vec<String> = view.seeds.iter().map(|s| hex::encode(s.0)).collect();
    let seeds = seeds.join("', '");
    rig.ch(&format!(
        "INSERT INTO rank_runs (run, as_of, started, ended, seeds, seeds_hash, algorithm, nodes, listed, dangling, edges, \
           aged_lists, passes, l1, converged, floor, max_score, service_key) \
         SELECT {run}, {as_of}, now64(3), now64(3), arrayMap(s -> unhex(s), ['{seeds}']), unhex('{}'), 1, 90, 80, 10, 700, \
           60, 50, 1e-9, 1, {}, 0.5, unhex('{}')",
        hex::encode(seeds_hash(&view.seeds)),
        keys.len(),
        view.service_key().map_or("0".repeat(64), |key| hex::encode(key.0)),
    ))
    .await;
    let below: Key = (hex32(0xfe, 0xfe), 0, 1, NONE);
    let rows: Vec<String> = keys
        .iter()
        .chain([&below])
        .zip(1..)
        .map(|((key, rank, followers, first), position)| {
            let below = u8::from(position > keys.len());
            format!("({run}, {below}, unhex('{key}'), {position}, 0.1, {rank}, {position}, {followers}, {first}, 1, 2, 3, 4, 5)")
        })
        .collect();
    let rows = rows.join(", ");
    rig.ch(&format!("INSERT INTO rank VALUES {rows}")).await;
}

/// The signing of the run that waits, a minute after the insert day `as_of` closed.
async fn sign(rig: &Rig, view: &View, as_of: i32) -> Option<Signed> {
    try_sign(rig, view, after(as_of)).await.unwrap()
}

async fn try_sign(
    rig: &Rig,
    view: &View,
    now: SystemTime,
) -> Result<Option<Signed>, bigbrotr_jobs::Error> {
    let mut session = Session::open(rig.job()).await.unwrap();
    let sign = nip85::sign(rig.job(), &mut session, view, now);
    rig.beside_collect(sign).await
}

/// The own events of `key` by address, with their events: each one is signed by it, belongs to the publication and says
/// nothing of a secret path.
async fn events(rig: &Rig, key: [u8; 32]) -> BTreeMap<String, (OwnEvent, Event)> {
    let stored = own_events::of_key(rig.db.postgres(), &key).await.unwrap();
    let events = stored.into_iter().map(|own| {
        let event = parse(&own.event).unwrap().event;
        verify::signature(&event.id, &event.pubkey, &event.sig).unwrap();
        assert!(!String::from_utf8_lossy(&own.event).contains("3f9a7c1e"));
        assert_eq!(
            (own.publication, own.pubkey, own.id),
            (Publication::Nip85, event.pubkey.0, event.id.0)
        );
        assert_eq!(own.created_at.unsigned_abs(), event.created_at);
        assert_eq!(own.kind, i32::from(event.kind.0));
        (own.addr.clone(), (own, event))
    });
    events.collect()
}

/// The sends of the events of `key`: the address of each and its relay.
async fn sends(rig: &Rig, key: [u8; 32]) -> Vec<(String, String)> {
    let sql = "SELECT e.addr, s.relay_url FROM own_event_send s JOIN own_events e ON e.id = s.event \
               WHERE e.pubkey = $1 AND s.sent_at IS NULL ORDER BY 1, 2";
    let rows = rig.db.postgres().query(sql, &[&&key[..]]).await.unwrap();
    rows.iter().map(|r| (r.get(0), r.get(1))).collect()
}

fn at(key: &str) -> String {
    format!("30382:{key}")
}

/// The value of the tag `name` of `event`.
fn value<'a>(event: &'a Event, name: &str) -> Option<&'a str> {
    let tag = event.tags.iter().find(|tag| tag[0] == name)?;
    Some(&tag[1])
}

fn keys(ranks: &[(u8, u8)]) -> Vec<Key> {
    let key = |&(key, rank): &(u8, u8)| (hex32(key, 1), rank, 10, 1_600_000_000);
    ranks.iter().map(key).collect()
}

// Property: while the keys of the newest run are gone, the run before it is in force and is not signed over it: each event
// keeps its bytes. The run that replaces the lost one is signed. Source of truth: docs/spec/nip85.md#signing, the runs
// written here.
#[tokio::test]
async fn no_older_run_is_signed() {
    let rig = Rig::new().await;
    let view = view(&[1, 2], 9, &RELAYS);
    let me = service(&view);
    write(&rig, &view, 1, D, &keys(&[(0xa0, 100), (0x0b, 50)])).await;
    assert_eq!(sign(&rig, &view, D).await.unwrap().run, 1);
    let newer = keys(&[(0xa0, 90), (0xc0, 60)]);
    write(&rig, &view, 2, D + 1, &newer).await;
    assert_eq!(sign(&rig, &view, D + 1).await.unwrap().run, 2);
    let signed = events(&rig, me).await;
    rig.ch("ALTER TABLE rank DROP PARTITION 2").await;
    assert_eq!(sign(&rig, &view, D + 1).await, None);
    assert_eq!(events(&rig, me).await, signed);
    write(&rig, &view, 3, D + 2, &newer).await;
    assert_eq!(sign(&rig, &view, D + 2).await.unwrap().run, 3);
}

// nip85::changed_only, nip85::leave_floor_deletes. Property: the first run of a view signs every key of its floor set
// and nothing below it; the next one only the keys whose tags changed or that came in, and every other event keeps its
// bytes; a key that left has a kind 5 with its `a` and `k` tags at the same address, which a later run leaves alone; a
// key that comes back has a later date than its deletion; each new event goes to each relay, and a run is signed once.
// More keys than one part are all there. Source of truth: the runs written here, docs/spec/nip85.md#signing.
#[tokio::test]
async fn changed_only() {
    let rig = Rig::new().await;
    let view = view(&[1, 2], 9, &RELAYS);
    let me = service(&view);
    let many: Vec<Key> = (0..1_001).map(|n| (hex32(0x40, n), 3, 5, NONE)).collect();
    let floor = |ranks: &[(u8, u8)]| [keys(ranks), many.clone()].concat();
    let [a, b, c, e] = [0xa0, 0x0b, 0xc0, 0xe0].map(|first| hex32(first, 1));
    write(
        &rig,
        &view,
        1,
        D,
        &floor(&[(0xa0, 100), (0x0b, 50), (0xc0, 20)]),
    )
    .await;
    let first = sign(&rig, &view, D).await.unwrap();
    assert_eq!(
        (first.run, first.assertions, first.deletions),
        (1, 1_004, 0)
    );
    assert_eq!(sign(&rig, &view, D).await, None);
    let one = events(&rig, me).await;
    assert_eq!(one.len(), 1_005);
    assert!(one.values().all(|(_, event)| event.created_at == CUT));
    assert_eq!(value(&one[&at(&many[9].0)].1, "first_created_at"), None);
    let said = &one[&at(&a)].1;
    let expected = [
        ("d", a.as_str()),
        ("rank", "100"),
        ("followers", "10"),
        ("first_created_at", "1600000000"),
        ("post_cnt", "1"),
        ("reply_cnt", "2"),
        ("reactions_cnt", "3"),
        ("reports_cnt_recd", "4"),
        ("reports_cnt_sent", "5"),
    ];
    assert_eq!(
        said.tags,
        expected.map(|(name, value)| vec![name.to_owned(), value.to_owned()])
    );
    assert_eq!((said.kind.0, said.content.as_str()), (30382, ""));
    assert_eq!(sends(&rig, me).await.len(), 2 * 1_005);

    write(
        &rig,
        &view,
        2,
        D + 1,
        &floor(&[(0xa0, 100), (0x0b, 51), (0xe0, 9)]),
    )
    .await;
    let second = sign(&rig, &view, D + 1).await.unwrap();
    assert_eq!((second.run, second.assertions, second.deletions), (2, 2, 1));
    let two = events(&rig, me).await;
    let changed: Vec<&String> = two
        .keys()
        .filter(|addr| two.get(*addr) != one.get(*addr))
        .collect();
    let mut expected = ["0:".to_owned(), at(&b), at(&c), at(&e)];
    expected.sort();
    assert_eq!(changed, expected.iter().collect::<Vec<_>>());
    assert_eq!(value(&two[&at(&b)].1, "rank"), Some("51"));
    let gone = &two[&at(&c)].1;
    let a_tag = format!("30382:{}:{c}", hex::encode(me));
    assert_eq!(
        gone.tags,
        [
            vec!["a".to_owned(), a_tag],
            vec!["k".to_owned(), "30382".to_owned()]
        ]
    );
    assert_eq!((gone.kind.0, gone.created_at), (5, CUT + DAY));

    // Nothing changes but the cut; then the key comes back as it was.
    write(
        &rig,
        &view,
        3,
        D + 2,
        &floor(&[(0xa0, 100), (0x0b, 51), (0xe0, 9)]),
    )
    .await;
    let third = sign(&rig, &view, D + 2).await.unwrap();
    assert_eq!((third.assertions, third.deletions), (0, 0));
    assert_eq!(events(&rig, me).await[&at(&c)], two[&at(&c)]);
    write(
        &rig,
        &view,
        4,
        D + 3,
        &floor(&[(0xa0, 100), (0x0b, 51), (0xe0, 9), (0xc0, 20)]),
    )
    .await;
    assert_eq!(sign(&rig, &view, D + 3).await.unwrap().assertions, 1);
    let back = &events(&rig, me).await[&at(&c)].1;
    assert_eq!((back.kind.0, back.created_at), (30382, CUT + 3 * DAY));
    assert_eq!(value(back, "rank"), Some("20"));
}

// nip85::off_signs_nothing, and what waits. Property: without a publication, for a run that another key published, for
// one that did not converge, while another process signs, and by a clock before the end of the cut, nothing is written;
// a run whose rows are not whole ends in an error with nothing written, and is signed when they are; a floor set of no
// key, as of nine seeds that follow nobody, gives the kind 0 alone. Source of truth: the runs written here.
#[tokio::test]
async fn what_waits_signs_nothing() {
    let rig = Rig::new().await;
    let on = view(&[1], 9, &RELAYS);
    let me = service(&on);
    let off = View {
        publish: None,
        ..view(&[1], 9, &RELAYS)
    };
    write(&rig, &off, 1, D, &keys(&[(0xa0, 100)])).await;
    assert_eq!(sign(&rig, &off, D).await, None);
    assert_eq!(sign(&rig, &on, D).await, None);
    let all = async || events(&rig, me).await;
    assert_eq!(all().await, BTreeMap::new());

    write(&rig, &on, 2, D, &keys(&[(0xa0, 100), (0xb0, 7)])).await;
    let other = Session::open(rig.job()).await.unwrap();
    assert!(other.try_lock("nip85").await.unwrap());
    assert_eq!(sign(&rig, &on, D).await, None);
    other.unlock("nip85").await.unwrap();
    let early = SystemTime::UNIX_EPOCH + Duration::from_secs(CUT - 1);
    assert_eq!(try_sign(&rig, &on, early).await.unwrap(), None);
    rig.ch("DELETE FROM rank WHERE run = 2 AND position = 2")
        .await;
    try_sign(&rig, &on, after(D)).await.unwrap_err();
    assert_eq!(all().await, BTreeMap::new());
    let row = hex32(0xb0, 1);
    let row = format!(
        "INSERT INTO rank VALUES (2, 0, unhex('{row}'), 2, 0.1, 7, 2, 10, 5, 1, 2, 3, 4, 5)"
    );
    rig.ch(&row).await;
    assert_eq!(sign(&rig, &on, D).await.unwrap().assertions, 2);

    let nine = view(&[1, 2, 3, 4, 5, 6, 7, 8, 9], 9, &[]);
    write(&rig, &nine, 3, D + 1, &[]).await;
    let signed = sign(&rig, &nine, D + 1).await.unwrap();
    assert_eq!((signed.assertions, signed.deletions), (0, 0));
    let said = events(&rig, service(&nine)).await;
    assert_eq!(said.keys().collect::<Vec<_>>(), ["0:"]);
    assert_eq!(sends(&rig, service(&nine)).await, []);
}

// Property: a signing is one step for the turns of the jobs. While it waits in the middle, here for `own_events`,
// nobody else gets the turn; one that ends there, as at a stop of maintain, gives it back and leaves nothing written;
// one that is done gives it back too. Source of truth: docs/spec/code.md#maintain-jobs ("a whole signing"), the lock
// of the table that the test holds.
#[tokio::test]
async fn a_signing_holds_its_turn() {
    let rig = Rig::new().await;
    let view = view(&[1], 9, &RELAYS);
    write(&rig, &view, 1, D, &keys(&[(0xa0, 100)])).await;
    let turns = Turns::default();
    let job = Job {
        turns: Some(InTurns {
            of: &turns,
            days: false,
        }),
        ..rig.job()
    };
    let is_free = async || {
        tokio::select! {
            biased;
            _ = turns.take() => true,
            () = std::future::ready(()) => false,
        }
    };
    let url = rig.db.postgres_url();
    let (pg, connection) = tokio_postgres::connect(&url, tokio_postgres::NoTls)
        .await
        .unwrap();
    tokio::spawn(connection);
    pg.batch_execute("BEGIN; LOCK TABLE own_events IN ACCESS EXCLUSIVE MODE")
        .await
        .unwrap();
    let in_the_middle = async {
        let waits = "SELECT EXISTS (SELECT 1 FROM pg_locks WHERE relation = 'own_events'::regclass AND NOT granted \
             AND database = (SELECT oid FROM pg_database WHERE datname = current_database()))";
        while !pg.query_one(waits, &[]).await.unwrap().get::<_, bool>(0) {}
        assert!(!is_free().await, "a signing in the middle holds no turn");
    };
    let mut session = Session::open(job).await.unwrap();
    let sign = nip85::sign(job, &mut session, &view, after(D));
    tokio::select! {
        signed = rig.beside_collect(sign) => panic!("no signing passes the lock: {signed:?}"),
        () = in_the_middle => {}
    }
    drop(session);
    assert!(is_free().await, "a signing that ended keeps the turn");
    pg.batch_execute("ROLLBACK").await.unwrap();
    assert_eq!(events(&rig, service(&view)).await, BTreeMap::new());

    // The job lock of the signing that ended goes with its session, some moments later.
    let signed = loop {
        let mut session = Session::open(job).await.unwrap();
        let sign = nip85::sign(job, &mut session, &view, after(D));
        if let Some(signed) = rig.beside_collect(sign).await.unwrap() {
            break signed;
        }
    };
    assert_eq!(signed.assertions, 1);
    assert!(is_free().await, "a signing that is done keeps the turn");
}

/// A relay that keeps NIP-62: it drops each event of a key up to the date of a kind 62 for every relay and takes no such
/// one again, and it keeps the latest event of an address, of two with one date the one with the lower id.
#[derive(Default)]
struct Relay {
    held: BTreeMap<(PubKey, String), Event>,
    vanished: BTreeMap<PubKey, u64>,
}

impl Relay {
    fn take(&mut self, own: &OwnEvent, event: &Event) {
        let key = event.pubkey;
        if self
            .vanished
            .get(&key)
            .is_some_and(|&until| event.created_at <= until)
        {
            return;
        }
        if event.kind.0 == 62 {
            assert_eq!(value(event, "relay"), Some("ALL_RELAYS"));
            self.vanished.insert(key, event.created_at);
            self.held
                .retain(|(of, _), held| *of != key || held.created_at > event.created_at);
            return;
        }
        let at = (key, own.addr.clone());
        let newer = self.held.get(&at).is_none_or(|held| {
            (held.created_at, std::cmp::Reverse(held.id))
                < (event.created_at, std::cmp::Reverse(event.id))
        });
        if newer {
            self.held.insert(at, event.clone());
        }
    }
}

/// Gives `relay` its due sends, as the census does: the newest first, and the table hears of each.
async fn deliver(rig: &Rig, url: &str, relay: &mut Relay, now: SystemTime) {
    let pg = rig.db.postgres();
    for send in own_events::due(pg, now, url, Publication::Nip85, 5_000)
        .await
        .unwrap()
    {
        let event = parse(&send.event).unwrap().event;
        let sql = "SELECT addr FROM own_events WHERE id = $1";
        let addr: String = pg.query_one(sql, &[&&send.id[..]]).await.unwrap().get(0);
        let own = OwnEvent::of(Publication::Nip85, &event, addr, None);
        relay.take(&own, &event);
        let sent = own_events::Try::Sent(now);
        assert!(
            own_events::tried(pg, &send.id, url, "true", sent)
                .await
                .unwrap()
        );
    }
}

// nip85::view_end_is_said, nip85::kind0_and_new_view. Property: other seeds give another service key, whose first run
// signs its whole floor set; the old key then has one kind 62 for every relay, which names none, and a last kind 0 one
// second later that names the new key; both go when each relay took them, or after 7 days when one never answers; a view
// that comes back at the cut at which it ended has every assertion on a relay that keeps NIP-62, also when it ends and
// comes back again there. With no relay the last kind 0 stays 7 days; with another secret, which cannot sign for the
// old key, its events go and nothing is said. Source of truth: `Relay`, docs/spec/nip85.md#signing.
#[tokio::test]
async fn view_end_is_said() {
    let rig = Rig::new().await;
    let [one, two] = [view(&[1], 9, &RELAYS), view(&[2], 9, &RELAYS)];
    let [old, new] = [service(&one), service(&two)];
    let floor = keys(&[(0xa0, 100), (0xb0, 7)]);
    let (mut a, mut b) = (Relay::default(), Relay::default());
    write(&rig, &one, 1, D, &floor).await;
    sign(&rig, &one, D).await.unwrap();
    deliver(&rig, RELAYS[0], &mut a, after(D)).await;

    write(&rig, &two, 2, D + 1, &floor).await;
    let signed = sign(&rig, &two, D + 1).await.unwrap();
    assert_eq!((signed.assertions, signed.ended), (2, 1));
    assert_eq!(events(&rig, new).await.len(), 3);
    let last = events(&rig, old).await;
    assert_eq!(last.keys().collect::<Vec<_>>(), ["0:", "62:"]);
    let to = |addr: &str, relay: &str| (addr.to_owned(), relay.to_owned());
    let [r1, r2] = RELAYS;
    let expected = [to("0:", r1), to("0:", r2), to("62:", r1), to("62:", r2)];
    assert_eq!(sends(&rig, old).await, expected);
    let vanish = &last["62:"].1;
    assert_eq!(vanish.created_at, CUT + DAY);
    assert_eq!(vanish.tags, [["relay", "ALL_RELAYS"]]);
    let word = &last["0:"].1;
    assert_eq!(word.created_at, CUT + DAY + 1);
    let said: serde_json::Value = serde_json::from_str(&word.content).unwrap();
    let hash = &hex::encode(seeds_hash(&one.seeds))[..8];
    assert_eq!(
        said["name"],
        format!("BigBrotr rank · seeds {hash} (ended)")
    );
    let npub = nip19::encode(&Input::Author(PubKey(new)));
    let begins = format!(
        "This view ended at 2026-12-10. This installation now publishes as {npub}. NIP-85 assertions published by"
    );
    assert!(
        said["about"].as_str().unwrap().starts_with(&begins),
        "{said}"
    );
    assert_eq!(value(word, "controller"), Some("cc".repeat(32).as_str()));

    // The first relay takes everything; the second one answers only later.
    let forget = async |now| {
        let gone = own_events::forget_ended(rig.db.postgres(), Publication::Nip85, now).await;
        gone.unwrap()
    };
    let now = after(D + 1);
    deliver(&rig, r1, &mut a, now).await;
    assert_eq!(forget(now).await, 0);
    assert_eq!(events(&rig, old).await, last);
    assert_eq!(a.held.keys().filter(|(key, _)| key.0 == old).count(), 1);

    // The seeds change back, twice, at the same cut.
    for run in [3, 5] {
        write(&rig, &one, run, D + 1, &floor).await;
        assert_eq!(sign(&rig, &one, D + 1).await.unwrap().ended, 1);
        deliver(&rig, r1, &mut a, now).await;
        for (key, count) in [(old, 3), (new, 1)] {
            let held: Vec<_> = a.held.keys().filter(|(of, _)| of.0 == key).collect();
            assert_eq!(held.len(), count, "{run} {held:?}");
        }
        if run == 3 {
            write(&rig, &two, 4, D + 1, &floor).await;
            assert_eq!(sign(&rig, &two, D + 1).await.unwrap().ended, 1);
            deliver(&rig, r1, &mut a, now).await;
        }
    }
    let live: Vec<Event> = events(&rig, old)
        .await
        .into_values()
        .filter(|(own, _)| own.send_until.is_none())
        .map(|(_, event)| event)
        .collect();
    assert_eq!(live.len(), 3);
    for event in &live {
        assert!(a.held.values().any(|held| held == event), "{event:?}");
    }
    deliver(&rig, r2, &mut b, now).await;
    for event in &live {
        assert!(b.held.values().any(|held| held == event), "{event:?}");
    }
    let week = now + Duration::from_secs(7 * 86_400);
    forget(week).await;
    assert_eq!(events(&rig, new).await, BTreeMap::new());
    assert_eq!(events(&rig, old).await.len(), 3);

    let quiet = view(&[3], 9, &[]);
    write(&rig, &quiet, 6, D + 2, &floor).await;
    sign(&rig, &quiet, D + 2).await.unwrap();
    assert_eq!(events(&rig, old).await.keys().collect::<Vec<_>>(), ["0:"]);
    assert_eq!(
        forget(after(D + 2) + Duration::from_secs(7 * 86_400 - 1)).await,
        0
    );
    assert_eq!(
        forget(after(D + 2) + Duration::from_secs(7 * 86_400)).await,
        1
    );

    let secret = view(&[3], 8, &RELAYS);
    write(&rig, &secret, 7, D + 3, &floor).await;
    assert_eq!(sign(&rig, &secret, D + 3).await.unwrap().ended, 1);
    assert_eq!(events(&rig, service(&quiet)).await, BTreeMap::new());
    assert_eq!(events(&rig, service(&secret)).await.len(), 3);
}

// Property: after a restore, whose host can have signed later events than the backup holds, the next signing dates every
// event after the restore: each assertion of the floor set again, the deletion of each stored key that is not in it,
// also of one that the backup had deleted; the one after it signs what changed alone. Source of truth: the time of the
// restore, docs/spec/nip85.md#signing.
#[tokio::test]
async fn after_a_restore_every_event_is_later() {
    let rig = Rig::new().await;
    let view = view(&[1], 9, &RELAYS);
    let me = service(&view);
    let restored = CUT + 2 * DAY + 5_000;
    write(
        &rig,
        &view,
        1,
        D,
        &keys(&[(0xa0, 100), (0xb0, 7), (0xc0, 6)]),
    )
    .await;
    sign(&rig, &view, D).await.unwrap();
    write(&rig, &view, 2, D + 1, &keys(&[(0xa0, 100), (0xb0, 7)])).await;
    sign(&rig, &view, D + 1).await.unwrap();
    rig.pg(&format!(
        "UPDATE job SET checkpoint = checkpoint || '{{\"after\": {restored}}}' WHERE name = 'nip85'"
    ))
    .await;
    write(&rig, &view, 3, D + 1, &keys(&[(0xa0, 100)])).await;
    let now = SystemTime::UNIX_EPOCH + Duration::from_secs(restored + 60);
    let signed = try_sign(&rig, &view, now).await.unwrap().unwrap();
    assert_eq!((signed.assertions, signed.deletions), (1, 2));
    let all = events(&rig, me).await;
    assert_eq!(all.len(), 4);
    assert!(
        all.values()
            .all(|(_, event)| event.created_at == restored + 1),
        "{all:?}"
    );
    write(&rig, &view, 4, D + 5, &keys(&[(0xa0, 100)])).await;
    let signed = sign(&rig, &view, D + 5).await.unwrap();
    assert_eq!((signed.assertions, signed.deletions), (0, 0));
}

// nip85::kind0_run_tags. Property: the kind 0 carries the facts of its `rank_runs` row and the seeds as tags, no `p`
// tag, and the picture and the page of the release; a list of more than 20 seeds is named by its number and its hash.
// Source of truth: the row written here, docs/spec/nip85.md#kind-0.
#[tokio::test]
async fn kind0_run_tags() {
    let rig = Rig::new().await;
    let few = view(&[1, 2], 9, &[]);
    write(&rig, &few, 1, D, &keys(&[(0xa0, 100)])).await;
    sign(&rig, &few, D).await.unwrap();
    let all = events(&rig, service(&few)).await;
    let event = &all["0:"].1;
    let hash = hex::encode(seeds_hash(&few.seeds));
    let expected = [
        ("algorithm", "1"),
        ("seeds_hash", &hash),
        ("seed", &"01".repeat(32)),
        ("seed", &"02".repeat(32)),
        ("as_of", "1796860800"),
        ("ins_day", "2026-12-09"),
        ("nodes", "90"),
        ("edges", "700"),
        ("floor", "1"),
        ("controller", &"cc".repeat(32)),
    ];
    assert_eq!(
        event.tags,
        expected.map(|(name, value)| vec![name.to_owned(), value.to_owned()])
    );
    let content: serde_json::Value = serde_json::from_str(&event.content).unwrap();
    assert_eq!(content["picture"], "https://bigbrotr.com/brand/mark.png");
    assert_eq!(content["website"], "https://bigbrotr.com/nip85/1");

    let many: Vec<u8> = (1..=21).collect();
    let many = view(&many, 9, &[]);
    write(&rig, &many, 2, D, &keys(&[(0xa0, 100)])).await;
    sign(&rig, &many, D).await.unwrap();
    let all = events(&rig, service(&many)).await;
    let event = &all["0:"].1;
    assert_eq!(value(event, "seed"), None);
    let named = format!(
        "from 21 seed keys (seeds sha256 {}). Cut:",
        hex::encode(seeds_hash(&many.seeds))
    );
    assert!(event.content.contains(&named), "{}", event.content);
}

// nip85::a_count_that_cannot_be_made_is_not_signed. Property: with kind 1984 not collected and kind 7 at `meta`, no
// assertion of a run has a count of reactions or of reports, whatever its row says, each other tag stands, and the kind 0
// names the three with their reason. With kind 7 raised, the run after the refetch and the rebuild of `author_counts` has
// the reactions again, and a run that began before that rebuild has not. Source of truth: docs/spec/nip85.md#events,
// docs/spec/statistics.md#not-known, and the rows written here. Red before: the assertions have `reactions_cnt` 3.
#[tokio::test]
async fn a_count_that_cannot_be_made_is_not_signed() {
    let rig = Rig::new().await;
    let levels = async |kind_7: &str| {
        rig.ch(&format!(
            "INSERT INTO config_log (at, provenance, levels, since) VALUES \
             (now64(3), 'all', '{{\"default\":\"full\",\"7\":\"{kind_7}\",\"1984\":\"skip\"}}', 0)"
        ))
        .await;
    };
    let publishes = |kind_7: Level| {
        let mut view = view(&[1, 2], 9, &[]);
        let rules = [(Kind(7), kind_7), (Kind(1984), Level::Skip)];
        let rules = rules.map(|(kind, level)| (Selector::Kind(kind), level));
        view.publish.as_mut().unwrap().kinds = KindPolicy::new(&rules, Level::Full).unwrap();
        view
    };
    let key = hex32(0xa0, 1);
    let names = async |view: &View| {
        let all = events(&rig, service(view)).await;
        let of = |at: &str, from: usize| -> Vec<String> {
            let tags = all[at].1.tags.iter();
            let tags = tags.filter(|tag| at != "0:" || tag[0] == "missing");
            tags.map(|tag| tag[from..].join(" ")).collect()
        };
        let about = all["0:"].1.content.clone();
        let assertion = of(&self::at(&key), 0).into_iter();
        let names = assertion.map(|tag| tag.split(' ').next().unwrap().to_owned());
        (names.collect::<Vec<_>>(), of("0:", 1), about)
    };

    levels("meta").await;
    let meta = publishes(Level::Meta);
    write(&rig, &meta, 1, D, &keys(&[(0xa0, 100)])).await;
    sign(&rig, &meta, D).await.unwrap();
    let (tags, missing, about) = names(&meta).await;
    let whole = [
        "d",
        "rank",
        "followers",
        "first_created_at",
        "post_cnt",
        "reply_cnt",
    ];
    assert_eq!(tags, whole);
    let reports = [
        "reports_cnt_recd not_collected",
        "reports_cnt_sent not_collected",
    ];
    assert_eq!(
        missing,
        [&["reactions_cnt not_measured"][..], &reports].concat()
    );
    let said = "Not counted here: reactions_cnt (events of kind 7 are stored without their tags), reports_cnt_recd and \
                reports_cnt_sent (kind 1984 is not collected).";
    assert!(about.contains(said), "{about}");

    // the kind is raised, and the refetch has brought its tags: the run read the table before its rebuild
    levels("full").await;
    let full = publishes(Level::Full);
    rig.pg(
        "INSERT INTO job (name, state, started, ended, checkpoint) VALUES \
         ('refetch:7', 'done', now(), now(), '{\"end\": {\"left\": {}}}')",
    )
    .await;
    write(&rig, &full, 2, D + 1, &keys(&[(0xa0, 100)])).await;
    sign(&rig, &full, D + 1).await.unwrap();
    let (tags, missing, _) = names(&full).await;
    assert_eq!((tags.len(), missing.len()), (whole.len(), 3), "{missing:?}");

    rig.pg("INSERT INTO job (name, state, started, ended) VALUES ('rebuild:author_counts', 'done', now(), now())")
        .await;
    write(&rig, &full, 3, D + 2, &keys(&[(0xa0, 100)])).await;
    sign(&rig, &full, D + 2).await.unwrap();
    let (tags, missing, about) = names(&full).await;
    assert_eq!(tags, [&whole[..], &["reactions_cnt"]].concat());
    assert_eq!(missing, reports);
    assert!(!about.contains("kind 7 are stored"), "{about}");
}
