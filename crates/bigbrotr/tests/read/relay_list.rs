//! What `relay list` filters by and what it lists: the socket of collect, what a relay requires, and the queue of the
//! candidates (docs/spec/cli.md#relay).

use bigbrotr_store::testkit::TempDb;
use serde_json::Value;

use super::common::terminal;
use super::record::{self, Chk, DAY, HOUR, MIN, SLICE};
use super::{bigbrotr, pages, problem, text};

/// Four relays that collect reads: 1 connected, 2 in backoff after failures and down, 3 refused, 4 with no status row;
/// 1 asks for AUTH. A census runs, its newest round found relay 2 down 3 h ago, and it has not checked relay 4.
async fn installed(now: i64) -> (TempDb, pages::Env) {
    let (db, env) = pages::installed(4, now).await;
    record::rounds(&db, now - DAY, now).await;
    let ok = |relay: u32| record::answered(relay, relay, now - SLICE - MIN);
    let failed = Chk::census("open", 2, 2, now - SLICE - MIN, "fail").reason("dns");
    record::checks(&db, &[&ok(1)[..], &[failed], &ok(3)[..]].concat()).await;
    record::pg(
        &db,
        &format!(
            "INSERT INTO relay_status (relay, at, socket, attempts, next_attempt, last_error, refused_since, \
               refused_until, auth_required) \
             VALUES (1, now(), 'connected', 0, NULL, 'timeout', NULL, NULL, true), \
                    (2, now(), 'backoff', 14, to_timestamp({}), 'dns', NULL, NULL, false), \
                    (3, now(), 'refused', 1, NULL, 'http', to_timestamp({}), to_timestamp({}), false); \
             UPDATE relay SET health = 'down' WHERE id = 2; \
             UPDATE relay SET health_until = NULL WHERE id = 4; \
             INSERT INTO relay_state_log (relay, at, from_state, to_state, health, round_outcome, reason) \
             VALUES (2, to_timestamp({}), 'active', 'active', 'up', 'failed', 'round'), \
                    (2, to_timestamp({}), 'active', 'active', 'up', 'answered', 'round'), \
                    (2, to_timestamp({}), 'active', 'active', 'up', 'failed', 'round'), \
                    (2, to_timestamp({}), 'active', 'active', 'down', 'failed', 'round'); \
             INSERT INTO role_status (role, at, state, since, fields) \
             VALUES ('census', now() + interval '1 hour', 'running', now(), '{{}}')",
            (now + HOUR) / 1000,
            (now - 2 * HOUR) / 1000,
            (now + 2 * HOUR) / 1000,
            (now - 9 * HOUR) / 1000,
            (now - 5 * HOUR) / 1000,
            (now - 3 * HOUR) / 1000,
            (now - 2 * HOUR) / 1000,
        ),
    )
    .await;
    (db, env)
}

/// The URLs of the relays that `condition` of `relay_status` holds for, in id order.
async fn holding(db: &TempDb, condition: &str) -> Vec<String> {
    let sql = format!(
        "SELECT r.url FROM relay r JOIN relay_status s ON s.relay = r.id WHERE {condition} ORDER BY r.id"
    );
    let rows = db.postgres().query(&sql, &[]).await.unwrap();
    rows.iter().map(|r| r.get(0)).collect()
}

fn listed(args: &[&str], env: &pages::Env) -> Vec<String> {
    let args = [&["relay", "list", "--sort", "relay", "-q"], args].concat();
    let shown = pages::printed(&args, env);
    shown.lines().map(str::to_owned).collect()
}

fn on_terminal(args: &[&str], env: &pages::Env) -> String {
    let (code, shown) = terminal::run(args, "", |c| {
        c.envs(env.iter().map(|(k, v)| (*k, v)));
    });
    assert_eq!(code, Some(0), "{shown}");
    shown
}

