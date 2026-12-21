//! Property: the public key of a secret key is its x-only public key of BIP-340, the npub that `key show` prints, and
//! only the numbers from 1 to n - 1 are secret keys (docs/spec/security.md#secrets, docs/spec/cli.md#key). No byte of
//! a secret key reaches a `Debug` output. A `Signer` signs events that `verify::admit` and the `nostr` crate accept,
//! with the signature that BIP-340 gives for its auxiliary bytes (docs/spec/census.md#keys).
//! Sources of truth: the test vectors of BIP-340 (bip-0340/test-vectors.csv of github.com/bitcoin/bips, committed as
//! tests/data/bip340-test-vectors.csv; rows 0 to 3 also copied below), the generator G of secp256k1 and its order n
//! (SEC 2, section 2.4.1), and the `nostr` crate (a dev-dependency only), which derives the key, computes the id and
//! checks the signature with its own serializer and its own secp256k1 build (0.30, not the 0.33 of core).

// clippy.toml allows unwrap and panic in #[test] functions only; the helpers below are test code too.
#![allow(clippy::unwrap_used, clippy::panic)]

mod common;

// In `mod sign`, so that the names are `sign::<name>`.
mod sign {
    use bigbrotr_core::nip19::{Bad, nsec};
    use bigbrotr_core::sign::{BadKey, SecretKey, Signer, Template};
    use bigbrotr_core::verify::{Check, Reject, admit, signature};
    use bigbrotr_core::{Event, EventId, Kind, KindPolicy, Level, PubKey};
    use nostr::prelude::{Keys, SecretKey as NostrSecretKey, ToBech32};
    use proptest::prelude::*;
    use sha2::{Digest, Sha256};

    use super::common::{MAX_EVENT_SIZE, received};

    /// BIP-340 test vectors 0 to 3, the first rows with a secret key: (secret key, public key).
    const BIP340: [(&str, &str); 4] = [
        (
            "0000000000000000000000000000000000000000000000000000000000000003",
            "F9308A019258C31049344F85F89D5229B531C845836F99B08601F113BCE036F9",
        ),
        (
            "B7E151628AED2A6ABF7158809CF4F3C762E7160F38B4DA56A784D9045190CFEF",
            "DFF1D77F2A671C5F36183726DB2341BE58FEAE1DA2DECED843240F7B502BA659",
        ),
        (
            "C90FDAA22168C234C4C6628B80DC1CD129024E088A67CC74020BBEA63B14E5C9",
            "DD308AFEC5777E13121FA72B9CC1B7CC0139715309B086C960E18FD969774EB8",
        ),
        (
            "0B432B2677937381AEF05BB02A66ECD012773062CF3FA2549E44F58ED2401710",
            "25D1DFF95105F5253C4022F628A996AD3A0D95FBF21D468A1B33F8C160D8F517",
        ),
    ];

    /// SEC 2, section 2.4.1: the order n of the group and the x coordinate of its generator G.
    const ORDER: &str = "FFFFFFFFFFFFFFFFFFFFFFFFFFFFFFFEBAAEDCE6AF48A03BBFD25E8CD0364141";
    const G_X: &str = "79BE667EF9DCBBAC55A06295CE870B07029BFCDB2DCE28D959F2815B16F81798";

    /// The NIP-19 example key, nips/19.md.
    const DOC_NSEC: &str = "nsec1vl029mgpspedva04g90vltkh6fvh240zqtv9k0t9af8935ke9laqsnlfe5";
    const DOC_NSEC_HEX: &str = "67dea2ed018072d675f5415ecfaed7d2597555e202d85b3d65ea4e58d2d92ffa";

    fn bytes(hex: &str) -> [u8; 32] {
        let mut out = [0; 32];
        hex::decode_to_slice(hex, &mut out).unwrap();
        out
    }

