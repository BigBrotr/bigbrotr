//! `doctor --report` (docs/spec/cli.md#doctor): the documents of four commands in one, for an issue that anybody can
//! read. Each part is what its command prints with `--json`, its own document or its problem, so a part with no answer
//! hides no other one. `Strip` then takes out what must not leave the host.

use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};

use bigbrotr_census::status::CensusStatusDoc;
use bigbrotr_core::doc::{ProblemDoc, StatusDoc};
use bigbrotr_core::url::canonical;
use bigbrotr_store::StoreCmd;
use bigbrotr_store::coordination::Coordination;
use bigbrotr_store::ops::doctor::DoctorDoc;
use bigbrotr_store::ops::{Facts, OpsCmd};
use schemars::{JsonSchema, Schema, SchemaGenerator, json_schema};
use serde::Serialize;
use serde_json::Value;

use crate::alerts::by_id;
use crate::cli::{Command, ConfigCmd, Global, Out, StatusArgs, StatusPart, json_line};
use crate::doc::ConfigCheckDoc;

/// The last line on stderr: the one thing that a maintainer asks for and that no command here can read.
const LOGS: &str = "add the logs: docker compose logs --since 1h --no-color > logs.txt";

/// `bigbrotr.report/1`: what a maintainer asks for first, in one document. Every relay URL is `relay <number>`, or
/// `relay ?` for one that the registry does not have.
#[derive(Debug, Serialize, JsonSchema)]
pub(crate) struct ReportDoc {
    // The first two keys of a command document: serde writes the fields in order.
    format: ReportFormat,
    /// `doctor` gave its document and found no problem.
    ok: bool,
    versions: Versions,
    /// The document of `doctor`; null when it gave none.
    #[schemars(schema_with = "part::<DoctorDoc>")]
    doctor: Value,
    /// The document of `status`; null when it gave none.
    #[schemars(schema_with = "part::<StatusDoc>")]
    status: Value,
    /// The document of `status census`; null when it gave none.
    #[schemars(schema_with = "part::<CensusStatusDoc>")]
    status_census: Value,
    /// The document of `config check`; null when it gave none.
    #[schemars(schema_with = "part::<ConfigCheckDoc>")]
    config_check: Value,
}

#[derive(Debug, Serialize, JsonSchema)]
enum ReportFormat {
    #[serde(rename = "bigbrotr.report/1")]
    V1,
}

/// A part: the document of its command, or the problem that the command ended with.
fn part<T: JsonSchema>(schemas: &mut SchemaGenerator) -> Schema {
    json_schema!({
        "anyOf": [schemas.subschema_for::<T>(), schemas.subschema_for::<ProblemDoc>()]
    })
}

/// What runs here. An engine and its schema are as `doctor` read them: `null` when it gave no document.
#[derive(Debug, Serialize, JsonSchema)]
struct Versions {
    /// The version of the binary, `+` and its commit when it is no release.
    bigbrotr: &'static str,
    /// The version of ClickHouse; null when it was not read.
    clickhouse: Option<String>,
    /// The version of PostgreSQL; null when it was not read.
    postgres: Option<String>,
    /// The last migration of each engine.
    clickhouse_schema: Option<u64>,
    /// The last migration of PostgreSQL; null when it was not read.
    postgres_schema: Option<u64>,
}

impl Versions {
    fn of(doctor: &Value) -> Versions {
        let version = |engine: &str| {
            let version = doctor["engines"][engine]["version"].as_str();
            version.map(str::to_owned)
        };
        let applied = |engine: &str| doctor["schema"][engine]["applied"].as_u64();
        Versions {
            bigbrotr: bigbrotr_net::VERSION,
            clickhouse: version("clickhouse"),
            postgres: version("postgres"),
            clickhouse_schema: applied("clickhouse"),
            postgres_schema: applied("postgres"),
        }
    }
}

