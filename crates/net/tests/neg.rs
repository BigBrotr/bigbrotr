//! Two sets of ids are compared by NIP-77: the client ends with the two differences and with nothing else, whatever the
//! relay sends, and every comparison ends. The server answers any client within its limits.
//! Source of truth: the sets themselves; the `negentropy` crate as the other side; frames written by hand after the
//! layout of the protocol, and read with string operations of this file.

#![allow(clippy::unwrap_used, clippy::panic)]

use std::collections::BTreeSet;
use std::ops::Range;
use std::sync::Arc;

use bigbrotr_core::{EventId, Kind, Window};
use bigbrotr_net::msg::{ClientMsg, RelayMsg};
use bigbrotr_net::neg::{
    self, Caps, Client, MESSAGE_MAX, NegError, Refused, SET_MAX, ServerSet, Step,
};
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

/// The ids that the relay alone has, and those that we alone have.
type Lists = (Vec<EventId>, Vec<EventId>);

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
            Step::Done { need, have } => {
                assert_eq!(client.close().encode(), format!(r#"["NEG-CLOSE","{sub}"]"#));
                return (need, have);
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
    let have = inside.difference(&relay).map(|(_, id)| EventId(*id));
    (need, have.collect())
}

proptest! {
    #![proptest_config(ProptestConfig {
        failure_persistence: None,
        ..ProptestConfig::with_cases(256)
    })]

    /// The client ends with the two differences of the sets, whatever the sets, the window and the size of a frame.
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
        RelayMsg::NegErr { sub, reason } => RelayMsg::NegErr { sub, reason },
        other => panic!("{other:?}"),
    }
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

/// Only `blocked` says that the set is too large. A relay writes what follows it as it likes.
#[test]
fn a_relay_that_compares_nothing() {
    for (text, want) in [
        (r#""blocked: too many records",1000000"#, Step::Blocked),
        (r#""blocked: too many records""#, Step::Blocked),
        (r#""blocked","a word""#, Step::Blocked),
        (
            r#""closed: shutting down",5"#,
            Step::Error(NegError::Closed {
                reason: "closed: shutting down".to_owned(),
            }),
        ),
    ] {
        let msg = relay_text(&format!(r#"["NEG-ERR","neg-0-100",{text}]"#));
        assert_eq!(small_client(0..100).on_msg(&msg), want, "{text}");
    }
}

/// 2 MiB is read; of a larger message no byte is.
#[test]
fn the_largest_message() {
    assert!(matches!(
        RelayMsg::parse_neg(&frame_of(MESSAGE_MAX)),
        Ok(RelayMsg::NegMsg { .. })
    ));
    assert_eq!(
        RelayMsg::parse_neg(&frame_of(MESSAGE_MAX + 1)),
        Err(NegError::TooLarge)
    );
}

/// A relay that brings the comparison no further ends it: one that repeats itself, and one that asks the same again in
/// other words.
#[test]
fn a_relay_that_goes_round() {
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

/// 64 ids at seconds 0, 7, …, 441 of the window `[0, 1000)`.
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

/// A frame that is cut inside a range ends no comparison: it is an error, at each byte. A frame that ends where a range
/// ends is whole, as what lies above its last bound is equal. The first two are what a real relay sent: its answer cut
/// after the bound, and after the mode.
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

/// The protocol keeps the second 2^64 − 1 for its open bound: an id there is in no set, also in the widest window.
#[test]
fn last_second_id_left_out() {
    let (a, b) = ([0xaa; 32], [0xbb; 32]);
    let got = reconcile(0..u64::MAX, &[(u64::MAX, a), (5, b)], &[(5, b)], 4_096);
    assert_eq!(got, (vec![], vec![]));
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
            have: vec![EventId(a)],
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
    let err = || {
        Ok(RelayMsg::NegErr {
            sub: "s".to_string(),
            reason: "blocked".to_string(),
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
        (br#"["NEG-ERR","s","blocked"]"#, err()),
        // The largest set that the relay compares, in any form.
        (br#"["NEG-ERR","s","blocked",1000000]"#, err()),
        (br#"["NEG-ERR","s","blocked",{"max":[5]}]"#, err()),
        (br#"["NEG-MSG","s","0"]"#, Err(NegError::BadHex)),
        (br#"["NEG-MSG","s","zz"]"#, Err(NegError::BadHex)),
        (br#"["NEG-MSG","s","61",1]"#, Err(NegError::Malformed)),
        (br#"["NEG-MSG","s",61]"#, Err(NegError::Malformed)),
        (br#"["NEG-MSG","s"]"#, Err(NegError::Malformed)),
        (br#"["NEG-MSG","s","61"] x"#, Err(NegError::Malformed)),
        (br#"["NEG-MSG","s","61"]]"#, Err(NegError::Malformed)),
        (br#"["NEG-ERR","s","blocked",]"#, Err(NegError::Malformed)),
        (
            br#"["NEG-ERR","s","blocked",1,2]"#,
            Err(NegError::Malformed),
        ),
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
    for (frame, kind) in [
        (&br#" ["NEG-MSG","s","00"]"#[..], Some("NEG-MSG")),
        (br#"["COUNT""#, Some("COUNT")),
        (br#"{"COUNT":1}"#, None),
        (b"[5]", None),
    ] {
        assert_eq!(RelayMsg::kind(frame).as_deref(), kind);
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

/// A frame of ours has 4,096 to 500,000 bytes, whatever is asked: below, the protocol does not start; above, strfry
/// drops it.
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
            Step::Done { need, .. } => {
                assert_eq!(need.len(), 150_000);
                break;
            }
            other => panic!("{other:?}"),
        }
        largest = largest.max(sent.len());
    }
    assert!(largest > 400_000 && largest <= 500_000, "{largest}");
}

// The server side: the messages and answers are written by hand in the layout of the protocol.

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
        let end = Step::Done { need, have: vec![] };
        assert!(step == end, "{} ids of the client differ", missing.len());
    }
}
