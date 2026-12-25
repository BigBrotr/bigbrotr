//! Lane deploy inside the binary: `config env` and `completions` (docs/spec/cli.md#short-commands,
//! docs/spec/deploy.md#compose).

mod dotenv;
pub(crate) mod env;
pub(crate) mod owner;

use std::fmt::Write as _;
use std::path::Path;

use bigbrotr_store::applied;
use bigbrotr_store::ops::backup::COPIES;
use bigbrotr_store::ops::doctor::WrongFolder;
use schemars::JsonSchema;
use serde::Serialize;

use crate::cli::{Failure, Global, Out, Shell, Style};
use crate::config::seeds::Seeds;
use crate::config::{Checked, Config, Finding, NO_FILE};

/// The command that starts what `config env` wrote.
const START: &str = "docker compose up -d";

/// `bigbrotr.config.env/1`: what one `config env` did.
#[derive(Debug, Serialize, JsonSchema)]
pub(crate) struct ConfigEnvDoc {
    format: ConfigEnvFormat,
    ok: bool,
    /// The files that it wrote, in the order of the writes. A file that already has its bytes is not written.
    files: Vec<String>,
    /// The bind folders that it made, owned by `BIGBROTR_UID`.
    folders: Vec<String>,
    /// The bind folders outside the install folder that are not mounted where the command ran: neither made nor
    /// checked. The first command of `then` makes them.
    not_mounted: Vec<String>,
    /// The Compose project of the installation, which names its containers.
    project: String,
    /// The commands to run now, in their order.
    then: Vec<String>,
}

#[derive(Debug, Serialize, JsonSchema)]
enum ConfigEnvFormat {
    #[serde(rename = "bigbrotr.config.env/1")]
    V1,
}

/// `file` with no look at a key file.
fn read(file: &Path) -> Checked {
    let seeds = crate::config::seeds::Seeds::load();
    crate::config::check(file, crate::date::today(), seeds)
}

fn checked(file: &Path) -> Checked {
    let mut checked = read(file);
    checked.key_files(|name| std::env::var(name).ok());
    checked
}

/// `config env` of the file at `file`.
pub(crate) fn write(file: &Path) -> Result<env::Written, Failure> {
    env::write(env::Run::Again, || {
        let checked = checked(file);
        env::Toml::of(&checked).ok_or_else(|| {
            Failure::config(
                "config env wrote nothing".to_owned(),
                checked
                    .errors
                    .first()
                    .map_or(String::new(), |f| f.message.clone()),
                vec![format!(
                    "bigbrotr config check -c {}",
                    bigbrotr_core::shell_word(&file.display().to_string())
                )],
            )
        })
    })
}

/// Whether `path` is a file in `secrets/` of the install folder that the working folder is, there or not.
fn is_of_here(path: &Path) -> bool {
    let real = |path: &Path| std::fs::canonicalize(path.parent()?).ok();
    env::is_install_folder()
        && real(path).is_some_and(|folder| real(Path::new(env::IDENTITY)) == Some(folder))
}

/// Whose the key file `path` is, and whom `bigbrotr key` gives it.
pub(crate) fn owner_of_key(path: &Path) -> Result<owner::Owner, env::Refusal> {
    if is_of_here(path) {
        env::owner_here()
    } else {
        Ok(owner::Owner::default())
    }
}

/// `config env` after a new key at `path`, so `.env` names it: the files that it wrote. None for a key that is not the
/// identity key of an install folder that the working folder is: no `.env` names it.
pub(crate) fn after_key(global: &Global, path: &Path) -> Result<Vec<String>, Failure> {
    if path.file_name() == Path::new(env::IDENTITY).file_name() && is_of_here(path) {
        write(&global.config).map(|written| written.files)
    } else {
        Ok(Vec::new())
    }
}

