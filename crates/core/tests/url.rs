//! URL rules v1 and the address table. Sources of truth: the vector tables and the address table of
//! docs/spec/census.md (#url-rules, #dial-guard), read from the file where the spec states them, and the relay
//! URLs of the test corpus (tests/data/corpus-urls.txt).

// clippy.toml allows unwrap and panic in #[test] functions only; the helpers below are test code too.
#![allow(clippy::unwrap_used, clippy::panic)]

// The tests sit in `mod url` so that their names are `url::<name>`, the names of the issue and of the filter
// `cargo test -p bigbrotr-core url::`.
mod url {
    use std::collections::{BTreeSet, HashMap};
    use std::net::IpAddr;
    use std::path::Path;

    use bigbrotr_core::url::{
        BLOCKS, BY_IPV4, Block, HostError, Network, RelayUrl, Special, UrlError, blocked,
        canonical, reached, reference,
    };
    use proptest::prelude::*;

    fn ok(input: &str) -> RelayUrl {
        canonical(input).unwrap_or_else(|e| panic!("{input}: {e}"))
    }

    fn same(input: &str, want: &str) {
        let got = ok(input);
        assert_eq!(got.as_str(), want, "{input}");
        assert_eq!(got.to_string(), want, "{input}");
        assert_eq!(got.network(), Network::Clearnet);
        assert!(!got.secret_path());
    }

    fn special(input: &str) -> Block {
        match canonical(input) {
            Err(UrlError::Special(Special::Address(b))) => b,
            other => panic!("{input}: {other:?}"),
        }
    }

    // Property: a person can leave out `wss://`: a host with a dot, with any port, path and case, is the relay of that
    // `wss://` URL. A URL percent-encoded and the path form of the API are that relay too. A text with a scheme goes
    // through the rules as it is, and a word with no dot is no URL. Source of truth: docs/spec/cli.md#grammar, the URLs
    // written here.
    #[test]
    fn reference_forms() {
        for (input, want) in [
            ("nos.lol", "wss://nos.lol"),
            (" NOS.lol:443/ ", "wss://nos.lol"),
            (
                "nos.lol:8080/Inbox?next=https://x.example",
                "wss://nos.lol:8080/Inbox",
            ),
            ("ws://nos.lol", "ws://nos.lol"),
            ("wss%3A%2F%2Fnos.lol", "wss://nos.lol"),
            ("WS:%2f%2fnos.lol%2FInbox", "ws://nos.lol/Inbox"),
            ("wss/nos.lol", "wss://nos.lol"),
            ("wss/nos.lol/%2D/x", "wss://nos.lol/-/x"),
        ] {
            assert_eq!(reference(input).unwrap().as_str(), want, "{input}");
        }
        for (input, want) in [
            ("https://nos.lol", UrlError::Scheme),
            ("discovered", UrlError::Scheme),
            ("disk/a.b", UrlError::Scheme),
            ("wss/nos.lol/-/checks", UrlError::Scheme),
            ("https%3A%2F%2Fnos.lol", UrlError::Host(HostError::Name)),
            ("", UrlError::Scheme),
            ("user:pw@nos.lol", UrlError::Userinfo),
        ] {
            assert_eq!(reference(input), Err(want), "{input}");
        }
        assert!(matches!(reference("127.0.0.1"), Err(UrlError::Special(_))));
    }

    // The vector table of census.md#url-rules, one test per row.

    #[test]
    fn vector_r2_scheme_and_host_lower_case() {
        same("WSS://Relay.Example.COM", "wss://relay.example.com");
    }

    #[test]
    fn vector_r7_root_slash() {
        same("wss://relay.example.com/", "wss://relay.example.com");
    }

    #[test]
    fn vector_r6_default_wss_port() {
        same("wss://relay.example.com:443", "wss://relay.example.com");
    }

    #[test]
    fn vector_r3_ws_twin_keeps_its_scheme() {
        same("ws://relay.example.com:80/", "ws://relay.example.com");
        let ws = ok("ws://relay.example.com:80/");
        let wss = ok("wss://relay.example.com:443");
        assert_ne!(ws, wss);
        assert_eq!((ws.tls(), ws.port()), (false, 80));
        assert_eq!((wss.tls(), wss.port()), (true, 443));
    }

