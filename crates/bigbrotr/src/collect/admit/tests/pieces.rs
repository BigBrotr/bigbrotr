//! The pieces of the NIP-77 sessions in the stage (docs/spec/collect.md#nip77, "Bodies"): which ids a session asks, what
//! it leaves to the next one, what its unserved ids make of its end, and the room of its pieces.

use super::*;
use bigbrotr_core::clock;

const A: RelayId = RelayId(1);
/// On the host of `A`.
const A2: RelayId = RelayId(2);
const B: RelayId = RelayId(3);

fn ids(events: &[Event]) -> Vec<EventId> {
    let mut ids: Vec<EventId> = events.iter().map(|e| e.id).collect();
    ids.sort_unstable();
    ids
}

/// The ids of `Next::Ask`.
fn asked(next: Next) -> Vec<EventId> {
    match next {
        Next::Ask(ids) => ids,
        other => panic!("want ids to ask, got {other:?}"),
    }
}

fn made_up(n: u8) -> EventId {
    EventId([n; 32])
}

/// Window `n` of a day.
fn day(n: u64) -> Window {
    Window {
        t_from: n * 86_400,
        t_to: (n + 1) * 86_400,
    }
}

/// The end that the stage gives the runner.
fn to_runner(toward: &mut mpsc::UnboundedReceiver<Toward>) -> (SessionEnd, bool) {
    match toward.try_recv() {
        Ok(Toward::End { end, unserved }) => (*end, unserved),
        other => panic!("want the end of a session, got {other:?}"),
    }
}

// Property: a relay gets a `neg` sighting of each id that it listed and whose body came from elsewhere, before the need
// list or while the id waited in the piece, only with an `ok` end after its samples: with any other end, or with no
// samples, it gets none, and with provenance `off` neither. An id that it serves itself has its sighting from the copy.
// Hostile: a relay whose samples failed. Race: a body that comes on another relay between the need list and the request.
// Source of truth: docs/spec/collect.md#nip77 ("Announced is not served"), docs/spec/config.md#provenance; the items
// that this test reads off the chain's channel.
#[tokio::test]
async fn sightings_wait_for_the_samples() {
    let events = synthetic(3);
    let ends = Status::ALL.into_iter().filter(|s| *s != Status::Open);
    for (status, samples, provenance) in ends
        .map(|s| (s, true, true))
        .chain([(Status::Ok, false, true), (Status::Ok, true, false)])
    {
        let map: SharedMap = Arc::default();
        let (mut s, mut chain, hub, _toward) = hub_stage(&map);
        s.provenance = provenance;
        neg_session(&mut s, &hub, 7, A, false).await;
        known(&map, &events[..1]);
        let took = need_of(&mut s, 7, ALL, &ids(&events)).await;
        assert_eq!((took.taken, took.wanted), (true, 2));
        known(&map, &events[1..2]);
        let next = bodies(&mut s, 7, None, false).await;
        assert_eq!(asked(next), [events[2].id]);
        assert!(matches!(
            bodies(&mut s, 7, Some(&[]), false).await,
            Next::Done(_)
        ));
        if samples {
            assert_eq!(samples_of(&mut s, 7).await, ids(&events[..2]));
        }
        let end = Report::SessionEnd(neg_end(7, A, status));
        hands_over(&mut s, end).await;
        let want: &[&str] = match (status, samples, provenance) {
            (Status::Ok, true, true) => &["neg 1 0", "neg 1 1"],
            _ => &[],
        };
        assert_eq!(seen(&mut chain, &events), want, "{status:?} {samples}");
    }
}

// Property: whatever makes a sighting of a relay tells the months of that relay, with its arrival, before it goes to the
// writer: a first copy, a copy of a stored event, and an id that a list names alone. Without it a relay that loses such an
// id would never be asked for it. Restricted: with provenance `off` there is no such row, and nothing is told. Source of
// truth: the items that this test reads off the chain's channel.
#[tokio::test]
async fn each_sighting_tells_the_months() {
    let events = synthetic(3);
    for provenance in [true, false] {
        let map: SharedMap = Arc::default();
        let (mut s, mut chain, hub, _toward) = hub_stage(&map);
        s.provenance = provenance;
        let all: Vec<_> = ALL.months().collect();
        hub.months().given().before(&all, []);
        known(&map, &events[..2]);
        neg_session(&mut s, &hub, 7, A, false).await;
        assert!(need_of(&mut s, 7, ALL, &ids(&events[..1])).await.taken);
        assert!(matches!(
            bodies(&mut s, 7, None, false).await,
            Next::Done(_)
        ));
        samples_of(&mut s, 7).await;
        let end = Report::SessionEnd(neg_end(7, A, Status::Ok));
        hands_over(&mut s, end).await;
        for (e, relay, method, at) in [
            (&events[1], A2, Method::Req, 50),
            (&events[2], B, Method::Live, 60),
        ] {
            assert!(s.take(copy(e, relay, 8, method, at)).await.is_ok());
        }
        // An event of the map may wait for the read that says whether the record holds it.
        lists(&mut s).await;
        let mut told = Vec::new();
        while let Some(item) = chain.try_recv() {
            let (relay, id, created_at, at) = match &item {
                Item::Copy(c, ..) | Item::Raised(c, ..) => {
                    let e = c.event();
                    (c.relay(), e.id, e.created_at, c.recv_ms())
                }
                Item::Announced {
                    id, relay, recv_ms, ..
                } => (*relay, id.id(), id.created_at(), *recv_ms),
                _ => continue,
            };
            let of = Window {
                t_from: created_at,
                t_to: created_at + 1,
            };
            let below = Window {
                t_from: 0,
                t_to: Partition::of(created_at).start(),
            };
            let months = hub.months().given();
            assert_eq!(months.none(relay, of, at), !provenance, "{relay:?}");
            assert!(months.none(relay, of, at - 1), "{relay:?}");
            assert!(months.none(relay, below, i64::MAX), "{relay:?}");
            assert!(months.none(RelayId(9), ALL, i64::MAX));
            told.push((relay, id));
        }
        let mut want = vec![(A2, events[1].id), (B, events[2].id)];
        if provenance {
            want.push((A, events[0].id));
        }
        told.sort_unstable();
        want.sort_unstable();
        assert_eq!(told, want, "{provenance}");
    }
}

