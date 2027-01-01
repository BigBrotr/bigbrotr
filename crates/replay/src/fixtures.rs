//! Corpora for the replay server: generated, signed events for the gate and hosted CI, which have no copy of the
//! test corpus (docs/spec/code.md#tests).

use bigbrotr_core::permit::{Pool, PoolKind};
use bigbrotr_core::{Event, EventId, Kind, Method, PubKey, Received, RelayId};
use secp256k1::{Keypair, schnorr};

/// The `created_at` of the first second of the generated events.
pub const SYNTHETIC_BASE: u64 = 1_700_000_000;

/// The kinds of the generated events.
pub const SYNTHETIC_KINDS: [u16; 4] = [1, 6, 7, 1111];

/// How many keys sign the generated events (`keys`).
pub const SYNTHETIC_AUTHORS: u8 = 8;

/// `synthetic_at(n, SYNTHETIC_BASE)`: `n` events with seconds in 2023.
pub fn synthetic(n: usize) -> Vec<Event> {
    synthetic_at(n, SYNTHETIC_BASE)
}

/// `n` events signed with the test keys, the same on every call: authors, kinds and seconds come from a fixed
/// seed, so a test that needs events of now passes its own `base`, never a clock. The seconds fall in
/// `base .. base + n`, cut at `u64::MAX`, so some events share a second; the content holds the index, so no two
/// events share an id.
pub fn synthetic_at(n: usize, base: u64) -> Vec<Event> {
    let keys = keys();
    synthetic_drafts(n, base).map(|d| d.sign(&keys)).collect()
}

/// One event of `synthetic_at` before its id and signature, so that a caller can sign the events of a long run on
/// several threads, in order, without holding them all.
pub struct Draft {
    key: usize,
    created_at: u64,
    kind: Kind,
    tags: Vec<Vec<String>>,
    content: String,
    /// The byte of the id that is zero; the short forms of an id end at 3 and at 7.
    zero: Option<usize>,
}

impl Draft {
    /// The event, signed with its key of `keys` (`keys()`).
    pub fn sign(self, keys: &[Keypair]) -> Event {
        let key = &keys[self.key % keys.len()];
        let mut draft = unsigned(key, self.created_at, self.kind, self.tags, self.content);
        if let Some(at) = self.zero {
            let text = draft.content.clone();
            let mut n = 0;
            while draft.computed_id().0[at] != 0 {
                n += 1;
                draft.content = format!("{text}, {n}");
            }
        }
        sign(key, draft)
    }
}

/// The secret key of the first test key: the 4th byte of its pubkey is zero, where the short form of a pubkey ends. One key
/// in 256 is such a one, and a statement that loses the zero passes every test of the others.
const ENDS_IN_ZERO: [u8; 32] = {
    let mut secret = [1; 32];
    (secret[30], secret[31]) = (0, 0x99);
    secret
};

/// The drafts of `synthetic_at(n, base)`, in its order, made one at a time.
pub fn synthetic_drafts(n: usize, base: u64) -> impl Iterator<Item = Draft> {
    // The seconds that exist from base on: base + offset never passes u64::MAX.
    let room = (u64::MAX - base).saturating_add(1);
    let span = u64::try_from(n).unwrap_or(u64::MAX).clamp(1, room);
    let mut seed = 0x5eed_u64;
    (0..n).map(move |i| {
        let draw = splitmix64(&mut seed);
        Draft {
            key: usize::try_from(draw % 8).unwrap_or(0),
            created_at: base + (draw >> 16) % span,
            kind: Kind(SYNTHETIC_KINDS[usize::try_from((draw >> 8) % 4).unwrap_or(0)]),
            tags: if i % 3 == 0 {
                vec![vec!["t".to_owned(), "replay".to_owned()]]
            } else {
                Vec::new()
            },
            content: format!("synthetic event {i}"),
            zero: [3, 7].get(i).copied(),
        }
    })
}

/// A kind 1 event of the first test key at `created_at` whose JSON, the event element of its `EVENT` message, is
/// `bytes` bytes, or the smallest such event when `bytes` is below its size: its content is `x` repeated. A
/// message for subscription `sub` adds `["EVENT",`, the JSON string of `sub`, `,` and `]`. The same arguments give
/// the same event.
pub fn sized_at(bytes: usize, created_at: u64) -> Event {
    let key = &keys()[0];
    let base = signed(key, created_at, Kind(1), Vec::new(), String::new());
    let pad = bytes.saturating_sub(base.to_json().len());
    signed(key, created_at, Kind(1), Vec::new(), "x".repeat(pad))
}

/// The test keys, `SYNTHETIC_AUTHORS` of them: `ENDS_IN_ZERO`, and for key `k - 1` after it the secret key `[k; 32]`.
/// They are test data, written in this source, so a signature by one proves nothing about who made the event. Only test builds reach
/// them: `bigbrotr-replay` is a dev-dependency of the other crates, never a normal one (`has_no_net_edge` in
/// `crates/replay/tests/replay.rs`, `crate_edges_point_down` in `crates/bigbrotr/tests/layers.rs`).
pub fn keys() -> Vec<Keypair> {
    // [k; 32] for k in 1..=8 is below the group order, so each is a valid secret key.
    (1..=SYNTHETIC_AUTHORS)
        .map(|k| if k == 1 { ENDS_IN_ZERO } else { [k; 32] })
        .flat_map(Keypair::from_secret_bytes)
        .collect()
}

