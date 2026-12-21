//! The history store (docs/spec/code.md#history-store) against its oracle, a relay that holds the same events in RAM
//! (`Config.corpus`), over real sockets on 127.0.0.1 with the synchronous WebSocket of tungstenite as the client and
//! the negentropy crate as the NIP-77 client.

// clippy.toml allows unwrap and panic in #[test] functions only; the helpers below are test code too.
#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

use std::net::{Ipv4Addr, TcpStream};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Barrier};
use std::time::Duration;

use bigbrotr_core::{Event, EventId, Kind};
use bigbrotr_replay::loadtest::feed::{self, Skip};
use bigbrotr_replay::{Class, Config, Handle, History, Nip77, Rate, Server, Store, fixtures};
use negentropy::{Id, Negentropy, NegentropyStorageVector};
use serde_json::{Value, json};
use tokio_tungstenite::tungstenite::{self, Message};

type Ws = tungstenite::WebSocket<TcpStream>;

/// A read that waits longer than this fails the test instead of hanging the gate; no assertion reads the clock.
const READ_LIMIT: Duration = Duration::from_secs(60);
const MAX_EVENT_SIZE: usize = 524_288;
const BASE: u64 = fixtures::SYNTHETIC_BASE;
/// The second of relay 0 that holds 600 events of `BUSY_KINDS`: more than a page of 500.
const BUSY: u64 = BASE + 20;
const BUSY_KINDS: [u16; 3] = [1, 7, 30023];

/// xorshift64: the draws of the tests, from a fixed seed.
fn draw(state: &mut u64) -> u64 {
    *state ^= *state << 13;
    *state ^= *state >> 7;
    *state ^= *state << 17;
    *state
}

fn pick(state: &mut u64, n: usize) -> usize {
    usize::try_from(draw(state) % u64::try_from(n).unwrap()).unwrap()
}

/// One event of a history export and the relays that hold it.
type Line = (Event, Vec<u16>);

/// `n` events over 40 seconds from `BASE` on `relays` relays, each on 1 to 4 relays, of kinds 1, 4 (restricted) and
/// 7, a third with a `t` tag; with `busy`, the first 600 are in the second `BUSY` on relay 0, of the 3 kinds of
/// `BUSY_KINDS`, every third one also on another relay. Sorted by `created_at`, then `id`, as the export is.
fn corpus(n: usize, relays: usize, busy: bool) -> Vec<Line> {
    let keys = fixtures::keys();
    let mut seed = 0x5707_e5ee_d000_0001;
    let mut lines: Vec<Line> = (0..n)
        .map(|i| {
            let (at, kind, mut on) = if busy && i < 600 {
                let mut on = vec![0];
                if i % 3 == 0 {
                    on.push(1 + pick(&mut seed, relays - 1));
                }
                (BUSY, BUSY_KINDS[i % 3], on)
            } else {
                // 39 seconds of the 40 but the busy one.
                let at = BASE + draw(&mut seed) % 39;
                let at = if at >= BUSY { at + 1 } else { at };
                let on = (0..1 + pick(&mut seed, 4))
                    .map(|_| pick(&mut seed, relays))
                    .collect();
                (at, [1, 4, 7][pick(&mut seed, 3)], on)
            };
            let tags = if i % 3 == 1 {
                vec![vec!["t".to_owned(), "history".to_owned()]]
            } else {
                Vec::new()
            };
            let key = &keys[i % keys.len()];
            let event = fixtures::signed(key, at, Kind(kind), tags, format!("history {i}"));
            on.sort_unstable();
            on.dedup();
            (
                event,
                on.into_iter().map(|r| u16::try_from(r).unwrap()).collect(),
            )
        })
        .collect();
    lines.sort_by_key(|(e, _)| (e.created_at, e.id));
    lines
}

/// A folder of its own under the target folder of the tests.
fn folder(name: &str) -> PathBuf {
    let dir = Path::new(env!("CARGO_TARGET_TMPDIR")).join(format!(
        "store-{name}-{}-{}",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos()
    ));
    std::fs::create_dir_all(&dir).unwrap();
    dir
}

fn tsv_line(relays: &[u16], json: &[u8]) -> Vec<u8> {
    let list: Vec<String> = relays.iter().map(u16::to_string).collect();
    [list.join(",").as_bytes(), b"\t", json, b"\n"].concat()
}

