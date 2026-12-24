//! `candidates`: the URLs of the first list for `bigbrotr relay add --file` (docs/spec/census.md#seeds-first): what the
//! record of an installation names, its kind 30166 events and its registry, with no request to a relay; or the `d` tags of
//! the public NIP-66 feed, read once; and the relay lists the project holds (the test corpus through
//! `gates/corpus/relays.sh`). Each in canonical form by the URL rules v1 of core, once.

use std::collections::{BTreeMap, BTreeSet, HashSet};
use std::path::PathBuf;
use std::time::Duration;

use futures_util::{SinkExt, StreamExt};
use serde_json::{Value, json};
use tokio::time::{Instant, timeout, timeout_at};
use tokio_tungstenite::tungstenite::Message;
use tokio_tungstenite::tungstenite::client::IntoClientRequest;
use tokio_tungstenite::tungstenite::http::HeaderValue;
use tokio_tungstenite::tungstenite::protocol::WebSocketConfig;

use crate::file;
use crate::installation::{Installation, Monitored, d_tags};

/// The staging installation of the project (docs/spec/deploy.md#staging).
pub const STAGING: &str = "/data/staging";
/// The relays that nostr.watch, applesauce and Amethyst read the feed from.
const FEED: [&str; 3] = [
    "wss://relay.nostr.watch",
    "wss://relaypag.es",
    "wss://monitorlizard.nostr1.com",
];
/// A generic name: the tool is not an installation.
const AGENT: &str = "seeds-candidates";
const OPEN_TIMEOUT: Duration = Duration::from_secs(15);
/// relay.nostr.watch took over 30 s for its 19th page; a whole read of it took 4 min (measured 2026-12-15).
const PAGE_TIMEOUT: Duration = Duration::from_secs(120);
const PAGE: u64 = 500;
/// 100,000 events of one relay at most: a feed that has more is not read whole, and the run fails.
const PAGES: usize = 200;
/// The largest message taken from a feed relay. One 30166 of the census is about 2 KB (docs/spec/nip66.md).
const MAX_MESSAGE: usize = 1 << 20;

#[derive(clap::Args)]
pub struct Args {
    /// The file to write: `# date: YYYY-MM-DD`, then one canonical URL per line, sorted
    #[arg(long, required_unless_present = "self_test")]
    out: Option<PathBuf>,
    /// The folder of an installation: the relays that its record names, read with its own program and with no request to
    /// a relay. The default is /data/staging, when neither --feed nor --list is given
    #[arg(long, value_name = "DIR", conflicts_with = "feed")]
    installation: Option<PathBuf>,
    /// The public NIP-66 feed in place of an installation: these relays of it, or with no URL relay.nostr.watch,
    /// relaypag.es and monitorlizard.nostr1.com. Each is one connection: the few-connections case of the row "A probe of
    /// live relays" of DECISIONS.md
    #[arg(long, value_name = "URL", num_args = 0..)]
    feed: Option<Vec<String>>,
    /// A file of relay URLs, one per line (`#` lines and blank lines skipped), repeatable; for the test corpus the
    /// output of gates/corpus/relays.sh
    #[arg(long = "list", value_name = "FILE")]
    lists: Vec<PathBuf>,
    /// The kind 30166 events read: those of the last N seconds
    #[arg(long, default_value_t = 86_400)]
    since_s: u64,
    /// Run the offline self-test: the fixture lists and a fake feed relay on 127.0.0.1
    #[arg(long)]
    self_test: bool,
}

pub async fn run(args: Args) -> Result<String, String> {
    if args.self_test {
        return self_test().await;
    }
    let out = args.out.ok_or("--out is needed")?;
    let since = file::now_s().saturating_sub(args.since_s);
    let mut raw = Vec::new();
    let installation = match (args.installation, &args.feed) {
        (None, None) if args.lists.is_empty() => Some(PathBuf::from(STAGING)),
        (dir, _) => dir,
    };
    if let Some(dir) = installation {
        let ways = "Wait until it collected some, look further back with --since-s, or read the public feed, which asks \
                    its relays: --feed";
        raw.extend(recorded(&Installation::at(&dir)?, since, ways)?);
    }
    if let Some(named) = args.feed {
        let feed = match named.is_empty() {
            true => FEED.map(str::to_owned).to_vec(),
            false => named,
        };
        for relay in &feed {
            let read = read_feed(relay, since).await;
            raw.extend(read.map_err(|e| format!("feed {relay}: {e}"))?);
        }
    }
    for list in &args.lists {
        raw.extend(read_list(list)?);
    }
    write(&out, &raw, file::now_s())
}

