//! `pass`: one validation pass on an installation, from the candidates to both files (docs/spec/census.md#seeds-first).
//! gates/seeds/pass says what it needs.
//!
//! The folder of the pass keeps what is done, each step after it ended: the candidates (`candidates.txt`), how many of
//! them `relay add` asked, and the window. So a run can end anywhere, by Ctrl-C, an error or a restart of the host, and
//! the same command goes on from there. No step does harm twice: `relay add` of a relay that is known changes nothing, and
//! both files are written whole or not at all. From its first step to its last a pass holds the record (scratch.rs), so no
//! other pass and no `build` of this host works on it.

use std::fs::{self, File};
use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::Duration;

use clap::Parser;
use clickhouse::Client;
use serde::{Deserialize, Serialize};

use crate::installation::Installation;
use crate::list::{self, Exclude};
use crate::{build, candidates, cdn, file};

/// The URLs of one `relay add`: a run that ends in one asks at most these again.
const BATCH: usize = 200;
/// How often the wait looks whether the installation still runs the build of the window.
const LOOK_S: u64 = 600;
/// The events of the monitors that count: those of the last day.
const SINCE_S: u64 = 86_400;

#[derive(clap::Args)]
pub struct Args {
    /// The folder of the installation: the staging instance of the project
    #[arg(long, value_name = "DIR", default_value = candidates::STAGING)]
    installation: PathBuf,
    /// Its ClickHouse on this host; the login is `admin`, with the password that its folder holds
    #[arg(long, value_name = "HOST:PORT", default_value = "127.0.0.1:28123")]
    clickhouse: String,
    /// The hours of the window, which starts when `relay add` has asked every candidate
    #[arg(long, default_value_t = list::HOURS, value_parser = clap::value_parser!(u64).range(list::HOURS..=168))]
    hours: u64,
    /// The folder of the files: seeds-exclude.txt is read there, seeds.txt and cdn-ranges.txt are written there
    #[arg(long, value_name = "DIR", default_value_os_t = build::config())]
    config: PathBuf,
    /// The folder of this pass; an empty or a new one begins a new pass
    #[arg(
        long,
        value_name = "DIR",
        default_value = "/work/scratch/gates/seeds/pass"
    )]
    work: PathBuf,
    /// Run the self-test: a pass with stops on a fixture record (BB_TEST_CLICKHOUSE, BB_TEST_POSTGRES) and a program of
    /// the test in place of an installation
    #[arg(long)]
    self_test: bool,
}

pub async fn run(args: Args) -> Result<String, String> {
    if args.self_test {
        return crate::fixture::pass().await;
    }
    let installation = Installation::at(&args.installation)?;
    let ch = build::admin(installation.folder(), &args.clickhouse)?;
    // One name for one folder, from wherever the command is given; `current` in it stays a name.
    let folder = std::path::absolute(&args.installation).map_err(|e| e.to_string())?;
    let pass = Pass {
        folder: folder.components().collect(),
        ch: &ch,
        hours: args.hours,
        config: args.config,
        work: args.work,
        batch: BATCH,
    };
    pass.run(&Host).await
}

/// What a pass takes from outside the installation. The self-test gives its own, so it waits for nothing.
pub trait Outside {
    fn now(&self) -> u64;
    async fn wait(&self, seconds: u64) -> Result<(), String>;
    /// Writes the CDN ranges to `out`.
    fn cdn(&self, out: &Path) -> Result<String, String>;
}

struct Host;

impl Outside for Host {
    fn now(&self) -> u64 {
        file::now_s()
    }

    async fn wait(&self, seconds: u64) -> Result<(), String> {
        tokio::time::sleep(Duration::from_secs(seconds)).await;
        Ok(())
    }

    fn cdn(&self, out: &Path) -> Result<String, String> {
        cdn::run(ranges(out)?)
    }
}

