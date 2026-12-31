//! The files of an install folder (docs/spec/cli.md#init, "What init writes"): the text of each one from the answers and
//! the facts of the machine, and the one writer, which never overwrites a file.

use std::fmt::Write as _;
use std::fs::{self, OpenOptions};
use std::io::{self, ErrorKind, Write as _};
use std::os::unix::fs::OpenOptionsExt;
use std::path::{Path, PathBuf};

use bigbrotr_core::doc::ProblemType;
use bigbrotr_core::url::RelayUrl;
use bigbrotr_core::{Kind, Level};
use bigbrotr_serve::tokens::{self, Scope};
use bigbrotr_store::migrations::access::USERS;

use super::Host;
use super::answers::{Answers, Draft, Which, kind_list};
use crate::cli::{Class, Failure};
use crate::config::estimate::Estimate;
use crate::config::kinds::{self, Left, SearchKinds, level_name};
use crate::config::{self, Config, Part, QuietHour, Relays, Since, size};
use crate::deploy::env;
use crate::deploy::owner::Owner;
use crate::render::form::{DOT, about_bytes, disk_size, gb, gb1, thousands};

/// Where a comment of `bigbrotr.toml` starts.
const COMMENT: usize = 37;
/// Where a comment of `.env` starts, as in the block of `config env`.
const ENV_COMMENT: usize = 44;
const SECRET: u32 = 0o600;
const PUBLIC: u32 = 0o644;

/// What a run that could not end leaves.
const TAKEN: &str = "what this run made is taken away again";

/// The keys of each table in the order of the file (docs/spec/config.md#example-default). `[collect.kinds]` has its own
/// lines.
pub(super) const TABLES: &[(&str, &[&str])] = &[
    (
        "collect",
        &[
            "relays",
            "networks",
            "since",
            "keep",
            "provenance",
            "default",
            "content_max",
            "max_event_size",
            "auth",
        ],
    ),
    ("identity", &["name", "contact", "nip05", "licence"]),
    ("census", &["write_probe", "geo_database", "asn_database"]),
    (
        "census.publish",
        &["enabled", "relays", "key_file", "extended", "vantage"],
    ),
    ("rank", &["seeds"]),
    ("rank.publish", &["enabled", "relays"]),
    ("search", &["enabled", "kinds"]),
    (
        "resources",
        &[
            "memory",
            "cores",
            "disk_free_min",
            "bandwidth",
            "transfer_per_month",
            "quiet_hour",
        ],
    ),
    (
        "serve",
        &[
            "access",
            "allowed_origins",
            "trusted_proxies",
            "surfaces",
            "url",
        ],
    ),
];

/// The keys that a person rarely sets: comments at the end of the file, below the name of their table.
pub(super) const ADVANCED: &[(&str, &[&str])] = &[
    ("alerts", &["notify"]),
    ("census", &["canary", "directories"]),
    (
        "resources",
        &[
            "connections",
            "new_connections_per_second",
            "questions_at_once",
            "read_again_percent",
            "own_hosts",
            "arrivals",
            "backups",
        ],
    ),
    (
        "resources.memory_parts",
        &[
            "clickhouse",
            "collect",
            "postgres",
            "serve",
            "census",
            "maintain",
        ],
    ),
];

/// The texts of the files that depend on nothing but their inputs.
#[derive(Debug, PartialEq, Eq)]
pub(super) struct Files {
    pub(super) toml: String,
    pub(super) env: String,
    pub(super) readme: String,
    /// The folder waits for a restore: `secrets/` can be there, with the files of the old host.
    pub(super) restores: bool,
}

/// The files of `answers` on `host`, with the backup target `backup` as the user wrote it.
pub(super) fn plan(
    answers: &Answers,
    draft: &Draft,
    host: &Host<'_>,
    backup: Option<&str>,
) -> Result<Files, Failure> {
    Ok(Files {
        toml: toml(answers, draft, host),
        env: dot_env(host, backup)?,
        readme: readme(host),
        restores: false,
    })
}

/// `text` with the comment `why`, when there is one, from the column of the comments on.
fn commented(text: &str, why: &str) -> String {
    if why.is_empty() {
        return format!("{text}\n");
    }
    format!(
        "{text:<width$}# {why}\n",
        width = COMMENT.max(text.len() + 1)
    )
}

