//! Property: the NIP-77 client gives the set differences of a reconciliation and ends every session that cannot
//! advance (docs/spec/collect.md#nip77, docs/spec/code.md#fuzz `neg_msg`).
//! Source of truth: the generated sets themselves, compared by set difference; the relay side is the `negentropy`
//! crate in process, and the frames are read with string operations of this file, not with `neg`'s own parser. The
//! session of the actor runs the same client over real sockets against the replay server (the section below
//! `remote_ids`). The server side (`ServerSet`) has its own section, with its own source of truth.

// clippy.toml allows unwrap in #[test] functions only; the helpers below are test code too.
#![allow(clippy::unwrap_used, clippy::panic)]

mod common;

use std::collections::{BTreeMap, BTreeSet, HashSet};
use std::ops::Range;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, OnceLock};
use std::time::Duration;

use bigbrotr_core::permit::{Pool, PoolKind};
use bigbrotr_core::refusal::{Pause, RateWord, Refusal};
use bigbrotr_core::session::Status;
use bigbrotr_core::url::RelayUrl;
use bigbrotr_core::{Class, Event, EventId, Kind, Method, PubKey, SessionId, Window};
use bigbrotr_net::actor::{Limits, LocalSet, Next, Report, SessionEnd, Stop};
use bigbrotr_net::addr::{Clock, Kind as Use, OTHER_SOCKETS, REQUESTS_PER_MINUTE, Table};
use bigbrotr_net::msg::{ClientMsg, Filter, RelayMsg};
use bigbrotr_net::neg::{
    self, Caps, Client, ListRoom, MESSAGE_MAX, NegError, RECORD, Refused, SET_MAX, ServerSet, Step,
};
use bigbrotr_replay::{Class as ReplayClass, Nip77};
use common::DAY;
use common::actor::{
    BASE_MS, POOL_BYTES, Run, config, limits, replay, spawn_limits, spawn_rooms, turn,
};
use common::tap::{Frame, Play, Tap, Up};
use negentropy::{Id, Negentropy, NegentropyStorageVector};
use proptest::collection;
use proptest::prelude::*;
use rand::rngs::StdRng;
use rand::{RngExt, SeedableRng};

/// Hex by a table of this file, not by the crate that the codec uses.
fn hex(bytes: &[u8]) -> String {
    const DIGITS: &[u8; 16] = b"0123456789abcdef";
    let mut out = String::with_capacity(bytes.len() * 2);
    for b in bytes {
        out.push(char::from(DIGITS[usize::from(b >> 4)]));
        out.push(char::from(DIGITS[usize::from(b & 0xf)]));
    }
    out
}

fn unhex(s: &str) -> Vec<u8> {
    let digit = |c: u8| u8::try_from(char::from(c).to_digit(16).unwrap()).unwrap();
    s.as_bytes()
        .chunks(2)
        .map(|pair| (digit(pair[0]) << 4) | digit(pair[1]))
        .collect()
}

/// The window `[start, end)` of `r`, as the client takes it.
fn of(r: Range<u64>) -> Window {
    Window {
        t_from: r.start,
        t_to: r.end,
    }
}

fn sub(window: &Range<u64>) -> String {
    format!("neg-{}-{}", window.start, window.end)
}

/// The payload of a client frame: its last JSON string.
fn payload(frame: &str) -> Vec<u8> {
    unhex(frame.rsplit('"').nth(1).unwrap())
}

fn relay_frame(sub: &str, payload: &[u8]) -> RelayMsg<'static> {
    relay_text(&format!(r#"["NEG-MSG","{sub}","{}"]"#, hex(payload)))
}

/// A relay of the `negentropy` crate that holds `remote`, with the same frame limit as the client.
fn relay(remote: &[(u64, [u8; 32])], frame: u64) -> Negentropy<'static, NegentropyStorageVector> {
    let mut set = NegentropyStorageVector::new();
    for (at, id) in remote {
        set.insert(*at, Id::from_byte_array(*id)).unwrap();
    }
    set.seal().unwrap();
    Negentropy::owned(set, frame).unwrap()
}

type Lists = (Vec<EventId>, Vec<(EventId, u64)>, u64);

/// One whole session between the client and a relay of the `negentropy` crate that holds `remote`.
fn reconcile(
    window: Range<u64>,
    local: &[(u64, [u8; 32])],
    remote: &[(u64, [u8; 32])],
    frame: u64,
) -> Lists {
    let mut relay = relay(remote, frame);
    exchange(window, local, frame, |msg| relay.reconcile(msg).unwrap())
}