/// The exit code is that of `doctor`, but 3 for an engine that does not answer: the report is made and names it, and a
/// second run would say the same.
pub(crate) fn command(full: bool, strict: bool, probe: bool, global: &Global, out: &Out) -> u8 {
    let document = |command: Command| -> (Value, u8) {
        let kept = Out::kept();
        let exit = crate::run(command, global, &kept);
        (
            serde_json::from_str(&kept.taken()).unwrap_or(Value::Null),
            exit,
        )
    };
    let (doctor, exit) = document(Command::Store(StoreCmd::Ops(OpsCmd::Doctor {
        full,
        strict,
        report: false,
        probe,
        facts: Facts::default(),
    })));
    if exit == crate::exit_code(crate::cli::Class::Interrupted) {
        return exit;
    }
    let status = |part| Command::Status(StatusArgs { part, watch: false });
    let (first, _) = document(status(None));
    let (census, _) = document(status(Some(StatusPart::Census)));
    let (config, _) = document(Command::Config(ConfigCmd::Check {
        file: None,
        strict: false,
        kinds: Vec::new(),
    }));
    let settings = settings();
    let strip = Strip {
        relays: relay_numbers(),
        names: names(&settings, &global.config, &config),
        secrets: secrets(&settings),
    };
    let doc = ReportDoc {
        format: ReportFormat::V1,
        ok: exit == 0,
        versions: Versions::of(&doctor),
        doctor: strip.value(doctor),
        status: strip.value(first),
        status_census: strip.value(census),
        config_check: strip.value(without_text(config)),
    };
    let printed = match json_line(&doc) {
        Ok(text) => out.raw(&text),
        Err(e) => {
            return crate::cli::Failure::internal(
                "the report cannot be written as JSON".into(),
                e.to_string(),
            )
            .print(out);
        }
    };
    out.line(LOGS);
    match (printed, exit) {
        (0, 1) => crate::exit_code(crate::cli::Class::Check),
        (0, exit) => exit,
        (failed, _) => failed,
    }
}

/// The number of each relay of the registry by its URL; empty when PostgreSQL does not answer: the other parts say so.
fn relay_numbers() -> HashMap<String, u32> {
    let Ok(Some(url)) = crate::login::postgres(&crate::env) else {
        return HashMap::new();
    };
    let Ok(runtime) = crate::runtime(&Out::kept()) else {
        return HashMap::new();
    };
    let relays = runtime.block_on(async { Coordination::connect(&url).await?.relays().await });
    let relays = relays.unwrap_or_default().into_iter();
    relays.map(|r| (r.url, r.id.0)).collect()
}

/// The document of `config check` without the text of the operator: the value of a key has no type of its own, so a
/// number, a truth value and a word of the program stay, and any other text goes, also that of a key that a later
/// version adds. A list with such a text, as the relays, is its length.
fn without_text(mut config: Value) -> Value {
    let values = config.get_mut("values").map(Value::take);
    // `identity.contact` stands behind the page of the software.
    if let Some((software, _)) = config["relays_see"]
        .as_str()
        .and_then(|s| s.split_once("; "))
    {
        config["relays_see"] = format!("{software}; {TEXT})").into();
    }
    for list in ["errors", "warnings", "notes"] {
        if let Some(findings) = config.get_mut(list) {
            *findings = each_text(findings.take(), &no_quoted);
        }
    }
    if let Some(Value::Array(settings)) = values {
        let settings = settings.into_iter().map(|mut setting| {
            setting["value"] = shown(setting["value"].take());
            setting
        });
        config["values"] = settings.collect();
    }
    if let Some(Value::Array(changes)) = config.get_mut("changes") {
        for change in changes {
            // What a list gains and loses comes with its items.
            let of_a_list = change["old"].is_array() || change["new"].is_array();
            for value in ["old", "new"] {
                change[value] = shown(change[value].take());
            }
            if of_a_list {
                let no_items = |text: &str| text.split(": ").next().unwrap_or(text).to_owned();
                change["effects"] = each_text(change["effects"].take(), &no_items);
            }
        }
    }
    config
}

/// In the place of a text of the operator.
const TEXT: &str = "(text)";

fn shown(value: Value) -> Value {
    match value {
        Value::String(text) if !is_word(&text) => TEXT.into(),
        Value::Array(list) if !list.iter().all(|v| v.as_str().is_some_and(is_word)) => {
            list.len().into()
        }
        Value::Object(fields) => fields.into_iter().map(|(k, v)| (k, shown(v))).collect(),
        other => other,
    }
}