// Property: an id that two sessions list is asked by the one that comes first; the other asks its own ids meanwhile, then
// that one too, whether or not its body came to the first: it waits for nobody. A body that comes all the same counts its
// bytes as repeated. Race: the first relay never answers. Source of truth: docs/spec/collect.md#nip77 ("Bodies").
#[tokio::test]
async fn an_id_is_asked_by_one_session_first() {
    let events = synthetic(3);
    let map: SharedMap = Arc::default();
    let (mut s, _chain, hub, _toward) = hub_stage(&map);
    neg_session(&mut s, &hub, 7, A, false).await;
    neg_session(&mut s, &hub, 8, B, false).await;
    assert!(need_of(&mut s, 7, ALL, &ids(&events[..2])).await.taken);
    assert!(need_of(&mut s, 8, ALL, &ids(&events)).await.taken);
    let of_a = asked(bodies(&mut s, 7, None, false).await);
    assert_eq!(of_a, ids(&events[..2]));
    assert_eq!(asked(bodies(&mut s, 8, None, false).await), [events[2].id]);
    // A does not answer. B serves its own id, then the two of A.
    let of_b = asked(bodies(&mut s, 8, Some(&[]), false).await);
    assert_eq!(of_b, ids(&events[..2]));
    known(&map, &events[..1]);
    assert_eq!(s.metrics.repeated_bytes.get(), 0);
    let copy = copy(&events[0], B, 8, Method::Req, clock::now_ms());
    assert!(s.take(copy).await.is_ok());
    assert_eq!(s.metrics.repeated_bytes.get(), 1);
    assert!(matches!(
        bodies(&mut s, 8, Some(&[]), false).await,
        Next::Done(_)
    ));
    // Nobody asks an id for a session that is over.
    assert_eq!(s.flies.len(), 2);
    let end = Report::SessionEnd(neg_end(7, A, Status::Interrupted));
    hands_over(&mut s, end).await;
    assert!(s.flies.is_empty());
}

// Property: a session that a pause stopped in its piece leaves the ids that have no body yet, those with a body and the
// result of its samples to the next session of the relay of its kind: that one asks fewer ids, names none again, and its
// row counts the whole set and gives every sighting, while the row of the first says nothing of the set. The ids left
// count on the board meanwhile. What it left goes when the next session starts anew, or when the actor of the relay
// ends; a session that goes on with nothing here gets no answer, so it covers nothing. Race: the pause comes with a
// request in flight, which had no answer. Source of truth: docs/spec/collect.md#nip77 ("An open piece").
#[tokio::test]
async fn an_open_piece_outlives_a_pause() {
    let events = synthetic(4);
    let map: SharedMap = Arc::default();
    let (mut s, mut chain, hub, mut toward) = hub_stage(&map);
    let parked = |n| {
        let e = neg_end(n, A, Status::Refused);
        Report::SessionEnd(SessionEnd {
            parked: true,
            remote_ids: 4,
            ..e
        })
    };
    known(&map, &events[..1]);
    neg_session(&mut s, &hub, 7, A, false).await;
    assert!(need_of(&mut s, 7, ALL, &ids(&events)).await.taken);
    let all = asked(bodies(&mut s, 7, None, false).await);
    assert_eq!(all, ids(&events[1..]));
    // The first one came; the relay refuses the others.
    let (reply, next) = oneshot::channel();
    drop(next);
    let refused = Report::Bodies {
        session: SessionId(7),
        asked: Some(Missed {
            missed: Vec::new(),
            unsent: all[1..].to_vec(),
        }),
        compared: false,
        reply,
    };
    assert!(s.take(refused).await.is_ok());
    assert!(s.take(parked(7)).await.is_ok());
    let (end, unserved) = to_runner(&mut toward);
    assert_eq!((end.missing, end.remote_ids, unserved), (0, 0, false));
    hub.end(SessionId(7));
    assert!(s.tick(clock::now_ms()).await.is_ok());
    assert_eq!(s.board.all_waiting(), 2);
    let lists = hub.account().lists(Lists::Neg);
    assert!(lists >= 2 * memory::WAITING, "{lists}");

    neg_session(&mut s, &hub, 8, A, true).await;
    assert_eq!(asked(bodies(&mut s, 8, None, false).await), all[1..]);
    // Now the connection is lost with the request out: no word of the ids.
    assert!(s.take(parked(8)).await.is_ok());
    to_runner(&mut toward);
    assert!(s.flies.is_empty());
    neg_session(&mut s, &hub, 9, A, true).await;
    assert_eq!(asked(bodies(&mut s, 9, None, false).await), all[1..]);
    assert!(matches!(
        bodies(&mut s, 9, Some(&[]), false).await,
        Next::Done(_)
    ));
    assert_eq!(samples_of(&mut s, 9).await, [events[0].id]);
    let end = Report::SessionEnd(neg_end(9, A, Status::Ok));
    hands_over(&mut s, end).await;
    assert_eq!(to_runner(&mut toward).0.remote_ids, 4);
    assert_eq!(seen(&mut chain, &events), ["neg 1 0"]);
    assert_eq!(hub.account().lists(Lists::Neg), 0);

    // It starts anew, its actor is gone, or the runner has ended: nothing stays.
    for n in [10, 20, 30] {
        neg_session(&mut s, &hub, n, A, false).await;
        assert!(need_of(&mut s, n, ALL, &ids(&events)).await.taken);
        assert!(s.take(parked(n)).await.is_ok());
        match n {
            10 => neg_session(&mut s, &hub, 11, A, false).await,
            20 => hub.forget(A),
            _ => hub.close(),
        }
        assert!(hub.state().parked.is_empty(), "{n}");
        neg_session(&mut s, &hub, n + 2, A, true).await;
        let (reply, next) = oneshot::channel();
        let report = Report::Bodies {
            session: SessionId(n + 2),
            asked: None,
            compared: false,
            reply,
        };
        assert!(s.take(report).await.is_ok());
        assert!(next.await.is_err(), "{n}");
    }
}

