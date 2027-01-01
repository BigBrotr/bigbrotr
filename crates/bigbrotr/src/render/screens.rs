//! The terminal and the pipe of the tests.
#![allow(clippy::unwrap_used)]

use crate::cli::Style;

pub(crate) const TTY: Style = Style {
    tty: true,
    color: false,
    quiet: false,
    detail: false,
    cite: false,
    width: 80,
};
pub(crate) const PIPE: Style = Style { tty: false, ..TTY };