/// `bigbrotr config env`: write `deploy/`, the marked block of `.env` and the bind folders from `bigbrotr.toml`.
///
/// Refused before the first file on a record that this release cannot use: after an upgrade the roles of the release
/// before still run then, and go on.
pub(crate) fn config_env(global: &Global, out: &Out) -> Result<u8, Failure> {
    if let Some(why) = crate::refused_record(out) {
        return Err(Failure::store(&why));
    }
    let written = write(&global.config)?;
    let doc = ConfigEnvDoc {
        format: ConfigEnvFormat::V1,
        ok: true,
        files: written.files,
        folders: written.folders,
        not_mounted: written.unseen,
        project: written.project,
        then: written.make.into_iter().chain([START.into()]).collect(),
    };
    Ok(out.document(&doc, |style| text(&doc, style)))
}

fn text(doc: &ConfigEnvDoc, style: &Style) -> String {
    let mut s = String::new();
    let sep = if style.tty { ' ' } else { '\t' };
    let done = [("made", &doc.folders), ("wrote", &doc.files)];
    for (did, names) in done {
        for name in names {
            let _ = writeln!(s, "{}{sep}{did}{sep}{name}", style.ok());
        }
    }
    if doc.files.is_empty() && doc.folders.is_empty() {
        let _ = writeln!(s, "{}{sep}every generated file is current", style.ok());
    }
    for name in &doc.not_mounted {
        let _ = writeln!(
            s,
            "{}{sep}{name} is not mounted here, so it was neither made nor checked",
            style.attention()
        );
    }
    if !style.quiet {
        let _ = writeln!(s, "project{sep}{}", doc.project);
        for command in &doc.then {
            let _ = writeln!(s, "then: {command}");
        }
    }
    s
}

/// The install folder in `config check`: what `config env` made of the checked file.
#[derive(Debug, Serialize, JsonSchema)]
pub(crate) struct FilesPlan {
    /// `deploy/`, the marked block of `.env` and the bind folders are as `config env` makes them now.
    pub(crate) generated_current: bool,
    /// `BIGBROTR_DATA` as `.env` names it.
    pub(crate) data: String,
    /// `BIGBROTR_UID`.
    pub(crate) uid: u32,
    /// The bytes that can still be written in the data folder; `null` when it is not mounted here.
    pub(crate) free_bytes: Option<u64>,
    /// The bind folders that are not mounted here, so their owner was not checked.
    pub(crate) not_mounted: Vec<String>,
}

/// The rules of the findings of an install folder: they are no errors of the file.
pub(crate) const RULES: [&str; 3] = ["install-folder", "bind-folder", "generated-files"];

/// Compares the working folder with what `config env` makes of the checked file, and adds what differs to its findings
/// (docs/spec/config.md#errors). `None`: the file has an error, or the working folder is not its install folder. The
/// second value is for the comparison with the running roles.
pub(crate) fn check(checked: &mut Checked) -> Option<(FilesPlan, applied::Installed)> {
    let installed = env::installed(env::Toml::of(checked)?)?;
    let finding = |rule: &str, message: String| Finding {
        key: String::new(),
        line: None,
        column: None,
        rule: rule.into(),
        message,
    };
    let [install, bind, generated] = RULES;
    let found = match installed {
        Ok(found) => found,
        Err(refusal) => {
            let message = format!("{}: {}", refusal.what, refusal.fix.join("; "));
            checked.errors.push(finding(install, message));
            return None;
        }
    };
    checked.errors.extend(found.foreign.iter().map(|folder| {
        let refusal = found.owned_by(folder);
        finding(
            bind,
            format!("{}: {}", refusal.what, refusal.fix.join("; ")),
        )
    }));
    if !found.stale.is_empty() {
        let message = format!(
            "generated files stale: {}; bigbrotr config env && {START}",
            found.stale.join(", ")
        );
        checked.warnings.push(finding(generated, message));
    }
    let now = found.now();
    let files = FilesPlan {
        generated_current: now.current,
        data: found.data,
        uid: found.uid,
        free_bytes: found.free,
        not_mounted: found.unseen,
    };
    Some((files, now))
}