    #[test]
    fn vector_r6_port_443_stays_on_ws() {
        same("ws://relay.example.com:443", "ws://relay.example.com:443");
        assert_ne!(ok("ws://relay.example.com:443").host(), "");
    }

    #[test]
    fn vector_non_default_port_stays() {
        same(
            "wss://relay.example.com:7777",
            "wss://relay.example.com:7777",
        );
        assert_eq!(ok("wss://relay.example.com:7777").port(), 7777);
    }

    #[test]
    fn vector_r4_trailing_dot() {
        same("wss://relay.example.com.", "wss://relay.example.com");
    }

    #[test]
    fn vector_r8_query_and_fragment() {
        same(
            "wss://relay.example.com/?token=abc#top",
            "wss://relay.example.com",
        );
    }

    #[test]
    fn vector_r7_dot_segments_and_double_slashes() {
        same(
            "wss://relay.example.com//nostr/./v1/",
            "wss://relay.example.com/nostr/v1",
        );
        assert_eq!(
            ok("wss://relay.example.com//nostr/./v1/").path(),
            "/nostr/v1"
        );
    }

    #[test]
    fn vector_r7_dot_dot_segment() {
        same(
            "wss://relay.example.com/a/../b",
            "wss://relay.example.com/b",
        );
    }

    #[test]
    fn vector_r4_idn_to_punycode() {
        same("wss://bücher.example", "wss://xn--bcher-kva.example");
    }

    #[test]
    fn vector_r4_ipv6_compressed() {
        same("wss://[2a01:4f8:0:0::1]", "wss://[2a01:4f8::1]");
        let u = ok("wss://[2a01:4f8:0:0::1]");
        assert_eq!(u.host(), "[2a01:4f8::1]");
        assert_eq!(u.ip(), Some("2a01:4f8::1".parse::<IpAddr>().unwrap()));
    }

    #[test]
    fn vector_r10_documentation_ipv6() {
        let b = special("wss://[2001:0db8:0:0::1]:443");
        assert_eq!(
            (b.to_string().as_str(), b.what),
            ("2001:db8::/32", "documentation")
        );
    }

    #[test]
    fn vector_r9_onion_v3() {
        let input = "ws://oxtrdevav64z64yb7x6rjg4ntzqjhedm5b5zjqulugknhzr46ny2qbad.onion";
        let u = ok(input);
        assert_eq!(u.as_str(), input);
        assert_eq!(u.network(), Network::Tor);
        assert_eq!(u.network().as_str(), "tor");
    }

    #[test]
    fn vector_r9_short_onion() {
        assert_eq!(
            canonical("ws://abc.onion"),
            Err(UrlError::Overlay(Network::Tor))
        );
    }

    #[test]
    fn vector_r5_userinfo() {
        assert_eq!(
            canonical("wss://alice:secret@relay.example.com"),
            Err(UrlError::Userinfo)
        );
    }

    #[test]
    fn vector_r2_https() {
        assert_eq!(
            canonical("https://relay.example.com"),
            Err(UrlError::Scheme)
        );
    }

    #[test]
    fn vector_r10_private_ipv4() {
        let b = special("wss://192.168.1.20:4848");
        assert_eq!(
            (b.to_string().as_str(), b.what),
            ("192.168.0.0/16", "private")
        );
    }

    // Property: names that cost nothing more are of one domain, whatever the port and the path: those below one bought
    // name, those of an overlay network, and the addresses. Source of truth: docs/spec/census.md#kept-answers.
    #[test]
    fn names_that_cost_nothing_are_one_domain() {
        let onion = |c: &str| format!("ws://{}.onion", c.repeat(56));
        for (url, want) in [
            ("wss://example.com", "example.com"),
            ("wss://a.b.example.com:7777/x", "example.com"),
            ("wss://1.2.3.4", "address"),
            ("wss://[2606:4700::1111]/x", "address"),
            (&onion("a"), "tor"),
            (&onion("b"), "tor"),
        ] {
            assert_eq!(ok(url).domain(), want, "{url}");
        }
    }

    #[test]
    fn vector_r10_localhost() {
        assert_eq!(
            canonical("wss://localhost:7777"),
            Err(UrlError::Special(Special::Localhost))
        );
    }

    #[test]
    fn vector_r6_port_out_of_range() {
        assert_eq!(
            canonical("wss://relay.example.com:99999"),
            Err(UrlError::Port)
        );
    }

