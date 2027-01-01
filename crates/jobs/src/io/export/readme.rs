//! `README.md` of a folder, and the line to cite it with (docs/spec/data.md#export): both from the manifest alone, so
//! neither can name the machine.

use std::fmt::Write as _;

use bigbrotr_core::doc::thousands;
use bigbrotr_core::url::HIDDEN_PATH;
use serde_json::Value;

use super::{removed, words};
use crate::io::folder::{Brought, Evidence, Form, Manifest, Period, Source, extension, tables};
use crate::io::text::counted;
use crate::io::time;

/// Three queries that run on every folder, each with what it answers.
const QUERIES: [(&str, &str); 3] = [
    (
        "The events by kind, and how many of them have their content:",
        include_str!("sql/readme_kinds.sql"),
    ),
    (
        "The relays that served the most of these events:",
        include_str!("sql/readme_relays.sql"),
    ),
    (
        "What was asked of each relay URL, and how it ended:",
        include_str!("sql/readme_readings.sql"),
    ),
];

/// The line to cite a folder with: its source, its software, its filter, its cut, its relay map and its configuration.
pub(super) fn cite(manifest: &Manifest) -> String {
    let filter = &manifest.filter;
    let kinds = filter.kinds.as_ref().map_or_else(
        || "all kinds".to_owned(),
        |kinds| format!("kinds {}", super::list(kinds, ", ")),
    );
    let window = match (filter.since, filter.until) {
        (None, None) => "every created_at".to_owned(),
        (Some(since), Some(until)) if time::whole_days(since, until) => format!(
            "created_at {}..{}",
            time::date(since / time::DAY_S),
            time::date(until / time::DAY_S)
        ),
        (since, until) => format!(
            "created_at {}..{}",
            since.map_or_else(String::new, time::instant),
            until.map_or_else(String::new, time::instant)
        ),
    };
    let mut parts = vec![
        maker(manifest.source.as_ref()),
        format!("bigbrotr {}", manifest.software.version),
        format!("export {kinds}"),
    ];
    parts.extend(filter.relay.as_ref().map(|url| format!("relay {url}")));
    parts.push(window);
    let after = manifest.cut.after.as_ref();
    parts.extend(after.map(|day| format!("only what entered after insert day {day}")));
    let hash = manifest.collect.last().map(|p| p.config_hash.as_str());
    parts.extend([
        format!("as of insert day {}", manifest.cut.as_of),
        format!("map {}", manifest.cut.canon),
        format!("config {}", hash.unwrap_or("none")),
    ]);
    parts.join(" · ")
}

fn maker(source: Option<&Source>) -> String {
    source.map_or_else(
        || "unnamed installation".to_owned(),
        |source| source.named.to_string(),
    )
}

