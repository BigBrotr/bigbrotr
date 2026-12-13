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
use common::{MAX_EVENT_SIZE, Signer, map_strings, nostr_admits, received, spread, utf16_escape};
use serde_json::Value;

/// SplitMix64: a fixed seed per thread gives the same inputs on every run.
struct Rng(u64);

impl Rng {
    fn next(&mut self) -> u64 {
        self.0 = self.0.wrapping_add(0x9e37_79b9_7f4a_7c15);
        let mut z = self.0;
        z = (z ^ (z >> 30)).wrapping_mul(0xbf58_476d_1ce4_e5b9);
        z = (z ^ (z >> 27)).wrapping_mul(0x94d0_49bb_1331_11eb);
        z ^ (z >> 31)
    }

    fn below(&mut self, n: usize) -> usize {
        usize::try_from(self.next() % u64::try_from(n).unwrap()).unwrap()
    }

    fn pick<'a, T>(&mut self, items: &'a [T]) -> &'a T {
        &items[self.below(items.len())]
    }
}

/// Characters that break serializers: escapes, control characters, line and paragraph separators, a BOM,
/// non-characters, astral code points, a combining accent (the NFD form of é next to the NFC form).
const ATOMS: &[&str] = &[
    "\"",
    "\\",
    "/",
    "\u{0}",
    "\u{1}",
    "\u{8}",
    "\t",
    "\n",
    "\u{b}",
    "\u{c}",
    "\r",
    "\u{1b}",
    "\u{1f}",
    "\u{7f}",
    "\u{80}",
    "é",
    "e\u{301}",
    "\u{2028}",
    "\u{2029}",
    "\u{feff}",
    "\u{fffd}",
    "\u{ffff}",
    "😀",
    "\u{10ffff}",
    "中",
    "\u{202e}",
    "<script>",
    "\\u0041",
    " ",
    "nostr",
];

fn text(rng: &mut Rng, max: usize) -> String {
    let n = rng.below(max + 1);
    (0..n)
        .map(|_| {
            if rng.below(3) == 0 {
                char::from(b' ' + u8::try_from(rng.below(95)).unwrap()).to_string()
            } else {
                rng.pick(ATOMS).to_string()
            }
        })
        .collect()
}

fn tags(rng: &mut Rng) -> Vec<Vec<String>> {
    (0..rng.below(5))
        .map(|_| (0..1 + rng.below(4)).map(|_| text(rng, 6)).collect())
        .collect()
}

fn created_at(rng: &mut Rng) -> u64 {
    match rng.below(6) {
        0 => 0,
        1 => u64::MAX,
        2 => 4_102_444_800,
        3 => (1 << 53) + 1,
        4 => rng.next(),
        _ => 1_700_000_000 + rng.next() % 100_000_000,
    }
}

fn kind(rng: &mut Rng) -> u16 {
    match rng.below(4) {
        0 => *rng.pick(&[0, 1, 3, 5, 7, 1059, 30023, 65535]),
        _ => u16::try_from(rng.next() % 65536).unwrap(),
    }
}

/// Whitespace of every JSON kind around every structural character outside strings.
fn spread_random(json: &str, rng: &mut Rng) -> String {
    spread(json, || {
        (0..rng.below(3))
            .map(|_| *rng.pick(&[" ", "\n", "\r", "\t", "  "]))
            .collect()
    })
}

/// `\uXXXX` for every non-ASCII character (surrogate pairs for astral ones) and for some ASCII ones, in keys and
/// values; `\/` for `/`; hex digits in either case.
fn escape_more(json: &str, rng: &mut Rng) -> String {
    map_strings(json, |c| {
        if c == '/' && rng.below(2) == 0 {
            Some("\\/".to_string())
        } else if !c.is_ascii() || rng.below(4) == 0 {
            Some(utf16_escape(c, rng.below(2) == 0))
        } else {
            None
        }
    })
}