/// One whole session between the client and the relay side `answer`; every client frame is checked against the limits.
fn exchange(
    window: Range<u64>,
    local: &[(u64, [u8; 32])],
    frame: u64,
    mut answer: impl FnMut(&[u8]) -> Vec<u8>,
) -> Lists {
    let local: Vec<_> = local.iter().map(|(at, id)| (*at, EventId(*id))).collect();
    let frame_limit = usize::try_from(frame).unwrap();
    let mut client = Client::new(of(window.clone()), local, frame_limit, SET_MAX).unwrap();
    let sub = sub(&window);
    let open = client.open(None).encode();
    let head = format!(
        r#"["NEG-OPEN","{sub}",{{"since":{},"until":{}}},""#,
        window.start,
        window.end - 1
    );
    assert!(open.starts_with(&head), "{open}");
    let mut to_relay = payload(&open);
    for _ in 0..10_000 {
        assert!(to_relay.len() <= usize::try_from(frame).unwrap());
        match client.on_msg(&relay_frame(&sub, &answer(&to_relay))) {
            Step::Send(msg) => {
                let text = msg.encode();
                assert!(text.len() <= MESSAGE_MAX);
                assert!(
                    text.starts_with(&format!(r#"["NEG-MSG","{sub}",""#)),
                    "{text}"
                );
                to_relay = payload(&text);
            }
            Step::Done {
                need,
                have,
                remote_ids,
            } => {
                assert_eq!(client.close().encode(), format!(r#"["NEG-CLOSE","{sub}"]"#));
                return (need, have, remote_ids);
            }
            other => panic!("{other:?}"),
        }
    }
    panic!("no end after 10,000 rounds");
}

/// A window, a local set and a relay set over a pool of ids. Timestamps crowd a few seconds so that bounds split
/// inside one second; some local ids lie outside the window or at 2^64 − 1, and the relay holds only ids inside it.
type Case = (Range<u64>, Vec<(u64, [u8; 32])>, Vec<(u64, [u8; 32])>);

/// Each id is local only, both, or remote only (side 0, 1, 2); a remote id outside the window is dropped. The sets
/// shrink to fewer ids and the window to a shorter one.
fn case() -> impl Strategy<Value = Case> {
    let len = prop_oneof![1 => Just(None), 4 => (1..400u64).prop_map(Some)];
    (0..1_000u64, len)
        .prop_flat_map(|(start, len)| {
            let end = len.map_or(u64::MAX, |len| start + len);
            let first = start.saturating_sub(5);
            let at = prop_oneof![
                1 => Just(u64::MAX),
                19 => (0..(end - start).min(400) + 10).prop_map(move |o| first + o),
            ];
            let item = (at, any::<[u8; 32]>(), 0..3u8);
            let items = prop_oneof![
                7 => collection::vec(item.clone(), 0..200),
                3 => collection::vec(item, 0..1_000),
            ];
            (Just(start..end), items)
        })
        .prop_map(|(window, items)| {
            let (mut local, mut remote) = (Vec::new(), Vec::new());
            for (at, id, side) in items {
                if side != 2 {
                    local.push((at, id));
                }
                if side != 0 && window.contains(&at) {
                    remote.push((at, id));
                }
            }
            (window, local, remote)
        })
}

/// What the client must hold at the end, from the sets themselves.
fn differences((window, local, remote): &Case) -> Lists {
    let inside: BTreeSet<(u64, [u8; 32])> = local
        .iter()
        .filter(|(at, _)| window.contains(at))
        .copied()
        .collect();
    let relay: BTreeSet<(u64, [u8; 32])> = remote.iter().copied().collect();
    let need: Vec<EventId> = relay
        .difference(&inside)
        .map(|(_, id)| EventId(*id))
        .collect::<BTreeSet<_>>()
        .into_iter()
        .collect();
    let have: Vec<(EventId, u64)> = inside
        .difference(&relay)
        .map(|(at, id)| (EventId(*id), *at))
        .collect();
    (need, have, u64::try_from(relay.len()).unwrap())
}

proptest! {
    #![proptest_config(ProptestConfig::with_cases(256))]

    /// `lists_equal_set_difference` of #580.
    #[test]
    fn lists_equal_set_difference(case in case()) {
        let (window, local, remote) = &case;
        for frame in [4_096, 500_000] {
            let got = reconcile(window.clone(), local, remote, frame);
            prop_assert_eq!(got, differences(&case), "frame {}", frame);
        }
    }

    /// `ServerSet` as the relay side: the client ends with the two set differences.
    #[test]
    fn server_reconciles(case in case()) {
        let (window, local, remote) = &case;
        let server = ServerSet::new(Caps::START);
        for frame in [4_096, 500_000] {
            let mut session = server.open(1, records(remote)).unwrap();
            let got = exchange(window.clone(), local, frame, |msg| session.message(msg).unwrap());
            prop_assert_eq!(got, differences(&case), "frame {}", frame);
        }
    }
}

fn small_client(window: Range<u64>) -> Client {
    Client::new(of(window), vec![(10, EventId([0xaa; 32]))], 4_096, SET_MAX).unwrap()
}

/// The `NEG-MSG` or `NEG-ERR` of `text`. Neither borrows the frame.
fn relay_text(text: &str) -> RelayMsg<'static> {
    match RelayMsg::parse_neg(text.as_bytes()).unwrap() {
        RelayMsg::NegMsg { sub, payload } => RelayMsg::NegMsg { sub, payload },
        RelayMsg::NegErr { sub, reason, max } => RelayMsg::NegErr { sub, reason, max },
        other => panic!("{other:?}"),
    }
}

#[test]
fn blocked_reads_max() {
    let mut with = small_client(0..100);
    let step = with.on_msg(&relay_text(
        r#"["NEG-ERR","neg-0-100","blocked: too many records",1000000]"#,
    ));
    assert_eq!(
        step,
        Step::Blocked {
            max: Some(1_000_000),
            reason: "blocked: too many records".to_string()
        }
    );
    let mut without = small_client(0..100);
    let step = without.on_msg(&relay_text(
        r#"["NEG-ERR","neg-0-100","blocked: too many records"]"#,
    ));
    assert_eq!(
        step,
        Step::Blocked {
            max: None,
            reason: "blocked: too many records".to_string()
        }
    );
}

/// A `NEG-ERR` that is not `blocked` is no reason to retry smaller: an error, with the relay's reason.
#[test]
fn other_neg_err_is_error() {
    let mut client = small_client(0..100);
    let step = client.on_msg(&relay_text(
        r#"["NEG-ERR","neg-0-100","closed: shutting down",5]"#,
    ));
    assert_eq!(
        step,
        Step::Error(NegError::Closed {
            reason: "closed: shutting down".to_string()
        })
    );
}

/// A NEG-MSG frame of exactly `len` bytes: valid hex, padded with JSON whitespace.
fn frame_of(len: usize) -> Vec<u8> {
    let head = br#"["NEG-MSG","neg-0-100",""#;
    let hex_len = (len - head.len() - 2) / 2 * 2;
    let mut frame = head.to_vec();
    frame.resize(head.len() + hex_len, b'6');
    frame.extend_from_slice(b"\"");
    frame.resize(len - 1, b' ');
    frame.push(b']');
    assert_eq!(frame.len(), len);
    frame
}

#[test]
fn over_limit_closes() {
    // 2 MiB is read; one byte more is refused before any byte is read.
    assert!(matches!(
        RelayMsg::parse_neg(&frame_of(MESSAGE_MAX)),
        Ok(RelayMsg::NegMsg { .. })
    ));
    assert_eq!(
        RelayMsg::parse_neg(&frame_of(MESSAGE_MAX + 1)),
        Err(NegError::TooLarge)
    );

    // A relay that repeats one state, after a cycle of one and of two rounds: the client ends within that cycle.
    let mut rng = StdRng::seed_from_u64(7);
    let local: Vec<(u64, [u8; 32])> = (0..5_000).map(|i| (i % 900, rng.random())).collect();
    let remote: Vec<(u64, [u8; 32])> = (0..5_000).map(|i| (i % 900, rng.random())).collect();
    let local_ids: Vec<(u64, EventId)> = local.iter().map(|(at, id)| (*at, EventId(*id))).collect();
    for cycle in [1, 2] {
        let mut client = Client::new(of(0..1_000), local_ids.clone(), 4_096, SET_MAX).unwrap();
        let mut relay = relay(&remote, 4_096);
        let mut sent = payload(&client.open(None).encode());
        let mut answers = Vec::new();
        for _ in 0..cycle {
            let answer = relay_frame("neg-0-1000", &relay.reconcile(&sent).unwrap());
            match client.on_msg(&answer) {
                Step::Send(msg) => sent = payload(&msg.encode()),
                other => panic!("{other:?}"),
            }
            answers.push(answer);
        }
        assert_eq!(
            client.on_msg(&answers[0]),
            Step::Error(NegError::NoProgress),
            "cycle {cycle}"
        );
        assert_eq!(client.on_msg(&answers[0]), Step::Error(NegError::Ended));
    }

    // A relay that asks one range again with a new wrong fingerprint and 1,000 new ids below it each round: every
    // payload is new, but the client's answer is the same frame, so the second round ends the session.
    let mut client = hostile_client(SET_MAX);
    let mut steps = Vec::new();
    for r in 0..2 {
        steps.push(client.on_msg(&relay_frame("neg-0-1000", &hostile_payload(r, 1_000, 0))));
    }
    assert!(matches!(steps[0], Step::Send(_)), "{:?}", steps[0]);
    assert_eq!(steps[1], Step::Error(NegError::NoProgress));
}

/// The client of the fuzz target `neg_msg`: 64 ids at seconds 0, 7, …, 441 of the window `[0, 1000)`.
fn hostile_client(kept_max: usize) -> Client {
    let local: Vec<(u64, EventId)> = (0u8..64)
        .map(|i| (u64::from(i) * 7, EventId([i; 32])))
        .collect();
    Client::new(of(0..1_000), local, 4_096, kept_max).unwrap()
}

/// A negentropy varint: base 128, most significant group first, the high bit set on every byte but the last.
fn varint(mut n: u64) -> Vec<u8> {
    let mut out = vec![u8::try_from(n & 0x7f).unwrap()];
    n >>= 7;
    while n > 0 {
        out.push(u8::try_from(n & 0x7f).unwrap() | 0x80);
        n >>= 7;
    }
    out.reverse();
    out
}

/// Round `r` of a hostile relay: an id list up to second 0 with `ids` new ids, the same ones for the same `r`, then a
/// fingerprint range that never matches, up to second `top` (0: the open end).
fn hostile_payload(r: u32, ids: u32, top: u64) -> Vec<u8> {
    let mut out = vec![0x61, 1, 0, 2];
    out.extend(varint(u64::from(ids)));
    for i in 0..ids {
        let mut id = [0xee; 32];
        id[..4].copy_from_slice(&r.to_be_bytes());
        id[4..8].copy_from_slice(&i.to_be_bytes());
        out.extend(id);
    }
    // The bound after the first is a delta from it, plus 1; the first was second 0.
    out.extend(varint(if top == 0 { 0 } else { top + 1 }));
    out.extend([0, 1]);
    out.extend([0xf0; 12]);
    out.extend(r.to_be_bytes());
    out
}

// Property: a frame that is cut inside a range ends no comparison: it is an error, at each byte. A frame that ends where a
// range ends is whole, as what lies above its last bound is equal. Source of truth: the layout of a message in the
// negentropy protocol V1 (bound, mode, payload of each range), written by hand; the first two are frames of a relay that
// cut its answer after the bound and after the mode.
#[test]
fn a_frame_cut_inside_a_range_is_no_end() {
    let step = |payload: &[u8]| small_client(0..1_000).on_msg(&relay_frame("neg-0-1000", payload));
    for cut in [&[0x61, 0x00][..], &[0x61, 0x00, 0x00, 0x02]] {
        assert!(
            matches!(step(cut), Step::Error(NegError::Protocol(_))),
            "{cut:02x?}"
        );
    }
    // Up to second 299 with an id prefix of 1 byte: equal. Up to second 499: the list of 2 ids.
    let mut frame = vec![0x61, 0x82, 0x2c, 0x01, 0xbb, 0x00];
    let mut ends = vec![1, frame.len()];
    frame.extend([0x81, 0x49, 0x00, 0x02, 0x02]);
    frame.extend([0xcc; 32]);
    frame.extend([0xdd; 32]);
    ends.push(frame.len());
    for n in 0..=frame.len() {
        match step(&frame[..n]) {
            Step::Done { need, .. } => {
                assert!(ends.contains(&n), "{n} bytes end the comparison");
                assert_eq!(need.len(), if n == frame.len() { 2 } else { 0 });
            }
            Step::Error(NegError::Protocol(_)) => assert!(!ends.contains(&n), "{n} bytes"),
            other => panic!("{n} bytes: {other:?}"),
        }
    }
}

/// A relay that names a new bound each round makes a new client frame each round, so the repeat check never fires.
/// With 20,000 ids kept at most and 1,000 new ids each round, the session ends when `need` passes them, in round 21;
/// without ids, when the rounds pass 64 + (64 local ids + 20,000) / 16 = 1,318, the bound of `Client`. The same 1,000
/// ids in each round are 1,000 ids kept, not 21,000 in round 21: only the rounds end that session.
#[test]
fn endless_relay_is_cut() {
    let run = |ids: u32, same: bool| {
        let mut client = hostile_client(20_000);
        for r in 0..10_000u32 {
            let payload = hostile_payload(if same { 0 } else { r }, ids, 2_000 + u64::from(r));
            match client.on_msg(&relay_frame("neg-0-1000", &payload)) {
                Step::Send(_) => {}
                end => return (r + 1, end),
            }
        }
        panic!("no end after 10,000 rounds");
    };
    let rounds = (1_319, Step::Error(NegError::TooManyRounds));
    assert_eq!(run(1_000, false), (21, Step::Error(NegError::TooManyIds)));
    assert_eq!(run(1_000, true), rounds);
    assert_eq!(run(0, false), rounds);
}

#[test]
fn wrong_sub_and_late_frames_are_errors() {
    let mut client = small_client(0..100);
    assert_eq!(
        client.on_msg(&relay_text(r#"["NEG-MSG","neg-0-99","61"]"#)),
        Step::Error(NegError::UnknownSub)
    );
    let mut client = small_client(0..100);
    assert!(matches!(
        client.on_msg(&relay_text(r#"["NEG-MSG","neg-0-100","61"]"#)),
        Step::Done { .. }
    ));
    assert_eq!(
        client.on_msg(&relay_text(r#"["NEG-MSG","neg-0-100","61"]"#)),
        Step::Error(NegError::Ended)
    );
    let mut client = small_client(0..100);
    assert!(matches!(
        client.on_msg(&relay_text(r#"["NEG-MSG","neg-0-100","6200"]"#)),
        Step::Error(NegError::Protocol(_))
    ));
    assert!(matches!(
        Client::new(of(5..5), Vec::new(), 4_096, SET_MAX),
        Err(NegError::EmptyWindow)
    ));
}

/// An id at 2^64 − 1 cannot enter a NIP-77 set (docs/spec/collect.md#req-walk, rule 10): never in `have`, never
/// counted, also in the widest window.
#[test]
fn last_second_id_left_out() {
    let (a, b) = ([0xaa; 32], [0xbb; 32]);
    let got = reconcile(0..u64::MAX, &[(u64::MAX, a), (5, b)], &[(5, b)], 4_096);
    assert_eq!(got, (vec![], vec![], 1));
}

/// Hand-built relay payloads (protocol 0x61): a bound is the `created_at` + 1 as a varint (0: the open end) and an
/// id prefix length; then the mode: 1 fingerprint, 2 id list.
fn id_list(ids: &[[u8; 32]]) -> Vec<u8> {
    let mut out = vec![2, u8::try_from(ids.len()).unwrap()];
    for id in ids {
        out.extend_from_slice(id);
    }
    out
}

/// A relay that lists one id in two ranges, or one id in two rounds, cannot put a local id into `need` or an id
/// twice into a list.
#[test]
fn lying_relay_lists_stay_disjoint() {
    let (a, b) = ([0xaa; 32], [0xbb; 32]);

    // Before second 5 the relay lists our id `a` (of second 10); from there to the end it lists nothing.
    let mut client = small_client(0..100);
    let mut lie = vec![0x61, 6, 0];
    lie.extend(id_list(&[a]));
    lie.extend([0, 0]);
    lie.extend(id_list(&[]));
    assert_eq!(
        client.on_msg(&relay_frame("neg-0-100", &lie)),
        Step::Done {
            need: vec![],
            have: vec![(EventId(a), 10)],
            remote_ids: 0
        }
    );

    // `b` before second 5 in two rounds; the first round also asks for the rest by a fingerprint that differs.
    let mut client = small_client(0..100);
    let mut first = vec![0x61, 6, 0];
    first.extend(id_list(&[b]));
    first.extend([0, 0, 1]);
    first.extend([0; 16]);
    assert!(matches!(
        client.on_msg(&relay_frame("neg-0-100", &first)),
        Step::Send(_)
    ));
    let mut second = vec![0x61, 6, 0];
    second.extend(id_list(&[b]));
    second.extend([0, 0]);
    second.extend(id_list(&[a]));
    assert_eq!(
        client.on_msg(&relay_frame("neg-0-100", &second)),
        Step::Done {
            need: vec![EventId(b)],
            have: vec![],
            remote_ids: 2
        }
    );
}

#[test]
fn frames_parse_strictly() {
    let msg = |sub: &str, payload: &[u8]| {
        Ok(RelayMsg::NegMsg {
            sub: sub.to_string(),
            payload: payload.to_vec(),
        })
    };
    let err = |max| {
        Ok(RelayMsg::NegErr {
            sub: "s".to_string(),
            reason: "blocked".to_string(),
            max,
        })
    };
    let cases: &[(&[u8], Result<RelayMsg, NegError>)] = &[
        (br#"["NEG-MSG","s","00ff"]"#, msg("s", &[0, 255])),
        (
            b" [ \"NEG-MSG\" ,\n\"s\" ,\t\"00FF\" ]\r\n",
            msg("s", &[0, 255]),
        ),
        (br#"["NEG-MSG","s",""]"#, msg("s", &[])),
        (
            br#"["NEG-MSG","a\u00e9\ud83d\ude00\n\"\\\/","\u0036\u0031"]"#,
            msg("aé😀\n\"\\/", &[0x61]),
        ),
        (
            br#"["NEG-ERR","s","blocked",18446744073709551615]"#,
            err(Some(u64::MAX)),
        ),
        (br#"["NEG-ERR","s","blocked",0]"#, err(Some(0))),
        (br#"["NEG-ERR","s","blocked"]"#, err(None)),
        (br#"["NEG-MSG","s","0"]"#, Err(NegError::BadHex)),
        (br#"["NEG-MSG","s","zz"]"#, Err(NegError::BadHex)),
        (br#"["NEG-MSG","s","61",1]"#, Err(NegError::Malformed)),
        (br#"["NEG-MSG","s",61]"#, Err(NegError::Malformed)),
        (br#"["NEG-MSG","s"]"#, Err(NegError::Malformed)),
        (br#"["NEG-MSG","s","61"] x"#, Err(NegError::Malformed)),
        (br#"["NEG-MSG","s","61"]]"#, Err(NegError::Malformed)),
        (br#"["NEG-ERR","s","blocked",01]"#, Err(NegError::Malformed)),
        (
            br#"["NEG-ERR","s","blocked",1.0]"#,
            Err(NegError::Malformed),
        ),
        (
            br#"["NEG-ERR","s","blocked",1e3]"#,
            Err(NegError::Malformed),
        ),
        (br#"["NEG-ERR","s","blocked",-1]"#, Err(NegError::Malformed)),
        (
            br#"["NEG-ERR","s","blocked",18446744073709551616]"#,
            Err(NegError::Malformed),
        ),
        (
            br#"["NEG-ERR","s","blocked","5"]"#,
            Err(NegError::Malformed),
        ),
        (br#"["NEG-ERR","s","blocked",]"#, Err(NegError::Malformed)),
        (br#"["NEG-MSG","\ud800","61"]"#, Err(NegError::Malformed)),
        (
            br#"["NEG-MSG","\ud800\u0041","61"]"#,
            Err(NegError::Malformed),
        ),
        (br#"["NEG-MSG","\udc00","61"]"#, Err(NegError::Malformed)),
        (br#"["NEG-MSG","\x","61"]"#, Err(NegError::Malformed)),
        (br#"["NEG-MSG","\u00g0","61"]"#, Err(NegError::Malformed)),
        (b"[\"NEG-MSG\",\"a\nb\",\"61\"]", Err(NegError::Malformed)),
        (b"[\"NEG-MSG\",\"\xff\",\"61\"]", Err(NegError::Malformed)),
        (br#"["NEG-MSG","s","61"#, Err(NegError::Malformed)),
        (b"", Err(NegError::Malformed)),
        (b"[", Err(NegError::Malformed)),
        (br#"{"NEG-MSG":"s"}"#, Err(NegError::Malformed)),
    ];
    for (raw, want) in cases {
        assert_eq!(
            &RelayMsg::parse_neg(raw),
            want,
            "{}",
            String::from_utf8_lossy(raw)
        );
    }
    // A frame of another type is no frame of a reconciliation: the codec reads it as what it is, and the client
    // ends on it as on a frame that is not of the NIP-77 shape.
    for raw in [&br#"["EVENT","s","61"]"#[..], br#"["NEG-OPEN","s","61"]"#] {
        let other = RelayMsg::parse_neg(raw).unwrap();
        assert_eq!(Ok(&other), RelayMsg::parse(raw).as_ref());
        assert_eq!(
            small_client(0..100).on_msg(&other),
            Step::Error(NegError::Malformed),
            "{}",
            String::from_utf8_lossy(raw)
        );
    }
}

/// The frames the client writes, as NIP-77 spells them.
#[test]
fn client_frames_encode() {
    let client = Client::new(
        of(1_000..2_000),
        vec![(1_500, EventId([0x11; 32]))],
        4_096,
        SET_MAX,
    )
    .unwrap();
    let open = client.open(None);
    let ClientMsg::NegOpen { payload, .. } = &open else {
        panic!("{open:?}")
    };
    assert_eq!(
        open.encode(),
        format!(
            r#"["NEG-OPEN","neg-1000-2000",{{"since":1000,"until":1999}},"{}"]"#,
            hex(payload)
        )
    );
    assert_eq!(
        client.open(Some(Arc::from([Kind(1), Kind(7)]))).encode(),
        format!(
            r#"["NEG-OPEN","neg-1000-2000",{{"kinds":[1,7],"since":1000,"until":1999}},"{}"]"#,
            hex(payload)
        )
    );
    // Protocol 0x61, one id list up to the open end, of our one id.
    assert_eq!(payload[..5], [0x61, 0, 0, 2, 1]);
    assert_eq!(client.close().encode(), r#"["NEG-CLOSE","neg-1000-2000"]"#);
}

/// `COUNT` (NIP-45) in strict JSON: its `count` once, any other member read past; `kind` names the type of a
/// frame. The `COUNT` the client writes asks the window with both ends included.
#[test]
fn count_parses_strictly() {
    let of = |count: u64, approximate: bool| {
        Ok(RelayMsg::Count {
            sub: "c".to_owned(),
            count,
            approximate,
        })
    };
    let ok = |count: u64| of(count, false);
    type Counted = Result<RelayMsg<'static>, NegError>;
    let cases: &[(&[u8], Counted)] = &[
        (br#"["COUNT","c",{"count":5}]"#, ok(5)),
        (br#" [ "COUNT" , "c" , { "count" : 0 } ] "#, ok(0)),
        (
            br#"["COUNT","c",{"approximate":true,"count":7,"hll":"00ff"}]"#,
            of(7, true),
        ),
        (br#"["COUNT","c",{"count":7,"approximate":false}]"#, ok(7)),
        // `approximate` in any form but `false` is not taken as exact.
        (
            br#"["COUNT","c",{"count":7,"approximate":"no"}]"#,
            of(7, true),
        ),
        (br#"["COUNT","c",{"count":7,"approximate":0}]"#, of(7, true)),
        (
            br#"["COUNT","c",{"approximate":false,"count":7,"approximate":true}]"#,
            of(7, true),
        ),
        (
            br#"["COUNT","c",{"x":{"count":9},"count":18446744073709551615}]"#,
            ok(u64::MAX),
        ),
        (br#"["COUNT","c",{}]"#, Err(NegError::Malformed)),
        (
            br#"["COUNT","c",{"count":1,"count":2}]"#,
            Err(NegError::Malformed),
        ),
        (br#"["COUNT","c",{"count":-1}]"#, Err(NegError::Malformed)),
        (br#"["COUNT","c",{"count":1.5}]"#, Err(NegError::Malformed)),
        (br#"["COUNT","c",{"count":"5"}]"#, Err(NegError::Malformed)),
        (br#"["COUNT","c",{"count":5},1]"#, Err(NegError::Malformed)),
        (br#"["COUNT","c",{"count":5}"#, Err(NegError::Malformed)),
        (br#"["COUNT","c",{"count":5,}]"#, Err(NegError::Malformed)),
        (br#"["EOSE","c",{"count":5}]"#, Err(NegError::Malformed)),
    ];
    for (raw, want) in cases {
        assert_eq!(
            &RelayMsg::parse_neg(raw),
            want,
            "{}",
            String::from_utf8_lossy(raw)
        );
    }
    let large = format!(
        r#"["COUNT","c",{{"count":1,"x":"{}"}}]"#,
        "a".repeat(MESSAGE_MAX)
    );
    assert_eq!(
        RelayMsg::parse_neg(large.as_bytes()),
        Err(NegError::TooLarge)
    );

    assert_eq!(
        RelayMsg::kind(br#" ["NEG-MSG","s","00"]"#).as_deref(),
        Some("NEG-MSG")
    );
    assert_eq!(RelayMsg::kind(br#"["COUNT""#).as_deref(), Some("COUNT"));
    assert_eq!(RelayMsg::kind(br#"{"COUNT":1}"#), None);
    assert_eq!(RelayMsg::kind(b"[5]"), None);

    let mut filter = Filter {
        kinds: None,
        since: Some(10),
        until: Some(19),
        limit: None,
    };
    let count = ClientMsg::Count {
        sub: "h1".to_owned(),
        filter: filter.clone(),
    };
    assert_eq!(count.encode(), r#"["COUNT","h1",{"since":10,"until":19}]"#);
    // The kinds of the history sessions, when they are listed (docs/spec/config.md#filters).
    filter.kinds = Some(Arc::from([Kind(0), Kind(1)]));
    let count = ClientMsg::Count {
        sub: "h1".to_owned(),
        filter,
    };
    assert_eq!(
        count.encode(),
        r#"["COUNT","h1",{"kinds":[0,1],"since":10,"until":19}]"#
    );
}

/// The client frame limit lies in 4,096 B to 500,000 B (docs/spec/collect.md#class), whatever the session passes:
/// below, negentropy refuses to start; above, a frame could pass the strfry frame.
#[test]
fn frame_limit_held_in_bounds() {
    let mut rng = StdRng::seed_from_u64(9);
    // 150,000 ids on each side, none shared: the fewest of the sizes tried that fill a frame of 500,000 B (at
    // 120,000 the largest frame is 77,830 B).
    let local: Vec<(u64, EventId)> = (0..150_000).map(|i| (i, EventId(rng.random()))).collect();
    let remote: Vec<(u64, [u8; 32])> = (0..150_000).map(|i| (i, rng.random())).collect();
    assert!(Client::new(of(0..u64::MAX), local.clone(), 100, SET_MAX).is_ok());

    let mut client = Client::new(of(0..u64::MAX), local, usize::MAX, SET_MAX).unwrap();
    let mut relay = relay(&remote, 500_000);
    let mut sent = payload(&client.open(None).encode());
    let mut largest = 0;
    loop {
        let answer = relay_frame(&sub(&(0..u64::MAX)), &relay.reconcile(&sent).unwrap());
        match client.on_msg(&answer) {
            Step::Send(msg) => sent = payload(&msg.encode()),
            Step::Done { remote_ids, .. } => {
                assert_eq!(remote_ids, 150_000);
                break;
            }
            other => panic!("{other:?}"),
        }
        largest = largest.max(sent.len());
    }
    assert!(largest > 400_000 && largest <= 500_000, "{largest}");
}

// The server side (docs/spec/api.md#archive-relay). Sources of truth: the caps of docs/spec/config.md#constants, row
// "NIP-77 server", written here as numbers; the messages and answers written by hand in the layout of the protocol
// that NIP-77 gives; the sets of the test, by set difference.

fn records(set: &[(u64, [u8; 32])]) -> Vec<(u64, EventId)> {
    set.iter().map(|(at, id)| (*at, EventId(*id))).collect()
}

/// `n` records with made-up ids, three to a second.
fn many(n: u64) -> impl Iterator<Item = (u64, EventId)> {
    (0..n).map(|i| {
        let mut id = [0x5a; 32];
        // An odd factor keeps the ids apart and out of the order of `created_at`.
        id[..8].copy_from_slice(&i.wrapping_mul(0x9e37_79b9_7f4a_7c15).to_be_bytes());
        (i / 3, EventId(id))
    })
}

fn refusal(opened: Result<neg::Session, Refused>) -> Refused {
    opened.err().unwrap()
}

/// A set of 1,000,000 records opens and one of 1,000,001 does not; a connection holds 2 sessions and the instance 16;
/// each refusal names both numbers. A dropped session, a session that ended by an error and a refused one hold no
/// place.
#[test]
fn server_caps() {
    let server = ServerSet::new(Caps::START);
    let refused = refusal(server.open(1, many(1_000_001)));
    assert_eq!(
        refused.to_string(),
        "blocked: 1000001 records, limit 1000000; narrow the filter"
    );
    drop(server.open(1, many(1_000_000)).unwrap());

    // The refusal and the drop above left no place taken, nor do the refusals below.
    let one = || many(1);
    let mut held = vec![
        server.open(1, one()).unwrap(),
        server.open(1, one()).unwrap(),
    ];
    let third = Refused::Connection { count: 3, cap: 2 };
    for _ in 0..2 {
        assert_eq!(refusal(server.open(1, one())), third);
    }
    assert_eq!(
        third.to_string(),
        "rate-limited: 3 sessions on this connection, limit 2"
    );
    // A connection at its cap costs no read of its records.
    let unread = std::iter::from_fn(|| panic!("a record was read"));
    assert_eq!(refusal(server.open(1, unread)), third);

    for conn in 2..=8 {
        held.push(server.open(conn, one()).unwrap());
        held.push(server.open(conn, one()).unwrap());
    }
    assert_eq!(held.len(), 16);
    let full = Refused::Instance { count: 17, cap: 16 };
    assert_eq!(refusal(server.open(9, one())), full);
    assert_eq!(
        full.to_string(),
        "rate-limited: 17 sessions on this relay, limit 16"
    );

    // Dropped: one place on its connection and in the instance, and no more.
    drop(held.remove(0));
    held.insert(0, server.open(1, one()).unwrap());
    assert_eq!(refusal(server.open(1, one())), third);
    assert_eq!(refusal(server.open(9, one())), full);

    // Ended by an error while the relay still holds it: the same.
    assert!(held[0].message(&[]).is_err());
    held.push(server.open(1, one()).unwrap());
    assert_eq!(refusal(server.open(1, one())), third);
    assert_eq!(refusal(server.open(9, one())), full);
    // Its place was freed once: the drop frees no second one.
    drop(held.remove(0));
    assert_eq!(refusal(server.open(1, one())), third);
    assert_eq!(refusal(server.open(9, one())), full);

    // All of them, on other connections.
    drop(held);
    let held: Vec<neg::Session> = (20..36)
        .map(|conn| server.open(conn, one()).unwrap())
        .collect();
    assert_eq!(refusal(server.open(9, one())), full);
    drop(held);
}

/// All sessions share the memory for records. A session may read half of what is free, never above its cap, and then
/// holds what it has; one that needs more than is free is refused with that number, and an end or a refusal gives the
/// memory back.
#[test]
fn server_memory_is_shared() {
    let server = ServerSet::new(Caps {
        records: 10,
        in_memory: 30,
        ..Caps::START
    });
    let open = |conn, n| {
        let mut seat = server.seat(conn).unwrap();
        (seat.room(), seat.open(many(n).collect()))
    };
    let (room, first) = open(1, 10);
    let first = first.unwrap();
    assert_eq!(room, 10, "the cap of a session, below the half of 30");
    let (room, second) = open(2, 10);
    assert_eq!((room, second.is_ok()), (10, true), "the half of 20");
    let _second = second;
    let (room, third) = open(3, 4);
    assert_eq!((room, third.is_ok()), (5, true), "the half of 10");
    let _third = third;
    for _ in 0..2 {
        let (room, fourth) = open(4, 7);
        assert_eq!(room, 3, "the half of 6");
        assert_eq!(refusal(fourth), Refused::Memory { room: 6 });
    }
    drop(first);
    let (room, fourth) = open(4, 8);
    assert_eq!((room, fourth.is_ok()), (8, true), "the half of 16");

    // Half of a small memory is the cap also of a session that is alone, for asking later never helps it.
    let small = ServerSet::new(Caps {
        in_memory: 6,
        ..Caps::START
    });
    let opened = small.open(1, many(4).collect::<Vec<_>>());
    assert_eq!(refusal(opened), Refused::Records { count: 4, cap: 3 });
    assert!(small.open(1, many(3).collect::<Vec<_>>()).is_ok());
    let none = ServerSet::new(Caps {
        in_memory: 0,
        ..Caps::START
    });
    assert_eq!(
        refusal(none.open(1, many(1).collect::<Vec<_>>())),
        Refused::Records { count: 1, cap: 0 }
    );
    assert!(none.open(1, []).is_ok());
}

/// With the 128 MiB that serve has for its sessions by default, two sessions at the cap that read at one moment are both
/// open and a third has no room; so are 16 of 190,000 records, one after another, and of 16 that read at one moment four
/// have that room. With the 850 MB of the text 16 at the cap read at one moment. Source of truth:
/// docs/spec/api.md#sync-memory.
#[test]
fn server_memory_of_the_default_part() {
    let server = ServerSet::new(Caps {
        in_memory: (128 << 20) / RECORD,
        ..Caps::START
    });
    let seat = |conn| {
        let mut seat = server.seat(conn).unwrap();
        (seat.room(), seat)
    };
    let at_one_moment: Vec<_> = (0..16).map(&seat).collect();
    let rooms: Vec<usize> = at_one_moment.iter().map(|(room, _)| *room).collect();
    assert_eq!(rooms.iter().filter(|room| **room >= 190_000).count(), 4);
    assert_eq!(rooms[4], 169_430);
    drop(at_one_moment);
    let two = [seat(1), seat(2)];
    let two = two.map(|(room, seat)| {
        assert_eq!(room, 1_000_000);
        seat.open(many(1_000_000).collect()).unwrap()
    });
    assert_eq!(seat(3).0, 677_721);
    drop(two);
    let held: Vec<_> = (0..16)
        .map(|conn| {
            let (room, seat) = seat(conn);
            assert!(room >= 190_000, "{conn}: {room}");
            seat.open(many(190_000).collect()).unwrap()
        })
        .collect();
    assert_eq!(held.len(), 16);

    let large = ServerSet::new(Caps {
        in_memory: (850_000_000 - (128 << 20)) / RECORD,
        ..Caps::START
    });
    let seats: Vec<_> = (0..16)
        .map(|conn| {
            let mut seat = large.seat(conn).unwrap();
            assert_eq!(seat.room(), 1_000_000, "{conn}");
            seat
        })
        .collect();
    assert_eq!(seats.len(), 16);
}

/// 64 connections that open at once share the 16 places of the instance, and 64 openings on one connection its 2.
#[test]
fn server_caps_hold_between_threads() {
    let server = ServerSet::new(Caps::START);
    for (conns, places) in [(64, 16), (1, 2)] {
        let start = std::sync::Barrier::new(64);
        let held: Vec<neg::Session> = std::thread::scope(|s| {
            let threads: Vec<_> = (0..64)
                .map(|i| {
                    let (server, start) = (&server, &start);
                    s.spawn(move || {
                        start.wait();
                        server.open(i % conns, many(100)).ok()
                    })
                })
                .collect();
            threads
                .into_iter()
                .filter_map(|t| t.join().unwrap())
                .collect()
        });
        assert_eq!(held.len(), places, "{conns} connections");
    }
}

/// The first message of a client that holds nothing: an empty id list up to the open end, which asks for every id.
const ALL: [u8; 5] = [0x61, 0, 0, 2, 0];

/// The answer to `ALL` over a set of `ids`, in the order of `created_at`, then id.
fn listed(ids: &[[u8; 32]]) -> Vec<u8> {
    let mut out = vec![0x61, 0, 0];
    out.extend(id_list(ids));
    out
}

/// The set is sorted by `created_at`, then id, whatever the order of the records; a repeated record is in it once
/// and counts twice; a record at 2^64 − 1 is neither in it nor counted. A message asked again gets the same answer. An
/// empty set answers with an empty list.
#[test]
fn server_set_is_sorted_and_distinct() {
    let of_cap = |records| {
        ServerSet::new(Caps {
            records,
            ..Caps::START
        })
    };
    let server = of_cap(4);
    let (a, b, c) = ([0xaa; 32], [0xbb; 32], [0xcc; 32]);
    let set = [(9, a), (3, c), (u64::MAX, a), (3, b), (9, a)];
    let mut session = server.open(1, records(&set)).unwrap();
    for _ in 0..2 {
        assert_eq!(session.message(&ALL), Ok(listed(&[b, c, a])));
    }
    assert_eq!(
        refusal(of_cap(3).open(1, records(&set))),
        Refused::Records { count: 4, cap: 3 }
    );
    for set in [vec![], vec![(u64::MAX, a)]] {
        let mut session = server.open(1, records(&set)).unwrap();
        assert_eq!(session.message(&ALL), Ok(listed(&[])));
        // What the client named and the server lacks changes nothing: the client reads it from the answer.
        assert_eq!(session.message(&listed(&[b])), Ok(listed(&[])));
    }
}

/// A message of protocol version 2 (0x62), whose layout this side does not know, gets the version it speaks, 0x61, and
/// the session goes on with it. A byte outside 0x60 to 0x6f is no version.
#[test]
fn server_names_its_version() {
    let server = ServerSet::new(Caps::START);
    let mut session = server.open(1, records(&[(5, [0xaa; 32])])).unwrap();
    assert_eq!(session.message(&[0x62, 0xff, 0xff]), Ok(vec![0x61]));
    assert_eq!(session.message(&ALL), Ok(listed(&[[0xaa; 32]])));
    for no_version in [0x5f, 0x70] {
        let mut session = server.open(1, records(&[])).unwrap();
        assert_eq!(
            session.message(&[no_version, 0, 0, 2, 0]),
            Err(NegError::Protocol(
                negentropy::Error::InvalidProtocolVersion
            ))
        );
    }
}

/// A malformed message ends the session with an error in its one call: each later message gets `Ended`, and the place
/// of the session is free. A message cut anywhere but between two ranges is malformed. The size of the set changes
/// nothing: each range also comes after one whose answer fills the frame, where the `negentropy` crate stops reading.
#[test]
fn server_ends_on_malformed() {
    let server = ServerSet::new(Caps {
        per_instance: 1,
        ..Caps::START
    });
    let answer = |set: &[(u64, EventId)], msg: &[u8]| {
        let mut session = server.open(1, set.iter().copied()).unwrap();
        let answer = session.message(msg);
        if answer.is_err() {
            assert_eq!(session.message(&ALL), Err(NegError::Ended), "{msg:02x?}");
            assert!(server.open(1, []).is_ok(), "{msg:02x?}");
        }
        answer
    };
    assert!(answer(&[], &[]).is_err(), "no version");
    assert!(answer(&[], b"6100000200").is_err(), "the hex of a message");

    // Second 200 (a varint of two bytes) with an id prefix of 2 bytes, a fingerprint; second 300 with a whole id as its
    // prefix, skipped; the open end with a list of one id.
    let mut ranges = Vec::new();
    let mut ends = vec![0];
    ranges.extend(varint(201));
    ranges.extend([2, 0xab, 0xcd, 1]);
    ranges.extend([0xf0; 16]);
    ends.push(ranges.len());
    ranges.extend(varint(101));
    ranges.push(32);
    ranges.extend([0xab; 32]);
    ranges.push(0);
    ends.push(ranges.len());
    ranges.extend([0, 0]);
    ranges.extend(id_list(&[[0xcc; 32]]));
    ends.push(ranges.len());

    let mut long_prefix = vec![1, 33];
    long_prefix.extend([0; 34]);
    let bad: &[(&str, &[u8])] = &[
        ("mode 3", &[0, 0, 3]),
        ("mode 99", &[0, 0, 99]),
        ("an id prefix of 33 bytes", &long_prefix),
        ("a number that never ends", &[0xff; 1_000]),
        (
            "a second of 2^64 or more",
            &[
                0x82, 0x80, 0x80, 0x80, 0x80, 0x80, 0x80, 0x80, 0x80, 0, 0, 0,
            ],
        ),
        (
            "a list of 2^63 ids",
            &[
                0, 0, 2, 0x81, 0x80, 0x80, 0x80, 0x80, 0x80, 0x80, 0x80, 0x80, 0,
            ],
        ),
        ("a length of 2^40", &[1, 0xa0, 0x80, 0x80, 0x80, 0x80, 0, 0]),
    ];

    // 15,700 ids of 32 bytes are more than a frame of 500,000 bytes holds.
    let (few, filling) = (
        many(2).collect::<Vec<_>>(),
        many(15_700).collect::<Vec<_>>(),
    );
    assert!(answer(&filling, &ALL).unwrap().len() > 499_000);
    for (set, head) in [(few, &ALL[..1]), (filling, &ALL[..])] {
        let ask = |ranges: &[u8]| answer(&set, &[head, ranges].concat());
        for len in 0..=ranges.len() {
            assert_eq!(
                ask(&ranges[..len]).is_ok(),
                ends.contains(&len),
                "{len} bytes, {} records",
                set.len()
            );
        }
        for (what, range) in bad {
            assert!(ask(range).is_err(), "{what}, {} records", set.len());
        }
    }
}

/// The largest message is 1 MiB, 2 MiB in hex: read and answered whole. One byte more ends the session unread.
#[test]
fn server_reads_the_largest_message() {
    let server = ServerSet::new(Caps::START);
    let held = [[0x01; 32], [0x02; 32]];
    let set = records(&[(5, held[0]), (6, held[1])]);
    // 19 skipped ranges up to second 0, 3 bytes each, then 32,766 ids up to the open end.
    let mut msg = vec![0x61];
    for _ in 0..19 {
        msg.extend([1, 0, 0]);
    }
    msg.extend([0, 0, 2]);
    msg.extend(varint(32_766));
    msg.resize(MESSAGE_MAX / 2, 0xee);
    assert_eq!(msg.len(), 1 + 19 * 3 + 6 + 32_766 * 32);
    // The skipped seconds, then every id of the set.
    let mut answer = vec![0x61, 1, 0, 0, 0, 0];
    answer.extend(id_list(&held));
    let mut session = server.open(1, set).unwrap();
    assert_eq!(session.message(&msg), Ok(answer));

    msg.push(0);
    assert_eq!(session.message(&msg), Err(NegError::TooLarge));
    assert_eq!(session.message(&ALL), Err(NegError::Ended));
}

/// The largest set, 1,000,000 records: a client that holds nothing gets every id in answers of at most 500,000 bytes,
/// and a client that holds all but three gets those three.
#[test]
fn server_answers_the_largest_set() {
    let server = ServerSet::new(Caps::START);
    let set: Vec<(u64, EventId)> = many(1_000_000).collect();
    let lacks = [0, 500_000, 999_999];
    let near: Vec<(u64, EventId)> = set
        .iter()
        .enumerate()
        .filter(|(i, _)| !lacks.contains(i))
        .map(|(_, r)| *r)
        .collect();
    let all: Vec<usize> = (0..set.len()).collect();
    for (local, missing) in [(Vec::new(), &all[..]), (near, &lacks[..])] {
        let mut need: Vec<EventId> = missing.iter().map(|i| set[*i].1).collect();
        need.sort_unstable();
        let mut session = server.open(1, set.iter().copied()).unwrap();
        let mut client = Client::new(of(0..1_000_000), local, 500_000, SET_MAX).unwrap();
        let mut step = Step::Send(client.open(None));
        // The frames stay bytes here: their text is the subject of `server_reconciles`.
        while let Step::Send(
            ClientMsg::NegOpen { payload, .. } | ClientMsg::NegMsg { payload, .. },
        ) = &step
        {
            let payload = session.message(payload).unwrap();
            assert!(payload.len() <= 500_000);
            step = client.on_msg(&RelayMsg::NegMsg {
                sub: client.sub().to_string(),
                payload,
            });
        }
        let end = Step::Done {
            need,
            have: vec![],
            remote_ids: 1_000_000,
        };
        assert!(step == end, "{} ids of the client differ", missing.len());
    }
}

// The NIP-77 session of the actor over real sockets (docs/spec/collect.md#nip77, "Windows"): a replay relay of class
// nip77 behind the tap (`common::tap`), which logs the wire and plays the answers of real relays that the replay
// server does not. Sources of truth: the relay's set (the corpus the test gives), the local set the test builds,
// compared by set difference; the frames of the tap's log, read with string operations of this file.

const HOUR: u64 = 3_600;
/// The start of the windows of the session tests.
const T0: u64 = 1_698_796_800;
/// The bytes of one id in the room of the NIP-77 lists (docs/spec/flow.md#neg-lists).
const ID_BYTES: u64 = 40;
/// The reservation of a NIP-77 session for the answers of its samples: 3 × 20 events of 2,500 B
/// (docs/spec/collect.md#spot-checks).
const SAMPLES_BYTES: u64 = 150_000;

/// `n` events with made-up ids (`salt` first), `created_at` spread evenly over `w`: members of the relay's NIP-77
/// set, which no `REQ` asks, so they need no signature.
fn spread(n: u64, w: Window, salt: u8) -> Vec<Event> {
    let span = u128::from(w.t_to - w.t_from);
    (0..n)
        .map(|i| {
            let mut id = [salt; 32];
            id[..8].copy_from_slice(&i.to_be_bytes());
            let offset = u64::try_from(u128::from(i) * span / u128::from(n)).unwrap();
            Event {
                id: EventId(id),
                pubkey: PubKey([1; 32]),
                created_at: w.t_from + offset,
                kind: Kind(1),
                tags: Vec::new(),
                content: String::new(),
                sig: [0; 64],
            }
        })
        .collect()
}

fn local_of(events: &[Event]) -> Vec<(u64, EventId)> {
    events.iter().map(|e| (e.created_at, e.id)).collect()
}

/// A replay relay of class nip77 with `corpus`, that answers a set above `max_sync` with `NEG-ERR blocked`, behind
/// a tap with `play`; and its actor, with its live session open.
async fn nip77(
    corpus: Vec<Event>,
    max_sync: usize,
    play: Play,
    limits: Limits,
) -> (bigbrotr_replay::Handle, Tap, Run) {
    let (net, tap) = tapped(corpus, max_sync, play).await;
    let mut run = spawn_limits(Some(tap.addr), None, limits);
    assert_eq!(run.open().await.method, Method::Live);
    (net, tap, run)
}

async fn tapped(corpus: Vec<Event>, max_sync: usize, play: Play) -> (bigbrotr_replay::Handle, Tap) {
    let nip77 = Nip77 {
        max_sync,
        ..Nip77::default()
    };
    served(corpus, nip77, play).await
}

/// A replay relay of the class `nip77` with `corpus`, and the tap before it.
async fn served(corpus: Vec<Event>, nip77: Nip77, play: Play) -> (bigbrotr_replay::Handle, Tap) {
    let mut config = config(corpus, 1, Vec::new());
    config.classes = vec![ReplayClass::Nip77(nip77)];
    let net = replay(config).await;
    let tap = Tap::play(net.addr(0), play).await;
    (net, tap)
}

/// The relay, the tap and the actor of a session that shares its rooms with other actors.
struct Beside {
    _net: bigbrotr_replay::Handle,
    tap: Tap,
    run: Run,
}

impl Beside {
    /// The history part of an actor of its own relay with `corpus`, in the process whose history pool and room of the
    /// NIP-77 lists are `rooms`.
    async fn new(
        corpus: Vec<Event>,
        play: Play,
        limits: Limits,
        rooms: &(Pool, ListRoom),
        samples: bool,
    ) -> Self {
        Self::behind(
            tapped(corpus, 1_000_000, play).await,
            limits,
            rooms,
            samples,
        )
    }

    /// `new` for a relay of the test.
    fn behind(
        (_net, tap): (bigbrotr_replay::Handle, Tap),
        limits: Limits,
        rooms: &(Pool, ListRoom),
        samples: bool,
    ) -> Self {
        let run = spawn_rooms(tap.addr, limits, rooms.clone(), samples);
        Self { _net, tap, run }
    }

    /// `NEG-OPEN`s sent so far.
    fn opened(&self) -> usize {
        frames(&self.tap, "NEG-OPEN", true).len()
    }

    /// Its session `SessionId(101)` of `w` starts; it has reported its open.
    async fn start(&mut self, w: Window, local: Option<LocalSet>) {
        self.run
            .actor
            .history(w, Class::Nip77, SessionId(101), local);
        assert_eq!(self.run.open().await.session, SessionId(101));
    }
}

/// The history pool of one process with `bytes`, all of it the credit.
fn history_pool(bytes: u64) -> Pool {
    let pool = Pool::new(POOL_BYTES, bytes, POOL_BYTES);
    pool.credit().set(bytes);
    pool
}

/// Turns of the runtime with the clock held: what can go on without time goes on.
async fn settle() {
    for _ in 0..1_000 {
        turn().await;
    }
}

/// What one NIP-77 session reported.
struct Session {
    /// The ids of each `Need`, one entry per report.
    need: Vec<Vec<EventId>>,
    have: BTreeSet<(EventId, u64)>,
    /// The refusals that the actor reported during the session.
    refused: Vec<Refusal>,
    /// The `Piece` reports, in order: bounds, count, need, have.
    pieces: Vec<(Window, Option<u64>, u64, u64)>,
    end: SessionEnd,
}

/// `Run::until_end`; a `Samples` of the session gets no id, so no sample is asked.
async fn unsampled(run: &mut Run) -> (Vec<Report>, SessionEnd) {
    let mut before = Vec::new();
    loop {
        match run.next().await {
            Report::SessionEnd(e) => return (before, e),
            Report::Samples { reply, .. } => drop(reply),
            other => before.push(other),
        }
    }
}

async fn session(run: &mut Run, id: SessionId) -> Session {
    let open = run.open().await;
    assert_eq!((open.session, open.method), (id, Method::Neg));
    let (before, end) = unsampled(run).await;
    let (mut need, mut have, mut refused) = (Vec::new(), BTreeSet::new(), Vec::new());
    let mut pieces = Vec::new();
    for r in before {
        match r {
            Report::Need { session, ids, .. } => {
                assert_eq!(session, id);
                need.push(ids);
            }
            Report::Have { session, ids, .. } => {
                assert_eq!(session, id);
                for h in ids {
                    assert!(have.insert(h), "{h:?} twice");
                }
            }
            Report::Refused { refusal, .. } => refused.push(refusal),
            Report::Piece {
                session,
                window,
                count,
                need,
                have,
            } => {
                assert_eq!(session, id);
                pieces.push((window, count, need, have));
            }
            other => panic!("want the lists of the session, got {other:?}"),
        }
    }
    assert_eq!((end.session, end.method), (id, Method::Neg));
    // Whatever ended it, and its reports are read: the actor is alone in its room.
    assert_eq!(run.lists().in_use(), 0, "{end:?}");
    if end.status != Status::Ok {
        // All or nothing: a session that did not complete covers nothing.
        assert_eq!(end.window.t_from, end.window.t_to, "{end:?}");
    }
    Session {
        need,
        have,
        refused,
        pieces,
        end,
    }
}

/// The frames of type `kind` on the history connections, from the actor when `out`.
fn frames(tap: &Tap, kind: &str, out: bool) -> Vec<Frame> {
    tap.history()
        .into_iter()
        .filter(|f| f.out == out && f.head().0 == kind)
        .collect()
}

/// Waits, with the clock held, until the tap has logged a frame of type `kind` from the actor: the tap logs a frame a
/// few turns of the runtime after the actor sent it.
async fn logged(tap: &Tap, kind: &str) {
    for _ in 0..1_000 {
        if !frames(tap, kind, true).is_empty() {
            return;
        }
        turn().await;
    }
    panic!("no {kind} on the wire");
}

/// The number after `"key":` in `text`.
fn number(text: &str, key: &str) -> u64 {
    let rest = text.split(&format!(r#""{key}":"#)).nth(1).unwrap();
    let end = rest
        .find(|c: char| !c.is_ascii_digit())
        .unwrap_or(rest.len());
    rest[..end].parse().unwrap()
}

/// The window of a `COUNT` or `NEG-OPEN` of the actor: `since` and `until` are both included.
fn asked(f: &Frame) -> Window {
    Window {
        t_from: number(&f.text, "since"),
        t_to: number(&f.text, "until") + 1,
    }
}

/// The window of the reconciliation of a `NEG-*` frame, from its subscription id `neg-<from>-<to>`.
fn of_sub(f: &Frame) -> Window {
    let mut bounds = f.head().1.strip_prefix("neg-").unwrap().split('-');
    let mut next = || bounds.next().unwrap().parse().unwrap();
    Window {
        t_from: next(),
        t_to: next(),
    }
}

/// The windows that the relay refused with `NEG-ERR`, and the ones it reconciled (`NEG-MSG`), in order.
fn refused_and_reconciled(tap: &Tap) -> (Vec<Window>, Vec<Window>) {
    let refused: Vec<Window> = frames(tap, "NEG-ERR", false).iter().map(of_sub).collect();
    let mut reconciled: Vec<Window> = Vec::new();
    for f in frames(tap, "NEG-MSG", false) {
        let w = of_sub(&f);
        if reconciled.last() != Some(&w) {
            reconciled.push(w);
        }
    }
    (refused, reconciled)
}

/// Each window asked by `NEG-OPEN` is `w` or a half of a window the relay refused before it.
fn assert_halves(tap: &Tap, w: Window) {
    let (refused, _) = refused_and_reconciled(tap);
    for open in frames(tap, "NEG-OPEN", true).iter().map(asked).skip(1) {
        let half = refused.iter().any(|r| {
            let mid = r.t_from + (r.t_to - r.t_from) / 2;
            open == Window {
                t_from: r.t_from,
                t_to: mid,
            } || open
                == Window {
                    t_from: mid,
                    t_to: r.t_to,
                }
        });
        assert!(half || open == w, "{open:?} is no half of a refused window");
    }
}

/// The windows tile `w`.
fn assert_tiles(pieces: &[Window], w: Window) {
    let mut pieces = pieces.to_vec();
    pieces.sort_by_key(|p| p.t_from);
    assert_eq!(
        pieces.first().map(|p| p.t_from),
        Some(w.t_from),
        "{pieces:?}"
    );
    assert_eq!(pieces.last().map(|p| p.t_to), Some(w.t_to), "{pieces:?}");
    for pair in pieces.windows(2) {
        assert_eq!(pair[0].t_to, pair[1].t_from, "{pieces:?}");
    }
}

/// Property: over a real socket the session's `need` is the relay's set in the window minus the local set, `have`
/// the local ids of the window that the relay lacks, with their `created_at`, and `remote_ids` the size of the
/// relay's set there; `messages` and `bytes` are what the relay sent on the history socket, its `COUNT` answer
/// included, and `pages` its `NEG-MSG`s; the local ids outside the window take no part. The live session on its own
/// socket runs through the session: it ends `ok` only at the clean stop, and every permit returns.
/// Source of truth: the corpus of the replay relay and the local set of the test, by set difference; the tap's log.
#[tokio::test(start_paused = true)]
async fn remote_ids() {
    let w = Window {
        t_from: T0,
        t_to: T0 + DAY,
    };
    let around = Window {
        t_from: T0 - DAY,
        t_to: T0 + 2 * DAY,
    };
    let corpus = spread(3_000, around, 1);
    let mut local: Vec<(u64, EventId)> = local_of(&corpus).into_iter().step_by(3).collect();
    local.extend(local_of(&spread(50, w, 2)));
    local.extend(local_of(&spread(20, around, 3)));
    let (_net, tap, mut run) = nip77(corpus.clone(), 1_000_000, Play::pass(), limits()).await;
    run.actor.history(
        w,
        Class::Nip77,
        SessionId(101),
        Some(LocalSet::from(local.clone())),
    );
    let got = session(&mut run, SessionId(101)).await;

    let inside = |at: u64| (w.t_from..w.t_to).contains(&at);
    let remote: BTreeSet<EventId> = corpus
        .iter()
        .filter(|e| inside(e.created_at))
        .map(|e| e.id)
        .collect();
    assert_eq!(remote.len(), 1_000);
    let mine: BTreeMap<EventId, u64> = local
        .iter()
        .filter(|(at, _)| inside(*at))
        .map(|(at, id)| (*id, *at))
        .collect();
    let need: Vec<EventId> = remote
        .iter()
        .filter(|id| !mine.contains_key(id))
        .copied()
        .collect();
    let have: BTreeSet<(EventId, u64)> = mine
        .iter()
        .filter(|(id, _)| !remote.contains(id))
        .map(|(id, at)| (*id, *at))
        .collect();
    assert_eq!(got.need, [need]);
    assert_eq!(got.have, have);
    assert_eq!(
        have.len(),
        50 + local
            .iter()
            .filter(|(at, id)| inside(*at) && id.0[31] == 3)
            .count()
    );
    assert_eq!(got.end.remote_ids, u64::try_from(remote.len()).unwrap());
    assert_eq!((got.end.status, got.end.window), (Status::Ok, w));
    // Every kind is kept, the ephemeral ones too, which history never asks for (docs/spec/collect.md#levels).
    assert_eq!(
        got.end.filter,
        format!(
            r#"{{"since":{},"until":{},"skipped":[[20000,29999]]}}"#,
            w.t_from,
            w.t_to - 1
        )
    );
    let wire: Vec<Frame> = tap.history().into_iter().filter(|f| !f.out).collect();
    assert_eq!(got.end.messages, u64::try_from(wire.len()).unwrap());
    let bytes: usize = wire.iter().map(|f| f.len).sum();
    assert_eq!(got.end.bytes, u64::try_from(bytes).unwrap());
    let rounds = wire.iter().filter(|f| f.head().0 == "NEG-MSG").count();
    assert_eq!(got.end.pages, u64::try_from(rounds).unwrap());
    // One `COUNT` sizes the window, one reconciliation reads it, and its `NEG-CLOSE` ends it.
    logged(&tap, "NEG-CLOSE").await;
    let out: Vec<String> = tap
        .history()
        .iter()
        .filter(|f| f.out)
        .map(|f| f.head().0.to_owned())
        .collect();
    assert_eq!(out.first().map(String::as_str), Some("COUNT"));
    assert_eq!(out.iter().filter(|k| *k == "NEG-OPEN").count(), 1);
    assert_eq!(out.last().map(String::as_str), Some("NEG-CLOSE"));
    assert_eq!(asked(&frames(&tap, "COUNT", true)[0]), w);
    assert_eq!(asked(&frames(&tap, "NEG-OPEN", true)[0]), w);

    let pool = run.pool.clone();
    let rest = run.stop(Stop::Clean).await;
    let live: Vec<&SessionEnd> = rest
        .iter()
        .filter_map(|r| match r {
            Report::SessionEnd(e) if e.method == Method::Live => Some(e),
            _ => None,
        })
        .collect();
    assert_eq!(live.len(), 1);
    assert_eq!(live[0].status, Status::Ok);
    for kind in [PoolKind::Live, PoolKind::History, PoolKind::Message] {
        assert_eq!(pool.in_use(kind), 0, "{kind:?}");
    }
}

/// Property: under a largest set of 30,000 a window of 69,000 events is cut by `COUNT` into 3 pieces of at most
/// 30,000 that tile it, and each is one reconciliation whose `need` is that piece's set; the relay's frames of
/// 500,000 B (1 MB in hex, 15,625 ids) pass the NIP-77 message limit of the history socket, above the limit of a walk.
/// Source of truth: the corpus spread evenly over the window; the `COUNT` answers of the replay relay in the tap's log.
#[tokio::test(start_paused = true)]
async fn window_cut_by_count() {
    let w = Window {
        t_from: T0,
        t_to: T0 + 30 * DAY,
    };
    let mut small = limits();
    small.neg_set_max = 30_000;
    let (_net, tap, mut run) = nip77(spread(69_000, w, 4), 30_000, Play::pass(), small).await;
    run.actor.history(w, Class::Nip77, SessionId(101), None);
    let got = session(&mut run, SessionId(101)).await;

    assert_eq!((got.end.status, got.end.window), (Status::Ok, w));
    assert_eq!(got.end.remote_ids, 69_000);
    let counts: Vec<u64> = frames(&tap, "COUNT", false)
        .iter()
        .map(|f| number(&f.text, "count"))
        .collect();
    assert_eq!(counts.len(), 4, "{counts:?}");
    assert_eq!(counts[0], 69_000);
    assert!(counts[1..].iter().all(|n| *n <= 30_000), "{counts:?}");
    assert_eq!(counts[1..].iter().sum::<u64>(), 69_000);
    let pieces: Vec<Window> = frames(&tap, "NEG-OPEN", true).iter().map(asked).collect();
    assert_eq!(pieces.len(), 3);
    assert_tiles(&pieces, w);
    let counted: Vec<Window> = frames(&tap, "COUNT", true).iter().map(asked).collect();
    assert_eq!(counted[0], w);
    assert_eq!(counted[1..], pieces[..]);
    let sizes: Vec<u64> = got
        .need
        .iter()
        .map(|ids| u64::try_from(ids.len()).unwrap())
        .collect();
    assert_eq!(sizes, counts[1..]);
    assert!(got.have.is_empty());
    // One `Piece` per reconciliation, in the order of the requests, with the `COUNT` of its own window.
    let reported: Vec<(Window, Option<u64>, u64, u64)> = pieces
        .iter()
        .zip(&counts[1..])
        .map(|(w, n)| (*w, Some(*n), *n, 0))
        .collect();
    assert_eq!(got.pieces, reported);
    let largest = frames(&tap, "NEG-MSG", false)
        .iter()
        .map(|f| f.len)
        .max()
        .unwrap();
    assert!(largest > limits().message_max, "{largest}");
}

/// Property: a set above the largest one, 1,000 ids under 300, that no `COUNT` showed is cut as a `NEG-ERR blocked`
/// with no maximum is: each window whose lists pass the 300 halves, and the session covers the whole window. Rows: a
/// relay that answers no `COUNT`; hostile, one whose `COUNT` of each larger set is 250. Source of truth: the corpus
/// spread evenly over 8 days, so 500 ids in each half and 250 in each quarter; the tap's log.
#[tokio::test(start_paused = true)]
async fn set_above_the_largest_is_cut() {
    let w = eight_days();
    let rows: [(Play, &[u64]); 2] = [
        (count_answered(no_count), &[]),
        (count_above(250, None, cut_at_250), &[250; 7]),
    ];
    for (play, answered) in rows {
        let mut small = limits();
        small.neg_set_max = 300;
        let corpus = spread(1_000, w, 42);
        let (_net, tap, mut run) = nip77(corpus.clone(), 1_000_000, play, small).await;
        run.actor.history(w, Class::Nip77, SessionId(101), None);
        let got = session(&mut run, SessionId(101)).await;
        assert_eq!((got.end.status, got.end.window), (Status::Ok, w));
        assert_eq!(got.end.remote_ids, 1_000);
        let need: BTreeSet<EventId> = got.need.iter().flatten().copied().collect();
        assert_eq!(need, corpus.iter().map(|e| e.id).collect());
        let pieces: Vec<Window> = got.pieces.iter().map(|p| p.0).collect();
        assert_tiles(&pieces, w);
        assert!(got.pieces.iter().all(|p| p.2 == 250), "{:?}", got.pieces);
        assert_eq!(counts(&tap), answered);
        // The whole window, each half and each quarter went out, once each.
        let opened: Vec<Window> = frames(&tap, "NEG-OPEN", true).iter().map(asked).collect();
        assert_eq!(opened.len(), 7);
        assert_eq!(opened.iter().collect::<HashSet<_>>().len(), 7);
    }
}

/// The `CLOSED` of a relay that serves no `COUNT`.
fn no_count(sub: &str) -> String {
    format!(r#"["CLOSED","{sub}","error: COUNT is not served"]"#)
}

/// Property (case table): a `COUNT` cuts a window for the lists before its first `NEG-OPEN`, by the ids that the local
/// set does not have: of 1,000 ids none is local, so 300 a list make 4 pieces; of 900 local ones 100 are left, so 100 a
/// list make one piece. Source of truth: the corpus spread evenly over 8 days; the tap's log.
#[tokio::test(start_paused = true)]
async fn new_ids_cut_by_count() {
    let w = eight_days();
    let corpus = spread(1_000, w, 44);
    let known: Vec<(u64, EventId)> = local_of(&corpus)
        .into_iter()
        .enumerate()
        .filter_map(|(i, id)| (i % 10 != 0).then_some(id))
        .collect();
    for (local, kept, want) in [(Vec::new(), 300, 4), (known, 100, 1)] {
        let mut small = limits();
        small.neg_kept_max = kept;
        let (_net, tap, mut run) = nip77(corpus.clone(), 1_000_000, Play::pass(), small).await;
        let need = 1_000 - local.len();
        run.actor
            .history(w, Class::Nip77, SessionId(101), Some(LocalSet::from(local)));
        let got = session(&mut run, SessionId(101)).await;
        assert_eq!((got.end.status, got.end.window), (Status::Ok, w));
        assert_eq!(got.need.iter().map(Vec::len).sum::<usize>(), need);
        let opened: Vec<Window> = frames(&tap, "NEG-OPEN", true).iter().map(asked).collect();
        assert_eq!(opened.len(), want);
        assert_tiles(&opened, w);
        assert_eq!(counts(&tap)[0], 1_000);
    }
}

/// Property (case table): a window of 1 h, which no cut makes shorter, whose 500 ids pass the 100 that a
/// reconciliation keeps at first goes out once more with all the room it can get. When that holds a set of 1,000, the
/// session covers its window; when it holds 300, the session ends `refused_size`, covers nothing and asks the hour no
/// third time. Source of truth: the corpus; the tap's log.
#[tokio::test(start_paused = true)]
async fn hour_above_the_lists_gets_all_the_room() {
    let w = Window {
        t_from: T0,
        t_to: T0 + HOUR,
    };
    for (largest, status, need) in [(1_000, Status::Ok, 500), (300, Status::RefusedSize, 0)] {
        let mut small = limits();
        small.neg_kept_max = 100;
        small.neg_set_max = largest;
        let (_net, tap, mut run) = nip77(spread(500, w, 43), 1_000_000, Play::pass(), small).await;
        run.actor.history(w, Class::Nip77, SessionId(101), None);
        let got = session(&mut run, SessionId(101)).await;
        assert_eq!(got.end.status, status);
        assert_eq!(got.need.iter().map(Vec::len).sum::<usize>(), need);
        assert_eq!(frames(&tap, "NEG-OPEN", true).len(), 2);
    }
}

/// Property: of 6 sessions at once whose need lists are 90 ids each, only as many reconcile as the room of the lists
/// holds, 250 ids at 100 a reconciliation: 2. The room of a list stays taken until collect reads it, so the third
/// session goes on when the reports of one before it are read, and so each in the order they came; each covers its
/// window in the end, and all the room comes back. Source of truth: the `NEG-OPEN`s in the logs of the 6 taps, and the
/// corpus of each relay.
#[tokio::test(start_paused = true)]
async fn more_sessions_than_the_room() {
    let w = Window {
        t_from: T0,
        t_to: T0 + DAY,
    };
    let mut small = limits();
    small.neg_kept_max = 100;
    let rooms = (history_pool(POOL_BYTES), ListRoom::new(250 * ID_BYTES));
    let mut all = Vec::new();
    for salt in 50..56 {
        let mut one = Beside::new(spread(90, w, salt), Play::pass(), small, &rooms, false).await;
        one.start(w, None).await;
        all.push(one);
        settle().await;
    }
    for read in 0..6 {
        let opened: Vec<usize> = all.iter().map(Beside::opened).collect();
        let want: Vec<usize> = (0..6).map(|i| usize::from(i < read + 2)).collect();
        assert_eq!(opened, want, "the lists of {read} sessions are read");
        assert!(rooms.1.in_use() <= rooms.1.ids());
        let (reports, end) = all[read].run.until_end().await;
        assert_eq!((end.status, end.window), (Status::Ok, w));
        let need = reports.iter().find_map(|r| match r {
            Report::Need { ids, .. } => Some(ids.len()),
            _ => None,
        });
        assert_eq!(need, Some(90));
        drop(reports);
        settle().await;
    }
    assert_eq!(rooms.1.in_use(), 0);
    assert_eq!(rooms.0.in_use(PoolKind::History), 0);
}

/// Property: a room that gets smaller while a session waits for it bounds the lists of that session too: it keeps no more
/// ids than the room that it got, so an hour with 500 ids beside a room of 300 ends `refused_size`, and no id is in RAM
/// that the room does not count. Source of truth: docs/spec/flow.md#neg-lists, rules 1 and 4; the counts by hand.
#[tokio::test(start_paused = true)]
async fn a_smaller_room_bounds_the_lists() {
    let hour = Window {
        t_from: T0,
        t_to: T0 + HOUR,
    };
    let mut small = limits();
    (small.neg_kept_max, small.neg_set_max) = (1_000, 1_000);
    let rooms = (history_pool(POOL_BYTES), ListRoom::new(1_000 * ID_BYTES));
    let mut first = Beside::new(spread(90, hour, 60), Play::pass(), small, &rooms, false).await;
    first.start(hour, None).await;
    settle().await;
    assert_eq!(rooms.1.in_use(), 90, "collect has not read its list");
    let mut behind = Beside::new(spread(500, hour, 61), Play::pass(), small, &rooms, false).await;
    behind.start(hour, None).await;
    settle().await;
    assert_eq!(behind.opened(), 0);
    rooms.1.resize(300 * ID_BYTES * 8);
    drop(first.run.until_end().await);
    let (reports, end) = behind.run.until_end().await;
    let ids: usize = reports
        .iter()
        .map(|r| match r {
            Report::Need { ids, .. } => ids.len(),
            _ => 0,
        })
        .sum();
    assert_eq!((ids, end.status), (0, Status::RefusedSize));
    drop(reports);
    assert_eq!(rooms.1.in_use(), 0);
}

/// Property: a request of the whole pool beside the reservation of the samples, which no pool of that size can hold, ends
/// the session `no_credit`; it does not ask for ever. Source of truth: docs/spec/flow.md#permits, item 3.
#[tokio::test(start_paused = true)]
async fn a_pool_below_one_answer_and_the_samples_ends() {
    let w = Window {
        t_from: T0,
        t_to: T0 + DAY,
    };
    let rooms = (history_pool(1 << 20), ListRoom::new(POOL_BYTES));
    let mut one = Beside::new(spread(90, w, 62), Play::pass(), limits(), &rooms, true).await;
    one.start(w, None).await;
    let (_, end) = one.run.until_end().await;
    assert_eq!(end.status, Status::NoCredit);
}

/// Property: a relay that lost its events: the have ids count in the room of the lists beside the need ids, so 1,000
/// local ids that the relay does not have cut a window whose `COUNT` of 100 fits the room of 300. The session names all
/// of them and the 50 new ids, and covers its window. Source of truth: the two sets, 1,000 ids spread evenly over the
/// window, so its quarters are the first pieces with lists that fit; the tap's log.
#[tokio::test(start_paused = true)]
async fn have_ids_count_in_the_room() {
    let w = eight_days();
    let mut small = limits();
    small.neg_kept_max = 300;
    let (lost, there) = (spread(1_000, w, 90), spread(100, w, 91));
    let (_net, tap, mut run) = nip77(there.clone(), 1_000_000, Play::pass(), small).await;
    let mut local = local_of(&lost);
    local.extend(local_of(&there[..50]));
    run.actor
        .history(w, Class::Nip77, SessionId(101), Some(LocalSet::from(local)));
    let got = session(&mut run, SessionId(101)).await;
    assert_eq!((got.end.status, got.end.window), (Status::Ok, w));
    assert_eq!(got.end.remote_ids, 100);
    let have: BTreeSet<EventId> = got.have.iter().map(|h| h.0).collect();
    assert_eq!(have, lost.iter().map(|e| e.id).collect());
    let need: BTreeSet<EventId> = got.need.iter().flatten().copied().collect();
    assert_eq!(need, there[50..].iter().map(|e| e.id).collect());
    // The window, its halves, its quarters.
    assert_eq!(frames(&tap, "NEG-OPEN", true).len(), 1 + 2 + 4);
}

/// Frames that answer no request: a `NOTICE` that refuses nothing, a challenge, and late frames of closed requests.
const LATE: [&str; 5] = [
    r#"["NOTICE","we keep this socket warm"]"#,
    r#"["AUTH","a challenge"]"#,
    r#"["NEG-MSG","old","6100"]"#,
    r#"["CLOSED","old","error: closed late"]"#,
    r#"["EVENT","old",{}]"#,
];
/// The time in which all of `LATE` come.
const ALL_LATE: Duration = Duration::from_secs(6);

/// A relay that answers a `COUNT` with 80 and sends one frame of `LATE` a second after it.
fn count_then_late() -> Play {
    Play {
        up: Box::new(|text| {
            if !text.starts_with(r#"["COUNT""#) {
                return Up::Pass(text.to_owned());
            }
            let sub = text.split('"').nth(3).unwrap();
            let count = format!(r#"["COUNT","{sub}",{{"count":80}}]"#);
            let late = (1..).zip(LATE).map(|(s, f)| (s, f.to_owned()));
            let all = std::iter::once((0, count)).chain(late);
            Up::Later(all.map(|(s, f)| (Duration::from_secs(s), f)).collect())
        }),
        ..Play::pass()
    }
}

/// A process whose room of the lists holds one reconciliation of 100 ids, and the actor that has it: its session is at
/// its end, and nobody reads its need list of 90 ids. Then a second session, on a relay with 80 ids and `play`, that
/// waits for the room on its open socket.
async fn waits_for_the_room(
    w: Window,
    play: Play,
    samples: bool,
) -> ((Pool, ListRoom), Beside, Beside) {
    let mut small = limits();
    small.neg_kept_max = 100;
    let rooms = (history_pool(POOL_BYTES), ListRoom::new(100 * ID_BYTES));
    let mut first = Beside::new(spread(90, w, 57), Play::pass(), small, &rooms, false).await;
    first.start(w, None).await;
    logged(&first.tap, "NEG-CLOSE").await;
    let mut second = Beside::new(spread(80, w, 58), play, small, &rooms, samples).await;
    second.start(w, None).await;
    settle().await;
    assert_eq!(counts(&second.tap), [80]);
    assert_eq!(second.opened(), 0);
    // While it waits it holds no history permit, also not that of its samples.
    assert_eq!(rooms.0.in_use(PoolKind::History), 0);
    (rooms, first, second)
}

/// Property: the relay closes the history socket of a session that waits for the room of its lists: the session keeps
/// its place, dials once more when its turn comes, and covers its window. Source of truth: the connections in the tap's
/// log.
#[tokio::test(start_paused = true)]
async fn relay_closes_while_the_session_waits() {
    let w = eight_days();
    let (rooms, mut first, mut second) = waits_for_the_room(w, Play::pass(), false).await;
    second.tap.reset.notify_waiters();
    settle().await;
    assert_eq!(second.opened(), 0);
    assert_eq!(first.run.until_end().await.1.status, Status::Ok);
    let (_, end) = second.run.until_end().await;
    assert_eq!((end.status, end.window), (Status::Ok, w));
    let conns = |kind| -> Vec<usize> {
        let sent = frames(&second.tap, kind, true);
        sent.iter().map(|f| f.conn).collect()
    };
    assert_eq!((conns("COUNT"), conns("NEG-OPEN")), (vec![0], vec![1]));
    assert_eq!(rooms.1.in_use(), 0);
}

/// Hostile: the relay closes the history socket of a session that waits for the room of its lists, and no place of its
/// address is free for the one more dial, which has the room in hand: the dial ends at the silence limit, the session
/// `interrupted`, and the room goes to the others. Source of truth: the clock; the places that the test holds; the
/// room's own count.
#[tokio::test(start_paused = true)]
async fn dial_with_the_room_in_hand_ends() {
    let w = eight_days();
    let (rooms, mut first, mut second) = waits_for_the_room(w, Play::pass(), false).await;
    second.tap.reset.notify_waiters();
    settle().await;
    let place = |_| second.run.table.socket(second.tap.addr.ip(), Use::Other);
    let places: Vec<_> = (0..OTHER_SOCKETS).map_while(place).collect();
    assert_eq!(places.len(), OTHER_SOCKETS);
    let from_ms = second.run.clock.unix_ms();
    assert_eq!(first.run.until_end().await.1.status, Status::Ok);
    settle().await;
    assert_eq!(rooms.1.in_use(), 100);
    let end = tokio::time::timeout(Duration::from_secs(DAY), second.run.until_end()).await;
    let end = end.expect("the dial holds the room with no end").1;
    assert_eq!(end.status, Status::Interrupted);
    assert!(end.window.is_empty());
    let silent_ms = i64::from(limits().silent_s) * 1_000;
    let waited_ms = end.ended_ms - from_ms;
    assert!(
        (silent_ms..silent_ms + 1_000).contains(&waited_ms),
        "{waited_ms}"
    );
    assert_eq!(second.opened(), 0);
    assert_eq!(rooms.1.in_use(), 0);
}

/// Property: a session that waits for the room of its lists holds no byte of the history pool after a frame that its
/// relay sends meanwhile, whatever the frame. So two that wait both cover their windows with a credit for one answer and
/// one reservation of samples: if each kept a reservation, the one that gets the room would wait for the bytes of the
/// other for ever. After the wait each has its reservation again and asks its samples. Race: the frames come between the `COUNT` of a session and its room. Source of truth: the pool, read
/// after each frame; the taps' logs.
#[tokio::test(start_paused = true)]
async fn frame_in_the_wait_for_the_room_holds_no_byte() {
    let w = eight_days();
    let (rooms, mut first, second) = waits_for_the_room(w, count_then_late(), true).await;
    let mut small = limits();
    small.neg_kept_max = 100;
    let relay = spread(80, w, 59);
    let mut third = Beside::new(relay, count_then_late(), small, &rooms, true).await;
    third.start(w, None).await;
    for _ in 0..ALL_LATE.as_secs() {
        tokio::time::sleep(Duration::from_secs(1)).await;
        settle().await;
        let last = second.tap.history().pop().unwrap().text;
        assert_eq!(rooms.0.in_use(PoolKind::History), 0, "{last}");
    }
    let answer = u64::try_from(small.neg_message_max).unwrap();
    rooms.0.credit().set(answer + 200_000);
    for one in [&second, &third] {
        let came = one.tap.history();
        let came = came.iter().filter(|f| LATE.contains(&f.text.as_str()));
        assert_eq!((came.count(), one.opened()), (LATE.len(), 0));
    }
    assert_eq!(first.run.until_end().await.1.status, Status::Ok);
    // The lists of a session drop with its reports, so the other gets the room.
    let end = async |mut one: Beside| {
        let mut sampled = false;
        loop {
            match one.run.next().await {
                Report::SessionEnd(e) => return (e, sampled),
                Report::Samples { .. } => sampled = true,
                _ => {}
            }
        }
    };
    let both = async { tokio::join!(end(second), end(third)) };
    let ends = tokio::time::timeout(Duration::from_secs(DAY), both).await;
    let ends = ends.expect("the sessions wait for each other");
    for (end, sampled) in [ends.0, ends.1] {
        assert_eq!((end.status, end.window), (Status::Ok, w));
        assert!(sampled, "the reservation of the samples is lost");
    }
    assert_eq!(rooms.0.in_use(PoolKind::History), 0);
    assert_eq!(rooms.1.in_use(), 0);
}

/// Property (case table): the room of its lists comes to a session while others hold the whole history pool, and a frame
/// of its relay has waited for its bytes since before. The session keeps its room and waits for the pool: it covers its
/// window when the bytes come back, and ends at that instant `interrupted` at a stop and `no_credit` at credit 0, with
/// no `NEG-OPEN`. Its room goes back each time. Source of truth: the clock, the permit and the credit that the test
/// holds; the room's own count; the tap's log.
#[tokio::test(start_paused = true)]
async fn room_comes_while_the_pool_is_empty() {
    let w = eight_days();
    for status in [Status::Ok, Status::Interrupted, Status::NoCredit] {
        let (rooms, mut first, mut second) = waits_for_the_room(w, count_then_late(), true).await;
        let others = rooms.0.try_take(PoolKind::History, POOL_BYTES).unwrap();
        tokio::time::sleep(ALL_LATE).await;
        assert_eq!(first.run.until_end().await.1.status, Status::Ok);
        settle().await;
        assert_eq!((rooms.1.in_use(), second.opened()), (100, 0));
        let from_ms = second.run.clock.unix_ms();
        let end = match status {
            Status::Interrupted => {
                let rest = second.run.stop(Stop::Clean).await;
                match rest.into_iter().next() {
                    Some(Report::SessionEnd(e)) => e,
                    other => panic!("want the end of the session, got {other:?}"),
                }
            }
            Status::NoCredit => {
                rooms.0.credit().set(0);
                second.run.until_end().await.1
            }
            _ => {
                drop(others);
                unsampled(&mut second.run).await.1
            }
        };
        assert_eq!(end.status, status);
        if status == Status::Ok {
            assert_eq!(end.window, w);
        } else {
            assert!(end.window.is_empty());
            assert_eq!(end.ended_ms, from_ms);
            assert!(frames(&second.tap, "NEG-OPEN", true).is_empty());
        }
        assert_eq!(rooms.1.in_use(), 0);
    }
}

/// Property (case table): a session that waits for the room of its lists ends at a clean stop at that instant,
/// `interrupted`, and at credit 0 within a second, `no_credit`, also after frames that its relay sent in the wait; it
/// asks nothing more, and its place goes. Source of truth: the clock and the credit that the test sets; the tap's log;
/// the room's own count once the first session's list is read.
#[tokio::test(start_paused = true)]
async fn wait_for_the_room_ends() {
    let w = eight_days();
    for (stop, late) in [(true, false), (false, false), (true, true), (false, true)] {
        let play = if late {
            count_then_late()
        } else {
            Play::pass()
        };
        let (rooms, mut first, mut second) = waits_for_the_room(w, play, true).await;
        if late {
            tokio::time::sleep(ALL_LATE).await;
        }
        let from_ms = second.run.clock.unix_ms();
        let end = if stop {
            let rest = second.run.stop(Stop::Clean).await;
            match rest.into_iter().next() {
                Some(Report::SessionEnd(e)) => e,
                other => panic!("want the end of the session, got {other:?}"),
            }
        } else {
            rooms.0.credit().set(0);
            second.run.until_end().await.1
        };
        let (status, most_ms) = if stop {
            (Status::Interrupted, 0)
        } else {
            (Status::NoCredit, 1_000)
        };
        assert_eq!(end.status, status);
        assert!(end.window.is_empty());
        assert!(end.ended_ms - from_ms <= most_ms, "{status:?}");
        assert!(frames(&second.tap, "NEG-OPEN", true).is_empty());
        first.run.until_end().await;
        assert_eq!(rooms.1.in_use(), 0);
        assert_eq!(rooms.0.in_use(PoolKind::History), 0);
    }
}

/// A relay whose `COUNT` of 80 comes after 5 s.
fn late_count() -> Play {
    Play {
        up: Box::new(|text| {
            if !text.starts_with(r#"["COUNT""#) {
                return Up::Pass(text.to_owned());
            }
            let sub = text.split('"').nth(3).unwrap();
            let answer = format!(r#"["COUNT","{sub}",{{"count":80}}]"#);
            Up::Later(vec![(Duration::from_secs(5), answer)])
        }),
        ..Play::pass()
    }
}

/// Race: collect holds the relay (`Handle::hold_history`) between the `COUNT` of a session and its `NEG-OPEN`: the
/// session waits out the hold with no room of the lists, so no other session waits for it; after the hold it covers its
/// window. Source of truth: the room's own count; the tap, which answers the `COUNT` 5 s late.
#[tokio::test(start_paused = true)]
async fn held_relay_has_no_room() {
    let w = eight_days();
    let rooms = (history_pool(POOL_BYTES), ListRoom::new(POOL_BYTES));
    let mut one = Beside::new(spread(80, w, 63), late_count(), limits(), &rooms, false).await;
    one.start(w, None).await;
    logged(&one.tap, "COUNT").await;
    one.run.actor.hold_history(true);
    tokio::time::sleep(Duration::from_secs(60)).await;
    settle().await;
    assert_eq!((counts(&one.tap), one.opened()), (vec![80], 0));
    assert_eq!(rooms.1.in_use(), 0);
    one.run.actor.hold_history(false);
    let (_, end) = one.run.until_end().await;
    assert_eq!((end.status, end.window), (Status::Ok, w));
}

/// Property: a session whose host is at its request ceiling waits for the host before it takes the room of its lists, so
/// a session of another host gets the only room, covers its window and ends while the first still waits; that one goes
/// on when its host has a place. It counts as one that waits for its host meanwhile (`Status::host_wait`). Race: the
/// ceiling fills between the `COUNT` of the session and its `NEG-OPEN`. Source of truth: the room's own count; the
/// clock, held below the minute of the ceiling; the taps' logs.
#[tokio::test(start_paused = true)]
async fn full_host_has_no_room() {
    let w = eight_days();
    let mut small = limits();
    small.neg_kept_max = 100;
    let rooms = (history_pool(POOL_BYTES), ListRoom::new(100 * ID_BYTES));
    let play = late_count();
    let mut crowded = Beside::new(spread(80, w, 64), play, small, &rooms, false).await;
    crowded.start(w, None).await;
    logged(&crowded.tap, "COUNT").await;
    let run = &crowded.run;
    while run.table.try_request(&run.url).is_ok() {}
    let full_ms = run.clock.unix_ms();
    tokio::time::sleep(Duration::from_secs(10)).await;
    settle().await;
    assert_eq!((counts(&crowded.tap), crowded.opened()), (vec![80], 0));
    assert_eq!(rooms.1.in_use(), 0);
    assert!(crowded.run.actor.status().host_wait);

    let mut other = Beside::new(spread(90, w, 65), Play::pass(), small, &rooms, false).await;
    other.start(w, None).await;
    let (_, end) = other.run.until_end().await;
    assert_eq!((end.status, end.window), (Status::Ok, w));
    assert_eq!(crowded.opened(), 0);

    let (_, end) = crowded.run.until_end().await;
    assert_eq!((end.status, end.window), (Status::Ok, w));
    assert!(
        end.ended_ms - full_ms >= 55_000,
        "{}",
        end.ended_ms - full_ms
    );
    assert_eq!(rooms.1.in_use(), 0);
}

/// Hostile: a relay that answers each round after 25 s and never ends, with a new bound each time, has the whole room of
/// the lists. Its reconciliation is cut once the relay took 10 min for its answers, so the session that waits behind it
/// has its turn then and covers its window. The endless one ends `refused_size` at 1 h, covering nothing. Source of
/// truth: the clock of the test; the windows of the `NEG-OPEN`s in the tap's log.
#[tokio::test(start_paused = true)]
async fn endless_relay_gives_the_room_back() {
    let w = Window {
        t_from: T0,
        t_to: T0 + 2 * HOUR,
    };
    let round = AtomicU64::new(0);
    let play = Play {
        up: Box::new(move |text| {
            if !text.starts_with(r#"["NEG-OPEN""#) && !text.starts_with(r#"["NEG-MSG""#) {
                return Up::Pass(text.to_owned());
            }
            let sub = text.split('"').nth(3).unwrap();
            let r = round.fetch_add(1, Ordering::SeqCst);
            let payload = hostile_payload(u32::try_from(r).unwrap(), 0, 2_000 + r);
            let answer = format!(r#"["NEG-MSG","{sub}","{}"]"#, hex(&payload));
            Up::Later(vec![(Duration::from_secs(25), answer)])
        }),
        ..Play::pass()
    };
    let mut small = limits();
    small.neg_kept_max = 100;
    let rooms = (history_pool(POOL_BYTES), ListRoom::new(100 * ID_BYTES));
    let mut endless = Beside::new(spread(10, w, 59), play, small, &rooms, false).await;
    endless.start(w, None).await;
    logged(&endless.tap, "NEG-OPEN").await;
    let mut honest = Beside::new(spread(80, w, 60), Play::pass(), small, &rooms, false).await;
    honest.start(w, None).await;
    let (_, end) = honest.run.until_end().await;
    assert_eq!((end.status, end.window), (Status::Ok, w));
    // 25 answers of 25 s are the first above 10 min.
    let waited_ms = end.ended_ms - end.started_ms;
    assert!((600_000..630_000).contains(&waited_ms), "{waited_ms}");
    let (reports, end) = endless.run.until_end().await;
    assert_eq!(end.status, Status::RefusedSize);
    assert!(end.window.is_empty() && reports.is_empty());
    let newer = Window {
        t_from: T0 + HOUR,
        ..w
    };
    let opened: Vec<Window> = frames(&endless.tap, "NEG-OPEN", true)
        .iter()
        .map(asked)
        .collect();
    assert_eq!(opened, [w, newer]);
    assert_eq!(rooms.1.in_use(), 0);
}

/// Property: two sessions at once whose reservations for samples leave no room for the largest answer in the history
/// pool both end `ok`: the one that waits for the permit of an answer holds none of the pool meanwhile. Race: both
/// have their samples reserved before either asks for its answer. Source of truth: the pool, 2 MiB of an answer and
/// 200,000 B, less than two reservations of 150,000 B beside it.
#[tokio::test(start_paused = true)]
async fn two_sessions_in_a_small_pool() {
    let w = eight_days();
    let answer = u64::try_from(limits().neg_message_max).unwrap();
    let rooms = (history_pool(answer + 200_000), ListRoom::new(POOL_BYTES));
    let session = |salt| {
        let rooms = &rooms;
        async move {
            let mut one =
                Beside::new(spread(80, w, salt), Play::pass(), limits(), rooms, true).await;
            one.start(w, None).await;
            unsampled(&mut one.run).await.1
        }
    };
    let (first, second) = tokio::join!(session(61), session(62));
    for end in [first, second] {
        assert_eq!((end.status, end.window), (Status::Ok, w));
    }
    assert_eq!(rooms.0.in_use(PoolKind::History), 0);
}

/// Property: ten sessions that start at once, each with a set of many rounds, all cover their windows, though the
/// history pool has room for two answers and the lists for five reconciliations: a session holds no frame that it read
/// while it waits for the permit of the next answer. Else two that each have a frame above half of the largest answer
/// wait for each other, and no session of more than one round ends (the measure of #2270 with 64 relays). Race: the
/// frames of the first two come while both hold the permit of an answer. Source of truth: the corpus of each relay,
/// 2,000 ids in frames of at most 500; the pool, read by the taps at each frame of a relay; the ids of each list.
#[tokio::test(start_paused = true)]
async fn ten_sessions_start_at_once() {
    let w = eight_days();
    let mut small = limits();
    // A frame of 500 ids is 32,000 bytes of hex: more than half of the largest answer.
    small.neg_message_max = 40_000;
    small.neg_kept_max = 2_500;
    let answer = u64::try_from(small.neg_message_max).unwrap();
    let rooms = (
        history_pool(2 * answer),
        ListRoom::new(5 * 2_500 * ID_BYTES),
    );
    let nip77 = Nip77 {
        frame_max: 16_000,
        ..Nip77::default()
    };
    let mut all = Vec::new();
    for salt in 70..80 {
        let corpus = spread(2_000, w, salt);
        let relay = served(corpus, nip77, Play::pass()).await;
        all.push(Beside::behind(relay, small, &rooms, false));
    }
    let ends = all.iter_mut().map(|one| async move {
        one.start(w, None).await;
        let (reports, end) = one.run.until_end().await;
        let need = reports.iter().map(|r| match r {
            Report::Need { ids, .. } => ids.len(),
            _ => 0,
        });
        (end.status, end.window, need.sum::<usize>())
    });
    for end in futures_util::future::join_all(ends).await {
        assert_eq!(end, (Status::Ok, w, 2_000));
    }
    for one in &all {
        let rounds = frames(&one.tap, "NEG-MSG", false).len();
        assert!(rounds >= 4, "{rounds}");
    }
    assert_eq!(rooms.1.in_use(), 0);
    assert_eq!(rooms.0.in_use(PoolKind::History), 0);
}

/// One row of `blocked_halves_to_one_hour`: 1,000 events over 8 days, a relay that blocks a set above `max_sync`,
/// and the tap's `play`. The lists have room for the largest set, so only the relay's answers cut a window. The
/// session's report and the tap.
async fn blocked_row(events: Window, max_sync: usize, play: Play) -> (Session, Tap) {
    let mut wide = limits();
    wide.neg_kept_max = wide.neg_set_max;
    let (_net, tap, mut run) = nip77(spread(1_000, events, 5), max_sync, play, wide).await;
    run.actor
        .history(eight_days(), Class::Nip77, SessionId(101), None);
    let got = session(&mut run, SessionId(101)).await;
    (got, tap)
}

fn eight_days() -> Window {
    Window {
        t_from: T0,
        t_to: T0 + 8 * DAY,
    }
}

/// The tap appends `max` to each `NEG-ERR blocked` of the relay, as the 4th element of NIP-77.
fn with_max(max: u64) -> Play {
    Play {
        down: Box::new(move |text| {
            Some(
                if text.starts_with(r#"["NEG-ERR""#) && text.contains(r#","blocked"#) {
                    format!("{},{max}]", &text[..text.len() - 1])
                } else {
                    text.to_owned()
                },
            )
        }),
        ..Play::pass()
    }
}

/// The tap answers each `NEG-OPEN` with `since` before `before` itself with `NEG-ERR blocked: too old`, and `max`
/// as its 4th element when given.
fn too_old(before: u64, max: Option<u64>) -> Play {
    Play {
        up: Box::new(move |text| {
            if !text.starts_with(r#"["NEG-OPEN""#) || number(text, "since") >= before {
                return Up::Pass(text.to_owned());
            }
            let sub = text.split('"').nth(3).unwrap();
            let max = max.map(|m| format!(",{m}")).unwrap_or_default();
            Up::Answer(format!(r#"["NEG-ERR","{sub}","blocked: too old"{max}]"#))
        }),
        ..Play::pass()
    }
}

/// The tap answers each `COUNT` of more than `above` as `over` makes it, and appends `max`, when given, to each
/// `NEG-ERR blocked`: a relay whose `COUNT` cannot prove the size of a set that it refuses.
fn count_above(above: u64, max: Option<u64>, over: fn(&str) -> String) -> Play {
    let blocked = max.map_or(Play::pass(), with_max).down;
    Play {
        down: Box::new(move |text| {
            if text.starts_with(r#"["COUNT""#) && number(text, "count") > above {
                let sub = text.split('"').nth(3).unwrap();
                Some(over(sub))
            } else {
                blocked(text)
            }
        }),
        ..Play::pass()
    }
}

/// A `COUNT` cut at 250 and not marked `approximate`, as the relays that cut it at 10,000 answer (the study "NIP-77
/// share", `DECISIONS.md`), scaled to the 1,000 events of the session tests.
fn cut_at_250(sub: &str) -> String {
    format!(r#"["COUNT","{sub}",{{"count":250}}]"#)
}

/// The counts that the relay answered, as the actor got them.
fn counts(tap: &Tap) -> Vec<u64> {
    frames(tap, "COUNT", false)
        .iter()
        .map(|f| number(&f.text, "count"))
        .collect()
}

/// Property (case table): `NEG-ERR blocked` with a maximum cuts the window by `COUNT` into pieces of at most that
/// maximum; without one the window halves; a relay without `COUNT` gets the whole window and halves; a piece still
/// refused at 1 h ends `refused_size`; a refusal that the relay's own numbers show is not for size (a count of 0, or
/// one below another count of the session that is at most the maximum the relay names or a set it served) ends
/// `refused_age` with no attempt further back; a count that is `approximate`, or that no other count of the session
/// exceeds (a `COUNT` cut at the relay's limit: 1,000,000 or lower), proves no size, so its piece halves and the
/// session ends `ok`. Every status but `ok` covers nothing. Source of truth: the corpus spread evenly over the
/// window, the replay relay's refusal above `max_sync`, and the windows of the `NEG-OPEN`, `NEG-ERR` and `COUNT`
/// frames in the tap's log.
#[tokio::test(start_paused = true)]
async fn blocked_halves_to_one_hour() {
    let w = eight_days();

    // No maximum: each refused window halves until its halves fit.
    let (got, tap) = blocked_row(w, 300, Play::pass()).await;
    assert_eq!((got.end.status, got.end.window), (Status::Ok, w));
    assert_eq!(got.end.remote_ids, 1_000);
    assert_halves(&tap, w);
    let (refused, reconciled) = refused_and_reconciled(&tap);
    assert!(!refused.is_empty());
    assert_tiles(&reconciled, w);
    assert_eq!(got.need.iter().map(Vec::len).sum::<usize>(), 1_000);

    // A maximum: cut by `COUNT` into ceil(1,000 / 300) = 4 pieces of at most 300.
    let (got, tap) = blocked_row(w, 300, with_max(300)).await;
    assert_eq!((got.end.status, got.end.window), (Status::Ok, w));
    let opens: Vec<Window> = frames(&tap, "NEG-OPEN", true).iter().map(asked).collect();
    assert_eq!(opens.len(), 5, "{opens:?}");
    assert_eq!(opens[0], w);
    assert_tiles(&opens[1..], w);
    assert!(opens[1..].iter().all(|p| p.t_to - p.t_from == 2 * DAY));
    assert_eq!(frames(&tap, "NEG-ERR", false).len(), 1);
    let counted = counts(&tap);
    assert_eq!(counted[0], 1_000);
    assert!(counted[1..].iter().all(|n| *n <= 300), "{counted:?}");

    // No `COUNT`: the relay answers it with `CLOSED`, and the session asks it once, then halves.
    let no_count = Play {
        up: Box::new(|text| {
            if text.starts_with(r#"["COUNT""#) {
                let sub = text.split('"').nth(3).unwrap();
                Up::Answer(format!(r#"["CLOSED","{sub}","unsupported: COUNT"]"#))
            } else {
                Up::Pass(text.to_owned())
            }
        }),
        ..Play::pass()
    };
    let (got, tap) = blocked_row(w, 300, no_count).await;
    assert_eq!((got.end.status, got.end.window), (Status::Ok, w));
    assert_eq!(frames(&tap, "COUNT", true).len(), 1);
    assert_halves(&tap, w);
    assert_tiles(&refused_and_reconciled(&tap).1, w);

    // Refused at 1 h: a relay that refuses every set that is not empty.
    let (got, tap) = blocked_row(w, 0, Play::pass()).await;
    assert_eq!(got.end.status, Status::RefusedSize);
    assert_halves(&tap, w);
    let opens: Vec<Window> = frames(&tap, "NEG-OPEN", true).iter().map(asked).collect();
    let last = *opens.last().unwrap();
    assert!(last.t_to - last.t_from <= HOUR, "{last:?}");
    assert_eq!(refused_and_reconciled(&tap).0.last(), Some(&last));
    // Every refused window but the last was longer than 1 h, so it halved.
    let (refused, _) = refused_and_reconciled(&tap);
    assert!(
        refused[..refused.len() - 1]
            .iter()
            .all(|r| r.t_to - r.t_from > HOUR)
    );

    // For age, with a maximum above the set. The count of the whole window is the first of the session, so it can be
    // the relay's limit and the window halves. The count of the newer half is lower: it is below any limit, and at
    // most the maximum, and its second count after the refusal proves it again. The session ends there, and the
    // older half is never asked.
    let mid = w.t_from + 4 * DAY;
    let newer = Window {
        t_from: mid,
        t_to: w.t_to,
    };
    let (got, tap) = blocked_row(w, 1_000_000, too_old(u64::MAX, Some(1_000_000))).await;
    assert_eq!(got.end.status, Status::RefusedAge);
    assert_eq!(counts(&tap), [1_000, 500, 500]);
    let opens: Vec<Window> = frames(&tap, "NEG-OPEN", true).iter().map(asked).collect();
    assert_eq!(opens, [w, newer]);
    let counted: Vec<Window> = frames(&tap, "COUNT", true).iter().map(asked).collect();
    assert_eq!(counted, [w, newer, newer]);
    assert!(got.need.is_empty());

    // For age, without a maximum, on a window that the relay's `COUNT` shows empty.
    let before = Window {
        t_from: T0 - 8 * DAY,
        t_to: T0,
    };
    let (got, tap) = blocked_row(before, 1_000_000, too_old(u64::MAX, None)).await;
    assert_eq!(got.end.status, Status::RefusedAge);
    assert_eq!(number(&frames(&tap, "COUNT", false)[0].text, "count"), 0);
    assert_eq!(frames(&tap, "NEG-OPEN", true).len(), 1);

    // For age, without a maximum, on the older half of a window whose newer half the relay served: the newest
    // pieces go first, so a refused piece of at most the count of a served one cannot be refused for its size. The
    // relay serves 300 at most, and refuses each window that starts before the middle.
    let (got, tap) = blocked_row(w, 300, too_old(mid, None)).await;
    assert_eq!(got.end.status, Status::RefusedAge);
    // The two newest quarters, 250 each, were served; the third newest was refused with 250 and not retried.
    assert_eq!(
        got.need.iter().map(Vec::len).collect::<Vec<_>>(),
        [250, 250]
    );
    let opens: Vec<Window> = frames(&tap, "NEG-OPEN", true).iter().map(asked).collect();
    let quarter = Window {
        t_from: w.t_from + 2 * DAY,
        t_to: mid,
    };
    assert_eq!(opens.last(), Some(&quarter));
    assert_eq!(opens.iter().filter(|o| o.t_to <= quarter.t_from).count(), 0);

    // The same refusal for age behind a `COUNT` that the relay cuts at 250. The quarters count 250 like every larger
    // set, so the count of the refused quarter proves nothing and it halves; its newer half counts 125, below the
    // limit and at most the 250 that the relay served: for age, one cut later, and nothing further back is asked.
    let play = Play {
        up: too_old(mid, None).up,
        down: count_above(250, None, cut_at_250).down,
    };
    let (got, tap) = blocked_row(w, 300, play).await;
    assert_eq!(got.end.status, Status::RefusedAge);
    assert_eq!(
        got.need.iter().map(Vec::len).collect::<Vec<_>>(),
        [250, 250]
    );
    assert_eq!(counts(&tap), [250, 250, 250, 250, 250, 250, 125, 125]);
    let opens: Vec<Window> = frames(&tap, "NEG-OPEN", true).iter().map(asked).collect();
    let eighth = Window {
        t_from: w.t_from + 3 * DAY,
        t_to: mid,
    };
    assert_eq!(opens.last(), Some(&eighth));
    assert_eq!(opens.iter().filter(|o| o.t_to <= eighth.t_from).count(), 0);

    // A `COUNT` that proves no size: the relay refuses every set above the most it serves, and its count of such a
    // set is not the size of the set. Each row has the count of a set above `above` (the rest is counted as it
    // is), the most that the relay serves, and the maximum that its `NEG-ERR blocked` names. In each, the window and
    // its two halves are refused, and no count is proof that they fit: they halve to the quarters of 250, which the
    // relay serves.
    // At the limit of strfry: `COUNT` and `maxSyncEvents` both at 1,000,000, a month of 1,500,000, scaled.
    let at_million: fn(&str) -> String = |sub| format!(r#"["COUNT","{sub}",{{"count":1000000}}]"#);
    // An approximate `COUNT` that lies low: 250 for every set above 300, below the maximum of 300 that it names.
    let approximate: fn(&str) -> String =
        |sub| format!(r#"["COUNT","{sub}",{{"count":250,"approximate":true}}]"#);
    for (row, above, max_sync, max, over) in [
        ("cut at 1,000,000", 300, 300, Some(1_000_000), at_million),
        ("approximate", 300, 300, Some(300), approximate),
        // A limit below 1,000,000, not marked: the relay names a maximum above its `COUNT` limit.
        ("cut at 250, a maximum", 250, 300, Some(300), cut_at_250),
        // The same with no 4th element: the served quarters count 250, and so do the refused halves of 500.
        ("cut at 250, no maximum", 250, 300, None, cut_at_250),
        // The maximum that the relay names is its `COUNT` limit.
        (
            "cut at 250, the maximum too",
            250,
            250,
            Some(250),
            cut_at_250,
        ),
    ] {
        let (got, tap) = blocked_row(w, max_sync, count_above(above, max, over)).await;
        assert_eq!((got.end.status, got.end.window), (Status::Ok, w), "{row}");
        assert_eq!(got.end.remote_ids, 1_000, "{row}");
        assert_eq!(got.need.iter().map(Vec::len).sum::<usize>(), 1_000, "{row}");
        assert_halves(&tap, w);
        let (refused, reconciled) = refused_and_reconciled(&tap);
        assert_eq!(refused.len(), 3, "{row}: {refused:?}");
        assert_eq!(reconciled.len(), 4, "{row}: {reconciled:?}");
        assert_tiles(&reconciled, w);
        // The count of each refused half is the count of the whole window: it is no lower than another count.
        let counted = counts(&tap);
        let whole = counted[0];
        assert_eq!(counted, [whole, whole, 250, 250, whole, 250, 250], "{row}");
    }

    // A count below an approximate one is no proof either. The relay marks its count of the whole window
    // `approximate` (500) and cuts every other count at 250: the 250 of a half of 500 is below that 500 and at most
    // the maximum of 300, and the half still halves.
    let first = AtomicBool::new(true);
    let cut = count_above(250, Some(300), cut_at_250).down;
    let play = Play {
        down: Box::new(move |text| {
            if text.starts_with(r#"["COUNT""#) && first.swap(false, Ordering::SeqCst) {
                let sub = text.split('"').nth(3).unwrap();
                Some(format!(
                    r#"["COUNT","{sub}",{{"count":500,"approximate":true}}]"#
                ))
            } else {
                cut(text)
            }
        }),
        ..Play::pass()
    };
    let (got, tap) = blocked_row(w, 300, play).await;
    assert_eq!((got.end.status, got.end.window), (Status::Ok, w));
    assert_eq!(got.end.remote_ids, 1_000);
    assert_eq!(counts(&tap), [500, 250, 250, 250, 250, 250, 250]);
    let (refused, reconciled) = refused_and_reconciled(&tap);
    assert_eq!(refused.len(), 3, "{refused:?}");
    assert_tiles(&reconciled, w);
}

/// Property: the counts and the served sets of one session prove nothing in the next. The first session of the window
/// gets the true counts (1,000, then quarters of 250) and ends `ok`; then the relay cuts `COUNT` at 250, so the
/// second `COUNT` of the same window is 250, below the 1,000 of the first session and at most the maximum of 300 that
/// the relay names. The second session halves like the first and ends `ok` with every id, not `refused_age`.
/// Source of truth: the corpus of the replay relay; the tap, which the test switches between the sessions.
#[tokio::test(start_paused = true)]
async fn count_moves_between_sessions() {
    let w = eight_days();
    let cut = Arc::new(AtomicBool::new(false));
    let on = cut.clone();
    let (cut_down, true_down) = (
        count_above(250, Some(300), cut_at_250).down,
        with_max(300).down,
    );
    let play = Play {
        down: Box::new(move |text| {
            if on.load(Ordering::SeqCst) {
                cut_down(text)
            } else {
                true_down(text)
            }
        }),
        ..Play::pass()
    };
    let (_net, tap, mut run) = nip77(spread(1_000, w, 25), 300, play, limits()).await;
    run.actor.history(w, Class::Nip77, SessionId(101), None);
    let got = session(&mut run, SessionId(101)).await;
    assert_eq!((got.end.status, got.end.window), (Status::Ok, w));
    let first = counts(&tap);
    assert_eq!(first, [1_000, 250, 250, 250, 250]);

    cut.store(true, Ordering::SeqCst);
    run.actor.history(w, Class::Nip77, SessionId(102), None);
    let got = session(&mut run, SessionId(102)).await;
    assert_eq!((got.end.status, got.end.window), (Status::Ok, w));
    assert_eq!(got.end.remote_ids, 1_000);
    assert_eq!(got.need.iter().map(Vec::len).sum::<usize>(), 1_000);
    assert_eq!(counts(&tap)[first.len()..], [250; 7]);
}

/// Property: the proof that a refusal is not for size is a set that the relay served, not the `COUNT` of its piece:
/// the set can be smaller than the count that came before it. The relay holds 250 events in each of the two newest
/// quarters of the window, 280 in the next and 220 in the oldest; it counts each of the newest quarters 300 (50
/// events left it before the `NEG-OPEN`), serves sets up to 300, and refuses each window that starts before the
/// middle. The refused quarter of 280 is above the 250 that the relay served, so it halves; its newer half of 140
/// ends the session `refused_age`. Source of truth: the corpus of the replay relay by quarter; the tap's log.
#[tokio::test(start_paused = true)]
async fn served_set_proves_size_not_its_count() {
    let w = eight_days();
    let mid = w.t_from + 4 * DAY;
    let quarter = |i: u64| Window {
        t_from: w.t_from + 2 * i * DAY,
        t_to: w.t_from + 2 * (i + 1) * DAY,
    };
    let corpus: Vec<Event> = [(220, 27), (280, 28), (250, 29), (250, 30)]
        .into_iter()
        .zip(0..)
        .flat_map(|((n, salt), i)| spread(n, quarter(i), salt))
        .collect();
    let play = Play {
        up: too_old(mid, None).up,
        down: Box::new(|text| {
            if text.starts_with(r#"["COUNT""#) && number(text, "count") == 250 {
                let sub = text.split('"').nth(3).unwrap();
                Some(format!(r#"["COUNT","{sub}",{{"count":300}}]"#))
            } else {
                Some(text.to_owned())
            }
        }),
    };
    let (_net, tap, mut run) = nip77(corpus, 300, play, limits()).await;
    run.actor.history(w, Class::Nip77, SessionId(101), None);
    let got = session(&mut run, SessionId(101)).await;
    assert_eq!(got.end.status, Status::RefusedAge);
    assert_eq!(
        got.need.iter().map(Vec::len).collect::<Vec<_>>(),
        [250, 250]
    );
    assert_eq!(counts(&tap), [1_000, 500, 300, 300, 500, 280, 140, 140]);
    let opens: Vec<Window> = frames(&tap, "NEG-OPEN", true).iter().map(asked).collect();
    let eighth = Window {
        t_from: w.t_from + 3 * DAY,
        t_to: mid,
    };
    assert_eq!(opens[opens.len() - 2..], [quarter(1), eighth]);
}

/// Property: a set that grows between its `COUNT` and its `NEG-OPEN`, from at most the maximum that the relay names
/// to above it, is refused for its size, not for its age (docs/spec/collect.md#nip77, "Windows"): the second `COUNT`
/// of the refused piece shows the growth, the piece is cut, and the session ends `ok` with every id. The relay holds
/// 1,000 events over 8 days, serves sets up to 450 and names 450. The tap answers the first `COUNT` of the whole
/// window 800, so the cut makes halves of 500, and the first `COUNT` of the newer half 400, as a relay counts a set
/// 100 events before they come. Source of truth: the corpus of the replay relay spread evenly; the tap's log.
#[tokio::test(start_paused = true)]
async fn set_grown_after_its_count_is_no_age() {
    let w = eight_days();
    let (whole, half) = (AtomicBool::new(true), AtomicBool::new(true));
    let blocked = with_max(450).down;
    let play = Play {
        down: Box::new(move |text| {
            if !text.starts_with(r#"["COUNT""#) {
                return blocked(text);
            }
            let sub = text.split('"').nth(3).unwrap();
            let lie = match number(text, "count") {
                1_000 if whole.swap(false, Ordering::SeqCst) => 800,
                500 if half.swap(false, Ordering::SeqCst) => 400,
                _ => return Some(text.to_owned()),
            };
            Some(format!(r#"["COUNT","{sub}",{{"count":{lie}}}]"#))
        }),
        ..Play::pass()
    };
    let (got, tap) = blocked_row(w, 450, play).await;
    assert_eq!((got.end.status, got.end.window), (Status::Ok, w));
    assert_eq!(got.end.remote_ids, 1_000);
    assert_eq!(got.need.iter().map(Vec::len).sum::<usize>(), 1_000);
    // The newer half: 400, refused, 500 now; its quarters; the older half, cut by its count.
    assert_eq!(counts(&tap), [800, 400, 500, 250, 250, 500, 250, 250]);
    let newer = Window {
        t_from: w.t_from + 4 * DAY,
        t_to: w.t_to,
    };
    assert_eq!(refused_and_reconciled(&tap).0, [w, newer]);
}

/// Property (case table): a refused piece whose count its newer piece and the set that the relay served prove to be
/// no size refusal asks one more `COUNT` for proof of its age; when that `COUNT` gets `CLOSED` or silence, nothing
/// proves the age: the piece is cut as one refused for its size, the session goes on without `COUNT`, and it never
/// ends `refused_age` (docs/spec/collect.md#nip77, "Windows"). The relay holds 1,000 events over 8 days and serves
/// any set; the tap refuses the `NEG-OPEN` of the whole window and of its older half with `NEG-ERR blocked: too old`
/// and a maximum of 500, then passes every request; it answers the second `COUNT` of the older half with `CLOSED`, or
/// drops it. Source of truth: the corpus spread evenly; the tap's log of the windows.
#[tokio::test(start_paused = true)]
async fn second_count_unanswered_is_no_age() {
    let w = eight_days();
    let mid = w.t_from + 4 * DAY;
    let older = Window {
        t_from: w.t_from,
        t_to: mid,
    };
    let newer = Window {
        t_from: mid,
        t_to: w.t_to,
    };
    for silent in [false, true] {
        let (counted, refused) = (AtomicU64::new(0), AtomicU64::new(0));
        let play = Play {
            up: Box::new(move |text| {
                let sub = text.split('"').nth(3).unwrap_or_default();
                if text.starts_with(r#"["COUNT""#) && counted.fetch_add(1, Ordering::SeqCst) == 3 {
                    if silent {
                        return Up::Later(Vec::new());
                    }
                    return Up::Answer(format!(r#"["CLOSED","{sub}","error: try later"]"#));
                }
                if text.starts_with(r#"["NEG-OPEN""#)
                    && number(text, "since") < mid
                    && refused.fetch_add(1, Ordering::SeqCst) < 2
                {
                    return Up::Answer(format!(r#"["NEG-ERR","{sub}","blocked: too old",500]"#));
                }
                Up::Pass(text.to_owned())
            }),
            ..Play::pass()
        };
        let (got, tap) = blocked_row(w, 1_000_000, play).await;
        assert_eq!(
            (got.end.status, got.end.window),
            (Status::Ok, w),
            "silent {silent}"
        );
        assert_eq!(got.end.remote_ids, 1_000);
        assert_eq!(got.need.iter().map(Vec::len).sum::<usize>(), 1_000);
        // The whole window, its newer half, its older half, and the older half again: no answer to the last.
        let counted: Vec<Window> = frames(&tap, "COUNT", true).iter().map(asked).collect();
        assert_eq!(counted, [w, newer, older, older], "silent {silent}");
        assert_eq!(counts(&tap), [1_000, 500, 500]);
        let opens: Vec<Window> = frames(&tap, "NEG-OPEN", true).iter().map(asked).collect();
        let quarter = |i: u64| Window {
            t_from: w.t_from + 2 * i * DAY,
            t_to: w.t_from + 2 * (i + 1) * DAY,
        };
        assert_eq!(opens, [w, newer, older, quarter(1), quarter(0)]);
    }
}

/// Property: `stop` between the pieces of a refused window ends the session `interrupted` at that instant, covering
/// nothing: the lists of the piece that completed were reported, no piece is asked after the stop, and every permit
/// returns. The relay refuses the window and its newer half, serves the newest quarter, and never answers the `COUNT`
/// of the next quarter. Source of truth: the tap, which drops the relay's 4th `COUNT` answer and logs every request;
/// the pools.
#[tokio::test(start_paused = true)]
async fn stop_mid_halving() {
    let w = eight_days();
    let answered = AtomicU64::new(0);
    let play = Play {
        down: Box::new(move |text| {
            let drop =
                text.starts_with(r#"["COUNT""#) && answered.fetch_add(1, Ordering::SeqCst) >= 3;
            (!drop).then(|| text.to_owned())
        }),
        ..Play::pass()
    };
    let (_net, tap, mut run) = nip77(spread(1_000, w, 26), 300, play, limits()).await;
    run.actor.history(w, Class::Nip77, SessionId(101), None);
    assert_eq!(run.open().await.method, Method::Neg);
    let need = match run.next().await {
        Report::Need { session, ids, .. } => {
            assert_eq!(session, SessionId(101));
            ids
        }
        other => panic!("want the need list of the newest quarter, got {other:?}"),
    };
    assert_eq!(need.len(), 250);
    let quarter = Window {
        t_from: w.t_from + 6 * DAY,
        t_to: w.t_to,
    };
    match run.next().await {
        Report::Piece {
            session,
            window,
            need,
            have,
            ..
        } => assert_eq!(
            (session, window, need, have),
            (SessionId(101), quarter, 250, 0)
        ),
        other => panic!("want the piece of the newest quarter, got {other:?}"),
    }
    // No body of it is asked. With the clock held, the `COUNT` of the next quarter goes out and gets no answer.
    match run.reports.recv().await.unwrap() {
        Report::Bodies { reply, .. } => reply.send(Next::Listed).unwrap(),
        other => panic!("want the question for the bodies, got {other:?}"),
    }
    for _ in 0..1_000 {
        if frames(&tap, "COUNT", true).len() == 4 {
            break;
        }
        turn().await;
    }
    let asked_before = (
        frames(&tap, "COUNT", true).len(),
        frames(&tap, "NEG-OPEN", true).len(),
    );
    assert_eq!(asked_before, (4, 3));
    assert_eq!(refused_and_reconciled(&tap).0.len(), 2);
    let stopped_ms = run.clock.unix_ms();
    let pool = run.pool.clone();
    let rest = run.stop(Stop::Removed).await;
    let end = rest
        .iter()
        .find_map(|r| match r {
            Report::SessionEnd(e) if e.method == Method::Neg => Some(e),
            _ => None,
        })
        .unwrap();
    assert_eq!(end.status, Status::Interrupted);
    assert_eq!(end.window.t_from, end.window.t_to);
    assert_eq!(end.ended_ms, stopped_ms);
    // The piece in flight at the stop is reported by no list and no `Piece`; the one before it was reported once.
    assert!(!rest.iter().any(|r| matches!(
        r,
        Report::Need { .. } | Report::Have { .. } | Report::Piece { .. }
    )));
    let asked_after = (
        frames(&tap, "COUNT", true).len(),
        frames(&tap, "NEG-OPEN", true).len(),
    );
    assert_eq!(asked_after, asked_before);
    for kind in [PoolKind::Live, PoolKind::History, PoolKind::Message] {
        assert_eq!(pool.in_use(kind), 0, "{kind:?}");
    }
}

/// Frames of the actor above this many bytes on the wire are refused by the relays of the frame limit tests.
const REFUSED_ABOVE: usize = 8_192;

/// Property: a relay that closes the socket right after a frame of ours over 8,192 B makes each next session send
/// frames of at most half the limit before, down to 4,096 B (bytes before hex), and the session at that limit
/// completes; each session the relay closed ends `interrupted` and covers nothing.
/// Source of truth: the frames of the actor in the tap's log, which closes the connection at such a frame; the
/// relay's set and the local set by set difference.
#[tokio::test(start_paused = true)]
async fn frame_limit_halves() {
    let play = Play {
        up: Box::new(|text| {
            if text.len() > REFUSED_ABOVE {
                Up::Close
            } else {
                Up::Pass(text.to_owned())
            }
        }),
        ..Play::pass()
    };
    halves_to_floor(play).await;
}

/// Property: a relay that answers a frame of ours over 8,192 B with a `NOTICE` and drops it: every later frame is at most
/// half the limit before, down to 4,096 B, in the session itself, which asks the silent piece again in shorter ones and
/// covers its window, and in the next sessions: each gets two silences, and the seven halves of 500,000 B need four.
/// Source of truth: as `frame_limit_halves`; docs/spec/collect.md#nip77 ("Windows": a piece without an answer is cut).
#[tokio::test(start_paused = true)]
async fn notice_halves_frame_limit() {
    let play = Play {
        up: Box::new(|text| {
            if text.len() > REFUSED_ABOVE {
                Up::Answer(r#"["NOTICE","error: message too large"]"#.to_owned())
            } else {
                Up::Pass(text.to_owned())
            }
        }),
        ..Play::pass()
    };
    let w = Window {
        t_from: T0,
        t_to: T0 + DAY,
    };
    let local = local_of(&spread(5_000, w, 7));
    let (_net, tap, mut run) = nip77(spread(5_000, w, 6), 1_000_000, play, limits()).await;
    let mut limit = 500_000;
    for n in 0..4 {
        let seen = tap.log().len();
        let id = SessionId(101 + n);
        run.actor
            .history(w, Class::Nip77, id, Some(LocalSet::from(local.clone())));
        let got = session(&mut run, id).await;
        for f in &tap.log()[seen..] {
            if !f.out || !matches!(f.head().0, "NEG-OPEN" | "NEG-MSG") {
                continue;
            }
            let payload = (f.len - envelope(f)) / 2;
            assert!(payload <= limit, "session {n}: {payload} B above {limit} B");
            if f.len > REFUSED_ABOVE {
                limit = (limit / 2).max(4_096);
            }
        }
        assert!(limit < 500_000, "no frame was refused");
        assert_eq!((got.end.status, got.end.window), (Status::Ok, w));
        assert_eq!(got.end.remote_ids, 5_000);
        assert_eq!(got.have.len(), 5_000);
    }
    assert_eq!(limit, 4_096, "the floor");
}

/// Property: a rate `NOTICE` right after the `NEG-OPEN` refuses the session and leaves the frame limit, as a refusal
/// says nothing of the frame size (docs/spec/collect.md#class). Three sessions are refused so, each after the pause of
/// the one before; then a session against 12,000 local ids that the relay lacks sends a frame above 500,000 B / 8,
/// the limit that three halvings of the start limit would leave (its largest frame is 83,117 B). Source of truth: the
/// start limit of the spec; the actor's frames in the tap's log.
#[tokio::test(start_paused = true)]
async fn refusal_keeps_frame_limit() {
    let w = Window {
        t_from: T0,
        t_to: T0 + DAY,
    };
    let opens = AtomicU64::new(0);
    let play = Play {
        up: Box::new(move |text| {
            if text.starts_with(r#"["NEG-OPEN""#) && opens.fetch_add(1, Ordering::SeqCst) < 3 {
                Up::Answer(r#"["NOTICE","slow down: rate limit"]"#.to_owned())
            } else {
                Up::Pass(text.to_owned())
            }
        }),
        ..Play::pass()
    };
    let (_net, tap, mut run) = nip77(spread(1_000, w, 31), 1_000_000, play, limits()).await;
    for n in 0..3 {
        let id = SessionId(101 + n);
        run.actor.history(w, Class::Nip77, id, None);
        let got = session(&mut run, id).await;
        assert_eq!(got.end.status, Status::Refused, "session {n}");
        let pause = run.table.paused(&run.url).unwrap();
        let left = pause.until_ms - run.clock.unix_ms();
        tokio::time::advance(Duration::from_millis(u64::try_from(left).unwrap() + 1)).await;
        assert!(run.table.paused(&run.url).is_none());
    }

    let seen = tap.log().len();
    let local = local_of(&spread(12_000, w, 32));
    run.actor
        .history(w, Class::Nip77, SessionId(104), Some(LocalSet::from(local)));
    let got = session(&mut run, SessionId(104)).await;
    assert_eq!((got.end.status, got.end.window), (Status::Ok, w));
    assert_eq!(got.have.len(), 12_000);
    let payload = tap.log()[seen..]
        .iter()
        .filter(|f| f.out && matches!(f.head().0, "NEG-OPEN" | "NEG-MSG"))
        .map(|f| (f.len - envelope(f)) / 2)
        .max()
        .unwrap();
    assert!(payload > 500_000 / 8, "{payload} B");
}

/// Sessions on one window against a relay that refuses frames over `REFUSED_ABOVE` by `play`, until one completes.
async fn halves_to_floor(play: Play) {
    let w = Window {
        t_from: T0,
        t_to: T0 + DAY,
    };
    let corpus = spread(5_000, w, 6);
    // Ids that the relay lacks: the client sends them in id lists, in frames as large as its limit.
    let local = local_of(&spread(5_000, w, 7));
    let (_net, tap, mut run) = nip77(corpus, 1_000_000, play, limits()).await;
    let mut limit = 500_000;
    for n in 0..10 {
        let seen = tap.log().len();
        let id = SessionId(101 + n);
        run.actor
            .history(w, Class::Nip77, id, Some(LocalSet::from(local.clone())));
        let got = session(&mut run, id).await;
        let sent: Vec<Frame> = tap.log()[seen..]
            .iter()
            .filter(|f| f.out && matches!(f.head().0, "NEG-OPEN" | "NEG-MSG"))
            .cloned()
            .collect();
        let payload = sent
            .iter()
            .map(|f| (f.len - envelope(f)) / 2)
            .max()
            .unwrap();
        assert!(payload <= limit, "session {n}: {payload} B above {limit} B");
        if sent.iter().any(|f| f.len > REFUSED_ABOVE) {
            assert_eq!(got.end.status, Status::Interrupted, "session {n}");
            limit = (limit / 2).max(4_096);
            continue;
        }
        assert_eq!(limit, 4_096, "session {n}");
        assert_eq!((got.end.status, got.end.window), (Status::Ok, w));
        assert_eq!(got.end.remote_ids, 5_000);
        assert_eq!(got.have.len(), 5_000);
        return;
    }
    panic!("no session completed");
}

/// The bytes of a `NEG-OPEN` or `NEG-MSG` frame around its hex payload, the last string of the array.
fn envelope(f: &Frame) -> usize {
    match f.head().0 {
        "NEG-MSG" => format!(r#"["NEG-MSG","{}",""]"#, f.head().1).len(),
        _ => {
            let w = asked(f);
            format!(
                r#"["NEG-OPEN","{}",{{"since":{},"until":{}}},""]"#,
                f.head().1,
                w.t_from,
                w.t_to - 1
            )
            .len()
        }
    }
}

/// Property: a relay whose `COUNT` lies high cuts its window into pieces of 1 h at most, never shorter: the requests
/// stay bounded by the hours of the window, and the session still reads the whole set. Source of truth: the corpus
/// of the relay; the tap, which writes every `COUNT` answer of the relay as 10^15.
#[tokio::test(start_paused = true)]
async fn lying_count_is_bounded() {
    let w = Window {
        t_from: T0,
        t_to: T0 + DAY,
    };
    let play = Play {
        down: Box::new(|text| {
            Some(if text.starts_with(r#"["COUNT""#) {
                let sub = text.split('"').nth(3).unwrap();
                format!(r#"["COUNT","{sub}",{{"count":1000000000000000}}]"#)
            } else {
                text.to_owned()
            })
        }),
        ..Play::pass()
    };
    let (_net, tap, mut run) = nip77(spread(500, w, 8), 1_000_000, play, limits()).await;
    run.actor.history(w, Class::Nip77, SessionId(101), None);
    let got = session(&mut run, SessionId(101)).await;
    assert_eq!((got.end.status, got.end.window), (Status::Ok, w));
    assert_eq!(got.end.remote_ids, 500);
    let opens: Vec<Window> = frames(&tap, "NEG-OPEN", true).iter().map(asked).collect();
    assert_eq!(opens.len(), 24);
    assert!(opens.iter().all(|p| p.t_to - p.t_from == HOUR));
    assert_tiles(&opens, w);
    assert_eq!(frames(&tap, "COUNT", true).len(), 1 + 24);
}

/// Property (case table): a `NEG-ERR` that is no `blocked` ends the session at once: `rate-limited:` as `refused`,
/// with the pause of the host and its halved request rate, as a `CLOSED rate-limited:` (docs/spec/collect.md#backoff);
/// any other reason as `interrupted`, with no pause; no retry, and the relay's text goes nowhere but the status.
/// Source of truth: the tap, which answers the `NEG-OPEN` in place of the relay; the start values of #backoff.
#[tokio::test(start_paused = true)]
async fn neg_err_ends_session() {
    for (reason, want) in [
        ("closed: you took too long", Status::Interrupted),
        ("error: \u{2028}bad", Status::Interrupted),
        ("rate-limited: slow down", Status::Refused),
    ] {
        let play = Play {
            up: Box::new(move |text| {
                if text.starts_with(r#"["NEG-OPEN""#) {
                    let sub = text.split('"').nth(3).unwrap();
                    Up::Answer(format!(r#"["NEG-ERR","{sub}","{reason}"]"#))
                } else {
                    Up::Pass(text.to_owned())
                }
            }),
            ..Play::pass()
        };
        let w = eight_days();
        let (_net, tap, mut run) = nip77(spread(100, w, 9), 1_000_000, play, limits()).await;
        run.actor.history(w, Class::Nip77, SessionId(101), None);
        let got = session(&mut run, SessionId(101)).await;
        assert_eq!(got.end.status, want, "{reason}");
        assert_eq!(frames(&tap, "NEG-OPEN", true).len(), 1, "{reason}");
        assert!(!got.end.filter.contains("slow") && !got.end.filter.contains("long"));
        if want == Status::Refused {
            assert_eq!(got.refused, [Refusal::ClosedRateLimited]);
            assert_paused(&run, 60);
        } else {
            assert_not_paused(&run, &got);
        }
    }
}

/// The host of `run` is paused for the first wait of a run of refusals, `wait_s`, from about now, and its request
/// rate is halved once (docs/spec/collect.md#backoff, start values).
fn assert_paused(run: &Run, wait_s: u32) {
    let pause = run.table.paused(&run.url).unwrap();
    assert_eq!(pause.wait_s, wait_s);
    let left_ms = pause.until_ms - run.clock.unix_ms();
    // The spread is ±20% of the wait, and never below the relay's own value.
    let wait_ms = i64::from(wait_s) * 1_000;
    assert!(
        left_ms > wait_ms * 4 / 5 - 1_000 && left_ms <= wait_ms * 6 / 5,
        "{left_ms}"
    );
    assert_eq!(run.table.pace_of(&run.url), REQUESTS_PER_MINUTE / 2);
}

/// No refusal: no report of one, no pause, the full request rate.
fn assert_not_paused(run: &Run, got: &Session) {
    assert!(got.refused.is_empty(), "{:?}", got.refused);
    assert!(run.table.paused(&run.url).is_none());
    assert_eq!(run.table.pace_of(&run.url), REQUESTS_PER_MINUTE);
}

/// Property (case table): a relay whose `NEG-MSG` is not hex, or larger than the NIP-77 message limit, or that falls
/// silent, ends the session `interrupted`: at once for the first two, after `silent_s` for the silence; the message
/// above the limit is named in the filter, and no frame of the relay is read past it. Source of truth: the tap, which
/// changes or drops the relay's frames; the paused clock for the times.
#[tokio::test(start_paused = true)]
async fn broken_neg_msg_interrupts() {
    let w = Window {
        t_from: T0,
        t_to: T0 + DAY,
    };
    let silent_ms = i64::from(limits().silent_s) * 1_000;
    let rewrite = |to: fn(&str) -> Option<String>| Play {
        down: Box::new(move |text| {
            if text.starts_with(r#"["NEG-MSG""#) {
                to(text)
            } else {
                Some(text.to_owned())
            }
        }),
        ..Play::pass()
    };
    let not_hex: fn(&str) -> Option<String> = |text| {
        let sub = text.split('"').nth(3).unwrap();
        Some(format!(r#"["NEG-MSG","{sub}","zz"]"#))
    };
    let dropped: fn(&str) -> Option<String> = |_| None;
    let same: fn(&str) -> Option<String> = |text| Some(text.to_owned());
    let mut small = limits();
    small.neg_message_max = 64 * 1024;
    // 20,000 ids that the local set lacks: the relay's first answer is above 64 KiB.
    let rows = [
        ("not hex", not_hex, limits(), false),
        ("silent", dropped, limits(), true),
        ("above the limit", same, small, false),
    ];
    for (row, to, limits, silent) in rows {
        let (_net, tap, mut run) =
            nip77(spread(20_000, w, 10), 1_000_000, rewrite(to), limits).await;
        run.actor.history(w, Class::Nip77, SessionId(101), None);
        let got = session(&mut run, SessionId(101)).await;
        let e = &got.end;
        assert_eq!(e.status, Status::Interrupted, "{row}");
        assert!(got.need.is_empty(), "{row}");
        let took = e.ended_ms - e.started_ms;
        if silent {
            assert!(took >= silent_ms, "{row}: {took}");
        } else {
            assert!(took < silent_ms, "{row}: {took}");
        }
        assert_eq!(
            e.filter.contains(r#""gap":"message_limit""#),
            row == "above the limit",
            "{row}"
        );
        if row == "not hex" {
            // The reconciliation that cannot go on is closed on the relay.
            logged(&tap, "NEG-CLOSE").await;
        }
    }
}

/// Property (case table, hostile): a frame with the type of an answer and not its shape is read by its type, as one
/// codec reads it for the session. In place of the `COUNT` answer: a `COUNT` or a `NOTICE` of no shape is the answer
/// of a relay without `COUNT`, at once; a `CLOSED` of no shape answers nothing, and the silence after it makes the
/// same relay. The session then ends `ok` with the whole set, one `COUNT` asked and no pause. In place of the
/// relay's first `NEG-MSG`: a `NEG-MSG` or a `NEG-ERR` of no shape ends the session `interrupted` at once, with a
/// `NEG-CLOSE`; a `NOTICE` of no shape refuses nothing, and at the silence the day is cut: its newest hour, then the rest
/// in pieces that grow from it, and the session ends `ok` with the whole set, with no pause. Source of truth: the tap, which writes each frame in place of the relay's; the relay's set; the paused
/// clock for the times.
#[tokio::test(start_paused = true)]
async fn shapeless_answer_is_read_by_its_type() {
    let w = Window {
        t_from: T0,
        t_to: T0 + DAY,
    };
    let silent_ms = i64::from(limits().silent_s) * 1_000;
    // A frame of the tap for a subscription, and what the case table says of it.
    type Row = (fn(&str) -> String, bool);
    // The frame in place of the `COUNT` answer, and whether only the silence after it ends the wait.
    let counts: [Row; 5] = [
        (
            |sub| format!(r#"["COUNT","{sub}",{{"count":"many"}}]"#),
            false,
        ),
        (
            |sub| format!(r#"["COUNT","{sub}",{{"count":1,"count":2}}]"#),
            false,
        ),
        (|sub| format!(r#"["COUNT","{sub}"]"#), false),
        (|_| r#"["NOTICE",5]"#.to_owned(), false),
        (|sub| format!(r#"["CLOSED","{sub}"]"#), true),
    ];
    for (answer, silent) in counts {
        let row = answer("s");
        let (_net, tap, mut run) = nip77(
            spread(100, w, 22),
            1_000_000,
            count_answered(answer),
            limits(),
        )
        .await;
        run.actor.history(w, Class::Nip77, SessionId(101), None);
        let got = session(&mut run, SessionId(101)).await;
        assert_eq!(
            (got.end.status, got.end.remote_ids),
            (Status::Ok, 100),
            "{row}"
        );
        assert_eq!(frames(&tap, "COUNT", true).len(), 1, "{row}");
        assert_not_paused(&run, &got);
        let took = got.end.ended_ms - got.end.started_ms;
        assert_eq!(took >= silent_ms, silent, "{row}: {took}");
    }

    // The frame in place of the relay's first `NEG-MSG`, and whether the session ends at once with a `NEG-CLOSE`.
    let firsts: [Row; 4] = [
        (|sub| format!(r#"["NEG-MSG","{sub}",5]"#), true),
        (|sub| format!(r#"["NEG-MSG","{sub}","61","61"]"#), true),
        (|sub| format!(r#"["NEG-ERR","{sub}"]"#), true),
        (|_| r#"["NOTICE",5]"#.to_owned(), false),
    ];
    for (to, at_once) in firsts {
        let row = to("s");
        let first = AtomicBool::new(true);
        let play = Play {
            down: Box::new(move |text| {
                if text.starts_with(r#"["NEG-MSG""#) && first.swap(false, Ordering::SeqCst) {
                    Some(to(text.split('"').nth(3).unwrap()))
                } else {
                    Some(text.to_owned())
                }
            }),
            ..Play::pass()
        };
        let (_net, tap, mut run) = nip77(spread(100, w, 23), 1_000_000, play, limits()).await;
        run.actor.history(w, Class::Nip77, SessionId(101), None);
        let got = session(&mut run, SessionId(101)).await;
        // Of a cut day: the whole, 1 h, 2 h, 4 h, 8 h, 9 h.
        let (status, ids, opened) = if at_once {
            (Status::Interrupted, 0, 1)
        } else {
            (Status::Ok, 100, 6)
        };
        let end = (got.end.status, got.end.remote_ids);
        assert_eq!(end, (status, ids), "{row}");
        assert_not_paused(&run, &got);
        let took = got.end.ended_ms - got.end.started_ms;
        assert_eq!(took < silent_ms, at_once, "{row}: {took}");
        assert_eq!(frames(&tap, "NEG-OPEN", true).len(), opened, "{row}");
        if at_once {
            logged(&tap, "NEG-CLOSE").await;
        }
    }
}

/// Property: frames that are not the answer to our last NIP-77 frame (another reconciliation's, a late `EVENT`) do
/// not hold the session open: the relay did not answer its `NEG-OPEN` within `silent_s`, although such frames keep coming,
/// and a relay that does not answer the one of the newest hour either ends it `interrupted`: two limits at most.
/// Source of truth: the tap, which keeps each `NEG-OPEN` from the relay and sends such a frame every 10 s for 60 s;
/// the paused clock for the times.
#[tokio::test(start_paused = true)]
async fn other_frames_do_not_hold_session() {
    let w = Window {
        t_from: T0,
        t_to: T0 + DAY,
    };
    let play = Play {
        up: Box::new(|text| {
            if !text.starts_with(r#"["NEG-OPEN""#) {
                return Up::Pass(text.to_owned());
            }
            let later = (1..=6)
                .map(|n| {
                    let text = if n % 2 == 0 {
                        r#"["NEG-MSG","neg-0-1","6100"]"#
                    } else {
                        r#"["EVENT","h0",{}]"#
                    };
                    (Duration::from_secs(10 * n), text.to_owned())
                })
                .collect();
            Up::Later(later)
        }),
        ..Play::pass()
    };
    let (_net, tap, mut run) = nip77(spread(100, w, 17), 1_000_000, play, limits()).await;
    run.actor.history(w, Class::Nip77, SessionId(101), None);
    let got = session(&mut run, SessionId(101)).await;
    assert_eq!(got.end.status, Status::Interrupted);
    let opened: Vec<Window> = frames(&tap, "NEG-OPEN", true).iter().map(asked).collect();
    let hour = Window {
        t_from: w.t_to - HOUR,
        t_to: w.t_to,
    };
    assert_eq!(opened, [w, hour]);
    let silent_ms = 2 * i64::from(limits().silent_s) * 1_000;
    let took = got.end.ended_ms - got.end.started_ms;
    assert!(took >= silent_ms && took < silent_ms + 10_000, "{took}");
}

/// Property: a month far above what the relay takes is covered in pieces, also when the relay counts nothing, names a
/// maximum that sizes no cut, and leaves a set below that maximum without an answer. It closes each `COUNT`, answers a
/// `NEG-OPEN` of a day or more with `NEG-ERR blocked` and 1,000,000, one of more than 6 h with nothing, and a shorter
/// one as NIP-77 says (relay.ditto.pub, 2026-12-23, scaled). Each silence costs one limit: the newest hour follows it,
/// no later piece is longer than half of the silent one, and with no `COUNT` none is longer than twice the last one
/// (docs/spec/collect.md#nip77, "Windows" and "Pieces"). So there are two: 22.5 h, and the 8 h that come after 1, 2 and
/// 4 h. Source of truth: the corpus, the windows of the `NEG-OPEN` frames in the tap's log, and the halves of 30 days
/// and the doubles of 1 h by hand.
#[tokio::test(start_paused = true)]
async fn month_over_the_maximum() {
    let w = Window {
        t_from: T0,
        t_to: T0 + 30 * DAY,
    };
    let play = Play {
        up: Box::new(|text| {
            let sub = || text.split('"').nth(3).unwrap();
            if text.starts_with(r#"["COUNT""#) {
                let why = "unsupported: too expensive to count";
                return Up::Answer(format!(r#"["CLOSED","{}","{why}"]"#, sub()));
            }
            if !text.starts_with(r#"["NEG-OPEN""#) {
                return Up::Pass(text.to_owned());
            }
            match number(text, "until") + 1 - number(text, "since") {
                DAY.. => {
                    let why = "blocked: too many events to sync";
                    Up::Answer(format!(r#"["NEG-ERR","{}","{why}",1000000]"#, sub()))
                }
                21_601.. => Up::Later(Vec::new()),
                _ => Up::Pass(text.to_owned()),
            }
        }),
        ..Play::pass()
    };
    let corpus = spread(1_000, w, 18);
    let (_net, tap, mut run) = nip77(corpus.clone(), 1_000_000, play, limits()).await;
    run.actor.history(w, Class::Nip77, SessionId(101), None);
    let got = session(&mut run, SessionId(101)).await;
    assert_eq!((got.end.status, got.end.window), (Status::Ok, w));
    let need: BTreeSet<EventId> = got.need.into_iter().flatten().collect();
    assert_eq!(need, corpus.iter().map(|e| e.id).collect());
    let pieces: Vec<Window> = got.pieces.iter().map(|(w, ..)| *w).collect();
    assert_tiles(&pieces, w);

    let length = |w: &Window| w.t_to - w.t_from;
    let opened: Vec<Window> = frames(&tap, "NEG-OPEN", true).iter().map(asked).collect();
    let blocked: Vec<u64> = opened.iter().map(length).filter(|n| *n >= DAY).collect();
    let halves: Vec<u64> = (0..5).map(|n| (30 * DAY) >> n).collect();
    assert_eq!(blocked, halves);
    let silent = |w: &Window| (6 * HOUR + 1..DAY).contains(&length(w));
    let silences: Vec<usize> = (0..opened.len()).filter(|i| silent(&opened[*i])).collect();
    let lengths: Vec<u64> = silences.iter().map(|i| length(&opened[*i])).collect();
    assert_eq!(lengths, [81_000, 28_800]);
    for i in silences {
        let hour = opened[i + 1];
        assert_eq!((hour.t_to, length(&hour)), (opened[i].t_to, HOUR));
    }
}

/// The tap calls `on_first` once, at the first `NEG-MSG` of the relay, before it passes it; `NEG-ERR blocked` gets
/// `max` as its 4th element.
fn at_first_msg(max: u64, on_first: impl Fn() + Send + Sync + 'static) -> Play {
    let first = AtomicBool::new(true);
    let with_max = with_max(max).down;
    Play {
        down: Box::new(move |text| {
            if text.starts_with(r#"["NEG-MSG""#) && first.swap(false, Ordering::SeqCst) {
                on_first();
            }
            with_max(text)
        }),
        ..Play::pass()
    }
}

/// Property: a host pause that begins in the middle of a reconciliation lets its `NEG-MSG` rounds end (they are no new
/// requests), and stops the next `COUNT` or `NEG-OPEN`: the session reports the lists of the piece it completed and
/// ends `refused`, covering nothing. Source of truth: the tap, which sets the pause in the actor's table when it passes
/// the relay's first `NEG-MSG`, and logs every request after it.
#[tokio::test(start_paused = true)]
async fn pause_mid_session_refuses_next_piece() {
    let w = eight_days();
    let table: Arc<OnceLock<(Table, RelayUrl)>> = Arc::new(OnceLock::new());
    let shared = table.clone();
    let play = at_first_msg(300, move || {
        let (table, url) = shared.get().unwrap();
        let pause = Pause {
            until_ms: BASE_MS + 10 * 86_400_000,
            wait_s: 600,
        };
        table.pause(url, pause);
    });
    let (_net, tap, mut run) = nip77(spread(1_000, w, 11), 300, play, limits()).await;
    assert!(table.set((run.table.clone(), run.url.clone())).is_ok());
    run.actor.history(w, Class::Nip77, SessionId(101), None);
    let got = session(&mut run, SessionId(101)).await;
    assert_eq!(got.end.status, Status::Refused);
    // The whole window was refused with a maximum, then the first quarter was counted and reconciled.
    assert_eq!(got.need.len(), 1);
    assert_eq!(got.need[0].len(), 250);
    assert_eq!(frames(&tap, "NEG-OPEN", true).len(), 2);
    assert_eq!(frames(&tap, "COUNT", true).len(), 2);
}

/// Property: `stop` in the middle of a reconciliation ends the session `interrupted` at that instant, covering
/// nothing, with no `NEG-CLOSE`; the permit of the answer and the room of the lists return. Source of truth: the tap,
/// whose relay never answers the `NEG-OPEN`, the pools and the room.
#[tokio::test(start_paused = true)]
async fn stop_mid_reconciliation() {
    let w = Window {
        t_from: T0,
        t_to: T0 + DAY,
    };
    let play = Play {
        down: Box::new(|text| (!text.starts_with(r#"["NEG-MSG""#)).then(|| text.to_owned())),
        ..Play::pass()
    };
    let (_net, tap, mut run) = nip77(spread(100, w, 12), 1_000_000, play, limits()).await;
    let local = local_of(&spread(1_000, w, 13));
    run.actor
        .history(w, Class::Nip77, SessionId(101), Some(LocalSet::from(local)));
    let open = run.open().await;
    assert_eq!(open.method, Method::Neg);
    logged(&tap, "NEG-OPEN").await;
    assert!(run.pool.in_use(PoolKind::History) > 0);
    let lists = run.lists().clone();
    assert_eq!(lists.in_use(), limits().neg_kept_max);
    let stopped_ms = run.clock.unix_ms();
    let pool = run.pool.clone();
    let rest = run.stop(Stop::Removed).await;
    let end = rest
        .iter()
        .find_map(|r| match r {
            Report::SessionEnd(e) if e.method == Method::Neg => Some(e),
            _ => None,
        })
        .unwrap();
    assert_eq!(end.status, Status::Interrupted);
    assert_eq!(end.window.t_from, end.window.t_to);
    assert_eq!(end.ended_ms, stopped_ms);
    assert!(frames(&tap, "NEG-CLOSE", true).is_empty());
    assert_eq!(lists.in_use(), 0);
    for kind in [PoolKind::Live, PoolKind::History, PoolKind::Message] {
        assert_eq!(pool.in_use(kind), 0, "{kind:?}");
    }
}

/// Property: a running reconciliation holds room for its lists alone (docs/spec/flow.md#neg-lists), and of the history
/// pool the permit of the answer alone: its local set, larger than the whole share here, counts in neither, and the
/// session covers its window like any other. Source of truth: the room and the pool, read by the tap at the first
/// `NEG-MSG` of the relay; the 2,000 ids of the relay, of which the local set lacks each 50th.
#[tokio::test(start_paused = true)]
async fn local_set_holds_no_room() {
    let w = Window {
        t_from: T0,
        t_to: T0 + DAY,
    };
    let corpus = spread(2_000, w, 14);
    let (local, lacks): (Vec<_>, Vec<_>) = corpus.iter().zip(0..).partition(|(_, i)| i % 50 != 0);
    let local: Vec<_> = local.iter().map(|(e, _)| (e.created_at, e.id)).collect();
    let mut small = limits();
    small.neg_kept_max = 100;
    let answer = u64::try_from(small.neg_message_max).unwrap();
    let rooms = (history_pool(POOL_BYTES), ListRoom::new(1_000 * ID_BYTES));
    let seen = Arc::new(OnceLock::new());
    let (read, of) = (seen.clone(), rooms.clone());
    let play = at_first_msg(1_000_000, move || {
        let _ = read.set((of.1.in_use(), of.0.in_use(PoolKind::History)));
    });
    let mut one = Beside::new(corpus.clone(), play, small, &rooms, false).await;
    one.start(w, Some(LocalSet::from(local))).await;
    let (reports, end) = one.run.until_end().await;
    assert_eq!((end.status, end.window), (Status::Ok, w));
    let need: Vec<EventId> = reports
        .iter()
        .flat_map(|r| match r {
            Report::Need { ids, .. } => ids.clone(),
            _ => Vec::new(),
        })
        .collect();
    assert_eq!(need, lacks.iter().map(|(e, _)| e.id).collect::<Vec<_>>());
    assert_eq!(seen.get(), Some(&(100, answer)));
    drop(reports);
    assert_eq!(rooms.1.in_use(), 0);
}

/// Property: with no history credit the session asks nothing and ends `no_credit`, its local set unheld; with credit
/// again the next session runs. Source of truth: the credit that the test sets; the tap's log.
#[tokio::test(start_paused = true)]
async fn no_credit_ends_the_session() {
    let w = Window {
        t_from: T0,
        t_to: T0 + DAY,
    };
    let (_net, tap, mut run) = nip77(spread(100, w, 18), 1_000_000, Play::pass(), limits()).await;
    run.pool.credit().set(0);
    let local = LocalSet::from(local_of(&spread(10, w, 19)));
    run.actor
        .history(w, Class::Nip77, SessionId(101), Some(local.clone()));
    let got = session(&mut run, SessionId(101)).await;
    assert_eq!(got.end.status, Status::NoCredit);
    assert!(tap.history().is_empty());
    assert_eq!(run.pool.in_use(PoolKind::History), 0);

    run.pool.credit().set(POOL_BYTES);
    run.actor
        .history(w, Class::Nip77, SessionId(102), Some(local));
    let got = session(&mut run, SessionId(102)).await;
    assert_eq!((got.end.status, got.end.remote_ids), (Status::Ok, 100));
}

/// Where the credit falls to 0 in the middle of a NIP-77 session (`credit_falls_to_zero_mid_session`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Fall {
    /// As the `COUNT` reaches the relay: its answer comes with no reservation to read it from (the finding of #606 on
    /// the review of #1878).
    AtCount,
    /// The `COUNT` is answered under a credit of a few bytes, and the `NEG-OPEN` waits for room; then the credit falls.
    BeforeOpen,
    /// As the `NEG-OPEN` reaches the relay: its answer is read from its reservation, and the permit of the next round
    /// does not come (the finding of #606 from #1501).
    AtOpen,
    /// Hostile: as the first `NEG-MSG` of the actor reaches the tap, which answers it in place of the relay with a
    /// `NOTICE` larger than the reservation of the round.
    PastRound,
}

/// Property (case table): no wait of a NIP-77 session for room outlasts the credit (docs/spec/collect.md#scheduler,
/// "Budget"; docs/spec/collect.md#nip77): when the governor removes it mid-session, the `COUNT` answer, the
/// `NEG-OPEN`, the next round and an answer past its reservation wait for no credit, and the session ends `no_credit` at
/// once, covering nothing, with its local set given back. A reconciliation that the relay still holds gets its
/// `NEG-CLOSE`. Before the fix each case waited for credit with no end (no session end in 48 h of the paused clock).
/// Race: the credit falls while the request is on the wire (`AtOpen`): the answer that its reservation covers is still
/// read, and only what comes after it stops. Restricted: a credit of 1,000 B above the bytes in use is no credit 0
/// (`BeforeOpen`): the `NEG-OPEN` waits for room, and only the fall to 0 ends the session. Once the credit is back, the
/// next session of the window runs `ok` on the same actor. Source of truth: the credit that the tap sets as it reads
/// each frame; the tap's log; the pool's own count.
#[tokio::test(start_paused = true)]
async fn credit_falls_to_zero_mid_session() {
    let w = Window {
        t_from: T0,
        t_to: T0 + DAY,
    };
    for fall in [
        Fall::AtCount,
        Fall::BeforeOpen,
        Fall::AtOpen,
        Fall::PastRound,
    ] {
        let case = format!("{fall:?}");
        let pool: Arc<OnceLock<Pool>> = Arc::new(OnceLock::new());
        // The length of the first `NEG-MSG` of the relay: the reservation of the round after it is twice that.
        let first = Arc::new(AtomicU64::new(0));
        let (seen, last) = (pool.clone(), first.clone());
        // The credit falls once: the session after it runs with the credit back.
        let armed = AtomicBool::new(true);
        let down = with_max(1_000_000).down;
        let play = Play {
            up: Box::new(move |text| {
                // The live `REQ` passes before the test has the pool.
                let Some(pool) = seen.get() else {
                    return Up::Pass(text.to_owned());
                };
                let kind = text.split('"').nth(1).unwrap_or_default();
                let hit = matches!(
                    (fall, kind),
                    (Fall::AtCount | Fall::BeforeOpen, "COUNT")
                        | (Fall::AtOpen, "NEG-OPEN")
                        | (Fall::PastRound, "NEG-MSG")
                );
                if !hit || !armed.swap(false, Ordering::SeqCst) {
                    return Up::Pass(text.to_owned());
                }
                match (fall, kind) {
                    (Fall::AtCount, "COUNT") | (Fall::AtOpen, "NEG-OPEN") => {
                        pool.credit().set(0);
                    }
                    (Fall::BeforeOpen, "COUNT") => {
                        pool.credit().set(pool.in_use(PoolKind::History) + 1_000);
                    }
                    (Fall::PastRound, "NEG-MSG") => {
                        pool.credit().set(0);
                        let past = 2 * last.load(Ordering::SeqCst) + 1_000;
                        let past = usize::try_from(past).unwrap();
                        return Up::Answer(format!(r#"["NOTICE","{}"]"#, "x".repeat(past)));
                    }
                    _ => {}
                }
                Up::Pass(text.to_owned())
            }),
            down: Box::new(move |text| {
                if text.starts_with(r#"["NEG-MSG""#) {
                    let len = u64::try_from(text.len()).unwrap();
                    let _ = first.compare_exchange(0, len, Ordering::SeqCst, Ordering::SeqCst);
                }
                down(text)
            }),
        };
        let (_net, tap, mut run) = nip77(spread(1_000, w, 40), 1_000_000, play, limits()).await;
        assert!(pool.set(run.pool.clone()).is_ok());
        let local = LocalSet::from(local_of(&spread(1_000, w, 41)));
        run.actor
            .history(w, Class::Nip77, SessionId(101), Some(local.clone()));
        if fall == Fall::BeforeOpen {
            logged(&tap, "COUNT").await;
            for _ in 0..1_000 {
                turn().await;
            }
            assert!(frames(&tap, "NEG-OPEN", true).is_empty(), "{case}: no wait");
            run.pool.credit().set(0);
        }
        let got = session(&mut run, SessionId(101)).await;
        assert_eq!(got.end.status, Status::NoCredit, "{case}");
        assert_eq!(run.pool.in_use(PoolKind::History), 0, "{case}");
        let out = |kind| frames(&tap, kind, true).len();
        let want = match fall {
            Fall::AtCount | Fall::BeforeOpen => (1, 0, 0, 0),
            Fall::AtOpen => (1, 1, 0, 1),
            Fall::PastRound => (1, 1, 1, 0),
        };
        if fall == Fall::AtOpen {
            // The tap logs a frame a few turns after the actor sent it.
            logged(&tap, "NEG-CLOSE").await;
        }
        assert_eq!(
            (
                out("COUNT"),
                out("NEG-OPEN"),
                out("NEG-MSG"),
                out("NEG-CLOSE")
            ),
            want,
            "{case}"
        );

        run.pool.credit().set(POOL_BYTES);
        run.actor
            .history(w, Class::Nip77, SessionId(102), Some(local));
        let got = session(&mut run, SessionId(102)).await;
        assert_eq!(
            (got.end.status, got.end.remote_ids),
            (Status::Ok, 1_000),
            "{case}"
        );
    }
}

/// The tap answers each `COUNT` of the actor with `answer(sub)` in place of the relay.
fn count_answered(answer: fn(&str) -> String) -> Play {
    Play {
        up: Box::new(move |text| {
            if text.starts_with(r#"["COUNT""#) {
                Up::Answer(answer(text.split('"').nth(3).unwrap()))
            } else {
                Up::Pass(text.to_owned())
            }
        }),
        ..Play::pass()
    }
}

/// Property (case table): a `COUNT` refused with `CLOSED rate-limited:` or a rate `NOTICE` pauses the host, for the
/// relay's own milliseconds when it names them, halves its request rate, and ends the session `refused` with no
/// `NEG-OPEN` (docs/spec/collect.md#backoff, rules 3 to 5); a `NOTICE` with no rate word only makes the relay one
/// without `COUNT`, and the session ends `ok` with no pause. Source of truth: the tap, which answers the `COUNT` in
/// place of the relay; the start values of #backoff.
#[tokio::test(start_paused = true)]
async fn count_refusal_pauses_host() {
    let w = Window {
        t_from: T0,
        t_to: T0 + DAY,
    };
    // The answer to the `COUNT`, and the refusal it is with the first wait it gives, if any.
    type Row = (&'static str, fn(&str) -> String, Option<(Refusal, u32)>);
    let rows: [Row; 3] = [
        (
            "closed",
            |sub| format!(r#"["CLOSED","{sub}","rate-limited: slow down","120000"]"#),
            Some((Refusal::ClosedRateLimited, 120)),
        ),
        (
            "notice",
            |_| r#"["NOTICE","Rate limit exceeded"]"#.to_owned(),
            Some((Refusal::Notice(RateWord::Rate), 60)),
        ),
        (
            "other notice",
            |_| r#"["NOTICE","unknown message type"]"#.to_owned(),
            None,
        ),
    ];
    for (row, answer, want) in rows {
        let (_net, tap, mut run) = nip77(
            spread(100, w, 20),
            1_000_000,
            count_answered(answer),
            limits(),
        )
        .await;
        run.actor.history(w, Class::Nip77, SessionId(101), None);
        let got = session(&mut run, SessionId(101)).await;
        assert_eq!(frames(&tap, "COUNT", true).len(), 1, "{row}");
        match want {
            Some((refusal, wait_s)) => {
                assert_eq!(got.end.status, Status::Refused, "{row}");
                assert_eq!(got.refused, [refusal], "{row}");
                assert_paused(&run, wait_s);
                assert!(frames(&tap, "NEG-OPEN", true).is_empty(), "{row}");
            }
            None => {
                assert_eq!((got.end.status, got.end.remote_ids), (Status::Ok, 100));
                assert_not_paused(&run, &got);
            }
        }
    }
}

/// Property (case table): a rate `NOTICE` while the `NEG-OPEN` waits for its first answer refuses it: the host pauses,
/// the session ends `refused`, and the reconciliation, which the relay may still hold, gets its `NEG-CLOSE`
/// (docs/spec/collect.md#backoff, rule 5). The same `NOTICE` after the relay answered the `NEG-OPEN` refuses nothing:
/// the round it follows goes unanswered, and at the silence the day is cut into smaller sets, which need no such round,
/// with no pause. Source of truth: the tap, which answers the first `NEG-OPEN` or each `NEG-MSG` of the actor in place
/// of the relay; the relay's set.
#[tokio::test(start_paused = true)]
async fn neg_open_notice_refuses() {
    const NOTICE: &str = r#"["NOTICE","slow down: rate limit"]"#;
    let w = Window {
        t_from: T0,
        t_to: T0 + DAY,
    };
    for kind in ["NEG-OPEN", "NEG-MSG"] {
        let head = format!(r#"["{kind}""#);
        let play = Play {
            up: Box::new(move |text| {
                if text.starts_with(&head) {
                    Up::Answer(NOTICE.to_owned())
                } else {
                    Up::Pass(text.to_owned())
                }
            }),
            ..Play::pass()
        };
        // 20,000 ids that the local set lacks: the reconciliation takes more than one round.
        let (_net, tap, mut run) = nip77(spread(20_000, w, 21), 1_000_000, play, limits()).await;
        run.actor.history(w, Class::Nip77, SessionId(101), None);
        let got = session(&mut run, SessionId(101)).await;
        assert_eq!(frames(&tap, "NOTICE", false).len(), 1, "{kind}");
        if kind == "NEG-OPEN" {
            assert_eq!(got.end.status, Status::Refused);
            assert_eq!(got.refused, [Refusal::Notice(RateWord::Rate)]);
            assert_paused(&run, 60);
            logged(&tap, "NEG-CLOSE").await;
        } else {
            assert_eq!((got.end.status, got.end.remote_ids), (Status::Ok, 20_000));
            assert_not_paused(&run, &got);
        }
        // Of a cut day: the whole, 1 h, 2 h, 4 h, 8 h, 9 h.
        let opened = if kind == "NEG-OPEN" { 1 } else { 6 };
        assert_eq!(frames(&tap, "NEG-OPEN", true).len(), opened, "{kind}");
    }
}

/// Property: the history socket of a NIP-77 session that its relay refuses at the upgrade, HTTP 429 with
/// `Retry-After: 120`, pauses the host for those 120 s, halves its request rate, and ends the session `refused` with
/// no request (docs/spec/collect.md#backoff). Source of truth: a relay of the test that upgrades the first connection,
/// the live one, and answers the second with the 429 it writes.
#[tokio::test(start_paused = true)]
async fn history_dial_refused() {
    use futures_util::{SinkExt, StreamExt};
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    use tokio_tungstenite::tungstenite::Message;

    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let mut run = spawn_limits(Some(listener.local_addr().unwrap()), None, limits());
    let (tcp, _) = listener.accept().await.unwrap();
    tcp.set_nodelay(true).unwrap();
    let (mut to_actor, mut from_actor) =
        tokio_tungstenite::accept_async(tcp).await.unwrap().split();
    // The live socket: each `REQ` gets its `EOSE`; every frame of the actor is kept.
    let seen = Arc::new(std::sync::Mutex::new(Vec::<String>::new()));
    let kept = seen.clone();
    tokio::spawn(async move {
        while let Some(Ok(msg)) = from_actor.next().await {
            let Message::Text(text) = msg else { continue };
            kept.lock().unwrap().push(text.to_string());
            if text.starts_with(r#"["REQ""#) {
                let sub = text.split('"').nth(3).unwrap().to_owned();
                let eose = format!(r#"["EOSE","{sub}"]"#);
                if to_actor.send(Message::text(eose)).await.is_err() {
                    return;
                }
            }
        }
    });
    assert_eq!(run.open().await.method, Method::Live);
    let w = Window {
        t_from: T0,
        t_to: T0 + DAY,
    };
    run.actor.history(w, Class::Nip77, SessionId(101), None);
    let (mut tcp, _) = listener.accept().await.unwrap();
    let mut head = Vec::new();
    while !head.ends_with(b"\r\n\r\n") {
        let mut byte = [0];
        assert_eq!(tcp.read(&mut byte).await.unwrap(), 1);
        head.push(byte[0]);
    }
    tcp.write_all(
        b"HTTP/1.1 429 Too Many Requests\r\nRetry-After: 120\r\nContent-Length: 0\r\n\r\n",
    )
    .await
    .unwrap();
    let got = session(&mut run, SessionId(101)).await;
    assert_eq!(got.end.status, Status::Refused);
    assert_eq!(got.refused, [Refusal::Http(429)]);
    assert_paused(&run, 120);
    let seen = seen.lock().unwrap().clone();
    assert!(
        seen.iter().all(|t| t.starts_with(r#"["REQ""#)),
        "only the live socket asked: {seen:?}"
    );
}

/// A NIP-77 relay whose first session ran `ok` and left the history socket open, then every request slot of its host
/// taken for the minute: the next session's `COUNT` waits for a slot with no dial and no read on the way. The tap, the
/// run, and the number of `COUNT`s sent so far.
async fn waiting_for_a_slot(w: Window) -> (bigbrotr_replay::Handle, Tap, Run, usize) {
    let (net, tap, mut run) = nip77(spread(100, w, 22), 1_000_000, Play::pass(), limits()).await;
    let counts = queue_for_a_slot(&tap, &mut run, w).await;
    (net, tap, run, counts)
}

/// `waiting_for_a_slot` on an actor of the test; the number of `COUNT`s sent so far.
async fn queue_for_a_slot(tap: &Tap, run: &mut Run, w: Window) -> usize {
    run.actor.history(w, Class::Nip77, SessionId(101), None);
    assert_eq!(session(run, SessionId(101)).await.end.status, Status::Ok);
    while run.table.try_request(&run.url).is_ok() {}
    let counts = frames(tap, "COUNT", true).len();
    run.actor.history(w, Class::Nip77, SessionId(102), None);
    let open = run.held().await;
    assert!(matches!(open, Report::SessionOpen(o) if o.session == SessionId(102)));
    for _ in 0..100 {
        turn().await;
    }
    counts
}

/// Property: the credit falls to 0 while the `COUNT` of a session waits for a slot of the host ceiling: when the slot
/// comes, the `COUNT` does not go out, whose answer would not be read, and the session ends `no_credit`, covering nothing
/// (docs/spec/collect.md#nip77, "Windows"; docs/spec/collect.md#scheduler, "Budget"). Before the fix the `COUNT` went
/// out after its slot (the finding of the review of PR #1920). Race: the credit falls after the check before the dial
/// passed. Source of truth: the credit that the test sets; the tap's log; the pool's own count.
#[tokio::test(start_paused = true)]
async fn credit_0_while_waiting_for_a_slot() {
    let w = Window {
        t_from: T0,
        t_to: T0 + DAY,
    };
    let (_net, tap, mut run, counts) = waiting_for_a_slot(w).await;
    run.pool.credit().set(0);
    let (before, end) = run.until_end().await;
    assert_eq!(
        (end.session, end.status),
        (SessionId(102), Status::NoCredit)
    );
    assert_eq!(end.window.t_from, end.window.t_to);
    assert!(before.is_empty(), "{before:?}");
    assert_eq!(frames(&tap, "COUNT", true).len(), counts);
    assert_eq!(run.pool.in_use(PoolKind::History), 0);
}

/// Property: while the `COUNT` of a session waits for a slot of the host ceiling on the open history socket, the
/// status snapshot holds the permit of its samples (`credit_bytes`, docs/spec/flow.md#status); before, it held 0 up
/// to the first read. Source of truth: the pool's own count, and the reservation of the samples.
#[tokio::test(start_paused = true)]
async fn credit_while_waiting_for_a_slot() {
    let w = Window {
        t_from: T0,
        t_to: T0 + DAY,
    };
    let (_net, tap) = tapped(spread(100, w, 22), 1_000_000, Play::pass()).await;
    let rooms = (history_pool(POOL_BYTES), ListRoom::new(POOL_BYTES));
    let mut run = spawn_rooms(tap.addr, limits(), rooms, true);
    let counts = queue_for_a_slot(&tap, &mut run, w).await;
    assert_eq!(frames(&tap, "COUNT", true).len(), counts);
    let held = run.pool.in_use(PoolKind::History);
    assert_eq!(held, SAMPLES_BYTES);
    assert_eq!(run.actor.status().credit_bytes, held);
}

/// Property: a refusal of another session of the host, while this session's request waits for room under the host
/// ceiling, stops that request: the session ends `refused` with nothing sent, and reports no refusal of its own,
/// which the relay never gave (docs/spec/collect.md#backoff, rule 3). Source of truth: the pause that the test writes
/// into the shared table, as the other session does; the tap's log.
#[tokio::test(start_paused = true)]
async fn pause_while_waiting_for_a_slot() {
    let w = Window {
        t_from: T0,
        t_to: T0 + DAY,
    };
    let (_net, tap, mut run, counts) = waiting_for_a_slot(w).await;
    run.table
        .refused(&run.url, Refusal::ClosedRateLimited, Some(120), 0);
    let (before, end) = run.until_end().await;
    assert_eq!((end.session, end.status), (SessionId(102), Status::Refused));
    assert_eq!(end.window.t_from, end.window.t_to);
    assert!(before.is_empty(), "{before:?}");
    assert_eq!(frames(&tap, "COUNT", true).len(), counts);
    assert_eq!(run.table.pace_of(&run.url), REQUESTS_PER_MINUTE / 2);
}

/// Property: `stop` while the session's request waits for room under the host ceiling ends it `interrupted` at the
/// stop instant, covering nothing, with nothing sent and every permit back. Source of truth: the tap's log, the pools.
#[tokio::test(start_paused = true)]
async fn stop_while_waiting_for_a_slot() {
    let w = Window {
        t_from: T0,
        t_to: T0 + DAY,
    };
    let (_net, tap, run, counts) = waiting_for_a_slot(w).await;
    let stopped_ms = run.clock.unix_ms();
    let pool = run.pool.clone();
    let rest = run.stop(Stop::Removed).await;
    let end = rest
        .iter()
        .find_map(|r| match r {
            Report::SessionEnd(e) if e.session == SessionId(102) => Some(e),
            _ => None,
        })
        .unwrap();
    assert_eq!(end.status, Status::Interrupted);
    assert_eq!(end.window.t_from, end.window.t_to);
    assert_eq!(end.ended_ms, stopped_ms);
    assert_eq!(frames(&tap, "COUNT", true).len(), counts);
    for kind in [PoolKind::Live, PoolKind::History, PoolKind::Message] {
        assert_eq!(pool.in_use(kind), 0, "{kind:?}");
    }
}

/// Property: two relays of one host, each in a NIP-77 session: the first refuses the `NEG-OPEN` with `NEG-ERR
/// rate-limited:` while the `COUNT` of the second is in flight; the second relay then refuses that `COUNT` with
/// `CLOSED rate-limited:`. Each session ends `refused` and each actor reports its refusal, but the host gets one pause
/// of the first wait and one halving of its request rate: the second refusal answers a request sent before the pause
/// (docs/spec/collect.md#backoff, rule 4). Source of truth: the two taps, the start values of #backoff.
#[tokio::test(start_paused = true)]
async fn refused_beside_a_session_in_flight() {
    let w = Window {
        t_from: T0,
        t_to: T0 + DAY,
    };
    let first_play = Play {
        up: Box::new(|text| {
            if text.starts_with(r#"["NEG-OPEN""#) {
                let sub = text.split('"').nth(3).unwrap();
                Up::Answer(format!(r#"["NEG-ERR","{sub}","rate-limited: slow down"]"#))
            } else {
                Up::Pass(text.to_owned())
            }
        }),
        ..Play::pass()
    };
    let (net, _first_tap, mut first) =
        nip77(spread(100, w, 23), 1_000_000, first_play, limits()).await;
    // The second relay answers its `COUNT` 20 s later; the clock is held until the first session ends.
    let second_play = Play {
        up: Box::new(|text| {
            if text.starts_with(r#"["COUNT""#) {
                let sub = text.split('"').nth(3).unwrap();
                let closed = format!(r#"["CLOSED","{sub}","rate-limited: slow down"]"#);
                Up::Later(vec![(Duration::from_secs(20), closed)])
            } else {
                Up::Pass(text.to_owned())
            }
        }),
        ..Play::pass()
    };
    let second_tap = Tap::play(net.addr(0), second_play).await;
    let mut second = first.beside(second_tap.addr, bigbrotr_core::RelayId(9));
    assert_eq!(second.open().await.method, Method::Live);
    second.actor.history(w, Class::Nip77, SessionId(201), None);
    assert!(matches!(second.held().await, Report::SessionOpen(_)));
    logged(&second_tap, "COUNT").await;

    first.actor.history(w, Class::Nip77, SessionId(101), None);
    let mut reports = Vec::new();
    let end = loop {
        match first.held().await {
            Report::SessionEnd(e) => break e,
            other => reports.push(other),
        }
    };
    assert_eq!((end.session, end.status), (SessionId(101), Status::Refused));
    assert!(matches!(
        reports.as_slice(),
        [
            Report::SessionOpen(_),
            Report::Refused {
                refusal: Refusal::ClosedRateLimited,
                ..
            }
        ]
    ));
    let pause = first.table.paused(&first.url).unwrap();
    assert_eq!(pause.wait_s, 60);
    assert_eq!(first.table.pace_of(&first.url), REQUESTS_PER_MINUTE / 2);

    let (before, end) = second.until_end().await;
    assert_eq!((end.session, end.status), (SessionId(201), Status::Refused));
    assert!(matches!(
        before.as_slice(),
        [Report::Refused {
            refusal: Refusal::ClosedRateLimited,
            ..
        }]
    ));
    assert_eq!(first.table.paused(&first.url), Some(pause));
    assert_eq!(first.table.pace_of(&first.url), REQUESTS_PER_MINUTE / 2);
    assert!(frames(&second_tap, "NEG-OPEN", true).is_empty());
}

/// Property: a complete NIP-77 round is a successful request, so the run of refusals of its host ends once the host has
/// been quiet for the wait of its last pause, and not before (docs/spec/collect.md#backoff). The relay refuses each
/// `NEG-OPEN` with `NEG-ERR rate-limited:` but the second and the fourth. The second reconciles at the end of the
/// first pause, and the third is refused right after it: 120 s. The fourth reconciles at the end of that pause, and
/// the fifth is refused 120 s later: 60 s again. Source of truth: the tap, which counts the `NEG-OPEN`s; the start
/// values of #backoff.
#[tokio::test(start_paused = true)]
async fn success_and_quiet_end_the_refusal_run() {
    let w = Window {
        t_from: T0,
        t_to: T0 + DAY,
    };
    let opens = AtomicU64::new(0);
    let play = Play {
        up: Box::new(move |text| {
            if text.starts_with(r#"["NEG-OPEN""#)
                && opens.fetch_add(1, Ordering::SeqCst).is_multiple_of(2)
            {
                let sub = text.split('"').nth(3).unwrap();
                Up::Answer(format!(r#"["NEG-ERR","{sub}","rate-limited: slow down"]"#))
            } else {
                Up::Pass(text.to_owned())
            }
        }),
        ..Play::pass()
    };
    let (_net, _tap, mut run) = nip77(spread(100, w, 24), 1_000_000, play, limits()).await;
    for (id, quiet_s, refused) in [
        (101, 0, Some(60)),
        (102, 0, None),
        (103, 0, Some(120)),
        (104, 0, None),
        (105, 120, Some(60)),
    ] {
        if let Some(pause) = run.table.paused(&run.url) {
            let left = pause.until_ms - run.clock.unix_ms();
            tokio::time::advance(Duration::from_millis(u64::try_from(left).unwrap())).await;
        }
        tokio::time::advance(Duration::from_secs(quiet_s)).await;
        run.actor.history(w, Class::Nip77, SessionId(id), None);
        let got = session(&mut run, SessionId(id)).await;
        let want = refused.map_or(Status::Ok, |_| Status::Refused);
        assert_eq!(got.end.status, want, "{id}");
        let wait_s = run.table.paused(&run.url).map(|p| p.wait_s);
        assert_eq!(wait_s, refused, "{id}");
    }
}
