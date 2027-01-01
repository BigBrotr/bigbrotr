//! `lookup::address_counts` on the engines of compose.yaml: the addresses beside each relay count
//! (docs/spec/census.md#reading, docs/spec/api.md#res-relays). The rows go in through the census writer and the writer
//! of collect; each expected count is stated from the rows written here and the rule, never read from the function.

use std::net::Ipv4Addr;

use bigbrotr_core::RelayId;
use bigbrotr_core::doc::{CheckStatus, Network};
use bigbrotr_core::relay_state::CheckReason;
use bigbrotr_store::Store;
use bigbrotr_store::lookup::{self, AddressCount};
use bigbrotr_store::testkit::{self, TempDb};
use bigbrotr_store::writer::{CensusEpoch, CheckKind, CheckRow, HostCopy, RelayCopy, Round};

/// 2026-12-09 22:13:20 UTC: the time of the oldest row.
const T0: i64 = 1_796_854_400_000;
/// The relays from this id up are tor relays on the one host `ONION_HOST`.
const TOR: u32 = 900;
const ONION_HOST: u32 = 900;
const ONION: &str = "2gzyxa5ihm7nsggfxnu52rck2vv4rvmdlkiu3zzui5du4xyclen53wid.onion";

fn ip(last: u8) -> Option<Ipv4Addr> {
    Some(Ipv4Addr::new(192, 0, 2, last))
}

fn ids(relays: &[u32]) -> Vec<RelayId> {
    relays.iter().copied().map(RelayId).collect()
}

fn counted(addresses: u64, cdn: u64) -> Option<AddressCount> {
    Some(AddressCount { addresses, cdn })
}

/// The host of `relay`: a clearnet relay is alone on its host, of the same id; the tor relays share `ONION_HOST`.
fn host_of(relay: u32) -> u32 {
    if relay >= TOR { ONION_HOST } else { relay }
}

/// The copies of `relay` and its host, as the census pushes them before a row of the relay.
fn copies(relay: u32) -> (HostCopy, RelayCopy) {
    let (name, network, url) = if relay >= TOR {
        (
            ONION.to_owned(),
            Network::Tor,
            format!("ws://{ONION}/p{relay}"),
        )
    } else {
        let name = format!("r{relay}.example.com");
        let url = format!("wss://{name}");
        (name, Network::Clearnet, url)
    };
    (
        HostCopy {
            id: host_of(relay),
            name,
            network,
        },
        RelayCopy {
            id: RelayId(relay),
            url,
            network,
            host: host_of(relay),
            norm_version: 1,
            secret_path: false,
            discovered_at_ms: T0 - 86_400_000,
            discovered_source: "seed".to_owned(),
        },
    )
}

/// An `open` check of `relay` at `at_ms` with `status`, the IPv4 address `ip` (mapped) and the provider `cdn`. A
/// `fail` has reason `timeout`, a `skip` and an `unknown` reason `monitor`, as the census writes them.
fn open(relay: u32, at_ms: i64, status: CheckStatus, ip: Option<Ipv4Addr>, cdn: &str) -> CheckRow {
    let mut c = CheckRow::new(CheckKind::Open, host_of(relay), relay, at_ms, status);
    c.method = 1;
    c.ip = ip.map(|ip| ip.to_ipv6_mapped());
    c.cdn = cdn.to_owned();
    c.reason = match status {
        CheckStatus::Ok => None,
        CheckStatus::Fail => Some(CheckReason::Timeout),
        CheckStatus::Skip | CheckStatus::Unknown => Some(CheckReason::Monitor),
    };
    c
}

/// The rows of `relay` and its host in the registry, from which the writer of collect makes their copies.
async fn register(db: &TempDb, relay: u32) {
    let (host, relay) = copies(relay);
    let (id, host_id) = (relay.id.0, host.id);
    let network = if host.id == ONION_HOST {
        "tor"
    } else {
        "clearnet"
    };
    let sql = format!(
        "INSERT INTO host (id, name, network) OVERRIDING SYSTEM VALUE VALUES ({host_id}, '{}', '{network}') \
           ON CONFLICT DO NOTHING; \
         INSERT INTO relay_url (id, url, norm_version, host, network, state, state_at, discovered_at, discovered_source) \
           OVERRIDING SYSTEM VALUE VALUES ({id}, '{}', 1, {host_id}, '{network}', 'active', now(), now(), 'seed') \
           ON CONFLICT DO NOTHING",
        host.name, relay.url
    );
    db.postgres().batch_execute(&sql).await.unwrap();
}

