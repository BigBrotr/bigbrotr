//! Property: a NIP-77 session reports each reconciled piece of its window once, as `Report::Piece` after its `Need` and
//! `Have`: its bounds, the relay's `COUNT` of it (`None` when the session asked none), and the sizes of its two lists;
//! the pieces go newest first, and those of an `ok` session tile its window (docs/spec/collect.md#nip77, "Windows").
//! Source of truth: the NIP-77 set of the replay relay and the local set, both made here, counted inside the bounds
//! of each piece by the test; the tap in front of the relay names a maximum in its `NEG-ERR blocked`, lies in its
//! `COUNT`, or answers `COUNT` with `CLOSED` in place of a relay without it.

#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

mod common;

// The tests sit in `mod sync` so that their names are `sync::<name>`, the names of the issue.
mod sync {
    use std::collections::BTreeSet;

    use bigbrotr_core::session::Status;
    use bigbrotr_core::{Class, Event, EventId, Kind, Method, PubKey, SessionId, Window};
    use bigbrotr_net::actor::{self, LocalSet, Report, SessionEnd};
    use bigbrotr_replay::{Class as ReplayClass, Nip77};
    use proptest::collection;
    use proptest::prelude::*;

    use crate::common::DAY;
    use crate::common::actor::{Run, config, limits, replay, spawn_limits};
    use crate::common::tap::{Play, Tap, Up};

    /// 2023-11-01 00:00 UTC.
    const T0: u64 = 1_698_796_800;
    const HOUR: u64 = 3_600;
    const SESSION: SessionId = SessionId(101);

    /// One `Piece` report: bounds, count, need, have.
    type Piece = (Window, Option<u64>, u64, u64);

    /// A member of a NIP-77 set with a made-up id (`salt` first, then `i`): no `REQ` asks it, so it needs no
    /// signature.
    fn member(i: u64, created_at: u64, salt: u8) -> Event {
        let mut id = [salt; 32];
        id[..8].copy_from_slice(&i.to_be_bytes());
        Event {
            id: EventId(id),
            pubkey: PubKey([1; 32]),
            created_at,
            kind: Kind(1),
            tags: Vec::new(),
            content: String::new(),
            sig: [0; 64],
        }
    }

    /// `n` members spread evenly over `w`.
    fn spread(n: u64, w: Window, salt: u8) -> Vec<Event> {
        let span = w.t_to - w.t_from;
        (0..n)
            .map(|i| member(i, w.t_from + i * span / n, salt))
            .collect()
    }

    /// A replay relay of class nip77 with `set`, that refuses a set above `max_sync` with `NEG-ERR blocked`, behind a
    /// tap with `play`; and its actor, with its live session open.
    async fn nip77(set: Vec<Event>, max_sync: usize, play: Play) -> (bigbrotr_replay::Handle, Run) {
        let mut cfg = config(set, 1, Vec::new());
        cfg.classes = vec![ReplayClass::Nip77(Nip77 {
            max_sync,
            ..Nip77::default()
        })];
        let net = replay(cfg).await;
        let tap = Tap::play(net.addr(0), play).await;
        let mut run = spawn_limits(Some(tap.addr), None, limits());
        assert_eq!(run.open().await.method, Method::Live);
        // The tap forwards from its own task: its handle only reads the log.
        drop(tap);
        (net, run)
    }

    /// The `Piece` reports of the session, in order, and its end. Each `Piece` follows the `Need` and `Have` of its
    /// piece: their sizes are its `need` and `have`.
    async fn pieces(run: &mut Run) -> (Vec<Piece>, SessionEnd) {
        let open = run.open().await;
        assert_eq!((open.session, open.method), (SESSION, Method::Neg));
        let (reports, end) = run.until_end().await;
        let (mut got, mut need, mut have) = (Vec::new(), 0, 0);
        for r in reports {
            match r {
                Report::Need { session, ids, .. } => {
                    assert_eq!(session, SESSION);
                    need += u64::try_from(ids.len()).unwrap();
                }
                Report::Have { session, ids, .. } => {
                    assert_eq!(session, SESSION);
                    have += u64::try_from(ids.len()).unwrap();
                }
                Report::Piece {
                    session,
                    window,
                    count,
                    need: n,
                    have: h,
                } => {
                    assert_eq!(session, SESSION);
                    assert_eq!((n, h), (need, have), "the lists of {window:?}");
                    (need, have) = (0, 0);
                    got.push((window, count, n, h));
                }
                other => panic!("want the reports of the session, got {other:?}"),
            }
        }
        assert_eq!((need, have), (0, 0), "lists of no piece");
        assert_eq!((end.session, end.method), (SESSION, Method::Neg));
        (got, end)
    }