// Property: what the stopped sessions left stays in half of the part of the NIP-77 sessions, the oldest leaves; it makes
// room for a session of another relay, but not for what comes back by itself, and none leaves when that is not enough; it
// leaves after an hour of the plan, which counts from the end of a pause, and at once when its relay does not stay. What a started session goes on with stays through all of it, until that session ends
// unopened. The runner hears of each one that left, once. Source of truth: docs/spec/flow.md#history-memory (rule 5): a
// room of 2.4 MB has a part of 1.8 MB, by hand.
#[tokio::test]
async fn what_a_stop_left_leaves() {
    let account = Account::new(2_400_000);
    let hub = Hub::new().0.with_account(account.clone());
    let of = |relay: u32| (RelayId(relay), false);
    let charge = |bytes| {
        let mut charge = account.charge(Lists::Neg);
        charge.set(bytes);
        charge
    };
    let park = |relay: u32, bytes| {
        let claims = Claims::new(9, RandomState::new(), AskedKinds::default());
        let session = SessionId(u64::from(relay));
        hub.park(of(relay), (session, 0), (claims, charge(bytes)));
    };
    let left = || -> Vec<u32> { hub.state().parked.iter().map(|p| p.relay.0).collect() };
    for relay in 1..=3 {
        park(relay, 300_000);
    }
    assert_eq!(left(), [1, 2, 3]);
    assert_eq!(hub.goes_on(RelayId(1), false, SessionId(11)), []);
    park(4, 100_000);
    assert_eq!(left(), [1, 3, 4]);

    // 700 kB of these, 300 kB of a session that runs, and 450 kB that stay free.
    let running = charge(300_000);
    hub.make_room(RelayId(5), 350_000, 0);
    assert_eq!(left(), [1, 3, 4], "it has room");
    hub.make_room(RelayId(5), 2_000_000, 0);
    assert_eq!(left(), [1, 3, 4], "it has none in any case");
    hub.make_room(RelayId(5), 512_000, 162_000);
    assert_eq!(left(), [1, 3, 4], "it gets room soon");
    hub.make_room(RelayId(5), 512_000, 161_999);
    assert_eq!(left(), [1, 4]);
    hub.make_room(RelayId(4), 700_000, 0);
    assert_eq!(left(), [1, 4], "its own is no room");

    let at = |s: u64| SystemTime::UNIX_EPOCH + Duration::from_secs(1_800_000_000 + s);
    let all = |_| true;
    let none = |_| false;
    assert_eq!(hub.expire(at(0), all, none), [of(2), of(3)]);
    park(6, 100_000);
    assert_eq!(hub.expire(at(3_599), all, none), []);
    assert_eq!(hub.expire(at(3_600), all, none), [of(4)]);
    assert_eq!(left(), [1, 6]);
    assert_eq!(hub.expire(at(7_300), all, |r| r == RelayId(6)), []);
    assert_eq!(hub.expire(at(10_899), all, none), []);
    park(7, 100_000);
    let stays = |r| r != RelayId(7);
    assert_eq!(hub.expire(at(10_900), stays, none), [of(6), of(7)]);
    hub.end(SessionId(11));
    assert_eq!(hub.expire(at(10_901), all, none), [of(1)]);
    assert_eq!(account.lists(Lists::Neg), 300_000);
    drop(running);
}

// Property: in every order of events the ids of the stopped sessions stay within half of the largest part of the NIP-77
// sessions, the actors hear of each one that left before the next session of its relay, and a session that goes on finds
// its ids: `resumes` of its actor and the hub agree. Source of truth: docs/spec/flow.md#history-memory (rule 5); the
// places of the actors that this test keeps.
#[tokio::test]
async fn the_room_holds_in_every_order() {
    const ROOM: u64 = 2_400_000;
    let mut x = 0x9e37_79b9_7f4a_7c15_u64;
    let mut draw = |n: u64| {
        x ^= x << 13;
        x ^= x >> 7;
        x ^= x << 17;
        x % n
    };
    let account = Account::new(ROOM);
    let hub = Hub::new().0.with_account(account.clone());
    let mut walks = account.charge(Lists::Walks);
    // The place of each actor, its session in the queue, and its session at work.
    let mut course: HashSet<(RelayId, bool)> = HashSet::new();
    let mut queued: HashMap<(RelayId, bool), SessionId> = HashMap::new();
    let mut open: HashMap<(RelayId, bool), (SessionId, Charge)> = HashMap::new();
    let (mut next, mut now, mut went_on, mut left) = (1, 1_800_000_000, 0, 0);
    let mut hear = |gone: Vec<(RelayId, bool)>, course: &mut HashSet<(RelayId, bool)>| {
        for of in gone {
            left += 1;
            course.remove(&of);
        }
    };
    for _ in 0..200_000 {
        let of = (RelayId(u32::try_from(draw(40)).unwrap()), draw(4) == 0);
        match draw(8) {
            // A session starts.
            0..=2 if !queued.contains_key(&of) && !open.contains_key(&of) => {
                hub.make_room(of.0, memory::LEAST, 0);
                let session = SessionId(next);
                next += 1;
                hub.run(session);
                let gone = hub.goes_on(of.0, of.1, session);
                hear(gone, &mut course);
                queued.insert(of, session);
            }
            // Its actor opens it, with the place that it has or a new one.
            3 | 4 => {
                if let Some(session) = queued.remove(&of) {
                    let resumes = course.remove(&of) && draw(10) > 0;
                    let got = hub.unpark(of, session, resumes);
                    assert_eq!(got.is_some(), resumes, "{of:?}");
                    went_on += u64::from(resumes);
                    let charge = got.map_or_else(|| account.charge(Lists::Neg), |(_, c, _)| c);
                    open.insert(of, (session, charge));
                }
            }
            // It stops with its ids, or ends.
            5 | 6 => {
                if let Some((session, mut charge)) = open.remove(&of) {
                    if draw(5) > 0 {
                        charge.set(draw(400_000));
                        course.insert(of);
                        let claims = Claims::new(9, RandomState::new(), AskedKinds::default());
                        hub.park(of, (session, 0), (claims, charge));
                        let sum: u64 = hub.state().parked.iter().map(|p| p.charge.bytes()).sum();
                        assert!(sum <= ROOM / 4 * 3 / 2, "{sum}");
                    }
                    hub.end(session);
                }
            }
            // A step of the plan, and what the walks hold.
            _ => {
                now += draw(1_200);
                walks.set(draw(ROOM));
                let at = SystemTime::UNIX_EPOCH + Duration::from_secs(now);
                let (away, paused) = (draw(40), draw(3));
                let stays = |r: RelayId| u64::from(r.0) != away;
                let gone = hub.expire(at, stays, |r| u64::from(r.0) % 3 == paused);
                hear(gone, &mut course);
            }
        }
    }
    let parked = hub.state().parked.len();
    assert!(
        went_on > 500 && left > 500 && parked <= 80,
        "{went_on} {left} {parked}"
    );
    drop(open);
    hub.close();
    assert_eq!(account.lists(Lists::Neg), 0);
}

/// The stage of a test with its hub and what it gives the runner.
struct Staged {
    s: Stage,
    /// It holds the rows of the stage: with none the stage ends.
    _chain: testkit::Sent,
    map: SharedMap,
    hub: Hub,
    toward: mpsc::UnboundedReceiver<Toward>,
    n: u64,
}

impl Staged {
    fn new() -> Staged {
        let map: SharedMap = Arc::default();
        let (s, chain, hub, toward) = hub_stage(&map);
        Staged {
            s,
            _chain: chain,
            map,
            hub,
            toward,
            n: 0,
        }
    }

