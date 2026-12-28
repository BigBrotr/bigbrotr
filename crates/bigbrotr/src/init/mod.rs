//! `bigbrotr init` (docs/spec/cli.md#init): four questions, an estimate after each answer, then an install folder. The
//! facts of the machine are only compared with the answers; the answers alone decide the files.

pub(crate) mod answers;
pub(crate) mod files;
mod session;
#[cfg(test)]
pub(crate) mod tests;
mod text;

use std::fmt::Write as _;
use std::io::IsTerminal;
use std::path::{Component, Path};

use bigbrotr_core::url::RelayUrl;
use bigbrotr_core::{Level, shell_word};
use bigbrotr_store::ops::backup::target::Address;
use bigbrotr_store::ops::doctor::HostProbe;
use schemars::JsonSchema;
use serde::Serialize;

use crate::cli::args::InitArgs;
use crate::cli::{Failure, Out, Style};
use crate::config::kinds::{SearchKinds, level_name};
use crate::config::seeds::Seeds;
use crate::config::{Derived, Layout, QuietHour, best_list, defaults, whole_gb};
use crate::date::Date;
use crate::deploy::env::Toml;
use crate::deploy::owner::{self, Owner};
use crate::doc::EstimateDoc;
use crate::machine::probe::{Measured, Need, Short};
use crate::machine::{self, Disk, Memory};
use crate::render::form::{gb_short, gb1};
use answers::{Answers, Draft, Which, kind_list};
use session::{Given, Session};

/// The `compose.yaml` of the release in its image (docs/spec/deploy.md#compose).
const COMPOSE: &str = "/usr/share/bigbrotr/compose.yaml";
/// The windows that a disk too small for the history of the answers is offered, the longest first, in days.
const WINDOWS: [u32; 5] = [365, 180, 90, 30, 7];

/// Everything that the files depend on besides the answers.
pub(crate) struct Host<'a> {
    pub(crate) version: &'a str,
    pub(crate) today: Date,
    pub(crate) cores: u64,
    pub(crate) memory: Memory,
    /// The data folder, as `.env` names it.
    pub(crate) data: String,
    /// `None`: the data folder is not mounted where `init` runs.
    pub(crate) disk: Option<Disk>,
    /// How fast the disk and the processor are.
    pub(crate) speed: Measured,
    pub(crate) uid: u32,
    pub(crate) gid: u32,
    /// The name of the install folder.
    pub(crate) instance: String,
    /// The install folder on the host, when the shell of the person is in another one: the script of the short line
    /// gives it as `BIGBROTR_FOLDER` (docs/spec/deploy.md#one-line).
    pub(crate) folder: Option<String>,
    /// The quiet hour at the offset of the host from UTC, which the command of the installation gives as `TZ`.
    pub(crate) quiet_hour: QuietHour,
    pub(crate) seeds: &'a Seeds,
}

impl Host<'_> {
    /// The address of `page` in the documentation of the release that `init` installs.
    fn docs(&self, page: &str) -> String {
        crate::site::docs(self.version, page)
    }
}