    /// 32 bytes, big-endian, of `n - k`.
    fn order_minus(k: u8) -> [u8; 32] {
        let mut out = bytes(ORDER);
        // The last byte of n is 0x41: no borrow for k up to 0x41.
        out[31] -= k;
        out
    }

    fn nostr_public_key(secret: [u8; 32]) -> [u8; 32] {
        Keys::new(NostrSecretKey::from_slice(&secret).unwrap())
            .public_key()
            .to_bytes()
    }

    #[test]
    fn vectors() {
        for (secret, public) in BIP340 {
            let key = SecretKey::from_bytes(bytes(secret)).unwrap();
            assert_eq!(key.public_key().0, bytes(public), "{public}");
        }
        // 1 is G; n - 1 is -G, with the same x.
        let mut one = [0; 32];
        one[31] = 1;
        assert_eq!(
            SecretKey::from_bytes(one).unwrap().public_key().0,
            bytes(G_X)
        );
        assert_eq!(
            SecretKey::from_bytes(order_minus(1))
                .unwrap()
                .public_key()
                .0,
            bytes(G_X)
        );
        // The NIP-19 example key, from its nsec1 form, against nostr.
        assert_eq!(
            nsec::decode(DOC_NSEC).unwrap().public_key().0,
            nostr_public_key(bytes(DOC_NSEC_HEX))
        );
    }

    #[test]
    fn refuses_zero_and_the_order_and_above() {
        let mut above = bytes(ORDER);
        above[31] += 1;
        for out in [[0; 32], bytes(ORDER), above, [0xff; 32]] {
            assert!(SecretKey::from_bytes(out).is_none());
            // The independent side refuses each as well.
            assert!(NostrSecretKey::from_slice(&out).is_err());
        }
        for k in [1, 2, 0x41] {
            let secret = order_minus(k);
            assert_eq!(
                SecretKey::from_bytes(secret).unwrap().public_key().0,
                nostr_public_key(secret)
            );
        }
    }

    /// `{:?}` and `{:#?}` of a key, alone or in an `Option` or a `Result`, show a fixed text: no byte of the key in
    /// any base, so an error or a log line that holds a key holds none of it.
    #[test]
    fn secret_never_shown() {
        let doc = nsec::decode(DOC_NSEC);
        let marker = SecretKey::from_bytes([0x5a; 32]);
        for shown in [
            format!("{doc:?}"),
            format!("{doc:#?}"),
            format!("{marker:?}"),
            format!("{marker:#?}"),
        ] {
            let fixed = shown
                .replace("SecretKey(..)", "")
                .replace(['\n', ' ', ','], "");
            assert!(
                matches!(fixed.as_str(), "Ok()" | "Some()"),
                "shown as {shown}"
            );
        }
        assert_eq!(
            format!("{:?}", SecretKey::from_bytes([0x5a; 32]).unwrap()),
            "SecretKey(..)"
        );
        // The reason of a refusal is a constant too.
        let refused: Result<SecretKey, Bad> = nsec::decode(&DOC_NSEC.replacen('v', "w", 1));
        assert_eq!(format!("{refused:?}"), "Err(Checksum)");
    }

    /// Race: threads that derive keys at once each get the answer of nostr; the derivation keeps no state that one
    /// thread could change under another.
    #[test]
    fn concurrent_derivations_agree() {
        let secrets: Vec<[u8; 32]> = (1u8..=64)
            .map(|i| {
                let mut s = [i; 32];
                s[0] = 0x11;
                s
            })
            .collect();
        let want: Vec<[u8; 32]> = secrets.iter().map(|s| nostr_public_key(*s)).collect();
        std::thread::scope(|scope| {
            let handles: Vec<_> = (0..8)
                .map(|_| {
                    scope.spawn(|| {
                        secrets
                            .iter()
                            .map(|s| SecretKey::from_bytes(*s).unwrap().public_key().0)
                            .collect::<Vec<_>>()
                    })
                })
                .collect();
            for h in handles {
                assert_eq!(h.join().unwrap(), want);
            }
        });
    }

