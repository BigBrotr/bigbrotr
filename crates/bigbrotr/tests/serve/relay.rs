//! The archive relay against clients that this project did not write, and against its own collector, the strictest of all
//! (docs/spec/api.md#archive-relay): `serve` as a process, on a record that this module writes.

use std::collections::BTreeSet;
use std::fs;
use std::net::SocketAddr;
use std::process::{Command, Output, Stdio};
use std::sync::{Arc, Mutex};
use std::time::{SystemTime, UNIX_EPOCH};

use bigbrotr_core::url::canonical;
use bigbrotr_core::{Class, Event, Kind};
use bigbrotr_replay::Rate;
use bigbrotr_replay::fixtures::{keys, signed};
use bigbrotr_replay::tap::{Play, Tap, Up};
use bigbrotr_store::pg::Probe;
use bigbrotr_store::testkit::TempDb;
use futures_util::{SinkExt, StreamExt};
use serde_json::{Value, json};
use tokio::net::TcpStream;
use tokio_tungstenite::tungstenite::Message;
use tokio_tungstenite::{WebSocketStream, client_async};

use super::common::closed_port;
use super::common::history::{days_of_last_month, read_down_to};
use super::common::proxy::Proxy;
use super::common::role::{Collect as Role, RELAYS_AT, count, env, replay, urls, wait_until};
use super::common::strfry::Strfry;
use super::rows::{ALL, INS, database, rebuild, run};
use super::{Folder, installed, ops, serving, with};

const HOUR: u64 = 3_600;
const DAY: u64 = 24 * HOUR;
/// The notes, reposts, comments and reactions of the record, over two days of one month.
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
    /// The first second of the two days of the record, and its date.
    start: u64,
    since: String,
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
    let step = 2 * DAY / u64::try_from(EVENTS + 100).unwrap();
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
        let at = start + version * 20 * HOUR;
        let page = by(0, at, 30_023, &[["d", "page"]], "a page");
        let profile = by(1, at + 1, 0, &[], "{}");
        events.extend([page, profile].map(|e| (e, "full", version == 2)));
    }
    let whole = by(2, start + HOUR, 1, &[], "deleted, and stored whole");
    let lowered = by(2, start + 2 * HOUR, 1, &[], "deleted, and lowered");
    let targets = [hex(&whole), hex(&lowered)];
    let request = by(
        2,
        start + 3 * HOUR,
        5,
        &targets.each_ref().map(|id| ["e", id]),
        "",
    );
    let to = hex::encode(whole.pubkey.0);
    let message = by(3, start + 4 * HOUR, 4, &[["p", &to]], "secret");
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
        db.make_views().await;
        let (start, since) = days_of_last_month(&db).await;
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
            since,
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

/// A second installation that reads the relay of `archive` under one name or two: its own probe finds the class of the
/// first, so it reads that one by NIP-77; the second is `paged` in its registry, so it reads the same events by `REQ`.
struct Second {
    db: TempDb,
    urls: [String; 2],
    relays: Vec<u32>,
    /// The ids that the relay was asked for by id, as a tap in front of it read them.
    asked: Arc<Mutex<BTreeSet<String>>>,
    _proxy: Proxy,
}

/// The ids that a text frame of a client asks by id.
fn by_id(text: &str) -> Vec<String> {
    let message: Vec<Value> = serde_json::from_str(text).unwrap();
    let filters = message.iter().skip(2).filter(|_| message[0] == "REQ");
    let ids = filters.filter_map(|filter| filter["ids"].as_array());
    ids.flatten()
        .map(|id| id.as_str().unwrap().to_owned())
        .collect()
}

impl Second {
    async fn of(archive: &Archive) -> Second {
        let asked = Arc::new(Mutex::new(BTreeSet::new()));
        let log = Arc::clone(&asked);
        let play = Play {
            up: Box::new(move |text| {
                log.lock().unwrap().extend(by_id(text));
                Up::Pass(text.to_owned())
            }),
            ..Play::pass()
        };
        let tap = Tap::play(archive.addr, play).await;
        let to = Arc::new(Mutex::new(tap.addr.to_string()));
        let proxy = Proxy::on(RELAYS_AT, to).await;
        let port = proxy.addr.port();
        Second {
            db: TempDb::with_views().await,
            urls: ["probed", "paged"].map(|name| format!("ws://{name}.test:{port}/relay")),
            relays: Vec::new(),
            asked,
            _proxy: proxy,
        }
    }