// docs/spec/cli.md#init.
/// `bigbrotr.init/1`: what `init` wrote, and the numbers it printed.
#[derive(Debug, Serialize, JsonSchema)]
pub(crate) struct InitDoc {
    format: InitFormat,
    ok: bool,
    /// The machine that the files are made for.
    machine: MachineDoc,
    /// The data folder.
    data: DataDoc,
    /// The answers that the files hold.
    answers: AnswersDoc,
    estimate: EstimateDoc,
    /// The value of the commented `keep` line, when the disk reaches the history guard in less than 3 months; `null`:
    /// that line shows the default.
    keep_proposed: Option<String>,
    /// The answers that this machine does not hold, each with a narrower one that fits, and a number of relays above what
    /// the seed list has. The files are written.
    warnings: Vec<String>,
    /// The kind of the backup target, `file` or `s3`; `null`: none.
    backup: Option<String>,
    /// With `--restore` the files of `secrets/` that were there and stay; `null` without it. `bigbrotr.toml` is a
    /// placeholder then: `bigbrotr restore` puts the file of the backup in its place.
    kept: Option<Vec<String>>,
    /// The first 8 hex digits of the SHA-256 of `bigbrotr.toml`.
    hash: String,
    /// The keys of `bigbrotr.toml` that are active lines.
    active: Vec<String>,
    /// The files that it wrote.
    files: Vec<String>,
    /// The data folders that it made.
    folders: Vec<String>,
    /// The folders of the host that are not mounted here: neither made nor checked. The first command of `next` makes
    /// them.
    not_mounted: Vec<String>,
    /// The command that gives the same result without questions; `null` when a relay has a secret path, which no text
    /// shows.
    same: Option<String>,
    /// The commands to run now, in their order.
    next: Vec<String>,
}

#[derive(Debug, Serialize, JsonSchema)]
enum InitFormat {
    #[serde(rename = "bigbrotr.init/1")]
    V1,
}

#[derive(Debug, Serialize, JsonSchema)]
struct MachineDoc {
    /// The processor cores of the machine.
    cores: u64,
    /// The same part as in `bigbrotr.doctor/1`, against the need of the answers.
    probe: HostProbe,
    /// The most relays that this machine carries with the defaults; `null`: none.
    carries: Option<Carries>,
}

// docs/spec/deploy.md#host-probe.
/// The most relays that this machine carries, all of them live.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, JsonSchema)]
struct Carries {
    /// The first lines of the seed list; all of them where `discovered` fits.
    relays: u64,
    /// The recommended `memory` for them.
    memory_bytes: u64,
}

#[derive(Debug, Serialize, JsonSchema)]
struct DataDoc {
    /// `BIGBROTR_DATA`.
    folder: String,
    /// The disk under it; `null`: the folder is not mounted here.
    device: Option<String>,
    /// The type of the file system; null when it is not known.
    file_system: Option<String>,
    /// `NVMe` or `SSD`; `null` when Linux does not say that it is one.
    disk: Option<String>,
    /// The free space of the data folder, in bytes; null when it is not known.
    free_bytes: Option<u64>,
}

#[derive(Debug, Serialize, JsonSchema)]
struct AnswersDoc {
    /// `discovered`, `seeds:<N>`, or the URLs of the user separated by spaces, the path of a secret one as `/…`.
    relays: String,
    /// What is stored: `all`, or the groups of kinds.
    store: String,
    /// `null`: every kind.
    kinds: Option<String>,
    /// The level of the encrypted kinds.
    encrypted: String,
    /// The largest content that is stored of a kind that people do not read, in bytes; null: every content.
    content_max_bytes: Option<u32>,
    /// The installation records which relay gave each event.
    provenance: bool,
    /// As `--search` takes it: `text`, `all`, `off`, or a list of kinds.
    search: String,
    /// As `since` of `bigbrotr.toml`.
    since: String,
    /// The memory that the installation may use, in bytes.
    memory_bytes: u64,
}

/// `bigbrotr.init.secrets/1`: the secret files that `init --secrets` wrote.
#[derive(Debug, Serialize, JsonSchema)]
pub(crate) struct SecretsDoc {
    format: SecretsFormat,
    ok: bool,
    /// The secret files that it wrote.
    files: Vec<String>,
    /// What a new file needs beside the commands of `then`.
    notes: Vec<String>,
    /// The commands to run next.
    then: Vec<String>,
}

#[derive(Debug, Serialize, JsonSchema)]
enum SecretsFormat {
    #[serde(rename = "bigbrotr.init.secrets/1")]
    V1,
}

