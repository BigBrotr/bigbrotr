//! `bigbrotr apply`: uses bigbrotr.toml. It reads and checks everything first, stops before a surprise, and only then
//! writes; a run that stops leaves the folder as it was. It never changes `data/`, and never replaces a secret.

use std::collections::BTreeSet;
use std::fs::{self, File as Opened};
use std::io;
use std::path::{Path, PathBuf};

use bigbrotr_core::doc::ProblemType;
use bigbrotr_core::{clock, shell_word};
use bigbrotr_store::Store;
use bigbrotr_store::upkeep::keep::{self as upkeep, Taken};
use schemars::JsonSchema;
use serde::Serialize;

use super::made::{Folder, Inputs, Made, Planned, State, folders, is_made, keys, made};
use super::secrets::{self, IDENTITY};
use super::{
    COMPOSE, FILE, OVERRIDE, RUNNING, Refusal, hashes, host, last_settings, owner, refused, user,
};
use crate::cli::{Class, Failure, Out, Style};
use crate::keep;
use crate::login::User;
use crate::render::screen::Screen;
use crate::settings::seeds::Seeds;
use crate::settings::show::{Machine, Plan, changes, say_findings};
use crate::settings::{APPLY, File, Settings, fit};

/// What starts the services; `./bigbrotr` runs it itself.
pub(crate) const START: &str = "docker compose up -d --remove-orphans";
/// The column of a text after its label.
const AT: usize = 16;

#[derive(clap::Args, Clone, Debug, Default)]
pub(crate) struct ApplyArgs {
    /// Write the files, and start nothing
    #[arg(long)]
    pub(crate) no_start: bool,
    /// The data is at its new place already: go on with another data folder or project name
    #[arg(long)]
    moved: bool,
}

/// `bigbrotr.apply/1`: what one `apply` did.
#[derive(Debug, Serialize, JsonSchema)]
pub(crate) struct ApplyDoc {
    format: Format,
    ok: bool,
    /// The settings that are not as at the last `apply`.
    changes: Vec<Change>,
    /// The services that start again, or for the first time.
    services: Vec<String>,
    /// The files that it wrote; one that has its bytes already is not written.
    files: Vec<String>,
    /// The folders that it made.
    folders: Vec<String>,
    /// What `[keep]` would take from the record. It stays until the yes of `bigbrotr keep`. `null`: the databases were not
    /// asked, and they say it then.
    keep: Option<Vec<String>>,
    /// The commands to run now; empty when `./bigbrotr` goes on by itself.
    then: Vec<String>,
}

#[derive(Debug, Serialize, JsonSchema)]
enum Format {
    #[serde(rename = "bigbrotr.apply/1")]
    V1,
}

/// A setting with another value.
#[derive(Debug, Serialize, JsonSchema)]
struct Change {
    name: String,
    /// As the file has it; `null` at the first `apply`.
    old: Option<String>,
    new: String,
}

/// Everything that a run writes, once it was checked.
pub(crate) struct Ready {
    pub(crate) file: File,
    pub(crate) plan: Plan,
    /// The settings of the last run; `None`: this is the first one.
    old: Option<Settings>,
    made: Made,
    user: (u32, u32),
}