/// Writes `checks` through the census writer as one epoch of round `round`, with the copies they cite.
async fn census(db: &TempDb, round: u32, checks: Vec<CheckRow>) {
    let mut e = CensusEpoch::new();
    let r = Round::open(round, 1);
    for c in checks {
        register(db, c.relay).await;
        let (host, relay) = copies(c.relay);
        e.push_host_copy(host).unwrap();
        e.push_relay_copy(relay).unwrap();
        e.push_check(&r, c).unwrap();
    }
    db.census_writer()
        .await
        .commit_census(&mut e)
        .await
        .unwrap();
}

/// Writes an `ok` open row of collect (`collect-v1`, method 128) for `relay` at `at_ms` on `ip`, through the writer
/// of collect in epoch `number`. The census wrote the copies of the relay before.
async fn collect(db: &TempDb, number: u64, relay: u32, at_ms: i64, ip: Option<Ipv4Addr>) {
    let mut e = testkit::epoch(number);
    let mut c = open(relay, at_ms, CheckStatus::Ok, ip, "");
    c.method = 128;
    e.push_check(c).unwrap();
    testkit::seal(&mut e, at_ms, at_ms);
    db.writer().await.commit(&e).await.unwrap();
}

/// The counts of `set` by the test's own SQL: the newest row of each relay by a window over its rows, then the
/// distinct addresses with and without a provider.
async fn by_sql(db: &TempDb, set: &[RelayId]) -> Option<AddressCount> {
    let list = set
        .iter()
        .map(|r| r.0.to_string())
        .collect::<Vec<_>>()
        .join(", ");
    let (addresses, cdn) = db
        .clickhouse()
        .query(&format!(
            "SELECT uniqExactIf(ip, cdn = ''), uniqExactIf(ip, cdn != '') FROM \
               (SELECT ip, cdn, row_number() OVER (PARTITION BY relay_url_id ORDER BY at DESC) AS n FROM checks \
                WHERE type = 'open' AND written_by < 128 AND status IN ('ok', 'fail') AND relay_url_id IN ({list})) \
             WHERE n = 1 AND ip IS NOT NULL"
        ))
        .fetch_one::<(u64, u64)>()
        .await
        .unwrap();
    counted(addresses, cdn)
}

/// The fixture of the counts: 9 relays, each with an older `ok` row on an address of its own, then a newer row: 3 on
/// .1, 3 on .2 (one of them a `fail`), 3 on .3 with the provider `cloudflare`.
async fn nine_relays(db: &TempDb) {
    let mut checks = Vec::new();
    for n in 1..=9_u32 {
        let last = u8::try_from(100 + n).unwrap();
        checks.push(open(n, T0, CheckStatus::Ok, ip(last), ""));
        let at = T0 + 60_000;
        checks.push(match n {
            1..=3 => open(n, at, CheckStatus::Ok, ip(1), ""),
            4 => open(n, at, CheckStatus::Fail, ip(2), ""),
            5 | 6 => open(n, at, CheckStatus::Ok, ip(2), ""),
            _ => open(n, at, CheckStatus::Ok, ip(3), "cloudflare"),
        });
    }
    census(db, 1, checks).await;
}

