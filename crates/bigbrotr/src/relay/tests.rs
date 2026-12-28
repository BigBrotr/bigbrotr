#![allow(clippy::unwrap_used, clippy::panic, clippy::as_conversions)]

//! `relay add` in this process on a paused clock: the pace of a list, the open of one URL, and the rules of each
//! result; and the documents of the relay commands rendered from what they print with `--json`.

use std::collections::HashMap;
use std::net::{IpAddr, Ipv4Addr, Ipv6Addr};
use std::sync::Arc;
use std::time::{Duration, Instant, UNIX_EPOCH};

use bigbrotr_core::RelayId;
use bigbrotr_core::time::Time;
use bigbrotr_core::url::{Network, canonical};
use bigbrotr_net::dial::{Dns, Guard, Resolve};
use bigbrotr_replay::{Config, Handle, Rate, Server};
use bigbrotr_store::coordination::{Askers, Coordination};
use bigbrotr_store::testkit::TempDb;

use super::NextAsk;
use super::add::{self, AddItem, AddResult};
use crate::config;
use crate::date::Date;
use crate::turns::Turns;

/// 2026-12-09 22:00:00 UTC: an hour boundary.
const HOUR: i64 = 1_796_853_600_000;
/// The deadline of a test on the wall clock: far above what each run takes, so only a run that waits for a time that
/// never comes reaches it.
const DEADLINE: Duration = Duration::from_secs(180);

// Property: with a list in `[collect] relays`, `relay add` ends with the lines to add to that list and the one way to
// apply them, and a relay that is on the list needs none. Source of truth: the example of docs/spec/cli.md#relay.
#[test]
fn add_names_the_one_way() {
    let doc = |add: &[&str]| add::AddDoc {
        format: add::AddFormat::V1,
        ok: true,
        items: Vec::new(),
        counts: add::Counts::default(),
        listed: Some(add::Listed {
            file: "bigbrotr.toml".into(),
            relays: 100,
            add: add.iter().map(|u| (*u).to_owned()).collect(),
        }),
    };
    let spec = include_str!("../../../../docs/spec/cli.md");
    let (_, example) = spec
        .split_once("a list of 100 URLs. To collect this relay,\n")
        .unwrap();
    let (example, _) = example.split_once("$ echo $?").unwrap();
    let one = add::text(&doc(&["wss://relay.example.org"]), &TTY);
    assert!(one.ends_with(example), "{one}");
    assert!(example.ends_with("then: bigbrotr config env && docker compose up -d\n"));
    let two = add::text(&doc(&["wss://a.example", "wss://b.example"]), &TTY);
    let end = "    \"wss://a.example\",\n    \"wss://b.example\",\n  then: bigbrotr config env && docker compose up -d\n";
    assert!(two.ends_with(end), "{two}");
    assert!(!add::text(&doc(&[]), &TTY).contains("collect"));
}

/// The census gap of `[resources] new_connections_per_second = key`, from a file read as `config check` reads it.
fn census_gap(key: usize) -> Duration {
    let example = std::fs::read_to_string(concat!(
        env!("CARGO_MANIFEST_DIR"),
        "/../../config/example.toml"
    ))
    .unwrap();
    let text = format!("{example}\n").replacen(
        "[resources]\n",
        &format!("[resources]\nnew_connections_per_second = {key}\n"),
        1,
    );
    assert_ne!(
        text,
        format!("{example}\n"),
        "the example has no [resources] table"
    );
    // A name of its own per call: tests of one process (`cargo test`) read the same key at once.
    let path = std::env::temp_dir().join(format!(
        "bigbrotr-relay-add-{}-{key}-{}.toml",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos()
    ));
    std::fs::write(&path, text).unwrap();
    let seeds = config::seeds::parse(
        "# date: 2027-01-20\n# network_rate: 3000000\n# relays_per_event: 9.69\nwss://relay.damus.io  # 0.178 1\n",
    )
    .unwrap();
    let checked = config::check(
        &path,
        Date::parse_day("2027-01-21").unwrap(),
        Some(Ok(seeds)),
    );
    std::fs::remove_file(&path).unwrap();
    let (_, derived) = checked.valid.unwrap();
    derived.census_gap
}

/// The resolver of these tests: each host name to its addresses.
#[derive(Default)]
struct Fixed(HashMap<String, Vec<IpAddr>>);

impl Resolve for Fixed {
    async fn lookup(&self, host: &str) -> Result<Vec<IpAddr>, Dns> {
        self.0.get(host).cloned().ok_or(Dns::NoName)
    }
}

/// A replay relay on `ip` that answers `EOSE`.
async fn replay_on(ip: Ipv4Addr) -> Handle {
    Server::spawn_on(
        ip,
        Config {
            corpus: Vec::new(),
            relays: 1,
            rate: Rate::off(),
            hostile: Vec::new(),
            classes: Vec::new(),
            served_log: None,
        },
    )
    .await
    .unwrap()
}

/// What a run of `relay add` gave: its items, and the wall time of each upgrade that the replay relays counted,
/// sorted.
struct Added {
    items: Vec<AddItem>,
    upgrades_ms: Vec<i64>,
}