/// Writes the lines as the history export does and builds the store of them in `dir`.
fn build(dir: &Path, lines: &[Line], relays: usize) -> Store {
    let file = dir.join("export.tsv");
    let text: Vec<u8> = lines
        .iter()
        .flat_map(|(e, on)| tsv_line(on, &e.to_json()))
        .collect();
    std::fs::write(&file, text).unwrap();
    let (store, built) = Store::build(
        &[&file],
        &dir.join("store"),
        relays,
        MAX_EVENT_SIZE,
        4,
        &|_| false,
    )
    .unwrap();
    let pairs: usize = lines.iter().map(|(_, on)| on.len()).sum();
    assert_eq!(built.events, u64::try_from(lines.len()).unwrap());
    assert_eq!(built.pairs, u64::try_from(pairs).unwrap());
    store
}

fn config(corpus: Vec<Event>, relays: usize, classes: Vec<Class>) -> Config {
    Config {
        corpus,
        relays,
        rate: Rate::off(),
        hostile: Vec::new(),
        classes,
        served_log: None,
    }
}

/// The relays of the store on one server, relay `i` as relay `i` of the store.
fn spawn_store(
    rt: &tokio::runtime::Runtime,
    store: Arc<Store>,
    relays: usize,
    classes: Vec<Class>,
) -> Handle {
    let history = History { store, first: 0 };
    rt.block_on(Server::spawn_history_on(
        Ipv4Addr::LOCALHOST,
        config(Vec::new(), relays, classes),
        history,
    ))
    .unwrap()
}

/// The oracle of relay `r`: a server whose one relay holds the events of `r` in RAM.
fn spawn_oracle(rt: &tokio::runtime::Runtime, lines: &[Line], r: u16, class: Class) -> Handle {
    let held = lines
        .iter()
        .filter(|(_, on)| on.contains(&r))
        .map(|(e, _)| e.clone())
        .collect();
    rt.block_on(Server::spawn(config(held, 1, vec![class])))
        .unwrap()
}

fn connect(handle: &Handle, relay: usize) -> Ws {
    let tcp = TcpStream::connect(handle.addr(relay)).unwrap();
    tcp.set_nodelay(true).unwrap();
    tcp.set_read_timeout(Some(READ_LIMIT)).unwrap();
    tungstenite::client(handle.url(relay), tcp).unwrap().0
}

fn send(ws: &mut Ws, msg: &Value) {
    ws.send(Message::text(msg.to_string())).unwrap();
}

fn recv(ws: &mut Ws) -> String {
    loop {
        if let Message::Text(text) = ws.read().unwrap() {
            return text.as_str().to_owned();
        }
    }
}

/// Sends `msg` and returns the frames of its answer as sent: the `EVENT` frames, then the frame that ends the
/// answer (`EOSE`, `CLOSED`, `COUNT`, `NEG-MSG`, `NEG-ERR`, `OK`).
fn ask(ws: &mut Ws, msg: &Value) -> Vec<String> {
    send(ws, msg);
    let mut frames = Vec::new();
    loop {
        let frame = recv(ws);
        let last = !frame.starts_with("[\"EVENT\"");
        frames.push(frame);
        if last {
            return frames;
        }
    }
}

fn hex(bytes: &[u8]) -> String {
    bytes.iter().map(|b| format!("{b:02x}")).collect()
}

fn unhex(s: &str) -> Vec<u8> {
    (0..s.len())
        .step_by(2)
        .map(|i| u8::from_str_radix(&s[i..i + 2], 16).unwrap())
        .collect()
}