/// The relays that the record of an installation names: those of the kind 30166 events since `since`, and the registry.
/// With no such event the registry alone brings nothing that the installation does not know: an error, with the `ways`
/// forward.
pub fn recorded(
    installation: &Installation,
    since: u64,
    ways: &str,
) -> Result<Vec<String>, String> {
    let mut urls = match installation.monitored(since)? {
        Monitored::Relays(urls) => urls,
        Monitored::None(why) => return Err(format!("{why}. {ways}")),
    };
    urls.extend(installation.relays()?);
    Ok(urls)
}

/// The lines of a list file that are not blank and not a `#` comment.
fn read_list(path: &PathBuf) -> Result<Vec<String>, String> {
    let text =
        std::fs::read_to_string(path).map_err(|e| format!("read {}: {e}", path.display()))?;
    Ok(text
        .lines()
        .map(str::trim)
        .filter(|l| !l.is_empty() && !l.starts_with('#'))
        .map(str::to_owned)
        .collect())
}

/// Each URL in canonical form, once, sorted; the URLs that the rules refuse, counted by reason. A URL with a secret path
/// (URL rule R11) is never published, so it can come on no list: it is left out here.
fn canonical_set(raw: &[String]) -> (BTreeSet<String>, BTreeMap<String, usize>) {
    let mut urls = BTreeSet::new();
    let mut refused = BTreeMap::new();
    for r in raw {
        match bigbrotr_core::url::canonical(r) {
            Ok(u) if u.secret_path() => *refused.entry("secret path".to_owned()).or_insert(0) += 1,
            Ok(u) => {
                urls.insert(u.as_str().to_owned());
            }
            Err(e) => *refused.entry(e.to_string()).or_insert(0) += 1,
        }
    }
    (urls, refused)
}

/// Writes the file and returns the summary line; with no URL that can be a candidate it writes nothing and says why. The
/// URLs are never printed: they are the texts of strangers.
pub fn write(out: &std::path::Path, raw: &[String], now: u64) -> Result<String, String> {
    let (urls, refused) = canonical_set(raw);
    let reasons: Vec<String> = refused.iter().map(|(r, n)| format!("{r} {n}")).collect();
    let n = refused.values().sum::<usize>();
    let why = if n == 0 {
        String::new()
    } else {
        format!(" ({})", reasons.join(" · "))
    };
    if urls.is_empty() {
        return Err(format!(
            "no candidate, so nothing was written: {} read, {n} refused{why}",
            raw.len()
        ));
    }
    let mut text = format!("# date: {}\n", file::date(now));
    for u in &urls {
        text.push_str(u);
        text.push('\n');
    }
    file::replace_text(out, &text)?;
    Ok(format!(
        "candidates: {} read, {} written, {n} refused{why}",
        raw.len(),
        urls.len()
    ))
}

