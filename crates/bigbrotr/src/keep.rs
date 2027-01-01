//! What the record keeps. The store has the rule in force; `[keep]` of bigbrotr.toml is a wish, and one that takes
//! something away waits there for a person, who says yes to it with `bigbrotr keep`.

use std::collections::BTreeMap;
use std::io::IsTerminal;

use bigbrotr_core::clock;
use bigbrotr_core::keep::Keep;
use bigbrotr_jobs::stats::counts;
use bigbrotr_store::door;
use bigbrotr_store::upkeep::fit;
use bigbrotr_store::upkeep::keep::{self, AtSize, Goes, Seen, Taken};
use bigbrotr_store::upkeep::wish::Takes;
use bigbrotr_store::{Error, Store, partition};
use schemars::JsonSchema;
use serde::Serialize;

use crate::cli::{Action, Failure, Global, Out, Style};
use crate::login::User;
use crate::render::form::{count, hour_minute, size as disk};
use crate::render::screen::Screen;
use crate::settings::{APPLY, File, events, kinds, size};

pub(crate) const COMMAND: &str = "bigbrotr keep";
/// What a change that takes something away waits for, in `bigbrotr.status/1`.
pub(crate) const YES: &str = "your yes";
/// The column of a text after its label.
const AT: usize = 12;

/// Takes the rule that the file asks for, before the role stores or removes anything.
pub(crate) async fn take(store: &Store, file: &Keep) -> Result<(), Error> {
    match keep::take(store, file, clock::now()).await? {
        Taken::Same => {}
        Taken::InForce => tracing::info!("[keep] of the file is in force"),
        Taken::Waits(_, takes, _) => tracing::warn!(
            takes = words(&takes).join(", and "),
            "[keep] of the file takes something away, so the rule before it stays in force; bigbrotr keep shows what \
             would go, and asks"
        ),
    }
    Ok(())
}

/// What goes by `takes`, each in words that follow "remove".
pub(crate) fn words(takes: &Takes) -> Vec<String> {
    let kinds = |runs: &[std::ops::RangeInclusive<u16>]| {
        let names: Vec<String> = runs
            .iter()
            .map(|run| match run.start() == run.end() {
                true => run.start().to_string(),
                false => format!("{}-{}", run.start(), run.end()),
            })
            .collect();
        let noun = match runs {
            [one] if one.start() == one.end() => "kind",
            _ => "kinds",
        };
        format!("{noun} {}", crate::render::form::few(names.into_iter(), 6))
    };
    [
        takes.events.then(|| "older events".to_owned()),
        (!takes.kinds.is_empty()).then(|| format!("the events of {}", kinds(&takes.kinds))),
        takes.text.then(|| "the text of older events".to_owned()),
        takes.long_text.then(|| "the longest texts".to_owned()),
        (!takes.text_of.is_empty())
            .then(|| format!("the text of the events of {}", kinds(&takes.text_of))),
    ]
    .into_iter()
    .flatten()
    .collect()
}

#[derive(clap::Args, Clone, Debug)]
pub(crate) struct KeepArgs {
    /// Say yes in a script: the code that bigbrotr keep shows for this change
    #[arg(long, value_name = "CODE")]
    confirm: Option<String>,
}

/// `bigbrotr.keep/1`: what the record keeps, and what bigbrotr.toml would change of it.
#[derive(Debug, Serialize, JsonSchema)]
pub(crate) struct KeepDoc {
    format: Format,
    ok: bool,
    in_force: Rule,
    /// What bigbrotr.toml asks for, as the last `apply` read it.
    file: Rule,
    /// The month that the rule in force takes next; `null`: none that is known.
    next: Option<Next>,
    /// What the file would take away; `null`: nothing waits for a yes.
    waits: Option<Waits>,
    /// What does not come out as the size of the file says.
    warnings: Vec<String>,
}

