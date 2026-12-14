//! Property: every event and author reference a person pastes decodes to one `Input`, or to one `Bad` reason
//! (docs/spec/api.md#conventions, docs/spec/cli.md#grammar, docs/spec/security.md#input-limits,
//! docs/spec/data.md#current-state).
//! Sources of truth: the examples of NIP-19 (copied below from nips/19.md), and the `nostr` crate (a dev-dependency
//! only), its own bech32 and TLV code. The bad inputs that `nostr` cannot write (a TLV of the wrong length, a kind
//! over 16 bits) are written by `raw_bech32` below, the reference code of BIP-173, which `raw_bech32_is_bip173`
//! checks against the NIP-19 examples.

// clippy.toml allows unwrap and panic in #[test] functions only; the helpers below are test code too.
#![allow(clippy::unwrap_used, clippy::panic)]

// In `mod nip19`, so that the names are `nip19::<name>`, the names of the issue.
mod nip19 {
    use bigbrotr_core::nip19::{Bad, Coordinate, Input, decode, encode};
    use bigbrotr_core::{EventId, Kind, PubKey};
    use nostr::nips::nip01::Coordinate as NostrCoordinate;
    use nostr::nips::nip19::{FromBech32, Nip19Coordinate, Nip19Event, Nip19Profile, ToBech32};
    use nostr::prelude::{EventId as NostrId, Kind as NostrKind, PublicKey, RelayUrl};
    use proptest::prelude::*;

    // The examples of NIP-19 (nips/19.md, "Examples" and "Bare keys and ids").
    const DOC_NPUB: &str = "npub10elfcs4fr0l0r8af98jlmgdh9c8tcxjvz9qkw038js35mp4dma8qzvjptg";
    const DOC_NPUB_HEX: &str = "7e7e9c42a91bfef19fa929e5fda1b72e0ebc1a4c1141673e2794234d86addf4e";
    const DOC_NSEC: &str = "nsec1vl029mgpspedva04g90vltkh6fvh240zqtv9k0t9af8935ke9laqsnlfe5";
    const DOC_NPROFILE: &str = "nprofile1qqsrhuxx8l9ex335q7he0f09aej04zpazpl0ne2cgukyawd24mayt8gpp4mhxue69uhhytnc9e3k7mgpz4mhxue69uhkg6nzv9ejuumpv34kytnrdaksjlyr9p";
    const DOC_NPROFILE_HEX: &str =
        "3bf0c63fcb93463407af97a5e5ee64fa883d107ef9e558472c4eb9aaaefa459d";
    const DOC_NPROFILE_RELAYS: [&str; 2] = ["wss://r.x.com", "wss://djbas.sadkb.com"];
    const DOC_NPUB_2: &str = "npub180cvv07tjdrrgpa0j7j7tmnyl2yr6yr7l8j4s3evf6u64th6gkwsyjh6w6";

    const ID_HEX: &str = "5d1e40aaf2b7ac5c1d8a2e37a4c3f6c2b0e9d8a4f5c6b7d8e9f0a1b2c3d4a77c";

    fn bytes(hex: &str) -> [u8; 32] {
        let mut out = [0; 32];
        hex::decode_to_slice(hex, &mut out).unwrap();
        out
    }

    fn tlv(t: u8, value: &[u8]) -> Vec<u8> {
        let mut out = vec![t, u8::try_from(value.len()).unwrap()];
        out.extend_from_slice(value);
        out
    }

    /// BIP-173 encoding, as its reference code: the payload in 5-bit groups, the last one padded, then the
    /// checksum.
    fn raw_bech32(hrp: &str, payload: &[u8]) -> String {
        let mut groups = Vec::new();
        let (mut acc, mut bits) = (0u32, 0u32);
        for b in payload {
            acc = ((acc << 8) | u32::from(*b)) & 0xfff;
            bits += 8;
            while bits >= 5 {
                bits -= 5;
                groups.push((acc >> bits) & 31);
            }
        }
        if bits > 0 {
            groups.push((acc << (5 - bits)) & 31);
        }
        with_checksum(hrp, groups)
    }