/// One of the seven fields with a form that NIP-01 and the strict rules both refuse.
fn bad_form(rng: &mut Rng, v: &mut Value) {
    let (key, bad): (&str, &[&str]) = match rng.below(6) {
        0 => (
            "kind",
            &["65536", "-1", "1.5", "\"1\"", "null", "1e2", "-0", "70000"],
        ),
        1 => (
            "created_at",
            &[
                "-1",
                "18446744073709551616",
                "1.0",
                "\"1700000000\"",
                "true",
                "1e9",
            ],
        ),
        2 => (
            "tags",
            &[
                "{\"t\":\"x\"}",
                "[\"t\"]",
                "[[\"t\",1]]",
                "[[null]]",
                "\"\"",
                "[[[\"t\"]]]",
            ],
        ),
        3 => ("content", &["5", "null", "[]", "{}"]),
        4 => ("id", &["\"\"", "7", "\"0a7bc191\""]),
        _ => ("sig", &["\"\"", "[]", "\"4ee7\""]),
    };
    v[key] = serde_json::from_str(rng.pick(bad)).unwrap();
}

/// A mutation of a signed event, as the bytes a relay could send.
fn mutate(rng: &mut Rng, compact: &str, other: &Value) -> Vec<u8> {
    let mut v: Value = serde_json::from_str(compact).unwrap();
    let fields = [
        "id",
        "pubkey",
        "created_at",
        "kind",
        "tags",
        "content",
        "sig",
    ];
    match rng.below(14) {
        0 => {
            v["content"] = Value::String(format!(
                "{}{}x",
                v["content"].as_str().unwrap(),
                text(rng, 2)
            ))
        }
        1 => v["created_at"] = Value::from(v["created_at"].as_u64().unwrap().wrapping_add(1)),
        2 => {
            let mut sig = v["sig"].as_str().unwrap().to_string().into_bytes();
            let i = rng.below(sig.len());
            sig[i] = if sig[i] == b'0' { b'1' } else { b'0' };
            v["sig"] = Value::String(String::from_utf8(sig).unwrap());
        }
        3 => v["sig"] = other["sig"].clone(),
        4 => v["id"] = other["id"].clone(),
        5 => v["pubkey"] = other["pubkey"].clone(),
        6 => {
            v.as_object_mut().unwrap().remove(*rng.pick(&fields));
        }
        7 => {
            // a known key twice, the second value equal or not
            let key = *rng.pick(&fields);
            let value = if rng.below(2) == 0 {
                v[key].clone()
            } else {
                other[key].clone()
            };
            let json = v.to_string();
            return format!("{},\"{key}\":{value}}}", &json[..json.len() - 1]).into_bytes();
        }
        8 => bad_form(rng, &mut v),
        9 => {
            let json = v.to_string();
            return json.as_bytes()[..rng.below(json.len())].to_vec();
        }
        10 => {
            // one byte of the content replaced: an escape, a quote, a byte that is not UTF-8
            let mut json = compact.as_bytes().to_vec();
            let start = compact.find("\"content\":\"").unwrap() + 11;
            let end = compact[start..].find("\",\"sig\"").unwrap() + start;
            if end > start {
                let i = start + rng.below(end - start);
                json[i] = *rng.pick(&[b'"', b'\\', 0xff, 0xc3, b'\n', b'a', 0x80, b'u', 0]);
            }
            return json;
        }
        11 => {
            let hex = *rng.pick(&["id", "pubkey", "sig"]);
            let s = v[hex].as_str().unwrap();
            v[hex] = Value::String(if rng.below(2) == 0 {
                s[1..].to_string()
            } else {
                format!("{s}0")
            });
        }
        12 => return format!("[{compact}]").into_bytes(),
        _ => {
            v["relay"] = Value::String("wss://example.invalid".into());
            v["zz"] = serde_json::json!({"a": [1, 2.5, {"b": null}], "c": "\u{2028}"});
        }
    }
    v.to_string().into_bytes()
}

/// One valid form of the signed event: compact, spread with whitespace, escaped, or reordered with an extra key.
fn valid_form(rng: &mut Rng, compact: &str) -> Vec<u8> {
    match rng.below(4) {
        0 => compact.as_bytes().to_vec(),
        1 => spread_random(compact, rng).into_bytes(),
        2 => escape_more(compact, rng).into_bytes(),
        _ => {
            let mut v: Value = serde_json::from_str(compact).unwrap(); // a sorted map: another key order
            v["client"] = Value::String("x".into());
            serde_json::to_string_pretty(&v).unwrap().into_bytes()
        }
    }
}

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