/// The file of `path` as the roles have it: in its install folder the copy that the last `config env` wrote, so an
/// edited file with an error in it hides nothing of the installation, else the file itself. `None`: it has an error.
pub(crate) fn applied_file(path: &Path) -> Option<Checked> {
    let edited = read(path);
    let copy = (env::is_install_folder() && env::is_own_file(&edited.text))
        .then(|| last_file(crate::config::seeds::Seeds::load()).ok());
    let file = copy.flatten().unwrap_or(edited);
    file.config().is_some().then_some(file)
}

/// The copy of `bigbrotr.toml` that the last `config env` wrote for the backup (docs/spec/deploy.md#install-files): the
/// file that the installation runs on once its `docker compose up -d` has ended.
pub(crate) fn last_file(seeds: Option<Result<Seeds, String>>) -> Result<Checked, String> {
    let path = format!("{COPIES}/bigbrotr.toml");
    let last = crate::config::check(Path::new(&path), crate::date::today(), seeds);
    match last.errors.first() {
        None => Ok(last),
        Some(error) if error.rule == NO_FILE => Err(format!("{path} is missing")),
        Some(_) => Err(format!("{path} has an error")),
    }
}

/// The keys of `last_file` when `file` is the `bigbrotr.toml` of the install folder that the working folder is.
pub(crate) fn copy_of(file: &Checked) -> Option<Config> {
    let of_folder = env::is_install_folder() && env::is_own_file(&file.text);
    let mut last = of_folder.then(|| last_file(Seeds::load()).ok()).flatten()?;
    last.readable()
}

/// The file of `-c` and its install folder, for `status` and `doctor`. `None`: the working folder is not its install
/// folder, and this is not the service `reader`.
pub(crate) fn file(path: &Path) -> Option<applied::File> {
    let error = |file: &Checked| file.errors.first().map(|e| e.message.clone());
    if let Some(installed) = crate::caller::installed() {
        // That service has no key file (docs/spec/security.md#secrets), so there a missing one says nothing.
        let file = read(path);
        return Some(applied::File {
            path: path.display().to_string(),
            error: error(&file),
            hash: file.hash,
            installed: Some(installed),
        });
    }
    let checked = checked(path);
    // One that cannot be read, as while an editor saves it, is the file of the folder with an error.
    let is_other = checked.hash.is_some() && !env::is_own_file(&checked.text);
    if !env::is_install_folder() || is_other {
        return None;
    }
    let toml = env::Toml::of(&checked);
    let installed = toml.and_then(env::installed).and_then(Result::ok);
    Some(applied::File {
        path: path.display().to_string(),
        error: error(&checked),
        hash: checked.hash,
        installed: installed.map(|found| found.now()),
    })
}

/// The bind folders of another uid, in which a service cannot write, for `doctor` (docs/spec/deploy.md#data-folder).
/// `file`: the one of `-c`.
pub(crate) fn wrong_folders(file: &Path) -> Vec<WrongFolder> {
    let read = || env::installed(env::Toml::of(&checked(file))?)?.ok();
    let wrong = |found: env::Installed| -> Vec<WrongFolder> {
        let of = |folder: &(String, u32)| {
            let refusal = found.owned_by(folder);
            WrongFolder {
                path: folder.0.clone(),
                detail: refusal.what,
                fix: refusal.fix,
            }
        };
        found.foreign.iter().map(of).collect()
    };
    read().map(wrong).unwrap_or_default()
}

/// `bigbrotr completions <shell>`: the completion script on stdout, from the command tree of this binary.
pub(crate) fn completions(shell: Shell, out: &Out) -> Result<u8, Failure> {
    use clap_complete::Shell as Of;
    let shell = match shell {
        Shell::Bash => Of::Bash,
        Shell::Zsh => Of::Zsh,
        Shell::Fish => Of::Fish,
    };
    let mut script = Vec::new();
    clap_complete::generate(
        shell,
        &mut crate::cli::help::command(),
        "bigbrotr",
        &mut script,
    );
    let script = String::from_utf8(script).map_err(|e| {
        Failure::internal("the completion script is not text".into(), e.to_string())
    })?;
    Ok(out.raw(&script))
}