    /// The string of 5-bit groups with the BIP-173 checksum.
    fn with_checksum(hrp: &str, mut groups: Vec<u32>) -> String {
        const CHARSET: &[u8] = b"qpzry9x8gf2tvdw0s3jn54khce6mua7l";
        const GENERATOR: [u32; 5] = [
            0x3b6a_57b2,
            0x2650_8e6d,
            0x1ea1_19fa,
            0x3d42_33dd,
            0x2a14_62b3,
        ];
        let mut values: Vec<u32> = hrp.bytes().map(|c| u32::from(c) >> 5).collect();
        values.push(0);
        values.extend(hrp.bytes().map(|c| u32::from(c) & 31));
        values.extend(&groups);
        values.extend([0; 6]);
        let mut chk = 1u32;
        for v in values {
            let b = chk >> 25;
            chk = ((chk & 0x01ff_ffff) << 5) ^ v;
            for (i, g) in GENERATOR.iter().enumerate() {
                if (b >> i) & 1 == 1 {
                    chk ^= g;
                }
            }
        }
        let check = chk ^ 1;
        groups.extend((0..6).map(|i| (check >> (5 * (5 - i))) & 31));
        let data: String = groups
            .iter()
            .map(|g| char::from(CHARSET[usize::try_from(*g).unwrap()]))
            .collect();
        format!("{hrp}1{data}")
    }

    #[test]
    fn raw_bech32_is_bip173() {
        assert_eq!(raw_bech32("npub", &bytes(DOC_NPUB_HEX)), DOC_NPUB);
        let mut payload = tlv(0, &bytes(DOC_NPROFILE_HEX));
        for relay in DOC_NPROFILE_RELAYS {
            payload.extend(tlv(1, relay.as_bytes()));
        }
        assert_eq!(raw_bech32("nprofile", &payload), DOC_NPROFILE);
    }

    #[test]
    fn vectors() {
        // The examples of NIP-19; the relay hints are read and dropped.
        assert_eq!(
            decode(DOC_NPUB),
            Ok(Input::Author(PubKey(bytes(DOC_NPUB_HEX))))
        );
        assert_eq!(
            decode(DOC_NPUB_2),
            Ok(Input::Author(PubKey(bytes(DOC_NPROFILE_HEX))))
        );
        assert_eq!(
            decode(DOC_NPROFILE),
            Ok(Input::Author(PubKey(bytes(DOC_NPROFILE_HEX))))
        );
        assert_eq!(decode(DOC_NSEC), Err(Bad::SecretKey));

        // One input per form. BIP-173 lets a whole string be upper case.
        let id = EventId(bytes(ID_HEX));
        let author = PubKey(bytes(DOC_NPROFILE_HEX));
        let note = raw_bech32("note", &id.0);
        assert_eq!(decode(ID_HEX), Ok(Input::Hex(id)));
        assert_eq!(decode(&note), Ok(Input::Event(id)));
        assert_eq!(decode(&note.to_uppercase()), Ok(Input::Event(id)));
        assert_eq!(decode(DOC_NPUB_2), Ok(Input::Author(author)));

        // nevent with every hint and an unknown TLV type 9, which NIP-19 says to skip.
        let mut nevent = tlv(1, b"wss://relay.example.com");
        nevent.extend(tlv(0, &id.0));
        nevent.extend(tlv(2, &author.0));
        nevent.extend(tlv(3, &1u32.to_be_bytes()));
        nevent.extend(tlv(9, b"unknown"));
        assert_eq!(decode(&raw_bech32("nevent", &nevent)), Ok(Input::Event(id)));

        let naddr = |kind: u32, d: &str| {
            let mut p = tlv(0, d.as_bytes());
            p.extend(tlv(1, b"wss://relay.example.com"));
            p.extend(tlv(2, &author.0));
            p.extend(tlv(3, &kind.to_be_bytes()));
            raw_bech32("naddr", &p)
        };
        let address = |kind: u16, d: &str| {
            Ok(Input::Address(Coordinate {
                kind: Kind(kind),
                pubkey: author,
                d: d.to_string(),
            }))
        };
        assert_eq!(
            decode(&naddr(30023, "my-article")),
            address(30023, "my-article")
        );
        assert_eq!(decode(&naddr(10002, "")), address(10002, ""));
        assert_eq!(decode(&naddr(0, "")), address(0, ""));

        // kind:pubkey:d splits at the first two colons; a replaceable kind ends with an empty d.
        assert_eq!(
            decode(&format!("30023:{DOC_NPROFILE_HEX}:a:b")),
            address(30023, "a:b")
        );
        assert_eq!(
            decode(&format!("30023:{DOC_NPROFILE_HEX}:")),
            address(30023, "")
        );
        assert_eq!(decode(&format!("3:{DOC_NPROFILE_HEX}:")), address(3, ""));
        assert_eq!(
            decode(&format!("39999:{DOC_NPROFILE_HEX}::")),
            address(39999, ":")
        );

        // encode gives each canonical input back.
        let coordinate = format!("30023:{DOC_NPROFILE_HEX}:a:b");
        for canonical in [
            ID_HEX,
            note.as_str(),
            DOC_NPUB,
            DOC_NPUB_2,
            coordinate.as_str(),
        ] {
            assert_eq!(encode(&decode(canonical).unwrap()), canonical);
        }
        // The other forms give their canonical form.
        assert_eq!(
            encode(&decode(&raw_bech32("nevent", &nevent)).unwrap()),
            note
        );
        assert_eq!(encode(&decode(DOC_NPROFILE).unwrap()), DOC_NPUB_2);
        assert_eq!(
            encode(&decode(&naddr(30023, "x")).unwrap()),
            format!("30023:{DOC_NPROFILE_HEX}:x")
        );
    }