/// `relay add` of `urls` with the census gap `census_gap`, from the wall time `base_ms`, on the relays `nets` whose
/// names `hosts` resolves. The paused clock moves to the next turn only while each URL in flight waits for one: every
/// relay that upgraded has sent its `EOSE`, and the URLs that sleep or upgraded are all of them (each host has one URL,
/// and the list is below `PARALLEL`). So no open, read or close timeout of an attempt runs while the clock moves, and
/// each open is at a turn of the pace. With `still`, the clock never moves: the run must end with no turn.
async fn run(
    db: &TempDb,
    (hosts, nets): (Fixed, &[Handle]),
    urls: &[String],
    census_gap: Duration,
    base_ms: i64,
    still: bool,
) -> Added {
    let coordination = Coordination::connect(&db.postgres_url()).await.unwrap();
    let writes = Coordination::connect(&db.postgres_url()).await.unwrap();
    // From here the clock is tokio's, paused, and moves only by `advance`: a blocking task that runs keeps the
    // runtime from moving it by itself (tokio::time::pause, "Preventing auto-advance").
    let (hold, held) = std::sync::mpsc::channel::<()>();
    let blocker = tokio::task::spawn_blocking(move || {
        let _ = held.recv();
    });
    tokio::time::pause();
    let turns = Arc::new(Turns::new(base_ms));
    let net = add::net(
        Guard::default(),
        hosts,
        turns.clone(),
        coordination,
        (urls.len(), census_gap, false),
    );
    let first = Instant::now();
    let drive = async {
        loop {
            tokio::task::yield_now().await;
            assert!(first.elapsed() < DEADLINE, "relay add did not end");
            let (sleeping, next) = turns.waiting();
            // On a clock that never moves, a sleep of the table is a wait for a turn of the pace.
            assert!(!still || sleeping == 0, "relay add waits for a turn");
            let Some(next) = next.filter(|_| !still) else {
                continue;
            };
            let (upgraded, eoses) = nets.iter().fold((0, 0), |(u, e), n| {
                let c = n.counters(0);
                (u + c.upgrades.len(), e + usize::try_from(c.eoses).unwrap())
            });
            if upgraded == eoses && sleeping + upgraded >= urls.len() {
                Turns::reach(next).await;
            }
        }
    };
    let items = tokio::select! {
        items = add::run(urls, Arc::new(net), Arc::new(writes), turns.clone()) => items.unwrap(),
        () = drive => unreachable!(),
    };
    let mut upgrades_ms: Vec<i64> = nets
        .iter()
        .flat_map(|n| n.counters(0).upgrades)
        .map(|at| turns.unix_ms(at))
        .collect();
    upgrades_ms.sort_unstable();
    tokio::time::resume();
    drop(hold);
    blocker.await.unwrap();
    Added { items, upgrades_ms }
}

/// `n` replay relays that answer `EOSE`, each on a host and an address of its own (127.1.3.x), and their URLs.
async fn listed(n: u8) -> (Fixed, Vec<Handle>, Vec<String>) {
    let mut hosts = Fixed::default();
    let mut nets = Vec::new();
    let mut urls = Vec::new();
    for i in 0..n {
        let ip = Ipv4Addr::new(127, 1, 3, i + 1);
        let net = replay_on(ip).await;
        let name = format!("r{i}.add.test");
        hosts.0.insert(name.clone(), vec![IpAddr::V4(ip)]);
        urls.push(format!("ws://{name}:{}", net.addr(0).port()));
        nets.push(net);
    }
    (hosts, nets, urls)
}

/// Each URL of the run is an `added` relay, and the registry holds it `active` with a `validated` log row.
async fn all_added(db: &TempDb, added: &Added, urls: &[String]) {
    assert_eq!(added.items.len(), urls.len());
    for (item, url) in added.items.iter().zip(urls) {
        assert_eq!(item.result, AddResult::Added, "{item:?}");
        let canonical = bigbrotr_core::url::canonical(url).unwrap();
        assert_eq!(item.url.as_deref(), Some(canonical.as_str()));
        let row = db
            .postgres()
            .query_one(
                "SELECT r.state::text, r.discovered_source, \
                   (SELECT count(*) FROM relay_state_log l WHERE l.relay = r.id AND l.reason = 'validated') \
                 FROM relay r WHERE r.url = $1",
                &[&canonical.as_str()],
            )
            .await
            .unwrap();
        let state: String = row.get(0);
        let source: String = row.get(1);
        let logged: i64 = row.get(2);
        assert_eq!(
            (state.as_str(), source.as_str(), logged),
            ("active", "operator", 1),
            "{url}"
        );
    }
}

// Property: at the key 20 (the census gap of 200 ms), `relay add` of a list of 12 replay relays, each on an address of
// its own, opens them at least 200 ms apart, and all 12 validate: a list never opens its connections at once beside
// collect and the census. Source of truth: docs/spec/cli.md#relay and docs/spec/census.md#pace, rule 6 (a `relay add`
// of more than one URL at the census part of the key: ⌈4,000 / 20⌉ = 200 ms), and the instants of the upgrades that
// the replay relays counted, on the test clock.
#[tokio::test]
async fn add_list_paced() {
    let db = TempDb::new().await;
    let (hosts, nets, urls) = listed(12).await;
    let gap = census_gap(20);
    assert_eq!(gap, Duration::from_millis(200));
    let added = run(&db, (hosts, &nets), &urls, gap, HOUR, false).await;
    all_added(&db, &added, &urls).await;
    let ups = &added.upgrades_ms;
    assert_eq!(ups.len(), 12);
    for pair in ups.windows(2) {
        assert!(pair[1] - pair[0] >= 200, "{ups:?}");
    }
}

