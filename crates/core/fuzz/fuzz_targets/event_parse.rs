//! `event_parse` (docs/spec/code.md#fuzz): no panic on any bytes; when `parse` accepts, the canonical form has the
//! canonical size, parses back to the same event and so to the same id, and the same object with a key twice is
//! refused. `admit` runs on the same bytes: the whole chain, Schnorr check included.
#![no_main]

use bigbrotr_core::permit::{Pool, PoolKind};
use bigbrotr_core::verify::{Reject, admit};
use bigbrotr_core::{KindPolicy, Level, Method, Received, RelayId, SessionId, parse};
use libfuzzer_sys::fuzz_target;

fuzz_target!(|data: &[u8]| {
    if let Ok(parsed) = parse(data) {
        let event = &parsed.event;
        let json = event.to_json();
        assert_eq!(json.len(), event.canonical_size());
        let again = parse(&json).expect("the canonical form parses");
        assert_eq!(&again.event, event);
        assert_eq!(again.extra_keys, 0);
        assert_eq!(again.event.computed_id(), event.computed_id());

        let mut twice = json[..json.len() - 1].to_vec();
        twice.extend_from_slice(format!(",\"kind\":{}}}", event.kind.0).as_bytes());
        assert_eq!(parse(&twice), Err(Reject::DuplicateKey));
    }
    let len = u64::try_from(data.len()).expect("a usize fits in u64");
    let permit = Pool::new(len, 0, 0).try_take(PoolKind::Live, len).expect("a pool of the message size");
    let received =
        Received { relay: RelayId(1), session: SessionId(1), method: Method::Live, raw: data.to_vec().into(), recv_ms: 0, permit };
    let _ = admit(&received, &KindPolicy::all(Level::Full), 512 * 1024, |_| None);
});
