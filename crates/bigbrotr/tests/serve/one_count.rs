//! One count of sightings on every surface (docs/spec/statistics.md#sighting-count).

use std::net::SocketAddr;

use bigbrotr_store::testkit::TempDb;
use serde_json::{Value, json};

use super::common::role::{Collect as Role, wait_until};
use super::record::{self, DAY, HOUR, R};
use super::{Folder, closed_port, installed, ops, page, serving, with};

type Env = Vec<(&'static str, String)>;

/// An installation with its command and its serve on one record.
struct Surfaces {
    folder: Folder,
    env: Env,
    addr: SocketAddr,
    _role: Role,
}

impl Surfaces {
    async fn new(db: &TempDb) -> Surfaces {
        let (folder, env) = installed(db, "").await;
        let (role, addr, _) = serving(&env).await;
        wait_until("serve has its row", &role, || async {
            super::status_row(db).await.is_some()
        })
        .await;
        Surfaces {
            folder,
            env,
            addr,
            _role: role,
        }
    }

    fn run(&self, args: &[&str], env: &Env) -> (Option<i32>, String, String) {
        let env: Vec<(&str, &str)> = env.iter().map(|(k, v)| (*k, v.as_str())).collect();
        self.folder.run(args, &env)
    }

    fn document(&self, args: &[&str]) -> Value {
        let (_, out, err) = self.run(&[args, &["--json"]].concat(), &self.env);
        serde_json::from_str(&out).unwrap_or_else(|e| panic!("{args:?}: {e}: {out}{err}"))
    }

    fn served(&self, path: &str) -> String {
        let bearer = format!("Authorization: Bearer {}", ops());
        page(self.addr, path, &[&bearer]).2
    }

    /// What each surface has, all but the time of its read; its text says `says`.
    fn all_have(&self, want: &Value, says: &str) {
        let served: Value = serde_json::from_str(&self.served("/v1/status")).unwrap();
        for (surface, found) in [
            ("status", &self.document(&["status"])["sightings"]),
            ("/v1/status", &served["sightings"]),
            ("doctor", &self.document(&["doctor"])["data"]["sightings"]),
        ] {
            let mut found = found.clone();
            let at = found["so_far_ms"].take();
            let is_first_day = found["count"].is_number() && found["as_of"].is_null();
            assert_eq!(at.is_i64(), is_first_day, "{surface}: {found}");
            assert_eq!(&found, want, "{surface}");
        }
        for (surface, text) in [
            ("status", self.run(&["status"], &self.env).1),
            ("doctor", self.run(&["doctor"], &self.env).1),
            ("/status", self.served("/status")),
        ] {
            assert!(text.contains(says), "{surface} does not say {says}: {text}");
        }
    }
}

/// The time `ms` to the second, by PostgreSQL.
async fn utc(db: &TempDb, ms: i64) -> String {
    let sql = r#"SELECT to_char(to_timestamp($1::bigint) AT TIME ZONE 'UTC', 'YYYY-MM-DD"T"HH24:MI:SS"Z"')"#;
    let row = db.postgres().query_one(sql, &[&(ms / 1000)]).await;
    row.unwrap().get(0)
}

/// The words of a count that is not there.
fn none(word: &str) -> Value {
    json!({ "count": null, "relays": null, "first_seen": null, "last_seen": null, "span_s": null, "as_of": null,
            "so_far_ms": null, "missing": { "count": word, "relays": word, "first_seen": word, "last_seen": word,
                                            "span_s": word } })
}

/// Property (#2735, row 12): `status`, `/v1/status`, its page and `doctor` give one number of sightings with one day,
/// and the relays, the first and the last arrival and the span of the same day, whatever rows the table `sightings` has:
/// the numbers here are none of its counts. A later day replaces all of it together. An installation whose provenance
/// was always off says `not_recorded`, never 0; an import has relays and no time. Race: while `relay_span` is a day ahead
/// of the count, the count stands alone with its day. Restricted: with ClickHouse out of reach all of it is `not_read`,
/// the rest of `status` is there and the command ends well. Source of truth: the rows of `seen_day` and `relay_span`
/// written here by hand.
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
            "INSERT INTO derived_state (tbl, done_ins, state, updated) VALUES ('{table}', {day}, 'ok', now64(3))"
        ))
        .await;
    };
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
        json!({ "count": count, "relays": 3, "first_seen": "2026-02-17T00:00:01Z", "last_seen": "2026-02-18T23:59:59Z",
                "span_s": 172_798, "as_of": as_of, "so_far_ms": null, "missing": {} })
    };
    surfaces.all_have(&whole(131, "2026-02-18"), "131 sightings up to 2026-02-18");
    let text = surfaces.run(&["doctor"], &surfaces.env).1;
    let line = "data\tfirst_seen\t2026-02-17T00:00:01Z\t2026-02-18T23:59:59Z\t172798\n";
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
    let (exit, out, err) = surfaces.run(&["status", "--json"], &dead);
    assert_eq!(exit, Some(0), "{err}");
    let doc: Value = serde_json::from_str(&out).unwrap();
    assert_eq!(doc["sightings"], none("not_read"));
    for key in ["seen", "disk", "setup"] {
        assert_eq!(doc[key], alive[key], "{key}");
    }
    let text = surfaces.run(&["status"], &dead).1;
    let line = "sightings unknown: ClickHouse gave no answer";
    assert!(text.contains(line), "{text}");
}

