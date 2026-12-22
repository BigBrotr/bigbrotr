//! The page arguments of every command that prints a list (docs/spec/cli.md#command-tree): one spelling and one
//! meaning, for the lists of this crate and for those of the binary.

use clap::builder::NonEmptyStringValueParser;

/// `--limit`, `--cursor` and `--all` (docs/spec/api.md#conventions: 100 rows by default, at most 500).
#[derive(clap::Args, Clone, Debug, Default)]
pub struct Page {
    /// Rows of one page, 1 to 500 (default 100)
    #[arg(long, value_parser = clap::value_parser!(u16).range(1..=500))]
    pub limit: Option<u16>,
    /// The next value of the page before
    // An empty value is a script whose page before had no `next`: never the first page again.
    #[arg(long, value_parser = NonEmptyStringValueParser::new())]
    pub cursor: Option<String>,
    /// Every row, page after page; with --json one page per line
    #[arg(long, conflicts_with = "cursor")]
    pub all: bool,
}

impl Page {
    /// The rows of one page.
    pub fn rows(&self) -> usize {
        self.limit.map_or(100, usize::from)
    }
}
