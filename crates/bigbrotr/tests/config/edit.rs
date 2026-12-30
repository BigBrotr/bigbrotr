//! What `config check` says of a file against the one of the last `config env` (docs/spec/config.md#config-check,
//! #change-level). The counts of stored rows are given here; `tests/status/changes.rs` reads them from real engines.

use bigbrotr_core::Level;
use bigbrotr_store::applied::Applied;
use clap::Parser;
use serde_json::{Value, json};

use super::check_tests::{block, screen, spec};
use super::edit::{Change, Lowered, Stored, changes, indexed};
use super::{Checked, check_text, seeds::Seeds};
use crate::around::Around;
use crate::cli::{Cli, Style};
use crate::config::exposed::ExposedDoc;
use crate::deploy::FilesPlan;
use crate::doc::{ConfigCheckDoc, Install};
use crate::render::config_check;
use crate::render::screens::Reference;

const TERMINAL: Style = Style {
    tty: true,
    color: false,
    quiet: false,
    detail: false,
    cite: false,
    width: 80,
};

fn checked(text: &str) -> Checked {
    let today = crate::date::Date::parse_day("2027-11-04").unwrap();
    let checked = check_text(text.to_owned(), today, &seeds());
    assert!(checked.errors.is_empty(), "{:?}", checked.errors);
    checked
}

fn seeds() -> Seeds {
    super::check_tests::fixture(3_000_000)
}

/// A file with the lines `collect` in its table and `kinds` in that of the levels.
fn file(collect: &str, kinds: &str) -> Checked {
    checked(&format!(
        "[collect]\nrelays = [\"wss://relay.example.com\"]\n{collect}\n[collect.kinds]\n{kinds}\n[resources]\nmemory = \"11GB\"\n"
    ))
}

fn unread(_: &Lowered<'_>) -> Option<Stored> {
    None
}

/// The install folder of a file with these changes.
fn install(applied: Applied, changes: Vec<Change>) -> Install {
    Install {
        files: FilesPlan {
            generated_current: false,
            data: "./data".into(),
            uid: 1000,
            free_bytes: None,
            not_mounted: Vec::new(),
        },
        applied,
        changes,
        public_name: None,
    }
}

/// The document of `config check` for the file `new` in it.
fn document(new: Checked, install: Install) -> ConfigCheckDoc {
    let around = Around {
        relays: None,
        keep: None,
        publish: None,
        rank: None,
        search: None,
        large: None,
    };
    let install = Some(install);
    let exposed = new
        .valid
        .as_ref()
        .map(|(config, _)| ExposedDoc::of(config, true, true));
    let path = "bigbrotr.toml".into();
    ConfigCheckDoc {
        exposed,
        ..ConfigCheckDoc::new(path, new, around, false, &[], Vec::new(), install)
    }
}

/// The document of the example of a change of docs/spec/config.md#config-check: the two files and the counts are written
/// here.
fn changed() -> ConfigCheckDoc {
    let old = file(
        "",
        "\"30023\" = \"meta\"\n\"5\" = \"meta\"\nencrypted = \"full\"",
    );
    let comments = "#\n".repeat(15);
    let new = checked(&format!(
        "[collect]\nrelays = [\"wss://relay.example.com\"]\n{comments}[resources]\nmemory = \"11GB\"\n[collect.kinds]\n\"30023\" = \"lean\"\n\"5\" = \"full\"\n\"7\" = \"skip\"\n"
    ));
    let count = |of: &Lowered<'_>| {
        Some(match of.to {
            Level::Skip => Stored {
                kinds: of.kinds.to_owned(),
                events: 214_803_117,
                bytes: 41_300_000_000,
            },
            _ => Stored {
                kinds: "4,1059".to_owned(),
                events: 30_122_940,
                bytes: 9_800_000_000,
            },
        })
    };
    let changes = changes(&new, &old, count);
    let applied = Applied {
        collect: Some(false),
        census: Some(false),
        serve: Some(false),
        maintain: Some(true),
        clickhouse: None,
        postgres: None,
        // 2027-11-02 08:14 UTC.
        collect_since_ms: Some(1_825_143_240_000),
    };
    let mut doc = document(new, install(applied, changes));
    doc.hash = Some("5be091c2".into());
    doc
}

