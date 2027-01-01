//! `bigbrotr backup`: what is saved of this installation, a backup now, and a look at every file of it.

use bigbrotr_core::clock;
use bigbrotr_store::save::{self, Checked, Restoring, Standing, Target, What};
use bigbrotr_store::{Error, Store, interrupt};
use schemars::JsonSchema;
use serde::Serialize;

use crate::cli::{BackupArgs, BackupCmd, Failure, Out, Style};
use crate::date::{self, Date};
use crate::login::User;
use crate::render::form::{bytes, count, counted, few, minute};

/// `bigbrotr.backup/1`: what is saved of this installation.
#[derive(Debug, Serialize, JsonSchema)]
pub(crate) struct BackupDoc {
    format: BackupFormat,
    /// Whether every row up to the last night would come back.
    ok: bool,
    as_of_ms: i64,
    /// The restore that goes on; null when none does.
    restoring: Option<Restoring>,
    #[serde(flatten)]
    standing: Standing,
}

#[derive(Debug, Serialize, JsonSchema)]
enum BackupFormat {
    #[serde(rename = "bigbrotr.backup/1")]
    V1,
}

/// `bigbrotr.backup.check/1`: every file of this installation at the target, read again.
#[derive(Debug, Serialize, JsonSchema)]
pub(crate) struct CheckDoc {
    format: CheckFormat,
    ok: bool,
    as_of_ms: i64,
    target: String,
    #[serde(flatten)]
    checked: Checked,
}

#[derive(Debug, Serialize, JsonSchema)]
enum CheckFormat {
    #[serde(rename = "bigbrotr.backup.check/1")]
    V1,
}

pub(crate) fn command(args: &BackupArgs, out: &Out) -> u8 {
    let done = crate::with_store(User::Admin, out, async |store| {
        let failed = |e: Error| Failure::store(&e);
        let target = own_target().map_err(failed)?;
        match args.cmd {
            None => shown(&store, &target, out).await.map_err(failed),
            Some(BackupCmd::Now { all }) => now(&store, &target, all, out).await.map_err(failed),
            Some(BackupCmd::Check) => check(&store, &target, out).await.map_err(failed),
        }
    });
    done.unwrap_or_else(|code| code)
}

/// The target of this installation, which the commands of its copies need.
pub(crate) fn own_target() -> Result<Target, Error> {
    save::target(crate::machine::disk_folder().as_deref())?.ok_or(Error::NoBackupTarget)
}

async fn shown(store: &Store, target: &Target, out: &Out) -> Result<u8, Error> {
    let standing = save::standing(store, target).await?;
    let doc = BackupDoc {
        format: BackupFormat::V1,
        ok: !standing.nights.is_empty() && standing.lost.is_empty(),
        as_of_ms: date::unix_ms(clock::now()),
        restoring: save::restoring(store, target).await?,
        standing,
    };
    Ok(out.document(&doc, |style| {
        let back = doc.restoring.as_ref().map_or_else(String::new, |r| {
            line(
                "restore",
                &format!("goes on: {} of {} copies are back", r.done, r.all),
            )
        });
        back + &standing_text(&doc.standing, style)
    }))
}

async fn now(store: &Store, target: &Target, all: bool, out: &Out) -> Result<u8, Error> {
    save_now(store, target, all, out).await?;
    shown(store, target, out).await
}

/// Saves what the next night would save, or with `all` everything. Ctrl-C loses the copy in hand alone: the next backup
/// writes it again. Returns the night that it is.
pub(crate) async fn save_now(
    store: &Store,
    target: &Target,
    all: bool,
    out: &Out,
) -> Result<Date, Error> {
    let begins = |what: What| out.step(|_| line("save", &what.to_string()));
    let work = save::now(store, target, save::files()?, all, begins);
    interrupt::until(interrupt::ctrl_c(), work)
        .await
        .unwrap_or_else(|| {
            Err(Error::Interrupted {
                done: "what was saved stays".to_owned(),
                fix: "bigbrotr backup now: it saves the rest".to_owned(),
            })
        })
}

async fn check(store: &Store, target: &Target, out: &Out) -> Result<u8, Error> {
    let checked = save::check(store, target).await?;
    let doc = CheckDoc {
        format: CheckFormat::V1,
        ok: checked.damaged.is_empty(),
        as_of_ms: date::unix_ms(clock::now()),
        target: target.shown().to_owned(),
        checked,
    };
    Ok(match out.document(&doc, |style| check_text(&doc, style)) {
        0 if !doc.ok => 3,
        code => code,
    })
}

pub(crate) fn number(n: usize) -> u64 {
    u64::try_from(n).unwrap_or(u64::MAX)
}

/// A line of facts: its name, and the text from column 10 on.
pub(crate) fn line(name: &str, text: &str) -> String {
    format!("{name:<9} {text}\n")
}

fn standing_text(s: &Standing, style: &Style) -> String {
    let mut text = line("target", &format!("{}, as {}", s.target, s.installation));
    if let Some((of, came)) = s.restored.and_then(|of| Some((of, of.came?))) {
        let came = counted(style, came, "event", "events");
        let had = of.events.map_or_else(String::new, |had| {
            format!(
                ", of the {} that the old installation had",
                count(style, had)
            )
        });
        text += &line("restored", &format!("{}: {came} came back{had}", of.night));
    }
    let Some(newest) = s.nights.first() else {
        return text + &line("nights", "none saved yet: bigbrotr backup now");
    };
    let oldest = s.nights.last().filter(|day| *day != newest);
    let nights = counted(style, number(s.nights.len()), "night", "nights");
    text += &line(
        "nights",
        &oldest.map_or_else(
            || format!("{newest}"),
            |oldest| format!("{newest}, back to {oldest} ({nights})"),
        ),
    );
    text += &line(
        "events",
        &held_words(
            style,
            s.held,
            s.events,
            &format!("{} UTC", minute(s.held_to_ms)),
        ),
    );
    if let Some(day) = s.oldest {
        text += &line(
            "oldest",
            &format!("a copy of {day}: what was removed since can still be in it"),
        );
    }
    if !s.lost.is_empty() {
        let days = few(s.lost.iter().map(|day| day.to_string()), 5);
        text += &line(
            "lost",
            &format!("what came on {days} would not come back whole"),
        );
    }
    if !s.damaged.is_empty() {
        text += &line("damaged", &few(s.damaged.iter().cloned(), 5));
    }
    text + &line(
        "size",
        &format!(
            "{} in {}",
            bytes(s.bytes),
            counted(style, s.files, "file", "files")
        ),
    )
}

/// What the copies hold, for `backup` and for `status`. `to`: the time before which everything is in them.
pub(crate) fn held_words(style: &Style, held: u64, events: u64, to: &str) -> String {
    let of = counted(style, events, "event", "events");
    let held = count(style, held);
    format!("{held} of {of} are in the copies, with all that came before {to}")
}

fn check_text(doc: &CheckDoc, style: &Style) -> String {
    let c = &doc.checked;
    let mut text = line("target", &doc.target)
        + &line(
            "read",
            &format!(
                "{} in {} of {}",
                bytes(c.bytes),
                counted(style, c.files, "file", "files"),
                counted(style, c.copies, "copy", "copies")
            ),
        );
    match c.damaged.is_empty() {
        true => text += &line("damaged", "none"),
        false => {
            for file in &c.damaged {
                text += &line("damaged", file);
            }
            text += "the next night saves these copies again, or now: bigbrotr backup now\n";
        }
    }
    text
}