/// The `d` values of the kind 30166 events of one feed relay since `since`, walked back with `until`. The relay's
/// texts are data: an error names what happened, never what the relay wrote. A second that holds more events than
/// the relay gives in one page is walked once; the events of it past that page are not read.
///
/// Each page is a subscription of its own, with a CLOSE after its EOSE: a relay goes on with new events until the CLOSE
/// comes, and none of them counts in the page after it.
async fn read_feed(relay: &str, since: u64) -> Result<Vec<String>, String> {
    let mut request = relay
        .into_client_request()
        .map_err(|_| "not a WebSocket URL".to_owned())?;
    request
        .headers_mut()
        .insert("User-Agent", HeaderValue::from_static(AGENT));
    let config = WebSocketConfig::default()
        .max_message_size(Some(MAX_MESSAGE))
        .max_frame_size(Some(MAX_MESSAGE));
    let (mut ws, _) = timeout(
        OPEN_TIMEOUT,
        tokio_tungstenite::connect_async_with_config(request, Some(config), false),
    )
    .await
    .map_err(|_| "open timed out".to_owned())?
    .map_err(|e| format!("open: {}", kind_of(&e)))?;

    let mut seen = HashSet::new();
    let mut urls = Vec::new();
    let mut until: Option<u64> = None;
    for page in 0..PAGES {
        let mut filter = json!({"kinds": [30166], "since": since, "limit": PAGE});
        if let Some(u) = until {
            filter["until"] = u.into();
        }
        let id = format!("seeds-{}", page + 1);
        ws.send(Message::text(json!(["REQ", id, filter]).to_string()))
            .await
            .map_err(|e| format!("send: {}", kind_of(&e)))?;
        let deadline = Instant::now() + PAGE_TIMEOUT;
        let (mut oldest, mut new, mut got) = (None::<u64>, 0usize, 0u64);
        loop {
            let text = match timeout_at(deadline, ws.next()).await {
                Err(_) => {
                    return Err(format!(
                        "no EOSE within the page timeout, page {} after {} events",
                        page + 1,
                        seen.len()
                    ));
                }
                Ok(None | Some(Ok(Message::Close(_)))) => {
                    return Err("the relay closed the connection".to_owned());
                }
                Ok(Some(Err(e))) => return Err(format!("read: {}", kind_of(&e))),
                Ok(Some(Ok(Message::Text(t)))) => t,
                Ok(Some(Ok(_))) => continue,
            };
            // A message that is not JSON, a NOTICE, anything of a subscription that ended: skipped.
            let Ok(v) = serde_json::from_str::<Value>(text.as_str()) else {
                continue;
            };
            if v[1] != id.as_str() {
                continue;
            }
            match v[0].as_str() {
                Some("EVENT") => {
                    // A relay that sends more than the limit asked is hostile: the memory of a page stays bounded.
                    got += 1;
                    if got > PAGE {
                        return Err(format!("more than {PAGE} events in page {}", page + 1));
                    }
                    let e = &v[2];
                    let (Some(id), Some(at)) = (e["id"].as_str(), e["created_at"].as_u64()) else {
                        continue;
                    };
                    if e["kind"].as_u64() != Some(30166) {
                        continue;
                    }
                    oldest = Some(oldest.map_or(at, |o| o.min(at)));
                    if seen.insert(id.to_owned()) {
                        new += 1;
                        urls.extend(d_tags(e));
                    }
                }
                Some("EOSE") => break,
                Some("CLOSED") => {
                    return Err("the relay closed the subscription".to_owned());
                }
                _ => {}
            }
        }
        ws.send(Message::text(json!(["CLOSE", id]).to_string()))
            .await
            .map_err(|e| format!("send: {}", kind_of(&e)))?;
        let Some(o) = oldest.filter(|&o| o >= since && o > 0) else {
            // The relay hears the end: a connection that is only dropped can take the last CLOSE with it.
            let _ = ws.close(None).await;
            let _ = timeout(OPEN_TIMEOUT, async {
                while let Some(Ok(_)) = ws.next().await {}
            })
            .await;
            return Ok(urls);
        };
        // `until` is inclusive: the next page starts at the oldest second, or below it when the page gave no new
        // event or stayed in one second, so that every page moves back.
        until = Some(if new == 0 || until == Some(o) {
            o - 1
        } else {
            o
        });
    }
    Err(format!("more than {PAGES} pages"))
}

/// What failed, without the relay's text.
fn kind_of(e: &tokio_tungstenite::tungstenite::Error) -> &'static str {
    use tokio_tungstenite::tungstenite::Error as E;
    match e {
        E::Capacity(_) => "a message over the size limit",
        E::Http(_) => "an HTTP answer other than 101",
        E::Io(_) => "a network error",
        E::Tls(_) => "a TLS error",
        E::Protocol(_) => "a WebSocket protocol error",
        _ => "a WebSocket error",
    }
}