pub(crate) fn command(args: &InitArgs, out: &Out) -> Result<u8, Failure> {
    if args.secrets {
        return secrets(out);
    }
    let data = data_folder(args.data.as_deref().unwrap_or("./data"))?;
    let url = args.restore.as_deref().or(args.backup.as_deref());
    let backup = url.map(target).transpose()?;
    let kept = args.restore.as_ref().and_then(|_| files::kept());
    let mut found = files::found(&data);
    found.retain(|name| kept.is_none() || name != "secrets/");
    if !found.is_empty() {
        return Err(files::never_overwrites(&found));
    }
    let compose = files::release_compose(Path::new(COMPOSE))?;
    let asks = std::io::stdin().is_terminal() && std::io::stderr().is_terminal();
    if !args.yes && args.restore.is_none() && !asks {
        return Err(needs_yes(args));
    }
    let seeds = Seeds::load()
        .unwrap_or_else(|| Ok(Seeds::none()))
        .map_err(|why| Failure::config("the seed list cannot be read".into(), why, Vec::new()))?;
    // No question asks for `networks`, so the file has its default.
    let seeds = seeds.on(&defaults().networks);
    if out.style().tty && !out.style().quiet {
        out.line(machine::probe::RUNS);
    }
    let (uid, gid) = owner::of_a_new_installation();
    let host = Host {
        version: env!("CARGO_PKG_VERSION"),
        today: crate::date::today(),
        cores: machine::cores(),
        memory: machine::memory(Path::new("/")).ok_or_else(|| {
            Failure::internal(
                "the memory of this machine cannot be read".into(),
                "/proc/meminfo has no MemTotal and MemAvailable".into(),
            )
        })?,
        disk: machine::disk(Path::new(&data)),
        speed: machine::probe::measure(&data),
        data,
        uid,
        gid,
        quiet_hour: std::env::var("TZ")
            .ok()
            .and_then(|zone| QuietHour::at_offset(&zone))
            .unwrap_or_default(),
        instance: machine::folder_name().unwrap_or_else(|| "bigbrotr".into()),
        folder: std::env::var_os("BIGBROTR_FOLDER").map(|f| f.to_string_lossy().into_owned()),
        seeds: &seeds,
    };
    let mut terminal = |text: &str, prompt: Option<&str>| match prompt {
        Some(prompt) => out.ask(|_| text.to_owned(), prompt),
        None => {
            out.line(text.strip_suffix('\n').unwrap_or(text));
            None
        }
    };
    let doc = run(args, &host, &compose, backup.as_ref(), &mut terminal)?;
    let facts = args.yes || args.restore.is_some();
    Ok(out.document(&doc, |style| text::installed(&doc, &host, facts, style)))
}

/// `init` after its checks of the folder: the questions unless `--yes`, then the files.
fn run(
    args: &InitArgs,
    host: &Host<'_>,
    compose: &[u8],
    backup: Option<&Address>,
    terminal: session::Terminal<'_>,
) -> Result<InitDoc, Failure> {
    let mut answers = Answers::of(args, host.seeds)?;
    let smallest = draft(&answers, host)?.derived.layout.smallest();
    let fits = host.memory.available >= smallest || args.force;
    let asks = !args.yes && args.restore.is_none();
    if asks {
        terminal(&text::head(host, fits), None);
    }
    if !fits {
        return Err(too_small(host, smallest));
    }
    let kept = args.restore.as_ref().and_then(|_| files::kept());
    if kept.is_some() {
        // The answers are in the backup. The engines need memory to restore it: all that is there, up to a limit.
        let whole = host.memory.available / crate::config::GB * crate::config::GB;
        answers.which = Which::Own(vec![example_relay()?]);
        answers.memory = answers.memory.or(Some(whole.max(smallest)));
    }
    let mut draft = draft(&answers, host)?;
    if asks {
        let session = Session::new(host, terminal);
        (answers, draft) = session.run(answers, draft, &Given::of(args))?;
    }
    if host.seeds.date.is_none() && matches!(answers.which, Which::Discovered) {
        return Err(Failure::config(
            "init has no seed list".into(),
            format!(
                "this build ships none and {} names none: it cannot find relays, only read those that you name. \
                 Nothing was written.",
                crate::config::seeds::ENV
            ),
            vec!["bigbrotr init --relay wss://relay.example.com".into()],
        ));
    }
    let url = args.restore.as_deref().or(args.backup.as_deref());
    let mut files = files::plan(&answers, &draft, host, url)?;
    if kept.is_some() {
        files.toml = files::placeholder(draft.derived.memory);
        files.restores = true;
    }
    // What the answers gave and what the file says are one: the file is read back as every role will.
    let checked = crate::config::check_text(files.toml.clone(), host.today, host.seeds);
    let toml = Toml::of(&checked).ok_or_else(|| {
        let error = checked.errors.first();
        Failure::internal(
            "init made a file with an error".into(),
            error.map_or(String::new(), |e| {
                format!("line {}: {}", e.line.unwrap_or(0), e.rule)
            }),
        )
    })?;
    let installed = files::write(&files, compose, &toml, Owner::of(host.uid, host.gid))?;
    Ok(document(
        args, host, &answers, &draft, backup, installed, kept,
    ))
}

