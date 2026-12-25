//! `neg_msg` (docs/spec/code.md#fuzz): a malformed NIP-77 message closes the session with an error, never a loop.
//! The input is a run of relay frames, one per line, to one client. No panic; every step but `Send` ends the
//! session, and every frame after the end is an error. The client never sends one frame twice, `NEG-OPEN` included,
//! because its answer to a range depends on the range only: a repeat would ask the relay the same question again.
//! The session reads at most 64 + (64 local ids + 1,000,000) / 16 relay frames, and `need` holds at most 1,000,000
//! ids. Each line goes through the frame type and the whole codec of a NIP-77 session, `COUNT` included: no panic.
//! A frame of another type ends the session as a malformed one does.
//! The server side gets the payload of each `NEG-MSG` in one session, and the whole input as the first message of
//! another. No panic; a message over 1 MiB (2 MiB in hex) or with no version byte from 0x60 to 0x6f is an error, every
//! message after an error is one, and the ended session holds no place; an answer is a version 1 message (0x61) of at
//! most 500,000 bytes. The size of the set does not decide what is malformed: an input that is no run of frames,
//! read as ranges after a list whose answer fills the frame, where the `negentropy` crate stops reading, is an error on
//! that set exactly when it is one on 64 records.
#![no_main]

use std::collections::HashSet;
use std::sync::LazyLock;

use bigbrotr_core::{EventId, Window};
use bigbrotr_net::msg::{ClientMsg, RelayMsg};
use bigbrotr_net::neg::{Caps, Client, NegError, SET_MAX, ServerSet, Session, Step};
use libfuzzer_sys::fuzz_target;

const SUB: &str = "neg-0-1000";
const ROUNDS_MAX: usize = 64 + (64 + 1_000_000) / 16;
/// More ids of 32 bytes than an answer of 500,000 bytes holds.
static FILLING: LazyLock<Vec<(u64, EventId)>> = LazyLock::new(|| {
    (0u64..15_700)
        .map(|i| {
            let mut id = [0; 32];
            id[..8].copy_from_slice(&i.to_be_bytes());
            (i, EventId(id))
        })
        .collect()
});

/// One message to a server session, the only one of `server`; `ended`: a message before it was an error.
fn ask(server: &ServerSet, session: &mut Session, ended: &mut bool, msg: &[u8]) {
    match session.message(msg) {
        Ok(answer) => {
            assert!(!*ended, "an answer after the end");
            assert!(msg.len() <= 1 << 20 && matches!(msg[0], 0x60..=0x6f));
            assert!(answer.len() <= 500_000 && answer[0] == 0x61);
        }
        Err(e) => {
            assert!(!*ended || e == NegError::Ended);
            *ended = true;
            assert!(server.open(0, []).is_ok(), "an ended session holds its place");
        }
    }
}

fuzz_target!(|data: &[u8]| {
    let local: Vec<_> = (0u8..64)
        .map(|i| (u64::from(i) * 7, EventId([i; 32])))
        .collect();
    let server = ServerSet::new(Caps {
        records: FILLING.len(),
        in_memory: 2 * FILLING.len(),
        per_connection: 1,
        per_instance: 1,
    });
    let mut whole = server.open(0, local.clone()).expect("the only session");
    ask(&server, &mut whole, &mut false, data);
    drop(whole);
    // A run of frames starts with `[`. It is not read as ranges: the large set makes a run ten times as slow.
    if data.first() != Some(&b'[') {
        // An empty list up to the open end asks for every id of the set.
        let msg = [&[0x61, 0, 0, 2, 0], data].concat();
        let refused = [&local, &*FILLING].map(|set| {
            let mut session = server.open(0, set.iter().copied()).expect("the only session");
            let mut ended = false;
            ask(&server, &mut session, &mut ended, &msg);
            ended
        });
        assert_eq!(refused[0], refused[1], "refused on 64 records, and on a set that fills the frame");
    }
    let mut session = server.open(0, local.clone()).expect("the only session");
    let mut session_ended = false;

    let mut client = Client::new(
        Window {
            t_from: 0,
            t_to: 1_000,
        },
        local,
        4_096,
        SET_MAX,
    ).expect("a window with a second");
    let ClientMsg::NegOpen { payload, .. } = client.open(None) else {
        panic!("open is not NEG-OPEN")
    };
    let (mut sent, mut rounds, mut ended) = (HashSet::from([payload]), 0, false);
    for frame in data.split(|b| *b == b'\n') {
        let _ = RelayMsg::kind(frame);
        let Ok(msg) = RelayMsg::parse_neg(frame) else {
            continue;
        };
        if let RelayMsg::NegMsg { payload, .. } = &msg {
            ask(&server, &mut session, &mut session_ended, payload);
        }
        let step = client.on_msg(&msg);
        if ended {
            assert_eq!(step, Step::Error(NegError::Ended));
            continue;
        }
        if matches!(&msg, RelayMsg::NegMsg { sub, .. } if sub == SUB) {
            rounds += 1;
            assert!(rounds <= ROUNDS_MAX || !matches!(step, Step::Send(_)));
        }
        match &step {
            Step::Send(ClientMsg::NegMsg { payload, .. }) => {
                assert!(sent.insert(payload.clone()), "a client frame sent twice");
            }
            Step::Done { need, .. } => assert!(need.len() <= SET_MAX),
            _ => {}
        }
        ended = !matches!(step, Step::Send(_));
    }
});
