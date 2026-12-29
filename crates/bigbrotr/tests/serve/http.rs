//! What the API gives beside the JSON of a question: the page of a list as a file, the relays of each event of a list, and
//! the comparison of two periods, each against its command (docs/spec/api.md#res-stats, #res-events).

use std::io::{Read as _, Write as _};
use std::net::{SocketAddr, TcpStream};

use bigbrotr_store::testkit::TempDb;
use serde_json::Value;

use super::common::role::{Collect as Role, wait_until};
use super::conformance::{MONTH, blanked, pairs, parsed, settled, world};
use super::{Folder, installed, ops, page, record, serving};

/// The command and the API of one installation over the record of `conformance`.
struct Both {
    folder: Folder,
    env: Vec<(&'static str, String)>,
    addr: SocketAddr,
    event: String,
    author: String,
    _role: Role,
}

/// A read whose time ended while the shared server stalls says nothing of its answer: it is asked again.
fn is_late(said: &str) -> bool {
    said.contains("the time of the request ended")
}

impl Both {
    async fn new(db: &TempDb) -> Both {
        let [event, author] = world(db).await;
        let (folder, env) = installed(db, "").await;
        let (role, addr, _) = serving(&env).await;
        wait_until("serve has its row", &role, || async {
            super::status_row(db).await.is_some()
        })
        .await;
        Both {
            folder,
            env,
            addr,
            event,
            author,
            _role: role,
        }
    }

    /// What the command prints for `args`.
    fn shown(&self, args: &[&str]) -> String {
        let env: Vec<(&str, &str)> = self.env.iter().map(|(k, v)| (*k, v.as_str())).collect();
        for _ in 0..30 {
            let (exit, out, err) = self.folder.run(args, &env);
            if !is_late(&err) {
                assert_eq!(exit, Some(0), "{args:?}: {out}{err}");
                return out;
            }
        }
        panic!("{args:?} never ends in its time");
    }

    /// The status, the head and the body of one GET.
    fn got(&self, path: &str) -> (u16, String, String) {
        let bearer = format!("Authorization: Bearer {}", ops());
        for _ in 0..30 {
            let answer = page(self.addr, path, &[&bearer]);
            if !is_late(&answer.2) {
                return answer;
            }
        }
        panic!("{path} never ends in its time");
    }

    /// The head and the body of the file of `path`.
    fn file(&self, path: &str) -> (String, String) {
        let (status, head, body) = self.got(path);
        assert_eq!(status, 200, "{path}: {body}");
        let kind = line(&head, "content-type");
        assert_eq!(kind.as_deref(), Some("text/csv; charset=utf-8"), "{path}");
        (head, body)
    }

    /// The body of a POST of `body` to `path`.
    fn posted(&self, path: &str, body: &str) -> String {
        let mut stream = TcpStream::connect(self.addr).unwrap();
        let head = format!(
            "POST {path} HTTP/1.1\r\nHost: serve\r\nConnection: close\r\nAuthorization: Bearer {}\r\n\
             Content-Type: application/json\r\nContent-Length: {}\r\n\r\n{body}",
            ops(),
            body.len()
        );
        stream.write_all(head.as_bytes()).unwrap();
        let mut answer = String::new();
        stream.read_to_string(&mut answer).unwrap();
        assert!(answer.starts_with("HTTP/1.1 200"), "{answer}");
        answer.split_once("\r\n\r\n").unwrap().1.to_owned()
    }
}

/// The value of the header `name`.
fn line(head: &str, name: &str) -> Option<String> {
    let lines = head.lines().filter_map(|line| line.split_once(": "));
    let mut of = lines.filter(|(n, _)| n.eq_ignore_ascii_case(name));
    of.next().map(|(_, value)| value.to_owned())
}

/// Property (`http::csv_equals_cli`): for each statistics question that returns items and for the relay list, the body of
/// `format=csv` is what the command prints with `--format csv` for the same filter; a walk by the header `link`, one item
/// a page, gives the rows of `--all` under the same header each time, and its last page has no such header. A file has the
/// name of its installation, its question and its cut. Source of truth: the command, and docs/spec/api.md#res-stats.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn csv_equals_cli() {
    let db = record::database().await;
    let both = Both::new(&db).await;
    let pairs = pairs(&both.event, &both.author, 0, MONTH).into_iter();
    // one relay is no list, and the zaps have no route yet
    let lists = pairs.filter(|pair| match pair.schema.strip_prefix("stats.") {
        Some(question) => !["relay", "zaps"].contains(&question),
        None => pair.schema == "relays",
    });
    let (mut files, mut walked) = (0, Vec::new());
    for pair in lists {
        let mut args: Vec<&str> = pair.args.iter().map(String::as_str).collect();
        if let Some(at) = args.iter().position(|arg| *arg == "--limit") {
            args.drain(at..at + 2);
        }
        args.extend(["--format", "csv"]);
        let path = pair.path.replace("&limit=1", "");
        let path = format!(
            "{path}{}format=csv",
            if path.contains('?') { '&' } else { '?' }
        );
        let (head, body) = both.file(&path);
        assert_eq!(body, both.shown(&args), "{args:?} and {path}");
        assert_eq!(line(&head, "link"), None, "{path}");
        let name = line(&head, "content-disposition").unwrap();
        let question = path.split('?').next().unwrap().rsplit('/').next().unwrap();
        let start = format!("attachment; filename=\"bigbrotr-unnamed-{question}");
        let twin = parsed(&both.got(&pair.path).2);
        // the record of the relay list has no epoch yet, so it says no day
        let day = twin["cut"]["as_of"].as_str();
        assert_eq!(day.is_none(), twin["as_of_ms"] == 0, "{path}");
        assert!(name.starts_with(&start), "{name}");
        let end = name.split_once("-as-of-").map(|(_, end)| end);
        assert_eq!(
            end,
            day.map(|day| format!("{day}.csv\"")).as_deref(),
            "{name}"
        );
        files += 1;

        args.extend(["--limit", "1", "--all"]);
        let whole = both.shown(&args);
        let columns = whole.split_inclusive("\r\n").next().unwrap();
        let (mut rows, mut next) = (String::new(), Some(format!("{path}&limit=1")));
        let mut pages = 0;
        while let Some(path) = next {
            let (head, body) = both.file(&path);
            rows += body
                .strip_prefix(columns)
                .unwrap_or_else(|| panic!("{path}: {body}"));
            next = line(&head, "link").map(|link| {
                let path = link.strip_suffix(">; rel=\"next\"").unwrap();
                path.strip_prefix('<').unwrap().to_owned()
            });
            pages += 1;
            assert!(pages < 100, "{path}: no end");
        }
        assert_eq!(format!("{columns}{rows}"), whole, "{args:?} and {path}");
        if pages > 1 {
            walked.push(question.to_owned());
        }
    }
    assert_eq!(files, 18);
    // the registry and the statistics have a cursor of their own, and the days and the groups of the relays one in the
    // order of their numbers
    for question in ["relays", "relay-census", "one-group"] {
        assert!(
            walked.iter().any(|of| of == question),
            "{question}: {walked:?}"
        );
    }
}