/// `config check` of a file with the lines `new` in `[serve]` after one with the lines `old`, with the public name
/// `name` in `.env`.
fn serving(old: &str, new: &str, name: Option<&str>) -> ConfigCheckDoc {
    let [old, new] = [old, new].map(|serve| {
        checked(&format!(
            "[collect]\nrelays = [\"wss://relay.example.com\"]\n[resources]\nmemory = \"11GB\"\n[serve]\n{serve}\n"
        ))
    });
    let changes = changes(&new, &old, unread);
    let mut install = install(Applied::default(), changes);
    install.public_name = name.map(str::to_owned);
    document(new, install)
}

const PRIVATE: &str = "access = \"private\"\nurl = \"wss://bigbrotr.example.org/relay\"";
const PUBLIC: &str = "access = \"public\"\nurl = \"wss://bigbrotr.example.org/relay\"";
const NAME: Option<&str> = Some("bigbrotr.example.org");

/// The screens of a file that changes the installation.
pub(crate) fn references() -> Vec<Reference> {
    vec![
        screen("config/check-change", "", changed()),
        screen("config/check-public", "", serving(PRIVATE, PUBLIC, NAME)),
    ]
}

/// Property: the changes of the example print as docs/spec/config.md#config-check says, line by line, no line is longer
/// than 80 columns, and each command of them is one that the binary takes. Source of truth: the example of the spec.
#[test]
fn change_block_renders() {
    let doc = changed();
    let runs = doc.changes.iter().flat_map(|c| &c.effects);
    for run in runs.filter_map(|e| e.run.as_deref()) {
        Cli::try_parse_from(run.split(' ')).unwrap_or_else(|e| panic!("{run}: {e}"));
    }
    let text = config_check(&doc, &TERMINAL);
    for line in text.lines() {
        assert!(line.chars().count() <= 80, "{line}");
    }
    let (shown, _) = text.split_once("\nmemory ").unwrap();
    let shown = format!("$ bigbrotr config check\n{shown}\n");
    let of_spec = spec("config.md");
    let of_spec = of_spec.split("Example, a change;").nth(1).unwrap();
    let example = block(&format!("<a id=\"x\"></a>{of_spec}"), "x", "```");
    assert_eq!(shown, example);
}

/// The key, the two levels, the kinds and the texts with their commands.
fn told(changes: &[Change]) -> Vec<(String, String, Vec<String>)> {
    let texts = |c: &Change| {
        c.effects
            .iter()
            .flat_map(|e| [Some(e.text.clone()), e.run.clone()])
            .flatten()
            .collect()
    };
    changes
        .iter()
        .map(|c| {
            let [old, new] = [&c.old, &c.new].map(|v| v.as_str().unwrap());
            let kinds = c.kinds.as_deref().unwrap();
            (
                format!("{} {old} {new} {kinds}", c.key),
                c.origin.clone(),
                texts(c),
            )
        })
        .collect()
}