impl Ready {
    /// Reads the folder and the machine, and checks all. `is_new`: `init` makes the folder, and bigbrotr.toml with it.
    pub(crate) fn of(file: File, is_new: bool) -> Result<Ready, Failure> {
        if !file.errors.is_empty() {
            return Err(refused(&file.path, &file.errors));
        }
        let user = user();
        let me = rustix::process::geteuid().as_raw();
        if me != user.0 && me != 0 {
            let why = format!(
                "this installation belongs to uid {}, and this command runs as uid {me}",
                user.0
            );
            return Err(Refusal::new(why, format!("sudo -u '#{}' {APPLY}", user.0)).into());
        }
        let seeds = Seeds::load().map_err(|why| {
            Failure::internal("the list of known relays is not right".into(), why)
        })?;
        let settings = &file.settings;
        let machine = Machine::here(&settings.machine.data.0);
        let (plan, fit) = Plan::of(settings, &seeds, machine).map_err(|why| {
            let way = "bigbrotr settings machine".to_owned();
            Failure::config(why, "nothing was written".to_owned(), vec![way])
        })?;

        let data = Path::new(&settings.machine.data.0);
        let mut secrets = secrets::read(has_data(data))?;
        if is_new && !secrets::is_there(IDENTITY) {
            let key = secrets::new(IDENTITY).map_err(|e| {
                Failure::internal(
                    "the random source of the kernel cannot be read".into(),
                    e.to_string(),
                )
            })?;
            secrets.npub = crate::key::npub_of_new(&key);
            secrets.new.push((IDENTITY.to_owned(), key));
        }
        // `init` says that the login is to be written before the first start.
        let has = |name: &str| secrets::is_there(name) || is_new && name == "backup_credentials";
        keys(&file, secrets.new.iter().any(|(name, _)| name == IDENTITY))
            .map_err(|errors| refused(&file.path, &errors))?;
        let image = image();
        let mut made = made(&Inputs {
            file: &file,
            fit: &fit,
            cores: fit::cores(settings, machine.cores),
            user,
            image: &image,
            secrets: &secrets,
            secret: &|name| secrets.bytes(name),
            has: &has,
        })?;
        if is_new {
            // First: the folder is an installation with it, whatever comes after.
            made.files
                .insert(0, Planned::private(FILE, file.text.clone()));
        }
        let ready = Ready {
            old: last_settings().filter(|_| !is_new),
            file,
            plan,
            made,
            user,
        };
        ready.check(is_new)?;
        Ok(ready)
    }

    /// Every folder is there or can be made, and root follows no link of another user.
    fn check(&self, is_new: bool) -> Result<(), Refusal> {
        let owner = owner();
        let links = |path: &str| match owner.link(Path::new(path)) {
            None => Ok(()),
            Some(link) => Err(Refusal::new(
                format!(
                    "{} is a symbolic link, which this command does not follow as root",
                    link.display()
                ),
                format!("sudo -u '#{}' {APPLY}", self.user.0),
            )),
        };
        for file in &self.made.files {
            links(&file.path)?;
        }
        let data = self.file.settings.machine.data.0.trim_end_matches('/');
        for folder in &self.made.folders {
            match folder.state()? {
                State::Ready => {}
                State::Missing => links(&folder.path)?,
                State::Unseen => {
                    let path = if folder.path.starts_with(data) {
                        data
                    } else {
                        &folder.path
                    };
                    let (uid, gid) = self.user;
                    let then = match is_new {
                        true => {
                            let path = shell_word(path);
                            format!("then the same command again, with -v {path}:{path} before -w")
                        }
                        false => format!("then, in the folder of the installation: ./{APPLY}"),
                    };
                    return Err(Refusal {
                        what: format!("there is no folder {path}, or this command does not see it"),
                        fix: vec![
                            format!(
                                "sudo install -d -m 700 -o {uid} -g {gid} {}",
                                shell_word(path)
                            ),
                            then,
                        ],
                    });
                }
            }
            if let Some(refusal) = folder.foreign(self.user) {
                return Err(refusal);
            }
        }
        Ok(())
    }

    /// The settings that are not as at the last run.
    fn changes(&self) -> Vec<Change> {
        let of = self
            .old
            .as_ref()
            .map(|old| changes(old, &self.file.settings));
        let of = of.unwrap_or_default().into_iter();
        of.map(|(row, old, new)| Change {
            name: row.path(),
            old: Some(old),
            new,
        })
        .collect()
    }