    #[test]
    fn vector_r11_hex_token_path() {
        let token = "4f1c8e".repeat(10) + "0a1b";
        let u = ok(&format!("wss://nwc.example.com/{token}"));
        assert_eq!(u.as_str(), format!("wss://nwc.example.com/{token}"));
        assert!(u.secret_path());
    }

    #[test]
    fn vector_r11_letters_and_digits_token_path() {
        let u = ok("wss://nwc.example.com/k7v2q9m4x1z8c3b6n0p5r2t7w9y3ad");
        assert_eq!(
            u.as_str(),
            "wss://nwc.example.com/k7v2q9m4x1z8c3b6n0p5r2t7w9y3ad"
        );
        assert!(u.secret_path());
    }

    #[test]
    fn vector_r11_uuid_path() {
        let u = ok("wss://relay.example.com/3f2a9c1e-7b4d-4e8a-9c0f-1d2e3f4a5b6c");
        assert_eq!(
            u.as_str(),
            "wss://relay.example.com/3f2a9c1e-7b4d-4e8a-9c0f-1d2e3f4a5b6c"
        );
        assert!(u.secret_path());
    }

    #[test]
    fn vector_r11_key_joined_to_a_name() {
        let segment = format!("npub1{}x4:myroom", "7k3v9q2m".repeat(7));
        let u = ok(&format!("wss://groups.example.com/{segment}"));
        assert_eq!(u.as_str(), format!("wss://groups.example.com/{segment}"));
        assert!(u.secret_path());
    }

    /// What the text of a rejection must hold.
    enum Want {
        /// The whole text, where the spec states it.
        Whole(&'static str),
        /// The text starts with the words of the "rejected:" column.
        Starts(&'static str),
        /// Each of these words of the rule's statement.
        Words(&'static [&'static str]),
    }

    // Property: a rejection prints the reason of its rule, and no two rules print one text, so no reason is empty
    // and `relay normalize` tells each cause apart.
    // Source of truth: census.md#url-rules: the "rejected:" column of the vector table (its R10 row gives the words
    // "address" and "documentation"), the whole text of the `relay normalize` example (onion), the statements of R1
    // (2,048 characters), R4 (host, IPv6) and R9 (52 characters, `.b32`, Lokinet); census.md#dial-guard: rule 7
    // (IPv6 zone id, IPv4 address).
    #[test]
    fn rejection_texts() {
        let long = format!("wss://relay.example.com/{}", "a".repeat(2048));
        let i2p = format!("ws://{}.i2p", "a".repeat(52));
        let loki = format!("ws://{}.loki", "l".repeat(52));
        let cases = [
            (
                "https://relay.example.com",
                Want::Starts("scheme not allowed"),
            ),
            (
                "wss://alice:secret@relay.example.com",
                Want::Whole("userinfo"),
            ),
            (
                "wss://relay.example.com:99999",
                Want::Whole("port out of range"),
            ),
            ("wss://localhost:7777", Want::Whole("local")),
            ("wss://192.168.1.20:4848", Want::Starts("private address")),
            (
                "ws://abc.onion",
                Want::Whole("onion name must be 56 base32 characters (v3)"),
            ),
            (
                "wss://[2001:0db8:0:0::1]:443",
                Want::Words(&["documentation", "address"]),
            ),
            (&long, Want::Words(&["2048"])),
            (&i2p, Want::Words(&["i2p", "52", "b32"])),
            (&loki, Want::Words(&["loki", "52"])),
            ("wss://a..b", Want::Words(&["host"])),
            ("wss://[fe80::1%25eth0]", Want::Words(&["IPv6", "zone id"])),
            ("wss://[::1", Want::Words(&["IPv6"])),
            ("wss://1.2.3.256", Want::Words(&["IPv4"])),
            ("wss://a b", Want::Words(&["host"])),
        ];
        let mut texts = BTreeSet::new();
        for (input, want) in &cases {
            let text =
                canonical(input).map_or_else(|e| e.to_string(), |u| panic!("{input}: kept as {u}"));
            match want {
                Want::Whole(w) => assert_eq!(text, *w, "{input}"),
                Want::Starts(w) => assert!(text.starts_with(w), "{input}: {text}"),
                Want::Words(ws) => assert!(ws.iter().all(|w| text.contains(w)), "{input}: {text}"),
            }
            assert!(texts.insert(text), "{input}: the text of another rule");
        }
    }

