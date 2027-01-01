//! The `endpoint` doors of `Store` (docs/spec/data.md#postgresql, `endpoint`): the key of the endpoint and parent path
//! of each relay of the registry (docs/spec/census.md#alias-test) with the row of that key, and the write of one result
//! of step 1. The checks write and read the rows with SQL written here, never with the row functions behind the doors.
#![allow(clippy::unwrap_used, clippy::panic)]

use std::collections::BTreeMap;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use bigbrotr_core::RelayId;
use bigbrotr_store::pg::rows::endpoint::{Endpoint, Random, Scheme, Step1};
use bigbrotr_store::pg::{EndpointKey, RelayEndpoint};
use bigbrotr_store::testkit::TempDb;
use bigbrotr_store::{Error, Store};

/// 2026-12-09 00:00:00 UTC.
const DAY_START: u64 = 1_796_774_400;
const H: Option<&str> = Some("h.example.com");

fn t(secs: u64) -> SystemTime {
    UNIX_EPOCH + Duration::from_secs(secs)
}

/// The columns of an `endpoint` row after its key: `catch_all`, `catch_all_at`, `random_access`, `random_event`,
/// `random_doc_norm`.
type Columns = (
    Option<bool>,
    Option<SystemTime>,
    Option<String>,
    Option<bool>,
    Option<Vec<u8>>,
);