    /// Runs collect with the first `names` names until a session of each that ended well holds the record, and the body of
    /// each id that it asked the relay for is here. Only the first name is asked by id.
    async fn collected(&mut self, archive: &Archive, names: usize) -> Role {
        for url in &self.urls[self.relays.len()..names] {
            let url = canonical(url).unwrap();
            let relay = self.db.store().relay_id(&url, "operator").await.unwrap();
            if url.host() == "paged.test" {
                let now = SystemTime::now();
                let paged = Probe {
                    class: Some(Class::Paged),
                    probed_at: Some(now),
                    auth_required: Some(false),
                    broad_filters_refused: None,
                    history_filter: None,
                };
                self.db
                    .store()
                    .write_probe(relay, now, &paged)
                    .await
                    .unwrap();
            }
            self.relays.push(relay.0);
        }
        let env = env(&self.db, &self.urls[..names]);
        let (_, file) = env
            .iter()
            .find(|(name, _)| *name == "BIGBROTR_CONFIG")
            .unwrap();
        let since = format!("[collect]\nsince = \"{}\"\n", archive.since);
        let text = fs::read_to_string(file).unwrap();
        fs::write(file, text.replacen("[collect]\n", &since, 1)).unwrap();

        let (from, to) = (archive.start, archive.start + 2 * DAY);
        read_down_to(&self.db, &self.relays, to).await;
        let role = Role::spawn(&env, &["-v"], Stdio::null());
        let covered = format!(
            "SELECT count() FROM (SELECT relay FROM sessions FINAL WHERE method IN ('req', 'neg') AND status = 'ok' \
             AND t_from < {to} AND t_to > {from} GROUP BY relay \
             HAVING sum(least(t_to, {to}) - greatest(t_from, {from})) = {})",
            to - from
        );
        let names = u64::try_from(names).unwrap();
        wait_until("history holds the record", &role, || async {
            count(&self.db, &covered).await == names && {
                let asked = self.asked.lock().unwrap().clone();
                asked.is_subset(&self.sighted(self.relays[0]).await)
            }
        })
        .await;
        role
    }

    /// The ids of the record that the relay with this number has a sighting of.
    async fn sighted(&self, relay: u32) -> BTreeSet<String> {
        let sql = "SELECT DISTINCT lower(hex(id)) FROM sightings WHERE relay = ?";
        let ids = self.db.clickhouse().query(sql).bind(relay);
        ids.fetch_all::<String>()
            .await
            .unwrap()
            .into_iter()
            .collect()
    }

    /// The sessions of history that hold a fault of the relay.
    async fn faults(&self) -> u64 {
        let sql = "SELECT count() FROM sessions FINAL WHERE status IN ('violation', 'inconsistent') OR missing > 0 \
                   OR missing_known > 0 OR notEmpty(rejected)";
        count(&self.db, sql).await
    }
}

/// Every event that the relay gives to `REQ`s of 500 between two seconds, page after page.
async fn asked(client: &mut Ws, since: u64, mut until: u64) -> BTreeSet<String> {
    let mut all = BTreeSet::new();
    loop {
        let page = json!({ "since": since, "until": until, "limit": 500 });
        let (events, end) = client.req(&page).await;
        for event in &events {
            let event = bigbrotr_core::parse(event.as_bytes()).unwrap().event;
            until = event.created_at;
            all.insert(hex(&event));
        }
        if end[2] == json!(["finish"]) {
            return all;
        }
    }
}