    /// Random keys, small numbers and the numbers just under the order.
    fn secrets() -> impl Strategy<Value = [u8; 32]> {
        prop_oneof![
            any::<[u8; 32]>(),
            (1u16..=u16::MAX).prop_map(|v| {
                let mut s = [0; 32];
                s[30..].copy_from_slice(&v.to_be_bytes());
                s
            }),
            (1u8..=0x41).prop_map(order_minus),
        ]
    }

    proptest! {
        #![proptest_config(ProptestConfig::with_cases(512))]

        /// A random value of 32 bytes is under the order but for a chance of 2^-128.
        #[test]
        fn public_key_agrees_with_nostr(secret in secrets()) {
            let ours = SecretKey::from_bytes(secret).unwrap().public_key();
            prop_assert_eq!(ours.0, nostr_public_key(secret));
        }
    }

    /// A test key made here: SHA-256 of a label, below the order but for a chance of 2^-128.
    fn test_secret(label: &str) -> [u8; 32] {
        Sha256::digest(label.as_bytes()).into()
    }

    fn template(created_at: u64, kind: u16, tags: &[&[&str]], content: &str) -> Template {
        Template {
            created_at,
            kind: Kind(kind),
            tags: tags
                .iter()
                .map(|t| t.iter().map(|v| v.to_string()).collect())
                .collect(),
            content: content.to_string(),
        }
    }

    /// `admit` on the compact JSON of `event`, every kind stored: for an accepted copy, the check of its signature,
    /// once the event it read is found equal to `event`.
    fn admit_check(event: &Event, max_event_size: u32) -> Result<Check, Reject> {
        admit(
            &received(event.to_json()),
            &KindPolicy::all(Level::Full),
            max_event_size,
            |_| None,
        )
        .map(|a| {
            assert_eq!(a.event(), event);
            a.check()
        })
    }

    /// The `nostr` crate parses the compact JSON, computes the id again and checks the signature.
    fn nostr_verifies(event: &Event) -> bool {
        nostr::prelude::Event::from_json(event.to_json())
            .is_ok_and(|e| e.verify().is_ok() && *e.id.as_bytes() == event.id.0)
    }

    /// The id that the `nostr` crate computes from the fields of a template, with its own serializer.
    fn nostr_id(pubkey: PubKey, t: &Template) -> [u8; 32] {
        let tags = t
            .tags
            .iter()
            .map(|tag| nostr::prelude::Tag::parse(tag.clone()).unwrap())
            .collect();
        *nostr::prelude::EventId::compute(
            &nostr::prelude::PublicKey::from_byte_array(pubkey.0),
            &nostr::prelude::Timestamp::from_secs(t.created_at),
            &nostr::prelude::Kind::from_u16(t.kind.0),
            &nostr::prelude::Tags::from_list(tags),
            &t.content,
        )
        .as_bytes()
    }

    fn hex64(hex: &str) -> [u8; 64] {
        let mut out = [0; 64];
        hex::decode_to_slice(hex, &mut out).unwrap();
        out
    }

