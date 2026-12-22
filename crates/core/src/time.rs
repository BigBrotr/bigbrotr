//! The conversion of a system time to the Unix milliseconds of the records and the documents.

use std::time::{SystemTime, UNIX_EPOCH};

/// `t` in Unix milliseconds. A time before 1970 is negative, never 0: the store and the documents take a negative time,
/// and two times keep their order and their distance, so a row written by a clock set back reads as old.
pub fn unix_ms(t: SystemTime) -> i64 {
    match t.duration_since(UNIX_EPOCH) {
        Ok(d) => i64::try_from(d.as_millis()).unwrap_or(i64::MAX),
        Err(e) => -i64::try_from(e.duration().as_millis()).unwrap_or(i64::MAX),
    }
}

#[cfg(test)]
mod tests {
    use std::time::Duration;

    use super::*;

    // Property: a time converts to Unix milliseconds on both sides of 1970-01-01, a part of a millisecond is cut toward
    // it, and two times a second apart on its two sides stay a second apart. Source of truth: the epoch arithmetic,
    // computed by hand.
    #[test]
    fn unix_ms_on_both_sides_of_1970() {
        let ms = Duration::from_millis;
        assert_eq!(unix_ms(UNIX_EPOCH), 0);
        assert_eq!(
            unix_ms(UNIX_EPOCH + ms(1_800_000_000_123)),
            1_800_000_000_123
        );
        assert_eq!(unix_ms(UNIX_EPOCH - ms(1)), -1);
        assert_eq!(unix_ms(UNIX_EPOCH - ms(1_500)), -1_500);
        let part = Duration::from_micros(999);
        assert_eq!(
            (unix_ms(UNIX_EPOCH + part), unix_ms(UNIX_EPOCH - part)),
            (0, 0)
        );
        let (before, after) = (UNIX_EPOCH - ms(400), UNIX_EPOCH + ms(600));
        assert_eq!(unix_ms(after) - unix_ms(before), 1_000);
    }
}
