//! `bigbrotr upgrade` (docs/spec/cli.md#upgrade; docs/spec/deploy.md#upgrade, step 1), run by the old binary: with no
//! argument the release to take next; with one its `compose.yaml`, checked against `SHA256SUMS`, the backup before it,
//! and the exchange of the file. Every refusal comes before the first write.

mod github;
mod release;
#[cfg(test)]
pub(crate) mod tests;

use std::fs::{self, File};
use std::io::{self, ErrorKind};
use std::os::unix::fs::MetadataExt;
use std::path::{Path, PathBuf};

use bigbrotr_core::doc::ProblemType;
use bigbrotr_core::shell_word;
use bigbrotr_jobs::io::in_cli_service;
use bigbrotr_store::Error;
use bigbrotr_store::ops::backup::{BackupCmd, Report as BackupReport, RunDoc};
use bigbrotr_store::ops::{Facts, OpsCmd, OpsReport, Plan};
use rustix::fs::{Access, access};
use schemars::JsonSchema;
use serde::Serialize;

use self::github::GitHub;
pub(crate) use self::release::Version;
use self::release::{Build, NotTaken, build_of, can_take, images, verify};
use crate::cli::{Action, COPY_FOLDER, Class, Confirm, Failure, Out, UpgradeArgs, out_of_sight};
use crate::deploy::owner::Owner;
use crate::login::User;
use crate::{deploy, render};

const COMPOSE: &str = "compose.yaml";
const SUMS: &str = "SHA256SUMS";
/// The commands after the exchange of the file, which the new binary runs. `./bigbrotr` runs the first one itself.
pub(crate) const STEPS: [&str; 4] = [
    "bigbrotr config env",
    "bigbrotr migrate --dry-run",
    "docker compose up -d",
    "bigbrotr doctor",
];

/// What the person runs of `STEPS`.
fn steps() -> Vec<String> {
    let mine = usize::from(crate::caller::is_wrapper());
    STEPS[mine..].iter().map(|s| (*s).to_owned()).collect()
}

/// `bigbrotr.upgrade/1`: with no argument the release that this installation can take; with one what the upgrade
/// checked and wrote.
#[derive(Clone, Debug, PartialEq, Serialize, JsonSchema)]
#[cfg_attr(test, derive(serde::Deserialize))]
pub(crate) struct UpgradeDoc {
    format: UpgradeFormat,
    ok: bool,
    /// The build that this installation runs.
    pub(crate) from: String,
    /// The build that it moves to; with no argument the newest release that it can take, `null` when there is none.
    pub(crate) to: Option<String>,
    /// The day that release came out, UTC; `null` with a version or a folder.
    pub(crate) released: Option<String>,
    /// The newest release of all; `null` with a version or a folder.
    pub(crate) newest: Option<String>,
    /// `to` is a build of `--from`, not a release.
    pub(crate) candidate: bool,
    /// Where `compose.yaml` came from: the page of the release, or the folder of `--from`; `null` with no argument.
    pub(crate) source: Option<String>,
    /// The images of the new `compose.yaml`.
    pub(crate) images: Vec<Image>,
    /// The backup before the upgrade; `null` with no backup target.
    pub(crate) backup: Option<PreBackup>,
    /// `true`: nothing was written, and `backup`, `kept` and `wrote` say what would be.
    pub(crate) dry_run: bool,
    /// The file that keeps the old `compose.yaml`.
    pub(crate) kept: Option<String>,
    /// The file that was changed; null when none was.
    pub(crate) wrote: Option<String>,
    /// The commands to run now, in their order.
    pub(crate) next: Vec<String>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, JsonSchema)]
#[cfg_attr(test, derive(serde::Deserialize))]
pub(crate) enum UpgradeFormat {
    #[serde(rename = "bigbrotr.upgrade/1")]
    V1,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, JsonSchema)]
#[cfg_attr(test, derive(serde::Deserialize))]
pub(crate) struct Image {
    /// The name of the image.
    pub(crate) name: String,
    /// The version of the image.
    pub(crate) version: String,
    /// Its version in the old `compose.yaml`; `null` when that file has no such image.
    pub(crate) was: Option<String>,
    /// A digest pins it.
    pub(crate) pinned: bool,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, JsonSchema)]
#[cfg_attr(test, derive(serde::Deserialize))]
pub(crate) struct PreBackup {
    /// The tag of the backup.
    pub(crate) tag: String,
    /// The target, with no credentials and no query.
    pub(crate) target: String,
    /// `null` with `dry_run`.
    pub(crate) id: Option<String>,
    /// The bytes that the backup wrote; null when it did not run.
    pub(crate) bytes_written: Option<u64>,
    /// The seconds that it took; null when it did not run.
    pub(crate) elapsed_s: Option<u64>,
}

