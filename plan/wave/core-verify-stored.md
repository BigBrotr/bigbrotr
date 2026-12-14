Title: core checks a stored event with no Admitted: the id and the signature of a full row, the signature of a lean row on its stored id
Type: Task
Labels: critical
Milestone: v0.1
Lane: core

**Goal.** `core::verify` has the two checks of a stored row, `stored` and `signature`, so that `scrub` checks `full` and `lean` rows with no `secp256k1` of its own, and the workspace has one call of the Schnorr check.

**Context.** The finding line of #509 on #1040. `crates/core/src/verify.rs` offers only `admit`, which parses a `Received`, computes the id again and builds an `Admitted`. `scrub` (`crates/store/src/ops/scrub.rs`, `check`) writes each stored row as canonical JSON, calls `admit` and drops the copy. A `lean` row has no content, so its id cannot be computed again, and `scrub` does not read it. The decision and its numbers: the `DECISIONS.md` row "Every signature check is in `core::verify`" (26.8 µs a row on the stored id, 34.2 µs through `admit`). The functions: `docs/spec/code.md#admitted`. The differential test and the vectors of `admit`: `crates/core/tests/differential.rs`, `crates/core/tests/vectors.rs`.

**Design.** `verify::signature(&EventId, &PubKey, &[u8; 64]) -> Result<(), Reject>`: `pubkey` as an x-only point, then the Schnorr check of `sig` on the 32 bytes of the id; `BadSig` for both failures. `verify::stored(&Event) -> Result<(), Reject>`: `BadId` when `computed_id()` is not `id`, then `signature`. `admit` calls `signature` for its step 7, so `schnorr::verify` is written once. Neither function builds an `Admitted`, takes a policy or a size limit, or reads a level. Out of scope: `scrub` (#scrub-lean-rows), a batch check, the fingerprint.

**Acceptance**
- [ ] `verify::stored_agrees_with_admit_and_nostr`: on the generated events and the pathological cases of the differential test, `stored` is `Ok` exactly where `admit` at level `full` and the `nostr` crate accept, and gives `BadId` or `BadSig` where `admit` gives it
- [ ] `verify::signature_on_stored_id`: for a signed event, `signature` on its id is `Ok` with no content and no tags in hand; one flipped bit in `sig`, in `id` or in `pubkey` gives `BadSig`; a `pubkey` that is no point gives `BadSig`; the signature check of the `nostr` crate on the same three values agrees on every case
- [ ] `verify::signature_bip340_vectors`: each verification vector of BIP-340 with a 32-byte message (the CSV of the BIP, committed under `crates/core/tests/data/`) gives its listed result
- [ ] `rg -c 'schnorr::verify' crates/*/src` prints one line: `crates/core/src/verify.rs:1`
