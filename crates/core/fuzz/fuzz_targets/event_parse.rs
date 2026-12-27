//! `event_parse` (docs/spec/code.md#fuzz): no panic on any bytes; when `parse` accepts, the canonical form has the
//! canonical size, parses back to the same event and so to the same id, and the same object with a key twice is
//! refused. `admit` runs on the same bytes: the whole chain, Schnorr check included, and step 8 of
//! docs/spec/collect.md#verification against the full check: the dedupe map lookup gets the id of the event; a
//! lookup with no fingerprint or a different one gives the verdict of the full check; the fingerprint of the
//! signature in hand admits every copy that passes steps 1 to 6, by the fingerprint, as the same `Admitted`; and each
//! `Admitted` holds the first 8 bytes of SHA-256 over its signature, computed here with `sha2`.
#![no_main]

use std::cell::Cell;

use bigbrotr_core::permit::{Pool, PoolKind};
use bigbrotr_core::verify::{Admitted, Check, Reject, admit};
use bigbrotr_core::{EventId, KindPolicy, Level, Method, Received, RelayId, SessionId, parse};
use libfuzzer_sys::fuzz_target;
use sha2::{Digest, Sha256};

const MAX_EVENT_SIZE: u32 = 512 * 1024;

fuzz_target!(|data: &[u8]| {
    let parsed = parse(data);
    if let Ok(parsed) = &parsed {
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

    let full = run(data, |_| None);
    let Ok(parsed) = parsed else {
        assert!(full.is_err());
        return;
    };
    let event = parsed.event;
    let sig_fingerprint: [u8; 8] = Sha256::digest(event.sig)[..8].try_into().expect("8 bytes");
    let mut other = sig_fingerprint;
    other[0] ^= 1;

    let asked = Cell::new(None);
    let by_other = run(data, |id| {
        asked.set(Some(*id));
        Some(other)
    });
    let by_known = run(data, |_| Some(sig_fingerprint));

    // Steps 1 to 6 do not read the lookup: a reject there is the same for each lookup, and the lookup is not asked.
    if let Err(reject) = &full
        && *reject != Reject::BadSig
    {
        assert_eq!(by_other.as_ref().err(), Some(reject));
        assert_eq!(by_known.as_ref().err(), Some(reject));
        assert_eq!(asked.get(), None);
        return;
    }
    assert_eq!(
        asked.get(),
        Some(event.id),
        "the lookup gets the id of the event"
    );
    match (&full, &by_other) {
        (Ok(a), Ok(b)) => {
            assert_eq!(a.check(), Check::Full);
            same(a, b, Check::Full);
        }
        (Err(_), Err(b)) => assert_eq!(*b, Reject::BadSig),
        (a, b) => panic!("a different fingerprint changed the verdict: {a:?} {b:?}"),
    }
    let by_known =
        by_known.expect("the fingerprint of the signature in hand admits after steps 1 to 6");
    assert_eq!(by_known.check(), Check::Fingerprint);
    assert_eq!(by_known.event(), &event);
    assert_eq!(by_known.fingerprint(), sig_fingerprint);
    if let Ok(full) = &full {
        same(full, &by_known, Check::Fingerprint);
        assert_eq!(full.fingerprint(), sig_fingerprint);
    }
});

/// `admit` on one message with the given dedupe map lookup.
fn run(data: &[u8], fingerprint: impl Fn(&EventId) -> Option<[u8; 8]>) -> Result<Admitted, Reject> {
    let len = u64::try_from(data.len()).expect("a usize fits in u64");
    let permit = Pool::new(len, 0, 0)
        .try_take(PoolKind::Live, len)
        .expect("a pool of the message size");
    let received = Received {
        relay: RelayId(1),
        session: SessionId(1),
        method: Method::Live,
        access: bigbrotr_core::Access::Anon,
        raw: data.to_vec().into(),
        recv_ms: 0,
        permit,
    };
    admit(
        &received,
        &KindPolicy::all(Level::Full),
        MAX_EVENT_SIZE,
        fingerprint,
    )
}

/// Two admissions of one message agree in every field but `check`, which is `check` in `b`.
fn same(a: &Admitted, b: &Admitted, check: Check) {
    assert_eq!(a.event(), b.event());
    assert_eq!(a.fingerprint(), b.fingerprint());
    assert_eq!(a.level(), b.level());
    assert_eq!(a.extra_keys(), b.extra_keys());
    assert_eq!(a.raw_len(), b.raw_len());
    assert_eq!(b.check(), check);
}