/// The installation that moves.
struct Here<'a> {
    /// The build of this binary.
    version: &'a str,
    folder: &'a Path,
    /// The command runs in the `cli` service, which sees `folder` alone.
    in_service: bool,
    owner: Owner,
}

/// What it moves to.
enum To<'a> {
    Release(Version),
    Folder(&'a Path),
}

/// An upgrade that passed every check, and the bytes of both files.
#[derive(Debug)]
struct Planned {
    doc: UpgradeDoc,
    /// The release that it counts as: the tag of the backup and the confirmation name it.
    release: Version,
    old: Vec<u8>,
    new: Vec<u8>,
}

pub(crate) fn command(args: &UpgradeArgs, out: &Out) -> u8 {
    run(args, out).unwrap_or_else(|code| code)
}

/// `Err` is the exit code after the problem is printed.
fn run(args: &UpgradeArgs, out: &Out) -> Result<u8, u8> {
    let failed = |failure: Failure| failure.print(out);
    let here = Here {
        version: env!("CARGO_PKG_VERSION"),
        folder: Path::new("."),
        in_service: in_cli_service(),
        owner: Owner::default(),
    };
    let github = GitHub::new().map_err(failed)?;
    let runtime = crate::runtime(out)?;
    let to = match (args.version, &args.from) {
        (Some(version), _) => To::Release(version),
        (None, Some(folder)) => To::Folder(folder),
        (None, None) => {
            let doc = runtime.block_on(next(&here, &github)).map_err(failed)?;
            return Ok(out.document(&doc, |style| render::upgrade::next(&doc, style)));
        }
    };
    let here = Here {
        owner: deploy::env::owner_here().map_err(|why| failed(why.into()))?,
        ..here
    };
    let Planned {
        mut doc,
        release,
        old,
        new,
    } = runtime
        .block_on(plan(&here, &to, &github))
        .map_err(failed)?;

    let tag = format!("pre-{release}");
    doc.backup = match Facts::default().target() {
        Ok(target) => Some(PreBackup {
            tag: tag.clone(),
            target: target.shown().to_owned(),
            id: None,
            bytes_written: None,
            elapsed_s: None,
        }),
        Err(Error::NoBackupTarget) => None,
        Err(e) => return Err(failed(Failure::store(&e))),
    };
    let command = match to {
        To::Release(version) => format!("bigbrotr upgrade {version}"),
        To::Folder(folder) => format!(
            "bigbrotr upgrade --from {}",
            shell_word(&folder.display().to_string())
        ),
    };
    if args.dry_run {
        doc.dry_run = true;
        doc.next = vec![command];
        return Ok(out.document(&doc, |style| {
            render::upgrade::checked(&doc, style) + &render::upgrade::done(&doc, style)
        }));
    }
    out.step(|style| render::upgrade::checked(&doc, style));
    confirmed(args, &doc, release, &command, out).map_err(failed)?;
    if let Some(before) = &mut doc.backup {
        let taken = backup(tag, out).inspect_err(|_| {
            out.line("The upgrade stopped before compose.yaml: that file was not changed.");
        })?;
        before.id = Some(taken.id);
        before.bytes_written = Some(taken.bytes_written);
        before.elapsed_s = Some(taken.elapsed_s);
    }
    place(&here, &old, &new, &command)
        .map_err(|failure| failed(after_backup(failure, doc.backup.as_ref())))?;
    Ok(out.document(&doc, |style| render::upgrade::done(&doc, style)))
}

/// `failure` after the backup `taken`: that backup is complete, so the person has to know it.
fn after_backup(mut failure: Failure, taken: Option<&PreBackup>) -> Failure {
    if let Some((backup, id)) = taken.and_then(|b| Some((b, b.id.as_ref()?))) {
        let PreBackup { tag, target, .. } = backup;
        let said = format!("; the backup {id} ({tag}) is complete and stays at {target}");
        failure.problem.detail.push_str(&said);
    }
    failure
}

/// Without a backup target the upgrade cannot be rolled back, so it goes on only with the name of the release. A
/// `--confirm` that names another one is refused with a target too.
fn confirmed(
    args: &UpgradeArgs,
    doc: &UpgradeDoc,
    release: Version,
    command: &str,
    out: &Out,
) -> Result<(), Failure> {
    let confirm = args.confirm.as_deref();
    if doc.backup.is_some() && confirm.is_none() {
        return Ok(());
    }
    let (title, effect) = if doc.backup.is_some() {
        ("upgrade", "moves this installation to another release")
    } else {
        (
            "upgrade without a backup target",
            "leaves no way to roll back",
        )
    };
    let action = Action {
        title,
        effect,
        command,
        name: &release.to_string(),
        also: doc.to.as_deref(),
        asks: "the version",
    };
    match action.confirm(confirm)? {
        Confirm::Given => Ok(()),
        Confirm::Ask => action.ask(out, render::upgrade::no_way_back),
    }
}

