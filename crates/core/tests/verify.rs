//! Properties of the verification chain (docs/spec/collect.md#verification, docs/spec/code.md#admitted): every
//! reason of the closed list is reachable, a message that fails two steps gets the reason of the first, and only
//! `admit` builds an `Admitted`; the check of a stored row (`stored`, `signature`) agrees with `admit`.
//! Sources of truth: the step table of collect.md for the reasons; the `nostr` crate for the inputs where its
//! verdict and these rules differ and for the stored checks; the BIP-340 test vectors
//! (tests/data/bip340-test-vectors.csv, from the BIP repository); the source files for the scanner.

// clippy.toml allows unwrap in #[test] functions only; the helpers below are test code too.
#![allow(clippy::unwrap_used, clippy::panic)]

mod common;

use std::path::{Path, PathBuf};

use bigbrotr_core::permit::{Pool, PoolKind};
use bigbrotr_core::verify::{Check, Reject, admit, signature, stored};
use bigbrotr_core::{
    EventId, Kind, KindPolicy, Level, Method, PubKey, Received, RelayId, SessionId, parse,
};
use common::{MAX_EVENT_SIZE, Signer, generate, nostr_admits, received};

fn verdict(raw: &str, policy: &KindPolicy, max: u32) -> Result<u32, Reject> {
    admit(&received(raw.as_bytes().to_vec()), policy, max, |_| None).map(|a| a.extra_keys())
}

fn full(raw: &str) -> Result<u32, Reject> {
    verdict(raw, &KindPolicy::all(Level::Full), MAX_EVENT_SIZE)
}

/// `raw` with `text` put before its closing brace.
fn with(raw: &str, text: &str) -> String {
    format!("{}{text}}}", &raw[..raw.len() - 1])
}

/// The verdict on `raw` at a kind at `skip`: its `id` and `created_at` members as `serde_json` reads them, not `parse`.
fn skipped(raw: &str) -> Reject {
    let members: serde_json::Value = serde_json::from_str(raw).unwrap();
    let id = hex::decode(members["id"].as_str().unwrap()).unwrap();
    Reject::Skipped {
        id: EventId(id.try_into().unwrap()),
        created_at: members["created_at"].as_u64().unwrap(),
    }
}

#[test]
fn every_reject_reason_is_reachable() {
    let s = Signer::new(2);
    let ok = s.sign(1_765_000_000, 1, &[vec!["t".into(), "x".into()]], "hello");
    let other = s.sign(1_765_000_000, 1, &[], "other");
    let sig_of_other = &other[other.find("\"sig\":").unwrap()..other.len() - 1];

    assert_eq!(full(&ok), Ok(0));
    assert_eq!(
        full(&with(
            &ok,
            ",\"relay\":\"wss://x.invalid\",\"seen\":[1,{\"a\":null}]"
        )),
        Ok(2),
        "extra_key counted"
    );
    assert_eq!(full("{\"id\":"), Err(Reject::BadJson));
    assert_eq!(full(&with(&ok, ",\"kind\":1")), Err(Reject::DuplicateKey));
    assert_eq!(
        full(&ok.replace("\"content\":\"hello\",", "")),
        Err(Reject::MissingField)
    );
    assert_eq!(
        full(&ok.replace("\"kind\":1", "\"kind\":-1")),
        Err(Reject::BadField)
    );
    assert_eq!(
        verdict(
            &ok,
            &KindPolicy::all(Level::Full),
            u32::try_from(ok.len()).unwrap() - 1
        ),
        Err(Reject::TooLarge(Kind(1)))
    );
    assert_eq!(full(&ok.replace("hello", "hellO")), Err(Reject::BadId));
    assert_eq!(
        full(&format!(
            "{},{sig_of_other}}}",
            &ok[..ok.find(",\"sig\":").unwrap()]
        )),
        Err(Reject::BadSig)
    );
    assert_eq!(
        verdict(&ok, &KindPolicy::all(Level::Skip), MAX_EVENT_SIZE),
        Err(skipped(&ok))
    );

    let labels: Vec<&str> = [
        Reject::BadJson,
        Reject::DuplicateKey,
        Reject::MissingField,
        Reject::BadField,
        Reject::TooLarge(Kind(1)),
        Reject::BadId,
        Reject::BadSig,
        skipped(&ok),
    ]
    .iter()
    .map(Reject::reason)
    .collect();
    assert_eq!(
        labels,
        [
            "bad_json",
            "duplicate_key",
            "missing_field",
            "bad_field",
            "too_large",
            "bad_id",
            "bad_sig",
            "skipped"
        ]
    );
}

