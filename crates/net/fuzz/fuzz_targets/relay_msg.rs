//! `relay_msg` (docs/spec/code.md#fuzz): no panic on any frame, and no allocation over the message limit: the
//! WebSocket bounds the frame, and every byte that the codec keeps is a byte of the frame. The event of an `EVENT`
//! is a part of the frame itself, never a copy; `core::verify::admit` reads it (the core target `event_parse`).
//! `event_sub` reads the first bytes of a message that the limit dropped: on a whole `EVENT` it names the same
//! subscription as `parse`. `reply` reads the `AUTH` and `OK` frames that `parse` gives as `Other`.
#![no_main]

use bigbrotr_net::msg::{RelayMsg, Reply};
use libfuzzer_sys::fuzz_target;

fuzz_target!(|data: &[u8]| {
    let head_sub = RelayMsg::event_sub(data);
    assert!(head_sub.as_ref().is_none_or(|sub| sub.len() <= data.len()));
    if let Some(reply) = RelayMsg::reply(data) {
        assert_eq!(RelayMsg::parse(data), Ok(RelayMsg::Other));
        let (Reply::Auth { challenge: kept } | Reply::Ok { message: kept, .. }) = reply;
        assert!(kept.len() <= data.len());
    }
    let Ok(msg) = RelayMsg::parse(data) else {
        return;
    };
    if let RelayMsg::Event { sub, .. } = &msg {
        assert_eq!(head_sub.as_ref(), Some(sub));
    }
    let kept = match &msg {
        RelayMsg::Event { sub, event } => {
            let frame = data.as_ptr_range();
            let part = event.as_ptr_range();
            assert!(frame.start <= part.start && part.end <= frame.end);
            assert!(!event.is_empty());
            sub.len()
        }
        RelayMsg::Eose { sub } => sub.len(),
        RelayMsg::Closed {
            sub,
            message,
            params,
        } => sub.len() + message.len() + params.as_ref().map_or(0, String::len),
        RelayMsg::Notice { message } => message.len(),
        // `parse` reads no `COUNT` and no `NEG-*` (the target `neg_msg` does): each is `Other`.
        RelayMsg::Other => 0,
        RelayMsg::Count { .. } | RelayMsg::NegMsg { .. } | RelayMsg::NegErr { .. } => {
            panic!("a NIP-77 frame from the NIP-01 reading")
        }
    };
    assert!(kept <= data.len());
});
