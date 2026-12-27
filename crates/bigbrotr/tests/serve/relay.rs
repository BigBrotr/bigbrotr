//! The archive relay against clients that this project did not write, and against its own collector, the strictest of all
//! (docs/spec/api.md#archive-relay): `serve` as a process, on a record that this module writes.

use std::collections::BTreeSet;
use std::fs;
use std::net::SocketAddr;
use std::process::{Command, Output};
use std::sync::{Arc, Mutex};
use std::time::UNIX_EPOCH;

use bigbrotr_core::{Event, Kind};
use bigbrotr_replay::Rate;
use bigbrotr_replay::fixtures::{keys, signed};
use bigbrotr_store::testkit::TempDb;
use futures_util::{SinkExt, StreamExt};
use serde_json::{Value, json};
use tokio::net::TcpStream;
use tokio_tungstenite::tungstenite::Message;
use tokio_tungstenite::{WebSocketStream, client_async};

use super::common::closed_port;
use super::common::proxy::Proxy;
use super::common::role::{Collect as Role, RELAYS_AT, count, env, replay, urls, wait_until};
use super::common::strfry::Strfry;
use super::rows::{ALL, INS, database, rebuild, run};
use super::{Folder, installed, ops, serving, with};

const DAY: u64 = 86_400;
/// The notes, reposts, comments and reactions of the record, over 90 days.
const EVENTS: usize = 3_000;
/// Of a kind that this installation keeps without content.
const REACTION: u16 = 7;

pub(super) fn now_s() -> u64 {
    UNIX_EPOCH.elapsed().unwrap().as_secs()
}

fn hex(e: &Event) -> String {
    hex::encode(e.id.0)
}

fn ids<'a>(events: impl IntoIterator<Item = &'a Event>) -> BTreeSet<String> {
    events.into_iter().map(hex).collect()
}

/// A Nostr client on one connection.
pub(super) struct Ws(WebSocketStream<TcpStream>);

