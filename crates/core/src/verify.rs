//! Admission: the verification chain of docs/spec/collect.md#verification and the only constructor of `Admitted`;
//! the check of a stored row, with no `Admitted` (docs/spec/code.md#admitted).

use sha2::{Digest, Sha256};

use crate::event::OUTSIDE_PREIMAGE;
use crate::{
    Access, Event, EventId, Kind, KindPolicy, Level, Method, PubKey, Received, RelayId, SessionId,
    parse,
};

/// A copy that passed every check. Only `admit` builds one, so the writer takes no unverified event.
#[derive(Clone, Debug)]
pub struct Admitted {
    event: Event,
    raw_len: u32,
    relay: RelayId,
    session: SessionId,
    method: Method,
    access: Access,
    recv_ms: i64,
    check: Check,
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

    pub fn access(&self) -> Access {
        self.access
    }

    pub fn recv_ms(&self) -> i64 {
        self.recv_ms
    }

    pub fn check(&self) -> Check {
        self.check
    }

    /// The first 8 bytes of SHA-256 over the 64 signature bytes: of a signature that passed the full Schnorr check,
    /// or that equals the fingerprint of one that did.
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

/// How the signature of an admitted copy was checked (step 7 or 8 of docs/spec/collect.md#verification).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Check {
    /// The full Schnorr check.
    Full,
    /// The fingerprint equals the one of a signature of this id that passed the full check.
    Fingerprint,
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
    /// A kind at level `skip`, or an event that a person removed: counted before steps 5 to 7, so never verified. Not
    /// an error. It carries the id and `created_at` that steps 1 to 4 read: neither proves anything, as the id is not
    /// computed again (step 6), but a REQ walk pages by them (docs/spec/collect.md#req-walk, rule 2).
    Skipped { id: EventId, created_at: u64 },
}

impl Reject {
    /// The counter label of `Skipped`, which is no reject reason (docs/spec/collect.md#verification).
    pub const SKIPPED: &'static str = "skipped";

    /// The counter label: the `result` of `bb_collect_admitted_total` and the key of the session counts.
    pub fn reason(&self) -> &'static str {
        match self {
            Reject::BadJson => "bad_json",
            Reject::DuplicateKey => "duplicate_key",
            Reject::MissingField => "missing_field",
            Reject::BadField => "bad_field",
            Reject::TooLarge(_) => "too_large",
            Reject::BadId => "bad_id",
            Reject::BadSig => "bad_sig",
            Reject::Skipped { .. } => Self::SKIPPED,
        }
    }
}

/// Steps 1 to 4 (`parse`), then a kind at `skip` or an event that a person removed is `Reject::Skipped`, then the
/// canonical size against `max_event_size` (step 5), the id computed again (step 6, also for copies) and the full
/// Schnorr check of the signature (step 7), or for a known id the fingerprint of the signature (step 8). The level is
/// that of the kind and the size of the content (`KindPolicy::level_for`).
///
/// `fingerprint` is the dedupe map lookup: the fingerprint of the verified signature of a known id. A copy with that
/// fingerprint costs one SHA-256 of 64 bytes; an id with no fingerprint, or another one, gets the full check.
pub fn admit(
    r: &Received,
    policy: &KindPolicy,
    max_event_size: u32,
    fingerprint: impl Fn(&EventId) -> Option<[u8; 8]>,
) -> Result<Admitted, Reject> {
    let parsed = parse(&r.raw)?;
    let event = parsed.event;
    let level = policy.level_for(&event, event.content.len());
    if level == Level::Skip {
        return Err(Reject::Skipped {
            id: event.id,
            created_at: event.created_at,
        });
    }
    let preimage = event.id_preimage();
    let size = preimage.len().saturating_add(OUTSIDE_PREIMAGE);
    if u32::try_from(size).map_or(true, |size| size > max_event_size) {
        return Err(Reject::TooLarge(event.kind));
    }
    if EventId(Sha256::digest(&preimage).into()) != event.id {
        return Err(Reject::BadId);
    }
    // A new id hashes its signature only after the full check passed: a rejected copy costs no SHA-256.
    let known = fingerprint(&event.id);
    let received = known.map(|_| sig_fingerprint(&event.sig));
    let check = if known.is_some() && known == received {
        Check::Fingerprint
    } else {
        signature(&event.id, &event.pubkey, &event.sig)?;
        Check::Full
    };
    let fingerprint = received.unwrap_or_else(|| sig_fingerprint(&event.sig));
    Ok(Admitted {
        raw_len: u32::try_from(r.raw.len()).unwrap_or(u32::MAX),
        relay: r.relay,
        session: r.session,
        method: r.method,
        access: r.access,
        recv_ms: r.recv_ms,
        check,
        fingerprint,
        level,
        extra_keys: parsed.extra_keys,
        event,
    })
}

/// A stored `full` row: the id computed again from the fields (`BadId`), then the full Schnorr check (`BadSig`).
pub fn stored(event: &Event) -> Result<(), Reject> {
    if event.computed_id() != event.id {
        return Err(Reject::BadId);
    }
    signature(&event.id, &event.pubkey, &event.sig)
}

/// The BIP-340 Schnorr check of `sig` on the 32 bytes of `id`. A stored `lean` row has no content, so its id cannot
/// be computed again and only this check applies. A `pubkey` that is not an x-only point is `BadSig` too.
pub fn signature(id: &EventId, pubkey: &PubKey, sig: &[u8; 64]) -> Result<(), Reject> {
    let pubkey =
        secp256k1::XOnlyPublicKey::from_byte_array(pubkey.0).map_err(|_| Reject::BadSig)?;
    let sig = secp256k1::schnorr::Signature::from_byte_array(*sig);
    secp256k1::schnorr::verify(&sig, &id.0, &pubkey).map_err(|_| Reject::BadSig)
}

/// Whether `sig` is the signature by `pubkey` of the `MANIFEST.json` whose bytes are `manifest`
/// (`Signer::sign_manifest`).
pub fn manifest(manifest: &[u8], pubkey: &PubKey, sig: &[u8; 64]) -> bool {
    let sum = EventId(Sha256::digest(manifest).into());
    manifest.starts_with(b"{") && signature(&sum, pubkey, sig).is_ok()
}

/// The first 8 bytes of SHA-256 over the 64 signature bytes.
fn sig_fingerprint(sig: &[u8; 64]) -> [u8; 8] {
    let digest: [u8; 32] = Sha256::digest(sig).into();
    let mut out = [0u8; 8];
    out.copy_from_slice(&digest[..8]);
    out
}