    /// Every row of the BIP-340 vectors. A row with a secret key gives its public key, and signs its message with its
    /// auxiliary bytes to the committed signature. A row with a 32-byte message, the size of an event id, gets its
    /// verdict from `verify::signature`. Rows 15 to 18 sign messages of 0, 1, 17 and 100 bytes: core checks no message
    /// but an event id, so their check is the signature equal to the committed one.
    #[test]
    fn bip340_vectors() {
        let text = include_str!("data/bip340-test-vectors.csv");
        let (mut signed, mut judged) = (Vec::new(), Vec::new());
        for line in text.lines().skip(1).filter(|l| !l.trim().is_empty()) {
            // index, secret key, public key, aux_rand, message, signature, verification result, comment
            let f: Vec<&str> = line.splitn(8, ',').collect();
            let (index, public, message, sig) =
                (f[0], bytes(f[2]), hex::decode(f[4]).unwrap(), hex64(f[5]));
            if !f[1].is_empty() {
                let signer = Signer::from_secret(bytes(f[1])).unwrap();
                assert_eq!(signer.public_key().0, public, "vector {index}");
                assert_eq!(
                    signer.signature(&message, bytes(f[3])),
                    sig,
                    "vector {index}"
                );
                signed.push(index);
            }
            if let Ok(id) = <[u8; 32]>::try_from(message.as_slice()) {
                let want = match f[6] {
                    "TRUE" => Ok(()),
                    "FALSE" => Err(Reject::BadSig),
                    other => panic!("vector {index}: result {other}"),
                };
                assert_eq!(
                    signature(&EventId(id), &PubKey(public), &sig),
                    want,
                    "vector {index}: {}",
                    f[7]
                );
                judged.push(index);
            }
        }
        assert_eq!(signed, ["0", "1", "2", "3", "15", "16", "17", "18"]);
        assert_eq!(judged, (0..15).map(|i| i.to_string()).collect::<Vec<_>>());
    }

    /// `{:?}` and `{:#?}` of a signer, alone, in an `Option`, in a `Result` and in a tuple, show `Signer(<npub>)`
    /// with the npub of the `nostr` crate, and no 4 bytes in a row of the secret: neither in hex of either case nor as
    /// 8 characters of its `nsec1…` form (of the `nostr` crate). A refused secret shows as `BadKey`, which holds no
    /// byte of it; 0, the order and above it are refused, 1 and n - 1 are keys (G and -G).
    #[test]
    fn secret_never_printed() {
        for i in 0..32 {
            let secret = test_secret(&format!("secret_never_printed {i}"));
            let npub = nostr::prelude::PublicKey::from_byte_array(nostr_public_key(secret))
                .to_bech32()
                .unwrap();
            let nsec = NostrSecretKey::from_slice(&secret)
                .unwrap()
                .to_bech32()
                .unwrap();
            let signer = Signer::from_secret(secret).unwrap();
            assert_eq!(format!("{signer:?}"), format!("Signer({npub})"));
            let some = Some(signer);
            let ok: Result<Signer, BadKey> = Signer::from_secret(secret);
            for shown in [
                format!("{some:?}"),
                format!("{some:#?}"),
                format!("{ok:?}"),
                format!("{ok:#?}"),
                format!("{:?}", ("identity_key", &ok)),
            ] {
                assert!(shown.contains(&npub), "{shown}");
                for w in secret.windows(4) {
                    let hex = hex::encode(w);
                    assert!(
                        !shown.contains(&hex) && !shown.contains(&hex.to_uppercase()),
                        "4 bytes of the secret in hex: {shown}"
                    );
                }
                let data = &nsec["nsec1".len()..];
                for k in 0..=data.len() - 8 {
                    assert!(
                        !shown.contains(&data[k..k + 8]),
                        "a piece of the nsec: {shown}"
                    );
                }
            }
        }
        let mut above = bytes(ORDER);
        above[31] += 1;
        for refused in [[0; 32], bytes(ORDER), above, [0xff; 32]] {
            let r = Signer::from_secret(refused);
            assert_eq!(format!("{r:?}"), "Err(BadKey)");
        }
        let mut one = [0; 32];
        one[31] = 1;
        for key in [one, order_minus(1)] {
            assert_eq!(Signer::from_secret(key).unwrap().public_key().0, bytes(G_X));
        }
    }