impl Ws {
    pub(super) async fn open(addr: SocketAddr) -> Ws {
        let stream = TcpStream::connect(addr).await.unwrap();
        let (socket, _) = client_async(format!("ws://{addr}/relay"), stream)
            .await
            .unwrap();
        let mut client = Ws(socket);
        assert!(client.text().await.starts_with(r#"["AUTH","#));
        client
    }

    async fn text(&mut self) -> String {
        loop {
            match self.0.next().await.unwrap().unwrap() {
                Message::Text(text) => return text.to_string(),
                Message::Ping(_) => {}
                other => panic!("{other:?}"),
            }
        }
    }

    /// The bytes of each event of the answer to a `REQ` of `filter`, and the message after them.
    pub(super) async fn req(&mut self, filter: &Value) -> (Vec<String>, Value) {
        let ask = json!(["REQ", "s", filter]).to_string();
        self.0.send(Message::text(ask)).await.unwrap();
        let mut events = Vec::new();
        loop {
            let text = self.text().await;
            match text.strip_prefix(r#"["EVENT","s","#) {
                Some(event) => events.push(event.strip_suffix(']').unwrap().to_owned()),
                None => {
                    let close = json!(["CLOSE", "s"]).to_string();
                    self.0.send(Message::text(close)).await.unwrap();
                    return (events, serde_json::from_str(&text).unwrap());
                }
            }
        }
    }
}

/// An installation with a record and its serve.
struct Archive {
    db: TempDb,
    _folder: Folder,
    role: Role,
    addr: SocketAddr,
    /// The first second of the record.
    start: u64,
    /// What the relay serves to a client with no key.
    served: Vec<Event>,
}

/// The events of the record, each with its level and whether a relay serves it to everybody: a kind that is kept `lean`,
/// replaced versions, a deleted event that is stored whole and one that was lowered to `lean`, the request of both, and
/// a direct message.
fn record(start: u64) -> Vec<(Event, &'static str, bool)> {
    let keys = keys();
    let by = |key: usize, at: u64, kind: u16, tags: &[[&str; 2]], text: &str| {
        let tags = tags.iter().map(|t| t.map(str::to_owned).to_vec()).collect();
        signed(&keys[key], at, Kind(kind), tags, text.to_owned())
    };
    let step = 90 * DAY / u64::try_from(EVENTS + 100).unwrap();
    let mut events = Vec::new();
    for (n, i) in (0..EVENTS).zip(0u64..) {
        let kind = [1, 6, 1_111, REACTION][n % 4];
        // every tenth has the second of the one before
        let at = start + (i - u64::from(n % 10 == 9)) * step;
        let event = by(
            n % keys.len(),
            at,
            kind,
            &[["t", "nostr"]],
            &format!("text {n}"),
        );
        let is_whole = kind != REACTION;
        events.push((event, if is_whole { "full" } else { "lean" }, is_whole));
    }
    for version in 0..3 {
        let at = start + version * 20 * DAY;
        let page = by(0, at, 30_023, &[["d", "page"]], "a page");
        let profile = by(1, at + 1, 0, &[], "{}");
        events.extend([page, profile].map(|e| (e, "full", version == 2)));
    }
    let whole = by(2, start + DAY, 1, &[], "deleted, and stored whole");
    let lowered = by(2, start + 2 * DAY, 1, &[], "deleted, and lowered");
    let targets = [hex(&whole), hex(&lowered)];
    let request = by(
        2,
        start + 3 * DAY,
        5,
        &targets.each_ref().map(|id| ["e", id]),
        "",
    );
    let to = hex::encode(whole.pubkey.0);
    let message = by(3, start + 4 * DAY, 4, &[["p", &to]], "secret");
    events.extend([
        (whole, "full", true),
        (lowered, "lean", false),
        (request, "full", true),
        (message, "full", false),
    ]);
    events
}

impl Archive {
    /// The record, served with the lines `serve` of `[serve]` and `more` in the environment.
    async fn new(serve: &str, more: &[(&'static str, &str)], tokens: &str) -> Archive {
        let db = database().await;
        let start = now_s() - 91 * DAY;
        let record = record(start);
        for part in record.chunks(500) {
            let rows = part.iter().map(|(e, level, _)| {
                let tags = e.tags.iter().map(|t| format!("['{}']", t.join("', '")));
                let tags: Vec<String> = tags.collect();
                let content = if *level == "full" { &*e.content } else { "" };
                format!(
                    "({}, unhex('{}'), {}, unhex('{}'), unhex('{}'), [{}], '{content}', {}, '{level}', {INS}, {})",
                    e.kind.0,
                    hex::encode(e.pubkey.0),
                    e.created_at,
                    hex(e),
                    hex::encode(e.sig),
                    tags.join(", "),
                    e.content.len(),
                    u8::from(e.content.ends_with("lowered")),
                )
            });
            let rows: Vec<String> = rows.collect();
            let sql = format!(
                "INSERT INTO events (kind, pubkey, created_at, id, sig, tags, content, content_len, level, ins, lowered) \
                 VALUES {}",
                rows.join(", ")
            );
            run(&db, &sql).await;
        }
        let versions = "SELECT kind, pubkey, if(kind = 0, '', 'page'), max((created_at, bitNot(id))), 3 FROM events \
                        WHERE kind IN (0, 30023) GROUP BY kind, pubkey";
        run(&db, &format!("INSERT INTO current {versions}")).await;
        rebuild(&db, &ALL).await;

        let (folder, env) = installed(&db, serve).await;
        folder.write("secrets/serve_tokens", tokens);
        let (role, addr, _) = serving(&with(&env, more)).await;
        let served = record.into_iter().filter(|(.., is_served)| *is_served);
        Archive {
            db,
            _folder: folder,
            role,
            addr,
            start,
            served: served.map(|(e, ..)| e).collect(),
        }
    }

    async fn public() -> Archive {
        Archive::new(
            "access = \"public\"",
            &[],
            &format!("ops {} unlimited ops\n", ops()),
        )
        .await
    }

    async fn stop(self) {
        let (status, log) = self.role.term().await;
        assert_eq!(status.code(), Some(0), "{log}");
        assert!(!log.contains("panicked"), "{log}");
    }
}

// Property (`deploy::strfry_syncs_from_archive_relay`): strfry, which reconciles by NIP-77 and then asks for the ids that it
// lacks, gets exactly the events of its filter that the relay serves: a deleted one too, no replaced version and none that
// is stored without content. A second sync brings nothing. Source of truth: `strfry scan`, and the events signed here.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn strfry_syncs_from_archive_relay() {
    let archive = Archive::public().await;
    let strfry = Strfry::start(&[]).await;
    let url = format!("ws://{}/relay", archive.addr);
    let kinds = [0, 1, 6, REACTION, 1_111, 30_023];
    let filter = json!({ "kinds": kinds, "since": archive.start }).to_string();
    let first = strfry.sync(&url, &filter);
    let want = archive.served.iter().filter(|e| kinds.contains(&e.kind.0));
    let want = ids(want);
    assert_eq!(want.len(), EVENTS / 4 * 3 + 3, "{first}");
    let kept = strfry.keeps("{}");
    assert!(kept == want, "{} of {}: {first}", kept.len(), want.len());

    let again = strfry.sync(&url, &filter);
    let brought = |log: &str| log.contains("Need 0") || log.contains("need 0");
    assert!(brought(&again) && !brought(&first), "{first}\n{again}");
    assert_eq!(strfry.keeps("{}"), want);
    archive.stop().await;
}

/// A second installation whose one relay is `archive`, by a name that its dial guard takes.
struct Second {
    db: TempDb,
    env: Vec<(&'static str, String)>,
    proxy: Proxy,
}

impl Second {
    async fn of(archive: &Archive) -> Second {
        let to = Arc::new(Mutex::new(archive.addr.to_string()));
        let proxy = Proxy::on(RELAYS_AT, to).await;
        let db = TempDb::new().await;
        let url = format!("ws://archive.test:{}/relay", proxy.addr.port());
        let env = env(&db, &[url]);
        let (_, file) = env
            .iter()
            .find(|(name, _)| *name == "BIGBROTR_CONFIG")
            .unwrap();
        let text = fs::read_to_string(file).unwrap();
        let text = text.replacen("[collect]\n", "[collect]\nsince = \"100 days\"\n", 1);
        fs::write(file, text).unwrap();
        Second { db, env, proxy }
    }

    /// Runs collect until sessions of history that ended well cover the record up to `to`, and it wants no body more.
    async fn collected(&self, archive: &Archive, to: u64) -> Role {
        let role = Role::spawn(&self.env, &[], std::process::Stdio::null());
        let from = archive.start;
        let covered = format!(
            "SELECT toUInt64(sum(least(t_to, {to}) - greatest(t_from, {from}))) FROM sessions FINAL \
             WHERE method IN ('req', 'neg') AND status = 'ok' AND t_from < {to} AND t_to > {from}"
        );
        wait_until("history covers the record", &role, || async {
            let wanted = "SELECT count(*) FROM wanted";
            let wanted: i64 = self
                .db
                .postgres()
                .query_one(wanted, &[])
                .await
                .unwrap()
                .get(0);
            count(&self.db, &covered).await >= to - from && wanted == 0
        })
        .await;
        role
    }

    async fn stored(&self) -> BTreeSet<String> {
        let sql = "SELECT DISTINCT lower(hex(id)) FROM events";
        let ids = self.db.clickhouse().query(sql).fetch_all::<String>().await;
        ids.unwrap().into_iter().collect()
    }
}

// Property (`relay::judged_by_collect`): the collector that judges every other relay finds nothing wrong with this one. Its
// probe gives the class `nip77` and no flag of refused broad filters; no session ends `violation` or `inconsistent`; by
// `REQ`, NIP-77 and live it gets exactly the events that a `REQ` to the relay serves, among them a deleted one and one
// that arrives while it runs, and none that is hidden, which it does not call missing either. A second run whose sessions
// are gone (`relay::second_run_downloads_nothing`) compares all of it by NIP-77 again and asks for no body but those of its
// samples. Source of truth: the events signed here, the answer of `REQ`, and the rows of the second installation.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn judged_by_collect() {
    let archive = Archive::public().await;
    let net = replay(1, Vec::new(), Rate::off()).await;
    // the collector of the first installation, which brings what is new
    let first = Role::start(&archive.db, &urls(&net));
    let second = Second::of(&archive).await;
    let to = archive.served.iter().map(|e| e.created_at).max().unwrap() + 1;
    let role = second.collected(&archive, to).await;
    let mut want = ids(&archive.served);

    let mut client = Ws::open(archive.addr).await;
    let mut asked = BTreeSet::new();
    let mut until = to;
    loop {
        let page = json!({ "since": archive.start, "until": until, "limit": 500 });
        let (events, end) = client.req(&page).await;
        let events = events
            .iter()
            .map(|e| bigbrotr_core::parse(e.as_bytes()).unwrap().event);
        let events: Vec<Event> = events.collect();
        until = events.last().map_or(until, |e| e.created_at);
        asked.extend(ids(&events));
        if end[2] == json!(["finish"]) {
            break;
        }
    }
    assert!(asked == want, "{} of {}", asked.len(), want.len());
    let stored = second.stored().await;
    assert!(
        stored == want,
        "{} of {}: {}",
        stored.len(),
        want.len(),
        role.log()
    );

    wait_until("both collectors read live", &role, || async {
        let live = "SELECT count() FROM sessions FINAL WHERE method = 'live'";
        count(&archive.db, live).await > 0 && count(&second.db, live).await > 0
    })
    .await;
    let news = signed(&keys()[5], now_s(), Kind(1), Vec::new(), "news".to_owned());
    net.publish(0, news.clone());
    let came = format!(
        "SELECT count() FROM sightings WHERE method = 'live' AND id = unhex('{}')",
        hex(&news)
    );
    wait_until("the new event comes live", &role, || async {
        count(&second.db, &came).await == 1
    })
    .await;
    want.insert(hex(&news));

    let faults = "SELECT count() FROM sessions FINAL WHERE status IN ('violation', 'inconsistent') OR missing > 0 \
                  OR notEmpty(rejected)";
    let said =
        "SELECT class, page, broad_filters_refused, auth_required, last_error FROM relay_status";
    let row = second.db.postgres().query_one(said, &[]).await.unwrap();
    let (class, page): (Option<String>, Option<i32>) = (row.get(0), row.get(1));
    assert_eq!(class.as_deref(), Some("nip77"));
    assert!(page.is_none_or(|page| page == 500), "{page:?}");
    assert_eq!(
        (row.get::<_, Option<bool>>(2), row.get::<_, Option<bool>>(3)),
        (Some(false), Some(false))
    );
    let (status, log) = role.term().await;
    assert_eq!(status.code(), Some(0), "{log}");
    assert_eq!(count(&second.db, faults).await, 0, "{log}");
    let of_neg = "SELECT count() FROM sessions FINAL WHERE method = 'neg' AND status = 'ok' AND remote_ids > 0";
    assert!(count(&second.db, of_neg).await > 0, "{log}");
    assert_eq!(second.stored().await, want);

    let rows = "SELECT count() FROM events";
    let before = count(&second.db, rows).await;
    run(&second.db, "TRUNCATE TABLE sessions").await;
    let role = second.collected(&archive, to).await;
    let (status, log) = role.term().await;
    assert_eq!(status.code(), Some(0), "{log}");
    assert_eq!(count(&second.db, faults).await, 0, "{log}");
    assert_eq!(count(&second.db, rows).await, before, "{log}");
    let compared = "SELECT toUInt64(sum(remote_ids)) FROM sessions FINAL WHERE method = 'neg' AND status = 'ok'";
    assert!(count(&second.db, compared).await >= u64::try_from(archive.served.len()).unwrap());
    // the samples of a session are 20 bodies of each side
    let bytes = "SELECT toUInt64(sum(bytes)) FROM sessions FINAL WHERE method IN ('req', 'neg')";
    let bodies: usize = archive.served.iter().map(|e| e.to_json().len()).sum();
    let read = count(&second.db, bytes).await;
    assert!(
        read < u64::try_from(bodies / 4).unwrap(),
        "{read} of {bodies}"
    );
    drop(second.proxy);
    assert_eq!(first.term().await.0.code(), Some(0));
    archive.stop().await;
}

/// `nak`, the service of compose.yaml, with `args`: its output, without the lines on what it does.
fn nak(args: &[&str]) -> Output {
    let file = concat!(env!("CARGO_MANIFEST_DIR"), "/../../compose.yaml");
    Command::new("docker")
        .args([
            "compose",
            "-p",
            &bigbrotr_store::testkit::fresh_name(),
            "-f",
            file,
        ])
        .args(["run", "--rm", "-T", "--interactive=false", "nak"])
        .args(args)
        .output()
        .unwrap()
}

/// The ids of the events that `nak` printed, one JSON object on a line.
fn printed(out: &Output) -> Vec<String> {
    let text = String::from_utf8(out.stdout.clone()).unwrap();
    let ids = text.lines().filter_map(|line| {
        let event: Value = serde_json::from_str(line).ok()?;
        Some(event["id"].as_str()?.to_owned())
    });
    ids.collect()
}

// Property (`relay::nak_reads_it`): nak reads the relay as any other one: `req` with a `limit` gives the newest events,
// each with a good signature, `count` their number, and its NIP-77 the ids; on a private installation it gets nothing
// before it has proved the key that the tokens file lists, and then the same events. Source of truth: the events signed
// here, by hand and by the SQL of this test.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn nak_reads_it() {
    let archive = Archive::public().await;
    let url = format!("ws://{}/relay", archive.addr);
    let mut notes: Vec<&Event> = archive.served.iter().filter(|e| e.kind.0 == 1).collect();
    notes.sort_by_key(|e| (std::cmp::Reverse(e.created_at), e.id));
    let newest: Vec<String> = notes.iter().take(20).map(|e| hex(e)).collect();
    let out = nak(&["req", "-k", "1", "-l", "20", &url]);
    assert_eq!(printed(&out), newest, "{out:?}");
    let stored = "SELECT count() FROM events FINAL WHERE kind = 1 AND level = 'full'";
    assert_eq!(
        count(&archive.db, stored).await,
        u64::try_from(notes.len()).unwrap()
    );
    let out = nak(&["count", "-k", "1", &url]);
    let said = String::from_utf8_lossy(&out.stdout);
    assert!(said.contains(&notes.len().to_string()), "{out:?}");
    let out = nak(&["req", "--ids-only", "-k", "30023", "-k", "0", &url]);
    let said = String::from_utf8_lossy(&out.stdout);
    let current = archive
        .served
        .iter()
        .filter(|e| [0, 30_023].contains(&e.kind.0));
    let listed: BTreeSet<String> = said.split_whitespace().map(str::to_owned).collect();
    assert_eq!(listed, ids(current), "{out:?}");
    archive.stop().await;

    let at = closed_port();
    let secret = "07".repeat(32);
    let key = bigbrotr_core::sign::Signer::from_secret([7; 32])
        .unwrap()
        .public_key();
    let npub = bigbrotr_core::nip19::encode(&bigbrotr_core::nip19::Input::Author(key));
    let private = Archive::new(
        &format!("url = \"ws://archive.test:{at}/relay\""),
        &[("BIGBROTR_LISTEN", &format!("127.0.0.1:{at}"))],
        &format!("ops {} unlimited ops {npub}\n", ops()),
    )
    .await;
    let url = format!("ws://archive.test:{at}/relay");
    let out = nak(&["req", "-k", "1", "-l", "20", &url]);
    assert_eq!(printed(&out), [""; 0], "{out:?}");
    let out = nak(&[
        "req", "--auth", "--sec", &secret, "-k", "1", "-l", "20", &url,
    ]);
    let got: BTreeSet<String> = printed(&out).into_iter().collect();
    let mut notes: Vec<&Event> = private.served.iter().filter(|e| e.kind.0 == 1).collect();
    notes.sort_by_key(|e| (std::cmp::Reverse(e.created_at), e.id));
    assert_eq!(got, ids(notes.into_iter().take(20)), "{out:?}");
    private.stop().await;
}
