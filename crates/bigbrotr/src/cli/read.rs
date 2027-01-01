//! The arguments of the read commands: `coverage`, `kinds` and `rank`.

use bigbrotr_core::kinds::Family;
use bigbrotr_core::time::DayOrMonth;
use bigbrotr_store::ops::page::Page;
use clap::ValueEnum;
use clap::builder::{PossibleValuesParser, TypedValueParser};

use super::Failure;
use super::args::{Network, State, parse_month};
use crate::date::Date;

/// `rank [<pubkey>]`, or `rank --from <key>` (docs/spec/cli.md#rank).
#[derive(clap::Args, Debug)]
#[command(mut_arg("limit", |limit| limit
    .value_parser(clap::value_parser!(u16).range(1..=1000))
    .help("Rows of one page, 1 to 500, or to 1000 with --from (default 100)")))]
pub(crate) struct RankArgs {
    /// One key with the run: hex, npub1… or nprofile1…
    #[arg(value_name = "PUBKEY")]
    pub(crate) pubkey: Option<String>,
    /// Estimate the ranking from this key: 1,000,000 walks over the follows of the run
    #[arg(long, value_name = "KEY", conflicts_with_all = ["pubkey", "min_rank", "cursor", "all"])]
    pub(crate) from: Option<String>,
    /// Only the keys with this rank or more, 0 to 100
    #[arg(long, value_name = "N", value_parser = clap::value_parser!(u8).range(0..=100))]
    pub(crate) min_rank: Option<u8>,
    /// Refused: a ranking keeps its last state only
    #[arg(long, value_name = "DAY", value_parser = parse_insert_day, hide = true)]
    pub(crate) as_of: Option<Date>,
    #[command(flatten)]
    pub(crate) page: Page,
}

/// `coverage`: the filters of `GET /v1/coverage` (docs/spec/api.md#res-coverage).
#[derive(clap::Args, Debug)]
pub(crate) struct CoverageArgs {
    /// One row per relay, or one row per month
    #[arg(long, value_enum, default_value_t = By::Relay)]
    pub(crate) by: By,
    /// One relay
    #[arg(long, value_name = "URL")]
    pub(crate) relay: Option<String>,
    /// Networks, comma-separated
    #[arg(long, value_enum, value_delimiter = ',')]
    pub(crate) network: Vec<Network>,
    /// State words, comma-separated
    #[arg(long, value_enum, value_delimiter = ',')]
    pub(crate) state: Vec<State>,
    #[command(flatten)]
    pub(crate) range: Range,
    #[command(flatten)]
    pub(crate) page: Page,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, ValueEnum)]
pub(crate) enum By {
    Relay,
    Month,
}

#[derive(clap::Args, Debug)]
pub(crate) struct Range {
    /// The first created_at: a day YYYY-MM-DD or a month YYYY-MM (UTC)
    #[arg(long, value_name = "D", value_parser = DayOrMonth::parse)]
    pub(crate) since: Option<DayOrMonth>,
    /// The last created_at: a day or a month, to its end
    #[arg(long, value_name = "D", value_parser = DayOrMonth::parse)]
    pub(crate) until: Option<DayOrMonth>,
    /// One month YYYY-MM, in place of --since and --until
    #[arg(long, value_name = "M", value_parser = parse_month, conflicts_with_all = ["since", "until"])]
    pub(crate) month: Option<Date>,
}

/// The form of a list as a file, in place of the text and of `--json`.
#[derive(clap::Args, Debug, Default)]
pub(crate) struct AsFile {
    /// One row per item as CSV, under one header
    #[arg(long, value_enum, value_name = "FORM")]
    pub(crate) format: Option<FileForm>,
}

impl AsFile {
    /// Whether the list is asked as CSV, with `--json` or not.
    pub(crate) fn is_csv(&self, json: bool) -> Result<bool, Failure> {
        if json && self.format.is_some() {
            return Err(Failure::usage(
                "--format csv and --json are two forms of one list".into(),
                "a command prints one form".into(),
                vec!["leave out one of the two".into()],
            ));
        }
        Ok(self.format == Some(FileForm::Csv))
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, ValueEnum)]
pub(crate) enum FileForm {
    Csv,
}

fn parse_insert_day(text: &str) -> Result<Date, String> {
    Date::parse_day(text).ok_or_else(|| format!("\"{text}\" is not an insert day YYYY-MM-DD"))
}

#[derive(clap::Args, Debug)]
pub(crate) struct Kinds {
    /// Kinds, comma-separated
    #[arg(long, value_name = "KIND", value_delimiter = ',')]
    pub(crate) kinds: Vec<u16>,
}

#[derive(clap::Args, Debug)]
pub(crate) struct Families {
    /// The kinds of these families, comma-separated
    #[arg(long, value_name = "FAMILY", value_delimiter = ',', conflicts_with = "kinds", value_parser = family())]
    pub(crate) family: Vec<Family>,
}

fn family() -> impl TypedValueParser<Value = Family> {
    let words = PossibleValuesParser::new(Family::ALL.map(Family::as_str));
    words.try_map(|word| {
        let family = Family::ALL.into_iter().find(|f| f.as_str() == word);
        family.ok_or("not a family")
    })
}

/// `kinds`: the registry, or the kinds asked for.
#[derive(clap::Args, Debug)]
pub(crate) struct KindsArgs {
    #[command(flatten)]
    pub(crate) kinds: Kinds,
    #[command(flatten)]
    pub(crate) families: Families,
}