    #[test]
    fn refuses_bad_input() {
        let note = raw_bech32("note", &bytes(ID_HEX));
        let author = bytes(DOC_NPROFILE_HEX);

        // A flipped checksum character; a character outside the alphabet ('b'); too short for a checksum.
        let last = note.chars().last().unwrap();
        let flipped = format!(
            "{}{}",
            &note[..note.len() - 1],
            if last == 'q' { 'p' } else { 'q' }
        );
        assert_eq!(decode(&flipped), Err(Bad::Checksum));
        assert_eq!(
            decode(&format!("{}b{}", &note[..10], &note[11..])),
            Err(Bad::Checksum)
        );
        assert_eq!(decode("note1qqqqq"), Err(Bad::Checksum));
        // A valid checksum over padding bits that are not zero: 32 bytes are 52 groups with 4 bits of padding.
        let mut groups: Vec<u32> = (0..52).map(|i| i % 32).collect();
        groups[51] = 0b10000;
        assert!(matches!(
            decode(&with_checksum("note", groups.clone())),
            Ok(Input::Event(_))
        ));
        groups[51] |= 1;
        assert_eq!(decode(&with_checksum("note", groups)), Err(Bad::Checksum));

        assert_eq!(decode(&DOC_NPUB.replacen('n', "N", 1)), Err(Bad::MixedCase));

        // A secret key in any case, before its checksum is read.
        assert_eq!(decode(DOC_NSEC), Err(Bad::SecretKey));
        assert_eq!(decode(&DOC_NSEC.to_uppercase()), Err(Bad::SecretKey));
        assert_eq!(decode("nsec1"), Err(Bad::SecretKey));

        // An unknown or deprecated prefix, a string with no form, the empty string.
        assert_eq!(
            decode(&raw_bech32("nrelay", b"wss://relay.example.com")),
            Err(Bad::Prefix)
        );
        assert_eq!(decode("hello"), Err(Bad::Prefix));
        assert_eq!(decode(""), Err(Bad::Prefix));

        // A 31-byte TLV 0; a truncated TLV; a repeated TLV 0; a missing author; a 31-byte note; a d that is not
        // UTF-8.
        let tlv0_31 = tlv(0, &author[..31]);
        assert_eq!(decode(&raw_bech32("nprofile", &tlv0_31)), Err(Bad::Tlv));
        assert_eq!(decode(&raw_bech32("nevent", &tlv0_31)), Err(Bad::Tlv));
        let mut truncated = tlv(0, &author);
        truncated.extend([1, 10, b'w']);
        assert_eq!(decode(&raw_bech32("nprofile", &truncated)), Err(Bad::Tlv));
        let mut twice = tlv(0, &author);
        twice.extend(tlv(0, &author));
        assert_eq!(decode(&raw_bech32("nprofile", &twice)), Err(Bad::Tlv));
        let mut no_author = tlv(0, b"d");
        no_author.extend(tlv(3, &30023u32.to_be_bytes()));
        assert_eq!(decode(&raw_bech32("naddr", &no_author)), Err(Bad::Tlv));
        assert_eq!(decode(&raw_bech32("note", &author[..31])), Err(Bad::Tlv));
        let naddr = |kind: u32, d: &[u8]| {
            let mut p = tlv(0, d);
            p.extend(tlv(2, &author));
            p.extend(tlv(3, &kind.to_be_bytes()));
            raw_bech32("naddr", &p)
        };
        assert_eq!(decode(&naddr(30023, &[0xff])), Err(Bad::Tlv));

        // Kind 65,536 in an naddr; kind 1 as a coordinate; a replaceable kind with a d; a kind with a leading zero,
        // a sign, no third field.
        assert_eq!(decode(&naddr(65_536, b"")), Err(Bad::Coordinate));
        assert_eq!(decode(&naddr(1, b"")), Err(Bad::Coordinate));
        assert_eq!(decode(&naddr(10002, b"x")), Err(Bad::Coordinate));
        for bad in [
            "1:{}:",
            "0:{}:x",
            "65536:{}:",
            "030023:{}:",
            "+30023:{}:",
            "30023:{}",
            ":{}:",
        ] {
            let input = bad.replace("{}", DOC_NPROFILE_HEX);
            assert_eq!(decode(&input), Err(Bad::Coordinate), "{input}");
        }

        // Upper-case hex, as an id and as the pubkey of a coordinate; 63 hex characters.
        assert_eq!(decode(&ID_HEX.to_uppercase()), Err(Bad::Hex));
        assert_eq!(
            decode(&format!("30023:{}:", DOC_NPROFILE_HEX.to_uppercase())),
            Err(Bad::Hex)
        );
        assert_eq!(decode(&ID_HEX[..63]), Err(Bad::Hex));

        // 1,024 bytes decode; 1,025 bytes do not (docs/spec/security.md#input-limits).
        let head = format!("30023:{DOC_NPROFILE_HEX}:");
        let at_limit = format!("{head}{}", "a".repeat(1024 - head.len()));
        assert!(matches!(decode(&at_limit), Ok(Input::Address(_))));
        assert_eq!(decode(&format!("{at_limit}a")), Err(Bad::TooLong));

        // The reason names of docs/spec: the input never appears.
        let names: Vec<String> = [
            Bad::TooLong,
            Bad::Checksum,
            Bad::MixedCase,
            Bad::Prefix,
            Bad::Tlv,
            Bad::Hex,
            Bad::Coordinate,
            Bad::SecretKey,
        ]
        .iter()
        .map(ToString::to_string)
        .collect();
        assert_eq!(
            names,
            [
                "too_long",
                "checksum",
                "mixed_case",
                "prefix",
                "tlv",
                "hex",
                "coordinate",
                "secret_key"
            ]
        );
    }

