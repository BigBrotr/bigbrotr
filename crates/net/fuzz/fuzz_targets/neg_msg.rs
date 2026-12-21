//! `neg_msg` (docs/spec/code.md#fuzz): a malformed NIP-77 message closes the session with an error, never a loop.
//! The input is a run of relay frames, one per line, to one client. No panic; every step but `Send` ends the
//! session, and every frame after the end is an error. The client never sends one frame twice, `NEG-OPEN` included,
//! because its answer to a range depends on the range only: a repeat would ask the relay the same question again.
//! The session reads at most 64 + (64 local ids + 1,000,000) / 16 relay frames, and `need` holds at most 1,000,000
//! ids. Each line goes through the frame type and the whole codec of a NIP-77 session, `COUNT` included: no panic.
//! A frame of another type ends the session as a malformed one does.
#![no_main]

use std::collections::HashSet;

use bigbrotr_core::{EventId, Window};
use bigbrotr_net::msg::{ClientMsg, RelayMsg};
use bigbrotr_net::neg::{Client, NegError, SET_MAX, Step};
use libfuzzer_sys::fuzz_target;

const SUB: &str = "neg-0-1000";
const ROUNDS_MAX: usize = 64 + (64 + 1_000_000) / 16;

fuzz_target!(|data: &[u8]| {
    let local = (0u8..64)
        .map(|i| (u64::from(i) * 7, EventId([i; 32])))
        .collect();
    let mut client = Client::new(
        Window {
            t_from: 0,
            t_to: 1_000,
        },
        local,
        4_096,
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