/// The offline self-test: the fixture lists and a fake feed relay on 127.0.0.1 give each URL once in canonical form
/// and drop what the URL rules v1 refuse; a feed relay that sends a message over the size limit fails the run, and
/// the old file stays whole; so does one that sends more events in one page than the limit asks.
async fn self_test() -> Result<String, String> {
    let dir = file::scratch("candidates")?;
    let list = dir.join("list.txt");
    let long = format!("wss://long.example/{}", "a".repeat(2100));
    let lines = [
        "# a comment line",
        "",
        "WSS://Relay.Example.COM",
        "wss://relay.example.com/",
        "wss://relay.example.com:443",
        "  wss://relay.example.com  ",
        "ws://relay.example.com",
        "wss://b.example//nostr/./v1/",
        "wss://b.example/nostr/v1?token=abc#x",
        "https://relay.example.com",
        "wss://192.168.1.20:4848",
        "wss://localhost:7777",
        "wss://alice:secret@relay.example.com",
        "ws://abc.onion",
        "wss://relay.example.com:99999",
        "not a url",
        long.as_str(),
        "wss://k.example/4f1c8e0b7a2d9c3e5f6a1b8c7d0e9f2a3b4c5d6e7f8091a2b3c4d5e6f708192a",
    ];
    std::fs::write(&list, lines.join("\n")).map_err(|e| e.to_string())?;

    // The fake feed: kind 30166 events over three pages of at most 2 events, with the hostile messages of a feed.
    let events = vec![
        event(
            "01",
            300,
            30166,
            &["wss://c.example/", "wss://relay.example.com"],
        ),
        event("02", 250, 30166, &["wss://[2001:db8::1]"]),
        event("03", 200, 30166, &["wss://d.example"]),
        event("04", 200, 1, &["wss://kind1.example"]),
        event(
            "05",
            150,
            30166,
            &["ftp://e.example", "wss://f.example:7777/"],
        ),
        event("06", 50, 30166, &["wss://too-old.example"]),
    ];
    let (feed, _server) = fake_relay(events, Fake::Pages).await?;
    let raw = {
        let mut r = read_feed(&feed, 100).await?;
        r.extend(read_list(&list)?);
        r
    };
    let out = dir.join("candidates.txt");
    let summary = write(&out, &raw, 1_800_000_000)?;
    let want = "# date: 2027-01-15\n\
                ws://relay.example.com\n\
                wss://b.example/nostr/v1\n\
                wss://c.example\n\
                wss://d.example\n\
                wss://f.example:7777\n\
                wss://relay.example.com\n";
    let got = std::fs::read_to_string(&out).map_err(|e| e.to_string())?;
    if got != want {
        return Err(format!(
            "candidates self-test: the file is\n{got}want\n{want}"
        ));
    }
    // Refused, of the list: https, 192.168, localhost, userinfo, onion, port, not a URL, too long, and a secret path; of
    // the feed: ftp and the documentation address 2001:db8::1.
    if !summary.contains(" 11 refused (") || !summary.contains("secret path 1") {
        return Err(format!("candidates self-test: {summary}"));
    }

    // A feed relay that sends a message over the size limit: the run fails and writes nothing.
    let (big, _server) = fake_relay(Vec::new(), Fake::Big).await?;
    match read_feed(&big, 0).await {
        Err(e) if e.contains("size limit") => {}
        other => {
            return Err(format!(
                "candidates self-test: an oversized message gave {other:?}"
            ));
        }
    }
    // A feed relay that streams distinct events past the limit of the page: the run fails and writes nothing.
    let (flood, _server) = fake_relay(Vec::new(), Fake::Flood).await?;
    match read_feed(&flood, 0).await {
        Err(e) if e.contains(&format!("more than {PAGE} events in page 1")) => {}
        other => {
            return Err(format!(
                "candidates self-test: a flood of events gave {other:?}"
            ));
        }
    }
    // A feed of two full pages whose relay sends new events after each EOSE and after the next REQ: each page is read
    // whole, no event of a page that ended counts in the next one, and each subscription gets its CLOSE.
    let two: Vec<Value> = (0..2 * PAGE)
        .map(|n| {
            event(
                &format!("{n:x}"),
                1_000 + n,
                30166,
                &[&format!("wss://r{n}.example")],
            )
        })
        .collect();
    let (live, server) = fake_relay(two, Fake::Live).await?;
    let read = read_feed(&live, 0)
        .await
        .map_err(|e| format!("candidates self-test: a feed with new events gave: {e}"))?;
    let urls: HashSet<&str> = read.iter().map(String::as_str).collect();
    if read.len() != urls.len()
        || urls.len() as u64 != 2 * PAGE
        || urls.contains("wss://new.example")
    {
        return Err(format!(
            "candidates self-test: {} URLs of two pages, {} of them once",
            read.len(),
            urls.len()
        ));
    }
    // Two pages of 500; `until` is inclusive, so one with the oldest two seconds, one with the last; then none is left.
    let closed = server.await.map_err(|e| e.to_string())?;
    if closed != ["seeds-1", "seeds-2", "seeds-3", "seeds-4", "seeds-5"] {
        return Err(format!("candidates self-test: CLOSE for {closed:?}"));
    }
    // A feed with no event, and a list with no URL.
    for raw in [Vec::new(), vec!["no url".to_owned()]] {
        match write(&out, &raw, 1_800_000_000) {
            Err(e) if e.contains("no candidate") => {}
            other => {
                return Err(format!("candidates self-test: {raw:?} gave {other:?}"));
            }
        }
    }
    let after = std::fs::read_to_string(&out).map_err(|e| e.to_string())?;
    if after != want {
        return Err("candidates self-test: the old file changed".to_owned());
    }
    std::fs::remove_dir_all(&dir).map_err(|e| e.to_string())?;
    Ok(format!("candidates self-test ok: {summary}"))
}

