//! The two conversions between a count and a float that every ratio and every text uses, and the text of a size on a
//! disk.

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

const GB: u64 = 1_000_000_000;

/// A size on a disk, short: TB from 10^12 B with at most two decimals, whole GB from 10 GB, else GB with one decimal,
/// and whole MB below 0.05 GB: `3.19 TB`, `3.6 TB`, `412 GB`, `2.4 GB`, `0.1 GB`, `41 MB`.
pub fn disk_size(bytes: u64) -> String {
    let rounded = |unit: u64| (bytes.saturating_add(unit / 2)) / unit;
    if bytes >= 1_000 * GB {
        let hundredths = rounded(10 * GB);
        let tb = format!("{}.{:02}", hundredths / 100, hundredths % 100);
        format!("{} TB", tb.trim_end_matches('0').trim_end_matches('.'))
    } else if bytes >= 10 * GB {
        format!("{} GB", rounded(GB))
    } else if bytes >= GB / 20 {
        let tenths = rounded(GB / 10);
        format!("{}.{} GB", tenths / 10, tenths % 10)
    } else {
        format!("{} MB", rounded(1_000_000))
    }
}