    /// The next session of `relay` lists 20 ids with a body and the 10 or fewer of `lists`, and serves none of these,
    /// whose bodies `late` come after its first answer: its status, and whether it is the first one of its relay.
    async fn unserved(
        &mut self,
        relay: RelayId,
        lists: &[EventId],
        late: &[Event],
    ) -> (Status, bool) {
        self.n += 1;
        let (s, n) = (&mut self.s, self.n);
        let with_body = synthetic(20);
        known(&self.map, &with_body);
        neg_session(s, &self.hub, n, relay, false).await;
        let mut list = ids(&with_body);
        list.extend(lists);
        assert!(need_of(s, n, ALL, &list).await.taken);
        let mut missed = None;
        while let Next::Ask(ids) = bodies(s, n, missed.as_deref(), true).await {
            missed = Some(ids);
            known(&self.map, late);
        }
        samples_of(s, n).await;
        let end = Report::SessionEnd(neg_end(n, relay, Status::Ok));
        hands_over(s, end).await;
        let (end, first) = to_runner(&mut self.toward);
        let missing = u64::try_from(lists.len()).unwrap();
        assert_eq!((end.missing, end.remote_ids), (missing, 20 + missing));
        assert_eq!(end.window.is_empty(), end.status != Status::Ok);
        (end.status, first)
    }
}

const OK: (Status, bool) = (Status::Ok, false);
const FIRST: (Status, bool) = (Status::Interrupted, true);
const VIOLATION: (Status, bool) = (Status::Violation, false);

// Property: too many ids that a relay lists and does not serve end its session `interrupted` the first time, and the
// runner waits before it asks again, then `violation`; one that covers its window in between starts the count anew. An id
// that a relay of another host listed and did not serve counts against none of the two, in both orders, and the row has
// the full number; two relays of one host are one witness; an id whose body another relay has counts all the same.
// Hostile: made-up ids. Race: the body comes after the first answer. Source of truth: docs/spec/collect.md#nip77
// ("Unserved ids"); the relays of `hub_stage`.
#[tokio::test]
async fn unserved_ids_of_two_hosts_count_against_none() {
    let mut t = Staged::new();
    let ten: Vec<EventId> = (1..=10).map(made_up).collect();
    assert_eq!(t.unserved(A, &ten, &[]).await, FIRST);
    assert_eq!(t.unserved(B, &ten, &[]).await, OK);
    assert_eq!(t.unserved(A, &ten, &[]).await, OK);

    let others: Vec<EventId> = (11..=20).map(made_up).collect();
    assert_eq!(t.unserved(A, &others, &[]).await, FIRST);
    assert_eq!(t.unserved(A2, &others, &[]).await, FIRST);
    assert_eq!(t.unserved(A, &others, &[]).await, VIOLATION);
    assert_eq!(t.unserved(A2, &others, &[]).await, VIOLATION);
    assert_eq!(t.unserved(A, &others[..9], &[]).await, OK);
    assert_eq!(t.unserved(A, &others, &[]).await, FIRST);

    let events = synthetic(30);
    let (bodies, of) = (&events[20..], ids(&events[20..]));
    assert_eq!(t.unserved(A, &of, &[]).await, VIOLATION);
    assert_eq!(t.unserved(B, &of, bodies).await, FIRST);
}

// Property: a piece of which the relay did not serve too many ids is compared once more: an id that the relay lists no
// more says nothing, one that it lists for the first time waits for its body, and one that it still lists counts. An
// honest relay whose events expire between its list and the request so ends `ok`. Source of truth:
// docs/spec/collect.md#nip77 ("Unserved ids"), NIP-40.
#[tokio::test]
async fn expired_ids_say_nothing() {
    let mut t = Staged::new();
    let events = synthetic(1);
    let listed: Vec<EventId> = (1..=20).map(made_up).collect();
    let s = &mut t.s;
    neg_session(s, &t.hub, 1, A, false).await;
    assert!(need_of(s, 1, ALL, &listed).await.taken);
    let mut missed = None;
    let next = loop {
        match bodies(s, 1, missed.as_deref(), false).await {
            Next::Ask(ids) => missed = Some(ids),
            next => break next,
        }
    };
    assert_eq!(next, Next::Again);
    let mut now = listed[..3].to_vec();
    now.push(events[0].id);
    let took = need_of(s, 1, ALL, &now).await;
    assert_eq!((took.taken, took.wanted), (true, 1));
    assert_eq!(asked(bodies(s, 1, None, true).await), [events[0].id]);
    assert!(matches!(bodies(s, 1, Some(&[]), true).await, Next::Done(_)));
    samples_of(s, 1).await;
    let end = Report::SessionEnd(neg_end(1, A, Status::Ok));
    hands_over(s, end).await;
    let (end, first) = to_runner(&mut t.toward);
    assert_eq!((end.status, end.missing, first), (Status::Ok, 3, false));
    assert_eq!(end.remote_ids, 20);
}

// Property: a piece is taken when the ids that wait for a body fit in the memory of history and in what the session
// wants, whatever number of ids with a body it has room for; with no memory left a session still gets a piece of 4,000 ids. A live copy goes
// to the chain at once while no memory is left, and no id waits for it. Restricted: an account that is full. Source of
// truth: docs/spec/collect.md#nip77 ("Pieces"), docs/spec/flow.md#history-memory.
#[tokio::test]
async fn live_waits_for_no_memory_of_history() {
    let map: SharedMap = Arc::default();
    let (hub, _toward, _) = Hub::new();
    let account = Account::new(400_000 * memory::WAITING);
    let hub = hub.with_account(account.clone());
    let (items, mut chain) = testkit::rows();
    let admission = Admission {
        map: Arc::clone(&map),
        hub: Some(hub.clone()),
        ..bare()
    };
    let mut s = Stage::new(items, admission);
    let of = |n: u32, more: usize| -> Vec<EventId> {
        let id = |i: usize| {
            let mut id = [0; 32];
            id[..4].copy_from_slice(&n.to_be_bytes());
            id[4..12].copy_from_slice(&i.to_be_bytes());
            EventId(id)
        };
        (0..more).map(id).collect()
    };
    // Three quarters of the room are the part of NIP-77, and a piece has a fifth of what is free of it.
    let mut n = 1;
    neg_session(&mut s, &hub, 1, A, false).await;
    let took = need_of(&mut s, 1, day(1), &of(1, 60_001)).await;
    assert_eq!((took.taken, took.room), (false, 60_000));
    assert!(need_of(&mut s, 1, day(1), &of(1, 60_000)).await.taken);
    let (reply, took) = oneshot::channel();
    let list = Report::Need {
        session: SessionId(1),
        window: day(2),
        remote_ids: 3,
        local: 0,
        shared: None,
        ids: of(9, 3),
        most: 2,
        room: bigbrotr_net::neg::ListPermit::default(),
        reply,
    };
    assert!(s.take(list).await.is_ok());
    lists(&mut s).await;
    assert!(!took.await.unwrap().taken);
    let mut held = account.charge(Lists::Neg);
    held.set(400_000 * memory::WAITING);
    for relay in [B, RelayId(4)] {
        n += 1;
        neg_session(&mut s, &hub, u64::from(n), relay, false).await;
        assert!(
            !need_of(&mut s, u64::from(n), day(1), &of(n, 4_001))
                .await
                .taken
        );
        assert!(
            need_of(&mut s, u64::from(n), day(1), &of(n, 4_000))
                .await
                .taken
        );
    }
    let event = &synthetic(1)[0];
    let now = clock::now_ms();
    assert!(s.take(open(50, B, Method::Live, "{}", now)).await.is_ok());
    assert!(s.take(copy(event, B, 50, Method::Live, now)).await.is_ok());
    let mut copies = 0;
    while let Some(item) = chain.try_recv() {
        copies += usize::from(matches!(item, Item::Copy(..)));
    }
    assert_eq!(copies, 1);
}