    // Paths the vector table does not reach.

    #[test]
    fn r1_spaces_and_length() {
        same("  wss://relay.example.com \n", "wss://relay.example.com");
        let head = "wss://relay.example.com/";
        let at_limit = format!("{head}{}", "a".repeat(2048 - head.len()));
        assert_eq!(ok(&at_limit).as_str().len(), 2048);
        assert_eq!(canonical(&format!("{at_limit}a")), Err(UrlError::TooLong));
        // Under the limit as given, over it once percent-encoded: rejected, so every output passes R1 again.
        let wide = format!("{head}{}", "é".repeat(1000));
        assert_eq!(canonical(&wide), Err(UrlError::TooLong));
    }

    #[test]
    fn r4_r7_host_and_path_forms() {
        same("wss://Relay%2EExample.com", "wss://relay.example.com");
        same(
            "wss://relay.example.com\\a\\b",
            "wss://relay.example.com/a/b",
        );
        same(
            "wss://relay.example.com/%2E%2e/a/%2e",
            "wss://relay.example.com/a",
        );
        same(
            "wss://relay.example.com/a b/ä",
            "wss://relay.example.com/a%20b/%C3%A4",
        );
        same("wss://relay.example.com:", "wss://relay.example.com");
        same("wss://relay.example.com:0443", "wss://relay.example.com");
        assert_eq!(canonical("wss://"), Err(UrlError::Host(HostError::Empty)));
        assert_eq!(
            canonical("wss://a..b"),
            Err(UrlError::Host(HostError::Empty))
        );
        assert_eq!(canonical("wss://a b"), Err(UrlError::Host(HostError::Name)));
        assert_eq!(
            canonical("wss://[::1"),
            Err(UrlError::Host(HostError::Ipv6))
        );
        assert_eq!(
            canonical("wss://[::1]x"),
            Err(UrlError::Host(HostError::Ipv6))
        );
        assert_eq!(
            canonical("wss://1.2.3.256"),
            Err(UrlError::Host(HostError::Ipv4))
        );
        // A part over 255 before the last is a failure of the WHATWG IPv4 parser, whatever the last part.
        assert_eq!(
            canonical("wss://1.256.1.1"),
            Err(UrlError::Host(HostError::Ipv4))
        );
        assert_eq!(
            canonical("wss://example.08"),
            Err(UrlError::Host(HostError::Ipv4))
        );
        assert_eq!(canonical("wss://h:0"), Err(UrlError::Port));
        assert_eq!(canonical("wss://h:44x"), Err(UrlError::Port));
        assert_eq!(canonical("relay.example.com"), Err(UrlError::Scheme));
        assert_eq!(
            canonical("wss://relay.example.com/a@b").map(|u| u.path().to_owned()),
            Ok("/a@b".to_owned())
        );
        // A public address in a host form is kept, in dotted form.
        same("wss://0x5d.184.215.14", "wss://93.184.215.14");
        same(
            "wss://[::ffff:93.184.215.14]:7777",
            "wss://[::ffff:93.184.215.14]:7777",
        );
    }

    #[test]
    fn r9_overlay_names() {
        // R9: the network value is the NIP-66 `n` value, in its name and in its text.
        for (n, value) in [
            (Network::Clearnet, "clearnet"),
            (Network::Tor, "tor"),
            (Network::I2p, "i2p"),
            (Network::Loki, "loki"),
        ] {
            assert_eq!((n.as_str(), n.to_string().as_str()), (value, value));
        }
        let b32 = "a".repeat(52);
        assert_eq!(ok(&format!("ws://{b32}.b32.i2p")).network(), Network::I2p);
        assert_eq!(
            canonical(&format!("ws://{b32}.i2p")),
            Err(UrlError::Overlay(Network::I2p))
        );
        assert_eq!(
            canonical("ws://abc.b32.i2p"),
            Err(UrlError::Overlay(Network::I2p))
        );
        let loki = "y".repeat(52);
        assert_eq!(ok(&format!("ws://{loki}.loki")).network(), Network::Loki);
        assert_eq!(
            canonical(&format!("ws://{}.loki", "l".repeat(52))),
            Err(UrlError::Overlay(Network::Loki))
        );
        let onion = "oxtrdevav64z64yb7x6rjg4ntzqjhedm5b5zjqulugknhzr46ny2qbad";
        assert_eq!(
            ok(&format!("ws://relay.{onion}.onion")).network(),
            Network::Tor
        );
        assert_eq!(
            canonical(&format!("ws://{onion}1.onion")),
            Err(UrlError::Overlay(Network::Tor))
        );
    }

