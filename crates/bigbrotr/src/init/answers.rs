//! The answers of the four questions and of the flags, and what they give (docs/spec/config.md#questions). `draft` reads
//! them through the parser of `bigbrotr.toml`, so an answer is right exactly when its line of the file is, and every
//! number comes from the file that `init` would write.

use std::fmt::Write as _;

use bigbrotr_core::url::{Network, RelayUrl, reference};
use bigbrotr_core::{Level, shell_word};

use crate::cli::Failure;
use crate::cli::args::InitArgs;
use crate::config::estimate::Disk;
use crate::config::kinds::{Left, SearchKinds, content_max, level_name};
use crate::config::seeds::Seeds;
use crate::config::{self, Config, Derived, GB, Since, duration, kind_left, size};
use crate::date::Date;
use crate::render::form::thousands;

/// Question 1.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) enum Which {
    Discovered,
    /// The first `n` relays of the seed list, where a person `asked` for so many or more.
    Seeds {
        n: usize,
        asked: usize,
    },
    Own(Vec<RelayUrl>),
}

/// The answers and the flags that write a line of `bigbrotr.toml`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) struct Answers {
    pub(super) which: Which,
    /// Question 2: `full`, `lean` or `meta`; `skip` is the answer `nothing`.
    pub(super) store: Level,
    /// `--kinds`: numbers and ranges, sorted; empty: every kind.
    pub(super) kinds: Vec<Left>,
    /// `--encrypted`, when it is another level than `store` and `kinds` give.
    pub(super) encrypted: Option<Level>,
    /// `--content-max`; `None`: every content.
    pub(super) content_max: Option<u32>,
    pub(super) provenance: bool,
    /// `[search] kinds`; `None`: no search.
    pub(super) search: Option<SearchKinds>,
    pub(super) since: Since,
    /// `None`: the computed need.
    pub(super) memory: Option<u64>,
}

/// The answers as a checked file: its keys, and what they give.
pub(super) struct Draft {
    pub(super) config: Config,
    pub(super) derived: Derived,
}

impl Default for Answers {
    /// Enter at every question.
    fn default() -> Answers {
        Answers {
            which: Which::Discovered,
            store: Level::Full,
            kinds: Vec::new(),
            encrypted: None,
            content_max: None,
            provenance: true,
            search: Some(SearchKinds::Text),
            since: Since::All,
            memory: None,
        }
    }
}

/// `discovered` or `seeds:N`. `Err` names the flag of a URL; a URL that can hold a secret is not repeated.
pub(super) fn which(text: &str, seeds: &Seeds) -> Result<Which, String> {
    if text == "discovered" {
        return listed(seeds).map(|_| Which::Discovered);
    }
    let Some(n) = text.strip_prefix("seeds:") else {
        let url = reference(text).ok().filter(|url| !url.secret_path());
        let url = url.as_ref().map_or("wss://x", RelayUrl::as_str);
        return Err(format!(
            "--relays takes discovered or seeds:N; for a URL write --relay {url}"
        ));
    };
    best(n, seeds)
}

/// The networks that the file of `init` collects, in words.
fn networks() -> String {
    let networks: Vec<&str> = config::defaults()
        .networks
        .iter()
        .map(|n| n.as_str())
        .collect();
    networks.join(" and ")
}

/// The lines of the seed list; `Err` in a build with none.
fn listed(seeds: &Seeds) -> Result<usize, String> {
    match seeds.lines.len() {
        0 if seeds.elsewhere.is_empty() => {
            Err("this build has no seed list: name your own relays".to_owned())
        }
        0 => Err(format!(
            "the seed list has no relay on {}: name your own relays",
            networks()
        )),
        lines => Ok(lines),
    }
}

/// The best `n` relays of the seed list; all of them where it has fewer (`short`).
pub(super) fn best(n: &str, seeds: &Seeds) -> Result<Which, String> {
    let most = listed(seeds)?;
    match n.parse() {
        Ok(asked) if asked > 0 => Ok(Which::Seeds {
            n: most.min(asked),
            asked,
        }),
        _ => Err(format!(
            "the seed list has {most} relays: write how many of them, from 1 on"
        )),
    }
}