fn event(id: &str, at: u64, kind: u64, d: &[&str]) -> Value {
    let tags: Vec<Value> = d
        .iter()
        .map(|u| json!(["d", u]))
        .chain([json!(["n", "clearnet"])])
        .collect();
    json!({"id": id, "created_at": at, "kind": kind, "tags": tags, "pubkey": "00", "content": "", "sig": "00"})
}

/// What the fake feed relay sends.
#[derive(Clone, Copy, PartialEq)]
enum Fake {
    /// At most 2 of its events per REQ, from its `since` to its `until`, newest first, after a NOTICE, a text that
    /// is not JSON and an EVENT of another subscription.
    Pages,
    /// One message over the size limit.
    Big,
    /// Distinct kind 30166 events, one more than the limit of the page, and no EOSE.
    Flood,
    /// As many events per REQ as its limit asks. The relay goes on after each EOSE, as a relay does until the CLOSE: one
    /// new event for the subscription, and after the next REQ one more, which was on its way.
    Live,
}

/// A relay on 127.0.0.1 that answers each REQ as `mode` says; its task ends with the connection and gives the ids that
/// it got a CLOSE for.
async fn fake_relay(
    mut events: Vec<Value>,
    mode: Fake,
) -> Result<(String, tokio::task::JoinHandle<Vec<String>>), String> {
    events.sort_by_key(|e| std::cmp::Reverse(e["created_at"].as_u64()));
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0")
        .await
        .map_err(|e| e.to_string())?;
    let addr = listener.local_addr().map_err(|e| e.to_string())?;
    let server = tokio::spawn(async move {
        let mut closed = Vec::new();
        let Ok((tcp, _)) = listener.accept().await else {
            return closed;
        };
        let Ok(mut ws) = tokio_tungstenite::accept_async(tcp).await else {
            return closed;
        };
        let (mut before, mut sent) = (None::<String>, 0);
        while let Some(Ok(Message::Text(t))) = ws.next().await {
            let Ok(v) = serde_json::from_str::<Value>(t.as_str()) else {
                break;
            };
            let id = v[1].as_str().unwrap_or_default().to_owned();
            if v[0] == "CLOSE" {
                closed.push(id);
                continue;
            }
            if v[0] != "REQ" {
                continue;
            }
            let of = |id: &str, e: &Value| Message::text(json!(["EVENT", id, e]).to_string());
            if mode == Fake::Flood {
                for n in 0..=PAGE {
                    let e = event(&format!("{n:x}"), 200, 30166, &["wss://flood.example"]);
                    if ws.send(of(&id, &e)).await.is_err() {
                        break;
                    }
                }
                break;
            }
            if mode == Fake::Big {
                let _ = ws
                    .send(Message::text(format!(
                        "[\"NOTICE\",\"{}\"]",
                        "x".repeat(MAX_MESSAGE + 1)
                    )))
                    .await;
                break;
            }
            let until = v[2]["until"].as_u64().unwrap_or(u64::MAX);
            let since = v[2]["since"].as_u64().unwrap_or(0);
            let _ = ws.send(Message::text("[\"NOTICE\",\"hello\"]")).await;
            let _ = ws.send(Message::text("not json")).await;
            if let Some(e) = events.first() {
                let _ = ws.send(of("other", e)).await;
            }
            let new = |n: usize| event(&format!("new{n}"), 10_000, 30166, &["wss://new.example"]);
            if let Some(before) = before.replace(id.clone()).filter(|_| mode == Fake::Live) {
                sent += 1;
                let _ = ws.send(of(&before, &new(sent))).await;
            }
            let size = match mode {
                Fake::Live => v[2]["limit"].as_u64().unwrap_or(0),
                _ => 2,
            };
            let page = events
                .iter()
                .filter(|e| {
                    e["created_at"]
                        .as_u64()
                        .is_some_and(|a| a <= until && a >= since)
                })
                .take(usize::try_from(size).unwrap_or(usize::MAX));
            for e in page {
                let _ = ws.send(of(&id, e)).await;
            }
            let _ = ws
                .send(Message::text(json!(["EOSE", id]).to_string()))
                .await;
            if mode == Fake::Live {
                sent += 1;
                let _ = ws.send(of(&id, &new(sent))).await;
            }
        }
        closed
    });
    Ok((format!("ws://{addr}"), server))
}