/// The template of `README.md`, which names the software by its home page `site`. It says no time of its own: two exports of one cut have equal files.
pub(super) fn readme(manifest: &Manifest, form: Form, site: &str) -> String {
    let [filter, window] = words(&manifest.filter);
    let software = &manifest.software;
    let commit = match software.commit.as_str() {
        "" => String::new(),
        commit => format!(" ({commit})"),
    };
    let licence = manifest.licence.as_ref().map_or_else(
        || "no licence stated".to_owned(),
        |licence| format!("{licence},"),
    );
    let (from, networks) = manifest.source.as_ref().map_or_else(
        || ("unknown".to_owned(), String::new()),
        |source| {
            let vantage = source.vantage.as_ref();
            (
                vantage.map_or_else(
                    || "a place that it does not state".to_owned(),
                    |cell| format!("the geohash cell {cell}"),
                ),
                format!(", over {}", source.networks.join(" and ")),
            )
        },
    );
    let mut cut = format!(
        "insert day {}: the rows that entered the installation up to that day",
        manifest.cut.as_of
    );
    // A write to a String never fails.
    if let Some(after) = &manifest.cut.after {
        let _ = write!(cut, ", and after insert day {after}");
    }
    let end = extension(form);
    let mut held = String::new();
    for table in tables() {
        if let Some(files) = manifest.tables.get(table.name) {
            let _ = writeln!(
                held,
                "- `{}/`: {} in {}. {}",
                table.name,
                counted(files.rows, "row"),
                counted(files.files, "file"),
                table.what
            );
        }
    }
    let mut queries = String::new();
    for (what, sql) in QUERIES {
        let _ = write!(queries, "\n{what}\n\n```sql\n{}\n```\n", sql.trim_end());
    }
    let limits: String = limits(manifest, form)
        .iter()
        .map(|limit| format!("- {limit}\n"))
        .collect();
    format!(
        "# What one BigBrotr installation saw on Nostr\n\n\
         This folder is an export of BigBrotr ({site}), an observatory and archive of the Nostr network: \
         signed events, on which relays they were seen and since when, and what was asked of which relay.\n\n\
         - Made by: {maker}\n\
         - Observed from: {from}{networks}\n\
         - Software: bigbrotr {version}{commit}, ClickHouse {clickhouse}\n\
         - Filter: {filter} · {window}\n\
         - Cut: {cut}\n\
         - Seen by: {seen}\n\
         - Licence: {licence} for the observations of this installation (its copies, readings and checks). The \
         events belong to their authors.\n\n\
         ## What is in it\n\n\
         {held}\n\
         The files of the events and the changes are `.{end}` files, one folder per month of `created_at`. \
         `SCHEMA.md` says what each column is, `MANIFEST.json` holds every fact of this page and more, and \
         `sha256sum -c SHA256SUMS` checks the files.\n\n\
         ## Open it\n\n\
         Start DuckDB (https://duckdb.org) in this folder: `duckdb -init views.sql`. The views `bb.*` are those of the \
         installation, so a query runs on both. Only the parameter of a view has another sign: \
         `FROM bb.copy_changes_of(id := '…')` here, and `=` in place of `:=` there.\n\
         {queries}{joined}\n\
         ## What it cannot say\n\n\
         {limits}\n\
         ## Cite it\n\n\
         ```text\n{cite}\n```\n",
        maker = maker(manifest.source.as_ref()),
        seen = seen(manifest),
        joined = joined(manifest),
        version = software.version,
        clickhouse = software.clickhouse,
        cite = manifest.cite.as_deref().unwrap_or_default(),
    )
}

/// Who saw the copies of the events: this installation, or the sources of its imports.
fn seen(manifest: &Manifest) -> String {
    let Some(Evidence {
        own,
        imported,
        sources,
    }) = &manifest.evidence
    else {
        return "this installation: every change is its own".to_owned();
    };
    // A foreign manifest gave the name, so nothing in it may end the code.
    let source =
        |of: &Brought| format!("import {}, `{}`", of.import_id, of.source.replace('`', "'"));
    let sources: Vec<String> = sources.iter().map(source).collect();
    let sources = match sources.join("; ") {
        none if none.is_empty() => none,
        some => format!(" ({some})"),
    };
    format!(
        "this installation {}, {}; imported, so others state it: {}, {}{sources}",
        counted(own.events, "event"),
        counted(own.changes, "change"),
        counted(imported.events, "more event"),
        counted(imported.changes, "change"),
    )
}

/// How to read a folder of `--after` with the one before it.
fn joined(manifest: &Manifest) -> String {
    let cut = &manifest.cut;
    let (Some(after), Some(base)) = (&cut.after, &cut.base_sha256) else {
        return String::new();
    };
    format!(
        "\n## Read it with the folder before it\n\n\
         This folder holds only what entered after insert day {after}. The folder that it goes on from has a \
         `MANIFEST.json` with the SHA-256 `{base}`. Name both in DuckDB, and the ones before that one, and the views read \
         them as one, with the marks of the newest cut:\n\n\
         ```sql\nSET VARIABLE folders = ['../the-folder-before', '.'];\n```\n"
    )
}