/// An admitted copy keeps what its `Received` says of where and when it came, and its length is the bytes as
/// received, not the canonical size (docs/spec/code.md#admitted). Source of truth: the `Received` built here.
#[test]
fn admitted_keeps_its_receipt() {
    let s = Signer::new(2);
    let compact = s.sign(1_765_000_000, 1, &[], "hello");
    // The same event with a space after each comma: more bytes on the wire, the same canonical size.
    let spaced = compact.replace(",\"", ", \"");
    assert!(spaced.len() > compact.len());
    let len = u64::try_from(spaced.len()).unwrap();
    let r = Received {
        relay: RelayId(4_000_000_001),
        session: SessionId(u64::MAX - 3),
        method: Method::Neg,
        access: bigbrotr_core::Access::Auth,
        raw: spaced.clone().into(),
        recv_ms: -1_765_000_000_123,
        permit: Pool::new(len, 0, 0).try_take(PoolKind::Live, len).unwrap(),
    };
    let a = admit(&r, &KindPolicy::all(Level::Lean), MAX_EVENT_SIZE, |_| None).unwrap();
    assert_eq!(a.relay(), r.relay);
    assert_eq!(a.session(), r.session);
    assert_eq!(a.method(), r.method);
    assert_eq!(a.access(), r.access);
    assert_eq!(a.recv_ms(), r.recv_ms);
    assert_eq!(a.raw_len(), u32::try_from(spaced.len()).unwrap());
    assert_eq!(a.level(), Level::Lean);
    assert_eq!(a.check(), Check::Full);
}

/// Where the rules of collect.md#verification and the `nostr` crate differ: the differential test does not
/// generate these inputs.
#[test]
fn where_the_rules_differ_from_nostr() {
    let s = Signer::new(2);
    let ok = s.sign(1_765_000_000, 1, &[], "strict");
    let id = &ok[7..71];
    let cases = [
        (ok.replace(id, &id.to_uppercase()), Reject::BadField),
        (
            with(&ok, ",\"relay\":\"a\",\"relay\":\"b\""),
            Reject::DuplicateKey,
        ),
        (
            ok.replace(
                &ok[ok.find("\"sig\":\"").unwrap() + 7..ok.len() - 2],
                &ok[ok.find("\"sig\":\"").unwrap() + 7..ok.len() - 2].to_uppercase(),
            ),
            Reject::BadField,
        ),
    ];
    for (raw, want) in cases {
        assert!(nostr_admits(raw.as_bytes()), "nostr takes {raw}");
        assert_eq!(full(&raw), Err(want), "{raw}");
    }
    // `max_event_size` has no counterpart in NIP-01
    assert!(nostr_admits(ok.as_bytes()));
    assert_eq!(
        verdict(&ok, &KindPolicy::all(Level::Full), 300),
        Err(Reject::TooLarge(Kind(1)))
    );
    // the other way: an empty tag is a list of strings (step 4); the `nostr` crate refuses it
    let plain = s.sign_json(1_765_000_000, 1, "[]", "\"x\"");
    assert_eq!(
        (full(&plain), nostr_admits(plain.as_bytes())),
        (Ok(0), true)
    );
    let empty_tag = s.sign_json(1_765_000_000, 1, "[[],[\"t\"]]", "\"x\"");
    assert_eq!(
        (full(&empty_tag), nostr_admits(empty_tag.as_bytes())),
        (Ok(0), false)
    );
}