/// Property (`http::with_and_compare`): `with=relays` on the list of the events and the key `with` of the body of a POST
/// give the document of `query --with relays`; `compare` gives that of `stats --compare`, on each question that has a
/// field for it. A page of 101 events with their relays, and a comparison of a question with no such field, are `400
/// invalid-filter`. Source of truth: the command, and docs/spec/api.md#page-bytes and #res-stats.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn with_and_compare() {
    let db = record::database().await;
    let both = Both::new(&db).await;
    // two months for each question that `world` has no row of
    let day = record::now_ms() / 86_400_000 - 1;
    for row in [
        format!(
            "kind_day VALUES ('2026-10-10', 5, {day}, 1, 9, 0), ('2026-11-10', 5, {day}, 2, 18, 0)"
        ),
        format!("replication VALUES (202610, 1, 2, {day}, 3), (202611, 1, 2, {day}, 5)"),
        format!(
            "active_authors VALUES ('month', '2026-10-01', 4, {day}), ('month', '2026-11-01', 6, {day})"
        ),
        format!(
            "author_volume_month VALUES ('2026-10-01', 'all', 0, '', 0, 2, 3, 2, [2, 1], {day}), \
             ('2026-11-01', 'all', 0, '', 0, 2, 5, 2, [3, 2], {day})"
        ),
    ] {
        record::ch(&db, &format!("INSERT INTO {row}")).await;
    }
    let doc = |path: &str| {
        let (status, _, body) = both.got(path);
        assert_eq!(status, 200, "{path}: {body}");
        settled(&body)
    };

    let filter = r#"{"kinds":[1],"until":4102444800}"#;
    let shown = settled(&both.shown(&["query", filter, "--with", "relays", "--json"]));
    assert_eq!(
        doc("/v1/events?kinds=1&until=4102444800&with=relays"),
        shown
    );
    let items = parsed(&shown)["items"].as_array().unwrap().clone();
    let seen_on: Vec<Vec<&str>> = items
        .iter()
        .map(|item| {
            let relays = item["relays"].as_array().unwrap().iter();
            relays.map(|r| r["relay"].as_str().unwrap()).collect()
        })
        .collect();
    let [first, quiet, third] =
        ["relay", "quiet", "third"].map(|name| format!("wss://{name}.example.com"));
    // the newest first; the first event came from two relays at one instant, in the order of their URLs
    let sightings = [vec![&*quiet, &*first], vec![&*first], vec![&*third]];
    assert_eq!(seen_on, sightings, "{shown}");
    let body = r#"{"kinds":[1],"until":4102444800,"with":["relays"]}"#;
    let posted = settled(&both.posted("/v1/events/query", body));
    // a filter in a body has no path
    assert_eq!(blanked(&posted, "links").0, blanked(&shown, "links").0);

    for (question, more) in [
        ("events", "by=all&period=month&since=2026-10&until=2026-11"),
        ("replication", "month=2026-11"),
        ("authors", "period=month&month=2026-11"),
        ("author-volume", "by=all&month=2026-11"),
        ("deletions", "month=2026-11"),
    ] {
        for compare in ["previous", "year"] {
            let flags = more.split('&').filter_map(|pair| pair.split_once('='));
            let flags = flags.flat_map(|(name, value)| [format!("--{name}"), value.to_owned()]);
            let flags: Vec<String> = flags.collect();
            let mut args = vec!["stats", question, "--compare", compare, "--json"];
            args.extend(flags.iter().map(String::as_str));
            let shown = settled(&both.shown(&args));
            let path = format!("/v1/stats/{question}?compare={compare}&{more}");
            assert_eq!(doc(&path), shown, "{path}");
            let shown = parsed(&shown);
            assert_eq!(shown["params"]["compare"], compare, "{path}");
            let of_each = shown["items"].as_array().unwrap().iter();
            assert!(of_each.clone().count() > 0, "{path}: {shown}");
            for item in of_each {
                assert!(item.get("compared").is_some(), "{path}: {item}");
            }
        }
    }

    for path in [
        "/v1/events?kinds=1&with=relays&limit=101",
        "/v1/stats/delay?compare=previous",
        "/v1/stats/events?compare=never",
        "/v1/stats/events?format=xlsx",
        "/v1/events?kinds=1&format=csv",
    ] {
        let (status, _, body) = both.got(path);
        let refusal: Value = parsed(&body);
        assert_eq!(
            (status, &refusal["type"]),
            (400, &"/docs/problems#invalid-filter".into()),
            "{path}: {body}"
        );
    }
}

