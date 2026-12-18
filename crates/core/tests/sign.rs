//! Property: the public key of a secret key is its x-only public key of BIP-340, the npub that `key show` prints, and
//! only the numbers from 1 to n - 1 are secret keys (docs/spec/security.md#secrets, docs/spec/cli.md#key). No byte of
//! a secret key reaches a `Debug` output.
//! Sources of truth: the test vectors of BIP-340 (bip-0340/test-vectors.csv, copied below), the generator G of
//! secp256k1 and its order n (SEC 2, section 2.4.1), and the `nostr` crate (a dev-dependency only), which derives the
//! key with its own secp256k1 build (0.30, not the 0.33 of core).

// clippy.toml allows unwrap and panic in #[test] functions only; the helpers below are test code too.
#![allow(clippy::unwrap_used, clippy::panic)]

// In `mod sign`, so that the names are `sign::<name>`.
mod sign {
    use bigbrotr_core::nip19::{Bad, nsec};
    use bigbrotr_core::sign::SecretKey;
    use nostr::prelude::{Keys, SecretKey as NostrSecretKey};
    use proptest::prelude::*;

    /// BIP-340 test vectors 0 to 3, the rows with a secret key: (secret key, public key).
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
}