/// One NIP-77 session with the negentropy crate as the client over `local`: the frames of the relay as sent, and the
/// sorted need ids.
fn sync(
    ws: &mut Ws,
    sub: &str,
    filter: &Value,
    local: &[(u64, EventId)],
) -> (Vec<String>, Vec<EventId>) {
    let mut set = NegentropyStorageVector::new();
    for (at, id) in local {
        set.insert(*at, Id::from_byte_array(id.0)).unwrap();
    }
    set.seal().unwrap();
    let mut client = Negentropy::owned(set, 0).unwrap();
    let mut next = json!(["NEG-OPEN", sub, filter, hex(&client.initiate().unwrap())]);
    let (mut frames, mut need) = (Vec::new(), Vec::new());
    loop {
        send(ws, &next);
        let frame = recv(ws);
        let msg: Value = serde_json::from_str(&frame).unwrap();
        frames.push(frame);
        if msg[0] != "NEG-MSG" {
            break;
        }
        let (mut have, mut needed) = (Vec::new(), Vec::new());
        let out = client
            .reconcile_with_ids(&unhex(msg[2].as_str().unwrap()), &mut have, &mut needed)
            .unwrap();
        need.extend(needed.iter().map(|id| EventId(id.to_bytes())));
        match out {
            Some(out) => next = json!(["NEG-MSG", sub, hex(&out)]),
            None => {
                send(ws, &json!(["NEG-CLOSE", sub]));
                break;
            }
        }
    }
    need.sort_unstable();
    (frames, need)
}

/// The filters asked of relay `r`: random windows, the busy second alone and split by kind, `ids` lists of events
/// held, held by another relay only and unknown, and an author and a tag; each with `limit` 0, 1, 500 and none.
fn filters(lines: &[Line], r: u16, seed: &mut u64) -> Vec<Value> {
    let mut asked = Vec::new();
    for _ in 0..12 {
        let since = BASE - 2 + draw(seed) % 44;
        let until = since + draw(seed) % 15;
        asked.push(json!({"since": since, "until": until}));
    }
    asked.push(json!({"until": BASE + 3}));
    asked.push(json!({"since": BASE + 30}));
    asked.push(json!({"since": BASE + 9, "until": BASE + 8}));
    asked.push(json!({}));
    asked.push(json!({"since": BUSY, "until": BUSY}));
    for k in BUSY_KINDS {
        asked.push(json!({"since": BUSY, "until": BUSY, "kinds": [k]}));
    }
    let held: Vec<&Event> = lines
        .iter()
        .filter(|(_, on)| on.contains(&r))
        .map(|(e, _)| e)
        .collect();
    let elsewhere: Vec<&Event> = lines
        .iter()
        .filter(|(_, on)| !on.contains(&r))
        .map(|(e, _)| e)
        .collect();
    let mut ids: Vec<String> = (0..5)
        .map(|_| hex(&held[pick(seed, held.len())].id.0))
        .collect();
    ids.extend((0..3).map(|_| hex(&elsewhere[pick(seed, elsewhere.len())].id.0)));
    ids.extend([hex(&[0xee; 32]), hex(&[0x01; 32])]);
    asked.push(json!({"ids": ids}));
    asked.push(json!({"ids": ids, "since": BASE + 10, "until": BASE + 30}));
    asked.push(json!({"ids": ids, "kinds": [4]}));
    asked.push(json!({"authors": [hex(&held[0].pubkey.0)], "since": BASE, "until": BASE + 25}));
    asked.push(json!({"#t": ["history"], "kinds": [1, 7]}));
    let mut limited = Vec::new();
    for f in asked {
        for limit in [Some(0), Some(1), Some(500), None] {
            let mut f = f.clone();
            if let Some(limit) = limit {
                f["limit"] = json!(limit);
            }
            limited.push(f);
        }
    }
    limited
}