/// The whole message is read before a step judges it: the first failing step of the table names the reason.
#[test]
fn first_failing_step_names_the_reason() {
    let s = Signer::new(2);
    let ok = s.sign(1_765_000_000, 7, &[], "+");
    let no_content = ok.replace("\"content\":\"+\",", "");
    let changed = ok.replace("\"content\":\"+\"", "\"content\":\"-\"");
    let cases = [
        // 1 before 2: a repeated key, then broken JSON
        (with(&ok, ",\"kind\":7,\"x\":"), Reject::BadJson),
        // 1 before 4: a bad form, then a lone surrogate in a field
        (
            ok.replace("\"kind\":7", "\"kind\":-7")
                .replace("\"content\":\"+\"", "\"content\":\"\\ud800\""),
            Reject::BadJson,
        ),
        // 2 before 3
        (with(&no_content, ",\"kind\":7"), Reject::DuplicateKey),
        // 3 before 4
        (
            no_content.replace("\"kind\":7", "\"kind\":\"7\""),
            Reject::MissingField,
        ),
        // 4 before 5 and 6
        (ok.replace("\"kind\":7", "\"kind\":7.0"), Reject::BadField),
        // skip before 5, 6 and 7: unverified, with the id that the message names
        (changed.clone(), skipped(&changed)),
    ];
    for (raw, want) in cases {
        let policy = KindPolicy::all(if matches!(want, Reject::Skipped { .. }) {
            Level::Skip
        } else {
            Level::Full
        });
        assert_eq!(verdict(&raw, &policy, 10), Err(want), "{raw}");
    }
    // 5 before 6, 6 before 7
    assert_eq!(
        verdict(&changed, &KindPolicy::all(Level::Full), 10),
        Err(Reject::TooLarge(Kind(7)))
    );
    let bad_sig = changed.replace(&changed[changed.len() - 10..changed.len() - 2], "00000000");
    assert_eq!(full(&bad_sig), Err(Reject::BadId));
}

/// The signature bytes of a compact event.
fn sig_of(raw: &str) -> [u8; 64] {
    let at = raw.find("\"sig\":\"").unwrap() + 7;
    hex::decode(&raw[at..at + 128]).unwrap().try_into().unwrap()
}

/// The first 8 bytes of SHA-256 over the 64 signature bytes.
fn fingerprint_of(raw: &str) -> [u8; 8] {
    use sha2::Digest;
    sha2::Sha256::digest(sig_of(raw))[..8].try_into().unwrap()
}

/// `raw` with its signature replaced by `sig`.
fn with_sig(raw: &str, sig: &[u8; 64]) -> String {
    let at = raw.find("\"sig\":\"").unwrap() + 7;
    format!("{}{}{}", &raw[..at], hex::encode(sig), &raw[at + 128..])
}

/// Step 8 (docs/spec/collect.md#verification), the `ForgedCopy` case of docs/spec/code.md#replay: a known id served
/// with another signature gets the full check, so an invalid one is `bad_sig` and a valid one is admitted with its
/// own fingerprint. Source of truth: `secp256k1` signs the second, valid signature; SHA-256 here gives the
/// fingerprints.
#[test]
fn forged_copy_fails() {
    let s = Signer::new(2);
    let raw = s.sign(1_765_000_000, 1, &[], "known");
    let id = bigbrotr_core::parse(raw.as_bytes()).unwrap().event.id;
    let true_fp = fingerprint_of(&raw);
    let admit_with = |raw: &str, known: Option<[u8; 8]>| {
        admit(
            &received(raw.as_bytes().to_vec()),
            &KindPolicy::all(Level::Full),
            MAX_EVENT_SIZE,
            |asked| (*asked == id).then_some(known).flatten(),
        )
    };

    // the first copy: no fingerprint in the map, the full check sets it
    let first = admit_with(&raw, None).unwrap();
    assert_eq!((first.check(), first.fingerprint()), (Check::Full, true_fp));
    // the same copy again: one SHA-256 of the signature
    let copy = admit_with(&raw, Some(true_fp)).unwrap();
    assert_eq!(
        (copy.check(), copy.fingerprint()),
        (Check::Fingerprint, true_fp)
    );

    // forged copies: one bit, one byte or the whole signature changed; each gets the full check and fails
    let sig = sig_of(&raw);
    let other = s.sign(1_765_000_000, 1, &[], "other");
    let mut forged = vec![with_sig(&raw, &[0; 64]), with_sig(&raw, &sig_of(&other))];
    for i in [0, 31, 32, 63] {
        let mut bad = sig;
        bad[i] ^= 1;
        forged.push(with_sig(&raw, &bad));
    }
    for raw in &forged {
        assert_ne!(fingerprint_of(raw), true_fp);
        assert_eq!(
            admit_with(raw, Some(true_fp)).err(),
            Some(Reject::BadSig),
            "{raw}"
        );
        assert!(!nostr_admits(raw.as_bytes()), "{raw}");
    }

    // another valid signature of the same id (other aux randomness): admitted after the full check, its own
    // fingerprint
    let keypair = secp256k1::Keypair::from_secret_bytes([2; 32]).unwrap();
    let second = secp256k1::schnorr::sign_with_aux_rand(&id.0, &keypair, &[7; 32]).to_byte_array();
    assert_ne!(second, sig);
    let valid = with_sig(&raw, &second);
    assert!(nostr_admits(valid.as_bytes()));
    let a = admit_with(&valid, Some(true_fp)).unwrap();
    assert_eq!(
        (a.check(), a.fingerprint()),
        (Check::Full, fingerprint_of(&valid))
    );

    // a copy with the true fingerprint still has its id computed again (step 6)
    assert_eq!(
        admit_with(&raw.replace("known", "knowN"), Some(true_fp)).err(),
        Some(Reject::BadId)
    );
}