/// The backup with `tag`, as `bigbrotr backup run --tag` takes it.
fn backup(tag: String, out: &Out) -> Result<RunDoc, u8> {
    let run = BackupCmd::Run {
        take_over: false,
        tag: Some(tag),
        facts: Facts::default(),
    };
    crate::with_store(User::Admin, out, async |store| {
        let begin = &mut |plan: &Plan| crate::begins(plan, out);
        match OpsCmd::Backup(run).run_with(&store, begin).await {
            Ok(OpsReport::Backup(BackupReport::Run(doc))) => Ok(*doc),
            Ok(_) => Err(Failure::internal(
                "the backup gave another report".into(),
                "a backup run ends with its own document".into(),
            )),
            Err(e) => Err(Failure::store(&e)),
        }
    })
}

fn document(here: &Here<'_>) -> UpgradeDoc {
    UpgradeDoc {
        format: UpgradeFormat::V1,
        ok: true,
        from: here.version.to_owned(),
        to: None,
        released: None,
        newest: None,
        candidate: false,
        source: None,
        images: Vec::new(),
        backup: None,
        dry_run: false,
        kept: None,
        wrote: None,
        next: Vec::new(),
    }
}

/// The newest release that the installation can take, and the newest of all.
async fn next(here: &Here<'_>, github: &GitHub) -> Result<UpgradeDoc, Failure> {
    let own = own(here)?.release;
    let releases = github.releases().await?;
    let takes = |v: Version| can_take(own, v).is_ok();
    let next = releases
        .iter()
        .filter(|r| takes(r.version))
        .max_by_key(|r| r.version);
    let newest = releases.iter().map(|r| r.version).max();
    Ok(UpgradeDoc {
        to: next.map(|r| r.version.to_string()),
        released: next.and_then(|r| r.day.clone()),
        newest: newest.map(|v| v.to_string()),
        next: next
            .map(|r| format!("bigbrotr upgrade {}", r.version))
            .into_iter()
            .collect(),
        ..document(here)
    })
}

/// Every check of the upgrade, with nothing written: the release, the two files of the folder, the fetch, the checksum
/// and the version that the new file names.
async fn plan(here: &Here<'_>, to: &To<'_>, github: &GitHub) -> Result<Planned, Failure> {
    let own = own(here)?;
    if let To::Release(version) = to {
        takes(&own, *version)?;
    }
    let old = here.owner.bytes(&here.folder.join(COMPOSE)).map_err(|e| {
        Failure::config(
            format!("{COMPOSE} of this folder cannot be read"),
            format!("{e}; upgrade runs in the install folder; nothing was changed"),
            Vec::new(),
        )
    })?;
    here.keeps(&old)?;
    // Here, and not first at the exchange: a backup of hours stands between the two.
    access(here.folder, Access::WRITE_OK | Access::EXEC_OK)
        .map_err(|e| not_writable(&e.into(), "nothing was changed"))?;
    let (sums, new) = match to {
        To::Release(version) => github.files(*version).await?,
        To::Folder(folder) => (
            candidate(here, folder, SUMS)?,
            candidate(here, folder, COMPOSE)?,
        ),
    };
    verify(&String::from_utf8_lossy(&sums), &new).map_err(|why| {
        Failure::new(
            Class::Check,
            ProblemType::UpgradeRefused,
            format!("the new {COMPOSE} failed its check"),
            format!("{why}; nothing was changed"),
            Vec::new(),
        )
    })?;
    let compose = String::from_utf8_lossy(&new);
    let build = build_of(&compose).ok_or_else(|| {
        refused(
            format!("the new {COMPOSE} names no version"),
            "the first line of a build names it, as BigBrotr 0.5.0",
            Vec::new(),
        )
    })?;
    match to {
        To::Release(version) if build.name != version.to_string() => {
            return Err(refused(
                format!("the {COMPOSE} of the release {version} names another version"),
                &format!("its first line names {}", build.name),
                Vec::new(),
            ));
        }
        To::Release(_) => {}
        To::Folder(_) => takes(&own, build.release)?,
    }
    let before = images(&String::from_utf8_lossy(&old));
    let images = images(&compose).into_iter().map(|new| Image {
        was: before
            .iter()
            .find(|old| old.name == new.name)
            .map(|old| old.version.clone()),
        name: new.name,
        version: new.version,
        pinned: new.pinned,
    });
    let doc = UpgradeDoc {
        candidate: matches!(to, To::Folder(_)),
        source: Some(match to {
            To::Release(version) => format!("{}/tag/v{version}", github::PAGE),
            To::Folder(folder) => folder.display().to_string(),
        }),
        images: images.collect(),
        kept: Some(here.kept()),
        wrote: Some(COMPOSE.to_owned()),
        next: steps(),
        to: Some(build.name),
        ..document(here)
    };
    Ok(Planned {
        doc,
        release: build.release,
        old,
        new,
    })
}