    /// The services that start with something else than at the last run.
    fn services(&self) -> Vec<String> {
        let old = hashes(Path::new(RUNNING));
        let new = self.made.hashes.iter();
        let other = new.filter(|(name, hash)| !old.iter().any(|(n, h)| n == name && h == hash));
        // `migrate` runs once at each start, and `reader` is part of the command.
        let other = other.filter(|(name, _)| !["migrate", "reader"].contains(name));
        other.map(|(name, _)| (*name).to_owned()).collect()
    }

    /// Stops where a person would be surprised.
    fn surprises(&self, args: &ApplyArgs) -> Result<(), Failure> {
        // With a copy of it beside, nothing of a person is lost.
        let mine = format!("{COMPOSE}.mine");
        let copied = |text: &String| fs::read_to_string(&mine).is_ok_and(|copy| copy == *text);
        if fs::read_to_string(COMPOSE).is_ok_and(|text| !is_made(&text) && !copied(&text)) {
            return Err(Failure::config(
                format!("{COMPOSE} was changed by hand, and this command would write over it"),
                format!(
                    "your own changes go into {OVERRIDE}, which Docker Compose reads by itself; nothing was written"
                ),
                vec![format!("cp {COMPOSE} {mine}"), APPLY.to_owned()],
            ));
        }
        let Some(old) = &self.old else {
            return Ok(());
        };
        self.moves(old, args)
    }

    /// Another folder or another project name while the old one has the record: the services would start empty, or twice.
    fn moves(&self, old: &Settings, args: &ApplyArgs) -> Result<(), Failure> {
        let (was, is) = (&old.machine, &self.file.settings.machine);
        let (from, to) = (
            was.data.0.trim_end_matches('/'),
            is.data.0.trim_end_matches('/'),
        );
        // One that this command does not see can have data.
        let holds = |folder: &str| !host::seen(Path::new(folder)) || has_data(Path::new(folder));
        let other_data = from != to && holds(from);
        let other_name = was.project != is.project && holds(from);
        if args.moved && !(other_data && host::seen(Path::new(from)) && !has_data(Path::new(to))) {
            return Ok(());
        }
        let steps = |more: Vec<String>| {
            let first = ["docker compose down".to_owned()].into_iter();
            first
                .chain(more)
                .chain([format!("{APPLY} --moved")])
                .collect()
        };
        if other_data {
            return Err(Failure::config(
                format!(
                    "the record is in {from}, and the new folder {to} does not have it: BigBrotr would start empty"
                ),
                "nothing was written; to move the record:".to_owned(),
                steps(vec![format!(
                    "sudo mv {} {}",
                    shell_word(from),
                    shell_word(to)
                )]),
            ));
        }
        if other_name {
            return Err(Failure::config(
                format!(
                    "this installation runs as the project {}, and would start a second time as {}",
                    was.project.0, is.project.0
                ),
                "nothing was written; to give it the new name:".to_owned(),
                steps(Vec::new()),
            ));
        }
        Ok(())
    }

    /// What `[keep]` would take from the record: the store has the rule in force, and lets this one wait. `None`: it is not
    /// asked yet, as its databases do not run.
    fn keeps(&self) -> Option<Vec<String>> {
        self.old.as_ref()?;
        let clickhouse = crate::login::clickhouse(User::Admin, &crate::env).ok()??;
        let postgres = crate::login::postgres(&crate::env).ok()??;
        let rule = self.file.settings.keep.rule();
        let asked = crate::started().ok()?.block_on(async {
            let store = Store::connect_once(&clickhouse, &postgres).await?;
            upkeep::take(&store, &rule, clock::now()).await
        });
        match asked {
            Ok(Taken::Waits(_, takes, _)) => Some(keep::words(&takes)),
            Ok(Taken::Same | Taken::InForce) => Some(Vec::new()),
            Err(e) => {
                tracing::debug!(error = %e, "the rule of what is kept is not asked");
                None
            }
        }
    }