fn toml(answers: &Answers, draft: &Draft, host: &Host<'_>) -> String {
    let mut s = header(answers, draft, host);
    for (table, names) in TABLES {
        let _ = writeln!(s, "\n[{table}]");
        for name in *names {
            s.push_str(&key(answers, draft, host, table, name));
        }
        if *table == "collect" {
            s.push_str(&kind_lines(answers, draft));
        }
    }
    s.push_str(
        "\n# advanced: rarely set; to set one, write its line under the name of its table\n",
    );
    for (table, names) in ADVANCED {
        let _ = writeln!(s, "# [{table}]");
        for name in *names {
            s.push_str(&key(answers, draft, host, table, name));
        }
    }
    s
}

/// The six comment lines (docs/spec/config.md#init-files).
fn header(answers: &Answers, draft: &Draft, host: &Host<'_>) -> String {
    let relays = match &answers.which {
        Which::Discovered => "discovered".to_owned(),
        Which::Seeds { n, .. } => format!("seeds:{n}"),
        Which::Own(own) => own
            .iter()
            .map(RelayUrl::shown)
            .collect::<Vec<_>>()
            .join(" "),
    };
    let mut said = vec![
        format!("relays {relays}"),
        format!("store {}", answers.store_name()),
    ];
    if !answers.kinds.is_empty() {
        said.push(format!("kinds {}", kind_list(&answers.kinds)));
    }
    if let Some(level) = answers.encrypted {
        said.push(format!("encrypted {}", level_name(level)));
    }
    if answers.content_max.is_some() {
        said.push(format!(
            "content-max {}",
            kinds::content_max(answers.content_max)
        ));
    }
    if !answers.provenance {
        said.push("provenance off".into());
    }
    if answers.search != Some(SearchKinds::Text) {
        said.push(format!("search {}", answers.search_name()));
    }
    said.push(format!("since {}", answers.since));
    said.push(format!(
        "memory {}",
        config::size::text(draft.derived.memory)
    ));
    let mut same = vec!["bigbrotr init --yes".to_owned()];
    same.extend(answers.flags(draft));
    let same = same.join(" ");
    let mut disk = match &host.disk {
        Some(disk) => format!("{} free on {}", disk_size(disk.free), host.data),
        None => format!("{} is not mounted where init ran", host.data),
    };
    if let Some(kind) = host.disk.as_ref().and_then(|d| d.kind) {
        let _ = write!(disk, " ({kind})");
    }
    format!(
        "# bigbrotr.toml · written by bigbrotr init {} on {}\n\
         # this machine: {}{DOT}{} GB RAM ({} GB available){DOT}{}\n\
         # answers: {}\n\
         # same file: {same}\n\
         # A line that starts with \"#\" shows the default and why. The value of every key: bigbrotr config check -v\n\
         # Check a change before a restart: bigbrotr config check\n",
        host.version,
        host.today,
        super::cores_text(host.cores),
        gb1(host.memory.total),
        gb1(host.memory.available),
        one_line(&disk),
        said.join(DOT),
    )
}

/// A text of the host or of a flag as a part of one comment line.
fn one_line(text: &str) -> String {
    text.replace(|c: char| c.is_control(), " ")
}

/// One key: a line of its own when an answer sets it, else a comment with its default.
fn key(answers: &Answers, draft: &Draft, host: &Host<'_>, table: &str, name: &str) -> String {
    let path = format!("{table}.{name}");
    let value =
        |config: &Config| config::written_value(&path, config).unwrap_or_else(|| "\"\"".to_owned());
    let default = value(config::defaults());
    let now = match path.as_str() {
        "resources.quiet_hour" => format!("\"{}\"", host.quiet_hour),
        _ => value(&draft.config),
    };
    let why = reason(&path, answers, draft, host);
    if path == "collect.relays" {
        return relays(answers, draft, host, &why);
    }
    if let ("collect.keep", Some(size)) = (path.as_str(), proposed_keep(draft, host)) {
        return commented(&format!("# {name} = \"{size}\""), &why);
    }
    if path == "resources.memory" || now != default {
        commented(&format!("{name} = {now}"), &why)
    } else {
        commented(&format!("# {name} = {default}"), &why)
    }
}

/// The size of the commented `keep` line for a disk that history fills in less than 3 months (docs/spec/config.md#keep).
pub(super) fn proposed_keep(draft: &Draft, host: &Host<'_>) -> Option<String> {
    let size = draft.disk().ok()?.keep(host.disk.as_ref()?.free)?;
    Some(config::size::text(size))
}

/// `relays`: a list of more than one URL has a line for each.
fn relays(answers: &Answers, draft: &Draft, host: &Host<'_>, why: &str) -> String {
    let urls = match &draft.config.relays {
        Relays::Discovered => return commented("relays = \"discovered\"", why),
        Relays::Listed(_) => answers.urls(host.seeds),
    };
    let quoted = |url: &str| serde_json::Value::from(url).to_string();
    if let [one] = urls[..] {
        return commented(&format!("relays = [{}]", quoted(one)), why);
    }
    let mut s = commented("relays = [", why);
    for url in urls {
        let _ = writeln!(s, "  {},", quoted(url));
    }
    s.push_str("]\n");
    s
}