// Property: a session that holds a quarter of the part of the NIP-77 sessions ends with its piece, whatever of its window is
// left, and one that holds less goes on; so a relay that lists any number of ids that the record has makes no session hold
// them all. With the lists of all sessions above their part a session ends with what `FIRST` takes. Source of truth:
// docs/spec/flow.md#history-memory: a room of 3,200,000 B, of which three quarters are the part, by hand.
#[tokio::test]
async fn a_session_ends_with_a_quarter_of_the_part() {
    let known: Vec<KnownId> = (0..20_000).map(|n| testkit::known_id(n, 9)).collect();
    let ids: Vec<EventId> = known.iter().map(KnownId::id).collect();
    let (hub, _toward, _) = Hub::new();
    let account = Account::new(3_200_000);
    let hub = hub.with_account(account.clone());
    let (items, _chain) = testkit::rows();
    let admission = Admission {
        hub: Some(hub.clone()),
        listed: Arc::new(move |_, _| {
            let known = known.clone();
            Box::pin(async move { known })
        }),
        ..bare()
    };
    let mut s = Stage::new(items, admission);
    let mut others = account.charge(Lists::Neg);
    // A quarter of 2,400,000 B, and the 256,000 B of `FIRST`, at 48 B an id.
    for (n, relay, held, most) in [(1, A, 0, 12_500), (2, B, 2_400_000, 5_334)] {
        others.set(held);
        neg_session(&mut s, &hub, n, relay, false).await;
        if held > 0 {
            // They would be above the part, so a shorter piece is asked.
            assert!(!need_of(&mut s, n, ALL, &ids[..most]).await.taken);
        }
        for (piece, full) in [(0..most - 1, false), (most - 1..most, true)] {
            let window = Window {
                t_from: 0,
                t_to: 10 + u64::from(full),
            };
            let took = need_of(&mut s, n, window, &ids[piece]).await;
            assert_eq!((took.taken, took.full), (true, full), "{relay:?}");
            let next = bodies(&mut s, n, None, true).await;
            assert!(matches!(next, Next::Done(_)), "{next:?}");
        }
    }
    // One second is not cut for them.
    neg_session(&mut s, &hub, 3, RelayId(4), false).await;
    let second = Window {
        t_from: 9,
        t_to: 10,
    };
    let took = need_of(&mut s, 3, second, &ids[..5_334]).await;
    assert_eq!((took.taken, took.full), (true, true));
}

// Property: the final row of a session goes to the chain after the last part of its `neg` sightings, also when W is past
// its end between two parts: with it before them a kill would leave coverage of ids that no row says. Race: the runner
// gives the final row and W moves while the session hands over. Source of truth: docs/spec/flow.md#hand; the items that
// this test reads off the chain's channel.
#[tokio::test]
async fn a_final_row_waits_for_the_last_part() {
    let known: Vec<KnownId> = (0..1_500).map(|n| testkit::known_id(n, 9)).collect();
    let ids: Vec<EventId> = known.iter().map(KnownId::id).collect();
    let (hub, mut toward, _) = Hub::new();
    let (items, mut chain) = testkit::rows();
    let admission = Admission {
        hub: Some(hub.clone()),
        listed: Arc::new(move |_, _| {
            let known = known.clone();
            Box::pin(async move { known })
        }),
        ..bare()
    };
    let mut s = Stage::new(items, admission);
    neg_session(&mut s, &hub, 7, A, false).await;
    assert!(need_of(&mut s, 7, ALL, &ids).await.taken);
    assert!(matches!(bodies(&mut s, 7, None, true).await, Next::Done(_)));
    samples_of(&mut s, 7).await;
    let end = Report::SessionEnd(neg_end(7, A, Status::Ok));
    assert!(s.take(end).await.is_ok());
    let end = to_runner(&mut toward).0;
    let ended = end.ended_ms;
    hub.end(SessionId(7));
    assert!(s.take(Report::SessionEnd(end)).await.is_ok());
    // The sightings and the final rows that went since the last call.
    let mut went = async || {
        let (mut sightings, mut finals) = (0, Vec::new());
        // A task of tokio gets some hundred items of a channel, then none until it yields.
        for _ in 0..100 {
            tokio::task::yield_now().await;
            while let Some(item) = chain.try_recv() {
                match item {
                    Item::Announced { .. } => sightings += 1,
                    Item::Session(row, ..) if row.status != Status::Open => finals.push(row.status),
                    _ => {}
                }
            }
        }
        (sightings, finals)
    };
    assert!(s.hand().await.is_ok());
    assert!(s.advance(ended + 1_000).await.is_ok());
    assert_eq!(went().await, (1_000, Vec::new()));
    assert!(s.hand().await.is_ok());
    assert_eq!(went().await, (500, vec![Status::Ok]));
}

