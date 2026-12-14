//! `relay_msg` (docs/spec/code.md#fuzz): no panic on any frame, and no allocation over the message limit: the
//! WebSocket bounds the frame, and every byte that the codec keeps is a byte of the frame. The event of an `EVENT`
//! is a part of the frame itself, never a copy; `core::verify::admit` reads it (the core target `event_parse`).
#![no_main]

use bigbrotr_net::msg::RelayMsg;
use libfuzzer_sys::fuzz_target;

fuzz_target!(|data: &[u8]| {
    let Ok(msg) = RelayMsg::parse(data) else {
        return;
    };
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
        RelayMsg::Other => 0,
    };
    assert!(kept <= data.len());
});