/// Why a key has its value, or its default.
fn reason(path: &str, answers: &Answers, draft: &Draft, host: &Host<'_>) -> String {
    let derived = &draft.derived;
    let collects = draft.config.collects();
    let of_default = |own: &str| own.to_owned();
    let of_part = |part: &Part| path.strip_prefix("resources.memory_parts.") == Some(part.name());
    if let Some(part) = Part::ALL.into_iter().find(of_part) {
        let why = config::why(part, &derived.layout, &derived.split);
        return format!("now {} GB: {why}", gb(derived.split.part(part)));
    }
    match path {
        "collect.relays" => match &answers.which {
            Which::Discovered => of_default("every active relay; the census adds new ones"),
            Which::Seeds { n, .. } => {
                let share = host.seeds.lines.get(n - 1).map_or(0, |l| l.share);
                format!(
                    "the best {n} of seeds.txt ({}), in coverage order: {} of events",
                    host.seeds.date.as_deref().unwrap_or_default(),
                    super::share_text(share)
                )
            }
            Which::Own(own) if own.len() == 1 => of_default("your relay"),
            Which::Own(_) => of_default("your relays"),
        },
        "collect.networks" => {
            of_default("add \"tor\" to reach .onion relays; it starts the Tor service")
        }
        "collect.since" => match (answers.since, draft.disk()) {
            (Since::All, _) => of_default(
                "oldest created_at that history asks for: \"all\", a duration, a date, \"none\"",
            ),
            (Since::None, _) => of_default("live only: no history"),
            (_, Ok(disk)) if collects => format!(
                "history {word} {} once, then {word} {} a month (estimate); profiles, contact and relay lists of any age",
                disk_size(disk.history),
                disk_size(disk.month),
                word = derived.load.about(),
            ),
            _ => of_default(
                "the oldest created_at that history asks for, but for the newest profiles, contact and relay lists",
            ),
        },
        "collect.keep" => of_default(if proposed_keep(draft, host).is_some() {
            "this disk is full in less than 3 months; with this line the oldest whole months go above the size"
        } else {
            "remove the oldest whole months: a duration (\"18 months\") or a size (\"400GB\")"
        }),
        "collect.provenance" => {
            let saves = match &derived.estimate {
                Ok(e) if collects => {
                    format!("saves about {} B per event", e.per_event.sightings())
                }
                _ => "saves disk".to_owned(),
            };
            let off = if answers.provenance { "\"off\": " } else { "" };
            format!("{off}no sightings; {saves}, NIP-77 history costs more")
        }
        "collect.default" if !collects => {
            of_default("store no event: collect does not run, and the census measures the relays")
        }
        "collect.default" => match draft.config.kinds.default.level {
            Level::Skip => of_default("only the kinds below; relays are asked only for them"),
            Level::Lean => of_default("no content; the tags and the signature stay"),
            Level::Meta => of_default("id, author, kind, time, tags d and expiration only"),
            Level::Full => of_default(
                "level of a kind no rule names: \"full\", \"lean\" (no content), \"meta\" (id, author, kind, time, \
                 tags d and expiration), \"skip\"",
            ),
        },
        "collect.content_max" => {
            let what = "no larger content of a kind that people do not read";
            let of_large = |e: &Estimate| e.per_event.total() - e.per_event.low();
            match (
                answers.content_max,
                derived.estimate.as_ref().ok().map(of_large),
            ) {
                (Some(_), _) => what.to_owned(),
                (None, Some(saved)) if saved > 0 => {
                    format!("\"16KiB\": {what}; saves about {saved} B per event")
                }
                (None, _) => format!("\"16KiB\": {what}"),
            }
        }
        "collect.max_event_size" => of_default("a larger event is rejected and counted"),
        "collect.auth" => {
            of_default("\"on\": answer NIP-42 with the identity key when a relay refuses a read")
        }
        "identity.name" => {
            of_default("who runs this installation; nobody is named unless you write it")
        }
        "identity.contact" => {
            of_default("https:, mailto: or nostr:npub1…; added to the User-Agent relays see")
        }
        "census.write_probe" => {
            of_default("test writes with the probe key; first: bigbrotr key new probe")
        }
        "census.directories" => of_default("external relay lists as a discovery source"),
        "census.geo_database" => of_default("your own MaxMind city file; empty: no geo check"),
        "census.asn_database" => of_default("your own MaxMind ASN file; empty: no net check"),
        "census.publish.enabled" => {
            of_default("publish NIP-66 with the identity key; pushed to relays below")
        }
        "census.publish.key_file" => of_default("empty: the identity key (bigbrotr key show)"),
        "census.publish.extended" => of_default("also publish the extended facts as extra tags"),
        "census.publish.vantage" => {
            of_default("g of the 10166: from your egress address; \"u0\" by hand; \"\" for none")
        }
        "rank.seeds" => of_default(
            "npub1… or hex keys whose view the ranking takes, for 1/8 of memory; empty: none",
        ),
        "rank.publish.enabled" => {
            of_default("sign NIP-85 assertions of the floor set; first: bigbrotr key new nip85")
        }
        "rank.publish.relays" => {
            of_default("push them here; empty: served only by the relay interface")
        }
        "identity.licence" => of_default(
            "SPDX licence of your observations in an export folder (\"CC0-1.0\"); empty: none stated",
        ),
        "census.canary" => of_default("empty: a pool of the 9 relays that answered best in 7 days"),
        "resources.memory" => {
            let need = format!(
                "the whole installation; computed need for these answers: {} GB",
                gb1(derived.memory_need())
            );
            if derived.memory == derived.layout.smallest() {
                format!("{need}; the smallest that this file can have")
            } else {
                need
            }
        }
        "resources.cores" => {
            of_default("ClickHouse and collect together: every core but one, or a number")
        }
        "resources.disk_free_min" => {
            of_default("max(10 GB, 1.2 × the largest partition); history stops at × 5/3")
        }
        "resources.bandwidth" => {
            of_default("the ceiling of history and audit; the live traffic comes beside it")
        }
        "resources.transfer_per_month" if !collects => {
            of_default("\"0\" = no limit; collect does not run, so nothing counts")
        }
        "resources.transfer_per_month" => {
            let live = if derived.load.known {
                format!(
                    "about {} a month (estimate)",
                    about_bytes(derived.load.live_month())
                )
            } else {
                "unknown until 24 h of collection".to_owned()
            };
            format!("\"0\" = no limit; live alone is {live}, and less keeps fewer relays live")
        }
        "resources.connections" if !collects => {
            of_default("the sockets of collect, which does not run")
        }
        "resources.connections" => {
            let collect = &derived.collect;
            format!(
                "now {}: live first, one per active relay, then {} for history",
                thousands(collect.sockets()),
                thousands(collect.history_pool)
            )
        }
        "resources.own_hosts" => {
            of_default("your own machines, by name: no limit per host or address holds there")
        }
        "resources.arrivals" => {
            of_default("how far back sort=arrived_ms goes; the events themselves stay")
        }
        "resources.backups" => of_default(
            "how long a daily backup stays at the target; the newest, and one with a tag, longer",
        ),
        "resources.new_connections_per_second" => format!(
            "the whole host: collect opens one every {} ms, the census every {} ms",
            derived.collect_gap.as_millis(),
            derived.census_gap.as_millis()
        ),
        "resources.questions_at_once" => of_default(
            "to one server; one that says \"slow down\" gets them one by one, further apart",
        ),
        "resources.read_again_percent" => of_default(
            "of the time of history: reads again what was read, to see what a relay removed; 0: never",
        ),
        "resources.quiet_hour" if host.quiet_hour == QuietHour::default() => of_default(
            "start of the heavy daily jobs; UTC, or \"03:00+09:00\"; the statistics at 00:15 UTC",
        ),
        "resources.quiet_hour" => of_default(
            "start of the heavy daily jobs; + the offset of this machine from UTC; the statistics at 00:15 UTC",
        ),
        "alerts.notify" => of_default(
            "the alerts that notify_url gets: those on which you must act; \"all\": every one",
        ),
        "serve.access" => of_default(
            "every request needs a token (bigbrotr open); \"public\": anyone reads the pages, /v1 and the relay",
        ),
        "serve.url" => format!(
            "the address of the relay for Nostr clients, as \"wss://…/relay\"; empty: none can log in with its key, and \
             nobody gets {} from it",
            config::exposed::restricted_events()
        ),
        "search.enabled" => of_default("the text index of the search; false: no index, no search"),
        "search.kinds" => of_default(
            "the kinds that people write to be read; \"all\", or a list such as [1, \"30000-30009\"]",
        ),
        _ => String::new(),
    }
}

