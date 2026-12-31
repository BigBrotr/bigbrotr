//! How collect reaches a relay that asks for a login and one on Tor, as a process (docs/spec/collect.md#auth, #tor).
//! Sources of truth: the frames and the counters of the replay relay, the SOCKS5 server of the tests, and the record
//! read with SQL.

use std::process::{Command, Output, Stdio};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};

use bigbrotr_core::Kind;
use bigbrotr_replay::fixtures::{keys, signed};
use bigbrotr_replay::tap::{Play, Tap, Up};
use serde_json::{Value, json};

use super::common::closed_port;
use super::common::role::{RELAYS_AT, clickhouse_url, env as env_of};
use super::*;
use crate::socks::Proxy;

/// The secret of `fixtures::keys()[0]`, in the form of a key file.
const SECRET: &str = "0101010101010101010101010101010101010101010101010101010101010101";
const NO: &str = "auth-required: this relay is for members";

/// The environment of collect with the lines `lines` under `[collect]` of its file, and the identity key `SECRET`.
fn env_with(db: &TempDb, urls: &[String], lines: &str) -> Vec<(&'static str, String)> {
    use std::io::Write;
    use std::os::unix::fs::OpenOptionsExt;

    let mut env = env_of(db, urls);
    let config = &mut env
        .iter_mut()
        .find(|(k, _)| *k == "BIGBROTR_CONFIG")
        .unwrap()
        .1;
    let text = std::fs::read_to_string(&*config).unwrap();
    let path = config.replace(".toml", "-reach.toml");
    std::fs::write(
        &path,
        text.replacen("[collect]\n", &format!("[collect]\n{lines}\n"), 1),
    )
    .unwrap();
    let key = config.replace(".toml", "-identity_key");
    let mut file = std::fs::OpenOptions::new();
    let mut file = file
        .write(true)
        .create_new(true)
        .mode(0o600)
        .open(&key)
        .unwrap();
    file.write_all(SECRET.as_bytes()).unwrap();
    *config = path;
    env.push(("BIGBROTR_IDENTITY_KEY_FILE", key));
    env
}

/// `bigbrotr args` as the reader of the database.
async fn read(db: &TempDb, env: &[(&str, String)], args: &[&str]) -> Output {
    let reader = db.reader().await;
    Command::new(env!("CARGO_BIN_EXE_bigbrotr"))
        .args(args)
        .envs(env.iter().map(|(k, v)| (*k, v)))
        .env("BIGBROTR_CLICKHOUSE_URL", clickhouse_url(db, &reader))
        .stdin(Stdio::null())
        .output()
        .unwrap()
}

