//! `author`, `coverage` and `stats` of the binary on real engines (docs/spec/cli.md#author-coverage-query, #stats).

use bigbrotr_store::testkit::TempDb;
use serde_json::Value;

use super::common::terminal;
use super::pages::{self, Env};
use super::record::{self, Ev};
use super::{bigbrotr, config, env, problem, text};

/// 2026-11-28T12:00:00Z.
const AT: u64 = 1_795_867_200;
const NPUB: &str = "npub12tezvedxpsfd9zgctk2sa6ypxcy3vmmtzy730rtvplfeq8lj8xssnchqsj";

/// Each question with flags that its rows answer.
const QUESTIONS: [&str; 11] = [
    "events --period day --since 2026-11-28 --until 2026-11-30 --kinds 1",
    "events --period month --month 2026-11 --by nip --sort events",
    "author-volume --month 2026-11 --by family",
    "cited",
    "delay --month 2026-11 --kinds 1",
    "replication --month 2026-11 --kinds 1",
    "authors --period month --since 2026-10 --until 2026-11",
    "deletions --month 2026-11",
    "overlap --month 2026-11",
    "relay wss://r001.example --since 2026-10 --until 2026-11",
    "summary --name events_total,events_month",
];

/// Two relays, three events of one author with their sightings, and the statistics of one closed insert day.
async fn installed() -> (TempDb, Env, Ev) {
    let (db, env) = pages::installed(2, record::now_ms()).await;
    let mut last = None;
    for (n, kind) in [(1, 1), (2, 1), (3, 7)] {
        let e = Ev {
            id: record::hex_of(1, n),
            pubkey: record::hex_of(2, 1),
            kind,
            created_at: AT + n,
            tags: vec![vec!["t".into(), "attic".into()]],
            content: "first light".into(),
        };
        record::event(&db, &e).await;
        let seen = i64::try_from(e.created_at).unwrap() * 1000 + 250;
        record::sighting(&db, &e, 1, seen).await;
        last = Some(e);
    }
    let e = last.unwrap();
    let day = e.ins();
    record::closed(&db, day).await;
    let key = format!("unhex('{}')", e.pubkey);
    for sql in [
        format!(
            "INSERT INTO kind_day SELECT toDate('2026-11-28'), arrayJoin([1, 7]) AS kind, {day}, if(kind = 1, 2, 1), 22, 0"
        ),
        format!(
            "INSERT INTO headline_log SELECT {day}, 'events_month', toDate('2026-11-01'), 3, 2, 2, 0, now64(3) \
             UNION ALL SELECT {day}, 'events_total', toDate(0), 3, 0, 0, 0, now64(3)"
        ),
        format!(
            "INSERT INTO author_kind SELECT {key}, arrayJoin([1, 7]) AS kind, if(kind = 1, 2, 1), {AT} + 1, {AT} + 3, {day}"
        ),
    ] {
        record::ch(&db, &sql).await;
    }
    (db, env, e)
}

fn args(question: &str) -> Vec<&str> {
    ["stats"].into_iter().chain(question.split(' ')).collect()
}

fn cite(question: &str, env: &Env) -> (String, Value) {
    let shown = pages::printed(&[&args(question)[..], &["--json"]].concat(), env);
    let doc: Value = serde_json::from_str(&shown).unwrap();
    (doc["cite"].as_str().unwrap().to_owned(), doc)
}