/// Property: a raise, a lowering, `skip`, a kind stored again and a removed rule each have the words of their row of
/// docs/spec/config.md#change-level and the command that brings the stored rows after them; a rule that changes no
/// level gives nothing; a kind that a narrower rule decides in both files is no part of the change; the kinds of one
/// rule that come from two levels are two changes. Source of truth: that section, and the rules of #kinds, by hand.
#[test]
fn changes_of_levels() {
    let case = |old: (&str, &str), new: (&str, &str)| {
        let [old, new] = [old, new].map(|(collect, kinds)| file(collect, kinds));
        told(&changes(&new, &old, unread))
    };
    let of = |what: &str, origin: &str, texts: &[&str]| {
        let texts: Vec<String> = texts.iter().map(|t| (*t).to_owned()).collect();
        (what.to_owned(), origin.to_owned(), texts)
    };
    let removed = "line removed: default";

    assert_eq!(
        case(("", "\"30023\" = \"lean\""), ("", "\"30023\" = \"full\"")),
        [of(
            "collect.kinds.\"30023\" lean full 30023",
            "bigbrotr.toml:5",
            &[
                "new and imported events of kind 30023 are stored full",
                "rows already stored stay lean. To make them full:",
                "bigbrotr refetch --kinds 30023",
                "it asks the relays that served each id; an id that no relay serves any more stays lean",
                "then maintain rebuilds facet_day, facet_month",
            ]
        )]
    );
    // The tags of kind 5 come back: the tables that read them follow.
    assert_eq!(
        case(("", "\"5\" = \"meta\""), ("", "\"5\" = \"lean\""))[0].2[4],
        "then maintain rebuilds deletion, facet_day, facet_month"
    );
    assert_eq!(
        case(("", ""), ("", "\"30-32\" = \"meta\"\n\"31\" = \"full\"")),
        [of(
            "collect.kinds.\"30-32\" full meta 30,32",
            "bigbrotr.toml:5",
            &[
                "new events of kinds 30, 32 are stored without content, signature and tags",
                "rows already stored stay full; the file never deletes. Once it is applied, this frees their space:",
                "bigbrotr prune --kinds 30,32 --to meta",
            ]
        )]
    );
    assert_eq!(
        case(("", ""), ("", "\"7\" = \"skip\"")),
        [of(
            "collect.kinds.\"7\" full skip 7",
            "bigbrotr.toml:5",
            &[
                "kind 7 is counted and dropped; sessions name it in their filter",
                "past absence of kind 7 stays unknown, never zero",
                "rows already stored stay; the file never deletes. Once it is applied, this frees their space:",
                "bigbrotr prune --kinds 7",
            ]
        )]
    );
    assert_eq!(
        case(("", "\"7\" = \"skip\""), ("", "")),
        [of(
            "collect.kinds.\"7\" skip full 7",
            removed,
            &[
                "new events of kind 7 are stored full",
                "past absence of kind 7 stays unknown until the audit covers it again",
            ]
        )]
    );
    let ephemeral = case(("", ""), ("", "\"20001\" = \"full\""));
    assert_eq!(
        ephemeral[0].2[1],
        "only live asks for it: its absence stays unknown, past and new"
    );
    // The rule that went stood in a range that is still there, and the encrypted group has its default again.
    let was = "\"7\" = \"skip\"\n\"1-9\" = \"lean\"\nencrypted = \"meta\"";
    let now = case(("", was), ("", "\"1-9\" = \"lean\""));
    let now: Vec<(&str, &str)> = now.iter().map(|c| (c.0.as_str(), c.1.as_str())).collect();
    let group = super::kinds::encrypted().replace(", ", ",");
    let group = group.strip_prefix("4,").unwrap();
    assert_eq!(
        now,
        [
            (
                format!("collect.kinds.encrypted meta lean {group}").as_str(),
                removed
            ),
            ("collect.kinds.\"7\" skip lean 7", "bigbrotr.toml:5"),
        ]
    );
    // The default goes down: the kinds of a rule and the encrypted ones, lean in both files, stay.
    let default = case(
        ("", "\"0-9999\" = \"full\""),
        ("default = \"lean\"", "\"0-9999\" = \"full\""),
    );
    assert_eq!(default.len(), 1);
    assert!(
        default[0]
            .0
            .starts_with("collect.default full lean 10000-10012,10014-"),
        "{}",
        default[0].0
    );
    assert_eq!(
        default[0].2[0],
        "new events of the kinds that no rule names are stored without content"
    );
    let two = case(("", "\"7\" = \"meta\""), ("", "\"6-7\" = \"lean\""));
    let two: Vec<&str> = two.iter().map(|c| c.0.as_str()).collect();
    assert_eq!(
        two,
        [
            "collect.kinds.\"6-7\" meta lean 7",
            "collect.kinds.\"6-7\" full lean 6"
        ]
    );
    assert_eq!(case(("", ""), ("", "\"7\" = \"full\"")), []);
}