/// Property (`errors::near_names`): a word in the place of a relay offers the relays whose host has it: on the terminal
/// at most three whole commands, in the API the list that has them, and with no such relay the list of all. A URL with no
/// verb after `relay` names the command that shows it. A parameter with a slip names the one that was meant, of a filter
/// and of a statistic. Source of truth: the registry of `world`, and #2759, rows 11 and 12.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn near_names() {
    let db = record::database().await;
    let both = Both::new(&db).await;
    let env: Vec<(&str, &str)> = both.env.iter().map(|(k, v)| (*k, v.as_str())).collect();
    let refused = |args: &[&str]| {
        let (exit, out, err) = both.folder.run(args, &env);
        assert_eq!(exit, Some(2), "{args:?}: {out}{err}");
        (out, err)
    };
    let show = |name: &str| format!("bigbrotr relay show wss://{name}.example.com");
    for (word, fix) in [
        ("quiet", vec![show("quiet")]),
        ("Example", vec![show("quiet"), show("relay"), show("third")]),
        ("zzz", vec!["bigbrotr relay list --scope known".to_owned()]),
    ] {
        let doc = parsed(&refused(&["relay", "show", word, "--json"]).0);
        let name = word.to_lowercase();
        assert_eq!(doc["title"], format!("no relay has the name {name}"));
        assert_eq!(doc["fix"], serde_json::json!(fix), "{word}");
    }
    let (_, said) = refused(&["relay", "wss://quiet.example.com"]);
    assert!(said.contains(&show("quiet")), "{said}");

    let (status, _, body) = both.got("/v1/relays/quiet");
    let doc = parsed(&body);
    assert_eq!((status, &doc["what"]), (404, &"route".into()), "{body}");
    let way = doc["fix"][0]
        .as_str()
        .unwrap()
        .strip_prefix("GET ")
        .unwrap();
    let list = parsed(&both.got(&format!("{way}&scope=known")).2);
    assert_eq!(
        list["items"][0]["relay"], "wss://quiet.example.com",
        "{list}"
    );
    assert_eq!(list["matching"], 1, "{list}");

    for (path, field, meant) in [
        ("/v1/events?kind=1", "kind", "kinds"),
        ("/v1/events?author=ab", "author", "authors"),
        ("/v1/events?id=ab", "id", "ids"),
        ("/v1/stats/events?kind=1", "kind", "kinds"),
        ("/v1/relays?limits=1", "limits", "limit"),
    ] {
        let (status, _, body) = both.got(path);
        let doc = parsed(&body);
        assert_eq!(
            (status, &doc["errors"][0]["field"]),
            (400, &field.into()),
            "{path}: {body}"
        );
        let reason = doc["errors"][0]["reason"].as_str().unwrap();
        assert!(
            reason.ends_with(&format!("; did you mean {meant}?")),
            "{path}: {reason}"
        );
    }
    let far = parsed(&both.got("/v1/events?color=red").2);
    let reason = far["errors"][0]["reason"].as_str().unwrap();
    assert!(!reason.contains("did you mean"), "{reason}");
}
