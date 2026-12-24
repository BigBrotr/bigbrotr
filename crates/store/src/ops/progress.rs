//! The progress bar of a long operations command on stderr (docs/spec/cli.md#output): one bar per phase, two lines of
//! at most 80 columns: the bar, the count and the share, then the measured speed and the elapsed time; time left only
//! after 5 minutes, written "about"; the finished bar stays, on one line with its measured time.

use std::io::{IsTerminal, Write};
use std::time::{Duration, Instant};

use super::thousands;

/// The cells of the bar.
const WIDTH: u128 = 16;
/// A redraw at most this often: a terminal cannot show more, and each draw is a write.
const REDRAW: Duration = Duration::from_millis(100);
/// Time left shows only after this much elapsed time, when the measured speed means something.
const LEFT_AFTER: Duration = Duration::from_secs(300);

/// Whether a command draws its bar: only on a terminal, never with `--json` or `-q` (docs/spec/cli.md#output).
/// `--json` and `-q` are global flags of the binary, which `OpsCmd` does not receive: clap accepted the command
/// line, so a `--json` word in it is that flag, and `-q` is the one setting that lowers the log level to errors.
pub(crate) fn shown() -> bool {
    std::io::stderr().is_terminal()
        && !std::env::args_os().skip(1).any(|a| a == "--json")
        && tracing::level_filters::LevelFilter::current()
            >= tracing::level_filters::LevelFilter::WARN
}

/// The terminal takes ASCII only: it is a dumb one, or its encoding is not UTF-8. The first of `LC_ALL`, `LC_CTYPE` and
/// `LANG` that is set and not empty names the encoding (POSIX locale precedence). With none set it is UTF-8: the `cli`
/// service of Compose gets no locale from the host, and the terminals that run it are UTF-8.
pub fn ascii_terminal(env: &impl Fn(&str) -> Option<String>) -> bool {
    dumb_terminal(env)
        || ["LC_ALL", "LC_CTYPE", "LANG"]
            .iter()
            .find_map(|name| env(name).filter(|v| !v.is_empty()))
            .is_some_and(|v| {
                let v = v.to_ascii_lowercase();
                !v.contains("utf-8") && !v.contains("utf8")
            })
}

/// `TERM=dumb`: a terminal that shows neither the symbols nor a color sequence.
pub fn dumb_terminal(env: &impl Fn(&str) -> Option<String>) -> bool {
    env("TERM").as_deref() == Some("dumb")
}

/// One phase of `total` items, drawn on `out` over its last frame.
pub struct Bar<W: Write> {
    out: W,
    ascii: bool,
    phase: &'static str,
    unit: &'static str,
    total: u64,
    done: u64,
    start: Instant,
    drawn: Option<Instant>,
    frames: u32,
}

impl<W: Write> Bar<W> {
    pub fn new(out: W, phase: &'static str, unit: &'static str, total: u64) -> Self {
        Bar {
            out,
            ascii: ascii_terminal(&|name| std::env::var(name).ok()),
            phase,
            unit,
            total,
            done: 0,
            start: Instant::now(),
            drawn: None,
            frames: 0,
        }
    }

    pub fn add(&mut self, n: u64) {
        self.done += n;
        let now = Instant::now();
        if self.drawn.is_none_or(|t| now - t >= REDRAW) {
            self.drawn = Some(now);
            self.draw(false);
        }
    }

    /// The last frame, with the count the phase reached and its measured time, and the end of the line.
    pub fn finish(mut self) {
        self.draw(true);
    }

    fn draw(&mut self, finished: bool) {
        let lines = frame(
            self.phase,
            self.unit,
            self.done,
            self.total,
            self.start.elapsed(),
            finished,
        );
        let [first, second] = if self.ascii { lines.map(plain) } else { lines };
        // From the second line of the last frame to its first one.
        let back = if self.frames > 0 { "\r\x1b[A" } else { "" };
        self.frames += 1;
        // A bar that cannot be written changes nothing in the result, so the command goes on.
        let _ = write!(self.out, "{back}{first}\x1b[K\n{second}\x1b[K");
        let _ = self.out.flush();
    }
}

/// The ASCII form of a line of the bar (docs/spec/cli.md#first-screen, "Marks").
fn plain(line: String) -> String {
    line.replace('█', "#").replace('▁', ".").replace('·', "|")
}

/// One frame of the bar, as the examples of docs/spec/cli.md#output; a finished bar has no second line.
fn frame(
    phase: &str,
    unit: &str,
    done: u64,
    total: u64,
    elapsed: Duration,
    finished: bool,
) -> [String; 2] {
    let (d, t) = (u128::from(done), u128::from(total));
    let filled = if finished || total == 0 {
        WIDTH
    } else {
        (d.min(t) * WIDTH + t / 2) / t
    };
    let bar = format!(
        "{phase:<12}{}{}  ",
        "█".repeat(cells(filled)),
        "▁".repeat(cells(WIDTH - filled))
    );
    if finished {
        let count = format!("{} {unit}", thousands(done));
        return [
            format!("{bar}{count} in {}", duration(elapsed)),
            String::new(),
        ];
    }
    let ms = elapsed.as_millis();
    let rate = (d * 1000 + ms / 2).checked_div(ms).unwrap_or(0);
    let tail = match (t.saturating_sub(d) * ms).checked_div(d) {
        Some(left_ms) if elapsed >= LEFT_AFTER => format!("about {} left", minutes(left_ms)),
        _ => duration(elapsed),
    };
    [
        format!("{bar}{} of {} {unit}", thousands(done), thousands(total)),
        format!(
            "{:<12}{} % · {} {unit}/s · {tail}",
            "",
            (d * 100).checked_div(t).unwrap_or(0),
            thousands(u64::try_from(rate).unwrap_or(u64::MAX))
        ),
    ]
}

