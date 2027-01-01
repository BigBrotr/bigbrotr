//! The line `stop` of a command that runs long, before its first step: whether a person may stop it
//! (docs/spec/cli.md#output).

use bigbrotr_store::ops::stop::{Stop, StopState};

use super::form::word;
use super::screen::width as columns;
use crate::cli::Style;

/// The columns of a terminal (docs/spec/cli.md#first-screen).
const COLUMNS: usize = 80;
/// The column where the text starts.
const INDENT: usize = 9;

/// `stop     safe: …` on a terminal; in a pipe the state and the sentence.
pub(crate) fn stop(of: &Stop, style: &Style) -> String {
    if !style.tty {
        return format!("stop\t{}\t{}\n", word(&of.state), of.detail);
    }
    let state = match of.state {
        StopState::Safe => "safe",
        StopState::NotSafe => "do not stop",
    };
    sentence("stop", &format!("{state}: {}", of.detail))
}

/// `text` after its label, cut into lines of `COLUMNS` at its spaces.
fn sentence(label: &str, text: &str) -> String {
    let mut s = format!("{label:<INDENT$}");
    let mut width = INDENT;
    for (i, w) in text.split(' ').enumerate() {
        let chars = columns(w);
        if i > 0 && width + 1 + chars > COLUMNS {
            s.push('\n');
            s.push_str(&" ".repeat(INDENT));
            width = INDENT;
        } else if i > 0 {
            s.push(' ');
            width += 1;
        }
        s.push_str(w);
        width += chars;
    }
    s.push('\n');
    s
}
