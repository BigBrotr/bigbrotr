//! Property: the `refused` class and the host pause of docs/spec/collect.md#backoff. Each answer of the refused row
//! of its table is a refusal, each answer of the failure row that is an upgrade status or a `CLOSED` is not; the
//! pause starts at max(60 s, the relay's own value up to 24 h) and doubles up to 6 h, within ±20%.
//! Source of truth: the rows and start values of that table, copied here by hand, one case each.

use bigbrotr_core::refusal::{Closed, Pause, RateWord, Refusal, SPREAD_PERMILLE};
use bigbrotr_core::relay_state::CheckReason;
use bigbrotr_core::session::Status;

#[test]
fn class_table() {
    // The refused row.
    assert_eq!(Refusal::from_upgrade(429, false), Some(Refusal::Http(429)));
    // A login, a payment, a block and a legal reason are a flat no; a rate and a 503 say "later".
    for (status, no) in [
        (401, true),
        (402, true),
        (403, true),
        (451, true),
        (429, false),
    ] {
        let refusal = Refusal::from_upgrade(status, false).unwrap();
        assert_eq!((refusal, refusal.is_no()), (Refusal::Http(status), no));
    }
    assert!(!Refusal::Http(503).is_no() && !Refusal::ClosedRateLimited.is_no());
    assert_eq!(Refusal::from_upgrade(503, true), Some(Refusal::Http(503)));
    assert_eq!(
        Refusal::from_closed("rate-limited: slow down"),
        Some(Refusal::ClosedRateLimited)
    );
    // Under the first word of `rate`, `limit`, `slow` that it contains, wherever that stands.
    for (notice, word) in [
        ("you are rate limited", RateWord::Rate),
        ("slow down: over the limit of your Rate", RateWord::Rate),
        ("Limit reached", RateWord::Limit),
        ("slow down, limit reached", RateWord::Limit),
        ("please SLOW down", RateWord::Slow),
    ] {
        let class = Refusal::from_notice(notice, false);
        assert_eq!(class, Some(Refusal::Notice(word)), "{notice}");
    }

    // The failure row: the upgrade statuses and the `CLOSED` answers.
    assert_eq!(Refusal::from_upgrade(503, false), None);
    assert_eq!(Refusal::from_upgrade(502, true), None);
    for status in [300, 301, 302, 307, 308, 400, 404, 410] {
        assert_eq!(Refusal::from_upgrade(status, true), None, "{status}");
    }
    for closed in [
        "error: shutting down",
        "auth-required: sign in",
        "blocked: no",
        "",
        "rate-limited",
    ] {
        assert_eq!(Refusal::from_closed(closed), None, "{closed}");
    }

    // A `NOTICE` counts by its words, and only when nothing else answered the request.
    assert_eq!(Refusal::from_notice("rate limit", true), None);
    assert_eq!(Refusal::from_notice("error: bad filter", false), None);
}

/// Property: one reading of a `CLOSED` prefix, `Closed`. A prefix is a word of the relay-answer row of
/// docs/spec/census.md#check-result followed by a `:` (NIP-01: "a machine-readable single-word prefix followed by a
/// `:`"); a word with no `:`, in another case, unknown, or no text at all is no prefix: `error`, `interrupted`, label
/// `other`. Status by docs/spec/collect.md#sessions: `rate-limited:` refused, `auth-required:` and `restricted:`
/// refused_auth. Source of truth: that row and those status rows, copied here by hand, one line per prefix.
#[test]
fn closed_text_table() {
    let interrupted = Status::Interrupted;
    let table = [
        (
            "auth-required",
            CheckReason::AuthRequired,
            Status::RefusedAuth,
        ),
        (
            "payment-required",
            CheckReason::PaymentRequired,
            interrupted,
        ),
        ("pow", CheckReason::Pow, interrupted),
        ("restricted", CheckReason::Restricted, Status::RefusedAuth),
        ("blocked", CheckReason::Blocked, interrupted),
        ("rate-limited", CheckReason::RateLimited, Status::Refused),
        ("invalid", CheckReason::Invalid, interrupted),
        ("unsupported", CheckReason::Unsupported, interrupted),
        ("duplicate", CheckReason::Duplicate, interrupted),
        ("mute", CheckReason::Mute, interrupted),
        ("error", CheckReason::Error, interrupted),
    ];
    let other = |text: &str| {
        let c = Closed::parse(text);
        assert_eq!(c, Closed::Other, "{text:?}");
        assert_eq!(
            (c.status(), c.reason(), c.label()),
            (interrupted, CheckReason::Error, "other"),
            "{text:?}"
        );
    };
    for (word, reason, status) in table {
        // With its `:`: with a text, with none, and with a second `:` in the text.
        for text in [
            format!("{word}: a reason"),
            format!("{word}:"),
            format!("{word}:x: y"),
        ] {
            let c = Closed::parse(&text);
            assert_ne!(c, Closed::Other, "{text:?}");
            assert_eq!(
                (c.status(), c.reason(), c.label()),
                (status, reason, word),
                "{text:?}"
            );
        }
        // Without its `:`, in another case, after a space, or as part of a longer word: no prefix.
        other(word);
        other(&format!("{word} : a reason"));
        other(&format!(" {word}: a reason"));
        other(&format!("{}: a reason", word.to_ascii_uppercase()));
        other(&format!("{word}x: a reason"));
    }
    for text in ["", ":", "bye", "closed: by the operator", "notice: x"] {
        other(text);
    }
    // A long text reads the same as a short one: only the word before the first `:` counts.
    let long = format!("restricted:{}", "x".repeat(1 << 20));
    assert_eq!(Closed::parse(&long), Closed::Restricted);
    other(&"x".repeat(1 << 20));
    // `Refusal::from_closed` is the refusal of this one reading.
    for (word, _, status) in table {
        let text = format!("{word}: x");
        assert_eq!(
            Refusal::from_closed(&text).is_some(),
            status == Status::Refused,
            "{text}"
        );
    }
}