/// `[collect.kinds]`: the lines of the answers, or a commented example of a list.
fn kind_lines(answers: &Answers, draft: &Draft) -> String {
    let kinds = &draft.config.kinds;
    let mut s = "\n[collect.kinds]\n".to_owned();
    let level = kinds.encrypted.level;
    let line = format!("encrypted = \"{}\"", level_name(level));
    if kinds.encrypted.line.is_none() {
        let why = format!("{}: ciphertext not stored", kinds::encrypted());
        s.push_str(&commented(&format!("# {line}"), &why));
    } else {
        s.push_str(&commented(
            &line,
            match level {
                Level::Full => {
                    "keep the ciphertext of direct messages, gift wraps and drafts: a whole backup"
                }
                Level::Lean => "ciphertext not stored",
                Level::Meta | Level::Skip => {
                    "without this line the encrypted kinds would stay lean"
                }
            },
        ));
    }
    let rules = answers.rules();
    let is_added = |left, level| !answers.kinds.contains(left) || level != answers.store;
    for (left, level) in &rules {
        let why = match left {
            Left::Kind(5) if is_added(left, *level) => {
                "deletion requests: kept whole, so each proves itself".to_owned()
            }
            Left::Kind(62) if is_added(left, *level) => {
                "vanish requests: kept whole, so each proves itself".to_owned()
            }
            Left::Range(a, b) => format!("kinds {a} to {b}"),
            Left::Kind(kind) if !Kind(*kind).name().is_empty() => Kind(*kind).name().to_owned(),
            _ => "a kind with no name in this release".to_owned(),
        };
        let line = format!("{} = \"{}\"", left.key(), level_name(*level));
        s.push_str(&commented(&line, &why));
    }
    if answers.kinds.is_empty() {
        s.push_str(
            "# A list of kinds only: default = \"skip\" and encrypted = \"skip\" above, then one line per kind:\n",
        );
        s.push_str(&commented(
            "# \"0\" = \"full\"",
            "profiles; \"30000-30099\" = \"lean\" for a range; replaceable = \"full\" for a class",
        ));
    }
    s
}