/// `message` with `TEXT` in each pair of quotes that holds no word of the program and no relay URL: a finding quotes
/// the value that it refuses. A value with no closing quote goes to its end.
fn no_quoted(message: &str) -> String {
    // A value with a user or a password comes without its start, so without its first quote. The quote that a shell takes
    // inside a word of single quotes ends no value.
    let message = message.replace(" …@", " \"…@").replace(r"'\''", "’");
    let mut out = String::with_capacity(message.len());
    let mut rest = message.as_str();
    while let Some(at) = rest.find(['"', '\'']) {
        let apostrophe =
            rest[at..].starts_with('\'') && rest[..at].ends_with(char::is_alphanumeric);
        let (before, quoted) = rest.split_at(at + 1);
        out.push_str(before);
        rest = quoted;
        if apostrophe {
            continue;
        }
        let mut escaped = false;
        let end = rest.find(|c| {
            let ends = !escaped && before.ends_with(c);
            escaped = c == '\\' && !escaped;
            ends
        });
        let (text, after) = rest.split_at(end.unwrap_or(rest.len()));
        let relay = ["ws://", "wss://"].iter().any(|s| text.starts_with(s));
        let whole = is_word(text) || (relay && !text.contains(char::is_whitespace));
        out.push_str(if whole { text } else { TEXT });
        out.push_str(after.get(..1).unwrap_or_default());
        rest = after.get(1..).unwrap_or_default();
    }
    out + rest
}

/// A text that `bigbrotr.toml` takes and that says nothing about who wrote it: a fixed word, a kind or a range of
/// kinds, a day, an hour in UTC, or a number with its unit.
fn is_word(text: &str) -> bool {
    const WORDS: &[&str] = &[
        "",
        "discovered",
        "all",
        "action",
        "text",
        "none",
        "auto",
        "off",
        "on",
        "full",
        "lean",
        "meta",
        "skip",
        "clearnet",
        "tor",
        "private",
        "public",
        "web",
        "api",
    ];
    const UNITS: &[&str] = &[
        "%", "KB", "MB", "GB", "TB", "KiB", "MiB", "GiB", "TiB", "KB/s", "MB/s", "GB/s", "days",
        "months", "years",
    ];
    let kind = |t: &str| (1..=5).contains(&t.len()) && t.bytes().all(|b| b.is_ascii_digit());
    let day = || {
        text.len() == 10
            && text.bytes().enumerate().all(|(i, b)| match i {
                4 | 7 => b == b'-',
                _ => b.is_ascii_digit(),
            })
    };
    // The offset of a `quiet_hour` says where its operator lives, so one with an offset is no word.
    let hour = || crate::config::QuietHour::parse(text).is_some() && text.len() == 5;
    let unit = text.trim_start_matches(|c: char| c.is_ascii_digit() || c == '.');
    let digits = text.len() - unit.len();
    WORDS.contains(&text)
        || kind(text)
        || text
            .split_once('-')
            .is_some_and(|(a, b)| kind(a) && kind(b))
        || day()
        || hour()
        || ((1..=6).contains(&digits) && UNITS.contains(&unit.trim_start()))
}

/// `value` with `change` on each text of it. A key is a word of the program and stays.
fn each_text(value: Value, change: &impl Fn(&str) -> String) -> Value {
    match value {
        Value::String(text) => change(&text).into(),
        Value::Array(list) => list.into_iter().map(|v| each_text(v, change)).collect(),
        Value::Object(fields) => {
            let fields = fields.into_iter();
            fields.map(|(k, v)| (k, each_text(v, change))).collect()
        }
        other => other,
    }
}

/// What must not leave the host, in any text of any part: an error of an engine, a file or a stranger can repeat it.
struct Strip {
    relays: HashMap<String, u32>,
    /// Those of `names`.
    names: Vec<String>,
    secrets: HashSet<String>,
}

impl Strip {
    fn value(&self, value: Value) -> Value {
        each_text(value, &|text| self.text(text))
    }

    /// `text` with `relay <number>` for each relay URL and for each relay that an alert names, `(URL)` for every other URL
    /// but the page of the software, `(path)` or `(name)` for each name of the installation, and `(secret)` for each secret.
    fn text(&self, text: &str) -> String {
        const SCHEME: &str = "://";
        let text = by_id(text);
        // A URL can hold any of `,;()'`, so it ends only where no URL goes on, and gives back the end of a sentence.
        let ends = |c: char| c.is_whitespace() || c.is_control() || "\"`<>".contains(c);
        let mut out = String::with_capacity(text.len());
        let mut rest = text.as_str();
        while let Some(at) = rest.find(SCHEME) {
            let scheme = rest[..at]
                .rfind(|c: char| !c.is_ascii_alphanumeric() && !"+-.".contains(c))
                .map_or(0, |i| {
                    i + rest[i..].chars().next().map_or(1, char::len_utf8)
                });
            let end = at + rest[at..].find(ends).unwrap_or(rest.len() - at);
            let url = rest[scheme..end].trim_end_matches(|c| ".,;:!?)]}'".contains(c));
            out.push_str(&self.no_name(&rest[..scheme]));
            out.push_str(&self.url(url));
            rest = &rest[scheme + url.len()..];
        }
        out + &self.no_name(rest)
    }