/// The places that could build an `Admitted` other than `admit`: a struct literal outside verify.rs, a derive or
/// an impl of `Default`, `Deserialize`, `From` or `TryFrom` for it. One line per finding, as `path: what`.
fn admitted_builders(root: &Path) -> Vec<String> {
    let mut findings = Vec::new();
    for file in rust_files(&root.join("crates")) {
        let rel = file
            .strip_prefix(root)
            .unwrap()
            .to_string_lossy()
            .into_owned();
        if !rel.contains("/src/") {
            continue;
        }
        // comments dropped, whitespace runs made one space, so a match spans lines
        let text = std::fs::read_to_string(&file).unwrap();
        let code: Vec<&str> = text
            .lines()
            .map(|l| l.split("//").next().unwrap())
            .collect();
        let code = code
            .join(" ")
            .split_whitespace()
            .collect::<Vec<_>>()
            .join(" ");
        if rel != "crates/core/src/verify.rs"
            && (code.contains("Admitted {") || code.contains("Admitted{"))
        {
            findings.push(format!("{rel}: Admitted built outside verify.rs"));
        }
        for (at, _) in code.match_indices(" for Admitted") {
            let head = &code[code[..at].rfind("impl").unwrap_or(0)..at];
            for word in ["Default", "Deserialize", "From<"] {
                if head.contains(word) {
                    findings.push(format!("{rel}: impl {word} for Admitted"));
                }
            }
        }
        if let Some(at) = code.find("struct Admitted") {
            let attrs = &code[code[..at].rfind(['}', ';']).map_or(0, |i| i + 1)..at];
            for word in ["Default", "Deserialize"] {
                if attrs.contains(word) {
                    findings.push(format!("{rel}: derive {word} on Admitted"));
                }
            }
        }
    }
    findings.sort();
    findings
}

fn rust_files(dir: &Path) -> Vec<PathBuf> {
    let mut out = Vec::new();
    for entry in std::fs::read_dir(dir).unwrap() {
        let path = entry.unwrap().path();
        if path.is_dir()
            && path
                .file_name()
                .is_some_and(|n| n != "target" && n != "fuzz")
        {
            out.extend(rust_files(&path));
        } else if path.extension().is_some_and(|e| e == "rs") {
            out.push(path);
        }
    }
    out
}

