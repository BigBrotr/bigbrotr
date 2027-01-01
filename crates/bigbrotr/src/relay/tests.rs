#![allow(clippy::unwrap_used, clippy::panic, clippy::as_conversions)]

//! `relay add` in this process: the pace of a list and the rules of each result; and the documents of the relay commands rendered from what they print with `--json`.

use std::collections::HashMap;
use std::net::{IpAddr, Ipv4Addr};
use std::sync::Arc;
use std::time::Duration;

use bigbrotr_core::doc::RelayState;
use bigbrotr_core::named::NamedIn;
use bigbrotr_core::pace::OwnHosts;
use bigbrotr_core::time::Time;
use bigbrotr_core::url::{Network, canonical};
use bigbrotr_core::{RelayId, clock};
use bigbrotr_net::dial::{Dns, Guard, Resolve};
use bigbrotr_pages::things::{RelayState as Stands, Standing};
use bigbrotr_replay::{Config, Handle, Rate, Server};
use bigbrotr_store::coordination::{Askers, Coordination};
use bigbrotr_store::pg::rows::named_url::{self, New, Waits};
use bigbrotr_store::testkit::TempDb;

use super::add::{self, AddItem, AddResult};
use super::{BlockDoc, BlockFormat, BlockPlan, NextAsk};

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
    let one = add::text(&doc(&["wss://relay.example.org"]), &TTY);
    assert!(
        one.ends_with("    \"wss://relay.example.org\",\n  then: bigbrotr apply\n"),
        "{one}"
    );
    let two = add::text(&doc(&["wss://a.example", "wss://b.example"]), &TTY);
    let end = "    \"wss://a.example\",\n    \"wss://b.example\",\n  then: bigbrotr apply\n";
    assert!(two.ends_with(end), "{two}");
    assert!(!add::text(&doc(&[]), &TTY).contains("collect"));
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

/// `relay add` of `urls`, whose names `hosts` resolves, with `gap` between two turns.
async fn add_all(
    db: &TempDb,
    hosts: Fixed,
    urls: &[String],
    (gap, collects): (Duration, bool),
) -> Vec<AddItem> {
    let asks = add::Asks {
        guard: Guard::default().with_own(canonical("wss://own.add.test/relay").ok()),
        resolver: hosts,
        pg: Coordination::connect(&db.postgres_url()).await.unwrap(),
        own_hosts: OwnHosts::default(),
        collects,
        pace: add::pace(urls.len(), gap),
    };
    add::run(urls, Arc::new(asks)).await.unwrap()
}

