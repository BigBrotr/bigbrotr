//! Property: the NIP-77 client gives the set differences of a reconciliation and ends every session that cannot
//! advance (docs/spec/collect.md#nip77, docs/spec/code.md#fuzz `neg_msg`).
//! Source of truth: the generated sets themselves, compared by set difference; the relay side is the `negentropy`
//! crate in process, and the frames are read with string operations of this file, not with `neg`'s own parser.

// clippy.toml allows unwrap in #[test] functions only; the helpers below are test code too.
#![allow(clippy::unwrap_used, clippy::panic)]

use std::collections::BTreeSet;
use std::ops::Range;

use bigbrotr_core::EventId;
use bigbrotr_net::neg::{Client, ClientMsg, MESSAGE_MAX, NegError, RelayMsg, Step};
use negentropy::{Id, Negentropy, NegentropyStorageVector};
use proptest::collection;
use proptest::prelude::*;
use rand::rngs::StdRng;
use rand::{RngExt, SeedableRng};

fn hex(bytes: &[u8]) -> String {
    bytes.iter().map(|b| format!("{b:02x}")).collect()
}

fn unhex(s: &str) -> Vec<u8> {
    (0..s.len())
        .step_by(2)
        .map(|i| u8::from_str_radix(&s[i..i + 2], 16).unwrap())
        .collect()
}

fn sub(window: &Range<u64>) -> String {
    format!("neg-{}-{}", window.start, window.end)
}

/// The payload of a client frame: its last JSON string.
fn payload(frame: &str) -> Vec<u8> {
    unhex(frame.rsplit('"').nth(1).unwrap())
}

