//! One question has one answer by each door: the command, the API, SQL and the page (docs/spec/api.md#documents); and each
//! link that a page or a document prints leads on.

use std::collections::{BTreeMap, BTreeSet};

use serde_json::Value;

use super::common::role::wait_until;
use super::conformance::{parsed, world};
use super::record::{self, HOUR};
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
    record::change(db, &deletion, 1, now - HOUR).await;
    record::reading(db, 2, (1, 2), now - 2 * HOUR, Some("auth-required")).await;
    let config = "INSERT INTO config_log (at, provenance, levels, since) VALUES \
                  (fromUnixTimestamp64Milli(1), 'all', '{\"default\":\"full\"}', 0)";
    record::ch(db, config).await;
    let health = "INSERT INTO relay_state_log (relay_url_id, at, from_state, to_state, health) VALUES \
                  (1, now64(3), 'active', 'active', 'up'), (2, now64(3), 'active', 'active', 'down'), \
                  (3, now64(3), 'active', 'active', 'up')";
    record::ch(db, health).await;
    let batch = "INSERT INTO batch (epoch, writer, w, insert_day, rows, chain_ms) VALUES (1, 'live', now(), 0, 6, 0)";
    db.postgres().execute(batch, &[]).await.unwrap();
    // on a loaded host the test outlives the sign of life of the census, and then no health is known
    let census = "UPDATE role_status SET at = now() + interval '10 minutes' WHERE role = 'census'";
    db.postgres().execute(census, &[]).await.unwrap();
    let seen: Vec<i64> = db
        .clickhouse()
        .query(&format!(
            "SELECT toUnixTimestamp64Milli(min(noticed_at)) FROM copy_changes WHERE id = unhex('{event}')"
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
    let page = |says: &str| Some((format!("/event/{event}"), says.to_owned()));
    vec![
        of(
            "how many events did this key write",
            "5",
            &format!("query --authors {author} --count"),
            format!("/v1/events/count?authors={author}"),
            At::Value("/count"),
            format!("SELECT count() FROM bb.events WHERE pubkey = '{author}'"),
            None,
        ),
        of(
            "how many of them are notes",
            "3",
            &format!("query --authors {author} --count --by kind"),
            format!("/v1/events/count?authors={author}&by=kind"),
            At::Value("/items/0/count"),
            format!("SELECT count() FROM bb.events WHERE pubkey = '{author}' AND kind = 1"),
            None,
        ),
        of(
            "which is its newest note",
            event,
            &format!("query --authors {author} --kinds 1 --limit 1"),
            format!("/v1/events?authors={author}&kinds=1&limit=1"),
            At::Value("/items/0/event/id"),
            format!(
                "SELECT id FROM bb.events WHERE pubkey = '{author}' AND kind = 1 ORDER BY created_at DESC LIMIT 1"
            ),
            None,
        ),
        of(
            "which relays had this event",
            &format!("{quiet} wss://relay.example.com"),
            &format!("event {event} --relays --presence served,announced"),
            format!("/v1/events/{event}/relays?presence=served,announced"),
            At::Items("relay"),
            format!(
                "SELECT arrayStringConcat(arraySort(groupUniqArray(relay)), ' ') FROM bb.copy_changes_of(id = '{event}')"
            ),
            page("quiet.example.com"),
        ),
        of(
            "how many relays still give it",
            "2",
            &format!("event {event}"),
            format!("/v1/events/{event}"),
            At::Value("/presence/served"),
            format!(
                "SELECT countIf(state = 'found') FROM bb.copies_at(id = '{event}', at = now64(3))"
            ),
            page("Found on 2"),
        ),
        of(
            "when did it arrive here first",
            &a.first_seen.to_string(),
            &format!("event {event} --relays --presence served --limit 1"),
            format!("/v1/events/{event}/relays?presence=served&limit=1"),
            At::Value("/items/0/sightings/0/first_seen_ms"),
            format!(
                "SELECT toUnixTimestamp64Milli(min(noticed_at)) FROM bb.copy_changes_of(id = '{event}')"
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
                "SELECT id FROM bb.events WHERE kind = 5 AND pubkey = '{author}' \
                 AND arrayExists(t -> t[1] = 'e' AND t[2] = '{event}', tags)"
            ),
            None,
        ),
        of(
            "does this relay answer",
            "up",
            "relay show relay.example.com",
            "/v1/relays/wss/relay.example.com".to_owned(),
            At::Value("/health"),
            "SELECT health FROM bb.relay_urls WHERE url = 'wss://relay.example.com'".to_owned(),
            None,
        ),
        of(
            "how often did this relay ask for a login",
            "1",
            "relay show quiet.example.com",
            "/v1/relays/wss/quiet.example.com".to_owned(),
            At::Value("/refused/by/login"),
            format!(
                "SELECT count() FROM bb.readings WHERE url = '{quiet}' AND outcome = 'refused'"
            ),
            None,
        ),
        of(
            "how many relays are up",
            "2",
            "relay list --count-by health --scope known",
            "/v1/relays/count?by=health&scope=known".to_owned(),
            At::Item("value", "up", "relays"),
            "SELECT count() FROM bb.relay_urls WHERE health = 'up'".to_owned(),
            None,
        ),
        of(
            "how many relays did this installation read for that number",
            "0",
            &format!("query --authors {author} --count"),
            format!("/v1/events/count?authors={author}"),
            At::Value("/coverage/relays_covered"),
            String::new(),
            None,
        ),
    ]
}

/// Property: eleven questions of a person have one answer, the same number and the same word, by the command, the API, SQL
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
    assert_eq!(questions.len(), 11);
    for rows in ["once", "twice"] {
        if rows == "twice" {
            for table in [
                "checks",
                "rounds",
                "relay_state_log",
                "copy_changes",
                "readings",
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
                let (status, _, body) = page(addr, path, &[&bearer]);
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

/// Property: each link of the first document of the API and of the pages of an event has an answer. Source of truth: the
/// links themselves, over one record.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn every_printed_link_answers() {
    let db = record::database().await;
    let a = asked(&db).await;
    let (role, addr, _) = serving(&a.env).await;
    wait_until("serve has its row", &role, || async {
        super::status_row(&db).await.is_some()
    })
    .await;
    let bearer = format!("Authorization: Bearer {}", ops());
    let mut links = BTreeMap::new();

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
    for path in ["", "/relays"].map(|of| format!("/event/{}{of}", a.event)) {
        let (status, _, body) = page(addr, &path, &[&bearer]);
        assert_eq!(status, 200, "{path}: {}", words_of(&body));
        for link in between(&body, "href=\"", "\"") {
            let link = unescaped(link);
            let link = link.split('#').next().unwrap();
            if link.starts_with('/') && !link.starts_with("//") {
                links.entry(link.to_owned()).or_insert(path.clone());
            }
        }
    }
    assert!(links.len() > 20, "{links:?}");
    let mut wrong = Vec::new();
    for (link, from) in &links {
        let (status, _, body) = page(addr, link, &[&bearer]);
        if status >= 400 {
            let start: String = words_of(&body).chars().take(200).collect();
            wrong.push(format!("{from} links {link}: {status} {start}"));
        }
    }
    assert!(wrong.is_empty(), "{}", wrong.join("\n"));
}
