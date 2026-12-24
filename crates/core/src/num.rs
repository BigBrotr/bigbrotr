//! The two conversions between a count and a float that every ratio and every text uses.

/// A count or a size as a float, for a ratio or a text: above 2^53 it loses digits that no reader sees.
#[allow(clippy::as_conversions)]
pub fn float(n: u64) -> f64 {
    n as f64
}

/// A non-negative float rounded to a whole number; `as` saturates, and NaN gives 0.
#[allow(clippy::as_conversions)]
pub fn whole(x: f64) -> u64 {
    x.max(0.0).round() as u64
}