// Property: the read of what an audit proves gone waits for each `neg` sighting of the audit, also while the session still
// hands them over: an epoch whose W is past the end of the audit has only the parts that went before it. Race: W passes the
// end between two parts, and the last part goes while that epoch is in flight. Source of truth:
// docs/spec/collect.md#audit ("what came from the relay before its end is in the record"), docs/spec/flow.md#hand.
#[tokio::test]
async fn a_read_after_an_audit_waits_for_every_part() {
    let known: Vec<KnownId> = (0..1_500).map(|n| testkit::known_id(n, 9)).collect();
    let ids: Vec<EventId> = known.iter().map(KnownId::id).collect();
    let (hub, _toward, _) = Hub::new();
    let (items, _chain) = testkit::rows();
    let admission = Admission {
        hub: Some(hub.clone()),
        listed: Arc::new(move |_, _| {
            let known = known.clone();
            Box::pin(async move { known })
        }),
        ..bare()
    };
    let mut s = Stage::new(items, admission);
    neg_session(&mut s, &hub, 7, A, false).await;
    assert!(need_of(&mut s, 7, ALL, &ids).await.taken);
    assert!(matches!(bodies(&mut s, 7, None, true).await, Next::Done(_)));
    samples_of(&mut s, 7).await;
    let end = neg_end(7, A, Status::Ok);
    let ended = end.ended_ms;
    assert!(s.take(Report::SessionEnd(end)).await.is_ok());
    let mut read = hub.in_the_record(A, ended);
    let mut other = hub.in_the_record(B, ended);
    let mut is_told = async |s: &mut Stage, w_ms: i64| {
        s.confirm(Lane::Live, w_ms);
        s.confirm(Lane::Bulk, w_ms);
        read.try_recv().is_ok()
    };
    assert!(s.hand().await.is_ok());
    assert!(s.advance(ended + 1_000).await.is_ok());
    assert!(!is_told(&mut s, ended + 1_000).await, "a part is here");
    assert!(other.try_recv().is_ok(), "another relay waits for nothing");
    assert!(s.hand().await.is_ok());
    assert!(s.handing.is_empty());
    let first = is_told(&mut s, ended + 1_000).await;
    assert!(!first, "that epoch was sealed before the last part");
    assert!(s.advance(ended + 2_000).await.is_ok());
    assert!(is_told(&mut s, ended + 2_000).await);
}

// Property: the set of the relay counts a known id once over the pieces of a session, in that of its `created_at`, and
// so do its sighting and the need sample. An id of the set that is in no list, as both sides have it, counts where the
// relay named the size of its set. Hostile: a relay that names each of its ids again in every piece, and twice in one.
// Source of truth: the sets of the two pieces, by hand.
#[tokio::test]
async fn a_known_id_of_two_pieces_counts_once() {
    let map: SharedMap = Arc::default();
    let (mut s, mut chain, hub, mut toward) = hub_stage(&map);
    let mut events = synthetic(4);
    events.sort_by_key(|e| e.created_at);
    known(&map, &events);
    let at = events[2].created_at;
    let (low, high) = (Window { t_to: at, ..ALL }, Window { t_from: at, ..ALL });
    assert!(events[..2].iter().all(|e| low.contains(e.created_at)));
    assert!(events[2..].iter().all(|e| high.contains(e.created_at)));
    neg_session(&mut s, &hub, 7, A, false).await;
    let named = [ids(&events), vec![events[0].id]].concat();
    // 10 more in the upper piece that both sides have, 20 in the lower one.
    for (window, remote) in [(high, 15), (low, 25)] {
        let (need, took) = piece(7, window, remote, &named);
        assert!(s.take(need).await.is_ok());
        lists(&mut s).await;
        assert!(took.await.unwrap().taken);
        assert!(matches!(
            bodies(&mut s, 7, None, false).await,
            Next::Done(_)
        ));
    }
    assert_eq!(samples_of(&mut s, 7).await, ids(&events));
    let end = Report::SessionEnd(neg_end(7, A, Status::Ok));
    hands_over(&mut s, end).await;
    assert_eq!(
        seen(&mut chain, &events),
        ["neg 1 0", "neg 1 1", "neg 1 2", "neg 1 3"]
    );
    assert_eq!(to_runner(&mut toward).0.remote_ids, 34);
}

// Property: the final row of a session that goes on for a stopped one waits for the copies of that one too: they are
// bodies of the window that the row covers, and a crash after the row would lose them. Race: the copy waits for its known
// read while the next session ends. Source of truth: docs/spec/collect.md#nip77 ("An open piece").
#[tokio::test]
async fn a_row_waits_for_the_copies_of_the_stopped_session() {
    let events = synthetic(1);
    let map: SharedMap = Arc::default();
    let (mut s, mut chain, hub, mut toward) = hub_stage(&map);
    neg_session(&mut s, &hub, 7, A, false).await;
    assert!(need_of(&mut s, 7, ALL, &ids(&events)).await.taken);
    assert_eq!(asked(bodies(&mut s, 7, None, false).await), ids(&events));
    // The body comes, and the relay closes the socket behind it.
    let body = copy(&events[0], A, 7, Method::Req, clock::now_ms());
    assert!(s.take(body).await.is_ok());
    let (reply, next) = oneshot::channel();
    drop(next);
    let last = Report::Bodies {
        session: SessionId(7),
        asked: Some(Missed::default()),
        compared: false,
        reply,
    };
    assert!(s.take(last).await.is_ok());
    let stopped = SessionEnd {
        parked: true,
        ..neg_end(7, A, Status::Interrupted)
    };
    assert!(s.take(Report::SessionEnd(stopped)).await.is_ok());
    let first = to_runner(&mut toward).0;
    hub.end(SessionId(7));
    assert!(s.take(Report::SessionEnd(first)).await.is_ok());

    neg_session(&mut s, &hub, 8, A, true).await;
    assert!(matches!(
        bodies(&mut s, 8, None, false).await,
        Next::Done(_)
    ));
    samples_of(&mut s, 8).await;
    let end = Report::SessionEnd(neg_end(8, A, Status::Ok));
    hands_over(&mut s, end).await;
    let end = to_runner(&mut toward).0;
    assert_eq!((end.status, end.window), (Status::Ok, ALL));
    hub.end(SessionId(8));
    assert!(s.take(Report::SessionEnd(end)).await.is_ok());
    assert!(s.advance(clock::now_ms() + 10_000).await.is_ok());
    let mut sent = Vec::new();
    while let Some(item) = chain.try_recv() {
        match item {
            Item::Copy(..) => sent.push("body"),
            Item::Session(row, ..) if row.status == Status::Ok => sent.push("covered"),
            _ => {}
        }
    }
    assert!(
        !sent.contains(&"covered"),
        "covered before its body: {sent:?}"
    );
}