    /// The text between two URLs. A secret goes before a name of one word, which can be a part of it, and after a path,
    /// of which it can be a part.
    fn no_name(&self, text: &str) -> String {
        let (paths, words): (Vec<_>, Vec<_>) = self.names.iter().partition(|n| n.contains('/'));
        let strip = |text, names: Vec<&String>| names.into_iter().fold(text, |t, n| without(t, n));
        strip(self.no_secret(&strip(text.to_owned(), paths)), words)
    }

    fn url(&self, url: &str) -> String {
        if bigbrotr_net::USER_AGENT.contains(url) {
            return url.into();
        }
        let scheme = url.split(':').next().unwrap_or_default();
        if !["ws", "wss"].iter().any(|s| scheme.eq_ignore_ascii_case(s)) {
            return "(URL)".into();
        }
        let known = canonical(url).ok();
        match known.and_then(|url| self.relays.get(url.as_str())) {
            Some(number) => format!("relay {number}"),
            None => "relay ?".into(),
        }
    }

    fn no_secret(&self, text: &str) -> String {
        let mut out = String::with_capacity(text.len());
        let mut rest = text;
        while let Some(at) = rest.find(is_token) {
            out.push_str(&rest[..at]);
            rest = &rest[at..];
            let end = rest.find(|c| !is_token(c)).unwrap_or(rest.len());
            let (token, after) = rest.split_at(end);
            out.push_str(if self.secrets.contains(token) {
                "(secret)"
            } else {
                token
            });
            rest = after;
        }
        out + rest
    }
}

/// `text` with a mark in each place where `name` is no part of a longer word: a path also inside a longer path.
fn without(text: String, name: &str) -> String {
    if !text.contains(name) {
        return text;
    }
    let path = name.contains('/');
    let mark = if path { "(path)" } else { "(name)" };
    let in_word = |c: char| c.is_alphanumeric() || c == '_';
    let mut out = String::with_capacity(text.len());
    let mut rest = text.as_str();
    while let Some((before, after)) = rest.split_once(name) {
        let part = (!path && before.ends_with(in_word)) || after.starts_with(in_word);
        out.push_str(before);
        out.push_str(if part { name } else { mark });
        rest = after;
    }
    out + rest
}

fn is_token(c: char) -> bool {
    c.is_alphanumeric() || c == '-' || c == '_'
}

/// What the operator set around the file: the variables of this process and the lines of the `.env` of the install
/// folder.
fn settings() -> Vec<(String, String)> {
    let text = |text: std::ffi::OsString| text.to_string_lossy().into_owned();
    let process = std::env::vars_os().map(|(k, v)| (text(k), text(v)));
    process.chain(crate::deploy::env::set_here()).collect()
}