/// `all`, `none`, a day, a month, or a duration in its short or its long form.
pub(super) fn since(text: &str) -> Result<Since, String> {
    match text {
        "all" => return Ok(Since::All),
        "none" => return Ok(Since::None),
        _ => {}
    }
    if let Some(day) = Date::parse_day(text).or_else(|| Date::parse_month(text)) {
        return Ok(Since::Day(day));
    }
    duration(text).ok_or_else(|| {
        "write all, a duration such as 180d, a month such as 2025-01, a date such as 2025-01-01, or none"
            .to_owned()
    })
}

/// `--since` in its short form: `180d`.
fn since_flag(since: Since) -> String {
    match since {
        Since::Back(n, unit) => format!("{n}{}", unit.short()),
        other => other.to_string(),
    }
}

/// `0,3,30000-30099`: numbers and closed ranges, sorted, each once.
pub(super) fn kinds(text: &str) -> Result<Vec<Left>, String> {
    let mut kinds = text
        .split(',')
        .map(|kind| kind_left(kind.trim()).map_err(|why| format!("\"{}\": {why}", kind.trim())))
        .collect::<Result<Vec<Left>, String>>()?;
    kinds.sort_by_key(|k| k.span());
    kinds.dedup();
    Ok(kinds)
}

/// `text`, `all`, `off` or a list of kinds.
pub(super) fn search(text: &str) -> Result<Option<SearchKinds>, String> {
    Ok(match text {
        "off" => None,
        "text" => Some(SearchKinds::Text),
        "all" => Some(SearchKinds::All),
        list if list.starts_with(|c: char| c.is_ascii_digit()) => {
            Some(SearchKinds::List(kinds(list)?))
        }
        _ => {
            return Err(
                "write text, all, off, or a list of kinds such as 1,30000-30009".to_owned(),
            );
        }
    })
}

/// The kinds as `--kinds` takes them.
pub(super) fn kind_list(kinds: &[Left]) -> String {
    let kinds: Vec<String> = kinds
        .iter()
        .filter_map(|k| k.span())
        .map(|(a, b)| {
            if a == b {
                a.to_string()
            } else {
                format!("{a}-{b}")
            }
        })
        .collect();
    kinds.join(",")
}

impl Answers {
    /// The answers of the flags; a question without its flag has its default.
    pub(super) fn of(args: &InitArgs, seeds: &Seeds) -> Result<Answers, Failure> {
        let usage = |title: &str| {
            let title = title.to_owned();
            |why: String| Failure::usage(title, why, vec!["bigbrotr init --help".into()])
        };
        let mut answers = Answers {
            store: args.store.map_or(Level::Full, Into::into),
            provenance: args.provenance.is_none(),
            ..Answers::default()
        };
        if let Some(text) = &args.relays {
            answers.which = which(text, seeds).map_err(usage("--relays is not an answer"))?;
        }
        if !args.relay.is_empty() {
            let mut own = Vec::new();
            for url in &args.relay {
                let url = crate::cli::relay_url(url)?;
                if !own.contains(&url) {
                    own.push(url);
                }
            }
            answers.which = Which::Own(own);
        }
        if let Some(text) = &args.kinds {
            answers.kinds = kinds(text).map_err(usage("--kinds is not a list of kinds"))?;
        }
        if let Some(text) = &args.search {
            answers.search = search(text).map_err(usage("--search is not an answer"))?;
        }
        if let Some(text) = &args.since {
            answers.since = since(text).map_err(usage("--since is not an answer"))?;
        }
        if let Some(text) = &args.memory {
            let bytes = size::parse(text).map_err(|e| e.to_string());
            answers.memory = Some(bytes.map_err(usage("--memory is not a size"))?);
        }
        if let Some(text) = args.content_max.as_deref().filter(|text| *text != "none") {
            let bytes = size::parse(text).map_err(|e| e.to_string());
            let bytes =
                bytes.and_then(|b| u32::try_from(b).map_err(|_| "it is too large".to_owned()));
            answers.content_max = Some(bytes.map_err(usage("--content-max is not a size"))?);
        }
        if let Some(level) = args.encrypted {
            let level = level.into();
            answers.encrypted = Some(level).filter(|l| *l != answers.implied());
        }
        Ok(answers)
    }