#[derive(Debug, Serialize, JsonSchema)]
enum Format {
    #[serde(rename = "bigbrotr.keep/1")]
    V1,
}

/// The table `[keep]`, in the words of the file.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, JsonSchema)]
struct Rule {
    events: String,
    text: String,
    text_max: String,
    /// How whole each kind, range or group is stored; `others` is every kind that no line names.
    kinds: BTreeMap<String, String>,
}

#[derive(Debug, Serialize, JsonSchema)]
struct Next {
    /// `YYYY-MM`.
    month: String,
    /// The first day on which it can go.
    day: String,
}

/// A change that waits. The numbers are those of `counted_ms`: the record goes on, and is counted again at the yes.
#[derive(Debug, Serialize, JsonSchema)]
struct Waits {
    /// What says yes to exactly this change of exactly this rule.
    code: String,
    takes: Vec<String>,
    counted_ms: i64,
    /// The months that go whole.
    months: Vec<Month>,
    /// The events that go out of other months.
    events: u64,
    /// The events that lose their text, and its bytes as it came in.
    texts: u64,
    text_bytes: u64,
}

#[derive(Debug, Serialize, JsonSchema)]
struct Month {
    /// `YYYY-MM`.
    month: String,
    events: u64,
    /// On the disk.
    bytes: u64,
}

impl Rule {
    fn of(keep: &Keep) -> Rule {
        let kinds = kinds::lines(&keep.kinds, keep.others);
        Rule {
            events: events::word(keep.events),
            text: events::word_of(keep.text),
            text_max: keep
                .text_max
                .map_or_else(|| "none".to_owned(), |most| size::text(most.into())),
            kinds: kinds.map(|(name, word)| (name, word.to_owned())).collect(),
        }
    }

    /// Each setting with its value.
    fn lines(&self) -> Vec<(String, &str)> {
        let own = [
            ("events", &self.events),
            ("text", &self.text),
            ("text_max", &self.text_max),
        ];
        let own = own.map(|(name, value)| (name.to_owned(), value.as_str()));
        let kinds = self.kinds.iter().map(|(name, word)| match name.as_str() {
            "others" => ("other kinds".to_owned(), word.as_str()),
            name if name.starts_with(|c: char| c.is_ascii_digit()) => {
                (format!("kind {name}"), word.as_str())
            }
            name => (name.to_owned(), word.as_str()),
        });
        own.into_iter().chain(kinds).collect()
    }
}

impl KeepDoc {
    fn of(seen: &Seen, file: &Keep, counted_ms: i64) -> KeepDoc {
        let waits = match (&seen.taken, &seen.goes) {
            (Taken::Waits(wish, takes, _), Some(goes)) => {
                Some(Waits::of(&wish.code, takes, goes, counted_ms))
            }
            _ => None,
        };
        KeepDoc {
            format: Format::V1,
            ok: true,
            in_force: Rule::of(&seen.in_force.keep),
            file: Rule::of(file),
            next: seen.next.map(|(month, day)| Next {
                month: partition::name(month.value()),
                day: day.to_string(),
            }),
            waits,
            warnings: seen.at_size.iter().flat_map(size_warnings).collect(),
        }
    }
}

impl Waits {
    fn of(code: &str, takes: &Takes, goes: &Goes, counted_ms: i64) -> Waits {
        let months = goes.months.iter().map(|old| Month {
            month: partition::name(old.month.value()),
            events: old.events,
            bytes: old.bytes,
        });
        Waits {
            code: code.to_owned(),
            takes: words(takes),
            counted_ms,
            months: months.collect(),
            events: goes.events,
            texts: goes.texts,
            text_bytes: goes.text_bytes,
        }
    }

