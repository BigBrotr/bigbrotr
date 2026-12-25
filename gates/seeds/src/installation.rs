//! An installation of BigBrotr as a person has it: the program `./bigbrotr` of its folder and the public documents that
//! it prints (docs/spec/cli.md#output, docs/spec/api.md#documents), never its tables. A read of the record asks no relay.

use std::io::{BufRead, BufReader, Write};
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};

use serde_json::Value;

/// The largest page of a list.
const PAGE: &str = "500";

pub struct Installation {
    program: PathBuf,
}

/// What the installation says of itself.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Meta {
    /// `MAJOR.MINOR.PATCH`.
    pub version: String,
    /// The first digits of the commit of a build that is not a release.
    pub commit: Option<String>,
    /// Collect and the census run, and both take the relays of the registry, not of a list.
    pub reads_registry: bool,
}

/// What `relay add` did with the URLs: relays now, relays before, and the ones that wait for their next check.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Added {
    pub added: u64,
    pub known: u64,
    pub waiting: u64,
}

/// The relays that the monitors of the network name in a record, or why the record names none.
#[derive(Debug, PartialEq, Eq)]
pub enum Monitored {
    Relays(Vec<String>),
    None(String),
}

impl Installation {
    /// The installation in `dir`, or the one that `current` in it names (deploy/staging/install).
    pub fn at(dir: &Path) -> Result<Installation, String> {
        let programs = [dir.join("bigbrotr"), dir.join("current/bigbrotr")];
        let program = programs.into_iter().find(|p| p.is_file());
        program
            .map(|program| Installation { program })
            .ok_or_else(|| {
                format!(
                    "no installation in {0}: neither {0}/bigbrotr nor {0}/current/bigbrotr is there",
                    dir.display()
                )
            })
    }

    /// The folder of the installation.
    pub fn folder(&self) -> &Path {
        self.program.parent().unwrap_or(Path::new("."))
    }

    /// Runs the program on `input` and gives each line that it prints to `line`. Its own words of an error go to the
    /// terminal: they are the product's, which prints no text of a relay raw.
    fn run(
        &self,
        args: &[&str],
        input: Option<&str>,
        mut line: impl FnMut(Value) -> Result<(), String>,
    ) -> Result<(), String> {
        let asked = format!("bigbrotr {}", args.join(" "));
        let failed = |e: std::io::Error| format!("{asked}: {e}");
        let stdin = input.map_or_else(Stdio::null, |_| Stdio::piped());
        let mut command = Command::new(&self.program);
        command.args(args).stdin(stdin).stdout(Stdio::piped());
        let mut child = Running(command.spawn().map_err(failed)?);
        if let (Some(text), Some(mut stdin)) = (input, child.0.stdin.take()) {
            // The program reads its input whole before it prints; one that ended first says why with its exit code.
            let _ = stdin.write_all(text.as_bytes());
        }
        if let Some(out) = child.0.stdout.take() {
            for text in BufReader::new(out).lines() {
                let doc = serde_json::from_str(&text.map_err(failed)?)
                    .map_err(|_| format!("{asked}: a line that is no JSON document"))?;
                line(doc).map_err(|e| format!("{asked}: {e}"))?;
            }
        }
        // 3: a finding of a command that did its work, as one URL that `relay add` refused (docs/spec/cli.md#exit-codes).
        match child.0.wait().map_err(failed)?.code() {
            Some(0 | 3) => Ok(()),
            Some(code) => Err(format!("{asked} ended with exit {code}; it says why above")),
            None => Err(format!("{asked} was stopped by a signal")),
        }
    }

    pub fn meta(&self) -> Result<Meta, String> {
        let mut meta = None;
        self.run(&["meta", "--json"], None, |doc| {
            let roles = field(&doc, "collection.roles", Value::as_array)?;
            let runs = |role: &str| roles.iter().any(|r| r == role);
            let version = field(&doc, "software.version", Value::as_str)?;
            let commit = field(&doc, "software.commit", or_null(Value::as_str))?;
            let scope = field(&doc, "collection.scope", Value::as_str)?;
            meta = Some(Meta {
                version: version.split('+').next().unwrap_or(version).to_owned(),
                commit: commit.map(str::to_owned),
                reads_registry: runs("collect") && runs("census") && scope == "registry",
            });
            Ok(())
        })?;
        meta.ok_or_else(|| "bigbrotr meta printed nothing".to_owned())
    }