fn check(raw: &[u8], known: &Known, tally: &mut Tally) {
    let theirs = nostr_admits(raw);
    let mut wrong = known.fingerprint;
    wrong[0] ^= 1;
    for (map, want) in [
        (Some(known.fingerprint), Check::Fingerprint),
        (Some(wrong), Check::Full),
        (None, Check::Full),
    ] {
        let ours = admit(
            &received(raw.to_vec()),
            &KindPolicy::all(Level::Full),
            MAX_EVENT_SIZE,
            |id| (*id == known.id).then_some(map).flatten(),
        );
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
    let mut rng = Rng(seed);
    let signers: Vec<Signer> = (1..=4).map(Signer::new).collect();
    let mut tally = Tally {
        inputs: 0,
        admitted: 0,
        by_fingerprint: 0,
        disagree: Vec::new(),
    };
    let mut other: Value = serde_json::from_str(&signers[0].sign(1, 1, &[], "other")).unwrap();
    for _ in 0..signed {
        let signer = rng.pick(&signers);
        let content = if rng.below(50) == 0 {
            text(&mut rng, 3_000)
        } else {
            text(&mut rng, 40)
        };
        let compact = signer.sign(
            created_at(&mut rng),
            kind(&mut rng),
            &tags(&mut rng),
            &content,
        );
        let known = Known::of(&compact);
        check(&valid_form(&mut rng, &compact), &known, &mut tally);
        for _ in 0..9 {
            check(&mutate(&mut rng, &compact, &other), &known, &mut tally);
        }
        other = serde_json::from_str(&compact).unwrap();
    }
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
    let s = Signer::new(9);
    let t = |v: &[&str]| v.iter().map(|x| x.to_string()).collect::<Vec<String>>();
    let mut cases: Vec<(String, Vec<u8>, bool)> = Vec::new();
    let mut add = |name: &str, raw: Vec<u8>, want: bool| cases.push((name.to_string(), raw, want));

    let escapes = s.sign(
        1_765_000_000,
        1,
        &[t(&["e", "\"\\/\u{8}\u{c}\n\r\t\u{0}\u{1f}"])],
        "q\"b\\s/\u{8}\u{c}\n\r\t\u{0}\u{1f}\u{7f}",
    );
    add("JSON escapes, compact", escapes.clone().into_bytes(), true);
    add(
        "JSON escapes, every character as \\uXXXX",
        map_strings(&escapes, |c| Some(utf16_escape(c, false))).into_bytes(),
        true,
    );
    let sep = s.sign(
        1_765_000_000,
        1,
        &[t(&["t", "\u{2028}"])],
        "line\u{2028}paragraph\u{2029}end",
    );
    add("U+2028 and U+2029, raw", sep.clone().into_bytes(), true);
    add(
        "U+2028 and U+2029, escaped",
        sep.replace('\u{2028}', "\\u2028")
            .replace('\u{2029}', "\\u2029")
            .into_bytes(),
        true,
    );
    add(
        "created_at u64::MAX",
        s.sign(u64::MAX, 1, &[], "max").into_bytes(),
        true,
    );
    add(
        "created_at 2^53 + 1",
        s.sign((1 << 53) + 1, 1, &[], "2^53+1").into_bytes(),
        true,
    );
    let big = s
        .sign(1_765_000_000, 1, &[], "x")
        .replace("1765000000", "18446744073709551616");
    add("created_at 2^64", big.into_bytes(), false);
    add(
        "empty tags",
        s.sign(1_765_000_000, 1, &[], "").into_bytes(),
        true,
    );
    add(
        "non-normalized Unicode (NFD)",
        s.sign(
            1_765_000_000,
            1,
            &[t(&["t", "e\u{301}"])],
            "cafe\u{301} A\u{30a}",
        )
        .into_bytes(),
        true,
    );
    let nfc = s.sign(1_765_000_000, 1, &[], "café");
    add(
        "NFC content changed to NFD after signing",
        nfc.replace("café", "cafe\u{301}").into_bytes(),
        false,
    );
    let k = s.sign(1_765_000_000, 65_535, &[], "kind");
    add("kind 65,535", k.clone().into_bytes(), true);
    add(
        "kind 65,536",
        k.replace("\"kind\":65535", "\"kind\":65536").into_bytes(),
        false,
    );
    let c = s.sign(0, 1, &[], "zero");
    add("created_at 0", c.clone().into_bytes(), true);
    add(
        "created_at -1",
        c.replace("\"created_at\":0", "\"created_at\":-1")
            .into_bytes(),
        false,
    );
    add(
        "lone surrogate in content",
        s.sign(1, 1, &[], "x")
            .replace("\"content\":\"x\"", "\"content\":\"\\ud800\"")
            .into_bytes(),
        false,
    );

    for (name, raw, want) in cases {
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