// Property: at the key 1 (the census gap of 4 s), the same list of 12 opens at least 4 s apart, over 44 s that cross
// the end of a UTC clock hour, and still all 12 validate: the wait for a turn is outside the timeouts of an attempt,
// so a URL that waits is late, never failed. Source of truth: docs/spec/census.md#pace, rule 6 (⌈4,000 / 1⌉ = 4,000
// ms; "a check that waits is late, never failed") and the upgrade instants of the replay relays.
#[tokio::test]
async fn add_list_late_not_failed() {
    let db = TempDb::new().await;
    let (hosts, nets, urls) = listed(12).await;
    let gap = census_gap(1);
    assert_eq!(gap, Duration::from_secs(4));
    let added = run(&db, (hosts, &nets), &urls, gap, HOUR - 10_000, false).await;
    all_added(&db, &added, &urls).await;
    let ups = &added.upgrades_ms;
    assert_eq!(ups.len(), 12);
    for pair in ups.windows(2) {
        assert!(pair[1] - pair[0] >= 4_000, "{ups:?}");
    }
    assert!(
        ups[11] >= HOUR + 30_000,
        "the last open is not past the hour: {ups:?}"
    );
}

// Property: at the key 1, `relay add` of one URL whose host has an IPv6 and an IPv4 address waits for no turn: it
// opens both families (the IPv6 one refuses) and upgrades over IPv4 at the instant of its start, on a clock that never
// moves; a paced table would hold its second open 4 s. Source of truth: docs/spec/cli.md#relay ("one URL sets no
// pace"), docs/spec/census.md#pace, rule 6, RFC 8305 (both families), and the upgrade instant of the replay relay.
#[tokio::test]
async fn add_one_unpaced() {
    let db = TempDb::new().await;
    let ip = Ipv4Addr::new(127, 1, 3, 100);
    // The port of the replay relay, free on the IPv6 loopback: a listener bound there and dropped at once, so a SYN
    // to it is refused (only net's dial.rs opens a socket that connects: crates/net/tests/dial.rs). A port that is
    // taken on ::1 gets another replay relay; a host with no IPv6 loopback fails here, not by a hang.
    let mut tries = 0;
    let net = loop {
        tries += 1;
        assert!(
            tries <= 20,
            "no free port on ::1: the host has no IPv6 loopback"
        );
        let net = replay_on(ip).await;
        if std::net::TcpListener::bind((Ipv6Addr::LOCALHOST, net.addr(0).port())).is_ok() {
            break net;
        }
    };
    let mut hosts = Fixed::default();
    hosts.0.insert(
        "both.add.test".into(),
        vec![IpAddr::V6(Ipv6Addr::LOCALHOST), IpAddr::V4(ip)],
    );
    let urls = vec![format!("ws://both.add.test:{}", net.addr(0).port())];
    let added = run(
        &db,
        (hosts, std::slice::from_ref(&net)),
        &urls,
        census_gap(1),
        HOUR,
        true,
    )
    .await;
    all_added(&db, &added, &urls).await;
    assert_eq!(added.upgrades_ms, vec![HOUR]);
}

use crate::record;

const PIPE: crate::cli::Style = crate::cli::Style {
    tty: false,
    color: false,
    quiet: false,
    detail: false,
    cite: false,
    width: 80,
};
const TTY: crate::cli::Style = crate::cli::Style {
    tty: true,
    color: false,
    quiet: false,
    detail: false,
    cite: false,
    width: 80,
};

/// `doc` written as JSON and read back.
fn saved<T: serde::Serialize + serde::de::DeserializeOwned>(doc: &T) -> T {
    serde_json::from_str(&serde_json::to_string(doc).unwrap()).unwrap()
}

/// What `ask` reads. While the shared server stalls, a read of 10 s says nothing of its answer when its time ended, so
/// it is asked again.
async fn in_time<T>(ask: impl AsyncFn() -> Result<T, crate::cli::Failure>) -> T {
    let mut read = ask().await;
    for _ in 0..30 {
        match &read {
            Err(e) if e.problem.detail.contains("the time of the request ended") => {}
            _ => break,
        }
        read = ask().await;
    }
    read.unwrap()
}