// Property: a relay that answers from the history store gives, for every `REQ`, the frames that a relay holding the
// same events in RAM gives, in the same order; the same `COUNT`; and over NIP-77, against an empty and a half-full
// client set, the same frames and need ids. The cases: random windows, the one second of 600 events of 3 kinds,
// alone and split by kind (newest first, the lowest id first within one second, cut at `limit` 1 and 500), `ids` of
// events held, held by another relay only and unknown, an author and a tag, a `REQ` of two filters, and a `paged`
// relay. Source of truth: the replay relay of `Config.corpus` with the events of that relay, per relay.
#[test]
fn same_answers_as_ram() {
    const RELAYS: usize = 8;
    let rt = tokio::runtime::Runtime::new().unwrap();
    let lines = corpus(5_000, RELAYS, true);
    let dir = folder("same");
    let store = Arc::new(build(&dir, &lines, RELAYS));
    assert_eq!(
        lines
            .iter()
            .filter(|(e, on)| e.created_at == BUSY && on.contains(&0))
            .count(),
        600
    );
    // The last relay is `paged`: its `COUNT` and `NEG-OPEN` get the refusals of a paged relay.
    let class = |r: usize| {
        if r == RELAYS - 1 {
            Class::Paged
        } else {
            Class::Nip77(Nip77::default())
        }
    };
    let held = spawn_store(
        &rt,
        Arc::clone(&store),
        RELAYS,
        (0..RELAYS).map(class).collect(),
    );
    let mut seed = 0x0a11_ce5e_ed00_0002;
    let mut compared = 0;
    for r in 0..RELAYS {
        let oracle = spawn_oracle(&rt, &lines, u16::try_from(r).unwrap(), class(r));
        let (mut a, mut b) = (connect(&held, r), connect(&oracle, 0));
        let asked = filters(&lines, u16::try_from(r).unwrap(), &mut seed);
        for (i, f) in asked.iter().enumerate() {
            let sub = format!("q{i}");
            for msg in [json!(["REQ", sub, f]), json!(["COUNT", sub, f])] {
                assert_eq!(ask(&mut a, &msg), ask(&mut b, &msg), "relay {r}: {msg}");
                compared += 1;
            }
        }
        let busy = json!({"since": BUSY, "until": BUSY, "limit": 3});
        let two = json!(["REQ", "two", busy, {"since": BASE, "until": BASE + 5, "limit": 2}]);
        assert_eq!(ask(&mut a, &two), ask(&mut b, &two), "relay {r}");
        let mine: Vec<(u64, EventId)> = lines
            .iter()
            .filter(|(_, on)| on.contains(&u16::try_from(r).unwrap()))
            .map(|(e, _)| (e.created_at, e.id))
            .collect();
        let half: Vec<(u64, EventId)> = mine
            .iter()
            .step_by(2)
            .copied()
            .chain([(BASE + 7, EventId([0xee; 32]))])
            .collect();
        for filter in [
            json!({}),
            json!({"since": BASE + 5, "until": BASE + 33}),
            json!({"since": BUSY, "until": BUSY, "kinds": [7]}),
        ] {
            for local in [&[][..], &half[..]] {
                let (frames, need) = sync(&mut a, "neg", &filter, local);
                assert_eq!(
                    (frames.clone(), need.clone()),
                    sync(&mut b, "neg", &filter, local),
                    "relay {r}: {filter}"
                );
                if class(r) == Class::Paged {
                    assert!(frames[0].starts_with("[\"NEG-ERR\""), "{frames:?}");
                } else if local.is_empty() && filter == json!({}) {
                    let mut all: Vec<EventId> = mine.iter().map(|(_, id)| *id).collect();
                    all.sort_unstable();
                    assert_eq!(need, all, "relay {r}");
                }
                compared += 1;
            }
        }
    }
    assert!(compared > 8 * 200, "{compared}");
    drop(held);
    std::fs::remove_dir_all(&dir).unwrap();
}

/// A line of the export: relays, a tab, the event.
fn export_line(relays: &str, e: &Event) -> Vec<u8> {
    [relays.as_bytes(), b"\t", &e.to_json(), b"\n"].concat()
}

