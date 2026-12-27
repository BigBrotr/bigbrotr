//! Property: `admit` and the verification of the `nostr` crate give the same verdict, admit or reject, on every
//! input: at least 100,000 generated, signed and mutated events, and the pathological cases of
//! docs/spec/code.md#admitted. Each input runs three times, as the dedupe map could answer for the id of the signed
//! event (step 8 of docs/spec/collect.md#verification): the fingerprint of its verified signature, a wrong
//! fingerprint, and none.
//! Source of truth: the `nostr` crate (a dev-dependency only): its own JSON parser, id serialization and Schnorr
//! check. The events are signed with ids that it computes.
//!
//! Inputs where the rules of docs/spec/collect.md#verification and the `nostr` crate differ are not generated:
//! upper-case hex, NIP-19 forms of an id or key, a repeated unknown key and an event over `max_event_size` (the
//! `nostr` crate takes them), an empty tag (it refuses it). `verify::where_the_rules_differ_from_nostr` pins them.

// clippy.toml allows unwrap in #[test] functions only; the helpers below are test code too.
#![allow(clippy::unwrap_used, clippy::panic)]

mod common;

use bigbrotr_core::verify::{Check, admit};
use bigbrotr_core::{EventId, KindPolicy, Level};
use common::{MAX_EVENT_SIZE, generate, nostr_admits, received};
use serde_json::Value;

struct Tally {
    inputs: usize,
    admitted: usize,
    /// Copies admitted by the fingerprint alone.
    by_fingerprint: usize,
    disagree: Vec<String>,
}

/// The id and the signature fingerprint of the signed event, as the dedupe map holds them after its full check.
struct Known {
    id: EventId,
    fingerprint: [u8; 8],
}

impl Known {
    fn of(compact: &str) -> Self {
        use sha2::Digest;
        let v: Value = serde_json::from_str(compact).unwrap();
        let hex32 = |s: &Value| -> [u8; 32] {
            hex::decode(s.as_str().unwrap())
                .unwrap()
                .try_into()
                .unwrap()
        };
        let sig = hex::decode(v["sig"].as_str().unwrap()).unwrap();
        Self {
            id: EventId(hex32(&v["id"])),
            fingerprint: sha2::Sha256::digest(&sig)[..8].try_into().unwrap(),
        }
    }
}

fn check(raw: &[u8], known: &Known, policy: &KindPolicy, tally: &mut Tally) {
    let theirs = nostr_admits(raw);
    let mut wrong = known.fingerprint;
    wrong[0] ^= 1;
    for (map, want) in [
        (Some(known.fingerprint), Check::Fingerprint),
        (Some(wrong), Check::Full),
        (None, Check::Full),
    ] {
        let ours = admit(&received(raw.to_vec()), policy, MAX_EVENT_SIZE, |id| {
            (*id == known.id).then_some(map).flatten()
        });
        tally.inputs += 1;
        tally.admitted += usize::from(ours.is_ok());
        let how = ours.as_ref().map(|a| a.check());
        tally.by_fingerprint += usize::from(how == Ok(Check::Fingerprint));
        if (ours.is_ok() != theirs || how.is_ok_and(|how| how != want)) && tally.disagree.len() < 10
        {
            tally.disagree.push(format!(
                "admit {how:?} with the map {map:?}, nostr {theirs}: {}",
                String::from_utf8_lossy(raw)
            ));
        }
    }
}

fn run(seed: u64, signed: usize) -> Tally {
    let mut tally = Tally {
        inputs: 0,
        admitted: 0,
        by_fingerprint: 0,
        disagree: Vec::new(),
    };
    // Once for all inputs: a policy holds a level for each kind, and to make one costs ten times what `admit` does.
    let policy = KindPolicy::all(Level::Full);
    generate::inputs(seed, signed, |compact, raw| {
        check(raw, &Known::of(compact), &policy, &mut tally);
    });
    tally
}

#[test]
fn admit_agrees_with_nostr() {
    const THREADS: u64 = 4;
    const SIGNED_PER_THREAD: usize = 2_500; // 10 inputs each: 100,000 in all
    let tallies: Vec<Tally> = std::thread::scope(|s| {
        let handles: Vec<_> = (0..THREADS)
            .map(|t| s.spawn(move || run(0x5eed_0000 + t, SIGNED_PER_THREAD)))
            .collect();
        handles.into_iter().map(|h| h.join().unwrap()).collect()
    });
    let inputs: usize = tallies.iter().map(|t| t.inputs).sum();
    let admitted: usize = tallies.iter().map(|t| t.admitted).sum();
    let by_fingerprint: usize = tallies.iter().map(|t| t.by_fingerprint).sum();
    let disagree: Vec<&String> = tallies.iter().flat_map(|t| &t.disagree).collect();
    assert!(
        disagree.is_empty(),
        "admit and nostr disagree:\n{}",
        disagree
            .iter()
            .map(|s| s.as_str())
            .collect::<Vec<_>>()
            .join("\n")
    );
    assert!(inputs >= 300_000, "{inputs} runs of admit");
    // Both verdicts are common, so agreement is not agreement on one answer only.
    assert!(
        admitted > inputs / 20 && admitted < inputs / 2,
        "{admitted} of {inputs} admitted"
    );
    // The three runs of an input agree, and each copy admitted with the true fingerprint took the short path.
    assert_eq!(
        by_fingerprint * 3,
        admitted,
        "admitted by the fingerprint, of {admitted}"
    );
}

/// The pathological cases of docs/spec/code.md#admitted, each written out, and the verdict both must give.
#[test]
fn pathological_cases_agree() {
    for (name, raw, want) in generate::pathological() {
        let ours = admit(
            &received(raw.clone()),
            &KindPolicy::all(Level::Full),
            MAX_EVENT_SIZE,
            |_| None,
        )
        .is_ok();
        assert_eq!(
            (ours, nostr_admits(&raw)),
            (want, want),
            "{name}: (admit, nostr)"
        );
    }
}