// Property: a NIP-77 session of the runner whose end comes after that of the runner covers nothing, a session of history as
// an audit, also when its actor says `ok`: with no checker it asked no id that it left out. Another end stays as it is.
// Race: the stop of the runner between the need list and the end. Source of truth: docs/spec/collect.md#audit ("so does
// one that a stop of collect finds there"); the final rows that this test reads off the channel of the chain.
#[tokio::test]
async fn an_end_after_the_runner_covers_nothing() {
    let events = synthetic(1);
    for filter in ["{}", r#"{"revisit":true,"audit":true}"#] {
        for (status, want) in [
            (Status::Ok, Status::Interrupted),
            (Status::Violation, Status::Violation),
        ] {
            let map: SharedMap = Arc::default();
            let (mut s, mut chain, hub, _toward) = hub_stage(&map);
            hub.run(SessionId(8));
            let session = open(8, A, Method::Neg, filter, clock::now_ms());
            assert!(s.take(session).await.is_ok());
            known(&map, &events);
            assert!(need_of(&mut s, 8, ALL, &ids(&events)).await.taken);
            hub.close();
            let end = Report::SessionEnd(neg_end(8, A, status));
            hands_over(&mut s, end).await;
            assert!(s.advance(clock::now_ms() + 10_000).await.is_ok());
            let mut rows = Vec::new();
            while let Some(item) = chain.try_recv() {
                match item {
                    Item::Session(row, ..) if row.status != Status::Open => {
                        rows.push((row.status, row.t_from == row.t_to));
                    }
                    Item::Announced { .. } => panic!("a sighting of an id with no proof"),
                    _ => {}
                }
            }
            assert_eq!(rows, [(want, true)], "{filter} {status:?}");
        }
    }
}

// Property: what a stopped session said is back goes to the session that goes on for it, and an id that the relay lists
// and does not serve for its body is not back. Source of truth: docs/spec/collect.md#audit, "Returns"; one of the three ids
// is known, one is served and one is not.
#[tokio::test]
async fn an_unserved_id_is_not_back() {
    let events = synthetic(3);
    let map: SharedMap = Arc::default();
    let (mut s, _chain, hub, _toward) = hub_stage(&map);
    known(&map, &events[..1]);
    neg_session(&mut s, &hub, 1, A, false).await;
    assert!(need_of(&mut s, 1, ALL, &ids(&events)).await.taken);
    let named = |events: &[Event]| -> Vec<(u64, EventId)> {
        events.iter().map(|e| (e.created_at, e.id)).collect()
    };
    hub.proves(SessionId(1), |p| p.back = named(&events));
    let end = SessionEnd {
        parked: true,
        ..neg_end(1, A, Status::Refused)
    };
    assert!(s.take(Report::SessionEnd(end)).await.is_ok());
    hub.end(SessionId(1));
    neg_session(&mut s, &hub, 2, A, true).await;
    let mut next = bodies(&mut s, 2, None, false).await;
    while let Next::Ask(_) = next {
        next = bodies(&mut s, 2, Some(&[events[2].id]), false).await;
    }
    assert!(matches!(next, Next::Done(_)), "{next:?}");
    samples_of(&mut s, 2).await;
    let end = Report::SessionEnd(neg_end(2, A, Status::Ok));
    hands_over(&mut s, end).await;
    let proved = hub.take_proved(SessionId(2)).unwrap();
    assert_eq!(proved.back, named(&events[..2]));
}

// Property: an audit takes nothing of what a revisit of its relay left, and leaves it there; it says the size of its
// local set once for a piece that is compared twice, and nothing of a piece that the stage did not take; the oldest
// second that the relay holds is the lowest one of what both have, of a known need id and of a body that came. One that
// ends with its samples not passed says nothing. Source of truth: docs/spec/collect.md#audit; the numbers by hand.
#[tokio::test]
async fn an_audit_shares_no_piece() {
    let events = synthetic(4);
    let map: SharedMap = Arc::default();
    let (mut s, _chain, hub, _toward) = hub_stage(&map);
    let oldest = events.iter().map(|e| e.created_at).min().unwrap();
    // Ids of the first list that the relay does not serve, and lists no more.
    let expired: Vec<EventId> = (10..22).map(made_up).collect();
    let revisit = |n| {
        let filter = r#"{"revisit":true}"#;
        open(n, A, Method::Neg, filter, clock::now_ms())
    };
    hub.run(SessionId(1));
    assert!(s.take(revisit(1)).await.is_ok());
    assert!(need_of(&mut s, 1, ALL, &ids(&events)).await.taken);
    let end = SessionEnd {
        parked: true,
        ..neg_end(1, A, Status::Refused)
    };
    assert!(s.take(Report::SessionEnd(end)).await.is_ok());
    hub.end(SessionId(1));
    for (n, status) in [(2, Status::Ok), (3, Status::Inconsistent)] {
        hub.run(SessionId(n));
        let filter = r#"{"revisit":true,"audit":true}"#;
        let audit = open(n, A, Method::Neg, filter, clock::now_ms());
        assert!(s.take(audit).await.is_ok());
        let listed = [ids(&events), expired.clone()].concat();
        // Refused for its size, taken, and compared once more for the ids that did not come.
        for (most, taken, listed) in [
            (1, false, &listed),
            (u64::MAX, true, &listed),
            (u64::MAX, true, &ids(&events)),
        ] {
            let (reply, took) = oneshot::channel();
            let list = Report::Need {
                session: SessionId(n),
                window: ALL,
                remote_ids: 16,
                local: 5,
                shared: Some(oldest + 1_000_000),
                ids: listed.clone(),
                most,
                room: bigbrotr_net::neg::ListPermit::default(),
                reply,
            };
            assert!(s.take(list).await.is_ok());
            lists(&mut s).await;
            assert_eq!(took.await.unwrap().taken, taken);
            if listed.len() == events.len() {
                assert!(matches!(bodies(&mut s, n, None, true).await, Next::Done(_)));
            } else if taken {
                let first = asked(bodies(&mut s, n, None, false).await);
                assert_eq!(first.len(), listed.len());
                for e in &events {
                    let body = copy(e, A, n, Method::Req, clock::now_ms());
                    assert!(s.take(body).await.is_ok());
                }
                let mut next = Next::Ask(first);
                while let Next::Ask(_) = next {
                    next = bodies(&mut s, n, Some(&expired), false).await;
                }
                assert_eq!(next, Next::Again);
            }
        }
        let have = Report::Have {
            session: SessionId(n),
            ids: vec![(made_up(1), 77)],
            room: bigbrotr_net::neg::ListPermit::default(),
        };
        assert!(s.take(have).await.is_ok());
        samples_of(&mut s, n).await;
        let end = Report::SessionEnd(neg_end(n, A, status));
        hands_over(&mut s, end).await;
        let audited = hub.take_audited(SessionId(n));
        let said = audited.map(|a| (a.compared, a.held.oldest, a.have));
        let want = (5, Some(oldest), vec![(77, made_up(1))]);
        assert_eq!(said, (status == Status::Ok).then_some(want));
        hub.end(SessionId(n));
        assert_eq!(hub.state().parked.len(), 1);
    }
    let Report::SessionOpen(o) = revisit(4) else {
        panic!("no open");
    };
    let goes_on = Report::SessionOpen(SessionOpen { resumes: true, ..o });
    hub.run(SessionId(4));
    assert!(s.take(goes_on).await.is_ok());
    assert!(hub.state().parked.is_empty());
    bodies(&mut s, 4, None, false).await;
}