/// What PostgreSQL knows of the address `url` that waits: whether a person named it, its reason, its next turn, and that of
/// its door.
async fn waits(db: &TempDb, url: &str) -> (bool, Option<String>, i64, Option<(String, i64)>) {
    let sql = "SELECT n.named_in = 'person', n.reason, (extract(epoch FROM n.next_at) * 1000)::bigint, d.reason, \
                 (extract(epoch FROM d.next_at) * 1000)::bigint \
               FROM named_url n LEFT JOIN door d USING (host, port) WHERE n.url = $1";
    let url = canonical(url).unwrap();
    let row = db
        .postgres()
        .query_one(sql, &[&url.as_str()])
        .await
        .unwrap();
    let door: Option<String> = row.get(3);
    (
        row.get(0),
        row.get(1),
        row.get(2),
        door.map(|why| (why, row.get(4))),
    )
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

/// A list of relays is asked with a turn for each, none of them at once, and each that answers is a relay of the registry
/// that an operator named. One URL waits for no turn.
#[tokio::test]
async fn add_list_paced() {
    let db = TempDb::new().await;
    let (hosts, nets, urls) = listed(6).await;
    let gap = Duration::from_millis(200);
    let items = add_all(&db, hosts, &urls, (gap, false)).await;
    for (item, url) in items.iter().zip(&urls) {
        assert_eq!(item.result, AddResult::Added, "{item:?}");
        let url = canonical(url).unwrap();
        assert_eq!(item.url.as_deref(), Some(url.as_str()));
        let sql = "SELECT id, state::text, discovered_source FROM relay_url WHERE url = $1";
        let row = db
            .postgres()
            .query_one(sql, &[&url.as_str()])
            .await
            .unwrap();
        let id = item.relay_id.and_then(|id| i32::try_from(id).ok());
        assert_eq!(
            (Some(row.get(0)), row.get(1), row.get(2)),
            (id, "active", "person")
        );
    }
    let left = db.postgres().query("SELECT FROM named_url", &[]).await;
    assert_eq!(left.unwrap().len(), 0);
    let ups = nets.iter().flat_map(|n| n.counters(0).upgrades);
    let (first, last) = ups.fold(
        (None, None),
        |(a, b): (Option<tokio::time::Instant>, Option<tokio::time::Instant>), at| {
            (Some(a.map_or(at, |a| a.min(at))), b.max(Some(at)))
        },
    );
    let took = last.unwrap() - first.unwrap();
    assert!(took >= gap * 5 - Duration::from_millis(50), "{took:?}");
    assert!(add::pace(1, gap).is_none());
}

use crate::record;

const TTY: crate::cli::Style = crate::cli::Style {
    tty: true,
    color: false,
    quiet: false,
    detail: false,
    width: 80,
};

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
        readings: false,
        checks: false,
        nip11: false,
        check_type: None,
        since: None,
        until: None,
        page: Page::default(),
    };
    let monitor_only = crate::status::tests::only_measures().0;
    for (config, runs) in [
        (crate::settings::Settings::default(), true),
        (monitor_only, false),
    ] {
        assert_eq!(config.collects(), runs);
        let store = db.store_as(&db.reader().await).await;
        let core = crate::read::on(store, &db.postgres_url(), &config).await;
        let core = core.unwrap();
        let file = super::OfFile {
            auth: false,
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
        readings: false,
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
    let config = crate::settings::Settings::default();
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
/// no row of it is written. Source of truth: docs/spec/config.md#serve (the row `url`).
#[tokio::test]
async fn add_own_relay() {
    let db = TempDb::new().await;
    // it knows no name, so a lookup would give another answer
    let urls = ["WSS://Own.add.test:443/relay".to_owned()];
    let item = add_all(&db, Fixed::default(), &urls, (Duration::ZERO, false))
        .await
        .remove(0);
    assert_eq!(item.result, AddResult::Rejected, "{item:?}");
    assert!(item.reason.unwrap().contains("[serve] url"));
    for table in ["relay_url", "named_url"] {
        let rows = db
            .postgres()
            .query(&format!("SELECT FROM {table}"), &[])
            .await;
        assert_eq!(rows.unwrap().len(), 0);
    }
}

// Property: a URL whose host has no new connection left is not dialled; it waits, and collect asks it after the hold.
// Where collect runs, a new path on the host of a relay leaves the live socket of that relay, whose row counts the dial,
// the 5 connections that are its part: with 7 of the 12 used nothing goes; with no collect it goes. Source of truth:
// docs/spec/collect.md#limits and #live-only, the upgrades of the replay relay.
#[tokio::test]
async fn add_keeps_to_the_budget() {
    for (spent, collects, goes) in [
        (
            "host SET conns_full = now() + interval '61 min'",
            false,
            false,
        ),
        (
            "relay_status SET conns_full = now() + interval '35 min'",
            true,
            false,
        ),
        (
            "relay_status SET conns_full = now() + interval '35 min'",
            false,
            true,
        ),
    ] {
        let db = record::database().await;
        let net = replay_on(Ipv4Addr::LOCALHOST).await;
        let at = |path: &str| format!("ws://live.add.test:{}/{path}", net.addr(0).port());
        let known = record::R::active(100, &at("known"), 1, "up");
        record::registry(&db, &[known], clock::now_ms()).await;
        let pg = Coordination::connect(&db.postgres_url()).await.unwrap();
        pg.count_connection(RelayId(100), clock::now())
            .await
            .unwrap();
        db.postgres()
            .execute(&format!("UPDATE {spent}"), &[])
            .await
            .unwrap();
        let ip = vec![IpAddr::V4(Ipv4Addr::LOCALHOST)];
        let hosts = Fixed(HashMap::from([("live.add.test".to_owned(), ip)]));
        let item = add_all(&db, hosts, &[at("new")], (Duration::ZERO, collects))
            .await
            .remove(0);
        let dials = net.counters(0).upgrades.len();
        if goes {
            assert_eq!((item.result, dials), (AddResult::Added, 1), "{item:?}");
            continue;
        }
        assert_eq!((item.result, dials), (AddResult::Waiting, 0), "{item:?}");
        assert!(item.reason.unwrap().contains("budget"));
        let (is_by_hand, _, next_ms, door) = waits(&db, &at("new")).await;
        assert!(is_by_hand && next_ms > clock::now_ms() + 500_000 && door.is_none());
        assert_eq!(
            item.next_attempt_ms.map(|ms| ms / 1_000),
            Some(next_ms / 1_000)
        );
    }
}

// Property: a `.onion` URL with Tor off waits with no attempt, and the line says which key turns Tor on. Source of truth:
// docs/spec/collect.md#tor; the row read here.
#[tokio::test]
async fn add_of_an_onion_waits() {
    let db = TempDb::new().await;
    let urls = vec![format!("ws://{}d.onion", "a".repeat(55))];
    let item = add_all(&db, Fixed::default(), &urls, (Duration::ZERO, false))
        .await
        .remove(0);
    assert_eq!(item.result, AddResult::Waiting, "{item:?}");
    let reason = item.reason.unwrap();
    assert!(
        reason.contains("[collect] networks does not hold \"tor\""),
        "{reason}"
    );
    assert!(waits(&db, &urls[0]).await.0);
}

/// An address that an event named and that failed for a day is asked at once when a person names it, and is of that person
/// then. That it fails again is written on the same run of failures: its next turn is as rare as before.
#[tokio::test]
async fn add_of_an_address_that_waits() {
    let db = TempDb::new().await;
    let ip = Ipv4Addr::new(127, 1, 3, 151);
    let url = format!("ws://closed.add.test:{}", free_port(ip));
    let day = Duration::from_hours(24);
    let (begun, pg) = (clock::now() - day, db.postgres());
    let named = New {
        url: canonical(&url).unwrap(),
        named_in: NamedIn::Tag,
        named_by: Some([7; 32]),
    };
    let own = Coordination::connect(&db.postgres_url()).await.unwrap();
    own.names_add(std::slice::from_ref(&named), begun)
        .await
        .unwrap();
    let shut = Waits {
        since: begun,
        next_at: clock::now() + day,
        reason: "timeout",
    };
    named_url::shut(pg, &named.url, shut).await.unwrap();
    let hosts = Fixed(HashMap::from([(
        "closed.add.test".to_owned(),
        vec![IpAddr::V4(ip)],
    )]));
    let item = add_all(
        &db,
        hosts,
        std::slice::from_ref(&url),
        (Duration::ZERO, false),
    )
    .await
    .remove(0);
    let said = (item.result, item.reason.as_deref());
    assert_eq!(said, (AddResult::Failed, Some("port-closed")), "{item:?}");
    let (is_by_hand, _, _, door) = waits(&db, &url).await;
    let (why, next_ms) = door.unwrap();
    assert!(is_by_hand && why == "port-closed");
    assert!(next_ms > clock::now_ms() + 12 * 3_600_000, "{next_ms}");
    assert_eq!(
        item.next_attempt_ms.map(|ms| ms / 1_000),
        Some(next_ms / 1_000)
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
    let mut config = crate::settings::Settings::default();
    let next = |config: &crate::settings::Settings, state| NextAsk::of(&url, state, config, runs);
    for state in [RelayState::Active, RelayState::Dormant] {
        assert_eq!(next(&config, state), NextAsk::NetworkOff);
    }
    config.collect.networks.push(Network::Tor);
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
    use crate::settings::value::Relays;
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
            item("blocked", AddResult::Known, RelayState::Excluded),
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

#[test]
fn the_question_of_a_block() {
    let plan = |connected, events| BlockPlan {
        now: Standing {
            state: Stands::Online,
            since: Some(1),
        },
        connected,
        events,
    };
    let of = |was: &str, plan: Option<BlockPlan>| {
        super::question(&BlockDoc {
            format: BlockFormat::V1,
            ok: true,
            url: "wss://r.example".into(),
            relay_id: plan.map(|_| 7),
            was: was.into(),
            changed: false,
            dry_run: true,
            plan,
        })
    };
    let quiet = "Nobody asks it any more, and nothing new is stored from it.\n";
    assert_eq!(
        of("active", Some(plan(true, Some(12_881)))),
        format!(
            "Block wss://r.example (relay 7, active, online)?\ncollect closes its connections within a minute.\n{quiet}\
             Its 12,881 events stay in the record.\n"
        )
    );
    assert_eq!(
        of("alias", Some(plan(false, None))),
        format!(
            "Block wss://r.example (relay 7, alias)?\ncollect has no connection to it now.\n{quiet}What it gave stays in \
             the record.\n"
        )
    );
    let of_none = of("unknown", None);
    assert!(of_none.starts_with("Block wss://r.example (no relay of the registry)?\n"));
}