    /// Writes what is not there yet: the folders, then the files. Of a run that cannot end, `is_new` leaves nothing.
    pub(crate) fn write(&self, is_new: bool) -> Result<Written, Failure> {
        let mut written = Written::default();
        let result = self.write_all(&mut written);
        if result.is_err() && is_new {
            written.undo();
        }
        result.map(|()| written)
    }

    fn write_all(&self, written: &mut Written) -> Result<(), Failure> {
        let owner = owner();
        let failed = |path: &str, e: &io::Error| {
            Failure::new(
                Class::Runtime,
                ProblemType::Config,
                format!("{path} was not written"),
                format!("{e}; what runs goes on as it is"),
                vec![super::chown(self.user, "."), APPLY.to_owned()],
            )
        };
        let mut make = |path: &str, mode: u32| {
            let folder = Path::new(path);
            let new: Vec<PathBuf> = folder
                .ancestors()
                .filter(|p| !p.as_os_str().is_empty() && !p.exists())
                .map(Path::to_owned)
                .collect();
            owner.make(folder, mode).map_err(|e| failed(path, &e))?;
            written.made.extend(new.into_iter().rev());
            Ok::<(), Failure>(())
        };
        for Folder { path, mode, .. } in &self.made.folders {
            let is_missing = !Path::new(path).exists();
            make(path, *mode)?;
            if is_missing {
                written.folders.push(path.clone());
            }
        }
        for file in self.made.files.iter().filter(|file| !file.is_there()) {
            let path = Path::new(&file.path);
            if let Some(folder) = path
                .parent()
                .and_then(Path::to_str)
                .filter(|folder| !folder.is_empty())
            {
                let mode = if folder == super::SECRETS {
                    0o700
                } else {
                    0o755
                };
                let new = !Path::new(folder).exists();
                owner
                    .make(Path::new(folder), mode)
                    .map_err(|e| failed(folder, &e))?;
                if new {
                    written.made.push(PathBuf::from(folder));
                }
            }
            let is_new = fs::symlink_metadata(path).is_err();
            host::replace(path, file.text.as_bytes(), file.mode, owner)
                .map_err(|e| failed(&file.path, &e))?;
            if is_new {
                written.made.push(path.to_owned());
            }
            written.files.push(file.path.clone());
        }
        Ok(())
    }
}

/// What a run wrote.
#[derive(Debug, Default)]
pub(crate) struct Written {
    pub(crate) files: Vec<String>,
    pub(crate) folders: Vec<String>,
    /// The files and the folders that were not there before, in the order in which they were made.
    made: Vec<PathBuf>,
}

impl Written {
    /// Takes away what this run made, and nothing else: a folder with something else in it stays.
    fn undo(&self) {
        for path in self.made.iter().rev() {
            let _ = match path.is_dir() {
                true => fs::remove_dir(path),
                false => fs::remove_file(path),
            };
        }
    }
}

/// PostgreSQL or ClickHouse has written in the data folder `data`.
pub(crate) fn has_data(data: &Path) -> bool {
    ["clickhouse", "postgres"]
        .iter()
        .any(|engine| fs::read_dir(data.join(engine)).is_ok_and(|mut files| files.next().is_some()))
}

/// The image that the services run: this program knows its own.
fn image() -> String {
    let own = fs::read_to_string("/usr/share/bigbrotr/image").ok();
    let own = own
        .map(|text| text.trim().to_owned())
        .filter(|text| !text.is_empty());
    own.or_else(|| crate::env("BIGBROTR_IMAGE").filter(|text| !text.is_empty()))
        .unwrap_or_else(|| {
            concat!("ghcr.io/bigbrotr/bigbrotr:", env!("CARGO_PKG_VERSION")).to_owned()
        })
}