// Property: `--socket` lists the relays whose socket of collect has one of the states, a relay with no status row in
// `probe`, and with `--health down` it prints the columns of the socket: the attempts, the next one, since when
// the relay is down (the newest run of `down`, not an earlier one) or refused, and why. The end of the pause is the next
// attempt of a refused relay. A word that is no state exits 2. Source of truth: `relay_status` as the SQL of this test
// reads it, the rows written here, and the examples of docs/spec/collect.md#backoff.
#[tokio::test]
async fn socket_filter() {
    // A whole second, as the instants of a pipe.
    let now = record::now_ms() / 1000 * 1000;
    let (db, env) = installed(now).await;
    for (states, want) in [
        ("connected", vec!["wss://r001.example"]),
        (
            "backoff,refused",
            vec!["wss://r002.example", "wss://r003.example"],
        ),
        ("revisit", vec![]),
    ] {
        let words = format!("s.socket IN ('{}')", states.replace(',', "','"));
        assert_eq!(holding(&db, &words).await, want, "{states}");
        assert_eq!(listed(&["--socket", states], &env), want, "{states}");
    }
    // Collect has not written a status of the fourth relay yet, so it stands where a relay starts.
    let first = ["wss://r004.example"];
    assert_eq!(listed(&["--socket", "probe"], &env), first);
    let rows = pages::printed(&["relay", "list", "--socket", "probe"], &env);
    assert_eq!(
        rows,
        "wss://r004.example\tactive\tunknown\tprobe\t0\t—\t—\t—\t—\n"
    );
    let instant = |ms: i64| format!("{}T{}Z", record::date(ms), record::time(ms));
    let rows = pages::printed(
        &[
            "relay",
            "list",
            "--sort",
            "relay",
            "--socket",
            "backoff,refused",
        ],
        &env,
    );
    assert_eq!(
        rows,
        format!(
            "wss://r002.example\tactive\tdown\tbackoff\t14\t{}\t{}\t—\tdns\n\
             wss://r003.example\tactive\tup\trefused\t1\t{}\t—\t{}\thttp\n",
            instant(now + HOUR),
            instant(now - 3 * HOUR),
            instant(now + 2 * HOUR),
            instant(now - 2 * HOUR),
        )
    );
    for args in [
        &["relay", "list", "--health", "down"][..],
        &["relay", "list", "--socket", "backoff"],
    ] {
        let shown = on_terminal(args, &env);
        let lines: Vec<&str> = shown.lines().collect();
        assert_eq!(
            lines[0], "RELAY               STATE     HEALTH  SOCKET   ATTEMPTS  NEXT UTC",
            "{shown}"
        );
        assert!(lines[1].starts_with("wss://r002.example  "), "{shown}");
        let since = now - 3 * HOUR;
        let (day, time) = (record::date(since), record::time(since));
        assert_eq!(
            lines[2],
            format!("  it does not answer since {day} {} UTC · dns", &time[..5])
        );
        assert_eq!(lines[3], "1 matching", "{shown}");
    }
    let out = bigbrotr(&["relay", "list", "--socket", "nope"], &env, "");
    assert_eq!(out.status.code(), Some(2));
}

// Property: `--requires auth` lists the relays that collect saw refuse an anonymous read. A filter on what a relay states
// in its NIP-11 document, which the list does not read, is refused with the reason, by the list and by its counts, and
// gives no empty list. Source of truth: `relay_status.auth_required` as the SQL of this test reads it, and
// docs/spec/api.md#res-relays.
#[tokio::test]
async fn requires_filter() {
    let (db, env) = installed(record::now_ms()).await;
    let want = holding(&db, "s.auth_required").await;
    assert_eq!(want, ["wss://r001.example"]);
    assert_eq!(listed(&["--requires", "auth"], &env), want);
    for (more, field) in [
        (["--requires", "payment"], "requires"),
        (["--software", "strfry"], "software"),
        (["--nip", "50"], "nip"),
    ] {
        for list in [
            &["relay", "list"][..],
            &["relay", "list", "--count-by", "state"],
        ] {
            let out = bigbrotr(&[list, &more, &["--json"]].concat(), &env, "");
            assert_eq!(out.status.code(), Some(2), "{list:?} {more:?}");
            let refused: Value = serde_json::from_str(&text(&out.stdout)).unwrap();
            assert_eq!(refused["type"], "/docs/problems#invalid-filter");
            assert_eq!(refused["errors"][0]["field"], field, "{refused}");
            let reason = refused["errors"][0]["reason"].as_str().unwrap();
            assert!(reason.contains("NIP-11 documents"), "{reason}");
        }
    }
    assert_eq!(
        listed(&["--nip", "77"], &env),
        holding(&db, "s.class = 'nip77'").await
    );
}

