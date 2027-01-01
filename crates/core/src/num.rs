//! The two conversions between a count and a float that every ratio and every text uses, when a ratio is the whole, and
//! the text of a size.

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

/// A ratio this near to 1 is the whole. Shares that are added end below 1 by their rounding alone: 0.1 ten times gives
/// 0.9999999999999999. A part of a count is further away: one event of 10^11 is ten times this.
const ROUNDING: f64 = 1e-12;

/// `ratio` is under the whole, by more than the rounding of a sum.
pub fn is_part(ratio: f64) -> bool {
    ratio < 1.0 - ROUNDING
}

/// `ratio` as a percent for a text with one decimal: of a part at most 99.9, so it never reads as the whole.
pub fn percent(ratio: f64) -> f64 {
    let v = ratio * 100.0;
    if is_part(ratio) { v.min(99.9) } else { v }
}

const GB: u64 = 1_000_000_000;

/// A size, short, in powers of 1,000 as disks are sold: TB from 10^12 B with at most two decimals, whole GB from 10 GB,
/// else GB with one decimal; below 0.05 GB in MB and kB, with one decimal below 10 of them, and then in bytes:
/// `3.19 TB`, `3.6 TB`, `412 GB`, `2.4 GB`, `0.1 GB`, `41 MB`, `2.5 MB`, `66 kB`, `184 bytes`.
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
        // what rounds to 1,000 kB is 1 MB
        let (unit, name) = if bytes >= 999_500 {
            (1_000_000, "MB")
        } else {
            (1_000, "kB")
        };
        match bytes {
            1 => "1 byte".to_owned(),
            0..1_000 => format!("{bytes} bytes"),
            _ if bytes >= unit / 20 * 199 => format!("{} {name}", rounded(unit)),
            _ => {
                let tenths = rounded(unit / 10);
                format!("{}.{} {name}", tenths / 10, tenths % 10)
            }
        }
    }
}

/// Two sizes that a text compares, each as `disk_size` has it; where both would read the same, in GB with the decimals that
/// tell one from the other: `40.8 GB` and `41.2 GB`.
pub fn disk_sizes(a: u64, b: u64) -> [String; 2] {
    let sizes = [a, b];
    let [short_a, short_b] = sizes.map(disk_size);
    if a == b || short_a != short_b {
        return [short_a, short_b];
    }
    let in_gb = |bytes: u64, decimals: u32| {
        let (one, last) = (10_u64.pow(decimals), 10_u64.pow(9 - decimals));
        let rounded = bytes.saturating_add(last / 2) / last;
        let width = usize::try_from(decimals).unwrap_or(0);
        format!("{}.{:0width$} GB", rounded / one, rounded % one)
    };
    (1..=9)
        .map(|decimals| sizes.map(|bytes| in_gb(bytes, decimals)))
        .find(|[a, b]| a != b)
        .unwrap_or([short_a, short_b])
}

#[cfg(test)]
mod tests {
    use super::*;

    // Property: a part never reads as the whole, and a whole that comes out of a sum of floats is no part. Source of truth:
    // the counts, by hand.
    #[test]
    fn a_part_is_never_the_whole() {
        let sum = (0..10).fold(0.0, |sum, _| sum + 0.1);
        assert!(sum < 1.0, "the sum of the test rounds down: {sum}");
        for (ratio, text) in [
            (0.0, "0.0"),
            (0.9994, "99.9"),
            (0.9996, "99.9"),
            (999_999.0 / 1_000_000.0, "99.9"),
            (99_999_999_999.0 / 100_000_000_000.0, "99.9"),
            (sum, "100.0"),
            (1.0, "100.0"),
            (1.5, "150.0"),
        ] {
            assert_eq!(format!("{:.1}", percent(ratio)), text, "{ratio}");
            assert_eq!(
                is_part(ratio),
                !matches!(text, "100.0" | "150.0"),
                "{ratio}"
            );
        }
    }

    // Property: a size has the unit that fits it, in powers of 1,000. Source of truth: the bytes, by hand.
    #[test]
    fn a_size_has_its_unit() {
        for (bytes, text) in [
            (0, "0 bytes"),
            (1, "1 byte"),
            (999, "999 bytes"),
            (1_024, "1.0 kB"),
            (9_960, "10 kB"),
            (65_536, "66 kB"),
            (999_499, "999 kB"),
            (999_500, "1.0 MB"),
            (2_500_000, "2.5 MB"),
            (41_000_000, "41 MB"),
            (50_000_000, "0.1 GB"),
            (412_000_000_000, "412 GB"),
            (5_655_000_000_000, "5.66 TB"),
        ] {
            assert_eq!(disk_size(bytes), text, "{bytes}");
        }
    }

    // Property: two sizes that differ never read the same, and two that read apart stay as short as one alone. Source of
    // truth: the bytes, by hand.
    #[test]
    fn two_sizes_read_apart() {
        for (a, b, texts) in [
            (40_800_000_000, 41_200_000_000, ["40.8 GB", "41.2 GB"]),
            (4_100_000_000, 41_000_000_000, ["4.1 GB", "41 GB"]),
            (41_000_000_000, 41_000_000_000, ["41 GB", "41 GB"]),
            (4_110_000_000, 4_120_000_000, ["4.11 GB", "4.12 GB"]),
            (
                3_190_100_000_000,
                3_190_400_000_000,
                ["3190.1 GB", "3190.4 GB"],
            ),
            (41_200_000, 41_300_000, ["0.0412 GB", "0.0413 GB"]),
            (
                20_000_000_000 - 1,
                20_000_000_000,
                ["19.999999999 GB", "20.000000000 GB"],
            ),
        ] {
            assert_eq!(disk_sizes(a, b), texts, "{a} {b}");
        }
    }
}
