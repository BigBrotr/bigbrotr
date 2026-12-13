//! Property: the size that `max_event_size` limits is the canonical compact NIP-01 serialization, so one event
//! gets one size and one verdict however a relay writes it (docs/spec/config.md#event-size).
//! Source of truth: the compact JSON of the `nostr` crate (`as_json`), whose length is the canonical size.

mod common;

use bigbrotr_core::verify::{Reject, admit};
use bigbrotr_core::{Kind, KindPolicy, Level, parse};
use common::{MAX_EVENT_SIZE, Signer, map_strings, received, spread, utf16_escape};

fn verdict(raw: &[u8], max: u32) -> Result<(), Reject> {
    admit(
        &received(raw.to_vec()),
        &KindPolicy::all(Level::Full),
        max,
        |_| None,
    )
    .map(|_| ())
}

/// The same event with whitespace between every token, and with every character of every string as `\uXXXX`.
fn other_forms(compact: &str) -> [String; 2] {
    [
        spread(compact, || " \r\n\t ".to_string()),
        map_strings(compact, |c| Some(utf16_escape(c, true))),
    ]
}

#[test]
fn size_is_canonical() {
    let s = Signer::new(3);
    let tags = vec![vec!["t".to_string(), "café ☕ \u{2028}".to_string()]];
    let compact = s.sign(1_765_000_000, 1, &tags, "line\nquote\" slash/ \u{1} é 😀");
    let size = compact.len();
    let size32 = u32::try_from(size).unwrap();
    for raw in [compact.clone()].into_iter().chain(other_forms(&compact)) {
        assert!(raw == compact || raw.len() > size, "a longer form: {raw}");
        assert_eq!(
            parse(raw.as_bytes()).unwrap().event.canonical_size(),
            size,
            "{raw}"
        );
        assert_eq!(verdict(raw.as_bytes(), size32), Ok(()), "{raw}");
        assert_eq!(
            verdict(raw.as_bytes(), size32 - 1),
            Err(Reject::TooLarge(Kind(1))),
            "{raw}"
        );
    }

    // exactly `max_event_size` canonical bytes pass, one more is `too_large`
    let s = Signer::new(4);
    let max = usize::try_from(MAX_EVENT_SIZE).unwrap();
    let probe = s.sign(1_765_000_000, 30_023, &[], "");
    let fill = "a".repeat(max - probe.len());
    let exact = s.sign(1_765_000_000, 30_023, &[], &fill);
    assert_eq!(exact.len(), max);
    assert_eq!(verdict(exact.as_bytes(), MAX_EVENT_SIZE), Ok(()));
    // received with whitespace, so more bytes arrive than max_event_size: the canonical size decides
    let [spaced, _] = other_forms(&exact);
    assert!(spaced.len() > max);
    assert_eq!(verdict(spaced.as_bytes(), MAX_EVENT_SIZE), Ok(()));

    let over = s.sign(1_765_000_000, 30_023, &[], &format!("{fill}a"));
    assert_eq!(over.len(), max + 1);
    assert_eq!(
        verdict(over.as_bytes(), MAX_EVENT_SIZE),
        Err(Reject::TooLarge(Kind(30_023)))
    );
}

/// The canonical form is the compact JSON that the `nostr` crate writes, byte for byte, and parses back to the
/// same event.
#[test]
fn canonical_json_equals_nostr() {
    let s = Signer::new(5);
    for content in [
        "",
        "plain",
        "\u{0}\u{1f}\u{7f}\u{8}\u{c}\n\r\t\"\\/",
        "\u{2028}\u{2029}\u{feff}e\u{301}😀\u{10ffff}",
    ] {
        let compact = s.sign(
            u64::MAX,
            65_535,
            &[vec![content.to_string(), String::new()]],
            content,
        );
        let event = parse(compact.as_bytes()).unwrap().event;
        assert_eq!(String::from_utf8(event.to_json()).unwrap(), compact);
        assert_eq!(event.canonical_size(), compact.len());
        assert_eq!(parse(&event.to_json()).unwrap().event, event);
        assert_eq!(event.computed_id(), event.id);
    }
}