/// Property: in the answer to a request that any reader may send (the live `REQ`, the `read` of the census) `blocked:`
/// is a refusal of this reader, a flat no with the key `blocked` and no value of its own; every other prefix keeps the
/// class that it has in any answer, `rate-limited:` a refusal and the rest none. Three answers never change by waiting:
/// `auth-required:`, `restricted:` and `blocked:`. Source of truth: docs/spec/collect.md#backoff, the refused row and
/// rule 8, copied here by hand, one line per prefix.
#[test]
fn closed_prefixes() {
    use Refusal::{ClosedBlocked, ClosedRateLimited};
    let table = [
        ("auth-required", None, None, true),
        ("payment-required", None, None, false),
        ("pow", None, None, false),
        ("restricted", None, None, true),
        ("blocked", Some(ClosedBlocked), None, true),
        (
            "rate-limited",
            Some(ClosedRateLimited),
            Some(ClosedRateLimited),
            false,
        ),
        ("invalid", None, None, false),
        ("unsupported", None, None, false),
        ("duplicate", None, None, false),
        ("mute", None, None, false),
        ("error", None, None, false),
        ("unknown-word", None, None, false),
    ];
    for (prefix, read, any, fixed) in table {
        let text = format!("{prefix}: words of the relay");
        assert_eq!(Refusal::from_read(&text), read, "{prefix}");
        assert_eq!(Refusal::from_closed(&text), any, "{prefix}");
        assert_eq!(Closed::parse(&text).is_fixed(), fixed, "{prefix}");
    }
    assert_eq!(Refusal::from_read("blocked by the operator"), None);
    assert!(ClosedBlocked.is_no());
    assert_eq!(ClosedBlocked.key(), "blocked");
    // It carries no value of its own: 60 s first, as the 403 with none.
    assert_eq!(ClosedBlocked.obeyed_s(Some(86_400)), 0);
    check(ClosedBlocked, None, 0, 60);
}

/// `wait_s` without spread, and `until_ms` inside ±20% of it, for the lowest, middle and highest spread. The spread
/// is in thousandths of the wait: its ends move the pause end by exactly -20% and +20%, half of it by ±10%, and a
/// value outside is clamped to the nearer end. The pause never ends before the relay's own value (up to 24 h; a
/// `NOTICE` has none): a spread below it ends the pause at it.
fn check(refusal: Refusal, own: Option<u32>, prev: u32, expected_s: u32) {
    let now = 1_765_000_000_000_i64;
    let wait_ms = i64::from(expected_s) * 1000;
    let obeyed_ms = match refusal {
        Refusal::Notice(_) => 0,
        _ => i64::from(own.unwrap_or(0).min(86_400)) * 1000,
    };
    for (spread, tenths) in [
        (-SPREAD_PERMILLE, 8),
        (-SPREAD_PERMILLE / 2, 9),
        (0, 10),
        (SPREAD_PERMILLE / 2, 11),
        (SPREAD_PERMILLE, 12),
        (i32::MIN, 8),
        (i32::MAX, 12),
    ] {
        let pause = Pause::next(refusal, own, prev, now, spread);
        assert_eq!(
            pause.wait_s, expected_s,
            "{refusal:?} own {own:?} prev {prev}"
        );
        assert_eq!(
            pause.until_ms - now,
            (wait_ms * tenths / 10).max(obeyed_ms),
            "{refusal:?} own {own:?} prev {prev} spread {spread}"
        );
    }
}

#[test]
fn pause_ladder() {
    let http = Refusal::Http(429);
    // The first pause: the larger of 60 s and the relay's own value.
    check(http, None, 0, 60);
    check(http, Some(30), 0, 60);
    check(http, Some(600), 0, 600);
    check(Refusal::ClosedRateLimited, Some(120), 0, 120);
    // The own value is obeyed up to 24 h.
    check(http, Some(86_400), 0, 86_400);
    check(http, Some(200_000), 0, 86_400);
    // A `NOTICE` carries no own value.
    check(Refusal::Notice(RateWord::Rate), Some(600), 0, 60);
    // Each further refusal in a row doubles the pause, up to 6 h.
    let mut prev = 0;
    for expected in [
        60, 120, 240, 480, 960, 1_920, 3_840, 7_680, 15_360, 21_600, 21_600,
    ] {
        check(http, None, prev, expected);
        prev = expected;
    }
    // After a 24 h own value the ladder is back at its 6 h cap, unless the relay says 24 h again.
    check(http, None, 86_400, 21_600);
    check(http, Some(86_400), 86_400, 86_400);
    // An own value above the doubled wait wins.
    check(http, Some(3_600), 600, 3_600);
    // The relay says 120 s: the lowest spread still waits all of it, the highest 144 s.
    let now = 1_765_000_000_000_i64;
    let low = Pause::next(http, Some(120), 0, now, -SPREAD_PERMILLE);
    let high = Pause::next(http, Some(120), 0, now, SPREAD_PERMILLE);
    assert_eq!(
        (low.until_ms - now, high.until_ms - now),
        (120_000, 144_000)
    );
    // A ladder wait above the own value keeps its whole spread: 240 s at -20% is 192 s, above the 120 s asked.
    let low = Pause::next(http, Some(120), 120, now, -SPREAD_PERMILLE);
    assert_eq!((low.wait_s, low.until_ms - now), (240, 192_000));
}