/// Property (#2735, row 12): before the first closed day each surface gives the number so far, with the time of its
/// read: each event once for each relay, by whatever methods it came, an alias counted as its relay and the pseudo relay
/// of an import not at all; an empty record has 0. Restricted: with more rows than that read takes, each says `not_yet`.
/// After the first closed day the number is that of the statistics. Source of truth: the pairs written here by hand.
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
    let ch = async |sql: &str| record::ch(&db, sql).await;
    let surfaces = Surfaces::new(&db).await;
    let so_far = |count: u64, relays: u64, times: Value| {
        json!({ "count": count, "relays": relays, "first_seen": times[0], "last_seen": times[1], "span_s": times[2],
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
        record::sighting(&db, e, relay, first + at).await;
    }
    // Event 0 again on relay 1 by a second method; relay 3 becomes an alias of relay 2, and event 0 is on both.
    ch("INSERT INTO sightings SELECT created_at, id, relay, 'neg', src, first_seen + 5, ins, kind FROM sightings \
        WHERE relay = 1 LIMIT 1")
    .await;
    ch("INSERT INTO sightings SELECT created_at, id, 3, method, src, first_seen + 5, ins, kind FROM sightings WHERE relay = 2")
        .await;
    ch("INSERT INTO relay_canon SELECT 3, 2, max(version) + 1 FROM relay_canon").await;
    ch("SYSTEM RELOAD DICTIONARY canon").await;
    // An import from a dump that names no relay.
    ch("INSERT INTO relays (id, url, network, host, norm_version, secret_path, discovered_at, discovered_source) \
        VALUES (9, 'import:x', 'import', 0, 1, 0, now64(3), 'import:1')")
    .await;
    ch("INSERT INTO sightings SELECT created_at, id, 9, 'import', 1, first_seen - 86400, ins, kind FROM sightings WHERE relay = 1")
        .await;
    let times = json!([utc(&db, first).await, utc(&db, first + 9_250).await, 9]);
    surfaces.all_have(&so_far(4, 2, times), "4 sightings so far, at ");

    let many = "INSERT INTO sightings SELECT 1700000000 + number % 50, toFixedString(toString(number), 32), 1, 'live', 0, \
                now64(3), 1, 1 FROM numbers(2000000)";
    ch(many).await;
    surfaces.all_have(
        &none("not_yet"),
        "sightings not yet: after the next closed day",
    );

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
        json!(["2026-02-17T00:00:00Z", "2026-02-17T00:00:09Z", 9]),
    );
    want["as_of"] = json!(utc(&db, now).await[..10]);
    surfaces.all_have(&want, "4 sightings up to ");
}