// Property: one list of filters finds each relay: `--q` by a part of its host, in any case, and the aliases by their
// state; the old flag `--aliases` is no flag. Source of truth: the rows written here, and docs/spec/cli.md#relay.
#[tokio::test]
async fn list_has_one_filter_list() {
    let (db, env) = installed(record::now_ms()).await;
    record::pg(
        &db,
        "UPDATE relay SET state = 'alias', alias_of = 1 WHERE id = 4",
    )
    .await;
    assert_eq!(listed(&["--q", "R002"], &env), ["wss://r002.example"]);
    assert_eq!(listed(&["--q", "no such"], &env), [""; 0]);
    let aliases = listed(&["--scope", "known", "--state", "alias"], &env);
    assert_eq!(aliases, ["wss://r004.example"]);
    let out = bigbrotr(&["relay", "list", "--aliases"], &env, "");
    assert_eq!(out.status.code(), Some(2), "{}", text(&out.stderr));
}

// Property: `--candidates` lists every row of the queue once over its pages, in the order of the URL, with its source
// and its status, and reads no file of `-c`; with none it says so. A filter or an order of relays beside it, and the
// cursor of the relays, exit 2. Source of truth: the `candidate` rows as the SQL of this test reads them, and
// docs/spec/cli.md#relay.
#[tokio::test]
async fn candidates() {
    let (db, env) = pages::installed(2, record::now_ms()).await;
    let list = ["relay", "list", "--candidates"];
    assert_eq!(on_terminal(&list, &env).trim_end(), "no candidates");
    assert_eq!(pages::printed(&list, &env), "");
    record::pg(
        &db,
        "INSERT INTO candidate (url, network, discovered_at, discovered_source, last_mentioned_at, attempts, \
           next_attempt_at, last_reason, status) \
         SELECT 'wss://c' || n || '.example', 'clearnet', now(), CASE n % 2 WHEN 0 THEN 'event' ELSE 'nip66' END, \
                now(), n % 3, CASE n % 2 WHEN 0 THEN now() END, CASE n % 2 WHEN 1 THEN 'dns' END, \
                CASE n % 2 WHEN 0 THEN 'waiting' ELSE 'expired' END \
         FROM generate_series(1, 25) n",
    )
    .await;
    let rows = db
        .postgres()
        .query(
            "SELECT url, discovered_source, status, attempts::int, last_reason FROM candidate \
             ORDER BY url COLLATE \"C\"",
            &[],
        )
        .await
        .unwrap();
    let want: Vec<Value> = rows
        .iter()
        .map(|r| {
            serde_json::json!([
                r.get::<_, String>(0),
                r.get::<_, String>(1),
                r.get::<_, String>(2),
                r.get::<_, i32>(3),
                r.get::<_, Option<String>>(4),
            ])
        })
        .collect();
    let walk = pages::pages(
        &[&list[..], &["--limit", "10"]].concat(),
        &env,
        "bigbrotr.candidates/1",
    );
    assert_eq!(pages::sizes(&walk), [10, 10, 5]);
    let got: Vec<Value> = pages::items(&walk)
        .iter()
        .map(|i| {
            serde_json::json!([
                i["url"],
                i["source"],
                i["status"],
                i["attempts"],
                i["last_reason"]
            ])
        })
        .collect();
    assert_eq!(got, want);
    assert!(walk.iter().all(|p| p["matching"] == 25 && p["ok"] == true));
    let urls: Vec<&str> = want.iter().map(|w| w[0].as_str().unwrap()).collect();
    let quiet = pages::printed(
        &[&list[..], &["-q", "--all", "--limit", "10"]].concat(),
        &env,
    );
    assert_eq!(quiet.lines().collect::<Vec<_>>(), urls);

    for more in [
        &["--state", "active"][..],
        &["--q", "example"],
        &["--scope", "known"],
        &["--health", "down"],
        &["--socket", "backoff"],
        &["--network", "tor"],
        &["--nip", "77"],
        &["--software", "strfry"],
        &["--requires", "auth"],
        &["--sort", "relay"],
    ] {
        let out = bigbrotr(&[&list[..], more].concat(), &env, "");
        assert_eq!(out.status.code(), Some(2), "{more:?}");
        assert_eq!(text(&out.stdout), "", "{more:?}");
    }
    let relays = pages::printed(&["relay", "list", "--json", "--limit", "1"], &env);
    let relays: Value = serde_json::from_str(&relays).unwrap();
    let cursor = relays["next"].as_str().unwrap();
    let out = bigbrotr(
        &[&list[..], &["--json", "--cursor", cursor]].concat(),
        &env,
        "",
    );
    assert_eq!(out.status.code(), Some(2), "{}", text(&out.stderr));
    assert_eq!(problem(&out), "/docs/problems#cursor-filter-mismatch");
}