/// What tells a stranger whose installation this is: each folder, file, host and user that `settings` and the values of
/// the file name, every other value of the file that is no word of the program, `file` itself, and the host, the user
/// and the folders of this process. The longest first, so that a folder goes before the one that holds it.
fn names(settings: &[(String, String)], file: &Path, config: &Value) -> Vec<String> {
    /// The names that the release gives to its services, logins and folders, and the loopback host.
    const OURS: &[&str] = &[
        "bigbrotr",
        "clickhouse",
        "postgres",
        "default",
        "collect",
        "census",
        "serve",
        "maintain",
        "reader",
        "admin",
        "backup",
        "backups",
        "localhost",
        "127.0.0.1",
        "[::1]",
        "/etc/bigbrotr/bigbrotr.toml",
        "bigbrotr.toml",
        "data",
        "secrets",
    ];
    let mut found = vec![file.display().to_string()];
    for (key, value) in settings {
        match key.as_str() {
            "HOME" | "USER" | "LOGNAME" | "HOSTNAME" | "BIGBROTR_DOMAIN" | "BIGBROTR_INSTANCE" => {
                found.push(value.clone());
            }
            "BIGBROTR_CLICKHOUSE_URL" | "BIGBROTR_POSTGRES_URL" => {
                named(value, &mut found);
                found.extend(bigbrotr_store::engine_names(value).0);
            }
            _ if key.starts_with("BIGBROTR_") => {
                named(value, &mut found);
                // Its value is a path, also with no `/` in it.
                if ["_CONFIG", "_DATA", "_DIR", "_FILE", "_SEEDS"]
                    .iter()
                    .any(|of_a_path| key.ends_with(of_a_path))
                {
                    found.push(value.clone());
                }
            }
            _ => {}
        }
    }
    let here = std::env::current_dir();
    found.extend(here.map(|folder| folder.display().to_string()));
    found.extend(std::fs::read_to_string("/proc/sys/kernel/hostname"));
    let settings = config["values"].as_array().into_iter().flatten();
    let mut values: Vec<&Value> = settings.map(|setting| &setting["value"]).collect();
    while let Some(value) = values.pop() {
        match value {
            Value::Array(list) => values.extend(list),
            Value::Object(fields) => values.extend(fields.values()),
            Value::String(text) if !is_word(text) && canonical(text).is_err() => {
                named(text, &mut found);
                found.push(text.clone());
            }
            _ => {}
        }
    }
    let mut names = HashSet::new();
    for name in found {
        let name = name.trim().trim_end_matches('/');
        let mut forms = vec![name.to_owned()];
        // What a link in a path leads to.
        if name.contains('/')
            && let Ok(real) = std::fs::canonicalize(name)
        {
            forms.push(real.display().to_string());
        }
        for form in forms {
            // As a command for a shell writes it.
            let word = bigbrotr_core::shell_word(&form);
            names.extend([word.trim_matches('\'').to_owned(), form]);
        }
    }
    // A word of the program is no name: the documents hold it (`tor`, the host of the Tor service, is a network).
    names.retain(|name| {
        name.len() > 1
            && name.contains(char::is_alphanumeric)
            && !OURS.contains(&name.as_str())
            && !is_word(name)
    });
    let mut names: Vec<String> = names.into_iter().collect();
    names.sort_by_key(|name| std::cmp::Reverse(name.len()));
    names
}

/// Adds to `found` what `value` names: a path, the folder of a `file://` URL, or the user and the host of another URL
/// and of the URLs in its query.
fn named(value: &str, found: &mut Vec<String>) {
    let Some((scheme, rest)) = value.split_once("://") else {
        if value.contains('/') {
            found.push(value.to_owned());
        }
        return;
    };
    if scheme.eq_ignore_ascii_case("file") {
        found.push(rest.to_owned());
        return;
    }
    let (address, after) = rest.split_at(rest.find(['/', '?', '#', '&']).unwrap_or(rest.len()));
    let (login, host) = address.rsplit_once('@').unwrap_or(("", address));
    let host = match host.rsplit_once(':') {
        Some((name, port)) if port.bytes().all(|b| b.is_ascii_digit()) => name,
        _ => host,
    };
    let user = login.split(':').next().unwrap_or_default();
    found.extend([user, host].map(str::to_owned));
    // The host of an s3 URL is its bucket, and its path is the folder in the bucket.
    if scheme == "s3" {
        let prefix = after.split('?').next().unwrap_or_default();
        found.push(prefix.trim_matches('/').to_owned());
    }
    if after.contains("://") {
        named(after, found);
    }
}