// Property: a store holds only the lines that the feed would feed: a sorted file with one line of each reason of
// `feed::Skip` and one valid line holds the valid event alone, and the skipped lines are counted by reason as
// `feed::read_line` counts them. Source of truth: `feed::read_line` on each line, and the steps of
// docs/spec/collect.md#verification that each line breaks, made here by hand.
#[test]
fn skips_as_feed() {
    let k = &fixtures::keys()[0];
    let at = |t: u64, kind: u16, content: String| {
        fixtures::signed(k, BASE + t, Kind(kind), Vec::new(), content)
    };
    let valid = at(5, 1, "held".into());
    let size = at(1, 1, String::new()).canonical_size();
    let too_large = at(1, 1, "x".repeat(MAX_EVENT_SIZE - size + 1));
    let mut forged = at(2, 1, "signed".into());
    forged.content = "changed".into();
    let ephemeral = at(3, 20001, "ephemeral".into());
    let lines = [
        b"no tab at all\n".to_vec(),
        export_line("0", &too_large),
        export_line("0", &forged),
        export_line("1", &ephemeral),
        export_line("7", &at(4, 1, "on no relay of the run".into())),
        export_line("1,0", &valid),
    ];
    let mut want = [0u64; 5];
    let reasons = [
        Skip::Unread,
        Skip::TooLarge,
        Skip::Invalid,
        Skip::Ephemeral,
        Skip::NoRelay,
    ];
    for l in &lines {
        if let Err(skip) = feed::read_line(l.trim_ascii_end(), 2, MAX_EVENT_SIZE) {
            want[reasons.iter().position(|r| *r == skip).unwrap()] += 1;
        }
    }
    assert_eq!(want, [1; 5], "one line of each reason");
    let names = ["unread", "too_large", "invalid", "ephemeral", "no_relay"];
    let want: Vec<(&str, u64)> = names.into_iter().zip(want).collect();

    let dir = folder("skips");
    std::fs::write(dir.join("export.tsv"), lines.concat()).unwrap();
    let (store, built) = Store::build(
        &[dir.join("export.tsv")],
        &dir.join("store"),
        2,
        MAX_EVENT_SIZE,
        2,
        &|_| false,
    )
    .unwrap();
    assert_eq!(built.skipped.counts(), want);
    assert_eq!((built.events, built.pairs, store.events()), (1, 2, 1));
    for rank in 0..2 {
        let mut held = Vec::new();
        store
            .held(rank, 0, u64::MAX, |t, id| {
                held.push((t, id));
                Ok(())
            })
            .unwrap();
        assert_eq!(held, [(valid.created_at, valid.id)]);
    }
    std::fs::remove_dir_all(&dir).unwrap();
}

/// Copies the five files of the store in `from` to a new folder `to`.
fn copy_store(from: &Path, to: &Path) {
    std::fs::create_dir_all(to).unwrap();
    for name in [
        "events.jsonl",
        "events.bin",
        "pairs.bin",
        "relays.bin",
        "ids.bin",
    ] {
        std::fs::copy(from.join(name), to.join(name)).unwrap();
    }
}

fn set_len(path: &Path, change: i64) {
    let file = std::fs::OpenOptions::new().write(true).open(path).unwrap();
    let len = file.metadata().unwrap().len();
    file.set_len(len.checked_add_signed(change).unwrap())
        .unwrap();
}

/// Changes one file of the store in `dir` as the case `case` says.
fn break_store(case: &str, dir: &Path) {
    match case {
        "short-pairs" => set_len(&dir.join("pairs.bin"), -1),
        "start" => {
            let path = dir.join("relays.bin");
            let mut head = std::fs::read(&path).unwrap();
            let end = u64::from_le_bytes(head[head.len() - 8..].try_into().unwrap());
            // The start of relay 1: the second word after the head of 16 B.
            head[24..32].copy_from_slice(&(end + 1).to_le_bytes());
            std::fs::write(&path, head).unwrap();
        }
        "events" => set_len(&dir.join("events.bin"), 48),
        "ids" => set_len(&dir.join("ids.bin"), -36),
        "jsonl" => set_len(&dir.join("events.jsonl"), 1),
        _ => panic!("no case {case}"),
    }
}

