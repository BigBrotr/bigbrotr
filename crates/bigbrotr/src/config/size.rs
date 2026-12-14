//! Sizes with their unit, exact: `GB` = 10^9 bytes, `GiB` = 2^30 (docs/spec/config.md#resources).

use std::fmt;

pub(crate) const KIB: u64 = 1 << 10;
pub(crate) const MIB: u64 = 1 << 20;
pub(crate) const GIB: u64 = 1 << 30;
pub(crate) const GB: u64 = 1_000_000_000;

const UNITS: &[(&str, u64)] = &[
    ("B", 1),
    ("KB", 1_000),
    ("MB", 1_000_000),
    ("GB", GB),
    ("TB", 1_000_000_000_000),
    ("KiB", KIB),
    ("MiB", MIB),
    ("GiB", GIB),
    ("TiB", 1 << 40),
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

/// Bytes as GB with two decimals, the form of the shares table (docs/spec/config.md#shares).
pub(crate) fn gb(bytes: impl Into<u128>) -> String {
    let hundredths = (bytes.into() * 100 + u128::from(GB / 2)) / u128::from(GB);
    format!("{}.{:02}", hundredths / 100, hundredths % 100)
}

#[cfg(test)]
mod tests {
    use super::*;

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
        assert_eq!(gb(2_388_517_662_u64), "2.39");
    }
}
