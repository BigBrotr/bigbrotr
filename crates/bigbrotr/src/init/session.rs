//! The questions of `init` (docs/spec/cli.md#init): each shows what an answer costs, and a machine that does not hold the
//! answers is said at once with a narrower one. An answer that is none is asked again; nothing is written before the
//! last one.

use bigbrotr_core::Level;

use super::answers::{Answers, Draft, Which, best, since, which};
use super::{Host, disk_misfit, memory_misfit, misfits, share_text};
use crate::cli::Failure;
use crate::cli::args::InitArgs;
use crate::config::Cause;
use crate::config::size;
use crate::doc::EstimateDoc;
use crate::render::form::{
    DASH, DOT, about, about_bytes, disk_size, range, runway, text_index, thousands,
};
use crate::render::screen::{WIDTH, pad, words};

/// Prints a text; with a prompt also asks, and gives the answer, `None` at the end of the input.
pub(super) type Terminal<'a> = &'a mut dyn FnMut(&str, Option<&str>) -> Option<String>;

/// Where the default of a question ends.
const DEFAULT: usize = 75;
/// The relays of the seed list that question 1 proposes for a first try.
const TRY: usize = 20;

/// The questions that a flag has answered.
pub(super) struct Given([bool; 4]);

impl Given {
    pub(super) fn of(args: &InitArgs) -> Given {
        Given([
            args.relays.is_some() || !args.relay.is_empty(),
            args.store.is_some(),
            args.since.is_some(),
            args.memory.is_some(),
        ])
    }
}

pub(super) struct Session<'a, 't> {
    host: &'a Host<'a>,
    terminal: Terminal<'t>,
    /// The lines since the last question.
    text: String,
    /// The questions were asked once, so they are short now.
    again: bool,
}

impl<'a, 't> Session<'a, 't> {
    pub(super) fn new(host: &'a Host<'a>, terminal: Terminal<'t>) -> Session<'a, 't> {
        Session {
            host,
            terminal,
            text: "\n".to_owned(),
            again: false,
        }
    }

    pub(super) fn run(
        mut self,
        mut answers: Answers,
        mut draft: Draft,
        given: &Given,
    ) -> Result<(Answers, Draft), Failure> {
        loop {
            for (question, given) in (1..=4).zip(given.0) {
                if self.again || !given {
                    (answers, draft) = self.question(question, answers, draft)?;
                }
            }
            if !self.change(&answers, &draft)? {
                break;
            }
            self.again = true;
        }
        if !self.text.is_empty() {
            (self.terminal)(&self.text, None);
        }
        Ok((answers, draft))
    }

    /// Asks until an answer makes a valid file, then says what it gives.
    fn question(
        &mut self,
        number: u8,
        answers: Answers,
        draft: Draft,
    ) -> Result<(Answers, Draft), Failure> {
        let default = self.show(number, &answers, &draft);
        loop {
            let text = self.ask(&default)?;
            let mut next = answers.clone();
            let read = match (number, text.as_str()) {
                (4, "") => {
                    next.memory = None;
                    Ok(())
                }
                // With no seed list there is one answer.
                (1, "") if default == "3" && answers.which == Which::Discovered => {
                    self.relays("3")?.map(|which| next.which = which)
                }
                (_, "") => Ok(()),
                (1, text) => self.relays(text)?.map(|which| next.which = which),
                (2, text) => store(text).map(|level| next.store = level),
                (3, text) => since(text).map(|since| next.since = since),
                (_, text) => size::parse(text)
                    .map(|bytes| next.memory = Some(bytes))
                    .map_err(|e| e.to_string()),
            };
            // The memory of a flag is the answer to the last question; before it, the need of the new answers counts.
            let whole = Answers {
                memory: if number == 4 { next.memory } else { None },
                ..next.clone()
            };
            match read.and_then(|()| whole.draft(self.host.seeds, self.host.today)) {
                Ok(draft) => {
                    self.say(number, &next, &draft);
                    return Ok((next, draft));
                }
                Err(why) => {
                    self.bullet("  ! ", &why);
                    self.text.push_str(&prompt("?", &default));
                }
            }
        }
    }