// Property: a store whose files do not agree with `relays.bin` is refused at open, with the name of the file: a
// `pairs.bin` one byte short, a start of `relays.bin` past the end of its relay, an `events.bin` one record longer,
// an `ids.bin` one record shorter, an `events.jsonl` one byte longer. A `pairs.bin` cut after the open makes the next
// NEG answer `NEG-ERR`, never an answer over a smaller set: also on a session that is open, whose next `NEG-MSG`
// reads the last item only inside `find_lower_bound` (one skip range to the open bound: the binary search reads the
// last item last); and a `REQ` gets `CLOSED`, never a part of its events. Source of truth: the lengths the layout of
// docs/spec/code.md#history-store gives, changed here by hand.
#[test]
fn broken_files_refused() {
    const RELAYS: usize = 3;
    let lines = corpus(60, RELAYS, false);
    let dir = folder("broken");
    let original = build(&dir, &lines, RELAYS);
    let good = dir.join("store");
    let cases = [
        ("short-pairs", "pairs.bin"),
        ("start", "relays.bin"),
        ("events", "events.bin"),
        ("ids", "ids.bin"),
        ("jsonl", "events.jsonl"),
    ];
    for (case, file) in cases {
        let copy = dir.join(case);
        copy_store(&good, &copy);
        Store::open(&copy).unwrap();
        break_store(case, &copy);
        let err = Store::open(&copy).unwrap_err();
        assert!(
            err.to_string().starts_with(&format!("{file}: ")),
            "{case}: {err}"
        );
    }

    let rt = tokio::runtime::Runtime::new().unwrap();
    let cut = dir.join("cut");
    copy_store(&good, &cut);
    let store = Arc::new(Store::open(&cut).unwrap());
    assert_eq!(store.pairs(), original.pairs());
    let held = spawn_store(&rt, Arc::clone(&store), RELAYS, Vec::new());
    // The last relay: its last pair is the last record of pairs.bin.
    let mut ws = connect(&held, RELAYS - 1);
    let (frames, need) = sync(&mut ws, "before", &json!({}), &[]);
    assert!(
        frames.iter().all(|f| f.starts_with("[\"NEG-MSG\"")),
        "{frames:?}"
    );
    assert!(!need.is_empty());
    let mut empty = NegentropyStorageVector::new();
    empty.seal().unwrap();
    let mut client = Negentropy::owned(empty, 0).unwrap();
    let open = json!(["NEG-OPEN", "open", {}, hex(&client.initiate().unwrap())]);
    assert!(ask(&mut ws, &open)[0].starts_with("[\"NEG-MSG\""));

    set_len(&cut.join("pairs.bin"), -1);
    // Version 0x61, then one range: bound at the open end (timestamp 0, no id prefix), mode skip.
    let skip_all = json!(["NEG-MSG", "open", "61000000"]);
    let answer = ask(&mut ws, &skip_all);
    assert!(
        answer[0].starts_with("[\"NEG-ERR\",\"open\",\"error: store: pairs.bin"),
        "{answer:?}"
    );
    let (frames, _) = sync(&mut ws, "after", &json!({}), &[]);
    assert!(
        frames[0].starts_with("[\"NEG-ERR\",\"after\",\"error: store: pairs.bin"),
        "{frames:?}"
    );
    for f in [json!({}), json!({"limit": 1})] {
        let answer = ask(&mut ws, &json!(["REQ", "page", f]));
        assert_eq!(answer.len(), 1, "{answer:?}");
        assert!(
            answer[0].starts_with("[\"CLOSED\",\"page\",\"error: store: pairs.bin"),
            "{answer:?}"
        );
    }
    drop(held);
    std::fs::remove_dir_all(&dir).unwrap();
}

/// What one connection asks of relay `r`, in order: `REQ` pages and NIP-77 sessions against an empty and a half-full
/// client set.
fn script(lines: &[Line], r: u16, seed: &mut u64) -> Vec<(Value, Vec<(u64, EventId)>)> {
    let mine: Vec<(u64, EventId)> = lines
        .iter()
        .filter(|(_, on)| on.contains(&r))
        .map(|(e, _)| (e.created_at, e.id))
        .collect();
    let half: Vec<(u64, EventId)> = mine.iter().step_by(2).copied().collect();
    let mut asked = Vec::new();
    for i in 0..12 {
        let since = BASE + draw(seed) % 30;
        let window = json!({"since": since, "until": since + 4 + draw(seed) % 8});
        if i % 3 == 0 {
            let local = if i % 2 == 0 { Vec::new() } else { half.clone() };
            asked.push((json!(["NEG-OPEN", format!("n{i}"), window]), local));
        } else {
            let mut page = window;
            page["limit"] = json!(if i % 2 == 0 { 500 } else { 50 });
            asked.push((json!(["REQ", format!("p{i}"), page]), Vec::new()));
        }
    }
    asked
}

/// The answers of one connection to its script, each as the frames of the relay.
fn run_script(ws: &mut Ws, script: &[(Value, Vec<(u64, EventId)>)]) -> Vec<Vec<String>> {
    script
        .iter()
        .map(|(msg, local)| {
            if msg[0] == "NEG-OPEN" {
                sync(ws, msg[1].as_str().unwrap(), &msg[2], local).0
            } else {
                ask(ws, msg)
            }
        })
        .collect()
}