// Property (`relay::judged_by_collect`): the collector that judges every other relay finds nothing wrong with this one. Its
// probe gives the class `nip77` and no flag of refused broad filters, and a page is 500 events; no session ends `violation`
// or `inconsistent`, and none misses or rejects an event. By NIP-77 alone, by `REQ` and live it gets exactly the events that
// a `REQ` to the relay serves: a deleted one and one that arrives meanwhile too, and none that is hidden.
// Property (`relay::second_run_downloads_nothing`): in the first run NIP-77 brings most of the record, by its ids; in a
// second run on the same volumes, with the sessions gone, NIP-77 compares every event again and the relay is asked for no
// body of the record.
// Source of truth: the events signed here, the answers to `REQ`, the requests that a tap in front of the relay read, and
// the rows of the second installation.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn judged_by_collect() {
    let archive = Archive::public().await;
    let mut want = ids(&archive.served);
    let mut client = Ws::open(archive.addr).await;
    let asked = asked(&mut client, archive.start, archive.start + 2 * DAY).await;
    assert!(asked == want, "{} of {}", asked.len(), want.len());

    let mut second = Second::of(&archive).await;
    let role = second.collected(&archive, 1).await;
    let (status, log) = role.term().await;
    assert_eq!(status.code(), Some(0), "{log}");
    assert_eq!(second.faults().await, 0, "{log}");
    let got = second.sighted(second.relays[0]).await;
    assert!(got == want, "{} of {}: {log}", got.len(), want.len());
    // the probe brings some bodies before
    let bodies = std::mem::take(&mut *second.asked.lock().unwrap());
    assert!(bodies.len() > want.len() / 2, "{}", bodies.len());

    run(&second.db, "TRUNCATE TABLE sessions").await;
    // the collector of the first installation, which brings what is new
    let net = replay(1, Vec::new(), Rate::off()).await;
    let first = Role::start(&archive.db, &urls(&net));
    let role = second.collected(&archive, 2).await;
    wait_until("both collectors read live", &role, || async {
        let live = "SELECT uniqExact(relay) FROM sessions FINAL WHERE method = 'live'";
        count(&archive.db, live).await == 1 && count(&second.db, live).await == 2
    })
    .await;
    let news = signed(&keys()[5], now_s(), Kind(1), Vec::new(), "news".to_owned());
    net.publish(0, news.clone());
    let came = format!(
        "SELECT uniqExact(relay) FROM sightings WHERE method = 'live' AND id = unhex('{}')",
        hex(&news)
    );
    wait_until("the new event comes live", &role, || async {
        count(&second.db, &came).await == 2
    })
    .await;
    want.insert(hex(&news));
    let (status, log) = role.term().await;
    assert_eq!(status.code(), Some(0), "{log}");
    assert_eq!(second.faults().await, 0, "{log}");
    for relay in &second.relays {
        let got = second.sighted(*relay).await;
        assert!(got == want, "{} of {}: {log}", got.len(), want.len());
    }
    let bodies = second.asked.lock().unwrap().clone();
    let again: Vec<String> = (ids(&archive.served).intersection(&bodies).cloned()).collect();
    assert_eq!(again, [""; 0], "{log}");
    let compared = format!(
        "SELECT toUInt64(sum(remote_ids)) FROM sessions FINAL WHERE method = 'neg' AND t_from >= {} AND t_to <= {}",
        archive.start,
        archive.start + 2 * DAY
    );
    let compared = count(&second.db, &compared).await;
    assert_eq!(compared, u64::try_from(archive.served.len()).unwrap());

    let said =
        "SELECT class, page, broad_filters_refused, auth_required FROM relay_status ORDER BY relay";
    let rows = second.db.postgres().query(said, &[]).await.unwrap();
    let class = |i: usize| rows[i].get::<_, Option<String>>(0);
    assert_eq!(
        (class(0).as_deref(), class(1).as_deref()),
        (Some("nip77"), Some("paged"))
    );
    let page = rows[1].get::<_, Option<i32>>(1);
    assert_eq!(page, Some(500), "the walk by REQ met the limit of a page");
    let flags = [2, 3].map(|column| rows[0].get::<_, Option<bool>>(column));
    assert_eq!(flags, [Some(false); 2]);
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

// Property (`relay::nak_reads_it`): nak reads the relay as any other one: `req` with a `limit` gives the newest events, in
// an order of nak and each with a good signature; the relay sends the same ones newest first, of one second the lower id
// first; `count` gives their number, and its NIP-77 the ids; on a private installation it gets nothing before it has
// proved the key that the tokens file lists, and then the same events. Source of truth: the events signed here, by hand
// and by the SQL of this test, and NIP-01, which gives the order of a relay and none of a client.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn nak_reads_it() {
    let archive = Archive::public().await;
    let url = format!("ws://{}/relay", archive.addr);
    let mut notes: Vec<&Event> = archive.served.iter().filter(|e| e.kind.0 == 1).collect();
    notes.sort_by_key(|e| (std::cmp::Reverse(e.created_at), e.id));
    let newest = &notes[..20];
    let out = nak(&["req", "-k", "1", "-l", "20", &url]);
    let got = printed(&out);
    assert_eq!(got.len(), 20, "{out:?}");
    let got: BTreeSet<String> = got.into_iter().collect();
    assert_eq!(got, ids(newest.iter().copied()), "{out:?}");
    let filter = json!({ "kinds": [1], "limit": 20 });
    let (sent, _) = Ws::open(archive.addr).await.req(&filter).await;
    let sent = sent.iter().map(|event| {
        let event: Value = serde_json::from_str(event).unwrap();
        event["id"].as_str().unwrap().to_owned()
    });
    let newest: Vec<String> = newest.iter().map(|e| hex(e)).collect();
    assert_eq!(sent.collect::<Vec<_>>(), newest);
    let stored = "SELECT count() FROM events FINAL WHERE kind = 1 AND level = 'full'";
    assert_eq!(
        count(&archive.db, stored).await,
        u64::try_from(notes.len()).unwrap()
    );
    let out = nak(&["count", "-k", "1", &url]);
    let said = String::from_utf8_lossy(&out.stderr);
    assert!(
        said.trim_end()
            .ends_with(&format!("{url}: {}", notes.len())),
        "{out:?}"
    );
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