/// The relay of the placeholder.
fn example_relay() -> Result<RelayUrl, Failure> {
    bigbrotr_core::url::canonical("wss://relay.example.com")
        .map_err(|e| Failure::internal("the example relay is no URL".into(), e.to_string()))
}

fn draft(answers: &Answers, host: &Host<'_>) -> Result<Draft, Failure> {
    answers.draft(host.seeds, host.today).map_err(|why| {
        Failure::usage(
            "the answers make no valid bigbrotr.toml".into(),
            why,
            vec!["bigbrotr init --help".into()],
        )
    })
}

fn document(
    args: &InitArgs,
    host: &Host<'_>,
    answers: &Answers,
    draft: &Draft,
    backup: Option<&Address>,
    installed: files::Installed,
    kept: Option<Vec<String>>,
) -> InitDoc {
    let derived = &draft.derived;
    // The answers of a restore are in the backup: no need and no misfit is known before it.
    let need = kept
        .is_none()
        .then(|| Need::of(&draft.config, derived, host.cores));
    let (probe, slow) = host.speed.judge(need.as_ref());
    let misfits = need.map_or(Vec::new(), |_| misfits(answers, draft, host));
    let mut same = vec!["bigbrotr init --yes".to_owned()];
    same.extend(answers.flags(draft));
    for (flag, value) in [("--data", &args.data), ("--backup", &args.backup)] {
        if let Some(value) = value {
            same.push(format!("{flag} {}", shell_word(value)));
        }
    }
    let here = host.folder.as_deref().map(shell_word);
    let deployed = installed.deployed;
    let mut files: Vec<String> = ["compose.yaml", "bigbrotr.toml", ".env"]
        .map(str::to_owned)
        .into();
    files.extend(
        installed
            .secrets
            .iter()
            .map(|name| format!("secrets/{name}")),
    );
    files.extend(deployed.files.into_iter().filter(|f| f != ".env"));
    files.push("README".to_owned());
    InitDoc {
        format: InitFormat::V1,
        ok: true,
        machine: MachineDoc {
            cores: host.cores,
            probe,
            carries: carries(host),
        },
        data: DataDoc {
            folder: host.data.clone(),
            device: host.disk.as_ref().map(|d| d.device.clone()),
            file_system: host.disk.as_ref().map(|d| d.file_system.clone()),
            disk: host.disk.as_ref().and_then(|d| d.kind).map(str::to_owned),
            free_bytes: host.disk.as_ref().map(|d| d.free),
        },
        answers: AnswersDoc {
            relays: match &answers.which {
                Which::Discovered => "discovered".into(),
                Which::Seeds { n, .. } => format!("seeds:{n}"),
                Which::Own(own) => own
                    .iter()
                    .map(RelayUrl::shown)
                    .collect::<Vec<_>>()
                    .join(" "),
            },
            store: answers.store_name().into(),
            kinds: (!answers.kinds.is_empty()).then(|| kind_list(&answers.kinds)),
            encrypted: level_name(draft.config.kinds.encrypted.level).into(),
            content_max_bytes: answers.content_max,
            provenance: answers.provenance,
            search: answers.search_name(),
            since: answers.since.to_string(),
            memory_bytes: derived.memory,
        },
        estimate: EstimateDoc::of(&draft.config, derived, host.disk.as_ref().map(|d| d.free)),
        keep_proposed: files::proposed_keep(draft, host),
        warnings: slow
            .iter()
            .map(Short::sentence)
            .chain(answers.short(host.seeds))
            .chain(misfits.iter().map(|m| m.sentence(true)))
            .collect(),
        backup: backup.map(|target| match target {
            Address::File { .. } => "file".to_owned(),
            Address::S3 { .. } => "s3".to_owned(),
        }),
        hash: installed.hash,
        active: active(answers, draft),
        files,
        folders: deployed.folders,
        not_mounted: deployed.unseen,
        same: (kept.is_none() && !answers.has_secret()).then(|| same.join(" ")),
        next: here
            .iter()
            .map(|folder| format!("cd {folder}"))
            .chain(deployed.make)
            // `./bigbrotr` runs as the user of the services, and writes a new `.env` here. The folder was there before.
            .chain(
                Owner::of(host.uid, host.gid)
                    .is_another()
                    // The whole path: also where the `cd` failed or was left out, no other folder changes its owner.
                    .then(|| {
                        let folder = here.as_deref().unwrap_or(".");
                        format!("chown {}:{} {folder}", host.uid, host.gid)
                    }),
            )
            .chain(
                match kept {
                    None => &[
                        "docker compose up -d",
                        "./bigbrotr status",
                        "./bigbrotr open",
                    ][..],
                    Some(_) => &[
                        "./bigbrotr backup list",
                        "./bigbrotr restore <id>",
                        "docker compose up -d",
                        "./bigbrotr doctor --full",
                    ],
                }
                .iter()
                .map(|command| (*command).to_owned()),
            )
            .collect(),
        kept,
    }
}

