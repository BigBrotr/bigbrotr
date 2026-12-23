//! Sizes with their unit, exact: `GB` = 10^9 bytes, `GiB` = 2^30 (docs/spec/config.md#resources).

use std::fmt;

pub(crate) const KIB: u64 = 1 << 10;
pub(crate) const MIB: u64 = 1 << 20;
pub(crate) const GIB: u64 = 1 << 30;
pub(crate) const GB: u64 = 1_000_000_000;

/// The decimal units first, the largest first: of two sizes of one length `shortest` takes the first.
const UNITS: &[(&str, u64)] = &[
    ("TB", 1_000_000_000_000),
    ("GB", GB),
    ("MB", 1_000_000),
    ("KB", 1_000),
    ("B", 1),
    ("TiB", 1 << 40),
    ("GiB", GIB),
    ("MiB", MIB),
    ("KiB", KIB),
];

/// The units, as a fix names them.
pub(crate) const UNIT_LIST: &str = "B, KB, MB, GB, TB, KiB, MiB, GiB, TiB";

#[derive(Debug, PartialEq, Eq)]
pub(crate) enum SizeError {
    /// Digits only: a unit is required.
    NoUnit,
    Unknown(String),
    /// No number before the unit, or a malformed one.
    Number,
    /// Not a whole number of bytes, or above `u64`.
    Bytes,
}

impl fmt::Display for SizeError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            SizeError::NoUnit => f.write_str("a bare number has no unit"),
            SizeError::Unknown(u) => write!(f, "unknown unit \"{u}\"; units are {UNIT_LIST}"),
            SizeError::Number => write!(f, "not a size; write a number and a unit ({UNIT_LIST})"),
            SizeError::Bytes => f.write_str("not a whole number of bytes"),
        }
    }
}

/// `"11GB"`, `"512KiB"`, `"1.5GB"`: digits, at most one decimal point, a unit, no space.
pub(crate) fn parse(text: &str) -> Result<u64, SizeError> {
    let split = text
        .find(|c: char| !(c.is_ascii_digit() || c == '.'))
        .unwrap_or(text.len());
    let (number, unit) = text.split_at(split);
    let (whole, fraction) = number.split_once('.').unwrap_or((number, ""));
    if whole.is_empty() || number.ends_with('.') || fraction.contains('.') {
        return Err(SizeError::Number);
    }
    if unit.is_empty() {
        return Err(SizeError::NoUnit);
    }
    let Some(&(_, scale)) = UNITS.iter().find(|(u, _)| *u == unit) else {
        return Err(SizeError::Unknown(unit.to_owned()));
    };
    // 38 digits fit in u128; a longer number is no size anyone writes.
    if whole.len() + fraction.len() > 38 {
        return Err(SizeError::Bytes);
    }
    let digits: u128 = format!("{whole}{fraction}")
        .parse()
        .map_err(|_| SizeError::Number)?;
    let div = 10u128.pow(u32::try_from(fraction.len()).map_err(|_| SizeError::Bytes)?);
    let scaled = digits
        .checked_mul(u128::from(scale))
        .ok_or(SizeError::Bytes)?;
    if !scaled.is_multiple_of(div) {
        return Err(SizeError::Bytes);
    }
    u64::try_from(scaled / div).map_err(|_| SizeError::Bytes)
}

/// The shortest size of `bytes`, exact with at most one decimal: `6GB`, `512KiB`, `1.5TB`, `1250GB`. `parse` gives
/// `bytes` back, so two spellings of one size have one text.
pub(crate) fn text(bytes: u64) -> String {
    shortest(bytes).0
}

/// The bytes of the unit that `text` writes.
pub(crate) fn unit(bytes: u64) -> u64 {
    shortest(bytes).1
}

fn shortest(bytes: u64) -> (String, u64) {
    let tenths = u128::from(bytes) * 10;
    UNITS
        .iter()
        .filter(|(_, scale)| bytes >= *scale && tenths.is_multiple_of(u128::from(*scale)))
        .map(|&(unit, scale)| {
            let n = tenths / u128::from(scale);
            let number = match n % 10 {
                0 => (n / 10).to_string(),
                part => format!("{}.{part}", n / 10),
            };
            (number + unit, scale)
        })
        .min_by_key(|(text, _)| text.len())
        .unwrap_or_else(|| (format!("{bytes}B"), 1))
}

#[cfg(test)]
mod tests {
    use super::*;

    // Property: `text` gives one text per size, the form that a person writes, and `parse` reads it back, at 0, at
    // u64::MAX and at a size that no unit divides too. Source of truth: the unit rule of
    // docs/spec/config.md#resources, by hand.
    #[test]
    fn text_is_the_shortest_exact_size() {
        for (bytes, want) in [
            (6_000_000_000, "6GB"),
            (524_288, "512KiB"),
            (1_500_000_000, "1.5GB"),
            (1_500_000_000_000, "1.5TB"),
            (1_250_000_000_000, "1250GB"),
            (500_000_000_000, "500GB"),
            (1_500_000, "1.5MB"),
            (3 << 29, "1.5GiB"),
            (12 * GIB, "12GiB"),
            (10_000_000_000_000, "10TB"),
            (1_024, "1KiB"),
            (1_000, "1KB"),
            (6_000_000_001, "6000000001B"),
            (0, "0B"),
            (u64::MAX, "18446744073709551615B"),
        ] {
            assert_eq!(text(bytes), want);
            assert_eq!(parse(want), Ok(bytes));
        }
    }

    // Property: each unit has its exact factor, and a size that is not a whole number of bytes is refused.
    // Source of truth: the unit rule of docs/spec/config.md#resources, values computed by hand.
    #[test]
    fn sizes_are_exact() {
        assert_eq!(parse("6GB"), Ok(6_000_000_000));
        assert_eq!(parse("512KiB"), Ok(524_288));
        assert_eq!(parse("1.5GB"), Ok(1_500_000_000));
        assert_eq!(parse("2TiB"), Ok(2_199_023_255_552));
        assert_eq!(parse("1.5B"), Err(SizeError::Bytes));
        assert_eq!(parse("6"), Err(SizeError::NoUnit));
        assert_eq!(parse("32G"), Err(SizeError::Unknown("G".into())));
        assert_eq!(parse("6 GB"), Err(SizeError::Unknown(" GB".into())));
        assert_eq!(parse("GB"), Err(SizeError::Number));
        assert_eq!(parse("1.GB"), Err(SizeError::Number));
        assert_eq!(parse("1.2.3GB"), Err(SizeError::Number));
        assert_eq!(parse("99999999999999999999TB"), Err(SizeError::Bytes));
        assert_eq!(
            parse("99999999999999999999999999999999999999TiB"),
            Err(SizeError::Bytes)
        );
    }
}
