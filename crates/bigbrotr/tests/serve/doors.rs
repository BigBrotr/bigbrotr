//! One question has one answer by each door: the command, the API, SQL and the page (docs/spec/api.md#documents). What a
//! page or a document prints to go on with is run here.

use std::collections::{BTreeMap, BTreeSet};

use serde_json::Value;

use super::common::role::wait_until;
use super::conformance::{parsed, world};
use super::record::{self, DAY, HOUR, MIN};
use super::{Folder, installed, ops, page, serving};

/// Where a document has the answer: a pointer, or what a list of them holds.
#[derive(Clone, Copy)]
enum At {
    Value(&'static str),
    /// The values of `key` in the items, each once, in order.
    Items(&'static str),
    /// `key` of the item whose `name` is `value`.
    Item(&'static str, &'static str, &'static str),
}

/// A question that a person asks, the answer by hand, and the way to it by each door.
struct Question {
    asks: &'static str,
    want: String,
    /// The words of the command, without `--json`; the document of the route has the answer at the same place.
    cli: Vec<String>,
    api: String,
    at: At,
    sql: String,
    /// The path of a page and the words that say it there; `None`: no page has this answer yet.
    page: Option<(String, String)>,
}

impl Asked {
    /// `bigbrotr sql` with this statement: the views of `bb` have the prefix `bb_` in a test database.
    fn sql(&self, sql: &str, env: &[(&str, &str)]) -> (Option<i32>, String, String) {
        self.folder.run(&["sql", &sql.replace("bb.", "bb_")], env)
    }
}

/// A value as a person reads it: a word without its quotes.
fn text(value: &Value) -> String {
    value
        .as_str()
        .map_or_else(|| value.to_string(), str::to_owned)
}

fn answer(doc: &Value, at: At) -> String {
    let items = || doc["items"].as_array().unwrap_or_else(|| panic!("{doc}"));
    match at {
        At::Value(pointer) => text(doc.pointer(pointer).unwrap_or_else(|| panic!("{doc}"))),
        At::Items(key) => {
            let each: BTreeSet<String> = items().iter().map(|i| text(&i[key])).collect();
            each.into_iter().collect::<Vec<_>>().join(" ")
        }
        At::Item(name, value, key) => {
            let item = items().iter().find(|i| text(&i[name]) == value);
            item.map_or_else(|| format!("nothing: {doc}"), |i| text(&i[key]))
        }
    }
}

/// The characters that a page writes as entities.
fn unescaped(html: &str) -> String {
    let (mut out, mut rest) = (String::new(), html);
    while let Some(at) = rest.find('&') {
        let end = rest[at..].find(';').map_or(rest.len(), |n| at + n + 1);
        out.push_str(&rest[..at]);
        let code = rest[at..end].trim_start_matches("&#").trim_end_matches(';');
        match (&rest[at..end], code.parse().ok().and_then(char::from_u32)) {
            (_, Some(c)) => out.push(c),
            ("&amp;", _) => out.push('&'),
            ("&lt;", _) => out.push('<'),
            ("&gt;", _) => out.push('>'),
            ("&quot;", _) => out.push('"'),
            ("&nbsp;", _) => out.push(' '),
            (other, _) => out.push_str(other),
        }
        rest = &rest[end..];
    }
    out + rest
}

/// The words of a page as a person reads them.
pub(super) fn words_of(html: &str) -> String {
    let mut out = String::new();
    for part in html.split('<') {
        out.push_str(part.split_once('>').map_or(part, |(_, text)| text));
    }
    unescaped(&out)
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ")
}

/// Every text between `open` and `close`.
fn between<'h>(html: &'h str, open: &str, close: &str) -> Vec<&'h str> {
    html.split(open)
        .skip(1)
        .filter_map(|rest| rest.split_once(close).map(|(text, _)| text))
        .collect()
}

/// The words of the first command of a line as `sh` splits them: a word in quotes is whole, and `&&` begins another
/// command.
fn arguments(line: &str) -> Vec<String> {
    let (mut words, mut word, mut quote) = (Vec::new(), None::<String>, None);
    let mut chars = line.chars();
    while let Some(c) = chars.next() {
        match c {
            c if quote == Some(c) => quote = None,
            '\'' | '"' if quote.is_none() => {
                quote = Some(c);
                word.get_or_insert_default();
            }
            '\\' if quote.is_none() => word.get_or_insert_default().extend(chars.next()),
            c if c.is_whitespace() && quote.is_none() => words.extend(word.take()),
            c => word.get_or_insert_default().push(c),
        }
    }
    words.extend(word);
    let first = words.iter().position(|word| word == "&&");
    words.truncate(first.unwrap_or(words.len()));
    words
}

/// What a test can run of a printed command: a question to the record whole, and of a command of the operator, which
/// changes the installation or needs its engines and its disk, the help of the command that the line names.
fn runnable(args: &[String]) -> Vec<&str> {
    const QUESTIONS: [&str; 7] = [
        "query", "event", "author", "coverage", "stats", "sql", "status",
    ];
    let args: Vec<&str> = args.iter().skip(1).map(String::as_str).collect();
    match args.as_slice() {
        [first, ..] if QUESTIONS.contains(first) => args,
        ["relay", "list" | "show" | "normalize", ..] => args,
        _ => {
            let names = args.into_iter().take_while(|word| !word.starts_with('-'));
            names.chain(["--help"]).collect()
        }
    }
}

/// The record of `world` with what the questions ask beside it: the author asked for the deletion of the first event an
/// hour ago, after the last closed day; and the second relay closed a session with `auth-required`.
struct Asked {
    folder: Folder,
    env: Vec<(&'static str, String)>,
    event: String,
    author: String,
    request: String,
    first_seen: i64,
}

async fn asked(db: &bigbrotr_store::testkit::TempDb) -> Asked {
    let now = record::now_ms();
    let [event, author] = world(db).await;
    let deletion = record::Ev {
        id: record::hex_of(1, 5),
        pubkey: author.clone(),
        kind: 5,
        created_at: u64::try_from((now - HOUR) / 1000).unwrap(),
        tags: vec![vec!["e".into(), event.clone()]],
        content: String::new(),
    };
    record::event(db, &deletion).await;
    record::sighting(db, &deletion, 1, now - HOUR).await;
    let ended = now - 2 * HOUR;
    let session = format!(
        "INSERT INTO sessions (id, relay, access, method, filter, t_from, t_to, started, ended, found, missing, status) \
         VALUES (8, 2, 'anon', 'req', '{{}}', 1, 2, fromUnixTimestamp64Milli({}), fromUnixTimestamp64Milli({ended}), 0, 0, \
         'refused_auth')",
        ended - MIN
    );
    record::ch(db, &session).await;
    let config = "INSERT INTO config_log (at, provenance, levels, since) VALUES \
                  (fromUnixTimestamp64Milli(1), 'all', '{\"default\":\"full\"}', 0)";
    record::ch(db, config).await;
    let health = "INSERT INTO relay_state_log (relay, at, from_state, to_state, health) VALUES \
                  (1, now64(3), 'active', 'active', 'up'), (2, now64(3), 'active', 'active', 'down'), \
                  (3, now64(3), 'active', 'active', 'up')";
    record::ch(db, health).await;
    let batch = "INSERT INTO batch (epoch, writer, w, ins, rows, chain_ms) VALUES (1, 'live', now(), 0, 6, 0)";
    db.postgres().execute(batch, &[]).await.unwrap();
    // on a loaded host the test outlives the sign of life of the census, and then no health is known
    let census = "UPDATE role_status SET at = now() + interval '10 minutes' WHERE role = 'census'";
    db.postgres().execute(census, &[]).await.unwrap();
    let seen: Vec<i64> = db
        .clickhouse()
        .query(&format!(
            "SELECT toUnixTimestamp64Milli(min(first_seen)) FROM sightings WHERE id = unhex('{event}')"
        ))
        .fetch_all()
        .await
        .unwrap();
    let (folder, env) = installed(db, "").await;
    let hosts = ["relay", "quiet", "third"].map(|host| format!("wss://{host}.example.com"));
    folder.list(&hosts.each_ref().map(String::as_str));
    let password = format!("{}\n", db.clickhouse_password());
    folder.write("secrets/ch_reader", &password);
    db.real_user("reader").await;
    Asked {
        folder,
        env,
        event,
        author,
        request: deletion.id,
        first_seen: seen[0],
    }
}

fn questions(a: &Asked) -> Vec<Question> {
    let (event, author) = (&a.event, &a.author);
    let quiet = "wss://quiet.example.com";
    let of = |asks, want: &str, cli: &str, api: String, at, sql: String, page| Question {
        asks,
        want: want.to_owned(),
        cli: arguments(cli),
        api,
        at,
        sql,
        page,
    };
    let page = |path: String, says: String| Some((path, says));
    let yesterday = record::now_ms() / DAY - 1;
    vec![
        of(
            "how many events did this key write",
            "5",
            &format!("query --authors {author} --count"),
            format!("/v1/events/count?authors={author}"),
            At::Value("/count"),
            format!("SELECT count() FROM bb.event WHERE pubkey = '{author}'"),
            page(
                format!("/events?authors={author}"),
                "5 events match, stored here so far".to_owned(),
            ),
        ),
        of(
            "how many of them are notes",
            "3",
            &format!("query --authors {author} --count --by kind"),
            format!("/v1/events/count?authors={author}&by=kind"),
            At::Value("/items/0/count"),
            format!("SELECT count() FROM bb.event WHERE pubkey = '{author}' AND kind = 1"),
            page(
                format!("/events?authors={author}&kinds=1"),
                "3 events match, stored here so far".to_owned(),
            ),
        ),
        of(
            "which is its newest note",
            event,
            &format!("query --authors {author} --kinds 1 --limit 1"),
            format!("/v1/events?authors={author}&kinds=1&limit=1"),
            At::Value("/items/0/event/id"),
            format!(
                "SELECT id FROM bb.event WHERE pubkey = '{author}' AND kind = 1 ORDER BY created_at DESC LIMIT 1"
            ),
            page(
                format!("/events?authors={author}&kinds=1&limit=1"),
                event[..8].to_owned(),
            ),
        ),
        of(
            "which relays had this event",
            &format!("{quiet} wss://relay.example.com"),
            &format!("event {event} --relays --presence served,announced"),
            format!("/v1/events/{event}/relays?presence=served,announced"),
            At::Items("relay"),
            format!(
                "SELECT arrayStringConcat(arraySort(groupUniqArray(relay)), ' ') FROM bb.sightings_of(id = '{event}')"
            ),
            page(format!("/events/{event}"), "quiet.example.com".to_owned()),
        ),
        of(
            "how many relays still give it",
            "2",
            &format!("event {event}"),
            format!("/v1/events/{event}"),
            At::Value("/presence/served"),
            format!(
                "SELECT countIf(presence = 'served') FROM bb.presence_of(id = '{event}', at = toString(now64(3, 'UTC')))"
            ),
            page(format!("/events/{event}"), "2 relays".to_owned()),
        ),
        of(
            "when did it arrive here first",
            &a.first_seen.to_string(),
            &format!("event {event} --relays --presence served --limit 1"),
            format!("/v1/events/{event}/relays?presence=served&limit=1"),
            At::Value("/items/0/sightings/0/first_seen_ms"),
            format!(
                "SELECT toUnixTimestamp64Milli(min(first_seen)) FROM bb.sightings_of(id = '{event}')"
            ),
            None,
        ),
        of(
            "did its author ask for its deletion, and with which request",
            &a.request,
            &format!("event {event}"),
            format!("/v1/events/{event}"),
            At::Value("/deletion_request/id"),
            format!(
                "SELECT id FROM bb.event WHERE kind = 5 AND pubkey = '{author}' \
                 AND arrayExists(t -> t[1] = 'e' AND t[2] = '{event}', tags)"
            ),
            page(
                format!("/events/{event}"),
                "The author asked to delete this event".to_owned(),
            ),
        ),
        of(
            "does this relay answer",
            "up",
            "relay show relay.example.com",
            "/v1/relays/wss/relay.example.com".to_owned(),
            At::Value("/health"),
            "SELECT health FROM bb.relay WHERE url = 'wss://relay.example.com'".to_owned(),
            None,
        ),
        of(
            "how often did this relay ask for a login",
            "1",
            "relay show quiet.example.com",
            "/v1/relays/wss/quiet.example.com".to_owned(),
            At::Value("/refused/by/login"),
            format!(
                "SELECT count() FROM bb.session WHERE url = '{quiet}' AND status = 'refused_auth'"
            ),
            None,
        ),
        of(
            "how many relays are up",
            "2",
            "relay list --count-by health --scope known",
            "/v1/relays/count?by=health&scope=known".to_owned(),
            At::Item("value", "up", "relays"),
            "SELECT count() FROM bb.relay WHERE health = 'up'".to_owned(),
            None,
        ),
        of(
            "how many events of the last closed day are notes",
            "3",
            "stats events --by kind",
            "/v1/stats/events?by=kind".to_owned(),
            At::Item("kind", "1", "events"),
            format!(
                "SELECT sum(events) FROM bb.kind_day WHERE kind = 1 AND day = toDate({yesterday})"
            ),
            None,
        ),
        of(
            "how many relays did this installation read for that number",
            "0",
            &format!("query --authors {author} --count"),
            format!("/v1/events/count?authors={author}"),
            At::Value("/coverage/relays_covered"),
            String::new(),
            page(format!("/events?authors={author}"), "0 of ".to_owned()),
        ),
    ]
}

/// Property: twelve questions of a person have one answer, the same number and the same word, by the command, the API, SQL
/// and the page, also when each row of the tables that can have one twice is there twice. Source of truth: the rows
/// written here, counted by hand; docs/spec/data.md#equal-rows.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn same_answer_by_each_door() {
    let db = record::database().await;
    let a = asked(&db).await;
    let (_role, addr, _) = serving(&a.env).await;
    let env: Vec<(&str, &str)> = a.env.iter().map(|(k, v)| (*k, v.as_str())).collect();
    let bearer = format!("Authorization: Bearer {}", ops());
    let mut wrong = Vec::new();
    let questions = questions(&a);
    assert_eq!(questions.len(), 12);
    for rows in ["once", "twice"] {
        if rows == "twice" {
            for table in [
                "checks",
                "rounds",
                "relay_state_log",
                "retention",
                "sessions",
                "transitions",
                "samples",
            ] {
                record::ch(&db, &format!("INSERT INTO {table} SELECT * FROM {table}")).await;
            }
        }
        for q in &questions {
            let mut found = BTreeMap::new();
            let args: Vec<&str> = q.cli.iter().map(String::as_str).chain(["--json"]).collect();
            let (exit, out, err) = a.folder.run(&args, &env);
            assert_eq!(exit, Some(0), "{}: {out}{err}", q.asks);
            found.insert("cli", answer(&parsed(&out), q.at));
            let (status, _, body) = page(addr, &q.api, &[&bearer]);
            assert_eq!(status, 200, "{}: {body}", q.asks);
            found.insert("api", answer(&parsed(&body), q.at));
            if !q.sql.is_empty() {
                let (exit, out, err) = a.sql(&q.sql, &env);
                assert_eq!(exit, Some(0), "{}: {out}{err}", q.asks);
                // a pipe has a JSON object for each row
                let row = parsed(&out);
                let value = row.as_object().unwrap().values().next().unwrap();
                found.insert("sql", text(value));
            }
            for (door, got) in found {
                if got != q.want {
                    wrong.push(format!(
                        "{}, rows {rows}: {door} says {got}, not {}",
                        q.asks, q.want
                    ));
                }
            }
            if let Some((path, says)) = &q.page {
                let (status, _, body) = page(addr, path, &[&bearer, "Accept: text/html"]);
                let words = words_of(&body);
                if status != 200 || !words.contains(says) {
                    wrong.push(format!(
                        "{}, rows {rows}: {path} ({status}) lacks {says}: {words}",
                        q.asks
                    ));
                }
            }
        }
    }
    assert!(wrong.is_empty(), "{}", wrong.join("\n"));
}

/// Property: what a page or the first document of the API prints to go on with runs: each link has an answer, each SQL
/// line gives rows or none, and each command ends with 0 (`runnable`). Source of truth: the parts themselves, over one
/// record.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn every_printed_line_runs() {
    let db = record::database().await;
    let a = asked(&db).await;
    let (role, addr, _) = serving(&a.env).await;
    wait_until("serve has its row", &role, || async {
        super::status_row(&db).await.is_some()
    })
    .await;
    let env: Vec<(&str, &str)> = a.env.iter().map(|(k, v)| (*k, v.as_str())).collect();
    let bearer = format!("Authorization: Bearer {}", ops());
    let mut links = BTreeMap::new();
    let mut commands = BTreeSet::new();
    let mut statements = BTreeSet::new();
    let mut wrong = Vec::new();