    /// The level of the encrypted kinds without `--encrypted`.
    fn implied(&self) -> Level {
        match self.store {
            _ if !self.kinds.is_empty() => Level::Skip,
            Level::Meta | Level::Skip => self.store,
            _ => Level::Lean,
        }
    }

    /// `search` as `--search` takes it.
    pub(super) fn search_name(&self) -> String {
        match &self.search {
            None => "off".to_owned(),
            Some(SearchKinds::Text) => "text".to_owned(),
            Some(SearchKinds::All) => "all".to_owned(),
            Some(SearchKinds::List(list)) => kind_list(list),
        }
    }

    /// The answer to question 2 as `--store` takes it.
    pub(super) fn store_name(&self) -> &'static str {
        match self.store {
            Level::Skip => "nothing",
            level => level_name(level),
        }
    }

    /// `encrypted` as the file writes it; `None`: its default, which needs no line.
    fn encrypted(&self) -> Option<Level> {
        let level = self.encrypted.unwrap_or_else(|| self.implied());
        (self.encrypted.is_some() || level != Level::Lean).then_some(level)
    }

    /// The rules of `[collect.kinds]` but `encrypted`: the list, and the deletion and vanish requests at `full`, without
    /// which a list with a replaceable or an addressable kind shows deleted events as live. Some of the encrypted kinds
    /// are such kinds; `nothing` keeps no kind of the list. A request can end in a removal for good, so no file that
    /// `init` writes names it at `lean`, where its id proves nothing.
    pub(super) fn rules(&self) -> Vec<(Left, Level)> {
        let mut rules: Vec<_> = self.kinds.iter().map(|k| (*k, self.store)).collect();
        let stores_events =
            self.store != Level::Skip || self.encrypted.is_some_and(|level| level != Level::Skip);
        for request in [5, 62] {
            let holds = |l: &Left| l.span().is_some_and(|(a, b)| (a..=b).contains(&request));
            let is_whole = self.store == Level::Full
                && (self.kinds.is_empty() || rules.iter().any(|(l, _)| holds(l)));
            if stores_events && !is_whole {
                rules.retain(|(l, _)| *l != Left::Kind(request));
                rules.push((Left::Kind(request), Level::Full));
            }
        }
        rules.sort_by_key(|(l, _)| l.span());
        rules
    }

    /// Why the file has fewer relays than the answer asked for; `None` where it has them all.
    pub(super) fn short(&self, seeds: &Seeds) -> Option<String> {
        let Which::Seeds { n, asked } = self.which else {
            return None;
        };
        if asked <= n {
            return None;
        }
        let count = |n: usize| thousands(u64::try_from(n).unwrap_or(u64::MAX));
        let mut text = format!(
            "The file has {} relays, not {}: the seed list has no more",
            count(n),
            count(asked)
        );
        if !seeds.elsewhere.is_empty() {
            let _ = write!(text, " on {}", networks());
        }
        text.push('.');
        for (network, lines) in &seeds.elsewhere {
            let _ = write!(text, " On {network} it has {}: ", count(*lines));
            let _ = match network {
                Network::Clearnet | Network::Tor => write!(
                    text,
                    "to read them, add \"{network}\" to networks in [collect] and their URLs to relays."
                ),
                Network::I2p | Network::Loki => {
                    write!(text, "this release does not read that network.")
                }
            };
        }
        Some(text)
    }

    /// The URLs of a listed answer, in the order of the file.
    pub(super) fn urls<'a>(&'a self, seeds: &'a Seeds) -> Vec<&'a str> {
        match &self.which {
            Which::Discovered => Vec::new(),
            Which::Seeds { n, .. } => seeds
                .lines
                .iter()
                .take(*n)
                .map(|l| l.url.as_str())
                .collect(),
            Which::Own(own) => own.iter().map(RelayUrl::as_str).collect(),
        }
    }

    /// The keys that the answers set, as TOML; `memory` in bytes of a whole GB.
    fn keys(&self, seeds: &Seeds, memory: u64) -> String {
        let mut text = "[collect]\n".to_owned();
        let relays = match self.which {
            Which::Discovered => "\"discovered\"".to_owned(),
            _ => serde_json::Value::from(self.urls(seeds)).to_string(),
        };
        let _ = writeln!(text, "relays = {relays}\nsince = \"{}\"", self.since);
        let default = if self.kinds.is_empty() {
            self.store
        } else {
            Level::Skip
        };
        let _ = writeln!(text, "default = \"{}\"", level_name(default));
        if !self.provenance {
            text.push_str("provenance = \"off\"\n");
        }
        if self.content_max.is_some() {
            let _ = writeln!(text, "content_max = \"{}\"", content_max(self.content_max));
        }
        text.push_str("[collect.kinds]\n");
        if let Some(level) = self.encrypted() {
            let _ = writeln!(text, "encrypted = \"{}\"", level_name(level));
        }
        for (left, level) in self.rules() {
            let _ = writeln!(text, "{} = \"{}\"", left.key(), level_name(level));
        }
        match &self.search {
            None => text.push_str("[search]\nenabled = false\n"),
            Some(SearchKinds::Text) => {}
            Some(kinds) => {
                let _ = writeln!(text, "[search]\nkinds = {kinds}");
            }
        }
        let _ = writeln!(text, "[resources]\nmemory = \"{}\"", size::text(memory));
        text
    }

    /// The file of these answers, checked. `Err` is the rule that an answer breaks.
    pub(super) fn draft(&self, seeds: &Seeds, today: Date) -> Result<Draft, String> {
        let read = |memory: u64| {
            let checked = config::check_text(self.keys(seeds, memory), today, seeds);
            match checked.valid {
                Some((config, derived)) => Ok(Draft { config, derived }),
                None => Err(self.masked(checked.errors.first().map_or("", |f| f.message.as_str()))),
            }
        };
        // No answer but the memory depends on the memory, so any size that holds them all gives the need.
        match self.memory {
            Some(memory) => read(memory),
            None => read(read(1_000_000 * GB)?.need()),
        }
    }

    /// `--relays` and the other flags of the answers that differ from their default, each a word of a shell. A relay
    /// with a secret path is left out.
    pub(super) fn flags(&self, draft: &Draft) -> Vec<String> {
        let mut flags = Vec::new();
        let mut flag = |name: &str, value: &str| {
            flags.push(name.to_owned());
            flags.push(shell_word(value).into_owned());
        };
        match &self.which {
            Which::Discovered => {}
            Which::Seeds { n, .. } => flag("--relays", &format!("seeds:{n}")),
            Which::Own(own) => {
                for url in own {
                    flag("--relay", &url.shown());
                }
            }
        }
        if self.store != Level::Full {
            flag("--store", self.store_name());
        }
        if !self.kinds.is_empty() {
            flag("--kinds", &kind_list(&self.kinds));
        }
        if let Some(level) = self.encrypted {
            flag("--encrypted", level_name(level));
        }
        if self.content_max.is_some() {
            flag("--content-max", &content_max(self.content_max));
        }
        if !self.provenance {
            flag("--provenance", "off");
        }
        if self.search != Some(SearchKinds::Text) {
            flag("--search", &self.search_name());
        }
        if self.since != Since::All {
            flag("--since", &since_flag(self.since));
        }
        if draft.derived.memory != draft.need() {
            flag("--memory", &size::text(draft.derived.memory));
        }
        flags
    }

    /// `text` without the secret path of a relay.
    fn masked(&self, text: &str) -> String {
        let Which::Own(own) = &self.which else {
            return text.to_owned();
        };
        own.iter()
            .filter(|url| url.secret_path())
            .fold(text.to_owned(), |text, url| {
                text.replace(url.as_str(), &url.shown())
            })
    }

    /// Whether a relay of the answer has a secret path, which no text but the list of the file shows.
    pub(super) fn has_secret(&self) -> bool {
        matches!(&self.which, Which::Own(own) if own.iter().any(RelayUrl::secret_path))
    }
}

impl Draft {
    /// The default of question 4: the computed need in whole GB, at least the smallest supported memory.
    pub(super) fn need(&self) -> u64 {
        super::whole_gb(self.derived.memory_need())
    }

    /// The numbers of the disk; `Err` says why there are none.
    pub(super) fn disk(&self) -> Result<&Disk, &str> {
        match &self.derived.estimate {
            Ok(estimate) => estimate
                .disk
                .as_ref()
                .ok_or("unknown until 24 h of collection"),
            Err(why) => Err(why),
        }
    }
}