    /// A key read from its file becomes a signer of the same key: the `nsec1…` example of NIP-19, moved into a
    /// signer, signs the events of the signer of its 32 bytes, and the `nostr` crate checks them.
    #[test]
    fn signer_of_a_key_file() {
        let from_file = Signer::from(nsec::decode(DOC_NSEC).unwrap());
        let from_bytes = Signer::from_secret(bytes(DOC_NSEC_HEX)).unwrap();
        assert_eq!(
            from_file.public_key().0,
            nostr_public_key(bytes(DOC_NSEC_HEX))
        );
        let t = template(1_765_000_000, 1, &[], "from a key file");
        let event = from_file.sign(t.clone(), [1; 32]);
        assert_eq!(event, from_bytes.sign(t, [1; 32]));
        assert!(nostr_verifies(&event));
    }

    /// The edges of a template: no tags and no content, the smallest and the largest `created_at` and kind, empty
    /// tag values, and an event of exactly `max_event_size` canonical bytes, which `admit` accepts while one byte less
    /// of limit is `too_large`. An empty tag is NIP-01 too, but the `nostr` crate refuses to parse it: its id is
    /// checked against the preimage written here by hand.
    #[test]
    fn edge_templates() {
        let signer = Signer::from_secret(test_secret("edge_templates")).unwrap();
        let aux = [7; 32];
        for t in [
            template(0, 0, &[], ""),
            template(u64::MAX, 65_535, &[], ""),
            template(1_765_000_000, 1, &[&["t"], &["", ""]], ""),
        ] {
            let event = signer.sign(t.clone(), aux);
            assert_eq!(admit_check(&event, MAX_EVENT_SIZE), Ok(Check::Full));
            assert!(nostr_verifies(&event));
            assert_eq!(event.id.0, nostr_id(event.pubkey, &t));
        }

        let empty_tag = signer.sign(template(1_765_000_000, 1, &[&[]], "x"), aux);
        assert_eq!(admit_check(&empty_tag, MAX_EVENT_SIZE), Ok(Check::Full));
        let preimage = format!(
            "[0,\"{}\",1765000000,1,[[]],\"x\"]",
            hex::encode(signer.public_key().0)
        );
        assert_eq!(empty_tag.id.0, <[u8; 32]>::from(Sha256::digest(preimage)));

        let max = usize::try_from(MAX_EVENT_SIZE).unwrap();
        let probe = signer.sign(template(1_765_000_000, 30_023, &[], ""), aux);
        let fill = "a".repeat(max - probe.to_json().len());
        let largest = signer.sign(template(1_765_000_000, 30_023, &[], &fill), aux);
        assert_eq!(largest.to_json().len(), max);
        assert_eq!(admit_check(&largest, MAX_EVENT_SIZE), Ok(Check::Full));
        assert_eq!(
            admit_check(&largest, MAX_EVENT_SIZE - 1),
            Err(Reject::TooLarge(Kind(30_023)))
        );
        assert!(nostr_verifies(&largest));
    }

    /// Race: threads that sign with one shared signer at once each get the events of one thread alone, so a signature
    /// leaves no state behind that changes the next. The same template and auxiliary bytes give the same event; other
    /// auxiliary bytes give the same id and another signature, valid too.
    #[test]
    fn concurrent_signing_agrees() {
        let signer = Signer::from_secret(test_secret("concurrent_signing_agrees")).unwrap();
        let cases: Vec<(Template, [u8; 32])> = (0u8..32)
            .map(|i| {
                let t = template(1_765_000_000 + u64::from(i), 1, &[], &format!("race {i}"));
                (t, [i; 32])
            })
            .collect();
        let sign_all = || {
            cases
                .iter()
                .map(|(t, aux)| signer.sign(t.clone(), *aux))
                .collect::<Vec<_>>()
        };
        let want = sign_all();
        std::thread::scope(|scope| {
            let handles: Vec<_> = (0..8).map(|_| scope.spawn(sign_all)).collect();
            for h in handles {
                assert_eq!(h.join().unwrap(), want);
            }
        });
        assert!(want.iter().all(nostr_verifies));

        let other = signer.sign(cases[0].0.clone(), [0xa5; 32]);
        assert_eq!(other.id, want[0].id);
        assert_ne!(other.sig, want[0].sig);
        assert_eq!(admit_check(&other, MAX_EVENT_SIZE), Ok(Check::Full));
    }

