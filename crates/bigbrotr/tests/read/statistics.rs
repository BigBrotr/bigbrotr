//! `author`, `coverage` and `stats` of the binary on real engines (docs/spec/cli.md#author-coverage-query, #stats).

use std::io::Read;
use std::process::{Command, Stdio};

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
const QUESTIONS: [&str; 21] = [
    "events --period day --since 2026-11-28 --until 2026-11-30 --kinds 1",
    "events --period month --month 2026-11 --by nip --sort events",
    "events --period month --month 2026-11 --compare previous",
    "author-volume --month 2026-11 --by family",
    "cited",
    "delay --month 2026-11 --kinds 1",
    "replication --month 2026-11 --kinds 1",
    "authors --period month --since 2026-10 --until 2026-11",
    "deletions --month 2026-11",
    "overlap --month 2026-11",
    "relay wss://r001.example --since 2026-10 --until 2026-11",
    "summary --name events_total,events_month",
    "arrival-spread --month 2026-11 --kinds 1",
    "spot-checks --month 2026-11 --min-answers 10",
    "deletion-compliance --month 2026-11 --kinds 1",
    "no-holder-left --month 2026-11 --kinds 1",
    "selective-absence --month 2026-11 --author-share 0.8",
    "relay-reach --days 7 --min-checks 2 --network clearnet",
    "relay-census --since 2026-11-28 --until 2026-11-28 --by software --scope known",
    "one-group --month 2026-11 --by country",
    "zaps --month 2026-11 --target-type p",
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
        format!(
            "INSERT INTO author_volume_month VALUES ('2026-11-01', 'all', 0, '', 0, 1, 3, 1, [3], {day}), \
             ('2026-11-01', 'all', 0, '', 2, 1, 3, 1, [], {day}), \
             ('2026-11-01', 'family', 0, 'note', 0, 1, 2, 0, [2], {day}), \
             ('2026-11-01', 'family', 0, 'note', 2, 1, 2, 0, [], {day})"
        ),
        format!("INSERT INTO id_checks VALUES (1, 202611, 'announced', {day}, 8, 2, 1)"),
        format!("INSERT INTO deletion_compliance VALUES (202611, 1, 1, 5, 0, 1, 2, {day})"),
        format!("INSERT INTO no_holder_left VALUES (202611, 1, 9, 3, 1, 2, {day})"),
        format!("INSERT INTO selective_absence VALUES (202611, 1, 1, 100, 5, 0, 90, {day})"),
        format!(
            "INSERT INTO selective_absence_author VALUES (202611, 1, {key}, 1, 20, 5, 17, 0, 20, {day})"
        ),
        format!("INSERT INTO relay_reach VALUES (1, {day}, 86000, 400, 0, 0, 2, [80, 90], [120])"),
        format!(
            "INSERT INTO relay_census_day VALUES ({day}, 'known', 'software', 'strfry', 1, 2, 1, 0)"
        ),
        format!(
            "INSERT INTO holder_month VALUES ('2026-11-01', 'cover', '1', 1, 3, 2, 3, {day}), \
             ('2026-11-01', 'no_other_country', 'DE', 0, 2, 1, 2, {day})"
        ),
        format!(
            "INSERT INTO zap_month VALUES (202611, 'p', {key}, {day}, 2, 24500, [3500, 21000], 1, 0, 0, 0, 0, 0, 0)"
        ),
        format!("INSERT INTO zap_signer_month VALUES (202611, {key}, {day}, 2, 1, 0, 0, 0, 0, 0)"),
    ] {
        record::ch(&db, &sql).await;
    }
    let spread = format!("SELECT toDate({day} - 8), toDate('2026-11-01'), 1, 2, 16, 9");
    db.counted("arrival_spread", day, &spread).await;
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

// Property: with `--cite` each answer prints its `cite` field unchanged, on a terminal over some lines and in a pipe as
// the last line of stderr with the rows alone on stdout; the command that it ends with gives the same text again. It starts with the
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
        if let Some(cut) = doc.get("cut") {
            assert_eq!(cut["source"]["npub"], NPUB, "{question}");
        }

        let cited = [args(question), vec!["--cite"]].concat();
        let piped = bigbrotr(&cited, &both, "");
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
        let shown = on_terminal(&cited);
        let (_, lines) = shown.split_once("\ncite\n").unwrap();
        let lines: Vec<&str> = lines.lines().collect();
        assert_eq!(lines.join(" "), cite, "{shown}");
        // No value of these questions holds a space.
        let command = cite.rsplit(" · ").next().unwrap();
        let again: Vec<&str> = command
            .strip_prefix("bigbrotr ")
            .unwrap()
            .split(' ')
            .chain(["--cite"])
            .collect();
        assert_eq!(but_all(&on_terminal(&again)), but_all(&shown), "{command}");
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