// Property: the text of `event`, `event --relays`, `relay list`, `relay show`, `relay show --sessions` and `relay show
// --checks` on a record with sightings, sessions and checks is the rendering of the document that `--json` prints,
// written as JSON and read back: equal on a terminal and in a pipe, and not empty. Source of truth:
// docs/spec/cli.md#rules (the text is a rendering of the document and nothing more), docs/spec/cli.md#event and #relay.
#[tokio::test]
async fn text_renders_from_document() {
    use bigbrotr_store::ops::page::Page;

    use crate::cli::read::AsFile;
    use crate::cli::{EventArgs, PresenceWord, RelayListArgs, RelayShowArgs};
    use crate::event::{self, Read};
    use crate::render;
    use crate::render::form::Listing;
    use record::{DAY, HOUR, MIN, R};

    let db = record::database().await;
    let now = record::now_ms();
    record::registry(
        &db,
        &[
            R::active(1, "wss://a.example", 1, "up"),
            R::active(2, "wss://b.example", 2, "up"),
        ],
        now,
    )
    .await;
    record::rounds(&db, now - DAY, now).await;
    let mut rows = Vec::new();
    for at in [now - 3 * HOUR, now - 2 * HOUR, now - HOUR] {
        rows.extend(record::answered(1, 1, at));
    }
    rows.push(record::Chk::census("open", 2, 2, now - HOUR, "fail").reason("timeout"));
    record::checks(&db, &rows).await;
    let e = record::Ev {
        id: record::hex_of(1, 7),
        pubkey: record::hex_of(2, 7),
        kind: 1,
        created_at: u64::try_from((now - 2 * DAY) / 1000).unwrap(),
        tags: vec![vec!["t".into(), "attic".into()]],
        content: "first light".into(),
    };
    record::event(&db, &e).await;
    record::sighting(&db, &e, 1, now - 2 * DAY + 1_500).await;
    let covered = (e.created_at - 3_600, e.created_at + 3_600);
    record::session(&db, 81, 2, covered, now - DAY).await;
    record::session(&db, 82, 1, covered, now - DAY + MIN).await;
    let config = crate::config::Config {
        relays: crate::config::Relays::Listed(vec![
            bigbrotr_core::url::canonical("wss://a.example").unwrap(),
            bigbrotr_core::url::canonical("wss://b.example").unwrap(),
        ]),
        ..crate::config::Config::default()
    };
    let core = db.store_as(&db.reader().await).await;
    let core = crate::read::on(core, &db.postgres_url(), &config)
        .await
        .unwrap();

    let event::Named::Whole(input) = crate::event_reference(&e.id).unwrap() else {
        panic!("a whole id")
    };
    let mut args = EventArgs {
        reference: e.id.clone(),
        // The default is the time of the newest epoch of collect, which this record has none of.
        at: Some(Time::At(u64::try_from(now).unwrap())),
        raw: false,
        relays: false,
        presence: vec![PresenceWord::Absent, PresenceWord::Served],
        relay: None,
        scan: false,
        since: None,
        page: Page::default(),
    };
    let read = in_time(async || event::read(&core, &input, &args, now).await).await;
    let Read::Event(doc, listed) = read else {
        panic!("not the event")
    };
    args.relays = true;
    let read = in_time(async || event::read(&core, &input, &args, now).await).await;
    let Read::Relays(id) = read else {
        panic!("not the pages of the relays")
    };
    let filter = event::words(&args);
    let relays = in_time(async || event::relays(&core, &id, &filter, &args, None).await).await;
    assert_eq!(listed.len(), 1, "{listed:?}");
    assert_eq!(relays.items.len(), 2, "{relays:?}");
    let (doc_s, listed_s, relays_s) = (saved(doc.as_ref()), saved(&listed), saved(&relays));
    for style in [PIPE, TTY] {
        let text = render::event::event(&doc, &listed, &style);
        assert!(!text.is_empty());
        assert_eq!(text, render::event::event(&doc_s, &listed_s, &style));
        assert_eq!(
            render::event::relays(&relays, &filter, &style, &mut Listing::default()),
            render::event::relays(&relays_s, &filter, &style, &mut Listing::default())
        );
    }

    let mut list_args = RelayListArgs {
        scope: None,
        state: Vec::new(),
        health: Vec::new(),
        socket: Vec::new(),
        network: Vec::new(),
        nip: None,
        software: None,
        requires: None,
        writes: Vec::new(),
        country: Vec::new(),
        count_by: None,
        sort: None,
        file: AsFile::default(),
        page: Page::default(),
        candidates: false,
        q: None,
    };
    // An audit compared b.example, the statistics are up to yesterday, and a.example was never audited: the list by the
    // unexplained removals has it last, though its URL comes first.
    let yesterday = now.div_euclid(DAY) - 1;
    for sql in [
        format!(
            "INSERT INTO derived_state (tbl, done_ins, epoch, canon, kept_months, state, updated) \
             SELECT 'relay_removal_month', {yesterday}, 1, max(version), [], 'ok', now64(3) FROM relay_canon"
        ),
        format!(
            "WITH toYYYYMM(addMonths(toDate({yesterday}), -1)) AS last \
             INSERT INTO relay_removal_month (relay, month, w_month, ins, retention, superseded, deleted, expired, \
               unexplained, back, audited) \
             SELECT 2, last, last, {yesterday} - toDayOfMonth(toDate({yesterday})), 0, 1, 0, 0, 3, 0, 100"
        ),
        format!(
            "INSERT INTO sessions (id, relay, access, method, filter, t_from, t_to, started, ended, status, compared) \
             VALUES (83, 2, 'anon', 'neg', '{{\"since\":{0},\"until\":{1}}}', {0}, {1}, {2}, {2}, 'ok', 100)",
            covered.0,
            covered.1,
            (now - HOUR) / 1000
        ),
    ] {
        record::ch(&db, &sql).await;
    }
    let budget = bigbrotr_query::Budget::OPERATOR;
    for sort in [None, Some(super::Sort::UnexplainedShare)] {
        list_args.sort = sort;
        let filter = super::filter(&list_args);
        let list = core.relays(&filter, 100, None, budget).await.unwrap();
        let urls: Vec<&str> = list.items.iter().map(|i| i.url.as_str()).collect();
        let (a, b) = ("wss://a.example", "wss://b.example");
        assert_eq!(urls, if sort.is_none() { [a, b] } else { [b, a] });
        let list_s = saved(&list);
        let detail = crate::cli::Style {
            detail: true,
            ..TTY
        };
        for style in [PIPE, TTY, detail] {
            let text = render::relay::relays(&list, &style, &mut Listing::default());
            assert_eq!(
                text,
                render::relay::relays(&list_s, &style, &mut Listing::default())
            );
            if style.detail {
                let [audited, never] = [b, a].map(|url| {
                    let row = text.split_once(url).unwrap().1.lines().skip(1);
                    let facts: Vec<&str> = row.take_while(|l| l.starts_with("  ")).collect();
                    facts.join(" ")
                });
                assert!(audited.contains("keeps no limit seen"), "{text}");
                assert!(never.contains("keeps not audited"), "{text}");
            }
        }
    }
    let url = bigbrotr_core::url::canonical("wss://a.example").unwrap();
    let nip11 = format!(
        "INSERT INTO checks (type, host, relay, at, round, monitor, method, status, doc) \
         VALUES ('nip11', 1, 1, {}, 1, 1, 1, 'ok', unhex(repeat('aa', 32)))",
        (now - record::HOUR) / 1000
    );
    record::ch(&db, &nip11).await;
    let of_file = super::OfFile {
        auth: false,
        cold_per_relay: 1,
        own_hosts: Default::default(),
        postgres_url: db.postgres_url(),
    };
    for (sessions, checks, nip11) in [
        (false, false, false),
        (true, false, false),
        (false, true, false),
        (false, false, true),
    ] {
        let show = RelayShowArgs {
            relay: url.as_str().to_owned(),
            sessions,
            checks,
            nip11,
            check_type: None,
            since: None,
            until: None,
            page: Page::default(),
        };
        let file = (!sessions && !checks && !nip11).then_some(&of_file);
        let shown = in_time(async || super::shown(&core, &url, &show, file, None).await).await;
        for style in [PIPE, TTY] {
            let copy = match &shown {
                super::Shown::Relay(d) => super::Shown::Relay(Box::new(saved(d.as_ref()))),
                super::Shown::Sessions(d) => {
                    assert_eq!(d.items.len(), 1, "{d:?}");
                    super::Shown::Sessions(Box::new(saved(d.as_ref())))
                }
                super::Shown::Checks(d) => {
                    assert_eq!(d.items.len(), 7, "{d:?}");
                    super::Shown::Checks(Box::new(saved(d.as_ref())))
                }
                super::Shown::Nip11(d) => {
                    assert_eq!(d.items.len(), 1, "{d:?}");
                    super::Shown::Nip11(Box::new(saved(d.as_ref())))
                }
            };
            let [a, b] = [&shown, &copy].map(|s| s.text(&style, &mut Listing::default()));
            assert!(!a.is_empty());
            assert_eq!(a, b, "{shown:?}");
        }
    }
}