/// Property: a key that is no level has its old and its new value, its line and the roles of its row of
/// docs/spec/config.md#reload; a key that the old file does not set had its default, the same value written another way
/// is no change, a list says what it gains and loses, and the path of a relay and of a directory that can be a secret is
/// hidden, also when it is all that changes. Source of truth: the table of #reload and #defaults, and #errors ("No
/// message shows a credential").
#[test]
fn changes_of_other_keys() {
    const TOKEN: &str = "0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef";
    let old = checked(&format!(
        "[collect]\nrelays = [\"wss://a.example.com\", \"wss://b.example.com\"]\nnetworks = [\"clearnet\", \"tor\"]\n[identity]\ncontact = \"mailto:me@example.com\"\n[resources]\nmemory = \"6GB\"\n[census]\ncanary = [\"wss://nwc.example.com/{TOKEN}\"]\n"
    ));
    let other = TOKEN.replace('0', "f");
    let new = checked(&format!(
        "[resources]\nmemory = \"6000MB\"\nnew_connections_per_second = 7\n[collect]\nrelays = [\"wss://b.example.com\", \"wss://c.example.com\", \"wss://d.example.com\"]\nnetworks = [\"tor\", \"clearnet\"]\n[census]\ncanary = [\"wss://nwc.example.com/{other}\"]\ndirectories = [{{ name = \"mine\", url = \"https://dir.example.com/{TOKEN}\", path = \"$.relays\" }}]\n"
    ));
    let of = changes(&new, &old, unread);
    let text = json!(of).to_string();
    assert!(!text.contains(TOKEN) && !text.contains(&other), "{text}");
    let row = |key: &str, old: Value, new: Value, origin: &str, roles: &[&str], texts: &[&str]| {
        let effects: Vec<Value> = texts
            .iter()
            .map(|t| json!({ "text": t, "run": null }))
            .collect();
        json!({
            "key": key, "old": old, "new": new, "origin": origin, "roles": roles,
            "kinds": null, "stored": null, "effects": effects,
        })
    };
    let (every, census) = (
        &["collect", "census", "maintain", "serve"][..],
        &["census"][..],
    );
    let [a, b, c, d] = ["a", "b", "c", "d"].map(|n| format!("wss://{n}.example.com"));
    let hidden = "wss://nwc.example.com/…";
    let want = vec![
        row(
            "collect.relays",
            json!([a, b]),
            json!([b, c, d]),
            "bigbrotr.toml:5",
            &["collect", "census", "maintain", "migrate", "serve"],
            &[
                &format!("added 2 items: {c}, {d}"),
                &format!("removed 1 item: {a}"),
            ],
        ),
        // The order is another text of the file of a role, so its roles start again.
        row(
            "collect.networks",
            json!(["clearnet", "tor"]),
            json!(["tor", "clearnet"]),
            "bigbrotr.toml:6",
            &["collect", "census", "maintain", "migrate", "serve"],
            &["the same items in another order"],
        ),
        row(
            "identity.contact",
            json!("mailto:me@example.com"),
            json!(null),
            "line removed: default",
            every,
            &[],
        ),
        row(
            "resources.new_connections_per_second",
            json!(20),
            json!(7),
            "bigbrotr.toml:3",
            &["collect", "census"],
            &[],
        ),
        row(
            "census.canary",
            json!([hidden]),
            json!([hidden]),
            "bigbrotr.toml:8",
            census,
            &[
                &format!("added 1 item: {hidden}"),
                &format!("removed 1 item: {hidden}"),
            ],
        ),
        row(
            "census.directories",
            json!([]),
            json!(["mine (https://dir.example.com)"]),
            "bigbrotr.toml:9",
            census,
            &["added 1 item: mine (https://dir.example.com)"],
        ),
    ];
    let shown: Vec<Value> = of.iter().map(|c| json!(c)).collect();
    assert_eq!(shown, want);
    // Each effect is printed once.
    let text =
        crate::render::config_check(&document(new, install(Applied::default(), of)), &TERMINAL);
    for once in ["added 2 items", "in another order", "added 1 item: mine"] {
        assert_eq!(text.matches(once).count(), 1, "{once}: {text}");
    }
}

/// Property: each command of a change is printed whole on one line, also a list of kinds of over 80 columns, so that a
/// person can paste it. A file that stores no kind stops collect and restarts the others: no word of a restart of
/// collect or of a gap that is fetched again. Source of truth: the commands of the document; `scale: 0` of
/// docs/spec/config.md#reload.
#[test]
fn commands_whole_and_collect_stops() {
    let applied = Applied {
        collect: Some(false),
        census: Some(false),
        serve: None,
        maintain: Some(true),
        clickhouse: None,
        postgres: None,
        collect_since_ms: None,
    };
    let shown = |collect: &str, kinds: &str| {
        let new = file(collect, kinds);
        let changes = changes(&new, &file("", ""), unread);
        let runs: Vec<String> = changes
            .iter()
            .flat_map(|c| &c.effects)
            .filter_map(|e| e.run.clone())
            .collect();
        let doc = document(new, install(applied, changes));
        (runs, crate::render::config_check(&doc, &TERMINAL))
    };
    let (runs, text) = shown("default = \"meta\"", "");
    assert!(runs.iter().any(|run| run.len() > 80), "{runs:?}");
    for run in &runs {
        let line = format!("        {run}");
        assert!(text.lines().any(|l| l == line), "{run}: {text}");
    }
    assert!(text.contains("it restarts collect and census: live sockets"));

    let (_, text) = shown("default = \"skip\"", "encrypted = \"skip\"");
    let apply = "docker compose up -d\n            it stops collect, so no relay is read\n            it restarts census\n";
    assert!(text.contains(apply), "{text}");
    assert!(!text.contains("fetched again"), "{text}");
}

