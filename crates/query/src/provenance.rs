//! The insert days on which collect wrote no sighting (docs/spec/config.md#provenance). Nothing of the record says which
//! relays held an event of such a day: it is "not recorded", never "on no relay".

use bigbrotr_store::lookup::LookupError;

use crate::{Query, Rest};

/// Insert days, the first and the last one.
pub(crate) type Days = (u16, u16);

/// The start of each period of `config_log` in milliseconds, and whether its provenance is `off`: the input of `days_off`.
pub(crate) const STARTS: &str = "SELECT toUnixTimestamp64Milli(at) AS ms, toBool(provenance = 'off') AS is_off \
     FROM bigbrotr.config_log ORDER BY ms";

impl Query {
    /// The insert days on which collect ran without provenance at some instant (docs/spec/api.md#res-event), in their
    /// order; while it does, the last one is `u16::MAX`.
    pub(crate) async fn unrecorded_days(&self, rest: Rest) -> Result<Vec<Days>, LookupError> {
        let starts = self.read(STARTS, "periods of provenance", rest).await?;
        Ok(days_off(&starts))
    }
}

/// The condition that the insert day `insert_day`, an expression, is one of `off`, which is not empty.
pub(crate) fn is_in(insert_day: &str, off: &[Days]) -> String {
    let days = off
        .iter()
        .map(|(first, last)| format!("{insert_day} BETWEEN {first} AND {last}"));
    format!("({})", days.collect::<Vec<_>>().join(" OR "))
}

/// The days that hold some instant of a period with provenance `off`; `starts`: when each period begins, and whether
/// it is one. The last period has no end.
pub(crate) fn days_off(starts: &[(i64, bool)]) -> Vec<Days> {
    let day = |ms: i64| u16::try_from(ms.max(0) / 86_400_000).unwrap_or(u16::MAX);
    let ends = starts.iter().skip(1).map(|(next, _)| day(next - 1));
    let mut days: Vec<Days> = Vec::new();
    for ((start, is_off), end) in starts.iter().zip(ends.chain([u16::MAX])) {
        if !is_off {
            continue;
        }
        // a period of no length still has its instant
        let (first, last) = (day(*start), end.max(day(*start)));
        match days.last_mut() {
            Some((_, before)) if first <= before.saturating_add(1) => *before = last.max(*before),
            _ => days.push((first, last)),
        }
    }
    days
}

#[cfg(test)]
mod tests {
    use super::*;

    // Property: a day is without provenance when a period with `off` holds some instant of it, the day of each switch
    // included; a restart with the same value cuts no period, the last period goes on, and a period that starts at
    // midnight has nothing of the day before. Source of truth: docs/spec/api.md#res-event, "Provenance `off`".
    #[test]
    fn days_without_provenance() {
        const DAY: i64 = 86_400_000;
        let at = |day: i64, ms: i64| day * DAY + ms;
        let days = |starts: &[(i64, bool)]| days_off(starts);
        assert_eq!(days(&[]), []);
        assert_eq!(days(&[(at(10, 5), false), (at(12, 0), false)]), []);
        assert_eq!(days(&[(at(10, 5), true)]), [(10, u16::MAX)]);
        assert_eq!(
            days(&[(at(10, 5), true), (at(12, 0), false), (at(20, 1), false)]),
            [(10, 11)]
        );
        assert_eq!(days(&[(at(10, 5), true), (at(12, 1), false)]), [(10, 12)]);
        assert_eq!(
            days(&[
                (at(10, 5), true),
                (at(12, 1), true),
                (at(14, 1), false),
                (at(20, 1), true),
                (at(20, 9), false)
            ]),
            [(10, 14), (20, 20)]
        );
        assert_eq!(days(&[(at(10, 0), true), (at(10, 0), false)]), [(10, 10)]);
        assert_eq!(days(&[(-5, true), (at(70_000, 0), false)]), [(0, u16::MAX)]);
    }
}