    #[test]
    fn r11_secret_segments() {
        let secret = |path: &str| ok(&format!("wss://h.example/{path}")).secret_path();
        assert!(secret(&"f".repeat(32)));
        assert!(!secret(&"f".repeat(31)));
        assert!(secret(&format!("x/{}", "aZ9_-".repeat(8))));
        assert!(!secret(&"aZ9_-".repeat(8)[1..]));
        // The first two forms are runs inside a segment; a dash joins hex characters, two dashes end the run.
        assert!(secret(&format!("{}.", "z".repeat(40))));
        assert!(secret(&format!("name:{}", "f".repeat(32))));
        assert!(!secret(&format!("{}.{}", "z".repeat(39), "z".repeat(39))));
        assert!(secret("ffffffff-ffff-ffff-ffff-ffffffffffff"));
        assert!(!secret("ffffffff-ffff-ffff-ffff-fffffffffff"));
        assert!(!secret(&format!("{}--{}", "f".repeat(16), "f".repeat(16))));
        assert!(!secret(&format!("{}.-{}", "f".repeat(16), "f".repeat(16))));
        // The third form: 20 or more letters and digits, at least one of each.
        assert!(secret(&format!("{}9", "a".repeat(19))));
        assert!(secret(&format!("Z{}", "1".repeat(19))));
        assert!(!secret(&format!("{}9", "a".repeat(18))));
        assert!(!secret(&"z".repeat(39)));
        assert!(!secret(&"1".repeat(31)));
        assert!(!secret(&format!("{}-9", "a".repeat(20))));
    }

    // The address table of census.md#dial-guard.

    /// One host per block of the address table, with the block it must fall in: written from the table by hand.
    const BLOCKED_HOSTS: &[(&str, &str)] = &[
        ("0.1.2.3", "0.0.0.0/8"),
        ("10.1.2.3", "10.0.0.0/8"),
        ("100.64.1.1", "100.64.0.0/10"),
        ("127.0.0.1", "127.0.0.0/8"),
        ("169.254.169.254", "169.254.0.0/16"),
        ("172.31.255.255", "172.16.0.0/12"),
        ("192.0.0.8", "192.0.0.0/24"),
        ("192.0.2.1", "192.0.2.0/24"),
        ("192.88.99.1", "192.88.99.0/24"),
        ("192.168.1.20", "192.168.0.0/16"),
        ("198.19.0.1", "198.18.0.0/15"),
        ("198.51.100.7", "198.51.100.0/24"),
        ("203.0.113.45", "203.0.113.0/24"),
        ("239.255.255.250", "224.0.0.0/4"),
        ("240.0.0.1", "240.0.0.0/4"),
        ("255.255.255.255", "255.255.255.255/32"),
        ("[::]", "::/128"),
        ("[::1]", "::1/128"),
        ("[100::1]", "100::/64"),
        ("[2001:1ff::1]", "2001::/23"),
        ("[2001:db8::1]", "2001:db8::/32"),
        ("[2002:c0a8:101::1]", "2002::/16"),
        ("[3fff::1]", "3fff::/20"),
        ("[fd12::1]", "fc00::/7"),
        ("[fe80::1]", "fe80::/10"),
        ("[fec0::1]", "fec0::/10"),
        ("[ff02::1]", "ff00::/8"),
        // By the IPv4 part: mapped and NAT64.
        ("[::ffff:192.168.1.1]", "192.168.0.0/16"),
        ("[64:ff9b::a00:1]", "10.0.0.0/8"),
        // The host forms of step 7: each is 127.0.0.1.
        ("2130706433", "127.0.0.0/8"),
        ("0x7f.0.0.1", "127.0.0.0/8"),
        ("0177.0.0.1", "127.0.0.0/8"),
        ("127.1", "127.0.0.0/8"),
        ("127.0.0.1.", "127.0.0.0/8"),
        ("%31%32%37.0.0.1", "127.0.0.0/8"),
        ("１２７.０.０.１", "127.0.0.0/8"),
    ];