// Property: the spot checks of a session that goes on ask no id created later than 1 h before the start of the session
// that compared the piece: such an event can have reached the relay after its list. Source of truth:
// docs/spec/collect.md#spot-checks ("Only settled ids").
#[tokio::test]
async fn settled_by_the_first_session() {
    let map: SharedMap = Arc::default();
    let (hub, _toward, mut checks) = Hub::new();
    let (items, _chain) = testkit::rows();
    let mut s = Stage::new(
        items,
        Admission {
            map: Arc::clone(&map),
            hub: Some(hub.clone()),
            ..bare()
        },
    );
    let compared = 1_800_000_000;
    let window = Window {
        t_from: compared - 86_400,
        t_to: compared,
    };
    for (n, at, resumes) in [(7, compared, false), (8, compared + 6 * 3_600, true)] {
        hub.run(SessionId(n));
        let at = i64::try_from(at * 1_000).unwrap();
        let Report::SessionOpen(o) = open(n, A, Method::Neg, "{}", at) else {
            panic!("no open");
        };
        let open = Report::SessionOpen(SessionOpen { resumes, ..o });
        assert!(s.take(open).await.is_ok());
        if !resumes {
            let end = SessionEnd {
                parked: true,
                ..neg_end(n, A, Status::NoCredit)
            };
            assert!(s.take(Report::SessionEnd(end)).await.is_ok());
        }
    }
    let (reply, _given) = oneshot::channel();
    let samples = Report::Samples {
        session: SessionId(8),
        window,
        saturated: Vec::new(),
        reply,
    };
    assert!(s.take(samples).await.is_ok());
    let check = checks.try_recv().unwrap();
    assert_eq!(check.stretch.settled().t_to, compared - 3_600 + 1);
}

// Property: a session that goes on for an earlier one asks the targets of the requests up to 1 h before the start of that
// one, so its row, which has a start of its own, says that time and not a later one: else the next start would leave out the
// requests that came between the two. What the earlier one found gone was so at its own start: the row says that time, so an
// event that the relay got between the two is not gone, and beside it the end of the session that writes it. Source of
// truth: docs/spec/collect.md#sessions, the key `targets_to`, and docs/spec/data.md#two-times, by hand.
#[tokio::test]
async fn a_session_that_goes_on_asks_up_to_the_first_start() {
    let (mut s, mut chain, hub, _toward) = hub_stage(&Arc::default());
    let first = 1_800_000_000_000;
    let later = first + 6 * 3_600_000;
    let lost = EventId([3; 32]);
    for (n, at, resumes) in [(7, first, false), (8, later, true)] {
        hub.run(SessionId(n));
        let Report::SessionOpen(o) = open(n, A, Method::Neg, "{}", at) else {
            panic!("no open");
        };
        let open = Report::SessionOpen(SessionOpen { resumes, ..o });
        assert!(s.take(open).await.is_ok());
        if !resumes {
            hub.proves(SessionId(n), |p| p.gone.push((5, lost)));
            let end = SessionEnd {
                parked: true,
                ..neg_end(n, A, Status::NoCredit)
            };
            assert!(s.take(Report::SessionEnd(end)).await.is_ok());
        }
    }
    hub.targeted(SessionId(8), A, first - 3_600_000);
    let end = || SessionEnd {
        started_ms: later,
        ended_ms: later + 1,
        ..neg_end(8, A, Status::Ok)
    };
    assert!(s.take(Report::SessionEnd(end())).await.is_ok());
    hub.end(SessionId(8));
    assert!(s.take(Report::SessionEnd(end())).await.is_ok());
    let row = s.held.iter().find(|(row, _)| row.id == SessionId(8));
    assert_eq!(row.unwrap().0.filter, r#"{"targets_to":1799996400000}"#);
    assert!(s.advance(later + 60_000).await.is_ok());
    drop(s);
    let mut gone = Vec::new();
    while let Some(item) = chain.recv().await {
        if let Item::Transition(t) = item {
            gone.push((t.id, (t.at_ms, t.ended_ms), t.session));
        }
    }
    assert_eq!(gone, [(lost, (first, later + 1), SessionId(8))]);
}

// Property: an audit proves nothing gone of a target of a deletion request that its relay served by id in the same session,
// and holds it as an event that the relay has; one that the relay did not answer for is not proven gone either, nor one
// that it served to an earlier session and that this one did not ask; one that it did not serve is. Source of truth:
// docs/spec/collect.md#spot-checks ("Deleted targets"), by hand.
#[tokio::test]
async fn a_served_target_is_not_gone() {
    let map: SharedMap = Arc::default();
    let (mut s, _chain, hub, _toward) = hub_stage(&map);
    let n = 2;
    hub.run(SessionId(n));
    let filter = r#"{"revisit":true,"audit":true}"#;
    let audit = open(n, A, Method::Neg, filter, clock::now_ms());
    assert!(s.take(audit).await.is_ok());
    let have = Report::Have {
        session: SessionId(n),
        ids: (1..=4).map(|i| (made_up(i), 76 + u64::from(i))).collect(),
        room: bigbrotr_net::neg::ListPermit::default(),
    };
    assert!(s.take(have).await.is_ok());
    samples_of(&mut s, n).await;
    let target = |i: u8| Known {
        id: made_up(i),
        kind: Kind(1),
        created_at: 76 + u64::from(i),
    };
    let sampled = Sampled(vec![(
        SpotKind::DeletedTarget,
        vec![target(1), target(2), target(3)],
    )]);
    hub.targets(
        SessionId(n),
        crate::collect::spot::Targets {
            sampled,
            to_ms: Some(1),
            served: HashSet::from([made_up(4)]),
            missed: HashSet::new(),
            lost: HashSet::new(),
        },
    );
    let came = |i: u8, outcome| CheckedId {
        id: made_up(i),
        outcome,
        asked_ms: clock::now_ms(),
    };
    let targets = Report::Targets {
        session: SessionId(n),
        ids: vec![
            came(1, IdOutcome::Served),
            came(2, IdOutcome::NotServed),
            came(3, IdOutcome::NotCheckable),
        ],
    };
    assert!(s.take(targets).await.is_ok());
    let end = Report::SessionEnd(neg_end(n, A, Status::Ok));
    hands_over(&mut s, end).await;
    let audited = hub.take_audited(SessionId(n)).unwrap();
    assert_eq!(audited.have, vec![(78, made_up(2))]);
    let held = audited.held.with_served(ALL, &audited.kinds);
    assert_eq!(held.oldest, Some(77));
}