// Property: with a file that runs no collect, `relay show` says that the relay is not collected, also over the row that a
// collect of an earlier file left; with one that reads the relay it has that row. Source of truth: docs/spec/cli.md#status
// ("Where every kind of the file is `skip`"), and the row written here.
#[tokio::test]
async fn show_where_no_collect_runs() {
    use bigbrotr_store::ops::page::Page;
    use bigbrotr_store::pg::rows::relay_status::{self, Tick};

    let db = record::database().await;
    let now = record::now_ms();
    let url = bigbrotr_core::url::canonical("wss://a.example").unwrap();
    record::registry(&db, &[record::R::active(1, url.as_str(), 1, "up")], now).await;
    relay_status::upsert_changed(db.postgres(), std::time::SystemTime::now(), &[Tick::new(1)])
        .await
        .unwrap();
    let args = crate::cli::RelayShowArgs {
        relay: url.as_str().to_owned(),
        sessions: false,
        checks: false,
        nip11: false,
        check_type: None,
        since: None,
        until: None,
        page: Page::default(),
    };
    let monitor_only = crate::status::tests::monitor_only_start().config;
    for (config, runs) in [
        (crate::config::Config::default(), true),
        (monitor_only, false),
    ] {
        assert_eq!(config.collects(), runs);
        let store = db.store_as(&db.reader().await).await;
        let core = crate::read::on(store, &db.postgres_url(), &config).await;
        let core = core.unwrap();
        let file = super::OfFile {
            auth: false,
            cold_per_relay: 1,
            own_hosts: Default::default(),
            postgres_url: db.postgres_url(),
        };
        let shown = in_time(async || super::shown(&core, &url, &args, Some(&file), None).await);
        let super::Shown::Relay(doc) = shown.await else {
            panic!("not the relay")
        };
        assert_eq!((doc.relay.live.is_some(), doc.now.is_some()), (runs, runs));
        // No collect of this database gave a tick.
        assert_eq!(doc.collect, None);
        let text = crate::render::relay::relay(&doc, &TTY);
        assert_eq!(text.contains("not collected"), !runs, "{text}");
    }
}

// Property: a range from a span to a fixed instant that was in order on page 1, an hour ago, is kept by page 2, though the
// span alone now counts back to after its end; the same range as a new walk is refused. Source of truth:
// docs/spec/api.md#pagination ("All pages of a walk have one window") and #time-values, and the checks written here.
#[tokio::test]
async fn later_page_keeps_the_range() {
    use bigbrotr_core::time::Span;
    use bigbrotr_store::lookup::{self, CheckFilter};
    use bigbrotr_store::ops::page::Page;
    use record::{DAY, HOUR, MIN};

    let db = record::database().await;
    let now = record::now_ms();
    let url = bigbrotr_core::url::canonical("wss://a.example").unwrap();
    record::registry(&db, &[record::R::active(1, url.as_str(), 1, "up")], now).await;
    let then = now - HOUR;
    let at = [then - DAY + 20 * MIN, then - DAY + 10 * MIN];
    let rows = at.map(|at| record::Chk::census("open", 1, 1, at, "ok"));
    record::checks(&db, &rows).await;
    let store = db.store_as(&db.reader().await).await;
    let args = crate::cli::RelayShowArgs {
        relay: url.as_str().to_owned(),
        sessions: false,
        checks: true,
        nip11: false,
        check_type: None,
        since: Some(Time::Back(Span::Hours(24))),
        until: Some(Time::At(u64::try_from(then - DAY + 30 * MIN).unwrap())),
        page: Page {
            limit: Some(1),
            ..Page::default()
        },
    };
    let asked = CheckFilter {
        kind: None,
        since: args.since,
        until: args.until,
    };
    let first = lookup::checks(&store, &url, &asked, 1, None, then).await;
    let first = first.unwrap();
    assert_eq!(first.items[0].at_ms, at[0]);
    let config = crate::config::Config::default();
    let core = crate::read::on(store, &db.postgres_url(), &config)
        .await
        .unwrap();
    let page =
        async |cursor: Option<&str>| match super::shown(&core, &url, &args, None, cursor).await {
            Ok(super::Shown::Checks(page)) => Ok((page.items[0].at_ms, page.next)),
            Ok(other) => panic!("{other:?}"),
            Err(failure) => Err(failure.problem.title),
        };
    let second = page(first.next.as_deref()).await.unwrap();
    assert_eq!(second, (at[1], None));
    let refused = page(None).await.unwrap_err();
    assert_eq!(refused, "--since is after --until");
}