/// `shown` without the command for more periods, which has the insert day of its own answer.
fn but_all(shown: &str) -> String {
    let (before, after) = shown.split_once("\ncite\n").unwrap();
    let before = before.split("\nall  ").next().unwrap();
    format!("{before}\ncite\n{after}")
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

// Property (`read::analytics_as_of_exit`): `--as-of` on a question that keeps only its last state exits 2, says in words
// that the number is not kept per insert day and where the recipe is, and gives a problem document with `--json`; on one
// that keeps its insert days the last of them gives the same rows as no cut at all. Source of truth: docs/spec/cli.md#stats
// (`cut-not-kept`), docs/spec/api.md#cut ("Where it is not") and the rows written here.
#[tokio::test]
async fn analytics_as_of_exit() {
    let (_db, env, e) = installed().await;
    let last = record::date(i64::try_from(e.ins()).unwrap() * 86_400_000);
    for question in [
        "deletion-compliance",
        "no-holder-left",
        "selective-absence",
        "relay-reach",
        "relay-census",
        "one-group",
    ] {
        let ask = ["stats", question, "--as-of", &last];
        let out = bigbrotr(&ask, &env, "");
        let said = text(&out.stderr);
        assert_eq!(out.status.code(), Some(2), "{question}: {said}");
        assert_eq!(text(&out.stdout), "", "{question}");
        assert!(
            said.contains("not kept per insert day"),
            "{question}: {said}"
        );
        assert!(said.contains("/docs/methods#"), "{question}: {said}");
        let out = bigbrotr(&[&ask[..], &["--json"]].concat(), &env, "");
        assert_eq!(out.status.code(), Some(2), "{question}");
        assert_eq!(problem(&out), "/docs/problems#cut-not-kept", "{question}");
        let doc: Value = serde_json::from_slice(&out.stdout).unwrap();
        assert_eq!(doc["format"], "bigbrotr.problem/1", "{question}");
    }
    for question in ["arrival-spread", "spot-checks", "zaps"] {
        let plain = pages::printed(&["stats", question], &env);
        let cut = pages::printed(&["stats", question, "--as-of", &last], &env);
        assert_eq!(cut, plain, "{question}");
        assert!(plain.starts_with("2026-11\t"), "{question}: {plain}");
    }
}

// Property: the notes of a walk in a pipe are on stderr also when it does not come to its end: a reader that closes the
// pipe ends it with exit 0, and a page that fails, here for a month that was counted again, comes after the rows of the
// pages before it, whole, with its problem. Source of truth: docs/spec/cli.md#output, and the 4,000 rows written here,
// more than a pipe holds.
#[tokio::test]
async fn notes_of_a_walk_that_ends_early() {
    let (db, env, e) = installed().await;
    let day = e.ins();
    let kinds = format!(
        "INSERT INTO no_holder_left SELECT 202611, number, 9, 3, 1, 2, {day} FROM numbers(10000, 4000)"
    );
    record::ch(&db, &kinds).await;
    let walk = || {
        let mut child = Command::new(env!("CARGO_BIN_EXE_bigbrotr"))
            .args(["stats", "no-holder-left", "--all", "--limit", "50"])
            .envs(env.iter().map(|(k, v)| (*k, v)))
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .unwrap();
        // the first page is there, and the last one finds the pipe full
        let mut stdout = child.stdout.take().unwrap();
        let mut first = [0];
        stdout.read_exact(&mut first).unwrap();
        (child, stdout)
    };
    let notes = |said: &str| said.contains("complete\t") && said.contains("period\t");

    let (child, stdout) = walk();
    drop(stdout);
    let out = child.wait_with_output().unwrap();
    let said = text(&out.stderr);
    assert_eq!(out.status.code(), Some(0), "{said}");
    assert!(notes(&said), "{said}");

    let (child, mut stdout) = walk();
    let again = format!(
        "INSERT INTO no_holder_left VALUES (202611, 2, 9, 3, 1, 2, {})",
        day + 1
    );
    record::ch(&db, &again).await;
    let mut rows = String::new();
    stdout.read_to_string(&mut rows).unwrap();
    let out = child.wait_with_output().unwrap();
    let said = text(&out.stderr);
    assert_eq!(out.status.code(), Some(2), "{said}");
    assert!(notes(&said) && said.contains("cursor"), "{said}");
    let n = rows.lines().count();
    assert!(
        rows.ends_with('\n') && n.is_multiple_of(50) && n < 4_000,
        "{n}"
    );
}

// Property (`read::analytics_flags_exit`): a flag of another question exits 2 on its name with no engine known, so no
// query starts. Source of truth: the flags of each question, docs/spec/cli.md#stats.
#[test]
fn analytics_flags_exit() {
    for (question, flag, value) in [
        ("selective-absence", "--min-answers", "20"),
        ("spot-checks", "--author-share", "0.8"),
        ("arrival-spread", "--relay", "wss://r001.example"),
        ("deletion-compliance", "--sort", "relay"),
        ("no-holder-left", "--relay", "wss://r001.example"),
        ("relay-reach", "--month", "2026-11"),
        ("relay-reach", "--days", "367"),
        ("relay-census", "--by", "country_code"),
        ("relay-census", "--scope", "all"),
        ("one-group", "--by", "software_version"),
        ("one-group", "--relay", "wss://r001.example"),
        ("zaps", "--kinds", "9735"),
        ("zaps", "--target-type", "r"),
        ("selective-absence", "--relay-share", "1.5"),
    ] {
        let out = bigbrotr(&["stats", question, flag, value, "--json"], &Env::new(), "");
        assert_eq!(out.status.code(), Some(2), "{question} {flag}");
        assert_eq!(problem(&out), "/docs/problems#usage", "{question} {flag}");
        assert!(text(&out.stderr).contains(flag), "{question} {flag}");
    }
}

// Property: `--compare` on a command that has no number for a change exits 2 as a filter that is not valid, by its name; a
// word that is no other period is a wrong usage. Both end before any query starts. Source of truth: the box of `compare`
// in docs/spec/api.md#res-stats, "As a file, and against another period", and the table of #res-stats-index.
#[test]
fn compare_needs_a_number() {
    let run = |command: &str, word: &str| {
        let args = [&args(command)[..], &["--compare", word, "--json"]].concat();
        let out = bigbrotr(&args, &Env::new(), "");
        assert_eq!(out.status.code(), Some(2), "{command}");
        out
    };
    for command in [
        "overlap",
        "relay wss://r001.example",
        "delay",
        "cited",
        "summary",
    ] {
        let out = run(command, "previous");
        assert_eq!(problem(&out), "/docs/problems#invalid-filter", "{command}");
        let doc: Value = serde_json::from_slice(&out.stdout).unwrap();
        assert_eq!(doc["errors"][0]["field"], "compare", "{command}");
        let with = "events, authors, author-volume, replication, deletions have one";
        assert!(super::text(&out.stderr).contains(with), "{command}");
    }
    assert_eq!(problem(&run("events", "century")), "/docs/problems#usage");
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
// sentence of its own document and a group of the page; the number now is that of the log, `null` with its word where
// there is none. An installation where collect has nothing to read has each question that counts events as not
// collected, and the reach as not measured while no census runs. Source of truth: the help of `bigbrotr stats`, the
// routes of the OpenAPI document, the documents of the questions, the table of docs/spec/web.md#stats-index, the row of
// the log written here.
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
    let (_, table) = web.split_once("| Group | Token | Questions |").unwrap();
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
        // An answer says no meaning of its own: the question is its title.
        let is_answer = of_question["format"] == "bigbrotr.answer/1";
        assert!(
            is_answer || item["meaning"] == of_question["meaning"],
            "{question}"
        );
        let day = if is_answer { "as_of" } else { "complete_to" };
        assert_eq!(item["complete_to"], of_question[day], "{question}");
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
        // no census was started here either
        let of_census = ["relay-reach", "relay-census"].contains(&&*word(item));
        let why = if of_census {
            "not_measured"
        } else {
            "not_collected"
        };
        assert_eq!(doc["missing"][word(item)], why, "{doc}");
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