fn cells(n: u128) -> usize {
    usize::try_from(n).unwrap_or(0)
}

/// An elapsed time as docs/spec/cli.md#output writes durations: `1.8 s`, `41 s`, `6 min 12 s`, `2 h 21 min`.
fn duration(d: Duration) -> String {
    let ms = d.as_millis();
    if ms < 2_000 {
        let tenths = (ms + 50) / 100;
        format!("{}.{} s", tenths / 10, tenths % 10)
    } else if ms < 60_000 {
        format!("{} s", ms / 1000)
    } else if ms < 3_600_000 {
        let s = ms / 1000;
        format!("{} min {} s", s / 60, s % 60)
    } else {
        minutes(ms)
    }
}

/// A time in milliseconds to the nearest minute: `50 min`, `6 h 50 min`.
fn minutes(ms: u128) -> String {
    let m = (ms + 30_000) / 60_000;
    if m < 60 {
        format!("{m} min")
    } else {
        format!("{} h {} min", m / 60, m % 60)
    }
}

#[cfg(test)]
mod tests {
    use std::time::Duration;

    use super::{Bar, duration, frame, plain};

    // Property: a running bar is the two lines of the example, a finished one is one line, and each frame is drawn over
    // the last one. Source of truth: the lines of docs/spec/cli.md#output, with the elapsed time that gives their speed
    // of 3,912 events/s.
    #[test]
    fn frames_match_spec_examples() {
        let elapsed = Duration::from_secs_f64(71_204_118.0 / 3_912.0);
        let spec = concat!(env!("CARGO_MANIFEST_DIR"), "/../../docs/spec/cli.md");
        let spec = std::fs::read_to_string(spec).unwrap();
        let running = frame("events", "events", 71_204_118, 167_425_709, elapsed, false);
        assert!(spec.contains(&running.join("\n")), "{running:?}");
        let took = Duration::from_secs(3);
        let [done, second] = frame("relays", "rows", 19_286, 19_286, took, true);
        assert!(spec.contains(&format!("{done}\n")), "{done}");
        assert_eq!(second, "");

        let mut out = Vec::new();
        let mut bar = Bar::new(&mut out, "relays", "rows", 2);
        bar.add(1);
        bar.finish();
        let drawn = String::from_utf8(out).unwrap();
        assert_eq!(drawn.matches('\n').count(), 2, "{drawn}");
        assert_eq!(drawn.matches("\r\x1b[A").count(), 1, "{drawn}");
    }

    // Property: the bar of a terminal that takes ASCII only holds ASCII only. Source of truth: the marks `#` and `.` of
    // docs/spec/cli.md#first-screen.
    #[test]
    fn plain_bar() {
        let elapsed = Duration::from_secs(41);
        let lines = frame("events", "events", 1, 2, elapsed, false).map(plain);
        assert_eq!(
            lines,
            [
                "events      ########........  1 of 2 events",
                "            50 % | 0 events/s | 41 s"
            ]
        );
    }

    // Property: with the largest numbers a line has at most 80 columns. Source of truth: docs/spec/cli.md#first-screen,
    // rule 1; a count of 13 digits and a time of a year.
    #[test]
    fn bar_fits_80_columns() {
        let (most, year) = (9_999_999_999_999, Duration::from_secs(31_536_000));
        for finished in [false, true] {
            for line in frame("invariants", "partitions", most, most, year, finished) {
                assert!(line.chars().count() <= 80, "{line}");
            }
        }
    }

    // Property: before 5 minutes the bar shows the elapsed time and no time left. Source of truth: "Time left appears
    // only after 5 minutes" of docs/spec/cli.md#output.
    #[test]
    fn no_time_left_before_five_minutes() {
        let elapsed = Duration::from_secs(41);
        let [_, text] = frame("events", "events", 10, 100, elapsed, false);
        assert_eq!(text.trim_start(), "10 % · 0 events/s · 41 s");
    }

    // Property: durations in the forms of docs/spec/cli.md#output ("2 h 21 min, 41 s, 1.8 s").
    #[test]
    fn durations_in_spec_forms() {
        assert_eq!(duration(Duration::from_millis(1_800)), "1.8 s");
        assert_eq!(duration(Duration::from_secs(41)), "41 s");
        assert_eq!(duration(Duration::from_secs(372)), "6 min 12 s");
        assert_eq!(
            duration(Duration::from_secs(2 * 3600 + 21 * 60)),
            "2 h 21 min"
        );
    }
}