    /// The question and its answers; gives the default.
    fn show(&mut self, number: u8, answers: &Answers, draft: &Draft) -> String {
        let seeds = self.host.seeds;
        let (long, short, default) = match number {
            1 if seeds.lines.is_empty() => (
                "? 1/4 Which relays?\n    this build has no seed list, so it reads the relays that you name\n"
                    .to_owned(),
                "    3 my own relays (URLs)".to_owned(),
                "3".to_owned(),
            ),
            1 => {
                let n = 100.min(seeds.lines.len());
                let share = seeds.lines.get(n - 1).map_or(0, |l| l.share);
                let default = match &answers.which {
                    Which::Discovered => "1",
                    Which::Seeds { .. } => "2",
                    Which::Own(_) => "3",
                };
                (
                    format!(
                        "? 1/4 Which relays?\n    \
                         1 discovered: every relay of the registry (now {} seed relays)\n    \
                         2 the best N relays of the seed list ({n} cover {} of events)\n",
                        thousands(u64::try_from(seeds.lines.len()).unwrap_or(u64::MAX)),
                        share_text(share),
                    ),
                    "    3 my own relays (URLs)".to_owned(),
                    default.to_owned(),
                )
            }
            2 => self.levels(answers),
            3 => (
                "? 3/4 How far back should history go?\n".to_owned(),
                "      all, a duration (180d), a month (2025-01), or none".to_owned(),
                answers.since.to_string(),
            ),
            _ => (
                String::new(),
                format!(
                    "? 4/4 Memory for the whole installation (need: {})",
                    size::text(draft.need())
                ),
                size::text(draft.need()),
            ),
        };
        let last = if self.again {
            match number {
                1 if seeds.lines.is_empty() => "? 1/4 Which relays?  3 my own relays",
                1 => "? 1/4 Which relays?  1 discovered · 2 the best N · 3 my own relays",
                2 => "? 2/4 What to store?  1 full · 2 lean · 3 meta · 4 nothing",
                3 => "? 3/4 How far back should history go?",
                _ => &short,
            }
        } else {
            self.text.push_str(&long);
            &short
        };
        self.text.push_str(&prompt(last, &default));
        default
    }

    /// Question 2: what each level takes at the answers so far.
    fn levels(&self, answers: &Answers) -> (String, String, String) {
        let mut lines = vec![format!(
            "{:<53}per event  a month\n",
            "? 2/4 What to store of each event?"
        )];
        let rows = [
            (
                Level::Full,
                "1 full: every field (encrypted content not stored)",
            ),
            (Level::Lean, "2 lean: no content; tags and signature stay"),
            (
                Level::Meta,
                "3 meta: id, author, kind, time; tags d, expiration",
            ),
            (Level::Skip, "4 nothing: measure relays only"),
        ];
        let mut default = 1;
        for (i, (level, what)) in rows.into_iter().enumerate() {
            if level == answers.store {
                default = i + 1;
            }
            let of = Answers {
                store: level,
                memory: None,
                ..answers.clone()
            };
            // `nothing` stores no event, so it has no size.
            let draft = of.draft(self.host.seeds, self.host.today).ok();
            let draft = draft.filter(|d| d.config.collects());
            let estimate = draft
                .as_ref()
                .and_then(|d| d.derived.estimate.as_ref().ok());
            let each = estimate.map_or(DASH.to_owned(), |e| format!("{} B", e.per_event.total()));
            let disk = estimate.and_then(|e| e.disk);
            let month = disk.map_or(DASH.to_owned(), |d| disk_size(d.month));
            lines.push(format!("    {what:<50}{each:>8}{month:>9}\n"));
        }
        let last = lines.pop().unwrap_or_default();
        (
            lines.concat(),
            last.trim_end().to_owned(),
            default.to_string(),
        )
    }

    /// The answer to question 1, with the question that `2` and `3` bring. The inner `Err` is a wrong answer.
    fn relays(&mut self, text: &str) -> Result<Result<Which, String>, Failure> {
        let seeds = self.host.seeds;
        match text {
            "1" | "2" if seeds.lines.is_empty() => Ok(best("", seeds)),
            "1" => Ok(Ok(Which::Discovered)),
            "2" => {
                let few = TRY.min(seeds.lines.len()).to_string();
                self.text
                    .push_str(&prompt("? How many of the seed list?", &few));
                let n = self.ask(&few)?;
                Ok(best(if n.is_empty() { &few } else { &n }, seeds))
            }
            "3" => {
                let mut own: Vec<bigbrotr_core::url::RelayUrl> = Vec::new();
                loop {
                    let done = if own.is_empty() {
                        ""
                    } else {
                        ", or Enter to end"
                    };
                    self.text.push_str(&format!("? A relay URL{done}: "));
                    match self.ask("")?.as_str() {
                        "" if own.is_empty() => return Ok(Err("write one URL at least".into())),
                        "" => return Ok(Ok(Which::Own(own))),
                        list if is_list(list) => self.bullet("  ! ", ONE),
                        url => match bigbrotr_core::url::reference(url) {
                            Ok(url) if own.contains(&url) => {}
                            Ok(url) => own.push(url),
                            // The rule, never the text: it can hold a password.
                            Err(why) => self.bullet("  ! ", &format!("URL rules v1: {why}")),
                        },
                    }
                }
            }
            text if is_list(text) => Ok(Err(format!("{ONE}: write 3 for more than one"))),
            text if text.contains("://") || text.contains('.') => {
                let url = bigbrotr_core::url::reference(text);
                Ok(url
                    .map(|url| Which::Own(vec![url]))
                    .map_err(|why| format!("URL rules v1: {why}")))
            }
            text => Ok(which(text, seeds).map_err(|_| {
                "write 1, 2 or 3, discovered, seeds:N, or the URL of a relay".to_owned()
            })),
        }
    }