    /// The tap appends `max` to each `NEG-ERR blocked` of the relay, as the 4th element of NIP-77, and adds `lie` to
    /// each count of the relay's `COUNT` answers.
    fn max_and_lie(max: u64, lie: u64) -> Play {
        Play {
            down: Box::new(move |text| {
                if text.starts_with(r#"["NEG-ERR""#) && text.contains(r#","blocked"#) {
                    return Some(format!("{},{max}]", &text[..text.len() - 1]));
                }
                let Some(at) = text
                    .starts_with(r#"["COUNT""#)
                    .then(|| text.find(r#""count":"#))
                    .flatten()
                else {
                    return Some(text.to_owned());
                };
                let digits = at + 8;
                let end = digits + text[digits..].find(|c: char| !c.is_ascii_digit()).unwrap();
                let n: u64 = text[digits..end].parse().unwrap();
                Some(format!("{}{}{}", &text[..digits], n + lie, &text[end..]))
            }),
            ..Play::pass()
        }
    }

    fn inside(w: Window, at: u64) -> bool {
        (w.t_from..w.t_to).contains(&at)
    }

    /// What a collect with `room` ids and no body of the `lacks` of `set` does with a session on `w` that asks a first
    /// piece of `first` seconds: the pieces that it took, each with the ids without a body in it; how many need ids the
    /// relay named; and the end. It takes a piece of a second past the room, up to 2,500 ids.
    async fn with_room(
        run: &mut Run,
        w: Window,
        lacks: &BTreeSet<EventId>,
        (mut room, first): (u64, Option<u64>),
    ) -> (Vec<(Window, u64)>, usize, SessionEnd) {
        let local = LocalSet {
            asks: None,
            ids: Vec::new(),
            room: actor::Room { ids: room, first },
        };
        run.actor.history(w, Class::Nip77, SESSION, Some(local));
        let (mut took, mut named) = (Vec::new(), 0);
        loop {
            match run.reports.recv().await.unwrap() {
                Report::Need {
                    window, ids, reply, ..
                } => {
                    named += ids.len();
                    let wanted = ids.iter().filter(|id| lacks.contains(id)).count();
                    let wanted = u64::try_from(wanted).unwrap();
                    let second = window.t_to - window.t_from == 1 && wanted <= 2_500 && room > 0;
                    let taken = wanted <= room || second;
                    if taken {
                        room = room.saturating_sub(wanted);
                        took.push((window, wanted));
                    }
                    let answer = actor::Took {
                        taken,
                        wanted,
                        room,
                    };
                    reply.send(answer).unwrap();
                }
                Report::SessionEnd(end) => return (took, named, end),
                _ => {}
            }
        }
    }

    /// Property: a session finishes the newest part of its window whose ids without a body find room, and ends `ok` with
    /// it: its pieces lie end to end from the end of the window down, it stops once half of the room is used, and the
    /// next session, whose first piece is as long as that stretch, goes on right below, down to the bottom. With a
    /// `COUNT` no piece names more new ids than the room, so each id is named once; with none the first piece names the
    /// window. With every body here one session takes the whole window whatever the room. Restricted: no room at all asks
    /// the relay nothing. Hostile: a second with 2,000 ids is taken past a room of 100; one with 3,000 stops the session
    /// above it, and ends the next one, which starts with it, `refused_size`. Source of truth: `docs/spec/collect.md#nip77`, "Pieces"; the members of each set, counted here.
    #[tokio::test(start_paused = true)]
    async fn pieces_follow_the_room() {
        let w = Window {
            t_from: T0,
            t_to: T0 + 10 * DAY,
        };
        let set = spread(5_000, w, 60);
        let all: BTreeSet<EventId> = set.iter().map(|e| e.id).collect();
        for counts in [true, false] {
            let play = if counts { Play::pass() } else { no_count() };
            let (_net, mut run) = nip77(set.clone(), 1_000_000, play).await;
            let (mut left, mut first, mut named, mut sessions) = (w, None, 0, 0);
            while !left.is_empty() {
                let (took, of, end) = with_room(&mut run, left, &all, (500, first)).await;
                assert_eq!(end.status, Status::Ok);
                assert_eq!(end.window.t_to, left.t_to);
                let mut top = left.t_to;
                for (piece, _) in &took {
                    assert_eq!(piece.t_to, top);
                    top = piece.t_from;
                }
                assert_eq!(top, end.window.t_from);
                let wanted: u64 = took.iter().map(|(_, n)| n).sum();
                assert!(
                    wanted <= 500 && (wanted >= 250 || end.window == left),
                    "{took:?}"
                );
                first = Some(end.window.t_to - end.window.t_from);
                left.t_to = end.window.t_from;
                (named, sessions) = (named + of, sessions + 1);
            }
            assert!((10..=20).contains(&sessions), "{sessions} sessions");
            if counts {
                assert_eq!(named, 5_000);
            } else {
                assert!((10_000..15_000).contains(&named), "{named}");
            }
            let (took, named, end) = with_room(&mut run, w, &BTreeSet::new(), (500, None)).await;
            assert_eq!((end.status, end.window), (Status::Ok, w));
            assert_eq!(named, 5_000);
            assert!(took.len() <= 6, "{took:?}");

            let (took, named, end) = with_room(&mut run, w, &all, (0, None)).await;
            assert_eq!((took.len(), named, end.pages), (0, 0, 0));
            assert_eq!((end.status, end.window.is_empty()), (Status::Ok, true));
        }

        let at = T0 + 5 * DAY;
        for (n, status) in [(2_000, Status::Ok), (3_000, Status::RefusedSize)] {
            let mut set: Vec<Event> = (0..n).map(|i| member(i, at, 61)).collect();
            set.extend((0..60).map(|i| member(i, at + DAY + i, 62)));
            let all: BTreeSet<EventId> = set.iter().map(|e| e.id).collect();
            let (_net, mut run) = nip77(set, 1_000_000, Play::pass()).await;
            let (mut left, mut wanted, mut sessions) = (w, 0, 0);
            let end = loop {
                let (took, _, end) = with_room(&mut run, left, &all, (100, None)).await;
                wanted += took.iter().map(|(_, n)| n).sum::<u64>();
                left.t_to = end.window.t_from;
                sessions += 1;
                if end.status != Status::Ok || left.is_empty() {
                    break end;
                }
            };
            assert_eq!(end.status, status, "{n}");
            if status == Status::Ok {
                assert_eq!((wanted, sessions), (n + 60, 3));
            } else {
                // What lies above the second is covered, and the session that starts with it ends for pages.
                assert_eq!((wanted, sessions, left.t_to), (60, 3, at + 1));
            }
        }
    }

    /// Property: a window of 2,500 members that the relay refuses above 1,000, naming that maximum, is cut by its
    /// `COUNT` into 3 pieces of equal length; each is counted again and reconciled, newest first, and gives one
    /// `Piece` whose `count`, `need` and `have` are the test's own counts in its bounds. Hostile: a relay whose
    /// `COUNT` is 7 above what its set holds: `count` is the relay's number, `need` and `have` what it reconciled.
    #[tokio::test(start_paused = true)]
    async fn reports_pieces() {
        let w = Window {
            t_from: T0,
            t_to: T0 + DAY,
        };
        let set = spread(2_500, w, 1);
        // A quarter of the set is local, and 30 local ids are not in the set.
        let mut local: Vec<(u64, EventId)> = set
            .iter()
            .step_by(4)
            .map(|e| (e.created_at, e.id))
            .collect();
        local.extend(spread(30, w, 2).iter().map(|e| (e.created_at, e.id)));
        let thirds: Vec<Window> = [2, 1, 0]
            .into_iter()
            .map(|i| Window {
                t_from: T0 + DAY * i / 3,
                t_to: T0 + DAY * (i + 1) / 3,
            })
            .collect();
        let remote: BTreeSet<EventId> = set.iter().map(|e| e.id).collect();
        let want = |lie: u64| -> Vec<Piece> {
            thirds
                .iter()
                .map(|&p| {
                    let count = set.iter().filter(|e| inside(p, e.created_at)).count();
                    let mine: Vec<&(u64, EventId)> =
                        local.iter().filter(|(at, _)| inside(p, *at)).collect();
                    let known = mine.iter().filter(|(_, id)| remote.contains(id)).count();
                    let count = u64::try_from(count).unwrap();
                    let known = u64::try_from(known).unwrap();
                    let have = u64::try_from(mine.len()).unwrap() - known;
                    (p, Some(count + lie), count - known, have)
                })
                .collect()
        };
        for lie in [0, 7] {
            let (_net, mut run) = nip77(set.clone(), 1_000, max_and_lie(1_000, lie)).await;
            run.actor.history(
                w,
                Class::Nip77,
                SESSION,
                Some(LocalSet::from(local.clone())),
            );
            let (got, end) = pieces(&mut run).await;
            assert_eq!((end.status, end.window), (Status::Ok, w), "lie {lie}");
            assert_eq!(got, want(lie), "lie {lie}");
            assert_eq!(end.remote_ids, 2_500);
        }
    }

    /// One generated case: the window, the `created_at` offsets of the relay's set inside it, and the largest set
    /// the relay serves. The set lies in the first `dense` hours of the window, so that pieces of 1 h can still be
    /// above the maximum (`refused_size`), and the maximum is mostly far below the set, so that the window halves
    /// many times.
    fn case() -> impl Strategy<Value = (Window, Vec<u64>, usize)> {
        let max_sync = prop_oneof![3 => 1..60usize, 1 => 60..1_500usize];
        (1..=192u64, max_sync)
            .prop_flat_map(|(hours, max_sync)| {
                let len = hours * HOUR;
                (Just(len), 1..=hours, Just(max_sync))
            })
            .prop_flat_map(|(len, dense, max_sync)| {
                (
                    Just(len),
                    collection::vec(0..dense * HOUR, 0..1_500),
                    Just(max_sync),
                )
            })
            .prop_map(|(len, offsets, max_sync)| {
                let w = Window {
                    t_from: T0,
                    t_to: T0 + len,
                };
                (w, offsets, max_sync)
            })
    }

    /// A relay without `COUNT`: the tap answers each `COUNT` with `CLOSED`.
    fn no_count() -> Play {
        Play {
            up: Box::new(|text| {
                if text.starts_with(r#"["COUNT""#) {
                    let sub = text.split('"').nth(3).unwrap();
                    Up::Answer(format!(
                        r#"["CLOSED","{sub}","error: COUNT is not served"]"#
                    ))
                } else {
                    Up::Pass(text.to_owned())
                }
            }),
            ..Play::pass()
        }
    }

    proptest! {
        // Each case runs a replay relay and an actor: fewer cases than a pure property.
        #![proptest_config(ProptestConfig {
            cases: 48,
            ..crate::common::config("proptest-regressions/sync.txt")
        })]

        /// Property: against a relay without `COUNT` that answers a set above its maximum with `NEG-ERR blocked`
        /// (no maximum named), whatever the window and the point of refusal, the session halves its window and
        /// reports each piece it reconciled once, with `count` `None`, inside the window and apart from the others;
        /// the `Piece` reports of an `ok` session tile the window with no gap or overlap, and each `need` is the
        /// relay's set in its bounds (the local set is empty).
        #[test]
        fn pieces_tile_window((w, offsets, max_sync) in case()) {
            let runtime = tokio::runtime::Builder::new_current_thread()
                .enable_all()
                .start_paused(true)
                .build()
                .unwrap();
            let set: Vec<Event> = offsets
                .iter()
                .zip(0..)
                .map(|(o, i)| member(i, w.t_from + o, 3))
                .collect();
            let (got, end) = runtime.block_on(async {
                let (_net, mut run) = nip77(set.clone(), max_sync, no_count()).await;
                run.actor.history(w, Class::Nip77, SESSION, None);
                pieces(&mut run).await
            });
            let mut sorted: Vec<Window> = got.iter().map(|p| p.0).collect();
            sorted.sort_by_key(|p| p.t_from);
            for pair in sorted.windows(2) {
                prop_assert!(pair[0].t_to <= pair[1].t_from, "overlap: {:?}", sorted);
            }
            for (p, count, need, have) in &got {
                prop_assert!(w.t_from <= p.t_from && p.t_from < p.t_to && p.t_to <= w.t_to, "{:?}", p);
                prop_assert_eq!(*count, None);
                let held = set.iter().filter(|e| inside(*p, e.created_at)).count();
                prop_assert_eq!(*need, u64::try_from(held).unwrap(), "{:?}", p);
                prop_assert_eq!(*have, 0);
            }
            if end.status == Status::Ok {
                prop_assert_eq!(sorted.first().map(|p| p.t_from), Some(w.t_from));
                prop_assert_eq!(sorted.last().map(|p| p.t_to), Some(w.t_to));
                for pair in sorted.windows(2) {
                    prop_assert_eq!(pair[0].t_to, pair[1].t_from, "gap: {:?}", sorted);
                }
            } else {
                prop_assert_eq!(end.status, Status::RefusedSize);
            }
        }
    }
}
