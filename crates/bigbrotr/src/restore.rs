//! `bigbrotr restore`: which installations and nights are at a target, and one of them into the empty engines of this one.
//! The command brings back the small tables and the settings; the role `maintain` brings the events after it, month by
//! month, and goes on after any stop.

mod publication;

use std::io::IsTerminal;
use std::path::Path;

use bigbrotr_core::shell_word;
use bigbrotr_store::save::{self, Nights, Restore, RestorePlan, Target};
use bigbrotr_store::{Error, Store};
use schemars::JsonSchema;
use serde::Serialize;

use crate::backup::{line, number};
use crate::cli::{Action, Confirm, Failure, Out, RestoreArgs, Style};
use crate::init::of_this_machine;
use crate::install::FILE;
use crate::login::User;
use crate::render::form::{bytes, count, counted, few};
use crate::settings::{File, write};

/// `bigbrotr.restore/1`: what is at the target, and what of it came back.
#[derive(Debug, Serialize, JsonSchema)]
pub(crate) struct RestoreDoc {
    format: RestoreFormat,
    ok: bool,
    target: String,
    /// Every installation at the target, with the nights that can come back.
    installations: Vec<Nights>,
    /// The night that comes back; null when nothing says which one.
    plan: Option<RestorePlan>,
    /// Whether it was begun: then the small tables are back, and maintain brings the events.
    begun: bool,
    /// Where the settings of the backup stand now; null when it was not begun.
    settings: Option<String>,
    /// The settings that are those of this machine, and not of the backup, as `machine.data`.
    kept: Vec<String>,
    /// What this installation does not publish until a person turns it on again: the one that made the backup can still
    /// publish with the same key.
    publication_off: Vec<String>,
}

#[derive(Debug, Serialize, JsonSchema)]
enum RestoreFormat {
    #[serde(rename = "bigbrotr.restore/1")]
    V1,
}

pub(crate) fn command(args: &RestoreArgs, out: &Out) -> u8 {
    let done = crate::with_store(User::Admin, out, async |store| {
        let failed = |e: Error| Failure::store(&e);
        let target = match &args.target {
            Some(named) => save::target_of(named).map(Some),
            // It can be on the disk of the data: nothing is written there.
            None => save::target(None),
        };
        let target = target.and_then(|t| t.ok_or(Error::NoBackupTarget));
        let target = target.map_err(failed)?;
        let store = store
            .on_disk(crate::machine::disk_folder().as_deref())
            .await
            .map_err(failed)?;
        act(args, &store, &target, out).await
    });
    done.unwrap_or_else(|code| code)
}

async fn act(args: &RestoreArgs, store: &Store, target: &Target, out: &Out) -> Result<u8, Failure> {
    let failed = |e: Error| Failure::store(&e);
    let installations = save::nights(target).await.map_err(failed)?;
    let mut doc = RestoreDoc {
        format: RestoreFormat::V1,
        ok: true,
        target: target.shown().to_owned(),
        installations,
        plan: None,
        begun: false,
        settings: None,
        kept: Vec::new(),
        publication_off: Vec::new(),
    };
    let of = match (&args.of, doc.installations.as_slice()) {
        (Some(of), _) => of.clone(),
        (None, [one]) => one.installation.clone(),
        // Nothing says which one.
        (None, _) => return Ok(out.document(&doc, |style| text(&doc, style))),
    };
    out.step(|_| line("read", "the night, every file of it"));
    let found = Restore::find(store, target, &of, args.to)
        .await
        .map_err(failed)?;
    let (night, asks) = (found.plan.night.to_string(), args.confirm.is_none());
    doc.plan = Some(found.plan.clone());
    if asks && !std::io::stdin().is_terminal() {
        return Ok(out.document(&doc, |style| text(&doc, style)));
    }
    let command = match &args.target {
        Some(url) => format!(
            "bigbrotr restore {} --of {of} --to {night}",
            shell_word(url)
        ),
        None => format!("bigbrotr restore --of {of} --to {night}"),
    };
    let action = Action {
        title: "restore",
        effect: "fills this installation from a backup",
        command: &command,
        name: &night,
        also: None,
        asks: "the night",
    };
    match action.confirm(args.confirm.as_deref())? {
        Confirm::Given => {}
        Confirm::Ask => action.ask(out, |style| text(&doc, style))?,
    }
    // First the settings: once it is begun, no second `restore` would write them.
    for (name, bytes) in &found.settings {
        if name == FILE {
            let text = String::from_utf8_lossy(bytes).into_owned();
            let (file, kept, off) = placed(text, &night, args.target.as_deref())?;
            (doc.settings, doc.kept) = (Some(file), kept);
            doc.publication_off = off.into_iter().map(str::to_owned).collect();
        }
    }
    found.begin(store, target).await.map_err(failed)?;
    doc.begun = true;
    Ok(out.document(&doc, |style| text(&doc, style)))
}

