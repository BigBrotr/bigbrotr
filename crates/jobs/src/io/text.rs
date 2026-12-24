//! The words that the commands of the lane print for people (docs/spec/cli.md#output).

use bigbrotr_core::doc::thousands;
use bigbrotr_store::ops::stop::{Stop, StopState};

/// The column where the text of a plan starts, after its label, and the last column of its lines.
pub(super) const TEXT: usize = 10;
const WIDTH: usize = 72;

/// The line `stop` of a plan.
pub(super) fn stop(of: &Stop) -> String {
    let state = match of.state {
        StopState::Safe => "safe",
        StopState::NotSafe => "do not stop",
    };
    labelled("stop", TEXT, &format!("{state}: {}", of.detail))
}

/// `text` from the column `start` on, beside its label, broken between words, each next line under the first word.
pub(super) fn labelled(label: &str, start: usize, text: &str) -> String {
    let mut out = format!("{label:<start$}");
    let mut column = start;
    for word in text.split_whitespace() {
        let width = word.chars().count();
        if column > start && column + 1 + width > WIDTH {
            out.push_str(&format!("\n{:start$}", ""));
            column = start;
        } else if column > start {
            out.push(' ');
            column += 1;
        }
        out.push_str(word);
        column += width;
    }
    out.push('\n');
    out
}

pub(super) fn counted(n: u64, of: &str) -> String {
    format!("{} {of}{}", thousands(n), if n == 1 { "" } else { "s" })
}

/// Bytes with one digit after the point, in the units of a disk (1 GB = 10^9 bytes).
pub(super) fn size(bytes: u64) -> String {
    const UNITS: [(u64, &str); 4] = [
        (1_000_000_000_000, "TB"),
        (1_000_000_000, "GB"),
        (1_000_000, "MB"),
        (1_000, "KB"),
    ];
    for (unit, name) in UNITS {
        if bytes >= unit {
            return format!("{}.{} {name}", bytes / unit, bytes % unit / (unit / 10));
        }
    }
    format!("{bytes} B")
}

#[cfg(test)]
mod tests {
    use bigbrotr_store::ops::stop::Stop;

    use super::stop;

    // Property: the line `stop` breaks between words before column 73, and its next line starts under the text. Source of
    // truth: the plans of docs/spec/cli.md#import and #export.
    #[test]
    fn the_line_stop() {
        assert_eq!(
            stop(&Stop::safe(
                "the same command goes on and writes only missing rows"
            )),
            "stop      safe: the same command goes on and writes only missing rows\n"
        );
        assert_eq!(
            stop(&Stop::safe(
                "the manifest is written last, so a folder with no manifest is not complete; run the command again"
            )),
            "stop      safe: the manifest is written last, so a folder with no\n          \
             manifest is not complete; run the command again\n"
        );
    }
}