/// The operator's lines of `.env` (docs/spec/deploy.md#compose); `config env` adds its block.
fn dot_env(host: &Host<'_>, backup: Option<&str>) -> Result<String, Failure> {
    let data = env_value(&host.data).ok_or_else(|| {
        Failure::usage(
            "--data is not a folder that Docker Compose can mount".into(),
            "its name has a quote or a control character".into(),
            vec!["bigbrotr init --data /mnt/big".into()],
        )
    })?;
    // The name of the folder is only a default, so one that .env cannot hold has the name of the product.
    let instance = env_value(&host.instance).unwrap_or_else(|| "bigbrotr".into());
    let backup = env_value(backup.unwrap_or_default()).ok_or_else(|| {
        Failure::usage(
            "--backup is not a target".into(),
            "its text has a quote or a control character".into(),
            vec!["bigbrotr init --backup file:///mnt/usb/backups".into()],
        )
    })?;
    let line = |line: &str, why: &str| {
        let width = ENV_COMMENT.max(line.chars().count() + 1);
        format!("{line:<width$}# {why}\n")
    };
    Ok(format!(
        "# .env · BigBrotr install folder · written by bigbrotr init {} on {}\n\
         # Lines outside the marked block are yours; no command changes them.\n\
         BIGBROTR_DATA={data}\n\
         BIGBROTR_UID={}\n\
         BIGBROTR_GID={}\n\
         {}\
         {}\
         {}\
         {}\
         {}\
         BIGBROTR_BACKUP_URL={backup}\n\
         COMPOSE_PROFILES=\n\
         {}",
        host.version,
        host.today,
        host.uid,
        host.gid,
        line(
            &format!("BIGBROTR_INSTANCE={instance}"),
            "the name in notifications; [identity] name wins when set"
        ),
        line(
            &format!("COMPOSE_PROJECT_NAME={}", project_name(&host.instance)),
            "the name of its containers; each installation of a host has its own"
        ),
        line(
            "BIGBROTR_SQL_PORT=8123",
            "SQL on 127.0.0.1 of this host; a second installation needs another"
        ),
        line(
            "BIGBROTR_HTTP_PORT=7070",
            "the pages and the API on 127.0.0.1; a second installation needs another"
        ),
        line(
            "BIGBROTR_EDGE_SUBNET=172.31.255.0/28",
            "the network of serve and its proxy; a second installation needs another"
        ),
        line(
            "# BIGBROTR_DOMAIN=bigbrotr.example.org",
            "the public name, for the proxy profile (v0.6)"
        ),
    ))
}

