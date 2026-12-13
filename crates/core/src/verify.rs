//! Admission: the verification chain of docs/spec/collect.md#verification and the only constructor of `Admitted`
//! (docs/spec/code.md#admitted).

use sha2::{Digest, Sha256};

use crate::event::OUTSIDE_PREIMAGE;
use crate::{Event, EventId, Kind, KindPolicy, Level, Method, Received, RelayId, SessionId, parse};

/// A copy that passed every check. Only `admit` builds one, so the writer takes no unverified event.
#[derive(Clone, Debug)]
pub struct Admitted {
    event: Event,
    raw_len: u32,
    relay: RelayId,
    session: SessionId,
    method: Method,
    recv_ms: i64,
    fingerprint: [u8; 8],
    level: Level,
    extra_keys: u32,
}

impl Admitted {
    pub fn event(&self) -> &Event {
        &self.event
    }

    /// The bytes as received (the permit and traffic counts), never the canonical size.
    pub fn raw_len(&self) -> u32 {
        self.raw_len
    }

    pub fn relay(&self) -> RelayId {
        self.relay
    }

    pub fn session(&self) -> SessionId {
        self.session
    }

    pub fn method(&self) -> Method {
        self.method
    }

    pub fn recv_ms(&self) -> i64 {
        self.recv_ms
    }

    /// The first 8 bytes of SHA-256 over the 64 signature bytes, set after the full Schnorr check.
    pub fn fingerprint(&self) -> [u8; 8] {
        self.fingerprint
    }

    pub fn level(&self) -> Level {
        self.level
    }

    /// Unknown keys of the object, dropped; each is counted as `extra_key`.
    pub fn extra_keys(&self) -> u32 {
        self.extra_keys
    }
}

/// Why a message left no row. Each variant is one counter per relay (docs/spec/collect.md#verification).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Reject {
    /// Step 1: not valid UTF-8, not JSON, or not an object.
    BadJson,
    /// Step 2: a key appears twice in the event object.
    DuplicateKey,
    /// Step 3: one of the seven fields is absent.
    MissingField,
    /// Step 4: a field has the wrong form.
    BadField,
    /// Step 5: the canonical size is over `max_event_size`; counted per kind (`too_large:<kind>`).
    TooLarge(Kind),
    /// Step 6: SHA-256 of the NIP-01 serialization is not `id`.
    BadId,
    /// Step 7: the Schnorr check of `sig` fails, or `pubkey` is not a point.
    BadSig,
    /// A kind at level `skip`: counted before steps 5 to 7, so never verified. Not an error.
    Skipped,
}

impl Reject {
    /// The counter label: the `result` of `bb_bigbrotr_admitted_total` and the key of the session counts.
    pub fn reason(&self) -> &'static str {
        match self {
            Reject::BadJson => "bad_json",
            Reject::DuplicateKey => "duplicate_key",
            Reject::MissingField => "missing_field",
            Reject::BadField => "bad_field",
            Reject::TooLarge(_) => "too_large",
            Reject::BadId => "bad_id",
            Reject::BadSig => "bad_sig",
            Reject::Skipped => "skipped",
        }
    }
}

/// Steps 1 to 4 (`parse`), then a kind at `skip` is `Reject::Skipped`, then the canonical size against
/// `max_event_size` (step 5), the id computed again (step 6, also for copies) and the full Schnorr check of the
/// signature (step 7). The level of the kind is set after the checks.
///
/// `fingerprint` is the dedupe map lookup of step 8 (v0.2): a known id whose fingerprint matches skips the full
/// check. v0.1 checks every copy in full, so it is not read yet; collect passes `|_| None`.
pub fn admit(
    r: &Received,
    policy: &KindPolicy,
    max_event_size: u32,
    _fingerprint: impl Fn(&EventId) -> Option<[u8; 8]>,
) -> Result<Admitted, Reject> {
    let parsed = parse(&r.raw)?;
    let event = parsed.event;
    let level = policy.level(event.kind);
    if level == Level::Skip {
        return Err(Reject::Skipped);
    }
    let preimage = event.id_preimage();
    let size = preimage.len().saturating_add(OUTSIDE_PREIMAGE);
    if u32::try_from(size).map_or(true, |size| size > max_event_size) {
        return Err(Reject::TooLarge(event.kind));
    }
    if EventId(Sha256::digest(&preimage).into()) != event.id {
        return Err(Reject::BadId);
    }
    let pubkey =
        secp256k1::XOnlyPublicKey::from_byte_array(event.pubkey.0).map_err(|_| Reject::BadSig)?;
    let sig = secp256k1::schnorr::Signature::from_byte_array(event.sig);
    secp256k1::schnorr::verify(&sig, &event.id.0, &pubkey).map_err(|_| Reject::BadSig)?;

    let digest: [u8; 32] = Sha256::digest(event.sig).into();
    let mut fingerprint = [0u8; 8];
    fingerprint.copy_from_slice(&digest[..8]);
    Ok(Admitted {
        raw_len: u32::try_from(r.raw.len()).unwrap_or(u32::MAX),
        relay: r.relay,
        session: r.session,
        method: r.method,
        recv_ms: r.recv_ms,
        fingerprint,
        level,
        extra_keys: parsed.extra_keys,
        event,
    })
}