    #[test]
    fn rejects_every_blocked_block() {
        for (host, block) in BLOCKED_HOSTS {
            assert_eq!(
                special(&format!("wss://{host}")).to_string(),
                *block,
                "{host}"
            );
        }
        let blocks: BTreeSet<_> = BLOCKED_HOSTS.iter().map(|(_, b)| *b).collect();
        let table: BTreeSet<_> = BLOCKS.iter().map(Block::to_string).collect();
        assert!(
            table.iter().all(|b| blocks.contains(b.as_str())),
            "a block with no host"
        );
        assert_eq!(
            canonical("wss://[fe80::1%25eth0]"),
            Err(UrlError::Host(HostError::ZoneId))
        );
    }

    #[test]
    fn allows_the_edges_of_blocks() {
        for host in [
            "93.184.215.14",
            "9.255.255.255",
            "11.0.0.0",
            "100.63.255.255",
            "100.128.0.0",
            "172.15.255.255",
            "172.32.0.0",
            "198.17.255.255",
            "198.20.0.0",
            "223.255.255.255",
            "[2a01:4f8::1]",
            "[2001:200::1]",
            "[2003::1]",
            "[::2]",
            "[::ffff:93.184.215.14]",
            "[64:ff9b::5db8:d70e]",
        ] {
            let u = ok(&format!("wss://{host}"));
            assert_eq!(blocked(u.ip().unwrap()), None, "{host}");
        }
    }

    /// `reached` gives the IPv4 address in the last 32 bits of an IPv4-mapped or NAT64 address, and every other
    /// address as it is: the address that the budgets of a host count (docs/spec/collect.md#limits). Source of
    /// truth: the two prefixes of RFC 4291 and RFC 6052, written here by hand.
    #[test]
    fn reached_is_the_embedded_ipv4() {
        let ip = |s: &str| s.parse::<IpAddr>().unwrap();
        for (given, want) in [
            ("::ffff:93.184.215.14", "93.184.215.14"),
            ("64:ff9b::5db8:d70e", "93.184.215.14"),
            ("::ffff:10.0.0.1", "10.0.0.1"),
            ("93.184.215.14", "93.184.215.14"),
            ("2a01:4f8::1", "2a01:4f8::1"),
            // One bit beside each prefix: no IPv4 address inside.
            ("::fffe:93.184.215.14", "::fffe:5db8:d70e"),
            ("64:ff9b:1::5db8:d70e", "64:ff9b:1::5db8:d70e"),
            ("::93.184.215.14", "::5db8:d70e"),
        ] {
            assert_eq!(reached(ip(given)), ip(want), "{given}");
        }
    }

    fn workspace_file(rel: &str) -> String {
        let path = Path::new(env!("CARGO_MANIFEST_DIR")).join(rel);
        std::fs::read_to_string(&path).unwrap_or_else(|e| panic!("{}: {e}", path.display()))
    }

    type Prefixes = BTreeSet<(IpAddr, u8)>;

    /// The blocks and the by-IPv4 prefixes that the address table of the spec text states.
    fn spec_table(spec: &str) -> (Prefixes, Prefixes) {
        let rows = spec
            .lines()
            .skip_while(|l| !l.starts_with("Address table (blocked):"))
            .skip(1)
            .skip_while(|l| l.trim().is_empty())
            .take_while(|l| l.starts_with('|'))
            .skip(2); // the header and the separator
        let (mut blocks, mut by_ipv4) = (BTreeSet::new(), BTreeSet::new());
        for row in rows {
            for cell in row.split('|') {
                for part in cell.split(';') {
                    let set = if part.contains("by their IPv4 part") {
                        &mut by_ipv4
                    } else {
                        &mut blocks
                    };
                    // "(6to4, all of it)" is a note, not a block.
                    let text: String = part
                        .split('(')
                        .enumerate()
                        .map(|(i, s)| {
                            if i == 0 {
                                s
                            } else {
                                s.split_once(')').map_or("", |x| x.1)
                            }
                        })
                        .collect();
                    for token in text.split([',', ' ']).filter(|t| t.contains('/')) {
                        let (net, len) = token.split_once('/').unwrap();
                        let net: IpAddr = net.parse().unwrap_or_else(|e| panic!("{token}: {e}"));
                        set.insert((net, len.parse().unwrap_or_else(|e| panic!("{token}: {e}"))));
                    }
                }
            }
        }
        (blocks, by_ipv4)
    }

