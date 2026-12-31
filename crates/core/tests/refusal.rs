//! What an answer of a relay means for the next question: which one is a no to us, which one only says "slower", and how
//! long the pause after it is. Source of truth: the words of NIP-01 and the statuses of HTTP, one case each, by hand; the
//! numbers of the pause, by hand.

use bigbrotr_core::refusal::{Closed, Pause, RateWord, Refusal, SPREAD_PERMILLE};
use bigbrotr_core::relay_state::CheckReason;

/// A login, a payment, a block and a legal reason are a flat no; a rate, and a 503 that names a time, say "later"; every
/// other status is a failure of the relay and no word to us.
#[test]
fn the_status_of_an_upgrade() {
    for (status, has_retry_after, want) in [
        (401, false, Some(true)),
        (402, false, Some(true)),
        (403, false, Some(true)),
        (451, false, Some(true)),
        (429, false, Some(false)),
        (429, true, Some(false)),
        (503, true, Some(false)),
        (503, false, None),
        (502, true, None),
        (301, true, None),
        (400, true, None),
        (404, true, None),
        (410, true, None),
    ] {
        let refusal = Refusal::from_upgrade(status, has_retry_after);
        assert_eq!(refusal.map(Refusal::is_no), want, "{status}");
        if let Some(refusal) = refusal {
            assert_eq!(refusal, Refusal::Http(status));
        }
    }
}

/// A `NOTICE` is a refusal by its words, in any case, and only when nothing else answered the question. The first of
/// `rate`, `limit`, `slow` that it holds names it, wherever that stands.
#[test]
fn the_words_of_a_notice() {
    for (notice, word) in [
        ("you are rate limited", Some(RateWord::Rate)),
        (
            "slow down: over the limit of your Rate",
            Some(RateWord::Rate),
        ),
        ("Limit reached", Some(RateWord::Limit)),
        ("slow down, limit reached", Some(RateWord::Limit)),
        ("please SLOW down", Some(RateWord::Slow)),
        ("error: bad filter", None),
        ("", None),
    ] {
        let want = word.map(Refusal::Notice);
        assert_eq!(Refusal::from_notice(notice, false), want, "{notice}");
        assert_eq!(Refusal::from_notice(notice, true), None, "{notice}");
    }
}

/// A `CLOSED` is read by its prefix alone: a word that we know, as NIP-01 writes it, with its `:`. `rate-limited:` refuses in
/// any answer, `blocked:` only where any reader may ask; a login helps with `auth-required:` and `restricted:`; those two and
/// `blocked:` stay the same however long we wait.
#[test]
fn the_word_of_a_closed() {
    use Refusal::{ClosedBlocked, ClosedRateLimited};
    let other = |text: &str| {
        let c = Closed::parse(text);
        let of = (c, c.reason(), c.label());
        let text = &text[..text.len().min(40)];
        assert_eq!(of, (Closed::Other, CheckReason::Error, "other"), "{text:?}");
    };
    for (word, reason, wants_login, is_fixed) in [
        ("auth-required", CheckReason::AuthRequired, true, true),
        (
            "payment-required",
            CheckReason::PaymentRequired,
            false,
            false,
        ),
        ("pow", CheckReason::Pow, false, false),
        ("restricted", CheckReason::Restricted, true, true),
        ("blocked", CheckReason::Blocked, false, true),
        ("rate-limited", CheckReason::RateLimited, false, false),
        ("invalid", CheckReason::Invalid, false, false),
        ("unsupported", CheckReason::Unsupported, false, false),
        ("duplicate", CheckReason::Duplicate, false, false),
        ("mute", CheckReason::Mute, false, false),
        ("error", CheckReason::Error, false, false),
    ] {
        for text in [
            format!("{word}: a reason"),
            format!("{word}:"),
            format!("{word}:x: y"),
            format!("{word}:{}", "x".repeat(1 << 20)),
        ] {
            let c = Closed::parse(&text);
            assert_eq!((c.reason(), c.label()), (reason, word));
            assert_eq!((c.wants_login(), c.is_fixed()), (wants_login, is_fixed));
            let any = (word == "rate-limited").then_some(ClosedRateLimited);
            let read = (word == "blocked").then_some(ClosedBlocked).or(any);
            assert_eq!(Refusal::from_closed(&text), any, "{word}");
            assert_eq!(Refusal::from_read(&text), read, "{word}");
        }
        other(word);
        other(&format!("{word} : a reason"));
        other(&format!(" {word}: a reason"));
        other(&format!("{}: a reason", word.to_ascii_uppercase()));
        other(&format!("{word}x: a reason"));
    }
    for text in ["", ":", "bye", "closed: by the operator"] {
        other(text);
        assert_eq!(Refusal::from_read(text), None);
    }
    other(&"x".repeat(1 << 20));
}

/// Of the wait that a relay names, 24 h are obeyed; a `NOTICE` and a `blocked:` name none. A relay that says "slower" on its
/// socket is read on at a slower pace; a server that gives no socket is not, whatever its reason.
#[test]
fn the_wait_that_a_relay_names() {
    use Refusal::{ClosedBlocked, ClosedRateLimited, Http, Notice};
    for (refusal, own, obeyed, is_too_fast) in [
        (Http(429), None, 0, false),
        (Http(429), Some(600), 600, false),
        (Http(503), Some(200_000), 86_400, false),
        (Http(403), Some(600), 600, false),
        (ClosedRateLimited, Some(120), 120, true),
        (ClosedBlocked, Some(600), 0, false),
        (Notice(RateWord::Slow), Some(600), 0, true),
    ] {
        assert_eq!(refusal.obeyed_s(own), obeyed, "{refusal:?}");
        assert_eq!(refusal.is_too_fast(), is_too_fast, "{refusal:?}");
    }
}

/// The first pause is 60 s, or what the relay named when that is longer; each further one doubles, up to 6 h, and a named
/// wait above that wins once. The end moves by at most a fifth of the wait, so that hosts refused together do not come back
/// together, and never before the time that the relay named.
#[test]
fn the_pause() {
    let now = 1_765_000_000_000_i64;
    let mut ladder = vec![(0, 0, 60), (30, 0, 60), (600, 0, 600), (3_600, 600, 3_600)];
    // After a day that the relay named the ladder is back at its 6 h, unless it names a day again.
    ladder.extend([(0, 86_400, 21_600), (86_400, 86_400, 86_400)]);
    let doubled = [
        60, 120, 240, 480, 960, 1_920, 3_840, 7_680, 15_360, 21_600, 21_600,
    ];
    ladder.extend(doubled.windows(2).map(|w| (0, w[0], w[1])));
    for (own_s, prev_s, want_s) in ladder {
        for (spread, tenths) in [
            (-SPREAD_PERMILLE, 8),
            (-SPREAD_PERMILLE / 2, 9),
            (0, 10),
            (SPREAD_PERMILLE, 12),
            (i32::MIN, 8),
            (i32::MAX, 12),
        ] {
            let pause = Pause::next(own_s, prev_s, now, spread);
            assert_eq!(pause.wait_s, want_s, "own {own_s} after {prev_s}");
            let least_ms = i64::from(own_s) * 1_000;
            let want_ms = (i64::from(want_s) * 100 * tenths).max(least_ms);
            assert_eq!(pause.until_ms - now, want_ms, "own {own_s} after {prev_s}");
        }
    }
    let pause = Pause::next(0, 0, i64::MAX, 0);
    assert_eq!(pause.until_ms, i64::MAX);
}