/// The parts of each secret that this process can read: of the files in the secrets folder and of those that a variable
/// `*_FILE` names, and the password of each URL in `settings`. A text is compared part by part, so a secret that
/// stands inside a longer word changes nothing. A part that is itself a plain word (no digit and no capital) or shorter
/// than 8 stays: with a hole for every `bigbrotr` of a report, a password `bigbrotr` would be easy to read.
fn secrets(settings: &[(String, String)]) -> HashSet<String> {
    let folder = std::fs::read_dir(Facts::default().secrets)
        .into_iter()
        .flatten();
    let mut files: Vec<PathBuf> = folder.flatten().map(|file| file.path()).collect();
    let mut texts = Vec::new();
    for (name, value) in settings {
        if ["BIGBROTR_CLICKHOUSE_URL", "BIGBROTR_POSTGRES_URL"].contains(&name.as_str()) {
            texts.extend(bigbrotr_store::engine_names(value).1);
        }
        if name.starts_with("BIGBROTR_") && name.ends_with("_FILE") {
            files.push(PathBuf::from(value));
        } else if let Some((_, rest)) = value.split_once("://")
            && let Some((login, _)) = rest.rsplit_once('@')
            && let Some((_, password)) = login.split_once(':')
        {
            texts.push(password.to_owned());
        }
    }
    texts.extend(
        files
            .iter()
            .filter_map(|file| std::fs::read_to_string(file).ok()),
    );
    let parts = texts.iter().flat_map(|text| text.split(|c| !is_token(c)));
    let secret = |part: &&str| {
        part.len() >= 8 && part.contains(|c: char| c.is_ascii_digit() || c.is_uppercase())
    };
    parts.filter(secret).map(str::to_owned).collect()
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used)]

    use serde_json::json;

    use super::*;

    // Property: each relay URL of a text becomes the number of its relay, in any spelling and with a secret path, also
    // one that holds the punctuation of a sentence; one that the registry does not have is `relay ?`; every other URL
    // goes whole; a folder, a host and a user go where they stand alone or start a longer path; a secret goes where it
    // stands alone, and a longer word that holds it stays. A text of 20,000 relays keeps each. Source of truth: the
    // texts written here.
    #[test]
    fn strips_urls_and_secrets() {
        let relays = [
            ("wss://a.example.com", 7),
            ("wss://b.example.com/k,ey-MARK", 9),
        ];
        let strip = Strip {
            relays: relays.map(|(url, n)| (url.to_owned(), n)).into(),
            names: [
                "/srv/bob it's/data",
                "db.example.net",
                "/srv/bob it's",
                "bob",
            ]
            .map(str::to_owned)
            .into(),
            secrets: ["bigbrotr1", "bob-Secret-2026"].map(str::to_owned).into(),
        };
        for (text, expected) in [
            ("history waits: parts", "history waits: parts"),
            ("relay 7 down, relay 9 down", "relay 7 down, relay 9 down"),
            (
                "a.example.com (relay 7) down and 2 more",
                "relay 7 down and 2 more",
            ),
            ("(wss://a.example.com), then", "(relay 7), then"),
            (
                "dial WSS://A.example.com:443/: refused",
                "dial relay 7: refused",
            ),
            (
                "`bigbrotr relay show wss://b.example.com/k,ey-MARK`.",
                "`bigbrotr relay show relay 9`.",
            ),
            ("ws://c.example.com/MARK?x=MARK é", "relay ? é"),
            ("wss://user:MARK@a.example.com", "relay ?"),
            (
                "é→http://user:MARK@127.0.0.1:8123/?q=MARK, s3://MARK/x",
                "é→(URL), (URL)",
            ),
            (
                "password=bigbrotr1; bigbrotr12 bigbrotr",
                "password=(secret); bigbrotr12 bigbrotr",
            ),
            (
                "chown /srv/bob it's/data/clickhouse; ls /srv/bob it's/db2 /mnt/srv/bob it's",
                "chown (path)/clickhouse; ls (path)/db2 /mnt(path)",
            ),
            (
                "user \"bob\" of db.example.net:5432, bobby, bob_x, bob-laptop",
                "user \"(name)\" of (name):5432, bobby, bob_x, (name)-laptop",
            ),
            (
                "password=bob-Secret-2026, /srv/bob it's/bob-Secret-2026",
                "password=(secret), (path)/(secret)",
            ),
            ("http://a", "(URL)"),
            (bigbrotr_net::USER_AGENT, bigbrotr_net::USER_AGENT),
            ("", ""),
        ] {
            assert_eq!(strip.text(text), expected, "{text}");
        }
        let long = vec!["wss://a.example.com down"; 20_000].join(", ");
        let short = vec!["relay 7 down"; 20_000].join(", ");
        assert_eq!(strip.text(&long), short);
    }

    // Property: the names of an installation are its folders, files, hosts and users, from the variables, from the URLs
    // in them, from the values of the file and as a shell command quotes them; the longer one comes first. A number, a
    // relay, a word of the program and a name that the release gives are none. Source of truth: the values written here.
    #[test]
    fn names_of_an_installation() {
        let settings = [
            ("BIGBROTR_DATA", "/srv/MARK it's/data/"),
            ("BIGBROTR_UID", "4242"),
            ("BIGBROTR_VERSION", "0.5.0"),
            (
                "BIGBROTR_BACKUP_URL",
                "s3://buck-MARK/to/MARK?endpoint=https://s3.MARK.net:9&region=eu",
            ),
            (
                "BIGBROTR_POSTGRES_URL",
                "postgres://user-MARK:pass@[fd00::MARK]:5432/bigbrotr",
            ),
            (
                "BIGBROTR_CLICKHOUSE_URL",
                "http://bigbrotr:bigbrotr@clickhouse:8123/bigbrotr",
            ),
            ("BIGBROTR_SEEDS", "file:///seeds/MARK"),
            ("BIGBROTR_DOMAIN", "MARK.example.org"),
            ("EDITOR", "/usr/bin/other"),
        ];
        let settings = settings.map(|(k, v)| (k.to_owned(), v.to_owned()));
        let config = json!({ "values": [
            { "key": "identity.name", "value": "The MARK archive" },
            { "key": "collect.relays", "value": ["wss://a.example.com/MARK"] },
            { "key": "collect.keep", "value": "18 months" },
            { "key": "search.kinds", "value": "text" },
            { "key": "serve.later", "value": { "page": "https://web.MARK.org/x", "on": true } },
        ] });
        let names = names(&settings, Path::new("./MARK.toml"), &config);
        for name in [
            "/srv/MARK it's/data",
            r"/srv/MARK it'\''s/data",
            "buck-MARK",
            "to/MARK",
            "s3.MARK.net",
            "user-MARK",
            "[fd00::MARK]",
            "/seeds/MARK",
            "MARK.example.org",
            "The MARK archive",
            "web.MARK.org",
            "./MARK.toml",
        ] {
            assert!(names.iter().any(|n| n == name), "{name}: {names:#?}");
        }
        for other in [
            "4242",
            "0.5.0",
            "bigbrotr",
            "clickhouse",
            "pass",
            "18 months",
            "text",
            "/usr/bin/other",
        ] {
            assert!(!names.iter().any(|n| n == other), "{other}");
        }
        assert!(
            !names.iter().any(|n| n.contains("a.example.com")),
            "{names:#?}"
        );
        assert!(names.is_sorted_by_key(|n| std::cmp::Reverse(n.len())));
    }

    // Property: the user, the host and the database of an engine are names in each form that the client takes, as the
    // engine repeats them in an error, and the password is a secret in each; so is a file whose name holds no `/` a
    // name; the host of the Tor service of the release is none, as `tor` is a network of the documents. Source of
    // truth: the forms of docs/spec/deploy.md#compose-yaml and of a PostgreSQL connection string, the values written
    // here.
    #[test]
    fn names_in_each_form_of_a_url() {
        let of = |key: &str, value: &str| [(key.to_owned(), value.to_owned())];
        for (key, value, expected) in [
            (
                "BIGBROTR_POSTGRES_URL",
                "postgres://%61MARK:Secret-2026@db.example.net:5432/base-MARK",
                &["aMARK", "db.example.net", "base-MARK"][..],
            ),
            (
                "BIGBROTR_POSTGRES_URL",
                "postgres://aMARK%40corp:Secret-2026@db.example.net",
                &["aMARK@corp"],
            ),
            (
                "BIGBROTR_POSTGRES_URL",
                "postgres://db.example.net:5432/x?user=aMARK&password=Secret-2026",
                &["aMARK", "db.example.net"],
            ),
            (
                "BIGBROTR_POSTGRES_URL",
                "host=db.example.net,/run/MARK user='a MARK' password=Secret-2026 dbname=base",
                &["a MARK", "db.example.net", "/run/MARK"],
            ),
            (
                "BIGBROTR_CLICKHOUSE_URL",
                "http://%61MARK:Secret%2D2026@ch.example.net:8123/base-MARK",
                &["aMARK", "ch.example.net", "base-MARK"],
            ),
            ("BIGBROTR_SEEDS", "seeds-MARK.txt", &["seeds-MARK.txt"]),
            ("BIGBROTR_NOTIFY_URL_FILE", "MARK", &["MARK"]),
            ("BIGBROTR_DATA", "data-MARK", &["data-MARK"]),
        ] {
            let settings = of(key, value);
            let names = names(
                &settings,
                Path::new("/etc/bigbrotr/bigbrotr.toml"),
                &json!({}),
            );
            for name in expected {
                assert!(
                    names.iter().any(|n| n == name),
                    "{value}: {name}: {names:#?}"
                );
            }
            if value.contains("2026") {
                assert!(secrets(&settings).contains("Secret-2026"), "{value}");
            }
        }
        let tor = of("BIGBROTR_TOR_PROXY", "socks5h://tor:9050");
        let names = names(&tor, Path::new("/etc/bigbrotr/bigbrotr.toml"), &json!({}));
        assert!(!names.iter().any(|n| n == "tor"), "{names:#?}");
    }

    // Property: of the values of the file only a number, a truth value, a word of the program, a kind, a size and a day
    // stay; a list with any other text is its length, and any other text goes, also for a key that this build does not
    // know, in a finding (in either quotes, with an escaped quote, with no closing one, with a user before its host)
    // and in the contact of the User-Agent. A change of the file keeps its words the same way, and what a list gains
    // is a number. Source of truth: docs/spec/cli.md#doctor, the values written here.
    #[test]
    fn no_text_of_the_operator() {
        let config = json!({
            "values": [
                { "key": "collect.relays", "value": ["wss://a.example.com/MARK", "wss://b.example.com"] },
                { "key": "collect.networks", "value": ["clearnet", "tor"] },
                { "key": "collect.keep", "value": "18 months" },
                { "key": "search.kinds", "value": "text" },
                { "key": "collect.since", "value": "2024-02-29" },
                { "key": "resources.disk_free_min", "value": "5%" },
                { "key": "resources.memory", "value": 12 },
                { "key": "resources.connections", "value": { "live": 3, "by": "MARK" } },
                { "key": "resources.quiet_hour", "value": "03:00" },
                { "key": "resources.quiet_hour", "value": "03:00+09:00" },
                { "key": "later.token", "value": "MARK" },
                { "key": "later.pin", "value": "123456" },
                { "key": "later.on", "value": true },
            ],
            "changes": [
                { "key": "identity.name", "old": "MARK", "new": "all", "effects": [] },
                { "key": "collect.default", "old": "full", "new": "meta", "effects": [
                    { "text": "2 events stay: 9 bytes", "run": "bigbrotr prune --kinds 1" },
                ] },
                { "key": "census.directories", "old": ["MARK"], "new": ["a", "MARK"], "effects": [
                    { "text": "added 1 item: MARK", "run": null },
                ] },
            ],
            "relays_see": "bigbrotr/1 (+https://example.org/operators; mailto:MARK@example.org)",
            "errors": [
                { "message": "token = \"MARK\": wrong type; don't quote; write auth = \"on\"" },
                { "message": "token = 'MARK': unknown level 'MARK'; write \"30000-39999\" = \"meta\"" },
                { "message": "token = [\"a\\\"MARK\", \"MARK\"]: write 3" },
                { "message": "relays[0] = \"wss://a.example.com/…\": twice, \"b.example.com\" \"wss://c MARK\"" },
                { "message": "nip05 = …@MARK\": write \"MARK" },
                { "message": r"of uid 0: sudo chown -R 1:1 '/srv/MARK'\''s/data'" },
            ],
        });
        let expected = json!({
            "values": [
                { "key": "collect.relays", "value": 2 },
                { "key": "collect.networks", "value": ["clearnet", "tor"] },
                { "key": "collect.keep", "value": "18 months" },
                { "key": "search.kinds", "value": "text" },
                { "key": "collect.since", "value": "2024-02-29" },
                { "key": "resources.disk_free_min", "value": "5%" },
                { "key": "resources.memory", "value": 12 },
                { "key": "resources.connections", "value": { "live": 3, "by": "(text)" } },
                { "key": "resources.quiet_hour", "value": "03:00" },
                { "key": "resources.quiet_hour", "value": "(text)" },
                { "key": "later.token", "value": "(text)" },
                { "key": "later.pin", "value": "(text)" },
                { "key": "later.on", "value": true },
            ],
            "changes": [
                { "key": "identity.name", "old": "(text)", "new": "all", "effects": [] },
                { "key": "collect.default", "old": "full", "new": "meta", "effects": [
                    { "text": "2 events stay: 9 bytes", "run": "bigbrotr prune --kinds 1" },
                ] },
                { "key": "census.directories", "old": 1, "new": 2, "effects": [
                    { "text": "added 1 item", "run": null },
                ] },
            ],
            "relays_see": "bigbrotr/1 (+https://example.org/operators; (text))",
            "errors": [
                { "message": "token = \"(text)\": wrong type; don't quote; write auth = \"on\"" },
                { "message": "token = '(text)': unknown level '(text)'; write \"30000-39999\" = \"meta\"" },
                { "message": "token = [\"(text)\", \"(text)\"]: write 3" },
                { "message": "relays[0] = \"wss://a.example.com/…\": twice, \"(text)\" \"(text)\"" },
                { "message": "nip05 = \"(text)\": write \"(text)" },
                { "message": "of uid 0: sudo chown -R 1:1 '(text)'" },
            ],
        });
        assert_eq!(without_text(config), expected);
        // A command that gave a problem has no values.
        let problem = json!({ "format": "bigbrotr.problem/1", "title": "no file" });
        assert_eq!(without_text(problem.clone()), problem);
    }
}
