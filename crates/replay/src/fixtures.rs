//! Corpora for the replay server: generated, signed events for the gate and hosted CI, which have no copy of the
//! test corpus, and a file of events (docs/spec/code.md#tests).

use std::io;
use std::path::Path;

use bigbrotr_core::{Event, EventId, Kind, PubKey};
use secp256k1::{Keypair, schnorr};

/// The `created_at` of the first second of the generated events.
pub const SYNTHETIC_BASE: u64 = 1_700_000_000;

/// The kinds of the generated events.
pub const SYNTHETIC_KINDS: [u16; 4] = [1, 6, 7, 1111];

/// The secret keys of the generated events are `[k; 32]` for `k` in `1..=SYNTHETIC_AUTHORS`.
pub const SYNTHETIC_AUTHORS: u8 = 8;

/// `n` events signed with the test keys, the same on every call: authors, kinds and seconds come from a fixed
/// seed. The seconds fall in `SYNTHETIC_BASE .. SYNTHETIC_BASE + n`, so some events share a second.
pub fn synthetic(n: usize) -> Vec<Event> {
    let keys = keys();
    let span = u64::try_from(n).unwrap_or(u64::MAX).max(1);
    let mut seed = 0x5eed_u64;
    (0..n)
        .map(|i| {
            let draw = splitmix64(&mut seed);
            let key = &keys[usize::try_from(draw % 8).unwrap_or(0) % keys.len()];
            let kind = SYNTHETIC_KINDS[usize::try_from((draw >> 8) % 4).unwrap_or(0)];
            let tags = if i % 3 == 0 {
                vec![vec!["t".to_owned(), "replay".to_owned()]]
            } else {
                Vec::new()
            };
            let created_at = SYNTHETIC_BASE + (draw >> 16) % span;
            signed(
                key,
                created_at,
                Kind(kind),
                tags,
                format!("synthetic event {i}"),
            )
        })
        .collect()
}

/// The test keys: the secret key of key `k - 1` is `[k; 32]`.
pub(crate) fn keys() -> Vec<Keypair> {
    // [k; 32] for k in 1..=8 is below the group order, so each is a valid secret key.
    (1..=SYNTHETIC_AUTHORS)
        .flat_map(|k| Keypair::from_secret_bytes([k; 32]))
        .collect()
}

/// An event with its id and Schnorr signature by `key`.
pub(crate) fn signed(
    key: &Keypair,
    created_at: u64,
    kind: Kind,
    tags: Vec<Vec<String>>,
    content: String,
) -> Event {
    let mut event = Event {
        id: EventId([0; 32]),
        pubkey: PubKey(key.x_only_public_key().0.to_byte_array()),
        created_at,
        kind,
        tags,
        content,
        sig: [0; 64],
    };
    event.id = event.computed_id();
    event.sig = schnorr::sign_no_aux_rand(&event.id.0, key).to_byte_array();
    event
}

/// The events of a file of signed NIP-01 events, one per line; blank lines are skipped. A line that does not
/// parse is an error that names it.
pub fn from_jsonl(path: &Path) -> io::Result<Vec<Event>> {
    std::fs::read(path)?
        .split(|b| *b == b'\n')
        .enumerate()
        .filter(|(_, line)| !line.trim_ascii().is_empty())
        .map(|(i, line)| {
            bigbrotr_core::parse(line).map(|p| p.event).map_err(|r| {
                let at = path.display();
                io::Error::new(
                    io::ErrorKind::InvalidData,
                    format!("{at}:{}: {}", i + 1, r.reason()),
                )
            })
        })
        .collect()
}

pub(crate) fn splitmix64(state: &mut u64) -> u64 {
    *state = state.wrapping_add(0x9e37_79b9_7f4a_7c15);
    let mut z = *state;
    z = (z ^ (z >> 30)).wrapping_mul(0xbf58_476d_1ce4_e5b9);
    z = (z ^ (z >> 27)).wrapping_mul(0x94d0_49bb_1331_11eb);
    z ^ (z >> 31)
}

#[cfg(test)]
mod tests {
    use bigbrotr_core::verify::admit;
    use bigbrotr_core::{KindPolicy, Level, Method, Received, RelayId, SessionId};

    use super::*;

    /// Property: every generated event passes the full admission of core (id and Schnorr signature), and the same
    /// call gives the same events. Source of truth: `core::verify::admit`.
    #[test]
    fn synthetic_events_pass_admission_and_repeat() {
        let events = synthetic(200);
        assert_eq!(events, synthetic(200));
        let policy = KindPolicy::all(Level::Full);
        for e in &events {
            let r = Received {
                relay: RelayId(0),
                session: SessionId(0),
                method: Method::Req,
                raw: e.to_json().into(),
                recv_ms: 0,
            };
            assert!(admit(&r, &policy, 1 << 20, |_| None).is_ok(), "{:?}", e.id);
        }
        let authors: std::collections::HashSet<_> = events.iter().map(|e| e.pubkey).collect();
        assert_eq!(authors.len(), usize::from(SYNTHETIC_AUTHORS));
    }
}