#[test]
fn only_admit_builds_admitted() {
    let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("../..");
    assert_eq!(admitted_builders(&root), Vec::<String>::new());

    // The scanner finds each planted violation in a copy of verify.rs and in another crate.
    let tree =
        Path::new(env!("CARGO_TARGET_TMPDIR")).join(format!("planted-{}", std::process::id()));
    std::fs::create_dir_all(tree.join("crates/core/src")).unwrap();
    std::fs::create_dir_all(tree.join("crates/store/src/writer")).unwrap();
    let verify = std::fs::read_to_string(root.join("crates/core/src/verify.rs")).unwrap();
    let planted = verify.replacen(
        "#[derive(Clone, Debug)]\npub struct Admitted",
        "#[derive(Clone, Debug, Default)]\npub struct Admitted",
        1,
    ) + "\nimpl From<Event> for Admitted { fn from(e: Event) -> Self { todo!() } }\n"
        + "impl<'de> serde::Deserialize<'de> for Admitted {}\n";
    std::fs::write(tree.join("crates/core/src/verify.rs"), planted).unwrap();
    std::fs::write(
        tree.join("crates/store/src/writer/forge.rs"),
        "fn forge(e: Event) -> Admitted {\n    Admitted\n    { event: e }\n}\n",
    )
    .unwrap();
    let found = admitted_builders(&tree);
    std::fs::remove_dir_all(&tree).unwrap();
    assert_eq!(
        found,
        [
            "crates/core/src/verify.rs: derive Default on Admitted",
            "crates/core/src/verify.rs: impl Deserialize for Admitted",
            "crates/core/src/verify.rs: impl From< for Admitted",
            "crates/store/src/writer/forge.rs: Admitted built outside verify.rs",
        ]
    );
}

/// The verdict of `stored` on the fields as `parse` reads them (`None`: they do not parse, so no row holds them),
/// and of `admit` at level `full`.
fn stored_and_admit(raw: &[u8]) -> (Option<Result<(), Reject>>, Result<(), Reject>) {
    let ours = parse(raw).ok().map(|p| stored(&p.event));
    let admitted = admit(
        &received(raw.to_vec()),
        &KindPolicy::all(Level::Full),
        MAX_EVENT_SIZE,
        |_| None,
    )
    .map(|_| ());
    (ours, admitted)
}

/// `stored` is `Ok` exactly where `admit` at level `full` and the `nostr` crate accept, and gives the `BadId` or
/// `BadSig` of `admit`: on the inputs of the differential test and its pathological cases. Source of truth: the
/// `nostr` crate (its own id serialization and Schnorr check).
#[test]
fn stored_agrees_with_admit_and_nostr() {
    let mut disagree = Vec::new();
    let mut counts = [0usize; 3]; // Ok, BadId, BadSig
    let mut judge = |name: &str, raw: &[u8]| {
        let theirs = nostr_admits(raw);
        let (ours, admitted) = stored_and_admit(raw);
        let agrees = match admitted {
            Ok(()) => ours == Some(Ok(())) && theirs,
            Err(reject @ (Reject::BadId | Reject::BadSig)) => ours == Some(Err(reject)) && !theirs,
            // steps 1 to 4: no fields, so no stored row
            Err(_) => ours.is_none() && !theirs,
        };
        match ours {
            Some(Ok(())) => counts[0] += 1,
            Some(Err(Reject::BadId)) => counts[1] += 1,
            Some(Err(Reject::BadSig)) => counts[2] += 1,
            _ => {}
        }
        if !agrees && disagree.len() < 10 {
            disagree.push(format!(
                "{name}: stored {ours:?}, admit {admitted:?}, nostr {theirs}: {}",
                String::from_utf8_lossy(raw)
            ));
        }
    };
    for (name, raw, _) in generate::pathological() {
        judge(&name, &raw);
    }
    generate::inputs(0x5eed_5707, 2_000, |_, raw| judge("generated", raw));
    assert!(disagree.is_empty(), "{}", disagree.join("\n"));
    // Each verdict is common, so agreement is not agreement on one answer only.
    assert!(
        counts.iter().all(|&n| n > 500),
        "Ok, BadId, BadSig: {counts:?}"
    );
}