/// An event of the `created_at`, `kind`, `tags` and `content` asked, with its id and Schnorr signature by `key`,
/// one of `keys()`: for a test that needs a kind or tags that `synthetic_at` does not make. Every `String` can be
/// signed: the id is over the NIP-01 serialization of `Event::computed_id`, which escapes quotes and control
/// bytes. The same arguments give the same event: the signature has no random part.
pub fn signed(
    key: &Keypair,
    created_at: u64,
    kind: Kind,
    tags: Vec<Vec<String>>,
    content: String,
) -> Event {
    sign(key, unsigned(key, created_at, kind, tags, content))
}

/// The event before its id and its signature.
fn unsigned(
    key: &Keypair,
    created_at: u64,
    kind: Kind,
    tags: Vec<Vec<String>>,
    content: String,
) -> Event {
    Event {
        id: EventId([0; 32]),
        pubkey: PubKey(key.x_only_public_key().0.to_byte_array()),
        created_at,
        kind,
        tags,
        content,
        sig: [0; 64],
    }
}

fn sign(key: &Keypair, mut event: Event) -> Event {
    event.id = event.computed_id();
    event.sig = schnorr::sign_no_aux_rand(&event.id.0, key).to_byte_array();
    event
}

/// `raw` as a `REQ` copy of relay 0, with a permit of its own size from a pool of its own: the input of the full
/// admission of `core` (`verify::admit`). `None` when the pool gives no permit of that size.
pub fn received(raw: Vec<u8>) -> Option<Received> {
    let len = u64::try_from(raw.len()).ok()?;
    Some(Received {
        relay: RelayId(0),
        method: Method::Req,
        access: bigbrotr_core::Access::Anon,
        raw: raw.into(),
        recv_ms: 0,
        permit: Pool::new(len, 0, 0).try_take(PoolKind::Live, len)?,
    })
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
    use std::collections::HashSet;

    use bigbrotr_core::verify::{Reject, admit};
    use bigbrotr_core::{KindPolicy, Level};

    use super::*;

    /// The full admission of core: id and Schnorr signature.
    fn admitted(e: &Event) -> Result<(), Reject> {
        let r = received(e.to_json()).unwrap();
        admit(&r, &KindPolicy::all(Level::Full), 1 << 20, |_| None).map(|_| ())
    }

    /// Property: every generated event passes the full admission of core, and the same call gives the same
    /// events. Source of truth: `core::verify::admit`, which `crates/core/tests/differential.rs` checks against
    /// the `nostr` crate.
    #[test]
    fn synthetic_events_pass_admission_and_repeat() {
        let events = synthetic(200);
        assert_eq!(events, synthetic(200));
        for e in &events {
            assert!(admitted(e).is_ok(), "{:?}", e.id);
        }
        let authors: HashSet<_> = events.iter().map(|e| e.pubkey).collect();
        assert_eq!(authors.len(), usize::from(SYNTHETIC_AUTHORS));
    }

    /// Property: `synthetic(n)` is `synthetic_at(n, SYNTHETIC_BASE)`, so the corpora of the tests at the base stay the
    /// same. Source of truth: the definition of `SYNTHETIC_BASE`.
    #[test]
    fn synthetic_is_synthetic_at_the_base() {
        for n in [0, 1, 7, 500] {
            assert_eq!(synthetic(n), synthetic_at(n, SYNTHETIC_BASE), "n = {n}");
        }
    }

    /// Property: at any base, from 0 to the last second of `u64`, through a second far in the future and the
    /// edges of `i64` and `u32`, every event passes admission, has its second in `base .. base + n` (cut at
    /// `u64::MAX`), and has an id of its own. Source of truth: `core::verify::admit` and the arithmetic of the
    /// range, done in `u128` so that it cannot overflow.
    #[test]
    fn synthetic_at_events_pass_admission_in_their_range() {
        let n = 50;
        let i64_max = u64::try_from(i64::MAX).unwrap();
        let bases = [
            0,
            1,
            SYNTHETIC_BASE,
            4_102_444_800, // 2100-01-01, in the future of every run
            u64::from(u32::MAX),
            i64_max,
            i64_max + 1,
            u64::MAX - 49, // the last second is u64::MAX
            u64::MAX - 10, // the range passes u64::MAX
            u64::MAX,
        ];
        for base in bases {
            let events = synthetic_at(n, base);
            assert_eq!(events.len(), n, "base {base}");
            let end = u128::from(base) + u128::try_from(n).unwrap();
            for e in &events {
                assert_eq!(admitted(e), Ok(()), "base {base}: {:?}", e.id);
                let at = u128::from(e.created_at);
                assert!(u128::from(base) <= at && at < end, "base {base}: {at}");
            }
            let ids: HashSet<_> = events.iter().map(|e| e.id).collect();
            assert_eq!(ids.len(), n, "base {base}: two events share an id");
        }
    }

    /// Property: events of one second have distinct ids and each passes admission; at `u64::MAX` every event
    /// has that second. Source of truth: `core::verify::admit` and the range `u64::MAX .. u64::MAX + 5`.
    #[test]
    fn events_of_one_second_have_distinct_ids() {
        let events = synthetic_at(5, u64::MAX);
        assert!(events.iter().all(|e| e.created_at == u64::MAX));
        let ids: HashSet<_> = events.iter().map(|e| e.id).collect();
        assert_eq!(ids.len(), 5);
        for e in &events {
            assert_eq!(admitted(e), Ok(()));
        }
        let shared = synthetic_at(2_000, 1_800_000_000);
        let mut seconds: HashSet<u64> = HashSet::new();
        assert!(
            shared.iter().any(|e| !seconds.insert(e.created_at)),
            "no two events share a second"
        );
    }

    /// Property: the same input gives the same ids on every run and build: no clock and no random source.
    /// Source of truth: these ids, made once outside the gate by a program in Python with the same draws, which has its own
    /// arithmetic of the curve for the pubkeys and its own text of NIP-01 for the SHA-256.
    #[test]
    fn ids_are_fixed() {
        let hex = |e: &Event| {
            e.id.0
                .iter()
                .map(|b| format!("{b:02x}"))
                .collect::<String>()
        };
        let at_zero: Vec<String> = synthetic_at(2, 0).iter().map(hex).collect();
        let at_max: Vec<String> = synthetic_at(2, u64::MAX).iter().map(hex).collect();
        assert_eq!(at_zero, [ID_AT_ZERO_0, ID_AT_ZERO_1]);
        assert_eq!(at_max, [ID_AT_MAX_0, ID_AT_MAX_1]);
    }

    const ID_AT_ZERO_0: &str = "5f23df00da84e54720fcecd916aec3d135d0f29f5e6512484c8dac19647c622f";
    const ID_AT_ZERO_1: &str = "2577766edb8aae00f2e12876a2cfa535e0d4229d629207da7e5ccfbaf044eddf";
    const ID_AT_MAX_0: &str = "37a43d00aa0363c2e5ab3334a37cc297320ba7cf3d4d08e649ead365137bf21f";
    const ID_AT_MAX_1: &str = "38e0b282fa49cc0043afc439a2cc6e351564214e4dda02fe759e48300f974768";

    /// Property: `sized_at` gives a validly signed kind 1 event of its `created_at` whose JSON is exactly the bytes
    /// asked, so its `EVENT` message is those bytes and the frame of the subscription id; below the smallest size
    /// it gives the smallest event. Source of truth: `core::verify::admit` (id and signature) and the length of
    /// the message written here by hand from the event's JSON.
    #[test]
    fn sized_at_has_the_size_asked() {
        // The smallest event: its size grows with the digits of its `created_at`.
        let smallest = |at: u64| sized_at(0, at).to_json().len();
        for (bytes, created_at) in [
            (200 << 10, 1_800_000_000),
            ((128 << 10) + 1, SYNTHETIC_BASE),
            (smallest(0), 0),
            (smallest(u64::MAX) + 1, u64::MAX),
        ] {
            let e = sized_at(bytes, created_at);
            assert_eq!(admitted(&e), Ok(()), "{bytes} at {created_at}");
            assert_eq!((e.kind, e.created_at), (Kind(1), created_at));
            let json = e.to_json();
            assert_eq!(json.len(), bytes);
            let msg = [&b"[\"EVENT\",\"live\","[..], &json, b"]"].concat();
            assert_eq!(crate::wire::event_msg("live", &e), msg);
            assert_eq!(msg.len(), bytes + 17);
            assert_eq!(sized_at(bytes, created_at), e);
        }
        assert!(smallest(0) < smallest(SYNTHETIC_BASE));
        for bytes in [0, smallest(SYNTHETIC_BASE) - 1] {
            let e = sized_at(bytes, SYNTHETIC_BASE);
            assert_eq!(e.to_json().len(), smallest(SYNTHETIC_BASE));
            assert!(e.content.is_empty());
        }
    }

    /// Property: a fixture event that is changed after signing is refused, so the fixture cannot make a test pass
    /// with bad events: a wrong signature is `BadSig`, a moved second is `BadId`. Source of truth:
    /// `core::verify::admit`.
    #[test]
    fn a_changed_fixture_event_is_refused() {
        for base in [0, SYNTHETIC_BASE, u64::MAX] {
            let good = synthetic_at(1, base).remove(0);
            let mut bad_sig = good.clone();
            bad_sig.sig[0] ^= 1;
            assert_eq!(admitted(&bad_sig), Err(Reject::BadSig), "base {base}");
            let mut other_sig = good.clone();
            other_sig.sig = synthetic_at(2, base)[1].sig;
            assert_eq!(admitted(&other_sig), Err(Reject::BadSig), "base {base}");
            let mut moved = good;
            moved.created_at = moved.created_at.wrapping_add(1);
            assert_eq!(admitted(&moved), Err(Reject::BadId), "base {base}");
        }
    }
}