// Property: the addresses of a set of relays are the distinct addresses that the newest census `open` row of each
// used, the CDN addresses apart: 6 relays on 2 addresses (one of them on a `fail`, which ran) and 3 relays on 1
// address with a provider give, for the 9, 2 addresses and 1 CDN address, though each relay also has an older row on
// an address of its own. Two sets that share an address and the CDN address each count them, and each count equals the
// test's own SQL. Hostile: a set that names a relay twice and an id that no row names; the sets come back in their
// order. Source of truth: the rows written here, and a window over `checks` by SQL.
#[tokio::test]
async fn address_counts() {
    let db = TempDb::without_fsync().await;
    nine_relays(&db).await;
    let all = ids(&[1, 2, 3, 4, 5, 6, 7, 8, 9]);
    let a = ids(&[1, 2, 7]);
    let b = ids(&[3, 4, 8, 9, 3, 77_777]);
    let got = lookup::address_counts(db.store(), &[all.clone(), a.clone(), b.clone()])
        .await
        .unwrap();
    assert_eq!(got, [counted(2, 1), counted(1, 1), counted(2, 1)]);
    for (set, n) in [all, a, b].iter().zip(&got) {
        assert_eq!(*n, by_sql(&db, set).await, "{set:?}");
    }
}

// Property: only the newest census `open` row of a relay that ran (`ok` or `fail`) gives its address, and an address
// is in the CDN ranges by its newest row. A relay whose newest row has no address, after one that had, counts none
// (the trap of `argMax` over a Nullable column, which skips a NULL). A `skip` and then an `unknown` row with another
// address, newer than an `ok`, change nothing. An `ok` open of collect, newer than the census row and on another
// address, changes nothing. Two relays on one address whose rows disagree on the provider count it once, in the class
// of its newest row, in every set: the CDN class when the newest names a provider, the other class when it names
// none; of two rows at one time, the one that names a provider. Two tor relays on one onion host count its host name
// once. Source of truth: the rows written here and the rule of docs/spec/census.md#reading.
#[tokio::test]
async fn address_counts_newest_row() {
    let db = TempDb::without_fsync().await;
    let t = |s: i64| T0 + s * 1_000;
    census(
        &db,
        1,
        vec![
            open(20, t(0), CheckStatus::Ok, ip(20), ""),
            open(20, t(1), CheckStatus::Fail, None, ""),
            open(21, t(0), CheckStatus::Ok, ip(21), ""),
            open(21, t(1), CheckStatus::Skip, None, ""),
            open(21, t(2), CheckStatus::Unknown, ip(121), ""),
            open(22, t(0), CheckStatus::Ok, ip(21), ""),
            open(23, t(0), CheckStatus::Ok, ip(23), ""),
            open(24, t(0), CheckStatus::Ok, ip(23), ""),
            open(25, t(0), CheckStatus::Ok, ip(25), ""),
            open(26, t(1), CheckStatus::Ok, ip(25), "cloudflare"),
            open(27, t(0), CheckStatus::Ok, ip(27), "fastly"),
            open(28, t(1), CheckStatus::Ok, ip(27), ""),
            open(29, t(3), CheckStatus::Ok, ip(29), ""),
            open(30, t(3), CheckStatus::Ok, ip(29), "akamai"),
            open(TOR + 1, t(0), CheckStatus::Ok, None, ""),
            open(TOR + 2, t(0), CheckStatus::Fail, None, ""),
        ],
    )
    .await;
    collect(&db, 1, 23, t(5), ip(123)).await;

    let cases: [(&[u32], Option<AddressCount>); 13] = [
        (&[20], counted(0, 0)),
        (&[21], counted(1, 0)),
        (&[21, 22], counted(1, 0)),
        (&[23], counted(1, 0)),
        (&[23, 24], counted(1, 0)),
        (&[25], counted(0, 1)),
        (&[25, 26], counted(0, 1)),
        (&[27], counted(1, 0)),
        (&[27, 28], counted(1, 0)),
        (&[29, 30], counted(0, 1)),
        (&[TOR + 1], counted(1, 0)),
        (&[TOR + 1, TOR + 2], counted(1, 0)),
        (
            &[20, 21, 22, 23, 24, 25, 26, 27, 28, 29, 30, TOR + 1, TOR + 2],
            counted(4, 2),
        ),
    ];
    let sets: Vec<Vec<RelayId>> = cases.iter().map(|(set, _)| ids(set)).collect();
    let got = lookup::address_counts(db.store(), &sets).await.unwrap();
    for ((set, want), got) in cases.iter().zip(&got) {
        assert_eq!(got, want, "{set:?}");
    }
    assert_eq!(got.len(), cases.len());
}