/// Property: a change that makes an engine again restarts every role, also one whose file did not change, and the line
/// says so. Source of truth: `restart: true` of the release `compose.yaml`, docs/spec/config.md#reload.
#[test]
fn an_engine_restarts_every_role() {
    let applied = Applied {
        maintain: Some(false),
        clickhouse: Some(false),
        ..Applied::default()
    };
    let doc = document(file("", ""), install(applied, Vec::new()));
    let text = crate::render::config_check(&doc, &TERMINAL);
    assert!(
        text.contains("it restarts clickhouse and every role: no relay"),
        "{text}"
    );
}

/// Property: a change that turns the search on, or changes its kinds, says about how long its index is built, in what
/// order, and that a search reads the months that are ready; with no event there is no build, and with no answer of the
/// engine no time. Source of truth: the rate of docs/spec/config.md#search-cost, by hand.
#[test]
fn a_change_of_the_search_says_its_time() {
    let on = |events| indexed(true, events).text;
    let built = on(Some(21_000_000));
    assert!(
        built.contains("about 16 min for 21 M events (estimate)"),
        "{built}"
    );
    assert!(built.contains("the newest months first"), "{built}");
    let billion = on(Some(1_000_000_000));
    assert!(
        billion.contains("about 13 h 13 min for 1.0 billion events"),
        "{billion}"
    );
    assert!(
        on(Some(1)).contains("about 1 min for 1 events"),
        "{}",
        on(Some(1))
    );
    assert!(on(None).contains("a time that is not known here"));
    assert!(on(Some(0)).contains("ready at once"));
    assert!(indexed(false, None).text.contains("clears the text index"));
}

/// Property: a change that moves a limit of an engine names the engine that Compose makes again, once for each key that
/// moves it; the same value written in another way, and a change of a list that turns neither Tor nor the ranking on or
/// off, name none. Source of truth: the rows `memory`, `[resources.memory_parts]`, `cores`, `networks`, `default`,
/// `[census] geo_database`, `[serve] surfaces` and `[rank] seeds` of docs/spec/config.md#reload.
#[test]
fn engines_made_again_are_named() {
    const SEED: &str = "3bf0c63fcb93463407af97a5e5ee64fa883d107ef9e558472c4eb9aaaefa459d";
    let of = |collect: &str, resources: &str, rank: &str| {
        checked(&format!(
            "[collect]\nrelays = [\"wss://relay.example.com\"]\n{collect}\n[resources]\n{resources}\n[rank]\n{rank}\n"
        ))
    };
    let tor = "networks = [\"clearnet\", \"tor\"]";
    let seeds = format!("seeds = [\"{SEED}\"]");
    let base = || of("", "memory = \"11GB\"\ncores = 2", "");
    let more = "memory = \"11GB\"\ncores = 2\nmemory_parts = { postgres = \"400MB\" }";
    let with = |table: &str| format!("memory = \"11GB\"\ncores = 2\n{table}");
    for (new, key, engines) in [
        (
            of("", "memory = \"12GB\"\ncores = 2", ""),
            "resources.memory",
            Some("ClickHouse"),
        ),
        (
            of("", more, ""),
            "resources.memory_parts.postgres",
            Some("ClickHouse and PostgreSQL"),
        ),
        (
            of("", "memory = \"11GB\"\ncores = 1", ""),
            "resources.cores",
            Some("ClickHouse"),
        ),
        (
            of(tor, "memory = \"11GB\"\ncores = 2", ""),
            "collect.networks",
            Some("ClickHouse"),
        ),
        (
            of("", "memory = \"11GB\"\ncores = 2", &seeds),
            "rank.seeds",
            Some("ClickHouse"),
        ),
        (
            of("", &with("[serve]\nsurfaces = [\"web\", \"api\"]"), ""),
            "serve.surfaces",
            Some("ClickHouse"),
        ),
        (
            of("", &with("[serve]\nsurfaces = [\"relay\"]"), ""),
            "serve.surfaces",
            None,
        ),
        (
            of("", &with("[census]\ngeo_database = \"/db/city.mmdb\""), ""),
            "census.geo_database",
            Some("ClickHouse"),
        ),
        (
            of("since = \"3 days\"", "memory = \"11000MB\"\ncores = 2", ""),
            "collect.since",
            None,
        ),
    ] {
        let changes = changes(&new, &base(), unread);
        let [change] = &changes[..] else {
            panic!("{key}: {changes:?}")
        };
        assert_eq!(change.key, key);
        let named: Vec<&str> = change
            .effects
            .iter()
            .map(|e| e.text.as_str())
            .filter(|text| text.starts_with("Compose makes"))
            .collect();
        let want = engines.map(|e| {
            format!("Compose makes {e} again, with other limits; every role waits for that")
        });
        assert_eq!(
            named,
            want.iter().map(String::as_str).collect::<Vec<_>>(),
            "{key}"
        );
    }
    // A level alone moves no part; every kind at `skip` stops collect.
    let resources = "memory = \"11GB\"\ncores = 2";
    let some = of("default = \"skip\"", resources, "");
    let every = "default = \"skip\"\n[collect.kinds]\nencrypted = \"skip\"";
    let none = of(every, resources, "");
    for (new, times) in [(&some, 0), (&none, 1)] {
        let changes = changes(new, &base(), unread);
        let effects = changes.iter().flat_map(|c| &c.effects);
        let named = effects.filter(|e| e.text.starts_with("Compose makes ClickHouse again"));
        assert_eq!(named.count(), times, "{changes:?}");
    }
}