fn own(here: &Here<'_>) -> Result<Build, Failure> {
    here.version
        .parse()
        .map_err(|e| Failure::internal("this binary has no release version".into(), e))
}

/// The rule of docs/spec/deploy.md#which-release; a refusal names the release to take first.
fn takes(own: &Build, to: Version) -> Result<(), Failure> {
    match can_take(own.release, to) {
        Ok(()) => Ok(()),
        Err(NotTaken::First(first)) => Err(refused(
            format!("this installation runs {} and cannot take {to}", own.name),
            &format!("upgrades go one release at a time, so {first} comes first"),
            vec![format!("bigbrotr upgrade {first}")],
        )),
        Err(NotTaken::NotNewer) => Err(refused(
            format!(
                "{to} is not newer than {}, which this installation runs",
                own.name
            ),
            "an older release comes back with a rollback, never with an upgrade",
            vec!["bigbrotr upgrade".into()],
        )),
    }
}

/// A file of the folder of `--from`.
fn candidate(here: &Here<'_>, folder: &Path, name: &str) -> Result<Vec<u8>, Failure> {
    let path = folder.join(name);
    fs::read(&path).map_err(|e| {
        let mut failure = refused(
            format!("{} cannot be read", path.display()),
            &format!("{e}; the folder of --from holds {COMPOSE} and {SUMS}"),
            Vec::new(),
        );
        if let Some(why) = out_of_sight(here.in_service, folder, COPY_FOLDER) {
            failure.problem.detail.push_str(&format!("\n{why}"));
        }
        failure
    })
}

fn refused(title: String, detail: &str, fix: Vec<String>) -> Failure {
    let detail = format!("{detail}; nothing was changed");
    Failure::new(
        Class::Usage,
        ProblemType::UpgradeRefused,
        title,
        detail,
        fix,
    )
}

/// The install folder takes no new file: a retry without a change of it fails again.
fn not_writable(e: &io::Error, state: &str) -> Failure {
    Failure::config(
        "the install folder cannot be written".into(),
        format!("{e}; upgrade puts a new {COMPOSE} there and keeps the old one beside it; {state}"),
        vec!["ls -ld .".into()],
    )
}

impl Here<'_> {
    /// The name of the file that keeps `compose.yaml` for the rollback.
    fn kept(&self) -> String {
        format!("{COMPOSE}.{}", self.version)
    }

    /// The path of `kept`, when `old` can go there: a file that is there already is the way back of an earlier
    /// upgrade, so it is never written over.
    fn keeps(&self, old: &[u8]) -> Result<PathBuf, Failure> {
        let name = self.kept();
        let path = self.folder.join(&name);
        match fs::read(&path) {
            Ok(there) if there == old => Ok(path),
            Err(e) if e.kind() == ErrorKind::NotFound => Ok(path),
            Err(e) => Err(refused(
                format!("{name} cannot be read"),
                &e.to_string(),
                Vec::new(),
            )),
            Ok(_) => Err(refused(
                format!("{name} is there already and is another file than {COMPOSE}"),
                "it is the way back of an earlier upgrade; move it away when you no longer need it",
                vec![format!("mv {name} {name}.before")],
            )),
        }
    }
}

/// Keeps `old` beside `compose.yaml`, then puts `new` in its place. Each is a whole file at every instant, so a crash
/// leaves the old one or the new one, and the old one is kept before it goes.
fn place(here: &Here<'_>, old: &[u8], new: &[u8], command: &str) -> Result<(), Failure> {
    let not_written = |e: io::Error| {
        let state = format!("the old {COMPOSE} is in its place");
        match e.kind() {
            ErrorKind::PermissionDenied | ErrorKind::ReadOnlyFilesystem => not_writable(&e, &state),
            // A full disk, or a fault of it: a retry can succeed.
            _ => Failure::internal(
                format!("{COMPOSE} was not written"),
                format!("{e}; {state}"),
            ),
        }
    };
    let folder = File::open(here.folder).map_err(not_written)?;
    folder.lock().map_err(not_written)?;
    let path = here.folder.join(COMPOSE);
    if fs::read(&path).map_err(not_written)? != old {
        // The first of two upgrades at once has written it.
        return Err(refused(
            format!("{COMPOSE} changed while upgrade ran"),
            "another upgrade or a person wrote it",
            vec![command.to_owned()],
        ));
    }
    let kept = here.keeps(old)?;
    let mode = fs::metadata(&path).map_err(not_written)?.mode() & 0o777;
    deploy::env::replace(&kept, old, mode, here.owner)
        .and_then(|()| deploy::env::replace(&path, new, mode, here.owner))
        .map_err(not_written)
}