/// `bigbrotr apply`.
pub(crate) fn command(args: &ApplyArgs, out: &Out) -> Result<u8, Failure> {
    let file = File::read(Path::new(FILE));
    if file.is_missing {
        return Err(Failure::usage(
            format!("there is no {FILE} in this folder"),
            "an installation has one; to make one here:".to_owned(),
            vec!["bigbrotr init".to_owned()],
        ));
    }
    // After an upgrade the services of the release before still run then, and go on.
    if let Some(why) = crate::refused_record(out) {
        return Err(Failure::store(&why));
    }
    let lock = Opened::open(".").and_then(|folder| folder.lock().map(|()| folder));
    let _lock =
        lock.map_err(|e| Failure::internal("this folder cannot be used".into(), e.to_string()))?;
    let ready = Ready::of(file, false)?;
    ready.surprises(args)?;
    let (changes, services) = (ready.changes(), ready.services());
    let written = ready.write(false)?;
    let keep = match args.no_start {
        true => None,
        false => ready.keeps(),
    };
    let is_followed = crate::caller::is_wrapper() && !args.no_start;
    let doc = ApplyDoc {
        format: Format::V1,
        ok: true,
        changes,
        services,
        files: written.files,
        folders: written.folders,
        keep,
        then: if is_followed {
            Vec::new()
        } else {
            vec![START.to_owned()]
        },
    };
    Ok(out.document(&doc, |style| text(&doc, &ready, style)))
}

fn text(doc: &ApplyDoc, ready: &Ready, style: &Style) -> String {
    let mut screen = Screen::new(style, AT);
    let first = match (doc.files.len() + doc.folders.len(), doc.changes.len()) {
        (0, _) => "everything here is as bigbrotr.toml says".to_owned(),
        (_, 0) => "the files of this installation are made".to_owned(),
        (_, 1) => "one setting has changed".to_owned(),
        (_, n) => format!("{n} settings have changed"),
    };
    screen.done(true, &first);
    for change in &doc.changes {
        let old = change.old.as_deref().unwrap_or_default();
        screen.text("  ", &format!("{}: {old} → {}", change.name, change.new));
    }
    say_findings(&mut screen, &[], &ready.file.warnings);
    if !doc.services.is_empty() {
        screen.row("starts again", std::slice::from_ref(&doc.services));
    }
    if !doc.files.is_empty() {
        let names: BTreeSet<&str> = doc
            .files
            .iter()
            .map(|path| path.split('/').next().unwrap_or(path))
            .collect();
        let names = names
            .into_iter()
            .map(|name| match Path::new(name).is_dir() {
                true => format!("{name}/"),
                false => name.to_owned(),
            });
        screen.row("written", &[names.collect()]);
    }
    for command in &doc.then {
        screen.row("then", &[vec![command.clone()]]);
    }
    let is_changed = doc
        .changes
        .iter()
        .any(|change| change.name.starts_with("keep."));
    let asks = match &doc.keep {
        Some(takes) if !takes.is_empty() => format!(
            "[keep] asks to remove {}. Nothing was removed: what held before holds on until you say yes",
            takes.join(", and ")
        ),
        None if is_changed && ready.old.is_some() => {
            "what [keep] would take from the record stays until you say yes".to_owned()
        }
        _ => return screen.end(),
    };
    screen.text("keep  ", &asks);
    screen.row("to say yes", &[vec![keep::COMMAND.to_owned()]]);
    screen.end()
}

/// The folders of a restore or of a person that an install must not touch: what stands here already.
pub(crate) fn found(settings: &Settings) -> Vec<String> {
    let there = |path: &str| fs::symlink_metadata(path).is_ok();
    let own = [COMPOSE, FILE, super::MADE, super::WRAPPER, super::README];
    let mut found: Vec<String> = own
        .into_iter()
        .filter(|name| there(name))
        .map(str::to_owned)
        .collect();
    let data = folders(settings);
    let with_data = data
        .iter()
        .take(2)
        .filter(|folder| fs::read_dir(&folder.path).is_ok_and(|mut files| files.next().is_some()));
    found.extend(with_data.map(|folder| folder.path.clone()));
    found
}