/// Property: the archive relay of this installation is rejected in any spelling, with no lookup and no connection, and
/// no row of it enters the registry. Source of truth: docs/spec/config.md#serve (the row `url`).
#[tokio::test]
async fn add_own_relay() {
    let db = TempDb::new().await;
    let own = bigbrotr_core::url::reference("wss://own.add.test/relay").unwrap();
    let coordination = Coordination::connect(&db.postgres_url()).await.unwrap();
    let writes = Coordination::connect(&db.postgres_url()).await.unwrap();
    let turns = Arc::new(Turns::new(0));
    let net = add::net(
        Guard::default().with_own(Some(own)),
        // it knows no name, so a lookup would give another answer
        Fixed::default(),
        turns.clone(),
        coordination,
        (1, census_gap(1), false),
    );
    let urls = ["WSS://Own.add.test:443/relay".to_owned()];
    let items = add::run(&urls, Arc::new(net), Arc::new(writes), turns).await;
    let item = items.unwrap().remove(0);
    assert_eq!(item.result, AddResult::Rejected, "{item:?}");
    assert!(item.reason.unwrap().contains("[serve] url"));
    let rows = db.postgres().query("SELECT FROM relay", &[]).await.unwrap();
    assert_eq!(rows.len(), 0);
}

// Property: `relay add` of a URL whose host has no new connection left does not dial: the URL is `waiting`, the replay
// relay counts no upgrade, and the candidate keeps 0 attempts, due at the hold of `relay add`. Source of truth:
// docs/spec/cli.md#relay (the CLI counts in the budget of the roles), docs/spec/collect.md#limits (60 new connections to
// a host, one back each minute), docs/spec/census.md#validation; the rows read here and the replay counters.
#[tokio::test]
async fn add_cap_reached() {
    let db = record::database().await;
    let ip = Ipv4Addr::new(127, 1, 3, 200);
    let net = replay_on(ip).await;
    let mut hosts = Fixed::default();
    hosts
        .0
        .insert("capped.add.test".into(), vec![IpAddr::V4(ip)]);
    record::registry(
        &db,
        &[record::R::active(
            1,
            "ws://capped.add.test:1/other",
            1,
            "up",
        )],
        HOUR,
    )
    .await;
    // All 60 are taken: they are back in an hour.
    db.postgres()
        .execute(
            "UPDATE host SET conns_full = to_timestamp($1::float8 / 1000) + interval '61 min'",
            &[&(HOUR as f64)],
        )
        .await
        .unwrap();
    let urls = vec![format!("ws://capped.add.test:{}", net.addr(0).port())];
    let added = run(
        &db,
        (hosts, std::slice::from_ref(&net)),
        &urls,
        census_gap(1),
        HOUR + 60_000,
        true,
    )
    .await;
    assert_eq!(
        added.items[0].result,
        AddResult::Waiting,
        "{:?}",
        added.items
    );
    assert!(
        added.items[0].reason.as_deref().unwrap().contains("budget"),
        "{:?}",
        added.items
    );
    assert!(added.upgrades_ms.is_empty());
    let url = bigbrotr_core::url::canonical(&urls[0]).unwrap();
    let row = db
        .postgres()
        .query_one(
            "SELECT status::text, attempts, (extract(epoch FROM next_attempt_at) * 1000)::bigint FROM candidate \
             WHERE url = $1",
            &[&url.as_str()],
        )
        .await
        .unwrap();
    let (status, attempts, next): (String, i16, i64) = (row.get(0), row.get(1), row.get(2));
    let hold = i64::try_from(bigbrotr_store::registry::ADD_HOLD.as_millis()).unwrap();
    assert_eq!(
        (status.as_str(), attempts, next),
        ("waiting", 0, HOUR + 60_000 + hold)
    );
}

