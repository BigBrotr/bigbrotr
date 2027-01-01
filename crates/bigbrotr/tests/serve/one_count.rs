//! One count of sightings on every surface (docs/spec/statistics.md#sighting-count).

use std::net::SocketAddr;
use std::time::SystemTime;

use bigbrotr_store::pg::rows::seen;
use bigbrotr_store::testkit::TempDb;
use bigbrotr_store::writer::Lane;
use serde_json::{Value, json};

use super::common;
use super::common::role::{Collect as Role, wait_until};
use super::record::{self, DAY, HOUR, R};
use super::{Folder, closed_port, installed, ops, page, serving, with};

type Env = Vec<(&'static str, String)>;

/// An installation with its command and its serve on one record.
pub(super) struct Surfaces {
    folder: Folder,
    env: Env,
    /// That of `doctor`, which checks the record with the login of the operator.
    admin: Env,
    pub(super) addr: SocketAddr,
    /// It serves until this is dropped.
    _role: Role,
}

impl Surfaces {
    pub(super) async fn new(db: &TempDb) -> Surfaces {
        Surfaces::of(db, "").await
    }

    /// With `serve` in its `[serve]`.
    pub(super) async fn of(db: &TempDb, serve: &str) -> Surfaces {
        let (folder, env) = installed(db, serve).await;
        let (role, addr, _) = serving(&env).await;
        wait_until("serve has its row", &role, || async {
            super::status_row(db).await.is_some()
        })
        .await;
        let admin = common::role::clickhouse_admin_url(db);
        Surfaces {
            folder,
            admin: with(&env, &[("BIGBROTR_CLICKHOUSE_URL", &admin)]),
            env,
            addr,
            _role: role,
        }
    }

    fn with(&self, args: &[&str], env: &Env) -> (Option<i32>, String, String) {
        let env: Vec<(&str, &str)> = env.iter().map(|(k, v)| (*k, v.as_str())).collect();
        self.folder.run(args, &env)
    }

    pub(super) fn run(&self, args: &[&str]) -> (Option<i32>, String, String) {
        let env = match args[0] {
            "doctor" => &self.admin,
            _ => &self.env,
        };
        self.with(args, env)
    }

    fn document(&self, args: &[&str]) -> Value {
        let (exit, out, err) = self.run(&[args, &["--json"]].concat());
        assert_ne!(exit, Some(1), "{args:?}: {out}{err}");
        serde_json::from_str(&out).unwrap_or_else(|e| panic!("{args:?}: {e}: {out}{err}"))
    }

    /// `sightings` of `status` in the environment with `more`.
    fn sightings_with(&self, more: &[(&'static str, &str)]) -> Value {
        let (exit, out, err) = self.with(&["status", "--json"], &with(&self.env, more));
        assert_ne!(exit, Some(2), "{out}{err}");
        let mut doc: Value = serde_json::from_str(&out).unwrap();
        doc["sightings"].take()
    }

    /// The header of a reader with the scope `ops`.
    pub(super) fn bearer(&self) -> String {
        format!("Authorization: Bearer {}", ops())
    }

    pub(super) fn served(&self, path: &str) -> String {
        page(self.addr, path, &[&self.bearer()]).2
    }

    /// What each surface has, all but the time of its read; its text says `says`.
    fn all_have(&self, want: &Value, says: &str) {
        let served: Value = serde_json::from_str(&self.served("/v1/status")).unwrap();
        for (surface, found) in [
            ("status", self.document(&["status"])),
            ("/v1/status", served),
            ("doctor", self.document(&["doctor"])["data"].take()),
        ] {
            let mut found = found["sightings"].clone();
            assert!(found.is_object(), "{surface}: {found}");
            let at = found["so_far_ms"].take();
            let is_first_day = (found["count"].is_number() && found["as_of"].is_null())
                || found["count_at_most"].is_number();
            assert_eq!(at.is_i64(), is_first_day, "{surface}: {found}");
            assert_eq!(&found, want, "{surface}");
        }
        for (surface, text) in [
            ("status", self.run(&["status"]).1),
            ("doctor", self.run(&["doctor"]).1),
            ("/status", words(&self.served("/status"))),
        ] {
            assert!(text.contains(says), "{surface} does not say {says}: {text}");
        }
        // The home has one line for it, of what is there.
        let home = words(&self.served("/"));
        let count = want["count"].as_u64().map(|n| ("", n));
        let most = want["count_at_most"].as_u64().map(|n| ("at most ", n));
        let line = count.or(most).map(|(most, count)| {
            let until = want["as_of"].as_str().map(|day| format!(" up to {day}"));
            let count = bigbrotr_core::doc::thousands(count);
            format!(
                "on relays: {most}{count} sightings{}",
                until.unwrap_or_default()
            )
        });
        match line {
            Some(line) => assert!(home.contains(&line), "/ does not say {line}: {home}"),
            None => assert!(!home.contains("on relays:"), "{home}"),
        }
    }
}

/// The text of a page, with no tag in it.
pub(super) fn words(html: &str) -> String {
    let parts = html.split('<');
    let text = parts.map(|part| part.split_once('>').map_or(part, |(_, text)| text));
    text.collect::<String>().replace("&nbsp;", " ")
}

/// collect has written, so the home has its tile of the stored events.
async fn collected(db: &TempDb) {
    let added = seen::Added {
        events: 3,
        relays: vec![1],
        insert_day: u16::try_from(record::now_ms() / DAY).unwrap(),
        at: SystemTime::now(),
    };
    seen::add(db.postgres(), Lane::Live, &added).await.unwrap();
}

/// The UTC day of `ms`, by PostgreSQL.
async fn day_of(db: &TempDb, ms: i64) -> String {
    let sql = "SELECT to_char(to_timestamp($1::bigint) AT TIME ZONE 'UTC', 'YYYY-MM-DD')";
    let row = db.postgres().query_one(sql, &[&(ms / 1000)]).await;
    row.unwrap().get(0)
}

/// The words of a count that is not there.
fn none(word: &str) -> Value {
    json!({ "count": null, "count_at_most": null, "relays": null, "first_seen_ms": null, "last_seen_ms": null, "span_s": null, "as_of": null,
            "so_far_ms": null, "missing": { "count": word, "relays": word, "first_seen_ms": word, "last_seen_ms": word,
                                            "span_s": word } })
}

/// Property: `status`, `/v1/status`, its page, the home and `doctor` give one number of sightings with
/// one day, and the relays, the first and the last arrival and the span of the same day, whatever rows the table
/// `sightings` has: the numbers here are none of its counts. A later day replaces all of it together. An installation
/// whose provenance was always off says `not_recorded`, never 0; an import has relays and no time. Race: while
/// `relay_span` is a day ahead of the count, the count stands alone with its day. Restricted: with ClickHouse out of
/// reach all of it is `not_read`, the rest of `status` is there and the command ends well. Source of truth: the rows of
/// `seen_day` and `relay_span` written here by hand.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn sightings_are_one_count() {
    let db = record::database().await;
    super::conformance::world(&db).await;
    let ch = async |sql: &str| record::ch(&db, sql).await;
    // The record of the harness has a closed day.
    for table in ["seen_day", "relay_span", "derived_state"] {
        ch(&format!("TRUNCATE TABLE {table}")).await;
    }
    let done = async |table: &str, day: u16| {
        ch(&format!(
            "INSERT INTO derived_state (tbl, done_insert_day, state, updated) VALUES ('{table}', {day}, 'ok', now64(3))"
        ))
        .await;
    };
    collected(&db).await;
    let surfaces = Surfaces::new(&db).await;

    ch("INSERT INTO seen_day VALUES (20501, '2026-02-01', 4, 40, 0)").await;
    done("seen_day", 20_501).await;
    done("relay_span", 20_501).await;
    surfaces.all_have(&none("not_recorded"), "sightings not recorded");

    ch("INSERT INTO seen_day VALUES (20502, '2026-02-01', 1, 10, 100), (20502, '2026-01-01', 1, 10, 31)").await;
    done("seen_day", 20_502).await;
    // Relay 1 has two rows that no merge has joined; an import alone brought relay 3.
    for (relay, first, last) in [
        (1, "'2026-02-17 00:00:01.250'", "'2026-02-17 10:00:00.000'"),
        (1, "'2026-02-18 08:00:00.000'", "'2026-02-18 23:59:59.900'"),
        (2, "'2026-02-17 09:00:00.000'", "'2026-02-17 09:00:00.000'"),
        (3, "NULL", "NULL"),
    ] {
        ch(&format!(
            "INSERT INTO relay_span VALUES ({relay}, 1, 2, {first}, {last})"
        ))
        .await;
    }
    done("relay_span", 20_502).await;
    let whole = |count: u64, as_of: &str| {
        json!({ "count": count, "count_at_most": null, "relays": 3, "first_seen_ms": 1_771_286_401_250_i64, "last_seen_ms": 1_771_459_199_900_i64,
                "span_s": 172_798, "as_of": as_of, "so_far_ms": null, "missing": {} })
    };
    surfaces.all_have(&whole(131, "2026-02-18"), "131 sightings up to 2026-02-18");
    let text = surfaces.run(&["doctor"]).1;
    let line = "data\tfirst_seen\t2026-02-17 00:00:01 UTC\t2026-02-18 23:59:59 UTC\t172798\n";
    assert!(
        text.contains("data\trelays_with_sightings\t3\n") && text.contains(line),
        "{text}"
    );

    done("relay_span", 20_503).await;
    let mut alone = none("not_yet");
    (alone["count"], alone["as_of"]) = (json!(131), json!("2026-02-18"));
    alone["missing"].as_object_mut().unwrap().remove("count");
    surfaces.all_have(&alone, "131 sightings up to 2026-02-18");
    ch("INSERT INTO seen_day VALUES (20503, '2026-02-01', 2, 20, 7)").await;
    done("seen_day", 20_503).await;
    surfaces.all_have(&whole(138, "2026-02-19"), "138 sightings up to 2026-02-19");

    let dead = format!("http://nobody@127.0.0.1:{}", closed_port());
    let dead = with(&surfaces.env, &[("BIGBROTR_CLICKHOUSE_URL", &dead)]);
    let alive = surfaces.document(&["status"]);
    let (exit, out, err) = surfaces.with(&["status", "--json"], &dead);
    assert_eq!(exit, Some(0), "{err}");
    let doc: Value = serde_json::from_str(&out).unwrap();
    assert_eq!(doc["sightings"], none("not_read"));
    for key in ["seen", "disk", "setup"] {
        assert_eq!(doc[key], alive[key], "{key}");
    }
    let text = surfaces.with(&["status"], &dead).1;
    let line = "sightings not read this time";
    assert!(text.contains(line), "{text}");
}

/// Property: before the first closed day each surface gives the number so far, with the time of its
/// read: each event once for each relay, by whatever methods it came, an alias counted as its relay and the pseudo
/// relay of an import not at all; an empty record has 0. With more rows than that read takes, as an installation has
/// after some minutes, no count is there, and each says that it is at most the number of the rows; then no surface starts
/// that read. Restricted: with an import from a dump that names no relay, whose rows are none of a relay, each says
/// `not_yet` there. After the first closed day the number is that of the statistics. Source of truth: the pairs written here by hand, and `system.query_log`.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn first_day_so_far() {
    let db = record::database().await;
    let now = record::now_ms();
    let relays = [
        R::active(1, "wss://relay.example.com", 1, "up"),
        R::active(2, "wss://quiet.example.com", 2, "up"),
        R::active(3, "wss://alias.example.com", 3, "up"),
    ];
    record::registry(&db, &relays, now).await;
    super::conformance::tick(&db).await;
    collected(&db).await;
    let ch = async |sql: &str| record::ch(&db, sql).await;
    let surfaces = Surfaces::new(&db).await;
    let so_far = |count: u64, relays: u64, times: Value| {
        json!({ "count": count, "count_at_most": null, "relays": relays, "first_seen_ms": times[0], "last_seen_ms": times[1], "span_s": times[2],
                "as_of": null, "so_far_ms": null, "missing": {} })
    };
    surfaces.all_have(
        &so_far(0, 0, json!([null, null, null])),
        "0 sightings so far, at ",
    );

    let events: Vec<record::Ev> = (1..=3)
        .map(|n| record::Ev {
            id: record::hex_of(1, n),
            pubkey: record::hex_of(2, 1),
            kind: 1,
            created_at: u64::try_from((now - HOUR) / 1000).unwrap(),
            tags: Vec::new(),
            content: String::new(),
        })
        .collect();
    let first = now - now.rem_euclid(1000) - 60_000;
    for (n, (event, relay, at)) in [(0, 1, 0), (0, 2, 1_500), (1, 1, 2_000), (2, 3, 9_250)]
        .into_iter()
        .enumerate()
    {
        let e = &events[event];
        if n != 1 {
            record::event(&db, e).await;
        }
        record::change(&db, e, relay, first + at).await;
    }
    // Event 0 again on relay 1 by a second method; relay 3 becomes an alias of relay 2, and event 0 is on both.
    ch("INSERT INTO copy_changes (created_at, id, relay_url_id, method, noticed_at, insert_day, kind) \
        SELECT created_at, id, relay_url_id, 'neg', noticed_at + 5, insert_day, kind FROM copy_changes WHERE relay_url_id = 1 LIMIT 1")
    .await;
    ch("INSERT INTO copy_changes (created_at, id, relay_url_id, method, noticed_at, insert_day, kind) \
        SELECT created_at, id, 3, method, noticed_at + 5, insert_day, kind FROM copy_changes WHERE relay_url_id = 2")
        .await;
    ch("INSERT INTO relay_of_url (relay_url_id, relay_id, version) SELECT 3, 2, max(version) + 1 FROM relay_of_url").await;
    ch("SYSTEM RELOAD DICTIONARY relay_of_url_now").await;
    // An import from a dump that names no relay.
    ch("INSERT INTO relay_urls (id, url, network, host, norm_version, secret_path, discovered_at, discovered_source) \
        VALUES (9, 'import:x', 'import', 0, 1, 0, now64(3), 'import:1')")
    .await;
    ch("INSERT INTO copy_changes (created_at, id, relay_url_id, method, import_id, noticed_at, insert_day, kind) \
        SELECT created_at, id, 9, 'import', 1, noticed_at - 86400, insert_day, kind FROM copy_changes WHERE relay_url_id = 1")
        .await;
    let times = json!([first, first + 9_250, 9]);
    let want = so_far(4, 2, times);
    surfaces.all_have(&want, "4 sightings so far, at ");
    // the user of each role has the same count, and with no login nobody asked
    for user in ["collect", "census"] {
        let url = common::role::clickhouse_url(&db, user);
        let mut found = surfaces.sightings_with(&[("BIGBROTR_CLICKHOUSE_URL", &url)]);
        assert!(found["so_far_ms"].take().is_i64(), "{user}: {found}");
        assert_eq!(found, want, "{user}");
    }
    let no_user = format!("http://{}/{}", db.clickhouse_addr(), db.name());
    let no_login = [("BIGBROTR_CLICKHOUSE_URL", &*no_user)];
    assert_eq!(surfaces.sightings_with(&no_login), none("no_login"));
    // the reads of the pairs so far, by the join that no other statement has
    let scans = async || -> usize {
        let sql = "SELECT DISTINCT query_id FROM system.query_log WHERE event_date >= today() - 1 \
                   AND current_database = ? AND query LIKE '%FROM sightings AS s LEFT ANY JOIN%' \
                   AND query NOT LIKE '%system.query_log%'";
        db.query_log::<String>(sql, 1).await.len()
    };
    let few = scans().await;
    assert!(few > 0, "no read of the pairs in the log");

    let many = "INSERT INTO copy_changes (created_at, id, relay_url_id, method, noticed_at, insert_day, kind) \
                SELECT 1700000000 + number % 50, toFixedString(toString(number), 32), 1, 'live', \
                now64(3), 1, 1 FROM numbers(2000000)";
    ch(many).await;
    surfaces.all_have(&none("not_yet"), "sightings not counted yet");
    ch("ALTER TABLE relay_urls DELETE WHERE id = 9 SETTINGS mutations_sync = 2").await;
    let mut at_most = none("not_yet");
    // the rows of `many`, and eight from above: four pairs, one by a second method, one of the alias, two of the import
    at_most["count_at_most"] = json!(2_000_008);
    surfaces.all_have(&at_most, "sightings so far, at ");
    let text = surfaces.run(&["status"]).1;
    assert!(
        text.contains("\tat most 2000008 sightings so far, at "),
        "{text}"
    );
    assert_eq!(scans().await, few, "a read of the pairs over its limit");

    let day = u64::try_from(now / DAY).unwrap();
    ch(&format!(
        "INSERT INTO seen_day VALUES ({day}, '2027-01-01', 3, 30, 4)"
    ))
    .await;
    ch("INSERT INTO relay_span VALUES (1, 1, 2, '2026-02-17 00:00:00.000', '2026-02-17 00:00:09.000')").await;
    record::closed(&db, day).await;
    let mut want = so_far(
        4,
        1,
        json!([1_771_286_400_000_i64, 1_771_286_409_000_i64, 9]),
    );
    want["as_of"] = json!(day_of(&db, now).await);
    surfaces.all_have(&want, "4 sightings up to ");
}

/// An event of today of `kind`, the `n`th of the fixture.
fn event(n: u64, kind: u16) -> record::Ev {
    record::Ev {
        id: record::hex_of(1, n),
        pubkey: record::hex_of(2, 1),
        kind,
        created_at: u64::try_from((record::now_ms() - HOUR) / 1000).unwrap(),
        tags: Vec::new(),
        content: String::new(),
    }
}

/// The row of an import run that brought `new` events.
async fn imported(db: &TempDb, new: u64) {
    let row = format!(
        "INSERT INTO job (name, state, ended, checkpoint) VALUES ('import:1', 'done', now(), \
         '{{\"started_ms\": 1, \"source\": {{\"name\": \"jsonl:x\"}}, \"events\": {{\"new\": {new}}}, \"new_before\": 0, \
           \"report\": {{\"ok\": true}}}}')"
    );
    db.postgres().batch_execute(&row).await.unwrap();
}

/// Property: the count with no condition is the number of `status` on the command, on `/v1` and on the archive relay,
/// with a `limit` too and beside another filter, and the home and the list of the events have it; the relay
/// says that its number is about. Source of truth: the
/// number written here into the tables of the writers, which the record has no rows for.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn events_are_one_count() {
    let db = record::database().await;
    let now = record::now_ms();
    record::registry(
        &db,
        &[R::active(1, "wss://relay.example.com", 1, "up")],
        now,
    )
    .await;
    super::conformance::tick(&db).await;
    for (n, kind) in [(1, 1), (2, 1), (3, 4)] {
        record::event(&db, &event(n, kind)).await;
    }
    collected(&db).await;
    imported(&db, 39).await;
    let surfaces = Surfaces::new(&db).await;

    let status = surfaces.document(&["status"]);
    let text = surfaces.run(&["status"]).1;
    assert!(
        text.contains("stored\t42 events\t3 from 1 relay\t"),
        "{text}"
    );
    for filter in ["{}", r#"{"limit": 1}"#] {
        let doc = surfaces.document(&["query", "--count", filter]);
        assert_eq!(doc["count"], 42, "{filter}: {doc}");
        assert_eq!(doc["count"], status["stored"], "{filter}: {status}");
        let (exit, out, err) = surfaces.run(&["query", "--count", filter]);
        assert_eq!((exit, out.trim()), (Some(0), "42"), "{filter}: {err}");
    }
    for query in ["", "?limit=1"] {
        let doc = surfaces.served(&format!("/v1/events/count{query}"));
        let doc: Value = serde_json::from_str(&doc).unwrap();
        assert_eq!(
            (&doc["count"], &doc["basis"]),
            (&json!(42), &json!("stored"))
        );
    }
    let mut socket = super::Socket::open(surfaces.addr, &ops());
    for filters in ["{}", r#"{"kinds":[1]},{}"#] {
        let answer = socket.ask(&format!(r#"["COUNT","c",{filters}]"#), &["[\"C"]);
        let want = r#"["COUNT","c",{"count":42,"approximate":true}]"#;
        assert_eq!(answer, want, "{filters}");
    }
    let one = socket.ask(r#"["COUNT","c",{"kinds":[1]}]"#, &["[\"C"]);
    assert_eq!(one, r#"["COUNT","c",{"count":2}]"#);
    for (path, says) in [
        ("/", "Events stored42"),
        ("/events?limit=1", "42 events stored so far"),
    ] {
        let page = words(&surfaces.served(path));
        assert!(page.contains(says), "{path} does not say {says}: {page}");
    }
}

/// Property: `status` gives no number for what nobody wrote down: with `provenance = "off"` no number of relays beside
/// the events, null in the document; and an installation that only imports, with its sightings not recorded, gives the
/// number of its events. Source of truth: docs/spec/api.md#res-status, and the numbers written here.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn not_known_is_no_zero() {
    let db = record::database().await;
    super::conformance::tick(&db).await;
    let (folder, env) = installed(&db, "").await;
    let env: Vec<(&str, &str)> = env.iter().map(|(k, v)| (*k, v.as_str())).collect();
    let status = |collect: &str| {
        let config =
            format!("[collect]\nprovenance = \"off\"\n{collect}\n[resources]\nmemory = \"11GB\"\n");
        folder.write("bigbrotr.toml", &config);
        let doc = folder.run(&["status", "--json"], &env).1;
        let doc: Value = serde_json::from_str(&doc).unwrap();
        let text = folder.run(&["status"], &env).1;
        let line = text.lines().find(|line| line.starts_with("stored\t"));
        (doc, line.unwrap_or_else(|| panic!("{text}")).to_owned())
    };
    let added = seen::Added {
        events: 38_151,
        relays: Vec::new(),
        insert_day: u16::try_from(record::now_ms() / DAY).unwrap(),
        at: SystemTime::now(),
    };
    seen::add(db.postgres(), Lane::Live, &added).await.unwrap();
    let (doc, line) = status("relays = [\"wss://relay.example.com\"]");
    assert_eq!(doc["seen"]["events"], 38_151);
    assert_eq!(doc["seen"]["relays"], Value::Null);
    assert!(line.starts_with("stored\t38151 events\t"), "{line}");
    assert!(!line.contains("relay"), "{line}");

    db.postgres()
        .batch_execute("DELETE FROM seen")
        .await
        .unwrap();
    imported(&db, 147_832).await;
    let (doc, line) = status("relays = []");
    assert_eq!(
        (&doc["stored"], &doc["seen"]),
        (&json!(147_832), &Value::Null)
    );
    assert!(line.starts_with("stored\t147832 events\t"), "{line}");
}