/// The active lines of `bigbrotr.toml`, in its order.
fn active(answers: &Answers, draft: &Draft) -> Vec<String> {
    let mut keys = vec!["relays".to_owned()];
    let of_collect = |name: &str| {
        let path = format!("collect.{name}");
        let of = |config| crate::config::written_value(&path, config);
        of(&draft.config) != of(defaults())
    };
    let set = ["since", "provenance", "default", "content_max"].into_iter();
    keys.extend(set.filter(|name| of_collect(name)).map(str::to_owned));
    if draft.config.kinds.encrypted.line.is_some() {
        keys.push("encrypted".into());
    }
    keys.extend(answers.rules().into_iter().map(|(left, _)| left.key()));
    match &answers.search {
        None => keys.push("search.enabled".into()),
        Some(SearchKinds::Text) => {}
        Some(_) => keys.push("search.kinds".into()),
    }
    keys.push("memory".into());
    keys
}

/// An answer that this machine does not hold.
struct Misfit {
    /// What it needs and what is there, without the full stop.
    what: String,
    /// What happens with it, or what helps.
    then: String,
    /// The narrower answers that fit.
    narrower: Vec<Narrower>,
}

struct Narrower {
    /// The flag of the question and its value; `None`: `--search off` alone is enough.
    answer: Option<(&'static str, String)>,
    /// No question asks for it, so it is a flag at a question too.
    search_off: bool,
    numbers: String,
}

impl Misfit {
    /// With `flag` each narrower answer as a flag of the command line, else as it is typed at the question.
    fn sentence(&self, flag: bool) -> String {
        let mut text = format!("{}.", self.what);
        if !self.then.is_empty() {
            let _ = write!(text, " {}", self.then);
        }
        let narrower = self.narrower.iter().map(|n| {
            let answer = n.answer.as_ref().map(|(name, value)| match flag {
                true => format!("{name} {value}"),
                false => value.clone(),
            });
            let search = n.search_off.then(|| "--search off".to_owned());
            let words: Vec<String> = answer.into_iter().chain(search).collect();
            let words = words.join(if flag { " " } else { " with " });
            format!("{words} {}", n.numbers)
        });
        let narrower: Vec<String> = narrower.collect();
        if !narrower.is_empty() {
            let _ = write!(text, " Narrower: {}.", narrower.join(", or "));
        }
        text
    }
}

/// The most relays of the seed list that this machine carries with the defaults, the text index with them, and the
/// memory for both; `None` on one below the smallest supported memory and on a disk as slow as an HDD, which carries
/// none.
fn carries(host: &Host<'_>) -> Option<Carries> {
    if host.speed.is_on_a_slow_disk() {
        return None;
    }
    let whole = host.memory.available / crate::config::GB * crate::config::GB;
    let config = defaults();
    let text = Derived::of(config, whole, host.today, host.seeds).text_per_event();
    let (relays, need) = best_list(host.seeds, config.bandwidth, whole, &config.layout(), text)?;
    Some(Carries {
        relays: u64::try_from(relays).unwrap_or(u64::MAX),
        memory_bytes: whole_gb(need),
    })
}

/// The answers that do not fit, the memory first (docs/spec/config.md#detection).
fn misfits(answers: &Answers, draft: &Draft, host: &Host<'_>) -> Vec<Misfit> {
    [
        memory_misfit(draft, draft.derived.memory, host),
        disk_misfit(answers, draft, host),
    ]
    .into_iter()
    .flatten()
    .collect()
}

/// `memory` against the available memory. What fits: `--search off` where the text index alone asks for too much, else
/// the longest list of the seed list, and the longer one that `--search off` leaves room for.
fn memory_misfit(draft: &Draft, memory: u64, host: &Host<'_>) -> Option<Misfit> {
    let available = host.memory.available;
    if memory <= available {
        return None;
    }
    // `memory` is a whole number of GB, so the list has to fit in the whole ones that are there.
    let whole = available / crate::config::GB * crate::config::GB;
    let numbers = |need: u64| format!("needs {} GB ({}GB)", gb1(need), gb_short(whole_gb(need)));
    let derived = &draft.derived;
    let list = |text_per_event: u64| {
        let bandwidth = draft.config.bandwidth;
        best_list(
            host.seeds,
            bandwidth,
            whole,
            &Layout::default(),
            text_per_event,
        )
        .filter(|(n, _)| u64::try_from(*n).is_ok_and(|n| n < derived.load.relays))
    };
    let of_list = |(n, need): (usize, u64), search_off: bool| Narrower {
        answer: Some(("--relays", format!("seeds:{n}"))),
        search_off,
        numbers: numbers(need),
    };
    let of_index = whole_gb(derived.memory_need()) > whole && whole_gb(derived.need) <= whole;
    let with_index = list(derived.text_per_event());
    let mut narrower = Vec::new();
    if of_index {
        narrower.push(Narrower {
            answer: None,
            search_off: true,
            numbers: numbers(derived.need),
        });
    }
    narrower.extend(with_index.map(|l| of_list(l, false)));
    if !of_index {
        let longer = list(0).filter(|(n, _)| with_index.is_none_or(|(with, _)| *n > with));
        narrower.extend(longer.map(|l| of_list(l, true)));
    }
    Some(Misfit {
        what: format!(
            "{} GB of memory does not fit in {} GB available",
            gb_short(memory),
            gb1(available)
        ),
        then: if of_index {
            "With less memory the text index can stop by itself; collection goes on.".to_owned()
        } else {
            "With less memory live comes first: the relays beyond the live sockets get one revisit a day."
                .to_owned()
        },
        narrower,
    })
}

/// The history of the answers against the free space. What fits: `--search off` where the text index alone takes too
/// much, the longest window, and the longer one that `--search off` leaves room for.
fn disk_misfit(answers: &Answers, draft: &Draft, host: &Host<'_>) -> Option<Misfit> {
    let free = host.disk.as_ref()?.free;
    let disk = draft.disk().ok()?;
    if disk.months(free).is_some() || !draft.config.collects() {
        return None;
    }
    let size = crate::render::form::disk_size;
    // What history takes with these two answers, where that fits.
    let once = |since: crate::config::Since, search: bool| {
        let other = Answers {
            since,
            search: answers.search.clone().filter(|_| search),
            ..answers.clone()
        };
        let other = other.draft(host.seeds, host.today).ok()?;
        let of = other.disk().ok()?;
        (of.once() < disk.once() && of.months(free).is_some()).then(|| of.once())
    };
    let window = |search: bool| {
        WINDOWS.into_iter().find_map(|days| {
            let since = crate::config::Since::Back(days, crate::config::Unit::Days);
            Some((days, once(since, search)?))
        })
    };
    let of = |days: Option<u32>, bytes: u64, search_off: bool| Narrower {
        answer: days.map(|days| ("--since", format!("{days}d"))),
        search_off,
        numbers: format!("(about {})", size(bytes)),
    };
    let searches = answers.search.is_some();
    let without_index = once(answers.since, false).filter(|_| searches);
    let shorter = window(searches);
    let mut narrower = Vec::new();
    narrower.extend(without_index.map(|bytes| of(None, bytes, true)));
    narrower.extend(shorter.map(|(days, bytes)| of(Some(days), bytes, false)));
    if searches && without_index.is_none() {
        let longer = window(false).filter(|(days, _)| shorter.is_none_or(|(with, _)| *days > with));
        narrower.extend(longer.map(|(days, bytes)| of(Some(days), bytes, true)));
    }
    Some(Misfit {
        what: format!(
            "{} {} of history{} does not fit: {} free, and history stops at {} free",
            draft.derived.load.about(),
            size(disk.once()),
            if disk.index_history > 0 {
                " with its text index"
            } else {
                ""
            },
            size(free),
            size(disk.guard)
        ),
        then: match (narrower.is_empty(), disk.large_history) {
            (true, _) => {
                "No shorter history fits: this disk is too small for these relays.".to_owned()
            }
            (false, 0) => String::new(),
            (false, large) => format!(
                "--content-max 16KiB leaves out about {} of it, large contents that people do not read.",
                size(large)
            ),
        },
        narrower,
    })
}

/// The data folder as `.env` holds it: an absolute path, or one below the install folder with `./` at its start, which
/// Docker Compose reads as a folder and not as the name of a volume.
fn data_folder(given: &str) -> Result<String, Failure> {
    let path = Path::new(given);
    let above = path.components().any(|c| c == Component::ParentDir);
    let text = given.trim_end_matches('/');
    if text.is_empty() || above || given.contains(':') {
        return Err(Failure::usage(
            "--data is not a folder that every service can mount".into(),
            "it is an absolute path or a folder inside the install folder, with no .. and no :"
                .into(),
            vec!["bigbrotr init --data /mnt/big/bigbrotr".into()],
        ));
    }
    if path.is_absolute() || text == "." || text.starts_with("./") {
        Ok(text.to_owned())
    } else {
        Ok(format!("./{text}"))
    }
}

fn target(url: &str) -> Result<Address, Failure> {
    Address::parse(url).map_err(|e| {
        Failure::usage(
            "--backup is not a target".into(),
            e.to_string(),
            vec![
                "bigbrotr init --backup file:///mnt/usb/bigbrotr-backups".into(),
                "bigbrotr init --backup s3://bucket/prefix".into(),
            ],
        )
    })
}

/// `init` outside a terminal and without `--yes`. The command is the flag alone: a flag of the call can hold a secret.
fn needs_yes(args: &InitArgs) -> Failure {
    let more = if *args == InitArgs::default() {
        ""
    } else {
        " and your flags"
    };
    Failure::usage(
        "init asks its questions on a terminal".into(),
        "this input or output is none; with --yes every question without its flag takes its default. Nothing was \
         written."
            .into(),
        vec![format!("bigbrotr init --yes{more}")],
    )
}

/// A machine below the smallest supported memory.
fn too_small(host: &Host<'_>, smallest: u64) -> Failure {
    Failure::config(
        "BigBrotr does not run on this machine".into(),
        format!(
            "{} GB of memory available, and the smallest supported memory is {}GB.\n\
             The smallest supported machine: 4 cores, 4 GB of RAM, 250 GB of SSD\n\
             ({}). Nothing was written.",
            gb1(host.memory.available),
            gb_short(smallest),
            host.docs("requirements"),
        ),
        // The host has no `bigbrotr` yet: the command is the `docker run` that the person has just typed.
        vec!["to make the files here for another host, run it again with --force".into()],
    )
}

fn secrets(out: &Out) -> Result<u8, Failure> {
    if !Path::new("bigbrotr.toml").exists() {
        return Err(Failure::usage(
            "this folder is no installation".into(),
            "it has no bigbrotr.toml; init --secrets writes the missing secret files of an install folder".into(),
            vec!["bigbrotr init".into()],
        ));
    }
    let written = files::missing_secrets()?;
    let has = |name: &str| written.iter().any(|w| w == name);
    let mut notes = Vec::new();
    if has("pg_bigbrotr") {
        notes.push(
            "a database that is there keeps its old password until PostgreSQL has the new one: "
                .to_owned()
                + &crate::site::here("setup#passwords"),
        );
    }
    if has(files::IDENTITY) {
        notes.push(
            "a new identity_key is a new name on the network: put the copy of the old one back if you have it"
                .to_owned(),
        );
    }
    let then: &[&str] = if written.is_empty() {
        &[]
    } else {
        &[
            "bigbrotr config env",
            "docker compose up -d --force-recreate",
        ]
    };
    let doc = SecretsDoc {
        format: SecretsFormat::V1,
        ok: true,
        files: written
            .iter()
            .map(|name| format!("secrets/{name}"))
            .collect(),
        notes,
        then: then.iter().map(|c| (*c).to_owned()).collect(),
    };
    Ok(out.document(&doc, |style: &Style| text::secrets(&doc, style)))
}

fn cores_text(cores: u64) -> String {
    format!("{cores} core{}", if cores == 1 { "" } else { "s" })
}

/// `part` of `whole` in millionths.
fn ppm(part: u64, whole: u64) -> u64 {
    u64::try_from(u128::from(part) * 1_000_000 / u128::from(whole.max(1))).unwrap_or(0)
}

/// A share of the events in millionths, with a tenth of a percent.
fn share_text(ppm: u64) -> String {
    let tenths = (ppm + 500) / 1000;
    format!("{}.{} %", tenths / 10, tenths % 10)
}

/// Question 2 and the flags: the level of a word.
impl From<crate::cli::args::StoreLevel> for Level {
    fn from(level: crate::cli::args::StoreLevel) -> Level {
        use crate::cli::args::StoreLevel;
        match level {
            StoreLevel::Full => Level::Full,
            StoreLevel::Lean => Level::Lean,
            StoreLevel::Meta => Level::Meta,
            StoreLevel::Nothing => Level::Skip,
        }
    }
}

impl From<crate::cli::args::KeepLevel> for Level {
    fn from(level: crate::cli::args::KeepLevel) -> Level {
        use crate::cli::args::KeepLevel;
        match level {
            KeepLevel::Full => Level::Full,
            KeepLevel::Lean => Level::Lean,
            KeepLevel::Meta => Level::Meta,
            KeepLevel::Skip => Level::Skip,
        }
    }
}