fn relay_frame(sub: &str, payload: &[u8]) -> RelayMsg {
    RelayMsg::parse(format!(r#"["NEG-MSG","{sub}","{}"]"#, hex(payload)).as_bytes()).unwrap()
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

/// One whole session between the client and the relay; every client frame is checked against the limits.
fn reconcile(
    window: Range<u64>,
    local: &[(u64, [u8; 32])],
    remote: &[(u64, [u8; 32])],
    frame: u64,
) -> Lists {
    let local = local.iter().map(|(at, id)| (*at, EventId(*id))).collect();
    let mut client = Client::new(window.clone(), local, usize::try_from(frame).unwrap()).unwrap();
    let mut relay = relay(remote, frame);
    let sub = sub(&window);
    let open = client.open().encode();
    let head = format!(
        r#"["NEG-OPEN","{sub}",{{"since":{},"until":{}}},""#,
        window.start,
        window.end - 1
    );
    assert!(open.starts_with(&head), "{open}");
    let mut to_relay = payload(&open);
    for _ in 0..10_000 {
        assert!(to_relay.len() <= usize::try_from(frame).unwrap());
        let answer = relay.reconcile(&to_relay).unwrap();
        match client.on_msg(&relay_frame(&sub, &answer)) {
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
                3 => collection::vec(item, 0..4_000),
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

proptest! {
    #![proptest_config(ProptestConfig::with_cases(256))]

    /// `lists_equal_set_difference` of #580.
    #[test]
    fn lists_equal_set_difference((window, local, remote) in case()) {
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
        let remote_ids = u64::try_from(relay.len()).unwrap();
        for frame in [4_096, 500_000] {
            let got = reconcile(window.clone(), &local, &remote, frame);
            prop_assert_eq!(got, (need.clone(), have.clone(), remote_ids), "frame {}", frame);
        }
    }
}

fn small_client(window: Range<u64>) -> Client {
    Client::new(window, vec![(10, EventId([0xaa; 32]))], 4_096).unwrap()
}

fn relay_text(text: &str) -> RelayMsg {
    RelayMsg::parse(text.as_bytes()).unwrap()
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
        RelayMsg::parse(&frame_of(MESSAGE_MAX)),
        Ok(RelayMsg::Msg { .. })
    ));
    assert_eq!(
        RelayMsg::parse(&frame_of(MESSAGE_MAX + 1)),
        Err(NegError::TooLarge)
    );

    // A relay that repeats one state, after a cycle of one and of two rounds: the client ends within that cycle.
    let mut rng = StdRng::seed_from_u64(7);
    let local: Vec<(u64, [u8; 32])> = (0..5_000).map(|i| (i % 900, rng.random())).collect();
    let remote: Vec<(u64, [u8; 32])> = (0..5_000).map(|i| (i % 900, rng.random())).collect();
    let local_ids: Vec<(u64, EventId)> = local.iter().map(|(at, id)| (*at, EventId(*id))).collect();
    for cycle in [1, 2] {
        let mut client = Client::new(0..1_000, local_ids.clone(), 4_096).unwrap();
        let mut relay = relay(&remote, 4_096);
        let mut sent = payload(&client.open().encode());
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
    let mut client = hostile_client();
    let mut steps = Vec::new();
    for r in 0..2 {
        steps.push(client.on_msg(&relay_frame("neg-0-1000", &hostile_payload(r, 1_000, 0))));
    }
    assert!(matches!(steps[0], Step::Send(_)), "{:?}", steps[0]);
    assert_eq!(steps[1], Step::Error(NegError::NoProgress));
}

/// The client of the fuzz target `neg_msg`: 64 ids at seconds 0, 7, …, 441 of the window `[0, 1000)`.
fn hostile_client() -> Client {
    let local = (0u8..64)
        .map(|i| (u64::from(i) * 7, EventId([i; 32])))
        .collect();
    Client::new(0..1_000, local, 4_096).unwrap()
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

/// Round `r` of a hostile relay: an id list up to second 0 with `ids` new ids, then a fingerprint range that never
/// matches, up to second `top` (0: the open end).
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

/// A relay that names a new bound each round makes a new client frame each round, so the repeat check never fires.
/// With new ids each round the session ends when `need` passes `SET_MAX` (1,000,000), in round 1,001; without ids,
/// when the rounds pass 64 + (64 local ids + 1,000,000) / 16 = 62,568, the bound of `Client`.
#[test]
fn endless_relay_is_cut() {
    let run = |ids: u32| {
        let mut client = hostile_client();
        for r in 0..100_000u32 {
            let payload = hostile_payload(r, ids, 2_000 + u64::from(r));
            match client.on_msg(&relay_frame("neg-0-1000", &payload)) {
                Step::Send(_) => {}
                end => return (r + 1, end),
            }
        }
        panic!("no end after 100,000 rounds");
    };
    assert_eq!(run(1_000), (1_001, Step::Error(NegError::SetTooLarge)));
    assert_eq!(run(0), (62_569, Step::Error(NegError::TooManyRounds)));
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
        Client::new(5..5, Vec::new(), 4_096),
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
        Ok(RelayMsg::Msg {
            sub: sub.to_string(),
            payload: payload.to_vec(),
        })
    };
    let err = |max| {
        Ok(RelayMsg::Err {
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
        (br#"["EVENT","s","61"]"#, Err(NegError::Malformed)),
        (br#"["NEG-OPEN","s","61"]"#, Err(NegError::Malformed)),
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
            &RelayMsg::parse(raw),
            want,
            "{}",
            String::from_utf8_lossy(raw)
        );
    }
}

/// The frames the client writes, as NIP-77 spells them.
#[test]
fn client_frames_encode() {
    let client = Client::new(1_000..2_000, vec![(1_500, EventId([0x11; 32]))], 4_096).unwrap();
    let open = client.open();
    let ClientMsg::Open { payload, .. } = &open else {
        panic!("{open:?}")
    };
    assert_eq!(
        open.encode(),
        format!(
            r#"["NEG-OPEN","neg-1000-2000",{{"since":1000,"until":1999}},"{}"]"#,
            hex(payload)
        )
    );
    // Protocol 0x61, one id list up to the open end, of our one id.
    assert_eq!(payload[..5], [0x61, 0, 0, 2, 1]);
    assert_eq!(client.close().encode(), r#"["NEG-CLOSE","neg-1000-2000"]"#);
}

/// The client frame limit lies in 4,096 B to 500,000 B (docs/spec/collect.md#class), whatever the session passes:
/// below, negentropy refuses to start; above, a frame could pass the strfry frame.
#[test]
fn frame_limit_held_in_bounds() {
    let mut rng = StdRng::seed_from_u64(9);
    let local: Vec<(u64, EventId)> = (0..200_000).map(|i| (i, EventId(rng.random()))).collect();
    let remote: Vec<(u64, [u8; 32])> = (0..200_000).map(|i| (i, rng.random())).collect();
    assert!(Client::new(0..u64::MAX, local.clone(), 100).is_ok());

    let mut client = Client::new(0..u64::MAX, local, usize::MAX).unwrap();
    let mut relay = relay(&remote, 500_000);
    let mut sent = payload(&client.open().encode());
    let mut largest = 0;
    loop {
        let answer = relay_frame(&sub(&(0..u64::MAX)), &relay.reconcile(&sent).unwrap());
        match client.on_msg(&answer) {
            Step::Send(msg) => sent = payload(&msg.encode()),
            Step::Done { remote_ids, .. } => {
                assert_eq!(remote_ids, 200_000);
                break;
            }
            other => panic!("{other:?}"),
        }
        largest = largest.max(sent.len());
    }
    assert!(largest > 400_000 && largest <= 500_000, "{largest}");
}