/// Property: a file that makes the installation public says who reads from then on, and gives the two checks of the
/// example, each on a line of its own; with one surface only its own words and check; with no public name, on the way
/// back to private, and for another change of a public file none. Source of truth: the second example of
/// docs/spec/config.md#config-check.
#[test]
fn change_to_public() {
    let of = |old: &str, new: &str, name| config_check(&serving(old, new, name), &TERMINAL);
    let of_spec = spec("config.md");
    let example = of_spec.split("Example, the change to public mode").nth(1);
    let example = block(&format!("<a id=\"x\"></a>{}", example.unwrap()), "x", "```");
    let text = of(PRIVATE, PUBLIC, NAME);
    let reads = "      anyone who reaches the port reads the pages, /v1 and the archive relay\n      with no token\n";
    assert!(example.contains(reads) && text.contains(reads), "{text}");
    let then = |text: &str| text.find("then    ").map(|at| text[at..].to_owned());
    let checks = then(&example).unwrap();
    assert!(checks.ends_with("→ 426\n"), "{checks}");
    assert!(then(&text).unwrap().starts_with(&checks), "{text}");

    let api = format!("{PUBLIC}\nsurfaces = [\"api\"]");
    let text = of("", &api, NAME);
    assert!(
        text.contains("reads /v1 with no token") && !text.contains("example.org/  "),
        "{text}"
    );
    assert!(
        then(&text).unwrap().contains("/v1/status → 401\n"),
        "{text}"
    );

    let back = of(PUBLIC, PRIVATE, NAME);
    assert!(
        back.contains("      every request needs a token\n"),
        "{back}"
    );
    let less = of(PUBLIC, &api, NAME);
    assert!(less.contains("reads /v1 with no token"), "{less}");
    let none = [back, of(PRIVATE, PUBLIC, None), less];
    assert!(none.iter().all(|text| then(text).is_none()), "{none:?}");
}

/// Property (#747): the raise of kind 30023 from lean to full names `bigbrotr refetch --kinds 30023`, and the binary
/// takes that command. Source of truth: docs/spec/config.md#change-level.
#[test]
fn change_level_refetch() {
    let [old, new] = ["lean", "full"].map(|l| file("", &format!("\"30023\" = \"{l}\"")));
    let runs: Vec<String> = changes(&new, &old, unread)
        .into_iter()
        .flat_map(|c| c.effects)
        .filter_map(|e| e.run)
        .collect();
    assert_eq!(runs, ["bigbrotr refetch --kinds 30023"]);
    assert!(Cli::try_parse_from(runs[0].split(' ')).is_ok());
}