fn limits(manifest: &Manifest, form: Form) -> Vec<String> {
    let mut limits = vec![
        "One point of view: it holds what the relays served to this installation, from its place. What is not here can \
         still exist."
            .to_owned(),
    ];
    // The key that signs the manifest is the one that names its maker.
    let npub = manifest
        .source
        .as_ref()
        .and_then(|of| of.named.npub.as_ref());
    limits.push(npub.map_or_else(
        || "Nobody signed this folder, so nothing in it proves who made it.".to_owned(),
        |npub| {
            format!(
                "`MANIFEST.sig` is the signature of `MANIFEST.json` by the key {npub}: the holder of that key made this \
                 folder, and a file whose SHA-256 is not that of the manifest was changed since. It does not prove that a \
                 relay served an event, or when: that is the word of the maker."
            )
        },
    ));
    limits.extend(manifest.collect.last().map(|now| {
        let before = match manifest.collect.len() {
            1 => "",
            _ => "; the key `collect` of `MANIFEST.json` has the levels of every time before",
        };
        format!(
            "The levels of the kinds: `full` keeps an event whole, `lean` drops its content, `meta` also its signature \
             and most tags, and an event of a kind at `skip` is not stored.{} At the cut: {}{before}.",
            match now.levels.get("content_max") {
                Some(_) => " Above `content_max` a content of a kind that people do not read is not here: its event is `lean`.",
                None => "",
            },
            levels(now)
        )
    }));
    if form == Form::Jsonl {
        limits.push(
            "A line of `events/` is a signed event, so the events below the level `full` are not in this folder; their \
             copies are."
                .to_owned(),
        );
    }
    if manifest.access_mode == super::access_mode(true) {
        limits.push(
            "This is a public folder: a check has no `reason_text`, `retry_after`, `cf_mitigated`, `via` or `server`, \
             and a relay no `software` or `version`, where that text of the relay can name the secret path of a relay \
             URL."
                .to_owned(),
        );
    }
    if let Some(last_ms) = manifest.removed.iter().map(|one| one.last_ms).max() {
        let what: Vec<String> = manifest.removed.iter().map(removed::words).collect();
        limits.push(format!(
            "This installation removed on purpose (`prune`, `keep`), the last time on {}: {}. An import can have \
             brought some of it back; what is not here says nothing about a relay.",
            time::date(u64::try_from(last_ms / 86_400_000).unwrap_or(0)),
            what.join("; ")
        ));
    }
    if manifest.left_out.secret_paths > 0 {
        limits.push(format!(
            "The path of a relay URL can be a secret. Here {} with such a path {} in `{HIDDEN_PATH}`, and two of one host \
             read as one relay. An event is as its author signed it, also when its own text names such a URL.",
            counted(manifest.left_out.secret_paths, "URL"),
            if manifest.left_out.secret_paths == 1 { "ends" } else { "end" }
        ));
    }
    if manifest.cut.after.is_some() {
        limits.push(
            "An event is in the folder of the day it entered, and stays there as it was: a body that this installation \
             got in full only after that cut is not in this folder. A new export with no `--after` has it."
                .to_owned(),
        );
        limits.extend(super::no_requests(&manifest.filter).map(|left_out| {
            format!(
                "The filter leaves out {left_out}, so with the folders before this one an event of theirs does not show \
                 a deletion or vanish request that entered after their cut."
            )
        }));
    }
    limits.extend(manifest.coverage.as_ref().map(|coverage| {
        let of = coverage.readings;
        let ended = format!(
            "The coverage: {} got to the end, {} were interrupted, {} refused, and of {} no end was seen.",
            counted(of.complete, "reading"),
            thousands(of.interrupted),
            thousands(of.refused),
            thousands(of.open)
        );
        match &coverage.months {
            Some([first, last]) => format!(
                "{ended} Those of the past got through `created_at` from {first} to {last}, each its own stretch of its \
                 own relay (`bb.readings`): only in such a stretch does \"not here\" mean \"the relay did not serve it\"."
            ),
            None => format!(
                "{ended} None of them got through a time of the past, so the folder can say \"seen\" and never \"not \
                 seen\"."
            ),
        }
    }));
    limits
}

/// `default full, 7 lean, content_max 16,384 bytes`: the level of each rule of a configuration, and its limit.
fn levels(of: &Period) -> String {
    let Some(rules) = of.levels.as_object() else {
        return "unknown".to_owned();
    };
    let word = |level: &Value| match level.as_u64() {
        Some(most) => format!("{} bytes", thousands(most)),
        None => level.as_str().unwrap_or("unknown").to_owned(),
    };
    let default = rules
        .get("default")
        .map(|level| format!("default {}", word(level)));
    let others = rules.iter().filter(|(kind, _)| *kind != "default");
    default
        .into_iter()
        .chain(others.map(|(kind, level)| format!("{kind} {}", word(level))))
        .collect::<Vec<_>>()
        .join(", ")
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::{Period, levels};

    // Property: the line of the levels has the default first and the limit of a large content in bytes. Source of truth:
    // the row of `config_log` in docs/spec/data.md#small-record, by hand.
    #[test]
    fn levels_and_their_limit() {
        let of = Period {
            from_ms: 0,
            to_ms: None,
            config_hash: String::new(),
            provenance: "all".to_owned(),
            levels: json!({"7": "lean", "content_max": 16_384, "default": "full"}),
        };
        assert_eq!(
            levels(&of),
            "default full, 7 lean, content_max 16,384 bytes"
        );
    }
}
