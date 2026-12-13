//! `neg_msg` (docs/spec/code.md#fuzz): a malformed NIP-77 message closes the session with an error, never a loop.
//! The input is a run of relay frames, one per line, to one client. No panic; every step but `Send` ends the
//! session, and every frame after the end is an error; a payload the client answered once ends it when it comes again.
#![no_main]

use std::collections::HashSet;

use bigbrotr_core::EventId;
use bigbrotr_net::neg::{Client, NegError, RelayMsg, Step};
use libfuzzer_sys::fuzz_target;

const SUB: &str = "neg-0-1000";

fuzz_target!(|data: &[u8]| {
    let local = (0u8..64)
        .map(|i| (u64::from(i) * 7, EventId([i; 32])))
        .collect();
    let mut client = Client::new(0..1_000, local, 4_096).expect("a window with a second");
    let (mut seen, mut ended) = (HashSet::new(), false);
    for frame in data.split(|b| *b == b'\n') {
        let Ok(msg) = RelayMsg::parse(frame) else {
            continue;
        };
        let step = client.on_msg(&msg);
        if ended {
            assert_eq!(step, Step::Error(NegError::Ended));
            continue;
        }
        if let RelayMsg::Msg { sub, payload } = &msg {
            if sub == SUB && !seen.insert(payload.clone()) {
                assert_eq!(step, Step::Error(NegError::NoProgress));
            }
        }
        ended = !matches!(step, Step::Send(_));
    }
});
