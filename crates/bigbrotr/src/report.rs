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
    #[schemars(schema_with = "part::<DoctorDoc>")]
    doctor: Value,
    #[schemars(schema_with = "part::<StatusDoc>")]
    status: Value,
    #[schemars(schema_with = "part::<CensusStatusDoc>")]
    status_census: Value,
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
    clickhouse: Option<String>,
    postgres: Option<String>,
    /// The last migration of each engine.
    clickhouse_schema: Option<u64>,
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
pub(crate) fn command(full: bool, strict: bool, global: &Global, out: &Out) -> u8 {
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
    let strip = Strip {
        relays: relay_numbers(),
        secrets: secrets(),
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
    let Ok(url) = std::env::var("BIGBROTR_POSTGRES_URL") else {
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
    for list in ["errors", "warnings"] {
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
    // A value with a user or a password comes without its start, so without its first quote.
    let message = message.replace(" …@", " \"…@");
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
/// kinds, a day, or a number with its unit.
fn is_word(text: &str) -> bool {
    const WORDS: &[&str] = &[
        "",
        "discovered",
        "all",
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
    let unit = text.trim_start_matches(|c: char| c.is_ascii_digit() || c == '.');
    let digits = text.len() - unit.len();
    WORDS.contains(&text)
        || kind(text)
        || text
            .split_once('-')
            .is_some_and(|(a, b)| kind(a) && kind(b))
        || day()
        || ((1..=6).contains(&digits) && UNITS.contains(&unit.trim_start()))
}

/// `value` with `change` on each text of it, the keys too.
fn each_text(value: Value, change: &impl Fn(&str) -> String) -> Value {
    match value {
        Value::String(text) => change(&text).into(),
        Value::Array(list) => list.into_iter().map(|v| each_text(v, change)).collect(),
        Value::Object(fields) => {
            let fields = fields.into_iter();
            fields
                .map(|(k, v)| (change(&k), each_text(v, change)))
                .collect()
        }
        other => other,
    }
}

/// What must not leave the host, in any text of any part: an error of an engine, a file or a stranger can repeat it.
struct Strip {
    relays: HashMap<String, u32>,
    secrets: HashSet<String>,
}

impl Strip {
    fn value(&self, value: Value) -> Value {
        each_text(value, &|text| self.text(text))
    }

    /// `text` with `relay <number>` for each relay URL, `(URL)` for every other one but the page of the software, and
    /// `(secret)` for each secret.
    fn text(&self, text: &str) -> String {
        const SCHEME: &str = "://";
        // A URL can hold any of `,;()'`, so it ends only where no URL goes on, and gives back the end of a sentence.
        let ends = |c: char| c.is_whitespace() || c.is_control() || "\"`<>".contains(c);
        let mut out = String::with_capacity(text.len());
        let mut rest = text;
        while let Some(at) = rest.find(SCHEME) {
            let scheme = rest[..at]
                .rfind(|c: char| !c.is_ascii_alphanumeric() && !"+-.".contains(c))
                .map_or(0, |i| {
                    i + rest[i..].chars().next().map_or(1, char::len_utf8)
                });
            let end = at + rest[at..].find(ends).unwrap_or(rest.len() - at);
            let url = rest[scheme..end].trim_end_matches(|c| ".,;:!?)]}'".contains(c));
            out.push_str(&self.no_secret(&rest[..scheme]));
            out.push_str(&self.url(url));
            rest = &rest[scheme + url.len()..];
        }
        out + &self.no_secret(rest)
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

fn is_token(c: char) -> bool {
    c.is_alphanumeric() || c == '-' || c == '_'
}

/// The parts of each secret that this process can read: of the files in the secrets folder and of those that a variable
/// `*_FILE` names, and the password of each URL in the environment. A text is compared part by part, so a secret that
/// stands inside a longer word changes nothing. A part that is itself a plain word (no digit and no capital) or shorter
/// than 8 stays: with a hole for every `bigbrotr` of a report, a password `bigbrotr` would be easy to read.
fn secrets() -> HashSet<String> {
    let folder = std::fs::read_dir(Facts::default().secrets)
        .into_iter()
        .flatten();
    let mut files: Vec<PathBuf> = folder.flatten().map(|file| file.path()).collect();
    let mut texts = Vec::new();
    for (name, value) in std::env::vars_os() {
        let (name, value) = (name.to_string_lossy(), value.to_string_lossy());
        if name.starts_with("BIGBROTR_") && name.ends_with("_FILE") {
            files.push(Path::new(value.as_ref()).to_owned());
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
    // goes whole; a secret goes where it stands alone, and a longer word that holds it stays. A text of 20,000 relays
    // keeps each. Source of truth: the texts written here.
    #[test]
    fn strips_urls_and_secrets() {
        let relays = [
            ("wss://a.example.com", 7),
            ("wss://b.example.com/k,ey-MARK", 9),
        ];
        let strip = Strip {
            relays: relays.map(|(url, n)| (url.to_owned(), n)).into(),
            secrets: HashSet::from(["bigbrotr1".to_owned()]),
        };
        for (text, expected) in [
            ("calm: credit up", "calm: credit up"),
            ("relay 7 down, relay 9 down", "relay 7 down, relay 9 down"),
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

    // Property: of the values of the file only a number, a truth value, a word of the program, a kind, a size and a day
    // stay; a list with any other text is its length, and any other text goes, also for a key that this build does not
    // know, in a finding (in either quotes, with an escaped quote, with no closing one, with a user before its host)
    // and in the contact of the User-Agent. Source of truth: docs/spec/cli.md#doctor, the values written here.
    #[test]
    fn no_text_of_the_operator() {
        let config = json!({
            "values": [
                { "key": "collect.relays", "value": ["wss://a.example.com/MARK", "wss://b.example.com"] },
                { "key": "collect.networks", "value": ["clearnet", "tor"] },
                { "key": "collect.keep", "value": "18 months" },
                { "key": "collect.since", "value": "2024-02-29" },
                { "key": "resources.disk_free_min", "value": "5%" },
                { "key": "resources.memory", "value": 12 },
                { "key": "resources.connections", "value": { "live": 3, "by": "MARK" } },
                { "key": "later.token", "value": "MARK" },
                { "key": "later.pin", "value": "123456" },
                { "key": "later.on", "value": true },
            ],
            "relays_see": "bigbrotr/1 (+https://example.org/operators; mailto:MARK@example.org)",
            "errors": [
                { "message": "token = \"MARK\": wrong type; don't quote; write auth = \"on\"" },
                { "message": "token = 'MARK': unknown level 'MARK'; write \"30000-39999\" = \"meta\"" },
                { "message": "token = [\"a\\\"MARK\", \"MARK\"]: write 3" },
                { "message": "relays[0] = \"wss://a.example.com/…\": twice, \"b.example.com\" \"wss://c MARK\"" },
                { "message": "nip05 = …@MARK\": write \"MARK" },
            ],
        });
        let expected = json!({
            "values": [
                { "key": "collect.relays", "value": 2 },
                { "key": "collect.networks", "value": ["clearnet", "tor"] },
                { "key": "collect.keep", "value": "18 months" },
                { "key": "collect.since", "value": "2024-02-29" },
                { "key": "resources.disk_free_min", "value": "5%" },
                { "key": "resources.memory", "value": 12 },
                { "key": "resources.connections", "value": { "live": 3, "by": "(text)" } },
                { "key": "later.token", "value": "(text)" },
                { "key": "later.pin", "value": "(text)" },
                { "key": "later.on", "value": true },
            ],
            "relays_see": "bigbrotr/1 (+https://example.org/operators; (text))",
            "errors": [
                { "message": "token = \"(text)\": wrong type; don't quote; write auth = \"on\"" },
                { "message": "token = '(text)': unknown level '(text)'; write \"30000-39999\" = \"meta\"" },
                { "message": "token = [\"(text)\", \"(text)\"]: write 3" },
                { "message": "relays[0] = \"wss://a.example.com/…\": twice, \"(text)\" \"(text)\"" },
                { "message": "nip05 = \"(text)\": write \"(text)" },
            ],
        });
        assert_eq!(without_text(config), expected);
        // A command that gave a problem has no values.
        let problem = json!({ "format": "bigbrotr.problem/1", "title": "no file" });
        assert_eq!(without_text(problem.clone()), problem);
    }
}