// Property: `reader` and `census`, the ClickHouse users of the CLI and of the census, read the same counts as the
// admin user, under their own grants and the limits of `bb_reader`. A relay with no `ok` or `fail` census `open` row
// has no count, which is no 0: one with only a `skip`, a tor relay with only an `unknown` (the proxy down) and a `read`,
// a relay with only a collect `open`; so does an id with no row. Beside a checked relay it adds nothing, and an empty
// set has 0. Restricted: the two users, never the admin. Source of truth: the rows written here.
#[tokio::test]
async fn address_counts_users() {
    let db = TempDb::without_fsync().await;
    nine_relays(&db).await;
    let mut read = CheckRow::new(CheckKind::Read, ONION_HOST, TOR + 3, T0, CheckStatus::Ok);
    read.method = 1;
    census(
        &db,
        2,
        vec![
            open(TOR + 1, T0, CheckStatus::Ok, None, ""),
            open(TOR + 3, T0, CheckStatus::Unknown, None, ""),
            read,
            open(50, T0, CheckStatus::Skip, None, ""),
            open(51, T0 - 1, CheckStatus::Skip, None, ""),
        ],
    )
    .await;
    collect(&db, 1, 51, T0, ip(51)).await;

    let sets = [
        ids(&[1, 2, 3, 4, 5, 6, 7, 8, 9]),
        ids(&[TOR + 1]),
        ids(&[TOR + 3]),
        ids(&[50]),
        ids(&[51]),
        ids(&[u32::MAX]),
        ids(&[50, TOR + 1, u32::MAX]),
        Vec::new(),
    ];
    let want = [
        counted(2, 1),
        counted(1, 0),
        None,
        None,
        None,
        None,
        counted(1, 0),
        counted(0, 0),
    ];
    assert_eq!(
        lookup::address_counts(db.store(), &sets).await.unwrap(),
        want
    );
    for user in [db.reader().await, "census".to_owned()] {
        let store: Store = db.store_as(&user).await;
        let got = lookup::address_counts(&store, &sets).await;
        assert_eq!(got.unwrap(), want, "{user}");
    }
    let none: [Vec<RelayId>; 0] = [];
    assert_eq!(lookup::address_counts(db.store(), &none).await.unwrap(), []);
}

// Property: a read while census epochs land gives the counts of one committed epoch, never a mix of two. Each epoch
// moves all 10 relays at once, by turns onto 1 address, or onto 1 address and 1 CDN address; 12 epochs land while
// `reader` reads again and again. Each read is the state before the first epoch or one of the two states, and the read
// after the last epoch is its state. Race: the inserts and the reads at once. Source of truth: the rows of each epoch,
// written in one insert of `checks`.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn address_counts_one_state() {
    let db = TempDb::without_fsync().await;
    let reader = db.store_as(&db.reader().await).await;
    let set = [ids(&[40, 41, 42, 43, 44, 45, 46, 47, 48, 49])];
    let (one, two) = (counted(1, 0), counted(1, 1));
    let epochs = 12_u32;
    let done = std::sync::atomic::AtomicBool::new(false);
    let write = async {
        for k in 1..=epochs {
            let at = T0 + i64::from(k) * 1_000;
            let checks = (40..50)
                .map(|r| match (k % 2, r < 45) {
                    (1, _) => open(r, at, CheckStatus::Ok, ip(40), ""),
                    (_, true) => open(r, at, CheckStatus::Ok, ip(41), ""),
                    (_, false) => open(r, at, CheckStatus::Ok, ip(42), "cloudflare"),
                })
                .collect();
            census(&db, k, checks).await;
        }
        done.store(true, std::sync::atomic::Ordering::SeqCst);
    };
    let read = async {
        let mut reads = 0_u32;
        while !done.load(std::sync::atomic::Ordering::SeqCst) {
            let got = lookup::address_counts(&reader, &set).await.unwrap();
            assert!([None, one, two].contains(&got[0]), "{got:?}");
            reads += 1;
        }
        reads
    };
    let ((), reads) = tokio::join!(write, read);
    assert!(reads > 0);
    assert_eq!(lookup::address_counts(&reader, &set).await.unwrap(), [two]);
}