    /// What an answer gives, and what this machine does not hold.
    fn say(&mut self, number: u8, answers: &Answers, draft: &Draft) {
        let derived = &draft.derived;
        let facts = match number {
            1 => {
                let load = &derived.load;
                let count = if load.relays == 1 { "relay" } else { "relays" };
                let mut first = format!("{} {count}", thousands(load.relays));
                if let Which::Seeds { n, .. } = answers.which {
                    let share = self.host.seeds.lines.get(n - 1).map_or(0, |l| l.share);
                    first.push_str(&format!(", {} of events (seed list)", share_text(share)));
                }
                let live = if !draft.config.collects() {
                    "only the checks of the relays".to_owned()
                } else if load.known {
                    format!("live about {} a month", about_bytes(load.live_month()))
                } else {
                    "unknown until 24 h of collection".to_owned()
                };
                vec![
                    format!("{first}{DOT}memory need {}", size::text(draft.need())),
                    format!("traffic: {live}"),
                ]
            }
            2 => self.stored(answers, draft),
            3 | 4 if !draft.config.collects() => vec!["collect does not run".to_owned()],
            3 => history(draft, self.host),
            _ => {
                let c = &derived.collect;
                let of = if c.live < derived.load.relays {
                    format!(" of {}", thousands(derived.load.relays))
                } else {
                    String::new()
                };
                vec![format!(
                    "live first: {}{of} live socket{}, then {} for history",
                    thousands(c.live),
                    if c.live == 1 && of.is_empty() {
                        ""
                    } else {
                        "s"
                    },
                    thousands(c.history_pool)
                )]
            }
        };
        for (i, fact) in facts.iter().enumerate() {
            self.bullet(if i == 0 { "  → " } else { "    " }, fact);
        }
        if let Some(short) = answers.short(self.host.seeds).filter(|_| number == 1) {
            self.bullet("  ! ", &short);
        }
        let misfit = match number {
            1 => memory_misfit(draft, draft.need(), self.host),
            3 => disk_misfit(answers, draft, self.host),
            _ => None,
        };
        if let Some(misfit) = misfit {
            self.bullet("  ! ", &misfit.sentence(false));
        }
        self.text.push('\n');
    }

    /// The level of question 2 in words, and what keeps the encrypted content.
    fn stored(&self, answers: &Answers, draft: &Draft) -> Vec<String> {
        let level = answers.store_name();
        if !draft.config.collects() {
            return vec![format!(
                "{level}{DOT}collect does not run; the census measures the relays"
            )];
        }
        let large = draft
            .derived
            .estimate
            .as_ref()
            .ok()
            .filter(|e| e.per_event.total() > e.per_event.low() && answers.kinds.is_empty());
        let large = large.map(|e| {
            let (low, total) = (e.per_event.low(), e.per_event.total());
            [
                format!(
                    "{} of the {total} B are large contents that people do not read",
                    total - low
                ),
                "to leave them out: --content-max 16KiB".to_owned(),
            ]
        });
        let large = large.into_iter().flatten();
        let encrypted = draft.config.kinds.encrypted.level;
        if encrypted == Level::Full {
            let stored = format!("{level}{DOT}the content of the encrypted kinds is stored");
            return [stored].into_iter().chain(large).collect();
        }
        if answers.store != Level::Full || !answers.kinds.is_empty() {
            return [level.to_owned()].into_iter().chain(large).collect();
        }
        let full = Answers {
            encrypted: Some(Level::Full),
            memory: None,
            ..answers.clone()
        };
        let cost = full
            .draft(self.host.seeds, self.host.today)
            .ok()
            .and_then(|d| {
                let estimate = d.derived.estimate.ok()?;
                let each = format!("{} B per event", estimate.per_event.total());
                Some(match estimate.disk {
                    Some(disk) => format!(" ({each}, {} a month)", disk_size(disk.month)),
                    None => format!(" ({each})"),
                })
            });
        let said = [
            format!("{level}{DOT}the content of the encrypted kinds is not stored"),
            format!("to keep it: --encrypted full{}", cost.unwrap_or_default()),
        ];
        said.into_iter().chain(large).collect()
    }