// Property: reads of the store from many connections at once give each connection the answer that its request gets
// alone: 20 connections, 4 on each of 5 relays, start together and each send `REQ` pages and NIP-77 sessions, three
// rounds each. A shared read position (a seek, then a read) would mix the records of two reads. Source of truth: the
// same scripts sent first one at a time on one connection.
#[test]
fn parallel_reads_same_answers() {
    const RELAYS: usize = 5;
    let rt = tokio::runtime::Runtime::new().unwrap();
    let lines = corpus(4_000, RELAYS, true);
    let dir = folder("parallel");
    let store = Arc::new(build(&dir, &lines, RELAYS));
    let held = spawn_store(&rt, store, RELAYS, Vec::new());
    let mut seed = 0x0c0f_fee0_0000_0003;
    let scripts: Vec<_> = (0..RELAYS)
        .map(|r| script(&lines, u16::try_from(r).unwrap(), &mut seed))
        .collect();
    let alone: Vec<Vec<Vec<String>>> = (0..RELAYS)
        .map(|r| run_script(&mut connect(&held, r), &scripts[r]))
        .collect();
    assert!(
        alone
            .iter()
            .flatten()
            .all(|a| !a[0].contains("ERR") && !a[0].contains("CLOSED"))
    );
    let start = Barrier::new(20);
    std::thread::scope(|s| {
        for c in 0..20 {
            let (held, scripts, alone, start) = (&held, &scripts, &alone, &start);
            s.spawn(move || {
                let r = c % RELAYS;
                let mut ws = connect(held, r);
                start.wait();
                for _ in 0..3 {
                    assert_eq!(run_script(&mut ws, &scripts[r]), alone[r], "connection {c}");
                }
            });
        }
    });
    drop(held);
    std::fs::remove_dir_all(&dir).unwrap();
}

// Property: a relay with a store takes no write: an `EVENT` gets `OK` false with `blocked:`, a `REQ` of its id then
// answers only `EOSE`, and an open live subscription gets no copy of it. Source of truth: NIP-01 `OK` and the store,
// which the write may not change (docs/spec/code.md#history-store).
#[test]
fn read_only() {
    let rt = tokio::runtime::Runtime::new().unwrap();
    let lines = corpus(20, 1, false);
    let dir = folder("read-only");
    let store = Arc::new(build(&dir, &lines, 1));
    let held = spawn_store(&rt, Arc::clone(&store), 1, Vec::new());
    let mut ws = connect(&held, 0);
    assert_eq!(
        ask(&mut ws, &json!(["REQ", "live", {"limit": 0}])),
        [r#"["EOSE","live"]"#]
    );
    let k = &fixtures::keys()[1];
    let fresh = fixtures::signed(k, BASE + 50, Kind(1), Vec::new(), "a write".into());
    let msg: Value = serde_json::from_slice(&fresh.to_json()).unwrap();
    let ok = ask(&mut ws, &json!(["EVENT", msg]));
    let ok: Value = serde_json::from_str(&ok[0]).unwrap();
    assert_eq!(
        (&ok[0], &ok[1], &ok[2]),
        (&json!("OK"), &json!(hex(&fresh.id.0)), &json!(false))
    );
    assert!(ok[3].as_str().unwrap().starts_with("blocked:"), "{ok}");
    let by_id = json!(["REQ", "id", {"ids": [hex(&fresh.id.0)]}]);
    // The live subscription got nothing before this answer: its first frame is the `EOSE` of the `REQ`.
    assert_eq!(ask(&mut ws, &by_id), [r#"["EOSE","id"]"#]);
    send(&mut ws, &json!(["CLOSE", "id"]));
    // A relay takes the messages of a connection in order: once the `COUNT` is answered, the `CLOSE` was taken.
    let count = json!(["COUNT", "fence", {"ids": [hex(&fresh.id.0)]}]);
    assert_eq!(ask(&mut ws, &count), [r#"["COUNT","fence",{"count":0}]"#]);
    assert_eq!(store.events(), 20);
    // The publish of the harness pushes the event live and keeps it out of the store, too.
    held.publish(0, fresh.clone());
    assert!(recv(&mut ws).starts_with(r#"["EVENT","live""#));
    assert_eq!(
        ask(
            &mut ws,
            &json!(["REQ", "again", {"ids": [hex(&fresh.id.0)]}])
        ),
        [r#"["EOSE","again"]"#]
    );
    drop(held);
    std::fs::remove_dir_all(&dir).unwrap();
}