    /// Every difference between the address table of the spec text and `url::blocked`.
    fn table_findings(spec: &str) -> Vec<String> {
        let (blocks, by_ipv4) = spec_table(spec);
        let mut found = Vec::new();
        let code: BTreeSet<_> = BLOCKS.iter().map(|b| (b.net, b.len)).collect();
        let code_by_ipv4: BTreeSet<_> = BY_IPV4.iter().map(|b| (b.net, b.len)).collect();
        for (net, len) in blocks.symmetric_difference(&code) {
            found.push(format!("{net}/{len}: in one of the spec and BLOCKS only"));
        }
        for (net, len) in by_ipv4.symmetric_difference(&code_by_ipv4) {
            found.push(format!("{net}/{len}: in one of the spec and BY_IPV4 only"));
        }
        // What blocked() answers, not only what the constants hold.
        for &(net, len) in &blocks {
            if blocked(net).map(|b| (b.net, b.len)) != Some((net, len)) {
                found.push(format!("{net}/{len}: blocked() gives {:?}", blocked(net)));
            }
        }
        for &(net, _) in &by_ipv4 {
            let IpAddr::V6(prefix) = net else {
                found.push(format!("{net}: not IPv6"));
                continue;
            };
            let with = |v4: [u8; 4]| {
                let mut o = prefix.octets();
                o[12..].copy_from_slice(&v4);
                IpAddr::from(o)
            };
            if blocked(with([10, 0, 0, 1]))
                .map(|b| b.to_string())
                .as_deref()
                != Some("10.0.0.0/8")
            {
                found.push(format!(
                    "{net}: 10.0.0.1 inside is not blocked as 10.0.0.0/8"
                ));
            }
            if blocked(with([93, 184, 215, 14])).is_some() {
                found.push(format!("{net}: 93.184.215.14 inside is blocked"));
            }
        }
        if blocks.is_empty() {
            found.push("no address table in the spec text".to_owned());
        }
        found
    }

    #[test]
    fn address_table_matches_spec() {
        let spec = workspace_file("../../docs/spec/census.md");
        assert_eq!(table_findings(&spec), Vec::<String>::new());
        // The parser sees a planted extra row, so a block added to the spec and not to the code fails.
        let planted = spec.replacen(
            "| 0.0.0.0/8, ",
            "| 1.0.0.0/24 | 4000::/16 |\n| 0.0.0.0/8, ",
            1,
        );
        assert_ne!(planted, spec);
        let found = table_findings(&planted);
        assert!(
            found.iter().any(|f| f.starts_with("1.0.0.0/24")),
            "{found:?}"
        );
        assert!(
            found.iter().any(|f| f.starts_with("4000::/16")),
            "{found:?}"
        );
    }

    #[test]
    fn corpus_has_no_collision() {
        let text = workspace_file("tests/data/corpus-urls.txt");
        let urls: Vec<&str> = text.lines().filter(|l| !l.starts_with('#')).collect();
        assert_eq!(urls.len(), 19_286);
        let mut seen: HashMap<String, &str> = HashMap::new();
        let mut collisions = Vec::new();
        for url in &urls {
            let Ok(u) = canonical(url) else { continue };
            if let Some(first) = seen.insert(u.as_str().to_owned(), url) {
                collisions.push(format!("{first} and {url} -> {u}"));
            }
        }
        assert_eq!(collisions, Vec::<String>::new());
        // The corpus is canonical already, but for the case of a path: a rejection here is a rule defect.
        let rejected: Vec<_> = urls
            .iter()
            .filter_map(|u| canonical(u).err().map(|e| format!("{u}: {e}")))
            .collect();
        assert_eq!(rejected, Vec::<String>::new());
    }

    /// The fixture is public: each segment that R11 marks secret must be the SHA-256 hex of the token, never the
    /// token. A change of R11 that catches more fails here until the fixture is made again with the same predicate.
    #[test]
    fn corpus_holds_no_clear_secret() {
        let text = workspace_file("tests/data/corpus-urls.txt");
        let sha256_hex =
            |s: &str| s.len() == 64 && s.bytes().all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f'));
        let clear: Vec<usize> = text
            .lines()
            .enumerate()
            .filter(|(_, l)| !l.starts_with('#'))
            .filter(|(_, l)| {
                let u = ok(l);
                u.secret_path()
                    && u.path().split('/').any(|s| {
                        !sha256_hex(s) && ok(&format!("wss://h.example/{s}")).secret_path()
                    })
            })
            .map(|(i, _)| i + 1)
            .collect();
        // Line numbers only: a failure must not print a token.
        assert_eq!(clear, Vec::<usize>::new());
    }