    let (_, _, index) = page(addr, "/v1", &[&bearer]);
    let of_index = parsed(&index)["links"].as_object().unwrap().clone();
    assert!(of_index.len() > 5, "{index}");
    for (name, link) in &of_index {
        let link = link.as_str().unwrap();
        // a template names its variable: `/v1/events/{id}`
        if !link.contains('{') {
            links.insert(link.to_owned(), format!("/v1 {name}"));
        }
    }
    for path in [
        "/".to_owned(),
        "/about".to_owned(),
        "/coverage".to_owned(),
        "/events".to_owned(),
        "/events?kinds=1".to_owned(),
        "/events?%23t=nostr".to_owned(),
        format!("/events/{}", a.event),
        format!("/events/{}?presence=absent", a.event),
        format!("/authors/{}", a.author),
        "/map".to_owned(),
        "/status".to_owned(),
        "/config".to_owned(),
        "/docs".to_owned(),
        "/docs/problems".to_owned(),
        "/docs/methods".to_owned(),
    ] {
        let (mut status, head, mut body) = page(addr, &path, &[&bearer, "Accept: text/html"]);
        if status == 308 {
            let to = head.lines().find_map(|l| l.strip_prefix("location: "));
            (status, _, body) = page(addr, to.unwrap(), &[&bearer, "Accept: text/html"]);
        }
        assert_eq!(status, 200, "{path}: {}", words_of(&body));
        for link in between(&body, "href=\"", "\"") {
            let link = unescaped(link);
            let link = link.split('#').next().unwrap();
            if link.starts_with('/') && !link.starts_with("//") {
                links.entry(link.to_owned()).or_insert(path.clone());
            }
        }
        // a statement is the one text that a page prints in a `pre` of no class ("Cite, download, query")
        for sql in between(&body, "<pre>", "</pre>") {
            statements.insert(unescaped(sql));
        }
        for (open, close) in [("<code", "</code>"), ("<pre", "</pre>")] {
            for text in between(&body, open, close) {
                let text = unescaped(text.split_once('>').unwrap().1);
                // one with `--watch` ends with its reader alone
                let ends = !text.contains('<') && !text.contains("--watch");
                if text.starts_with("bigbrotr ") && ends {
                    commands.insert(text.trim().to_owned());
                }
            }
        }
    }
    let found = (links.len(), statements.len(), commands.len());
    assert!(found.0 > 20 && found.1 > 3 && found.2 > 5, "{found:?}");

    for (link, from) in &links {
        let (status, _, body) = page(addr, link, &[&bearer, "Accept: text/html"]);
        if status >= 400 {
            let start: String = words_of(&body).chars().take(200).collect();
            wrong.push(format!("{from} links {link}: {status} {start}"));
        }
    }
    for sql in &statements {
        let (exit, _, err) = a.sql(sql, &env);
        if exit != Some(0) {
            wrong.push(format!("{sql}: {err}"));
        }
    }
    for line in &commands {
        let args = arguments(line);
        let (exit, _, err) = match runnable(&args).as_slice() {
            ["sql", statement] => a.sql(statement, &env),
            args => a.folder.run(args, &env),
        };
        if exit != Some(0) {
            wrong.push(format!("{line}: {exit:?} {err}"));
        }
    }
    assert!(wrong.is_empty(), "{}", wrong.join("\n"));
}