/// The Compose project of an install folder named `folder`, by the rule that Compose has for one with no name:
/// lower-case letters, digits, `-` and `_`, the first one a letter or a digit.
fn project_name(folder: &str) -> String {
    let name: String = folder.to_lowercase();
    let holds = |c: char| c.is_ascii_lowercase() || c.is_ascii_digit() || "-_".contains(c);
    let name: String = name.chars().filter(|c| holds(*c)).collect();
    match name.trim_start_matches(['-', '_']) {
        "" => "bigbrotr".to_owned(),
        name => name.to_owned(),
    }
}

/// `text` as a value of `.env` that Docker Compose reads as it is: in single quotes when it is not a plain word.
/// `None` for a text that no line can hold.
fn env_value(text: &str) -> Option<String> {
    let plain = |c: char| c.is_alphanumeric() || "-_./:@%+=,".contains(c);
    if text.chars().all(plain) {
        return Some(text.to_owned());
    }
    let holds = |c: char| !c.is_control() && c != '\'' && c != '\\';
    text.chars().all(holds).then(|| format!("'{text}'"))
}

/// The handover document (docs/spec/deploy.md#handover).
fn readme(host: &Host<'_>) -> String {
    format!(
        "BigBrotr installation \"{instance}\"
written by bigbrotr init {version} on {today}

This folder is one whole installation of BigBrotr: a Nostr observatory and
archive that runs on this host with Docker Compose. Nothing of it is
elsewhere but the data folder, when BIGBROTR_DATA of .env names another
place, the backup target, and the copies of the keys.

First commands, in this folder:
  ./bigbrotr status        the verdict, what each role does, the alerts
  ./bigbrotr open          the link that opens the pages in a browser
  ./bigbrotr doctor        the full check, with the fix of each finding
  ./bigbrotr key show      the keys, and where their copies must be
  ./bigbrotr config check  what bigbrotr.toml collects and stores
  docker compose up -d     start it, or apply a change
  docker compose down      stop it; the data stays

Files:
  bigbrotr.toml   what is collected and stored: edit it, then run
                  ./bigbrotr config env && docker compose up -d
  .env            facts of this machine: the data folder, the user, the
                  backup target; the marked block is generated
  secrets/        the engine passwords, identity_key, and the token and the
                  cookie key of serve, mode 0600; keep a copy of identity_key
                  off this host: no backup holds it
  compose.yaml    the services of this release; never edit it
  deploy/         generated by bigbrotr config env; never edit it
  data/           the databases, or the folder that BIGBROTR_DATA names
  bigbrotr        runs the command line in the container of the release
  local/, compose.override.yaml
                  your own additions, when you make them

Another user of this host takes it over with the stack stopped: chown the
folder and the data folder, set BIGBROTR_UID and BIGBROTR_GID in .env, then
run ./bigbrotr config env and docker compose up -d.

Documentation of this version: {docs}
",
        instance = one_line(&host.instance),
        version = host.version,
        today = host.today,
        docs = host.docs(""),
    )
}

/// The name of each secret file that `init` writes: a password per engine user, the files of serve and the identity key.
pub(super) fn secrets() -> impl Iterator<Item = String> {
    ["admin"]
        .into_iter()
        .chain(USERS)
        .map(|user| format!("ch_{user}"))
        .chain(
            [
                "pg_bigbrotr",
                "pg_reader",
                TOKENS,
                "serve_cookie_key",
                IDENTITY,
            ]
            .map(str::to_owned),
        )
}

pub(super) const IDENTITY: &str = "identity_key";
const TOKENS: &str = "serve_tokens";

/// The files of `init` that are in the working folder, as a person names them.
pub(super) fn found(data: &str) -> Vec<String> {
    let there = |path: &str| fs::symlink_metadata(path).is_ok();
    let mut found: Vec<String> = [
        "compose.yaml",
        "bigbrotr.toml",
        ".env",
        "secrets/",
        "deploy/",
        "bigbrotr",
        "README",
    ]
    .into_iter()
    .filter(|name| there(name.trim_end_matches('/')))
    .map(str::to_owned)
    .collect();
    // An empty folder is what `init` makes; one with files is the data of another installation, whose passwords the
    // new ones are not.
    for engine in ["clickhouse", "postgres"] {
        let folder = Path::new(data).join(engine);
        let empty = fs::read_dir(&folder).is_ok_and(|mut files| files.next().is_none());
        if there(&folder.to_string_lossy()) && !empty {
            found.push(format!("{}/", folder.display()));
        }
    }
    found
}

