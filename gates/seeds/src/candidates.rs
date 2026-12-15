//! `candidates`: the URLs of the first list for `bigbrotr relay add --file` (docs/spec/census.md#seeds-first): the
//! `d` tags of the kind 30166 events of the public NIP-66 feed, read once, and the relay lists the project holds
//! (the test corpus through `gates/corpus/relays.sh`), each in canonical form by the URL rules v1 of core, once.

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

/// The relays that nostr.watch, applesauce and Amethyst read the feed from (gates/nip66-readers/run, START).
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
    /// A relay of the NIP-66 feed to read, repeatable; default: relay.nostr.watch, relaypag.es and
    /// monitorlizard.nostr1.com. Each is one connection: the few-connections case of the row "A probe of live relays"
    /// of DECISIONS.md
    #[arg(long = "feed")]
    feed: Vec<String>,
    /// Read no feed: only the --list files
    #[arg(long)]
    no_feed: bool,
    /// A file of relay URLs, one per line (`#` lines and blank lines skipped), repeatable; for the test corpus the
    /// output of gates/corpus/relays.sh
    #[arg(long = "list")]
    lists: Vec<PathBuf>,
    /// The feed events read: those of the last N seconds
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
    let feed: Vec<String> = match (args.no_feed, args.feed.is_empty()) {
        (true, _) => Vec::new(),
        (false, true) => FEED.iter().map(|s| (*s).to_owned()).collect(),
        (false, false) => args.feed,
    };
    let since = file::now_s().saturating_sub(args.since_s);
    let mut raw = Vec::new();
    for relay in &feed {
        raw.extend(
            read_feed(relay, since)
                .await
                .map_err(|e| format!("feed {relay}: {e}"))?,
        );
    }
    for list in &args.lists {
        raw.extend(read_list(list)?);
    }
    write(&out, &raw, file::now_s())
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

/// Each URL in canonical form, once, sorted; the URLs that the rules refuse, counted by reason.
fn canonical_set(raw: &[String]) -> (BTreeSet<String>, BTreeMap<String, usize>) {
    let mut urls = BTreeSet::new();
    let mut refused = BTreeMap::new();
    for r in raw {
        match bigbrotr_core::url::canonical(r) {
            Ok(u) => {
                urls.insert(u.as_str().to_owned());
            }
            Err(e) => *refused.entry(e.to_string()).or_insert(0) += 1,
        }
    }
    (urls, refused)
}

/// Writes the file and returns the summary line. The URLs are never printed: the corpus holds secret paths (R11).
fn write(out: &std::path::Path, raw: &[String], now: u64) -> Result<String, String> {
    let (urls, refused) = canonical_set(raw);
    let mut text = format!("# date: {}\n", file::date(now));
    for u in &urls {
        text.push_str(u);
        text.push('\n');
    }
    file::replace_text(out, &text)?;
    let reasons: Vec<String> = refused.iter().map(|(r, n)| format!("{r} {n}")).collect();
    let n = refused.values().sum::<usize>();
    let why = if n == 0 {
        String::new()
    } else {
        format!(" ({})", reasons.join(" · "))
    };
    Ok(format!(
        "candidates: {} read, {} written, {n} refused{why}",
        raw.len(),
        urls.len()
    ))
}

/// The `d` values of the kind 30166 events of one feed relay since `since`, walked back with `until`. The relay's
/// texts are data: an error names what happened, never what the relay wrote. A second that holds more events than
/// the relay gives in one page is walked once; the events of it past that page are not read.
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
        ws.send(Message::text(json!(["REQ", "seeds", filter]).to_string()))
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
            // A message that is not JSON, a NOTICE, an EVENT of another subscription: skipped.
            let Ok(v) = serde_json::from_str::<Value>(text.as_str()) else {
                continue;
            };
            match (
                v.get(0).and_then(Value::as_str),
                v.get(1).and_then(Value::as_str),
            ) {
                (Some("EVENT"), Some("seeds")) => {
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
                (Some("EOSE"), Some("seeds")) => break,
                (Some("CLOSED"), Some("seeds")) => {
                    return Err("the relay closed the subscription".to_owned());
                }
                _ => {}
            }
        }
        let Some(o) = oldest else { return Ok(urls) };
        if o < since || o == 0 {
            return Ok(urls);
        }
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

/// The values of the `d` tags of an event.
fn d_tags(e: &Value) -> Vec<String> {
    e["tags"]
        .as_array()
        .map(|tags| {
            tags.iter()
                .filter(|t| t.get(0).and_then(Value::as_str) == Some("d"))
                .filter_map(|t| t.get(1).and_then(Value::as_str).map(str::to_owned))
                .collect()
        })
        .unwrap_or_default()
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
    // 7 list lines and 2 feed values are refused: https, ftp, 192.168, localhost, userinfo, onion, port, not a
    // URL, too long, and the documentation address 2001:db8::1.
    if !summary.contains(" 10 refused (") {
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
}

/// A relay on 127.0.0.1 that answers each REQ as `mode` says.
async fn fake_relay(
    mut events: Vec<Value>,
    mode: Fake,
) -> Result<(String, tokio::task::JoinHandle<()>), String> {
    events.sort_by_key(|e| std::cmp::Reverse(e["created_at"].as_u64()));
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0")
        .await
        .map_err(|e| e.to_string())?;
    let addr = listener.local_addr().map_err(|e| e.to_string())?;
    let server = tokio::spawn(async move {
        let Ok((tcp, _)) = listener.accept().await else {
            return;
        };
        let Ok(mut ws) = tokio_tungstenite::accept_async(tcp).await else {
            return;
        };
        while let Some(Ok(Message::Text(t))) = ws.next().await {
            let Ok(v) = serde_json::from_str::<Value>(t.as_str()) else {
                return;
            };
            if v[0] != "REQ" {
                continue;
            }
            if mode == Fake::Flood {
                for n in 0..=PAGE {
                    let e = event(&format!("{n:x}"), 200, 30166, &["wss://flood.example"]);
                    if ws
                        .send(Message::text(json!(["EVENT", "seeds", e]).to_string()))
                        .await
                        .is_err()
                    {
                        return;
                    }
                }
                return;
            }
            if mode == Fake::Big {
                let _ = ws
                    .send(Message::text(format!(
                        "[\"NOTICE\",\"{}\"]",
                        "x".repeat(MAX_MESSAGE + 1)
                    )))
                    .await;
                return;
            }
            let until = v[2]["until"].as_u64().unwrap_or(u64::MAX);
            let since = v[2]["since"].as_u64().unwrap_or(0);
            let _ = ws.send(Message::text("[\"NOTICE\",\"hello\"]")).await;
            let _ = ws.send(Message::text("not json")).await;
            if let Some(e) = events.first() {
                let _ = ws
                    .send(Message::text(json!(["EVENT", "other", e]).to_string()))
                    .await;
            }
            let page = events
                .iter()
                .filter(|e| {
                    e["created_at"]
                        .as_u64()
                        .is_some_and(|a| a <= until && a >= since)
                })
                .take(2);
            for e in page {
                let _ = ws
                    .send(Message::text(json!(["EVENT", "seeds", e]).to_string()))
                    .await;
            }
            let _ = ws.send(Message::text("[\"EOSE\",\"seeds\"]")).await;
        }
    });
    Ok((format!("ws://{addr}"), server))
}