// Property: where collect runs, `relay add` of a new path on the host of a relay leaves the live socket of that relay, whose
// row counts the dial, the 6 connections that are its part: with 6 of the 12 used it dials nothing and the URL is `waiting`;
// with no collect it goes. Source of truth: docs/spec/collect.md#live-only, the upgrades of the replay relay.
#[tokio::test]
async fn add_leaves_live_its_part() {
    for collects in [true, false] {
        let db = record::database().await;
        let net = replay_on(Ipv4Addr::LOCALHOST).await;
        let at = |path: &str| format!("ws://live.add.test:{}/{path}", net.addr(0).port());
        let known = record::R::active(100, &at("known"), 1, "up");
        record::registry(&db, &[known], HOUR).await;
        let connect = async || Coordination::connect(&db.postgres_url()).await.unwrap();
        let now = UNIX_EPOCH + Duration::from_millis(HOUR.unsigned_abs());
        for _ in 0..6 {
            let counts = connect().await.count_connection(RelayId(100), now).await;
            counts.unwrap();
        }
        let ip = vec![IpAddr::V4(Ipv4Addr::LOCALHOST)];
        let hosts = Fixed(HashMap::from([("live.add.test".to_owned(), ip)]));
        let turns = Arc::new(Turns::new(HOUR));
        let one = (1, census_gap(1), collects);
        let dialer = add::net(Guard::default(), hosts, turns.clone(), connect().await, one);
        let writes = Arc::new(connect().await);
        let items = add::run(&[at("new")], Arc::new(dialer), writes, turns).await;
        let (item, dials) = (items.unwrap().remove(0), net.counters(0).upgrades.len());
        let want = match collects {
            true => (AddResult::Waiting, 0),
            false => (AddResult::Added, 1),
        };
        assert_eq!((item.result, dials), want, "{item:?}");
    }
}

// Property: `relay add` of a `.onion` URL with Tor off queues it with no attempt, due at the hold of `relay add`, and
// says which key turns Tor on. Source of truth: docs/spec/census.md#networks ("Tor off by default"); the row read here.
#[tokio::test]
async fn add_of_an_onion_waits() {
    let db = record::database().await;
    let urls = vec![format!("ws://{}d.onion", "a".repeat(55))];
    let hosts = (Fixed::default(), &[][..]);
    let added = run(&db, hosts, &urls, census_gap(1), HOUR, true).await;
    let item = &added.items[0];
    assert_eq!(item.result, AddResult::Waiting, "{item:?}");
    let reason = item.reason.as_deref().unwrap();
    assert!(
        reason.contains("[collect] networks does not hold \"tor\""),
        "{reason}"
    );
    let row = db
        .postgres()
        .query_one(
            "SELECT status, attempts, (extract(epoch FROM next_attempt_at) * 1000)::bigint, network FROM candidate",
            &[],
        )
        .await
        .unwrap();
    let hold = i64::try_from(bigbrotr_store::registry::ADD_HOLD.as_millis()).unwrap();
    assert_eq!(
        (row.get(0), row.get(1), row.get(2), row.get(3)),
        ("waiting", 0_i16, HOUR + hold, "tor")
    );
}

// Property: with both roles on, nothing asks an unblocked relay on Tor while `networks` does not hold `"tor"`, and with it
// collect asks an active one. Source of truth: docs/spec/config.md, `networks` ("which networks are contacted"), and
// docs/spec/cli.md#relay (`next`).
#[test]
fn unblocked_on_a_network_that_is_off() {
    let url = canonical(&format!("ws://{}d.onion", "a".repeat(55))).unwrap();
    let runs = Askers {
        collect: true,
        census: true,
    };
    let mut config = crate::config::defaults().clone();
    let next = |config: &_, state| NextAsk::of(&url, state, config, runs);
    for state in [RelayState::Active, RelayState::Dormant] {
        assert_eq!(next(&config, state), NextAsk::NetworkOff);
    }
    config.networks.push(Network::Tor);
    assert_eq!(next(&config, RelayState::Active), NextAsk::Collect);
    assert_eq!(next(&config, RelayState::Dormant), NextAsk::Census);
}