/// The key as the test writes it: host name, scheme, port, parent path.
type Key = (&'static str, &'static str, i32, &'static str);

async fn host(pg: &tokio_postgres::Client, name: &str) -> i32 {
    pg.query_one(
        "INSERT INTO host (name, network) VALUES ($1, 'clearnet') RETURNING id",
        &[&name],
    )
    .await
    .unwrap()
    .get(0)
}

/// A relay row with `url` as stored, on the host named `host`, and its id. With no host it is an import pseudo relay.
async fn relay(pg: &tokio_postgres::Client, url: &str, host: Option<&str>) -> RelayId {
    let network = host.map_or("import", |_| "clearnet");
    let id: i32 = pg
        .query_one(
            "INSERT INTO relay_url (url, norm_version, host, network, state, state_at, discovered_at, \
               discovered_source) \
             VALUES ($1, 1, (SELECT id FROM host WHERE name = $2), $3, 'active', now(), now(), 'operator') \
             RETURNING id",
            &[&url, &host, &network],
        )
        .await
        .unwrap()
        .get(0);
    RelayId(u32::try_from(id).unwrap())
}

async fn put_row(pg: &tokio_postgres::Client, key: Key, c: &Columns) {
    pg.execute(
        "INSERT INTO endpoint (host, scheme, port, parent, catch_all, catch_all_at, random_access, random_event, \
           random_doc_norm) \
         VALUES ((SELECT id FROM host WHERE name = $1), $2, $3, $4, $5, $6, $7, $8, $9)",
        &[&key.0, &key.1, &key.2, &key.3, &c.0, &c.1, &c.2, &c.3, &c.4],
    )
    .await
    .unwrap();
}

/// The test's own `SELECT` of the row of `key`.
async fn select(pg: &tokio_postgres::Client, key: &EndpointKey) -> Option<Columns> {
    pg.query_opt(
        "SELECT catch_all, catch_all_at, random_access, random_event, random_doc_norm FROM endpoint \
         WHERE host = $1 AND scheme = $2 AND port = $3 AND parent = $4",
        &[&key.host, &key.scheme.as_str(), &key.port, &key.parent],
    )
    .await
    .unwrap()
    .map(|r| (r.get(0), r.get(1), r.get(2), r.get(3), r.get(4)))
}

/// Every row of `endpoint` as text, in key order: what a refused write must leave as it was.
async fn dump(pg: &tokio_postgres::Client) -> Vec<String> {
    pg.query(
        "SELECT e::text FROM endpoint e ORDER BY host, scheme, port, parent",
        &[],
    )
    .await
    .unwrap()
    .iter()
    .map(|r| r.get(0))
    .collect()
}

/// The columns that `row` stands for, by the rule of the table: the answers of the random path only when catch-all.
fn columns(row: &Endpoint) -> Columns {
    let (catch_all, random) = match &row.step1 {
        Step1::NoResult => (None, None),
        Step1::ByPath => (Some(false), None),
        Step1::CatchAll(r) => (Some(true), Some(r)),
    };
    (
        catch_all,
        row.catch_all_at,
        random.map(|r| r.access.clone()),
        random.map(|r| r.event),
        random.and_then(|r| r.doc_norm.map(|d| d.to_vec())),
    )
}

fn sqlstate<T: std::fmt::Debug>(r: &Result<T, Error>) -> Option<String> {
    match r {
        Err(Error::Postgres { source, .. }) => source.code().map(|c| c.code().to_owned()),
        _ => None,
    }
}

/// Per relay id, what `store` reads: the key, and the row of that key as its columns.
async fn read(store: &Store) -> BTreeMap<RelayId, (Option<EndpointKey>, Option<Columns>)> {
    store
        .relay_endpoints()
        .await
        .unwrap()
        .into_iter()
        .map(
            |RelayEndpoint {
                 relay, key, row, ..
             }| {
                if let (Some(k), Some(r)) = (&key, &row) {
                    assert_eq!(
                        (k.host, k.scheme, k.port, k.parent.as_str()),
                        (r.host, r.scheme, r.port, r.parent.as_str()),
                        "the row of another key"
                    );
                }
                (relay.id, (key, row.as_ref().map(columns)))
            },
        )
        .collect()
}

// Property: each relay of the registry gets the key of the parent rule from its URL, written here by hand: relays at
// the root, at `/a`, at `/relay/x` and `/relay/y` of one host, one on another port, its `ws` twin, a stored URL not in
// canonical form (`/a/b/c/`: parent `/a/b`), and a root on another host; and each gets the row that the test's own
// `SELECT` of `endpoint` gives for its key, none where no row exists (the other host). Rows of keys that no relay has
// (`/relay/x` as a parent, `/RELAY`, a path of the other host) go to no relay. Hostile: a stored URL that the URL
// rules refuse and an import pseudo relay with no host get no key, and the others go on; a row with `catch_all` true
// and no access answer, or a `random_doc_norm` of 31 bytes, breaks the rule of the table and reads as none. Source of
// truth: the parent path of docs/spec/census.md#alias-test and the rows written and selected here with SQL.
#[tokio::test]
async fn per_relay() {
    let db = TempDb::new().await;
    let pg = db.postgres();
    let h = host(pg, "h.example.com").await;
    let other = host(pg, "other.example.com").await;
    let key = |host, scheme, port, parent: &str| {
        Some(EndpointKey {
            host,
            scheme,
            port,
            parent: parent.to_owned(),
        })
    };
    let cases: [(&str, Option<&str>, Option<EndpointKey>); 12] = [
        ("wss://h.example.com", H, key(h, Scheme::Wss, 443, "")),
        ("wss://h.example.com/a", H, key(h, Scheme::Wss, 443, "")),
        (
            "wss://h.example.com/relay/x",
            H,
            key(h, Scheme::Wss, 443, "/relay"),
        ),
        (
            "wss://h.example.com/relay/y",
            H,
            key(h, Scheme::Wss, 443, "/relay"),
        ),
        (
            "wss://h.example.com:4848/relay/x",
            H,
            key(h, Scheme::Wss, 4848, "/relay"),
        ),
        (
            "ws://h.example.com/relay/x",
            H,
            key(h, Scheme::Ws, 80, "/relay"),
        ),
        (
            "WSS://H.Example.com:443/a/b/c/",
            H,
            key(h, Scheme::Wss, 443, "/a/b"),
        ),
        ("wss://h.example.com/q/r", H, key(h, Scheme::Wss, 443, "/q")),
        (
            "wss://other.example.com",
            Some("other.example.com"),
            key(other, Scheme::Wss, 443, ""),
        ),
        // Refused by the URL rules: no key.
        ("https://h.example.com/relay/z", H, None),
        ("wss://localhost/relay/x", H, None),
        // An import pseudo relay: no host, no key.
        ("import:folder-7", None, None),
    ];
    let mut ids = Vec::new();
    for (url, host, _) in &cases {
        ids.push(relay(pg, url, *host).await);
    }
    let at = |s| Some(t(DAY_START + s));
    let rows: [(Key, Columns); 9] = [
        (
            ("h.example.com", "wss", 443, ""),
            (Some(false), at(1), None, None, None),
        ),
        (
            ("h.example.com", "wss", 443, "/relay"),
            (
                Some(true),
                at(2),
                Some("auth".into()),
                Some(true),
                Some(vec![7; 32]),
            ),
        ),
        (
            ("h.example.com", "wss", 4848, "/relay"),
            (None, at(3), None, None, None),
        ),
        (
            ("h.example.com", "ws", 80, "/relay"),
            (Some(true), None, Some(String::new()), Some(false), None),
        ),
        // Break the rule of the table: read as none.
        (
            ("h.example.com", "wss", 443, "/a/b"),
            (Some(true), at(5), None, Some(true), None),
        ),
        (
            ("h.example.com", "wss", 443, "/q"),
            (
                Some(true),
                at(6),
                Some(String::new()),
                Some(false),
                Some(vec![1; 31]),
            ),
        ),
        // Keys of no relay.
        (
            ("h.example.com", "wss", 443, "/relay/x"),
            (
                Some(true),
                at(7),
                Some("blocked:".into()),
                Some(false),
                None,
            ),
        ),
        (
            ("h.example.com", "wss", 443, "/RELAY"),
            (Some(false), at(8), None, None, None),
        ),
        (
            ("other.example.com", "wss", 443, "/x"),
            (Some(false), at(9), None, None, None),
        ),
    ];
    for (key, c) in &rows {
        put_row(pg, *key, c).await;
    }

    let collect = db.store_as("collect").await;
    let got = read(&collect).await;
    assert_eq!(got.keys().copied().collect::<Vec<_>>(), ids);
    for ((url, _, want), id) in cases.iter().zip(&ids) {
        let (key, row) = &got[id];
        assert_eq!(key, want, "{url}");
        let selected = match want {
            Some(k) => select(pg, k).await,
            None => None,
        };
        if want
            .as_ref()
            .is_some_and(|k| ["/a/b", "/q"].contains(&k.parent.as_str()))
        {
            assert!(selected.is_some(), "{url}: the row is there");
            assert_eq!(row, &None, "{url}: a row that breaks the rule");
        } else {
            assert_eq!(row, &selected, "{url}");
        }
    }
    // The rows above name each case, so the read cannot pass with none.
    let named: Vec<bool> = ids.iter().map(|id| got[id].1.is_some()).collect();
    assert_eq!(
        named,
        [
            true, true, true, true, true, true, false, false, false, false, false, false
        ]
    );
}

// Property: a catch-all result and a by-path result written through `endpoint_result` are read back by
// `relay_endpoints` for each relay of their key; a second result for the same key replaces the first whole, with its
// `catch_all_at`, and the answers of the random path go to NULL when it is not catch-all. Hostile: a key whose host
// has no row is refused typed (23503) and changes no row. Restricted: an insert that PostgreSQL refuses fails typed,
// changes no row, and the reads go on. Source of truth: the rows read here with SQL, and the parent path of
// docs/spec/census.md#alias-test.
#[tokio::test]
async fn write_result() {
    let db = TempDb::new().await;
    let pg = db.postgres();
    let h = host(pg, "h.example.com").await;
    let root = relay(pg, "wss://h.example.com", H).await;
    let x = relay(pg, "wss://h.example.com/relay/x", H).await;
    let y = relay(pg, "wss://h.example.com/relay/y", H).await;
    let census = db.store();
    let collect = db.store_as("collect").await;
    let at_root = Endpoint {
        host: h,
        scheme: Scheme::Wss,
        port: 443,
        parent: String::new(),
        step1: Step1::ByPath,
        catch_all_at: Some(t(DAY_START)),
    };
    let at_relay = Endpoint {
        parent: "/relay".into(),
        step1: Step1::CatchAll(Random {
            access: "auth".into(),
            event: true,
            doc_norm: Some([9; 32]),
        }),
        catch_all_at: Some(t(DAY_START + 60)),
        ..at_root.clone()
    };
    census.endpoint_result(&at_root).await.unwrap();
    census.endpoint_result(&at_relay).await.unwrap();
    let got = read(&collect).await;
    assert_eq!(got[&root].1, Some(columns(&at_root)));
    assert_eq!(got[&x].1, Some(columns(&at_relay)));
    assert_eq!(got[&y].1, Some(columns(&at_relay)));
    let key = |e: &Endpoint| EndpointKey {
        host: e.host,
        scheme: e.scheme,
        port: e.port,
        parent: e.parent.clone(),
    };
    assert_eq!(
        select(pg, &key(&at_relay)).await,
        Some((
            Some(true),
            Some(t(DAY_START + 60)),
            Some("auth".into()),
            Some(true),
            Some(vec![9; 32])
        ))
    );

    // A second result replaces the first whole: by path, then catch-all with no document.
    let by_path = Endpoint {
        step1: Step1::ByPath,
        catch_all_at: Some(t(DAY_START + 86_400)),
        ..at_relay.clone()
    };
    census.endpoint_result(&by_path).await.unwrap();
    assert_eq!(
        select(pg, &key(&at_relay)).await,
        Some((Some(false), Some(t(DAY_START + 86_400)), None, None, None))
    );
    assert_eq!(read(&collect).await[&x].1, Some(columns(&by_path)));
    let again = Endpoint {
        step1: Step1::CatchAll(Random {
            access: String::new(),
            event: false,
            doc_norm: None,
        }),
        catch_all_at: Some(t(DAY_START + 2 * 86_400)),
        ..at_relay.clone()
    };
    census.endpoint_result(&again).await.unwrap();
    assert_eq!(
        select(pg, &key(&at_relay)).await,
        Some((
            Some(true),
            Some(t(DAY_START + 2 * 86_400)),
            Some(String::new()),
            Some(false),
            None
        ))
    );
    assert_eq!(read(&collect).await[&y].1, Some(columns(&again)));

    // Hostile: a host with no row.
    let before = dump(pg).await;
    let unknown = Endpoint {
        host: h + 1_000,
        ..at_root.clone()
    };
    assert_eq!(
        sqlstate(&census.endpoint_result(&unknown).await),
        Some("23503".into())
    );
    assert_eq!(dump(pg).await, before);

    // Restricted: PostgreSQL refuses the insert.
    db.refuse_insert_postgres("endpoint").await;
    let refused = census
        .endpoint_result(&Endpoint {
            parent: "/new".into(),
            ..at_root.clone()
        })
        .await;
    assert!(
        matches!(refused, Err(Error::Postgres { .. })),
        "{refused:?}"
    );
    assert!(census.endpoint_result(&by_path).await.is_err());
    assert_eq!(dump(pg).await, before);
    assert_eq!(read(&collect).await[&x].1, Some(columns(&again)));
    db.allow_insert_postgres("endpoint").await;
    census.endpoint_result(&by_path).await.unwrap();
    assert_eq!(read(&collect).await[&x].1, Some(columns(&by_path)));
}

// Property: a read while results of one key land gives, for every relay of that key, one whole result that was
// written: never a mix of the columns of two, and the same for both relays of the key in one read. Source of truth:
// the results the test writes.
#[tokio::test]
async fn read_while_results_land() {
    let db = TempDb::new().await;
    let pg = db.postgres();
    let h = host(pg, "h.example.com").await;
    let x = relay(pg, "wss://h.example.com/relay/x", H).await;
    let y = relay(pg, "wss://h.example.com/relay/y", H).await;
    let result = |i: u64| Endpoint {
        host: h,
        scheme: Scheme::Wss,
        port: 443,
        parent: "/relay".into(),
        step1: if i.is_multiple_of(2) {
            Step1::ByPath
        } else {
            Step1::CatchAll(Random {
                access: format!("restricted:{i}"),
                event: true,
                doc_norm: Some([u8::try_from(i).unwrap(); 32]),
            })
        },
        catch_all_at: Some(t(DAY_START + i)),
    };
    let written: Vec<Columns> = (0..40).map(|i| columns(&result(i))).collect();
    let census = db.store();
    let collect = db.store_as("collect").await;
    let write = async {
        for i in 0..40 {
            census.endpoint_result(&result(i)).await.unwrap();
        }
    };
    let reads = async {
        let mut last = None;
        let mut n = 0;
        while last != written.last().cloned() || n == 0 {
            let got = read(&collect).await;
            assert_eq!(got[&x].1, got[&y].1);
            if let Some(c) = &got[&x].1 {
                assert!(written.contains(c), "{c:?}");
            }
            last = got[&x].1.clone();
            n += 1;
        }
        n
    };
    let ((), n) = tokio::join!(write, reads);
    assert!(n > 0);
}