    /// One of `valid` nine times in ten, else one of `invalid`: most inputs reach the later rules.
    fn mostly(
        valid: &'static [&'static str],
        invalid: &'static [&'static str],
    ) -> impl Strategy<Value = &'static str> {
        prop_oneof![
            9 => prop::sample::select(valid),
            1 => prop::sample::select(invalid),
        ]
    }

    /// URL-like text: every part of the grammar, with the forms the rules change.
    fn url_like() -> impl Strategy<Value = String> {
        let scheme = mostly(&["ws", "wss", "WSS", "Ws"], &["http", "", "wss:/", "wss:"]);
        let userinfo = mostly(&[""], &["a@", "a:b@", "@"]);
        let host = prop_oneof![
            6 => "[a-zA-Z0-9-]{1,10}(\\.[a-zA-Z0-9-]{1,10}){0,3}\\.?",
            2 => any::<[u8; 4]>().prop_map(|a| std::net::Ipv4Addr::from(a).to_string()),
            // Uncompressed, so that R4 has work to do.
            2 => any::<[u16; 8]>().prop_map(|g| format!("[{}]", g.map(|x| format!("{x:x}")).join(":"))),
            1 => "(0x[0-9a-fA-F]{0,3}|0[0-7]{0,4}|[0-9]{1,11})(\\.(0x[0-9a-f]{0,2}|0[0-7]{0,3}|[0-9]{1,4})){0,4}\\.?",
            1 => "\\[[0-9a-fA-F:.]{0,30}(%25[a-z0-9]{1,4})?\\]",
            1 => "\\[::ffff:[0-9]{1,3}\\.[0-9]{1,3}\\.[0-9]{1,3}\\.[0-9]{1,3}\\]",
            1 => "\\[64:ff9b::[0-9a-f]{1,4}:[0-9a-f]{1,4}\\]",
            1 => "[a-z2-7]{55,57}\\.onion",
            1 => "[a-z2-7]{52}\\.b32\\.i2p",
            1 => "[ybndrfg8ejkmcpqxot1uwisza345h769]{52}\\.loki",
            1 => "(localhost|LocalHost\\.)",
            1 => "[bücherÄ。．%2E%41]{1,12}(\\.[a-zé]{1,6}){0,2}",
            1 => "\\PC{0,12}",
        ];
        let port = mostly(
            &["", "", "", ":", ":80", ":443", ":0443", ":7777"],
            &[":0", ":65536", ":x", ":-1"],
        );
        let path = "(/|\\\\|//|/\\.|/\\.\\.|/%2[eE]|/[a-zA-Z0-9_-]{1,45}|/\\PC{0,4}){0,6}";
        let rest = "(\\?[a-z=&#?/]{0,8})?(#[a-z?#/]{0,6})?";
        (scheme, userinfo, host, port, path, rest, "[ \t\n]{0,2}").prop_map(
            |(s, ui, h, p, path, rest, ws)| format!("{ws}{s}://{ui}{h}{p}{path}{rest}{ws}"),
        )
    }

    proptest! {
        #![proptest_config(ProptestConfig::with_cases(100_000))]

        #[test]
        fn canonical_is_idempotent(input in prop_oneof![4 => url_like(), 1 => "\\PC{0,40}"]) {
            if let Ok(u) = canonical(&input) {
                let again = canonical(u.as_str());
                prop_assert_eq!(again.as_ref(), Ok(&u), "{}", input);
                let (scheme, rest) = u.as_str().split_once("://").unwrap();
                prop_assert!(scheme == "ws" || scheme == "wss");
                let authority = rest.split('/').next().unwrap();
                prop_assert!(!authority.contains('@'), "userinfo: {}", u);
                prop_assert!(!u.as_str().contains(['?', '#']), "query or fragment: {}", u);
                prop_assert!(u.ip().is_none_or(|ip| blocked(ip).is_none()), "special address: {}", u);
                prop_assert_ne!(u.host(), "localhost");
                prop_assert!(u.as_str().len() <= 2048);
            }
        }
    }
}