/// The signature check on a stored id, with no content and no tags: one flipped bit of `sig`, `id` or `pubkey`
/// fails it, and a `pubkey` that is no point fails it. Source of truth: the signature check of the `nostr` crate
/// on the same three values.
#[test]
fn signature_on_stored_id() {
    let s = Signer::new(5);
    let event = parse(s.sign(1_765_000_000, 1, &[], "lean").as_bytes())
        .unwrap()
        .event;
    let (id, pubkey, sig) = (event.id, event.pubkey, event.sig);
    let nostr_signature = |id: &EventId, pubkey: &PubKey, sig: &[u8; 64]| {
        nostr::prelude::Event::new(
            nostr::prelude::EventId::from_byte_array(id.0),
            nostr::prelude::PublicKey::from_byte_array(pubkey.0),
            nostr::prelude::Timestamp::from_secs(0),
            nostr::prelude::Kind::from_u16(0),
            [],
            "",
            nostr::prelude::Signature::from_byte_array(*sig),
        )
        .verify_signature()
    };
    let mut cases = vec![("as signed".to_string(), id, pubkey, sig, Ok(()))];
    for bit in 0..512 {
        let mut bad = sig;
        bad[bit / 8] ^= 1 << (bit % 8);
        cases.push((
            format!("sig bit {bit}"),
            id,
            pubkey,
            bad,
            Err(Reject::BadSig),
        ));
    }
    for bit in 0..256 {
        let mut bad = id;
        bad.0[bit / 8] ^= 1 << (bit % 8);
        cases.push((
            format!("id bit {bit}"),
            bad,
            pubkey,
            sig,
            Err(Reject::BadSig),
        ));
        let mut bad = pubkey;
        bad.0[bit / 8] ^= 1 << (bit % 8);
        cases.push((
            format!("pubkey bit {bit}"),
            id,
            bad,
            sig,
            Err(Reject::BadSig),
        ));
    }
    // not an x coordinate: at or above the field size, and below it but with no point (vector 5 of BIP-340)
    for no_point in [
        [0xff; 32],
        hex32("FFFFFFFFFFFFFFFFFFFFFFFFFFFFFFFFFFFFFFFFFFFFFFFFFFFFFFFEFFFFFC2F"),
        hex32("EEFDEA4CDB677750A420FEE807EACF21EB9898AE79B9768766E4FAA04A2D4A34"),
    ] {
        assert!(secp256k1::XOnlyPublicKey::from_byte_array(no_point).is_err());
        cases.push((
            format!("pubkey {}", hex::encode(no_point)),
            id,
            PubKey(no_point),
            sig,
            Err(Reject::BadSig),
        ));
    }
    for (name, id, pubkey, sig, want) in cases {
        assert_eq!(signature(&id, &pubkey, &sig), want, "{name}");
        assert_eq!(
            nostr_signature(&id, &pubkey, &sig),
            want.is_ok(),
            "{name}: nostr"
        );
    }
}

fn hex32(s: &str) -> [u8; 32] {
    hex::decode(s).unwrap().try_into().unwrap()
}

/// Each verification vector of BIP-340 with a 32-byte message gives its listed result. Source of truth: the CSV of
/// the BIP (bip-0340/test-vectors.csv of github.com/bitcoin/bips), committed as is.
#[test]
fn signature_bip340_vectors() {
    let text = include_str!("data/bip340-test-vectors.csv");
    let mut checked = Vec::new();
    for line in text.lines().skip(1).filter(|l| !l.trim().is_empty()) {
        // index, secret key, public key, aux_rand, message, signature, verification result, comment
        let f: Vec<&str> = line.splitn(8, ',').collect();
        let Ok(message) = <[u8; 32]>::try_from(hex::decode(f[4]).unwrap()) else {
            continue; // the vectors of BIP-340 for a message of another length: an event id has 32 bytes
        };
        let want = match f[6] {
            "TRUE" => Ok(()),
            "FALSE" => Err(Reject::BadSig),
            other => panic!("vector {}: result {other}", f[0]),
        };
        let sig: [u8; 64] = hex::decode(f[5]).unwrap().try_into().unwrap();
        assert_eq!(
            signature(&EventId(message), &PubKey(hex32(f[2])), &sig),
            want,
            "vector {}: {}",
            f[0],
            f[7]
        );
        checked.push(f[0]);
    }
    // indexes 0 to 14 have a 32-byte message; 15 to 18 have 0, 1, 17 and 100 bytes
    assert_eq!(checked, (0..15).map(|i| i.to_string()).collect::<Vec<_>>());
}