    /// What goes, each on a line.
    fn lines(&self, style: &Style) -> Vec<String> {
        let months = match self.months.as_slice() {
            [] => None,
            [first, rest @ ..] => {
                let span = rest.last().map_or_else(
                    || format!("the month {}", first.month),
                    |last| {
                        let n = self.months.len();
                        format!("{n} months, {} to {}", first.month, last.month)
                    },
                );
                let events = self.months.iter().map(|m| m.events).sum();
                let bytes = self.months.iter().map(|m| m.bytes).sum();
                Some(format!(
                    "{span}: about {} events, {} on the disk",
                    count(style, events),
                    disk(bytes)
                ))
            }
        };
        let other = if self.months.is_empty() {
            "events"
        } else {
            "events of other months"
        };
        let lines = [
            months,
            (self.events > 0).then(|| format!("about {} {other}", count(style, self.events))),
            (self.texts > 0).then(|| {
                format!(
                    "the text of about {} events, {} as it came in",
                    count(style, self.texts),
                    disk(self.text_bytes)
                )
            }),
        ];
        let lines: Vec<String> = lines.into_iter().flatten().collect();
        if lines.is_empty() {
            vec!["nothing of what is stored now; it holds for what comes".to_owned()]
        } else {
            lines
        }
    }
}

/// A size that frees no more, or that stops history before a month goes.
fn size_warnings(at: &AtSize) -> Vec<String> {
    let mut said = Vec::new();
    if at.above > 0 {
        said.push(format!(
            "the record stays {} above the size in events, as the newest 3 months never go for a size",
            disk(at.above)
        ));
    }
    if at.free < at.history_stops {
        said.push(format!(
            "at the size in events {} of the disk is free, and the download of the past stops at {}: a smaller size \
             lets it go on",
            disk(at.free),
            disk(at.history_stops)
        ));
    }
    said
}

pub(crate) fn command(args: &KeepArgs, global: &Global, out: &Out) -> u8 {
    let without = "what it asks to keep is not known";
    let (settings, _) = match crate::read_settings(global, out, without) {
        Ok(read) => read,
        Err(code) => return code,
    };
    let file = settings.keep.rule();
    let own = File::read(&global.own());
    let is_applied = own.is_missing || own.settings.keep.rule() == file;
    let done = crate::with_store(User::Admin, out, async |store| {
        let failed = |e| Failure::store(&e);
        let folder = crate::machine::disk_folder();
        let store = store.with_disk(folder.as_deref()).await.map_err(failed)?;
        let code = match &args.confirm {
            Some(code) => match keep::take(&store, &file, clock::now())
                .await
                .map_err(failed)?
            {
                Taken::Waits(wish, ..) if wish.code != *code => return Err(another()),
                Taken::Waits(wish, ..) => Some(wish.code),
                Taken::Same | Taken::InForce => None,
            },
            None => {
                let doc = shown(&store, &settings).await?;
                let asks = std::io::stdin().is_terminal() && !out.json();
                let Some(waits) = doc.waits.as_ref().filter(|_| asks) else {
                    return Ok((doc, None));
                };
                let action = Action {
                    title: "keep",
                    effect: "removes for good what the new rule does not keep",
                    command: COMMAND,
                    name: &waits.code,
                    also: None,
                    asks: &format!("the code {}", waits.code),
                };
                action.ask(out, |style| text(&doc, None, is_applied, style))?;
                Some(waits.code.clone())
            }
        };
        if let Some(code) = &code
            && !keep::yes(&store, code, clock::now())
                .await
                .map_err(failed)?
        {
            return Err(another());
        }
        let new = match code {
            Some(_) => Some(Begins::of(&store).await?),
            None => None,
        };
        Ok((shown(&store, &settings).await?, new))
    });
    match done {
        Ok((doc, new)) => out.document(&doc, |style| text(&doc, new, is_applied, style)),
        Err(code) => code,
    }
}

async fn shown(store: &Store, settings: &crate::settings::Settings) -> Result<KeepDoc, Failure> {
    let (file, now) = (settings.keep.rule(), clock::now());
    let seen = keep::see(store, &file, settings.machine.disk_free, now).await;
    let seen = seen.map_err(|e| Failure::store(&e))?;
    Ok(KeepDoc::of(&seen, &file, bigbrotr_core::unix_ms(now)))
}