/// The arguments of `cdn --out` for `out`.
pub fn ranges(out: &Path) -> Result<cdn::Args, String> {
    #[derive(Parser)]
    struct Cdn {
        #[command(flatten)]
        args: cdn::Args,
    }
    let words = ["cdn".as_ref(), "--out".as_ref(), out.as_os_str()];
    let parsed = Cdn::try_parse_from(words).map_err(|e| e.to_string())?;
    Ok(parsed.args)
}

/// What the folder of the pass keeps, in `pass.json`.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct State {
    /// The folder of the installation, as it was given.
    installation: PathBuf,
    /// The header line `staging`: that folder, and the version and the commit that it runs.
    staging: String,
    /// How many lines of `candidates.txt` `relay add` has asked.
    pub asked: usize,
    pub window: Option<(u64, u64)>,
    pub done: bool,
}

pub struct Pass<'a> {
    pub folder: PathBuf,
    /// Its ClickHouse, with a login that may create a database.
    pub ch: &'a Client,
    pub hours: u64,
    pub config: PathBuf,
    pub work: PathBuf,
    pub batch: usize,
}

impl Pass<'_> {
    pub async fn run(&self, outside: &impl Outside) -> Result<String, String> {
        let work = self.work.display();
        let excluded = self.config.join("seeds-exclude.txt");
        // What a window of hours would end in an error for is looked at first.
        Exclude::read(&excluded)?;
        fs::create_dir_all(&self.work).map_err(|e| format!("create {work}: {e}"))?;
        let lock = File::create(self.work.join("lock")).map_err(|e| format!("{work}/lock: {e}"))?;
        lock.try_lock()
            .map_err(|_| format!("another pass runs in {work}"))?;

        let mut state = self.state()?;
        if state != State::default() && state.installation != self.folder {
            return Err(format!(
                "{work} holds a pass on {}: give another folder with --work",
                state.installation.display()
            ));
        }
        let (seeds, ranges) = (
            self.config.join("seeds.txt"),
            self.config.join("cdn-ranges.txt"),
        );
        if state.done {
            return Ok(format!(
                "pass: done before, nothing to do: it wrote {} and {}. For a new pass remove the folder {work}",
                seeds.display(),
                ranges.display()
            ));
        }
        let installation = Installation::at(&self.folder)?;
        let hold = build::may_build(self.ch).await?;
        let mut running = self.running(&installation)?;
        let window = loop {
            if state.staging != running {
                if !state.staging.is_empty() {
                    println!(
                        "pass: the installation runs another build now, {running}: its candidates are asked again, and \
                         the window starts again"
                    );
                }
                state = State {
                    installation: self.folder.clone(),
                    staging: running.clone(),
                    ..State::default()
                };
                self.keep(&state)?;
            }
            self.ask(&installation, &mut state, outside.now())?;
            let window = match state.window {
                Some(window) => window,
                None => {
                    let from = outside.now().div_ceil(60) * 60;
                    *state.window.insert((from, from + self.hours * 3600))
                }
            };
            self.keep(&state)?;
            println!(
                "pass: the window is {} to {}; the run can end and start again at any time",
                file::minute(window.0),
                file::minute(window.1)
            );
            running = self
                .wait(&installation, &state.staging, window.1, outside)
                .await?;
            if running == state.staging {
                break window;
            }
        };

        println!("pass: {}", outside.cdn(&ranges)?);
        let exclude = Exclude::read(&excluded)?;
        let now = outside.now();
        let built = build::build(self.ch, &hold, window, &state.staging, &exclude, now).await;
        let (text, summary) = built.map_err(|e| {
            format!(
                "{e}\nThe same command reads the record of this window once more; for a new window remove \
                 {work}/pass.json first"
            )
        })?;
        file::replace_text(&seeds, &text)?;
        state.done = true;
        self.keep(&state)?;
        Ok(format!(
            "pass: {summary}\npass: done: {} and {} are written; read their difference as code, then commit them",
            seeds.display(),
            ranges.display()
        ))
    }

    /// The state of the folder; a new one has none.
    pub fn state(&self) -> Result<State, String> {
        let path = self.work.join("pass.json");
        match fs::read_to_string(&path) {
            Ok(text) => serde_json::from_str(&text).map_err(|e| format!("{}: {e}", path.display())),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(State::default()),
            Err(e) => Err(format!("read {}: {e}", path.display())),
        }
    }

    fn keep(&self, state: &State) -> Result<(), String> {
        let text = serde_json::to_string_pretty(state).map_err(|e| e.to_string())?;
        file::replace_text(&self.work.join("pass.json"), &(text + "\n"))
    }

    /// The header line `staging` of the build that the installation runs now. An installation whose record cannot make a
    /// list is an error.
    fn running(&self, installation: &Installation) -> Result<String, String> {
        let meta = installation.meta()?;
        if !meta.reads_registry {
            return Err(format!(
                "the installation in {} does not measure and collect the relays that are added to it: a pass needs both \
                 roles and [collect] relays = \"discovered\"",
                self.folder.display()
            ));
        }
        let revision = meta.commit.unwrap_or_else(|| format!("v{}", meta.version));
        build::staging(
            &self.folder.display().to_string(),
            &meta.version,
            &commit(&revision)?,
        )
    }

    /// The candidates of the pass, written once, each one given to `relay add`.
    fn ask(&self, installation: &Installation, state: &mut State, now: u64) -> Result<(), String> {
        let path = self.work.join("candidates.txt");
        if !path.exists() {
            let ways = format!(
                "Wait until it collected some, or take the candidates of the public feed, which asks its relays: \
                 gates/seeds/candidates --feed --out {}, then this command again",
                path.display()
            );
            let raw = candidates::recorded(installation, now.saturating_sub(SINCE_S), &ways)?;
            println!("pass: {}", candidates::write(&path, &raw, now)?);
        }
        let text =
            fs::read_to_string(&path).map_err(|e| format!("read {}: {e}", path.display()))?;
        let urls: Vec<String> = text
            .lines()
            .filter(|l| !l.is_empty() && !l.starts_with('#'))
            .map(str::to_owned)
            .collect();
        if urls.is_empty() {
            return Err(format!("{} holds no URL", path.display()));
        }
        while let Some(batch) = urls.get(state.asked..).filter(|left| !left.is_empty()) {
            let batch = &batch[..batch.len().min(self.batch)];
            let got = installation.add(batch)?;
            state.asked += batch.len();
            self.keep(state)?;
            println!(
                "pass: relay add {} of {}: added {}, known {}, waiting for their next check {}",
                state.asked,
                urls.len(),
                got.added,
                got.known,
                got.waiting
            );
        }
        Ok(())
    }

    /// Waits until `until`, and gives the build that the installation runs then, or the other one that it runs before.
    async fn wait(
        &self,
        installation: &Installation,
        build: &str,
        until: u64,
        outside: &impl Outside,
    ) -> Result<String, String> {
        loop {
            let left = until.saturating_sub(outside.now());
            if left == 0 {
                return self.running(installation);
            }
            outside.wait(left.min(LOOK_S)).await?;
            match self.running(installation) {
                Ok(now) if now != build => return Ok(now),
                Ok(_) => {}
                // It can be a restart: the last look, at the end of the window, says when it is not.
                Err(e) => println!("pass: {e}; the wait goes on"),
            }
        }
    }
}

/// The 40 digits of `revision` in the checkout that holds this tool.
pub fn commit(revision: &str) -> Result<String, String> {
    let out = Command::new("git")
        .args([
            "-C",
            env!("CARGO_MANIFEST_DIR"),
            "rev-parse",
            "--verify",
            "--quiet",
        ])
        .arg(format!("{revision}^{{commit}}"))
        .output()
        .map_err(|e| format!("git: {e}"))?;
    match out.status.success() {
        true => Ok(String::from_utf8_lossy(&out.stdout).trim().to_owned()),
        false => Err(format!(
            "this checkout does not hold the commit {revision}, which the installation runs: git fetch --tags origin"
        )),
    }
}