/// Writes the settings `text` of the backup of `night`, which was read at `from` when a person named it: in a folder of
/// `init --restore` in the place of the file that waits, with what is of this machine; else beside the file that is there,
/// which a person compares first. It says where, which of them are those of this machine, and the publications that are
/// off now.
fn placed(
    mut text: String,
    night: &str,
    from: Option<&str>,
) -> Result<(String, Vec<String>, Vec<&'static str>), Failure> {
    let here = Path::new(FILE);
    let own = std::fs::read_to_string(here).unwrap_or_default();
    let kept = of_this_machine(&own, from);
    let waits = kept.is_some();
    let kept = kept.unwrap_or_default();
    let there = File::parse(here, text.clone()).settings;
    for (row, value) in &kept {
        if (row.write)(&there) != *value {
            text = write::put(&text, row, value);
        }
    }
    let kept: Vec<String> = kept.iter().map(|(row, _)| row.path()).collect();
    let (text, off) = publication::off(&text, night, &kept);
    let file = match waits || own == text || !here.exists() {
        true => FILE.to_owned(),
        false => format!("{FILE}.restored"),
    };
    std::fs::write(&file, text).map_err(|e| {
        Failure::config(
            format!("the settings of the backup cannot be written to {file}"),
            format!("{e}; nothing was restored"),
            Vec::new(),
        )
    })?;
    Ok((file, kept, off))
}

fn text(doc: &RestoreDoc, style: &Style) -> String {
    let mut s = line("target", &doc.target);
    if doc.installations.is_empty() {
        return s + "no night of any installation is there\n";
    }
    for of in &doc.installations {
        let (newest, oldest) = (of.nights.first(), of.nights.last());
        let nights = counted(style, number(of.nights.len()), "night", "nights");
        let days = newest
            .zip(oldest)
            .map_or_else(String::new, |(newest, oldest)| {
                if newest == oldest {
                    format!("{newest}")
                } else {
                    format!("{oldest} to {newest}")
                }
            });
        s += &line("has", &format!("{}: {nights}, {days}", of.installation));
    }
    let Some(plan) = &doc.plan else {
        return s + "one of them comes back with: bigbrotr restore --of <installation>\n";
    };
    s += &line(
        "night",
        &format!("{}, with every day up to {}", plan.night, plan.last),
    );
    if let Some((held, events)) = plan.held.zip(plan.events) {
        let (held, events) = (
            count(style, held),
            counted(style, events, "event", "events"),
        );
        let of = format!("{held} of the {events} that the old installation had are in this backup");
        s += &line("events", &of);
    }
    s += &line(
        "loads",
        &format!(
            "{} and {}, {}",
            counted(style, plan.months, "month", "months"),
            counted(style, plan.days, "day", "days"),
            bytes(plan.bytes)
        ),
    );
    let needs = plan
        .record_bytes
        .map_or_else(String::new, |b| format!("{} on its disk, ", bytes(b)));
    s += &line("room", &format!("{needs}{} free here", bytes(plan.free)));
    if !plan.damaged.is_empty() {
        s += &line("damaged", &few(plan.damaged.iter().cloned(), 5));
    }
    if !doc.begun {
        return s;
    }
    if let Some(file) = &doc.settings {
        s += &line("settings", &format!("{file}, as the backup has them"));
    }
    if !doc.kept.is_empty() {
        let kept = format!(
            "{}: of this machine, not of the backup",
            doc.kept.join(", ")
        );
        s += &line("kept", &kept);
    }
    if !doc.publication_off.is_empty() {
        s += &line(
            "off",
            &format!(
                "{}: turn it on again in {FILE}",
                doc.publication_off.join(", ")
            ),
        );
    }
    s + "the small tables are back; maintain brings the events: bigbrotr apply, then bigbrotr status\n"
}