    /// Whether the user changes answers that do not fit.
    fn change(&mut self, answers: &Answers, draft: &Draft) -> Result<bool, Failure> {
        let misfits = misfits(answers, draft, self.host);
        if misfits.is_empty() {
            return Ok(false);
        }
        self.text
            .push_str("these answers do not fit this machine\n");
        for misfit in &misfits {
            self.bullet("  ! ", &misfit.what);
        }
        loop {
            self.text.push_str("? Change the answers? [Y/n] ");
            match self.ask("Y")?.to_ascii_lowercase().as_str() {
                "" | "y" | "yes" => return Ok(true),
                "n" | "no" => return Ok(false),
                _ => {}
            }
        }
    }

    /// The text since the last question, whose last line is the prompt, and the answer.
    fn ask(&mut self, default: &str) -> Result<String, Failure> {
        let text = std::mem::take(&mut self.text);
        let (before, prompt) = text.rsplit_once('\n').unwrap_or(("", &text));
        let mut before = before.to_owned();
        if !before.is_empty() {
            before.push('\n');
        }
        let answer = (self.terminal)(&before, Some(prompt));
        answer.ok_or_else(|| {
            Failure::usage(
                "the input ended before the last answer".into(),
                format!("nothing was written; Enter keeps the default ({default})"),
                vec!["bigbrotr init --yes".into()],
            )
        })
    }

    /// `head`, then `text` broken between its words under its first one, never between a number and its unit.
    fn bullet(&mut self, head: &str, text: &str) {
        let units = [" GB", " TB", " B", " %"];
        let text = units.iter().fold(text.to_owned(), |text, unit| {
            text.replace(unit, &unit.replace(' ', "\u{a0}"))
        });
        for (i, line) in words(&text, WIDTH - 4).iter().enumerate() {
            let head = if i == 0 { head } else { "    " };
            let line = line.replace('\u{a0}', " ");
            self.text.push_str(&format!("{head}{line}\n"));
        }
    }
}

/// `text` with the default of the question at the end of the line.
fn prompt(text: &str, default: &str) -> String {
    let default = format!("[{default}]");
    format!("{}{default} ", pad(text, DEFAULT - default.len()))
}

/// What a relay question says to a list, which the URL rules would call an invalid host name.
const ONE: &str = "one relay for each answer";

fn is_list(text: &str) -> bool {
    text.contains([' ', ',', ';', '\t']) && text.contains('.')
}

fn store(text: &str) -> Result<Level, String> {
    match text {
        "1" | "full" => Ok(Level::Full),
        "2" | "lean" => Ok(Level::Lean),
        "3" | "meta" => Ok(Level::Meta),
        "4" | "nothing" => Ok(Level::Skip),
        _ => Err("write 1, 2, 3 or 4, or full, lean, meta or nothing".into()),
    }
}

/// What question 3 gives: the size of history, the growth, and when the disk reaches the history guard.
fn history(draft: &Draft, host: &Host<'_>) -> Vec<String> {
    let disk = match draft.disk() {
        Ok(disk) => disk,
        Err(why) => return vec![format!("disk: {why}")],
    };
    let estimate = EstimateDoc::of(&draft.config, &draft.derived, None);
    let mut facts = vec![format!(
        "{} events: {} once, then {} a month",
        about(disk.history_events),
        estimate.once().unwrap_or_default(),
        range(
            disk_size(disk.month - disk.large_month),
            disk_size(disk.month)
        )
    )];
    if let Some(Ok(text)) = &draft.derived.text
        && disk.index_month > 0
    {
        let month = Some(disk.index_month);
        facts.push(text_index(disk.index_history, month, text.at_most));
    }
    if let Some(download) = &draft.derived.history_download {
        facts.push(format!("download: {}", download.total()));
        facts.push(match download.cause {
            Cause::LargestHosts => "(the largest hosts set the end)".to_owned(),
            Cause::Bandwidth => "(bandwidth can set the end)".to_owned(),
        });
    }
    if let Some(months) = host.disk.as_ref().and_then(|d| disk.months(d.free)) {
        facts.push(format!(
            "this disk reaches the history guard {}",
            runway(months)
        ));
    }
    facts
}