    /// The `d` tags of the events of kind 30166 in the record with a `created_at` from `since` on: the relays that the
    /// monitors of the network name.
    pub fn monitored(&self, since: u64) -> Result<Monitored, String> {
        let since = since.to_string();
        let args = [
            "query", "--kinds", "30166", "--since", &since, "--all", "--limit", PAGE, "--json",
        ];
        let (mut events, mut skipped, mut urls) = (0u64, false, Vec::new());
        self.run(&args, None, |page| {
            let missing = field(&page, "missing", Value::as_object)?;
            skipped |= missing.get("items").is_some_and(|w| w == "not_collected");
            let items = field(&page, "items", or_null(Value::as_array))?;
            for item in items.into_iter().flatten() {
                events += 1;
                field(item, "event.tags", or_null(Value::as_array))?;
                urls.extend(d_tags(&item["event"]));
            }
            Ok(())
        })?;
        if !urls.is_empty() {
            return Ok(Monitored::Relays(urls));
        }
        let why = if skipped {
            "stores no event of kind 30166: [collect.kinds] has the kind at skip".to_owned()
        } else if events > 0 {
            format!(
                "has {events} events of kind 30166 without their tags: [collect.kinds] has the kind at meta"
            )
        } else {
            "holds no event of kind 30166 of that time".to_owned()
        };
        Ok(Monitored::None(format!(
            "the installation in {} {why}",
            self.folder().display()
        )))
    }

    /// The relays of the registry that are asked: no alias, and none that its owner blocked.
    pub fn relays(&self) -> Result<Vec<String>, String> {
        let args = [
            "relay",
            "list",
            "--scope",
            "known",
            "--state",
            "active,dormant",
            "--all",
            "--limit",
            PAGE,
            "--json",
        ];
        let mut urls = Vec::new();
        self.run(&args, None, |page| {
            for item in field(&page, "items", Value::as_array)? {
                urls.push(field(item, "relay", Value::as_str)?.to_owned());
            }
            Ok(())
        })?;
        Ok(urls)
    }

    /// `relay add` of `urls`: the installation checks each one that is no relay yet, once, now. One that was asked before
    /// is asked again, so a list can be given twice.
    pub fn add(&self, urls: &[String]) -> Result<Added, String> {
        let mut added = None;
        self.run(
            &["relay", "add", "--file", "-", "--json"],
            Some(&(urls.join("\n") + "\n")),
            |doc| {
                let n = |path: &str| field(&doc, path, Value::as_u64);
                added = Some(Added {
                    added: n("counts.added")?,
                    known: n("counts.known")?,
                    waiting: n("counts.waiting")? + n("counts.failed")? + n("counts.taken")?,
                });
                Ok(())
            },
        )?;
        added.ok_or_else(|| "bigbrotr relay add printed nothing".to_owned())
    }
}

/// The value of `doc` at `path`, as `read` takes it. One that is not there or has another form is an error with its name:
/// a document that changed never reads as one that says nothing.
fn field<'a, T>(
    doc: &'a Value,
    path: &str,
    read: impl FnOnce(&'a Value) -> Option<T>,
) -> Result<T, String> {
    let at = path.split('.').try_fold(doc, |at, key| at.get(key));
    at.and_then(read)
        .ok_or_else(|| format!("the field {path} is missing or has another form"))
}

/// The form of a field that can be null.
fn or_null<'a, T>(
    read: impl FnOnce(&'a Value) -> Option<T>,
) -> impl FnOnce(&'a Value) -> Option<Option<T>> {
    |value| match value {
        Value::Null => Some(None),
        value => read(value).map(Some),
    }
}

/// The program while it runs: an error in the middle of its output ends it, and leaves no process behind.
struct Running(Child);

impl Drop for Running {
    fn drop(&mut self) {
        // It ended already on every path but that of an error.
        if !matches!(self.0.try_wait(), Ok(Some(_))) {
            let _ = self.0.kill();
            let _ = self.0.wait();
        }
    }
}

/// The values of the `d` tags of an event.
pub fn d_tags(event: &Value) -> impl Iterator<Item = String> + '_ {
    let tags = event["tags"].as_array().into_iter().flatten();
    tags.filter(|t| t[0] == "d")
        .filter_map(|t| t[1].as_str().map(str::to_owned))
}