/// The refusal of a folder that holds files of `init`.
pub(super) fn never_overwrites(found: &[String]) -> Failure {
    Failure::usage(
        format!("found {}", found.join(", ")),
        "init never overwrites. To start again:".into(),
        vec!["mkdir ../bigbrotr-new && cd ../bigbrotr-new".into()],
    )
}

/// The first line of the `bigbrotr.toml` that `init --restore` writes: `bigbrotr restore` puts the file of the backup in
/// its place, and until then the wrapper starts the engines for the commands of a restore.
pub(crate) const PLACEHOLDER: &str =
    "# placeholder of bigbrotr init --restore: bigbrotr restore puts the file of the backup here";

/// A valid file with the memory that the engines have for the restore. Its one relay is no relay, so an installation
/// that starts before its restore stays empty, which a restore needs.
pub(super) fn placeholder(memory: u64) -> String {
    format!(
        "{PLACEHOLDER}\n[collect]\nrelays = [\"wss://relay.example.com\"]\n\n[resources]\nmemory = \"{}\"\n",
        size::text(memory)
    )
}

/// The files of `secrets/` that a person put there for a restore, the kept keys and the backup credentials. `None`:
/// it holds a file that `init` makes, so the folder has an installation.
pub(super) fn kept() -> Option<Vec<String>> {
    let Ok(files) = fs::read_dir("secrets") else {
        return Some(Vec::new());
    };
    let mut kept: Vec<String> = files
        .flatten()
        .map(|file| file.file_name().to_string_lossy().into_owned())
        .collect();
    kept.sort();
    let made = |name: &String| name != IDENTITY && secrets().any(|own| own == *name);
    (!kept.iter().any(made)).then_some(kept)
}

/// The bytes of the `compose.yaml` of the release, which the image holds at `path`.
pub(super) fn release_compose(path: &Path) -> Result<Vec<u8>, Failure> {
    let version = env!("CARGO_PKG_VERSION");
    fs::read(path).map_err(|e| {
        Failure::config(
            "this program has no compose.yaml to install".into(),
            format!(
                "{}: {e}. The image of the release holds it; it is also the attachment compose.yaml of the release \
                 v{version}. Nothing was written.",
                path.display()
            ),
            vec![format!(
                "docker run --rm -it --user \"$(id -u):$(id -g)\" -e TZ=\"$(date +%z)\" -v \"$PWD:/run/bigbrotr\" -w /run/bigbrotr \
                 ghcr.io/bigbrotr/bigbrotr:{version} init"
            )],
        )
    })
}

/// What the writer made, for the summary.
pub(super) struct Installed {
    pub(super) hash: String,
    /// The secret files that it made, by their names.
    pub(super) secrets: Vec<String>,
    pub(super) deployed: env::Written,
}

/// Writes the install folder into the working folder: every file new, in an order in which `.env`, that makes the folder
/// an installation, comes after what it names. A run that cannot end takes away what it made, so that the next one
/// finds an empty folder.
pub(super) fn write(
    files: &Files,
    compose: &[u8],
    toml: &env::Toml,
    owner: Owner,
) -> Result<Installed, Failure> {
    let mut made = Made::of(owner);
    let result = install(&mut made, files, compose, toml);
    if result.is_err() {
        made.undo();
    }
    result
}

fn install(
    made: &mut Made,
    files: &Files,
    compose: &[u8],
    toml: &env::Toml,
) -> Result<Installed, Failure> {
    // Only a folder for a restore has files of its own there.
    if !files.restores {
        made.folder(Path::new("secrets"), 0o700)?;
    }
    let secrets = make_secrets(made)?;
    made.file(Path::new("compose.yaml"), compose, PUBLIC)?;
    // The list of relays can hold a secret path, for which its owner is the only reader.
    let mode = match &toml.config.relays {
        Relays::Listed(urls) if urls.iter().any(|u| u.secret_path()) => SECRET,
        _ => PUBLIC,
    };
    made.file(Path::new("bigbrotr.toml"), files.toml.as_bytes(), mode)?;
    made.file(Path::new("README"), files.readme.as_bytes(), PUBLIC)?;
    made.file(Path::new(".env"), files.env.as_bytes(), PUBLIC)?;
    // `config env` makes them; it is the last step, so what is not there now is of this run.
    made.tree(Path::new("deploy"));
    made.tree(Path::new("bigbrotr"));
    let deployed = env::write(env::Run::First, || Ok(toml.clone())).map_err(|mut f| {
        f.problem.detail = f.problem.detail.replace(env::KEPT, TAKEN);
        f
    })?;
    Ok(Installed {
        hash: toml.hash(),
        secrets,
        deployed,
    })
}