// Property: the URLs of `relay add` are the arguments, then one URL per line of `--file`: blank lines, lines that start
// with `#` and the text after the URL (a comment of a seed list) are left out, a repeated URL stays an item; a file
// that is no UTF-8 text, and a file with no URL, refuse with exit 2 before any write or dial. Source of truth:
// docs/spec/cli.md#relay (`--file F|-`), docs/spec/census.md#seeds (the line form) and the files written here.
#[test]
fn file_lines() {
    let dir = std::env::temp_dir().join(format!("bigbrotr-relay-file-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    let file = |name: &str, bytes: &[u8]| {
        let path = dir.join(name);
        std::fs::write(&path, bytes).unwrap();
        crate::cli::RelayAddArgs {
            urls: vec!["wss://first.example".into()],
            file: Some(path),
        }
    };
    let args = file(
        "list.txt",
        b"# date: 2027-01-20\n\nwss://a.example  # 0.178 1\n  wss://b.example\nwss://a.example\n",
    );
    assert_eq!(
        add::inputs(&args).unwrap(),
        [
            "wss://first.example",
            "wss://a.example",
            "wss://b.example",
            "wss://a.example"
        ]
    );
    let binary = file("binary.txt", b"wss://a.example\n\xff\xfe\n");
    assert_eq!(
        add::inputs(&binary).unwrap_err().class,
        crate::cli::Class::Usage
    );
    let empty = crate::cli::RelayAddArgs {
        urls: Vec::new(),
        ..file("empty.txt", b"# no URL\n\n")
    };
    assert_eq!(
        add::inputs(&empty).unwrap_err().class,
        crate::cli::Class::Usage
    );
    std::fs::remove_dir_all(&dir).unwrap();
}

/// A candidate of `url` queued before, `waiting` with `attempts` failures and the reason `reason`.
async fn queued(db: &TempDb, url: &str, attempts: i16, reason: &str) {
    db.postgres()
        .execute(
            "INSERT INTO candidate (url, network, discovered_at, discovered_source, last_mentioned_at, status, \
               attempts, next_attempt_at, last_reason) \
             VALUES ($1, 'clearnet', now(), 'event', now(), 'waiting', $2, now(), $3)",
            &[&url, &attempts, &reason],
        )
        .await
        .unwrap();
}

/// The `attempts`, `last_reason` and `next_attempt_at` (Unix ms) of the candidate of `url`.
async fn candidate(db: &TempDb, url: &str) -> (i16, String, Option<i64>) {
    let row = db
        .postgres()
        .query_one(
            "SELECT attempts, coalesce(last_reason, ''), (extract(epoch FROM next_attempt_at) * 1000)::bigint \
             FROM candidate WHERE url = $1",
            &[&url],
        )
        .await
        .unwrap();
    (row.get(0), row.get(1), row.get(2))
}

// Property: `relay add` of a candidate queued before with 2 failures, whose attempt fails (`port-closed`), writes the
// failure on the count that `relay_add` read under the URL lock: 3 failures, the reason of the attempt, and the next
// attempt of the ladder that the item names. When a census attempt counts a failure of the same candidate while the
// attempt of `relay add` runs, the failure of `relay add` is not written: the item is `taken`, and the row keeps the
// count and the reason of the census. Source of truth: docs/spec/census.md#validation (each failure counts once, on
// the ladder), the candidate rows read here, and the listener of the test, which counts the census failure by SQL
// when the dial of `relay add` reaches it, before it answers.
#[tokio::test]
async fn add_queued_counts_once() {
    let db = TempDb::new().await;
    let closed = format!(
        "ws://closed.add.test:{}",
        free_port(Ipv4Addr::new(127, 1, 3, 151))
    );
    let listener = tokio::net::TcpListener::bind((Ipv4Addr::new(127, 1, 3, 152), 0))
        .await
        .unwrap();
    let bumped = format!(
        "ws://bumped.add.test:{}",
        listener.local_addr().unwrap().port()
    );
    for url in [&closed, &bumped] {
        queued(&db, url, 2, "timeout").await;
    }
    let resolver = || {
        let mut hosts = Fixed::default();
        hosts.0.insert(
            "closed.add.test".into(),
            vec![IpAddr::V4(Ipv4Addr::new(127, 1, 3, 151))],
        );
        hosts.0.insert(
            "bumped.add.test".into(),
            vec![IpAddr::V4(Ipv4Addr::new(127, 1, 3, 152))],
        );
        hosts
    };

    let added = run(
        &db,
        (resolver(), &[]),
        std::slice::from_ref(&closed),
        census_gap(1),
        HOUR,
        true,
    )
    .await;
    let item = &added.items[0];
    assert_eq!(
        (item.result, item.reason.as_deref()),
        (AddResult::Failed, Some("port-closed")),
        "{item:?}"
    );
    let (attempts, reason, next) = candidate(&db, &closed).await;
    assert_eq!((attempts, reason.as_str()), (3, "port-closed"));
    assert!(next.is_some_and(|n| n > HOUR), "{next:?}");
    assert_eq!(item.next_attempt_ms, next);

    let census = async {
        let (socket, _) = listener.accept().await.unwrap();
        db.postgres()
            .execute(
                "UPDATE candidate SET attempts = attempts + 1, last_reason = 'census' WHERE url = $1",
                &[&bumped],
            )
            .await
            .unwrap();
        drop(socket);
    };
    let (added, ()) = tokio::join!(
        run(
            &db,
            (resolver(), &[]),
            std::slice::from_ref(&bumped),
            census_gap(1),
            HOUR,
            true
        ),
        census
    );
    assert_eq!(added.items[0].result, AddResult::Taken, "{:?}", added.items);
    let (attempts, reason, _) = candidate(&db, &bumped).await;
    assert_eq!((attempts, reason.as_str()), (3, "census"));
}

/// A port of `ip` that the kernel gave and that nothing listens on now, so a SYN to it is refused.
fn free_port(ip: Ipv4Addr) -> u16 {
    let socket = std::net::TcpListener::bind((ip, 0)).unwrap();
    let port = socket.local_addr().unwrap().port();
    drop(socket);
    port
}

/// Property: with a list in the file, the line of a relay that is not on it says that the file is what collect reads,
/// for a new relay and for one that was known, and the lines to add name both; a relay of the list and a blocked one
/// say nothing of it. Without a list a new relay is active at once. Source of truth: docs/spec/cli.md#relays.
#[test]
fn an_added_relay_that_the_file_does_not_name() {
    use crate::config::Relays;
    use bigbrotr_core::doc::RelayState;
    use bigbrotr_core::url::canonical;
    use std::path::Path;
    let url = |host: &str| format!("wss://{host}.example.com");
    let item = |host: &str, result, state| AddItem {
        input: url(host),
        url: Some(url(host)),
        result,
        relay_id: Some(7),
        state: Some(state),
        reason: None,
        next_attempt_ms: None,
    };
    let items = || {
        vec![
            item("new", AddResult::Added, RelayState::Active),
            item("known", AddResult::Known, RelayState::Active),
            item("listed", AddResult::Known, RelayState::Active),
            item("blocked", AddResult::Known, RelayState::Blocked),
        ]
    };
    let unread = |relays: &Relays| -> (Vec<bool>, Option<Vec<String>>) {
        let doc = add::document(items(), relays, Path::new("bigbrotr.toml"));
        let shown = add::text(&doc, &TTY);
        let lines = shown.lines().take(4);
        let unread = lines.map(|l| l.ends_with(" · not read: the file names its relays"));
        (unread.collect(), doc.listed.map(|l| l.add))
    };
    let list = Relays::Listed(vec![canonical(&url("listed")).unwrap()]);
    let both = vec![url("new"), url("known")];
    assert_eq!(unread(&list), (vec![true, true, false, false], Some(both)));
    assert_eq!(unread(&Relays::Discovered), (vec![false; 4], None));
}