// Property: each answer prints its `cite` field unchanged, on a terminal over some lines and in a pipe as the last line
// of stderr with the rows alone on stdout; the command that it ends with gives the same text again. It starts with the
// source: the name and the npub, the npub alone, or "unnamed installation" with both keys of `cut.source` null. Source of
// truth: the field, docs/spec/api.md#cut.
#[tokio::test]
async fn cite_line() {
    let (db, unnamed, _) = installed().await;
    let file = &unnamed
        .iter()
        .find(|(name, _)| *name == "BIGBROTR_CONFIG")
        .unwrap()
        .1;
    let named = format!("{file}.named.toml");
    let text_of = std::fs::read_to_string(file).unwrap();
    std::fs::write(
        &named,
        format!("[identity]\nname = \"Attic Observatory\"\n{text_of}"),
    )
    .unwrap();
    let with = |extra: &[(&'static str, &str)]| -> Env {
        let extra = extra
            .iter()
            .map(|(name, value)| (*name, (*value).to_owned()));
        unnamed.iter().cloned().chain(extra).collect()
    };
    let of_npub = with(&[("BIGBROTR_IDENTITY_NPUB", NPUB)]);
    let both = with(&[
        ("BIGBROTR_IDENTITY_NPUB", NPUB),
        ("BIGBROTR_CONFIG", &named),
    ]);

    for question in QUESTIONS {
        let (cite, doc) = cite(question, &both);
        assert!(
            cite.starts_with(&format!("Attic Observatory ({NPUB}) · ")),
            "{cite}"
        );
        assert_eq!(doc["cut"]["source"]["npub"], NPUB, "{question}");

        let piped = bigbrotr(&args(question), &both, "");
        assert_eq!(
            piped.status.code(),
            Some(0),
            "{question}: {}",
            text(&piped.stderr)
        );
        assert!(
            !text(&piped.stdout).contains("bigbrotr stats"),
            "{question}"
        );
        let said = text(&piped.stderr);
        assert_eq!(
            said.lines().last(),
            Some(format!("cite\t{cite}").as_str()),
            "{question}"
        );

        let on_terminal = |args: &[&str]| {
            let (code, shown) = terminal::run(args, "", |script| {
                script.envs(both.iter().map(|(name, value)| (*name, value)));
            });
            assert_eq!(code, Some(0), "{args:?}: {shown}");
            shown.replace('\r', "")
        };
        let shown = on_terminal(&args(question));
        let (_, lines) = shown.split_once("\ncite\n").unwrap();
        let lines: Vec<&str> = lines.lines().collect();
        assert_eq!(lines.join(" "), cite, "{shown}");
        // No value of these questions holds a space.
        let command = cite.rsplit(" · ").next().unwrap();
        let again: Vec<&str> = command
            .strip_prefix("bigbrotr ")
            .unwrap()
            .split(' ')
            .collect();
        assert_eq!(on_terminal(&again), shown, "{command}");
    }
    let (cite_of_npub, _) = cite(QUESTIONS[0], &of_npub);
    assert!(
        cite_of_npub.starts_with(&format!("{NPUB} · ")),
        "{cite_of_npub}"
    );
    let (cite_of_none, doc) = cite(QUESTIONS[0], &unnamed);
    assert!(
        cite_of_none.starts_with("unnamed installation · "),
        "{cite_of_none}"
    );
    let source = &doc["cut"]["source"];
    assert!(
        source["name"].is_null() && source["npub"].is_null(),
        "{source}"
    );
    drop(db);
}

// Property: the answers hold the rows written: the events of the day by kind, the published events of the author, and
// nothing of a kind that was not asked for; an author with no event exits 4, a relay that is not in the registry too,
// and a page after another gives each row once. Source of truth: the three events written here.
#[tokio::test]
async fn answers_of_the_rows() {
    let (_db, env, e) = installed().await;
    let rows = pages::printed(&args(QUESTIONS[0]), &env);
    assert_eq!(rows, "2026-11-28\t1\tshort text note\t2\t22\n");
    let all = args("events --since 2026-11-28 --until 2026-11-28 --limit 1");
    let walked = pages::printed(&[&all[..], &["--all"]].concat(), &env);
    assert_eq!(
        walked,
        "2026-11-28\t1\tshort text note\t2\t22\n2026-11-28\t7\treaction\t1\t22\n"
    );
    let first = pages::printed(&[&all[..], &["--json"]].concat(), &env);
    let first: Value = serde_json::from_str(&first).unwrap();
    let next = [&all[..], &["--cursor", first["next"].as_str().unwrap()]].concat();
    assert_eq!(
        pages::printed(&next, &env),
        "2026-11-28\t7\treaction\t1\t22\n"
    );

    let shown = pages::printed(&["author", &e.pubkey], &env);
    assert!(shown.contains(&format!("\nhex\t{}\n", e.pubkey)), "{shown}");
    assert!(shown.contains("\nevents\t3 published\t"), "{shown}");
    assert!(shown.contains("\nkinds\t1: 2\t7: 1\n"), "{shown}");
    let npub = shown
        .lines()
        .next()
        .unwrap()
        .strip_prefix("npub\t")
        .unwrap();
    assert_eq!(
        pages::printed(&["author", npub, "-q"], &env),
        format!("{npub}\n")
    );

    for by in ["month", "relay"] {
        let shown = pages::printed(&["coverage", "--by", by, "--json"], &env);
        let doc: Value = serde_json::from_str(&shown).unwrap();
        assert_eq!(doc["format"], "bigbrotr.coverage/1", "{by}");
    }
    for missing in [
        &["author", &record::hex_of(2, 9)][..],
        &["stats", "relay", "wss://nowhere.example.org"],
        &["coverage", "--relay", "wss://nowhere.example.org"],
    ] {
        let out = bigbrotr(&[missing, &["--json"]].concat(), &env, "");
        assert_eq!(
            out.status.code(),
            Some(4),
            "{missing:?}: {}",
            text(&out.stdout)
        );
        assert_eq!(problem(&out), "/docs/problems#not-found", "{missing:?}");
    }
}

/// The commands under `path` in the help of the binary: each stands two columns in.
fn commands_of(path: &str) -> Vec<String> {
    let out = bigbrotr(&[path, "--help"], &Env::new(), "");
    let help = text(&out.stdout);
    let (list, _) = help.split_once("\nGlobal options:\n").unwrap();
    let names = list.lines().filter_map(|line| line.strip_prefix("  "));
    names
        .filter(|name| name.starts_with(|c: char| c.is_ascii_lowercase()))
        .map(|name| name.split_whitespace().next().unwrap().to_owned())
        .collect()
}

// Property: `stats` with no question lists each question that the binary answers, one item and one row each, with the
// sentence of its own document and a theme of the page; the number now is that of the log, `null` with its word where
// there is none. An installation that runs only the census has each question that counts events as not collected. Source
// of truth: the help of `bigbrotr stats`, the routes of the OpenAPI document, the documents of the questions, the table of
// docs/spec/web.md#stats-index, the row of the log written here.
#[tokio::test]
async fn stats_index_is_the_list() {
    let (_db, env, _) = installed().await;
    let index = |env: &Env| -> Value {
        serde_json::from_str(&pages::printed(&["stats", "--json"], env)).unwrap()
    };
    let doc = index(&env);
    let items = doc["items"].as_array().unwrap();
    let word = |item: &Value| item["question"].as_str().unwrap().to_owned();
    let mut listed: Vec<String> = items.iter().map(word).collect();
    let rows = pages::printed(&["stats"], &env);
    let first = rows.lines().map(|row| row.split('\t').next().unwrap());
    assert_eq!(first.collect::<Vec<_>>(), listed, "{rows}");
    let mut commands = commands_of("stats");
    assert!(
        commands.iter().any(|name| name == "summary"),
        "{commands:?}"
    );
    commands.retain(|name| name != "summary");
    commands.sort();
    listed.sort();
    assert_eq!(listed, commands);
    let served = pages::printed(&["schema", "openapi"], &env);
    let served: Value = serde_json::from_str(&served).unwrap();
    let paths = served["paths"].as_object().unwrap().keys();
    let mut routes: Vec<&str> = paths.filter_map(|p| p.strip_prefix("/v1/stats/")).collect();
    routes.retain(|route| *route != "summary");
    let mut asked: Vec<&str> = listed.iter().map(String::as_str).collect();
    asked.retain(|question| *question != "relay");
    asked.push("relays/{relay}");
    routes.sort_unstable();
    asked.sort_unstable();
    assert_eq!(routes, asked);

    let web = concat!(env!("CARGO_MANIFEST_DIR"), "/../../docs/spec/web.md");
    let web = std::fs::read_to_string(web).unwrap();
    let (_, table) = web.split_once("| Theme | Token | Questions |").unwrap();
    let (table, _) = table.split_once("\n\n").unwrap();
    let theme_of = |question: &str| {
        let route = match question {
            "relay" => return "relays".to_owned(),
            question => format!("`/stats/{question}`"),
        };
        let row = table.lines().find(|row| row.contains(&route)).unwrap();
        row.split('`').nth(1).unwrap().to_owned()
    };
    for item in items {
        let question = word(item);
        assert_eq!(item["theme"], theme_of(&question), "{question}");
        let with_flags = QUESTIONS
            .iter()
            .find(|q| q.split(' ').next() == Some(&question));
        let (_, of_question) = cite(with_flags.unwrap(), &env);
        assert_eq!(item["meaning"], of_question["meaning"], "{question}");
        assert_eq!(
            item["complete_to"], of_question["complete_to"],
            "{question}"
        );
    }
    let events = items.iter().find(|item| word(item) == "events").unwrap();
    assert_eq!(events["now"]["value"], 3, "{events}");
    assert_eq!(events["now"]["change"], Value::Null, "{events}");
    let authors = items.iter().find(|item| word(item) == "authors").unwrap();
    assert_eq!(authors["now"], Value::Null, "{authors}");

    // with every kind at `skip` collect does not run
    let (empty, census) = pages::installed(2, record::now_ms()).await;
    record::closed(&empty, record::now_ms().unsigned_abs() / 86_400_000).await;
    let file = census.iter().find(|(name, _)| *name == "BIGBROTR_CONFIG");
    let file = &file.unwrap().1;
    let of_collect = std::fs::read_to_string(file).unwrap();
    let of_census = of_collect.replacen("[collect]\n", "[collect]\ndefault = \"skip\"\n", 1);
    std::fs::write(
        file,
        format!("{of_census}[collect.kinds]\nencrypted = \"skip\"\n"),
    )
    .unwrap();
    let doc = index(&census);
    let items = doc["items"].as_array().unwrap();
    assert_eq!(items.len(), listed.len());
    for item in items {
        assert_eq!(item["available"], false, "{item}");
        assert_eq!(item["now"], Value::Null, "{item}");
        assert_eq!(doc["missing"][word(item)], "not_collected", "{doc}");
    }
}

// Property: the name of the install folder is in no document of a read command: an installation with no name says so.
// Source of truth: docs/spec/api.md#cut ("The cut names its source") and docs/spec/config.md#identity.
#[tokio::test]
async fn install_folder_name_stays() {
    const FOLDER: &str = "folder-of-the-attic";
    let (_db, mut env, e) = installed().await;
    env.push(("BIGBROTR_INSTANCE", FOLDER.to_owned()));
    let mut commands: Vec<Vec<&str>> = QUESTIONS.iter().map(|question| args(question)).collect();
    commands.extend([
        vec!["author", &e.pubkey],
        vec!["coverage"],
        vec!["coverage", "--by", "month"],
        vec!["query", "--kinds", "1"],
        vec!["query", "--kinds", "1", "--count"],
        vec!["event", &e.id],
        vec!["relay", "list"],
        vec!["relay", "show", "wss://r001.example"],
    ]);
    for command in commands {
        let shown = pages::printed(&[&command[..], &["--json"]].concat(), &env);
        assert!(shown.contains("\"format\""), "{command:?}: {shown}");
        assert!(!shown.contains(FOLDER), "{command:?}: {shown}");
    }
}

// Property: a request that is too broad exits 2 with a problem that says what to change, and gives no part of the answer;
// what it says to change answers. That a refusal by the estimate reads no row is a test of the core (`plan`). Source of
// truth: docs/spec/cli.md#author-coverage-query, and the 5,001 days with one event that are written here.
#[tokio::test]
async fn query_too_broad_exit() {
    let db = record::database().await;
    let file = config(&db, "broad", &["wss://listed.example.net"], None);
    let env = env(&db, &file).await;
    let days = "INSERT INTO by_time (kind, created_at, id8, pk4) SELECT 1, 1300000000 + number * 86400, \
                substring(SHA256(toString(number)), 1, 8), 'auth' FROM numbers(5001) \
                SETTINGS max_partitions_per_insert_block = 0";
    record::ch(&db, days).await;
    let count = ["query", "--kinds", "1", "--count", "--by"];
    let out = bigbrotr(&[&count[..], &["day", "--json"]].concat(), &env, "");
    assert_eq!(out.status.code(), Some(2), "{}", text(&out.stderr));
    assert_eq!(problem(&out), "/docs/problems#query-too-broad");
    let doc: Value = serde_json::from_slice(&out.stdout).unwrap();
    assert!(doc["fix"].to_string().contains("by=month"), "{doc}");
    let out = bigbrotr(&[&count[..], &["day"]].concat(), &env, "");
    assert_eq!(
        (out.status.code(), text(&out.stdout).as_str()),
        (Some(2), "")
    );
    let months = pages::printed(&[&count[..], &["month"]].concat(), &env);
    let events: u32 = months
        .lines()
        .map(|l| l.split('\t').nth(1).unwrap().parse::<u32>().unwrap())
        .sum();
    assert_eq!(events, 5_001, "{months}");
}