/// The content of a new secret file: a new identity key, the token `ops`, or 32 random bytes in hex.
fn secret(name: &str) -> Result<Vec<u8>, Failure> {
    let made = match name {
        IDENTITY => crate::key::new_file(),
        TOKENS => crate::key::random::<24>().map(|bytes| {
            tokens::line(tokens::OPS, &bytes, tokens::UNLIMITED, Scope::Ops).into_bytes()
        }),
        _ => crate::key::random_line().map(String::into_bytes),
    };
    made.map_err(|e| {
        Failure::internal(
            "the random source of the kernel cannot be read".into(),
            format!("/dev/urandom: {e}"),
        )
    })
}

/// `init --secrets`: writes each secret file of `secrets/` that is missing and gives their names. A run that cannot end
/// takes away what it made: the next one skips a file that is there, also an empty one.
pub(super) fn missing_secrets() -> Result<Vec<String>, Failure> {
    let mut made = Made::of(env::owner_here()?);
    let result = make_secrets(&mut made);
    if result.is_err() {
        made.undo();
    }
    result
}

fn make_secrets(made: &mut Made) -> Result<Vec<String>, Failure> {
    let folder = Path::new("secrets");
    if !folder.is_dir() {
        made.folder(folder, 0o700)?;
    }
    let mut written = Vec::new();
    for name in secrets() {
        let path = folder.join(&name);
        // Also a link to a file that is not there: the operator put it, and nothing says that it stays so.
        if fs::symlink_metadata(&path).is_ok() {
            continue;
        }
        match made.create(&path, &secret(&name)?, SECRET) {
            Ok(()) => written.push(name),
            // Another run wrote it in between: it has one.
            Err(e) if e.kind() == ErrorKind::AlreadyExists => {}
            Err(e) => return Err(not_written(&path, &e)),
        }
    }
    Ok(written)
}

/// What a run made, in the order in which it made it, and whom it gives that.
struct Made {
    owner: Owner,
    paths: Vec<PathBuf>,
    trees: Vec<PathBuf>,
}

impl Made {
    fn of(owner: Owner) -> Made {
        Made {
            owner,
            paths: Vec::new(),
            trees: Vec::new(),
        }
    }

    /// A new folder; never one that is there.
    fn folder(&mut self, path: &Path, mode: u32) -> Result<(), Failure> {
        let made = match fs::symlink_metadata(path) {
            Ok(_) => Err(ErrorKind::AlreadyExists.into()),
            Err(_) => self.owner.make(path, mode),
        };
        made.map_err(|e| refused(path, "/", &e))?;
        self.paths.push(path.to_owned());
        Ok(())
    }

    fn file(&mut self, path: &Path, bytes: &[u8], mode: u32) -> Result<(), Failure> {
        self.create(path, bytes, mode)
            .map_err(|e| refused(path, "", &e))
    }

    /// A new file with `bytes`, on disk; never one that is there, also not through a link.
    fn create(&mut self, path: &Path, bytes: &[u8], mode: u32) -> io::Result<()> {
        let mut file = OpenOptions::new()
            .write(true)
            .create_new(true)
            .mode(mode)
            .open(self.owner.place(path)?.path())?;
        self.paths.push(path.to_owned());
        file.write_all(bytes)
            .and_then(|()| self.owner.give(&file))
            .and_then(|()| file.sync_all())
    }

    /// A file, or a folder with all that is in it, that a later step makes, when it is not there yet.
    fn tree(&mut self, path: &Path) {
        if fs::symlink_metadata(path).is_err() {
            self.trees.push(path.to_owned());
        }
    }

    fn undo(self) {
        for tree in self.trees {
            let _ = fs::remove_file(&tree).or_else(|_| fs::remove_dir_all(&tree));
        }
        for path in self.paths.into_iter().rev() {
            let Ok(place) = self.owner.place(&path) else {
                continue;
            };
            let path = place.path();
            if path.is_dir() {
                let _ = fs::remove_dir(path);
            } else {
                let _ = fs::remove_file(path);
            }
        }
    }
}

/// A file that could not be made: another `init` made it since the check, or the disk refuses it.
fn refused(path: &Path, end: &str, e: &io::Error) -> Failure {
    if e.kind() == ErrorKind::AlreadyExists {
        return never_overwrites(&[format!("{}{end}", path.display())]);
    }
    not_written(path, e)
}

fn not_written(path: &Path, e: &io::Error) -> Failure {
    Failure::new(
        Class::Runtime,
        ProblemType::Config,
        format!("{} was not written", path.display()),
        format!("{e}; {TAKEN}"),
        vec!["make the folder one that the user of bigbrotr can write, then run it again".into()],
    )
}