/// `net`, whose relay 0 closes each live `REQ` before an `AUTH` with `NO`, and serves every other request. The relay
/// answers such a `REQ` too, for an id that no event has, and the tap turns its answer into the refusal: so the `CLOSED`
/// comes after the challenge, which the relay sends first on each connection. An answer of the tap alone can overtake
/// it, and a refusal with no challenge gets the next filter in place of an `AUTH` (docs/spec/collect.md#live-filter).
/// The last value, once true, lets everybody read.
async fn members_only(net: &bigbrotr_replay::Handle) -> (Tap, Vec<String>, Arc<AtomicBool>) {
    let member = Arc::new(AtomicBool::new(false));
    let (logged_in, open) = (member.clone(), member.clone());
    let play = Play {
        up: Box::new(move |text| {
            if text.starts_with(r#"["AUTH""#) {
                member.store(true, Ordering::SeqCst);
            }
            if text.starts_with(r#"["REQ","live""#) && !member.load(Ordering::SeqCst) {
                let none = "0".repeat(64);
                return Up::Pass(format!(r#"["REQ","live",{{"ids":["{none}"]}}]"#));
            }
            Up::Pass(text.to_owned())
        }),
        down: Box::new(move |text| {
            let answers = [r#"["EOSE","live""#, r#"["CLOSED","live""#];
            if answers.iter().any(|a| text.starts_with(a)) && !logged_in.load(Ordering::SeqCst) {
                return Some(format!(r#"["CLOSED","live","{NO}"]"#));
            }
            Some(text.to_owned())
        }),
    };
    let tap = Tap::play(net.addr(0), play).await;
    let url = format!("ws://r0.replay.test:{}", tap.addr.port());
    (tap, vec![url], open)
}

/// The text frames of the actor at `tap` that begin with `verb`.
fn sent(tap: &Tap, verb: &str) -> usize {
    let begins = format!(r#"["{verb}""#);
    let log = tap.log().into_iter().filter(|f| f.out);
    log.filter(|f| f.text.starts_with(&begins)).count()
}

/// The live sessions of the record in their order: `status access`.
async fn live_sessions(db: &TempDb) -> Vec<String> {
    db.clickhouse()
        .query(
            "SELECT concat(toString(status), ' ', toString(access)) FROM sessions FINAL WHERE method = 'live' \
             ORDER BY id",
        )
        .fetch_all()
        .await
        .unwrap()
}

/// `n` events of one hour ago by the key of the identity, of `kind`.
fn own(kind: u16, n: u64) -> Vec<Event> {
    let at = recent(1)[0].created_at - 3_600;
    (0..n)
        .map(|i| {
            signed(
                &keys()[0],
                at + i,
                Kind(kind),
                Vec::new(),
                format!("{kind} {i}"),
            )
        })
        .collect()
}

// Property: with `auth = "on"` a relay that refuses the live `REQ` gets one `AUTH` of the identity key and the request
// again as a session of its own: the first ends `refused_auth`, the second has `access = auth`, and the direct message
// that the relay gives to its author alone has one sighting, `live_auth`. The anonymous side does not have it: the
// history session of that time, which no login opened, ends `ok` without it and claims no absence, another message of
// the author, which no login showed, is not in the record, and the one sighting that `event` shows of the message names
// its access. The secret key is in no log line and no document. Source of truth: the replay mode `AuthorOnly`, which
// checks the `AUTH`; docs/spec/collect.md#auth, #restricted; docs/spec/data.md#presence.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn auth_session_apart() {
    let db = record::database().await;
    let [hidden, message] = own(4, 2).try_into().unwrap();
    let mut corpus = own(1, 3);
    corpus.push(hidden.clone());
    let net = replay(1, corpus, Rate::off()).await;
    net.set_hostile(0, Some(Hostile::AuthorOnly)).unwrap();
    let (tap, urls, _) = members_only(&net).await;
    let env = env_with(&db, &urls, "auth = \"on\"\nsince = \"3 days\"");
    let c = Collect::spawn(&env, &["-vv"], Stdio::null());
    wait_until("the live session after the login is open", &c, || async {
        live_sessions(&db).await == ["refused_auth anon", "open auth"]
    })
    .await;
    net.publish(0, message.clone());
    let at = message.created_at;
    wait_until("the message and an anonymous session of its time", &c, || async {
        count(&db, "SELECT count() FROM sightings WHERE method = 'live_auth'").await == 1
            && count(
                &db,
                &format!(
                    "SELECT count() FROM sessions FINAL WHERE method IN ('req', 'neg') AND status = 'ok' \
                     AND access = 'anon' AND t_from <= {at} AND {at} < t_to"
                ),
            )
            .await
                > 0
    })
    .await;
    let (status, log) = c.term().await;
    assert_eq!(status.code(), Some(0), "log:\n{log}");
    assert_eq!(sent(&tap, "AUTH"), 1);
    let auths = net.counters(0).auths;
    assert_eq!(auths[0].pubkey, message.pubkey, "the identity key");

    let methods: Vec<(String, String)> = db
        .clickhouse()
        .query("SELECT lower(hex(id)), toString(method) FROM sightings FINAL WHERE kind = 4")
        .fetch_all()
        .await
        .unwrap();
    assert_eq!(
        methods,
        [(hex::encode(message.id.0), "live_auth".to_owned())]
    );
    let id = hex::encode(message.id.0);
    let mut shown = log;
    let mut docs = Vec::new();
    for args in [
        &["event", &id, "--json"][..],
        &["event", &id, "--relays", "--json"],
    ] {
        let out = read(&db, &env, args).await;
        assert_eq!(out.status.code(), Some(0), "{out:?}");
        docs.push(serde_json::from_slice::<Value>(&out.stdout).unwrap());
        shown.push_str(&String::from_utf8(out.stdout).unwrap());
    }
    let presence = &docs[0]["presence"];
    assert_eq!(
        (&presence["served"], &presence["absent"]),
        (&1.into(), &0.into()),
        "{presence}"
    );
    let [relay] = docs[1]["items"].as_array().unwrap().as_slice() else {
        panic!("want one relay: {}", docs[1]);
    };
    let [sighting] = relay["sightings"].as_array().unwrap().as_slice() else {
        panic!("want one sighting: {relay}");
    };
    assert_eq!(
        (&sighting["method"], &sighting["access"]),
        (&"live".into(), &"auth".into())
    );
    assert!(!shown.contains(SECRET), "the secret key is shown");
}

// Property: with `auth = "off"` the same relay gets one live `REQ`, one session `refused_auth` and no `AUTH`, and
// collect goes on: `relay show` says that the relay asks for a login, and what the setting would do. Restricted: the
// relay refuses each of the filters of live, and NIP-77 too: one that lists its ids and refuses their bodies has a
// history session, which covers its window with those ids `missing`. A restart sends it no live `REQ` and counts it from
// its first tick as a relay that lets only a known key read: it connects to nothing and waits for no first connection.
// `status relays` lists it with that cause. Once a probe passes it is read live and has no cause. Source of truth: the
// frames at the relay; docs/spec/census.md#sentence, docs/spec/collect.md#backoff, rule 8.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn auth_off_refused() {
    let db = record::database().await;
    let net = replay(1, own(1, 3), Rate::off()).await;
    net.set_hostile(0, Some(Hostile::AuthReadOwn)).unwrap();
    let (tap, urls, open) = members_only(&net).await;
    let env = env_with(&db, &urls, "since = \"3 days\"");
    let c = Collect::spawn(&env, &[], Stdio::null());
    wait_until("the relay waits for its next probe", &c, || async {
        let row = db
            .postgres()
            .query_opt(
                "SELECT 1 FROM relay_status WHERE no_live = 'auth_required' AND probed_at IS NOT NULL",
                &[],
            )
            .await
            .unwrap();
        row.is_some()
            && count(&db, "SELECT count() FROM sessions FINAL WHERE method = 'live' AND status != 'open'").await > 0
    })
    .await;
    let out = read(&db, &env, &["relay", "show", &urls[0]]).await;
    let text = String::from_utf8(out.stdout).unwrap();
    assert_eq!(out.status.code(), Some(0), "{text}");
    let words = text.split_whitespace().collect::<Vec<_>>().join(" ");
    assert!(words.contains("asks for a login (NIP-42)"), "{text}");
    assert!(words.contains(r#"auth = "on" in [collect]"#), "{text}");
    let (status, log) = c.term().await;
    assert_eq!(status.code(), Some(0), "log:\n{log}");
    assert_eq!(live_sessions(&db).await, ["refused_auth anon"]);
    // The recovery beside the live `REQ` ends with its socket.
    let other = "SELECT count() FROM sessions FINAL WHERE access = 'auth' OR t_from < t_to \
                OR status NOT IN ('refused_auth', 'interrupted')";
    assert_eq!(count(&db, other).await, 0);
    assert_eq!(sent(&tap, "AUTH"), 0);
    assert_eq!(net.counters(0).auths.len(), 0);

    let since = SystemTime::now().duration_since(UNIX_EPOCH).unwrap();
    let since = i64::try_from(since.as_millis()).unwrap();
    let c = Collect::spawn(&env, &[], Stdio::null());
    let relays = || async {
        let sql = "SELECT (stages->'collect'->'relays')::text FROM governor \
                   WHERE (stages->'collect'->>'since_ms')::bigint >= $1";
        let row = db.postgres().query_opt(sql, &[&since]).await.unwrap();
        row.map(|r| serde_json::from_str::<Value>(r.get(0)).unwrap())
    };
    let now = std::sync::Mutex::new(Value::Null);
    wait_until(
        "the first tick with the relay after a restart",
        &c,
        || async {
            let Some(at_tick) = relays().await else {
                return false;
            };
            let has = at_tick["connecting"] != 0 || at_tick["no_live"]["auth_required"] != 0;
            *now.lock().unwrap() = at_tick;
            has
        },
    )
    .await;
    let now = now.into_inner().unwrap();
    let one = json!({ "auth_required": 1, "blocked": 0, "broad_filters_refused": 0 });
    assert_eq!(now["no_live"], one, "{now}");
    let waits = [&now["connecting"], &now["first_dial"], &now["first_dial_s"]];
    assert_eq!(waits, [&json!(0), &json!(0), &Value::Null], "{now}");
    let out = read(&db, &env, &["status", "relays", "--json"]).await;
    let doc: Value = serde_json::from_slice(&out.stdout).unwrap();
    assert_eq!(doc["no_live"][0]["relay"], urls[0], "{doc}");
    assert_eq!(doc["no_live"][0]["reason"], "auth_required", "{doc}");
    let (status, log) = c.term().await;
    assert_eq!(status.code(), Some(0), "log:\n{log}");
    assert_eq!(live_sessions(&db).await, ["refused_auth anon"]);

    // It lets everybody read, and its probe is due.
    net.set_hostile(0, None).unwrap();
    open.store(true, Ordering::SeqCst);
    let due = "UPDATE relay_status SET probed_at = now() - interval '8 days'";
    db.postgres().execute(due, &[]).await.unwrap();
    let c = Collect::spawn(&env, &[], Stdio::null());
    wait_until("the relay is read live", &c, || async {
        let sql = "SELECT 1 FROM relay_status WHERE socket = 'connected' AND no_live IS NULL AND NOT auth_required";
        db.postgres().query_opt(sql, &[]).await.unwrap().is_some()
    })
    .await;
    let (status, log) = c.term().await;
    assert_eq!(status.code(), Some(0), "log:\n{log}");
}

/// The row of a census that runs now and finds the clock of the host `offset_s` ahead.
async fn census_says(db: &TempDb, offset_s: i64) {
    let sql = "INSERT INTO role_status (role, at, state, since, fields) \
                 VALUES ('census', now(), 'running', now(), jsonb_build_object('clock_offset_s', $1::bigint)) \
               ON CONFLICT (role) DO UPDATE SET at = excluded.at, fields = excluded.fields";
    db.postgres().execute(sql, &[&offset_s]).await.unwrap();
}

// Property: while the census finds the clock of the host 61 s off, a relay that asks for a login gets no `AUTH`, the
// row of collect holds the offset, and the relay does not wait for its probe: once the clock is right it is asked again
// and read with the identity key, and the row holds none. Source of truth: the frames at the relay;
// docs/spec/collect.md#auth.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn clock_off_signs_nothing_and_says_so() {
    let db = TempDb::new().await;
    let net = replay(1, own(1, 3), Rate::off()).await;
    net.set_hostile(0, Some(Hostile::AuthRead)).unwrap();
    let tap = Tap::play(net.addr(0), Play::pass()).await;
    let url = format!("ws://r0.replay.test:{}", tap.addr.port());
    let env = env_with(&db, &[url], "auth = \"on\"\nsince = \"none\"");
    let off = async |says: Option<i64>| {
        let sql = "SELECT (stages->'collect'->>'auth_clock_off_s')::bigint FROM governor \
                   WHERE stages ? 'collect'";
        let row = db.postgres().query_opt(sql, &[]).await.unwrap();
        row.is_some_and(|r| r.get::<_, Option<i64>>(0) == says)
    };
    census_says(&db, 61).await;
    let c = Collect::spawn(&env, &[], Stdio::null());
    wait_until("the refused session and the offset", &c, || async {
        census_says(&db, 61).await;
        off(Some(61)).await && live_sessions(&db).await == ["refused_auth anon"]
    })
    .await;
    assert_eq!(sent(&tap, "AUTH"), 0);
    wait_until("the session after the login", &c, || async {
        census_says(&db, 0).await;
        off(None).await
            && live_sessions(&db)
                .await
                .last()
                .is_some_and(|s| s == "open auth")
    })
    .await;
    assert!(sent(&tap, "AUTH") > 0);
    let (status, log) = c.term().await;
    assert_eq!(status.code(), Some(0), "log:\n{log}");
    assert!(!log.contains(SECRET), "the secret key is shown");
}

/// What keeps collect from logging in at first.
enum Login {
    Works,
    Off,
    ClockWrong,
}

// Property: the history of a relay behind a login starts once collect can log in, at the next plan step and not at the
// next probe of its class: from the first start, after a run with `auth` off, and when the clock comes right. Source of
// truth: the `ok` sessions of the record with `access = auth` that are no revisit; docs/spec/collect.md#own-fault, #class.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn history_starts_with_the_login() {
    tokio::join!(
        history_starts_after(Login::Works),
        history_starts_after(Login::Off),
        history_starts_after(Login::ClockWrong),
    );
}

async fn history_starts_after(before: Login) {
    let db = TempDb::new().await;
    let net = replay(1, own(1, 3), Rate::off()).await;
    net.set_hostile(0, Some(Hostile::AuthReadOwn)).unwrap();
    let urls = urls(&net);
    let class = async || {
        let sql = "SELECT class::text FROM relay_status WHERE class IS NOT NULL";
        let row = db.postgres().query_opt(sql, &[]).await.unwrap();
        row.map(|r| r.get::<_, String>(0))
    };
    let on = env_with(&db, &urls, "auth = \"on\"\nsince = \"3 days\"");
    let c = match before {
        Login::Works => Collect::spawn(&on, &[], Stdio::null()),
        Login::Off => {
            // `env_with` makes the key file once.
            let mut off = on.clone();
            let (_, file) = off
                .iter_mut()
                .find(|(k, _)| *k == "BIGBROTR_CONFIG")
                .unwrap();
            let text = std::fs::read_to_string(&*file).unwrap();
            *file = file.replace(".toml", "-off.toml");
            std::fs::write(&*file, text.replace("auth = \"on\"\n", "")).unwrap();
            let c = Collect::spawn(&off, &[], Stdio::null());
            wait_until("the class of a reader with no key", &c, || async {
                class().await.as_deref() == Some("live")
            })
            .await;
            let (status, log) = c.term().await;
            assert_eq!(status.code(), Some(0), "log:\n{log}");
            Collect::spawn(&on, &[], Stdio::null())
        }
        Login::ClockWrong => {
            census_says(&db, 61).await;
            let c = Collect::spawn(&on, &[], Stdio::null());
            wait_until("the refusal of live", &c, || async {
                census_says(&db, 61).await;
                live_sessions(&db).await == ["refused_auth anon"]
            })
            .await;
            assert_eq!(class().await, None);
            c
        }
    };
    wait_until("live and history behind the login", &c, || async {
        census_says(&db, 0).await;
        let live = live_sessions(&db).await;
        // The daily walk of a relay out of live waits for no probe, so it says nothing of the plan.
        let history = "SELECT count() FROM sessions FINAL WHERE method = 'req' AND status = 'ok' \
                       AND access = 'auth' AND NOT JSONExtractBool(filter, 'revisit')";
        live.last().is_some_and(|s| s == "open auth") && count(&db, history).await > 0
    })
    .await;
    assert_eq!(class().await.as_deref(), Some("paged"));
    let (status, log) = c.term().await;
    assert_eq!(status.code(), Some(0), "log:\n{log}");
}

/// `ws://<56 characters>.onion:<port>`.
fn onion(c: char, port: u16) -> String {
    format!("ws://{}d.onion:{port}", c.to_string().repeat(55))
}

/// The environment of a collect with Tor on, behind the proxy on `port`.
fn on_tor(db: &TempDb, urls: &[String], since: &str, port: u16) -> Vec<(&'static str, String)> {
    let lines = format!("networks = [\"clearnet\", \"tor\"]\nsince = \"{since}\"");
    let mut env = env_with(db, urls, &lines);
    env.push(("BIGBROTR_TOR_PROXY", format!("socks5h://127.0.0.1:{port}")));
    env
}

// Property: collect starts with a Tor proxy that does not listen: a clearnet relay gets its session, and both Tor
// relays wait with the reason `tor: proxy not reachable`, with no session and no row of a check but `unknown`, which
// counts for nothing; the start says how many wait. Once the proxy listens they connect by themselves, and history
// reads them: no wait of its own is left from the time without the proxy. Source of truth: the port that nothing
// listens on, then the SOCKS5 server of the tests; docs/spec/collect.md#tor ("Proxy down").
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn tor_proxy_down() {
    let db = TempDb::new().await;
    let net = replay(2, Vec::new(), Rate::off()).await;
    let port = closed_port();
    let mut urls = urls(&net)[..1].to_vec();
    urls.extend([onion('a', 80), onion('b', 80)]);
    let env = on_tor(&db, &urls, "3 days", port);
    let c = Collect::spawn(&env, &[], Stdio::null());
    let waiting = || async {
        let rows = db
            .postgres()
            .query(
                "SELECT s.last_error, s.socket::text FROM relay_status s JOIN relay r ON r.id = s.relay \
                 WHERE r.network = 'tor' AND s.last_error IS NOT NULL",
                &[],
            )
            .await
            .unwrap();
        let said = rows.iter().map(|r| (r.get(0), r.get(1)));
        said.collect::<Vec<(String, String)>>()
    };
    let down = ("tor: proxy not reachable".to_owned(), "backoff".to_owned());
    wait_until("both Tor relays wait for the proxy", &c, || async {
        waiting().await == [down.clone(), down.clone()] && live_sessions(&db).await == ["open anon"]
    })
    .await;
    assert_eq!(
        c.count("tor: proxy not reachable, 2 relays waiting"),
        1,
        "{}",
        c.log()
    );
    let of_tor = "relay IN (SELECT id FROM relays WHERE network = 'tor')";
    for against in [
        format!("sessions WHERE {of_tor}"),
        format!("checks WHERE {of_tor} AND (status != 'unknown' OR reason != 'monitor')"),
    ] {
        let rows = count(&db, &format!("SELECT count() FROM {against}")).await;
        assert_eq!(rows, 0, "{against}");
    }

    let listener = tokio::net::TcpListener::bind(("127.0.0.1", port))
        .await
        .unwrap();
    let _proxy = Proxy::on(
        listener,
        crate::socks::Play {
            greeting: crate::socks::NO_AUTH.to_vec(),
            reply: Some(crate::socks::CONNECTED.to_vec()),
            then: crate::socks::Then::To(net.addr(1)),
        },
    );
    live_open(&db, &c, 3).await;
    wait_until("the history of both Tor relays", &c, || async {
        let read = format!("uniqExact(relay) FROM sessions FINAL WHERE method IN ('req', 'neg') AND status = 'ok' AND {of_tor}");
        count(&db, &format!("SELECT {read}")).await == 2
    })
    .await;
    let (status, log) = c.term().await;
    assert_eq!(status.code(), Some(0), "log:\n{log}");
}

// Property: while collect reads a relay behind its login, `relay show` does not say that the relay does not let the
// identity key read, whatever the census, which has no key, was asked for. Source of truth: the open live session with
// `access = auth`; docs/spec/api.md#res-relay (`login_ms`).
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn page_of_a_relay_that_lets_the_key_read() {
    let db = record::database().await;
    let net = replay(1, own(1, 3), Rate::off()).await;
    net.set_hostile(0, Some(Hostile::AuthReadOwn)).unwrap();
    let tap = Tap::play(net.addr(0), Play::pass()).await;
    let urls = vec![format!("ws://r0.replay.test:{}", tap.addr.port())];
    let env = env_with(&db, &urls, "auth = \"on\"\nsince = \"none\"");
    let c = Collect::spawn(&env, &[], Stdio::null());
    wait_until("the live session after the login is open", &c, || async {
        live_sessions(&db).await == ["refused_auth anon", "open auth"]
    })
    .await;
    let sql = "SELECT id, host FROM relay";
    let row = db.postgres().query_one(sql, &[]).await.unwrap();
    let (relay, host): (i32, i32) = (row.get(0), row.get(1));
    let (relay, host) = (u32::try_from(relay).unwrap(), u32::try_from(host).unwrap());
    let read_row =
        record::Chk::census("read", relay, host, record::now_ms(), "fail").reason("auth-required");
    record::checks(&db, &[read_row]).await;
    let out = read(&db, &env, &["relay", "show", &urls[0]]).await;
    let shown = String::from_utf8(out.stdout).unwrap();
    let _ = c.term().await;
    assert!(!shown.contains("does not let read"), "{shown}");
}

// Property: a relay on Tor is read as any other: its live session opens, its history sessions end `ok` with the events
// of the relay, and every connection to it goes through the proxy with the onion name, never resolved here: the name
// has an address in `BB_TEST_HOSTS`, that of a listener that counts who comes, and nobody does. Source of truth: the
// requests as the SOCKS5 server read them, the listener, and the corpus of the relay.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn onion_through_proxy() {
    let db = TempDb::new().await;
    let events = own(1, 5);
    let net = replay(1, events.clone(), Rate::off()).await;
    let proxy = Proxy::to(net.addr(0)).await;
    let trap = tokio::net::TcpListener::bind((RELAYS_AT, 0)).await.unwrap();
    let port = trap.local_addr().unwrap().port();
    let urls = vec![onion('c', port)];
    // `env` gives each name the address of the trap.
    let env = on_tor(&db, &urls, "3 days", proxy.addr.port());
    let c = Collect::spawn(&env, &[], Stdio::null());
    wait_until("live is open and history has the events", &c, || async {
        live_sessions(&db).await == ["open anon"]
            && count(&db, "SELECT uniqExact(id) FROM sightings").await == 5
            && count(
                &db,
                "SELECT count() FROM sessions FINAL WHERE method IN ('req', 'neg') AND status = 'ok'",
            )
            .await
                > 0
    })
    .await;
    let (status, log) = c.term().await;
    assert_eq!(status.code(), Some(0), "log:\n{log}");
    assert_eq!(live_sessions(&db).await, ["ok anon"]);
    let requests = proxy.requests();
    assert!(requests.len() >= 2, "{requests:?}");
    let name = onion('c', port);
    for r in &requests {
        // Address type 3 is a name: the proxy resolves it.
        assert_eq!((r.head[3], r.port), (3, port));
        assert_eq!(format!("ws://{}:{}", r.name, r.port), name);
    }
    let came = tokio::time::timeout(Duration::from_millis(1), trap.accept()).await;
    assert!(came.is_err(), "a connection past the proxy");
}