    /// A kind of a coordinate and its `d`: a replaceable kind has an empty `d`, an addressable kind any `d` that a
    /// TLV holds (255 bytes: at most 60 characters of 4 bytes), with colons.
    fn coordinate() -> impl Strategy<Value = (u16, String)> {
        let d = prop_oneof![".{0,60}", "[a-z:]{0,20}"];
        prop_oneof![
            prop_oneof![Just(0u16), Just(3u16), 10_000u16..20_000].prop_map(|k| (k, String::new())),
            (30_000u16..40_000, d),
        ]
    }

    fn relays() -> impl Strategy<Value = Vec<RelayUrl>> {
        proptest::collection::vec("wss://[a-z]{1,12}\\.example\\.com", 0..3)
            .prop_map(|urls| urls.iter().map(|u| RelayUrl::parse(u).unwrap()).collect())
    }

    proptest! {
        #![proptest_config(ProptestConfig::with_cases(256))]

        #[test]
        fn agrees_with_nostr_crate(
            id in any::<[u8; 32]>(),
            key in any::<[u8; 32]>(),
            (kind, d) in coordinate(),
            relays in relays(),
            hint_kind in any::<u16>(),
        ) {
            let nostr_id = NostrId::from_byte_array(id);
            let pk = PublicKey::from_byte_array(key);
            let nostr_coordinate = NostrCoordinate::new(NostrKind::from(kind), pk).identifier(d.clone());
            let ours = Coordinate { kind: Kind(kind), pubkey: PubKey(key), d: d.clone() };

            // nostr encodes, we decode.
            prop_assert_eq!(decode(&nostr_id.to_bech32().unwrap()), Ok(Input::Event(EventId(id))));
            let nevent = Nip19Event::new(nostr_id)
                .author(pk)
                .kind(NostrKind::from(hint_kind))
                .relays(relays.clone());
            prop_assert_eq!(decode(&nevent.to_bech32().unwrap()), Ok(Input::Event(EventId(id))));
            prop_assert_eq!(decode(&nostr_id.to_hex()), Ok(Input::Hex(EventId(id))));
            prop_assert_eq!(decode(&pk.to_bech32().unwrap()), Ok(Input::Author(PubKey(key))));
            let nprofile = Nip19Profile::new(pk, relays.clone());
            prop_assert_eq!(decode(&nprofile.to_bech32().unwrap()), Ok(Input::Author(PubKey(key))));
            let naddr = Nip19Coordinate::new(nostr_coordinate.clone(), relays);
            prop_assert_eq!(decode(&naddr.to_bech32().unwrap()), Ok(Input::Address(ours.clone())));
            prop_assert_eq!(decode(&nostr_coordinate.to_string()), Ok(Input::Address(ours.clone())));

            // We encode, nostr decodes.
            prop_assert_eq!(NostrId::from_bech32(&encode(&Input::Event(EventId(id)))).unwrap(), nostr_id);
            prop_assert_eq!(NostrId::from_hex(&encode(&Input::Hex(EventId(id)))).unwrap(), nostr_id);
            prop_assert_eq!(PublicKey::from_bech32(&encode(&Input::Author(PubKey(key)))).unwrap(), pk);
            let text = encode(&Input::Address(ours));
            prop_assert_eq!(NostrCoordinate::from_kpi_format(&text).unwrap(), nostr_coordinate);
        }
    }
}