/// The code is not that of the change that waits: the file or the rule in force is another one since.
fn another() -> Failure {
    Failure::usage(
        "this code is for another change".to_owned(),
        "a code says yes to one change of one rule, and that is not what the file asks for now; nothing was removed"
            .to_owned(),
        vec![COMMAND.to_owned()],
    )
}

/// When what the rule does not keep begins to go, once a person said yes to it.
#[derive(Clone, Copy, Debug)]
enum Begins {
    Now,
    /// Some of it came in since the last count.
    AfterCount,
}

impl Begins {
    async fn of(store: &Store) -> Result<Begins, Failure> {
        let (rule, _) = door::rule(store).await.map_err(|e| Failure::store(&e))?;
        let lacks = counts::lacks(store).await.map_err(|e| match e {
            bigbrotr_jobs::Error::Store(e) => Failure::store(&e),
            e => Failure::internal("the last count was not read".to_owned(), e.to_string()),
        })?;
        let waits = fit::waits(store, &rule, lacks).await;
        Ok(match waits.map_err(|e| Failure::store(&e))? {
            true => Begins::AfterCount,
            false => Begins::Now,
        })
    }
}

/// `new`: a person has just said yes.
fn text(doc: &KeepDoc, new: Option<Begins>, is_applied: bool, style: &Style) -> String {
    let mut screen = Screen::new(style, AT);
    match (&doc.waits, new) {
        (Some(_), _) => screen.answer::<&str>(
            "bigbrotr.toml asks to keep less than the record has; nothing goes before you say yes",
            &[],
        ),
        (None, Some(begins)) => {
            screen.done(
                true,
                "this is the rule now; what it does not keep goes, a part at a time",
            );
            if let Begins::AfterCount = begins {
                screen.text(
                    "note  ",
                    "what came in since the last count goes after the next one, which begins after midnight UTC",
                );
            }
        }
        (None, None) => screen.answer::<&str>("the record is kept as bigbrotr.toml says", &[]),
    }
    let (old, new) = (doc.in_force.lines(), doc.file.lines());
    let was = |name: &str| old.iter().find(|(had, _)| had == name).map(|(_, v)| *v);
    let others = |rule: &Rule| rule.kinds.get("others").cloned().unwrap_or_default();
    for (name, value) in &new {
        let old = was(name).map_or_else(|| others(&doc.in_force), str::to_owned);
        let value = match old == *value {
            true => old,
            false => format!("{old} → {value}"),
        };
        screen.row(name, &[vec![value]]);
    }
    for (name, value) in &old {
        if !new.iter().any(|(has, _)| has == name) {
            let value = format!("{value} → {}", others(&doc.file));
            screen.row(name, &[vec![value]]);
        }
    }
    if let Some(next) = &doc.next {
        let when = format!("{}, on {} at the earliest", next.month, next.day);
        screen.row("next goes", &[vec![when]]);
    }
    if let Some(waits) = &doc.waits {
        let mut lines = waits.lines(style).into_iter().map(|line| vec![line]);
        let lines: Vec<Vec<String>> = lines.by_ref().collect();
        screen.row("would go", &lines);
        let at = format!(
            "at {} UTC, and once more at the yes",
            hour_minute(waits.counted_ms)
        );
        screen.row("counted", &[vec![at]]);
    }
    for warning in &doc.warnings {
        screen.text("note  ", warning);
    }
    if !is_applied {
        let note = format!(
            "[keep] in bigbrotr.toml has changed since the last {APPLY}, which brings it here"
        );
        screen.text("note  ", &note);
    }
    if let Some(waits) = &doc.waits {
        screen.row(
            "to say yes",
            &[vec![format!("{COMMAND} --confirm={}", waits.code)]],
        );
    }
    screen.end()
}