    /// Text that serializers get wrong: a quote, a backslash, control characters, U+007F, U+2028 and U+2029, a BOM,
    /// an astral character, a decomposed accent, an escape written as text.
    const ATOMS: &[&str] = &[
        "\"", "\\", "/", "\u{0}", "\u{8}", "\t", "\n", "\u{c}", "\r", "\u{1f}", "\u{7f}",
        "\u{2028}", "\u{2029}", "\u{feff}", "😀", "e\u{301}", "\\u0041",
    ];

    /// Up to `max` pieces: an atom, or any character.
    fn text(max: usize) -> impl Strategy<Value = String> {
        prop::collection::vec(
            prop_oneof![
                prop::sample::select(ATOMS).prop_map(str::to_owned),
                any::<char>().prop_map(String::from),
            ],
            0..=max,
        )
        .prop_map(|pieces| pieces.concat())
    }

    /// A template: any `created_at` (0 and u64::MAX among them), any kind, up to 4 tags of 1 to 4 values (the `nostr`
    /// crate refuses an empty tag; `edge_templates` signs one) and a content of up to 64 pieces.
    fn templates() -> impl Strategy<Value = Template> {
        (
            prop_oneof![
                Just(0),
                Just(u64::MAX),
                any::<u64>(),
                1_600_000_000u64..1_900_000_000
            ],
            any::<u16>(),
            prop::collection::vec(prop::collection::vec(text(8), 1..=4), 0..=4),
            text(64),
        )
            .prop_map(|(created_at, kind, tags, content)| Template {
                created_at,
                kind: Kind(kind),
                tags,
                content,
            })
    }

    proptest! {
        #![proptest_config(ProptestConfig::with_cases(256))]

        /// `admit` accepts each signed event with the full check; one flipped bit of `sig` is `bad_sig`, one flipped
        /// bit of a character of the content is `bad_id`. A random secret is a key but for a chance of 2^-128.
        #[test]
        fn admit_accepts_signed(
            secret in any::<[u8; 32]>(),
            aux in any::<[u8; 32]>(),
            t in templates(),
            sig_bit in 0usize..512,
            at in any::<prop::sample::Index>(),
            bit in 0u32..7,
        ) {
            let event = Signer::from_secret(secret).unwrap().sign(t, aux);
            prop_assert_eq!(admit_check(&event, MAX_EVENT_SIZE), Ok(Check::Full));

            let mut bad = event.clone();
            bad.sig[sig_bit / 8] ^= 1 << (sig_bit % 8);
            prop_assert_eq!(admit_check(&bad, MAX_EVENT_SIZE), Err(Reject::BadSig));

            let mut chars: Vec<char> = event.content.chars().collect();
            if !chars.is_empty() {
                let i = at.index(chars.len());
                // Bits 0 to 6 stay inside one block of 128 code points, which holds no surrogate and no number over
                // U+10FFFF unless all of it does: the result is a character again.
                chars[i] = char::from_u32(u32::from(chars[i]) ^ (1 << bit)).unwrap();
                let mut bad = event.clone();
                bad.content = chars.into_iter().collect();
                prop_assert_eq!(admit_check(&bad, MAX_EVENT_SIZE), Err(Reject::BadId));
            }
        }

        /// The `nostr` crate computes the id of each template as `sign` does, and verifies each signed event.
        #[test]
        fn agrees_with_nostr_crate(
            secret in any::<[u8; 32]>(),
            aux in any::<[u8; 32]>(),
            t in templates(),
        ) {
            let signer = Signer::from_secret(secret).unwrap();
            let want = nostr_id(signer.public_key(), &t);
            let event = signer.sign(t, aux);
            prop_assert_eq!(event.id.0, want);
            prop_assert!(nostr_verifies(&event));
        }
    }
}
