use std::net::{IpAddr, Ipv4Addr};

use bigbrotr_core::refusal::Refusal;
use bigbrotr_core::url::canonical;
use bigbrotr_net::addr::{CdnRanges, TokioClock};
use bigbrotr_net::dial::Dns;
use bigbrotr_net::metrics::NetMetrics;
use bigbrotr_replay::{Config, Handle, Rate, Server};
use bigbrotr_store::testkit::{self, TempDb};

use super::mmdb;
use super::*;

const LEAF: &[u8] = include_bytes!("../../../../net/tests/data/tls/leaf.der");
const SELF_SIGNED: &[u8] = include_bytes!("../../../../net/tests/data/tls/self-signed.der");

/// A certificate says whom it is for, until when, and why it is not good; bytes that are none have a fingerprint and no more.
#[test]
fn what_a_certificate_says() {
    let good = certificate::value(LEAF, 0, Chain::Ok, Some("TLSv1.3"));
    assert_eq!(
        (&good["verify"], &good["names"], &good["protocol"]),
        (&json!("ok"), &json!(["relay.test"]), &json!("TLSv1.3"))
    );
    assert!(good["not_before_ms"].as_i64() < good["not_after_ms"].as_i64());
    // That of a host of the user keeps neither, as both can hold an address.
    assert!(good["issuer"].is_string());
    let own = certificate::of_own_host(good.clone());
    assert_eq!((&own["names"], &own["issuer"]), (&json!([]), &Value::Null));
    assert_eq!(own["not_after_ms"], good["not_after_ms"]);
    for (leaf, others, chain, why) in [
        (LEAF, 0, Chain::Expired, "expired"),
        (LEAF, 0, Chain::Hostname, "other_host"),
        (LEAF, 0, Chain::UnknownIssuer, "incomplete_chain"),
        (LEAF, 1, Chain::UnknownIssuer, "unknown_issuer"),
        (SELF_SIGNED, 0, Chain::UnknownIssuer, "self_signed"),
        (SELF_SIGNED, 0, Chain::Bad, "self_signed"),
        (&[], 0, Chain::Bad, "bad"),
    ] {
        let value = certificate::value(leaf, others, chain, None);
        assert_eq!(value["verify"], why);
    }
    let none = certificate::value(&[], 0, Chain::Bad, None);
    assert!(
        none["fingerprint"]
            .as_str()
            .unwrap()
            .starts_with("e3b0c442")
    );
    assert_eq!(
        (&none["issuer"], &none["key"]),
        (&Value::Null, &Value::Null)
    );
}

/// Two files for the addresses of the made relays: a network, and a country with a place.
fn places(db: &TempDb) -> Arc<Places> {
    use mmdb::Value as V;
    let file = |name: &'static str, value: V| {
        let path = std::env::temp_dir().join(format!("{}-{name}.mmdb", db.name()));
        let all = [(Ipv4Addr::new(127, 0, 0, 0), 8, value)];
        std::fs::write(&path, mmdb::file(name, 1_796_083_200, &all)).unwrap();
        Some(path)
    };
    Arc::new(Places::new(
        file(
            "networks",
            V::Map(vec![
                ("autonomous_system_number", V::U32(64_500)),
                ("autonomous_system_organization", V::Text("Example Hosting")),
            ]),
        ),
        file(
            "countries",
            V::Map(vec![
                ("country", V::Map(vec![("iso_code", V::Text("IT"))])),
                (
                    "location",
                    V::Map(vec![
                        ("latitude", V::Double(41.5)),
                        ("longitude", V::Double(12.5)),
                        ("accuracy_radius", V::U16(20)),
                    ]),
                ),
            ]),
        ),
    ))
}

const HOST: &str = "relay.dial.test";

/// The name of the made relay, and each name under it.
struct Names;

impl Resolve for Names {
    async fn lookup(&self, host: &str) -> Result<Vec<IpAddr>, Dns> {
        let known = host
            .ends_with(HOST)
            .then(|| vec![Ipv4Addr::LOCALHOST.into()]);
        known.ok_or(Dns::NoName)
    }
}

/// Writes `facts` as the chain of collect does: in an epoch.
pub(in crate::collect) async fn keep(db: &TempDb, facts: &[Fact]) {
    let mut epoch = testkit::epoch(0);
    for fact in facts {
        epoch.push_relay_fact(fact.clone());
    }
    let now = clock::now_ms();
    testkit::seal(&mut epoch, now, now);
    testkit::commit(&mut db.writer().await, &mut epoch)
        .await
        .unwrap();
}

async fn relay() -> Handle {
    let config = Config {
        corpus: Vec::new(),
        relays: 1,
        rate: Rate::off(),
        hostile: Vec::new(),
        classes: Vec::new(),
        served_log: None,
    };
    Server::spawn(config).await.unwrap()
}

/// The facts of a relay are asked, kept, and told as new only when they say something else. A host in a pause is asked
/// nothing, one behind a CDN has no country, and one of the user has no address. A relay that is gone undoes nothing.
#[tokio::test(flavor = "multi_thread")]
async fn the_facts_of_a_relay() {
    let db = TempDb::new().await;
    let pg = Coordination::connect(&db.postgres_url()).await.unwrap();
    let net = relay().await;
    let url = canonical(&format!("ws://{HOST}:{}", net.addr(0).port())).unwrap();
    let id = db.store().relay_id(&url, "operator").await.unwrap();
    let asks = async |own: OwnHosts, ranges: &str| {
        let ranges = CdnRanges::parse(ranges).unwrap();
        let clock = Arc::new(TokioClock::default());
        let table = Table::with_cdn(clock, &NetMetrics::default(), ranges);
        let (guard, resolver) = (Guard::default(), Arc::new(Names));
        let pg = Coordination::connect(&db.postgres_url()).await.unwrap();
        let asks = facts(
            guard,
            resolver,
            table.clone(),
            pg,
            own,
            (places(&db), Offset::default()),
        );
        (asks, table)
    };
    let (ask, table) = asks(OwnHosts::default(), "").await;
    let new = |facts: &[Fact]| -> Vec<&str> {
        let new = facts.iter().filter(|f| f.is_new);
        new.map(|f| f.name.word()).collect()
    };

    let doc = |name, limit| json!({"name": name, "limitation": {"created_at_lower_limit": limit}});
    net.set_nip11(0, Some(doc("a\0", 1)));
    let first = ask(id, url.clone()).await;
    assert_eq!(new(&first), ["document", "addresses", "network", "country"]);
    keep(&db, &first).await;
    let kept = pg.relay_facts(id).await.unwrap();
    assert_eq!(kept[&FactName::Document]["doc"]["name"], "a");
    assert_eq!(kept[&FactName::Addresses]["a"], json!(["127.0.0.1"]));
    let network =
        json!({"asn": 64500, "company": "Example Hosting", "prefix": "127.0.0.0/8", "cdn": null});
    assert_eq!(kept[&FactName::Network], network);
    let country = json!({"country": "IT", "lat": 41.5, "lon": 12.5, "accuracy_km": 20});
    assert_eq!(kept[&FactName::Country], country);

    net.set_nip11(0, Some(doc("a\0", 2)));
    let again = ask(id, url.clone()).await;
    assert_eq!((again.len(), new(&again).len()), (4, 0));
    keep(&db, &again).await;
    net.set_nip11(0, Some(doc("b", 2)));
    let other = ask(id, url.clone()).await;
    assert_eq!(new(&other), ["document"]);
    keep(&db, &other).await;
    let sql = "SELECT name, (extract(epoch FROM since) * 1000)::bigint, (extract(epoch FROM seen_at) * 1000)::bigint \
               FROM relay_fact ORDER BY name";
    let rows = db.postgres().query(sql, &[]).await.unwrap();
    let rows: Vec<(String, i64, i64)> = rows
        .iter()
        .map(|r| (r.get(0), r.get(1), r.get(2)))
        .collect();
    let (begun, seen) = (first[0].seen_ms, other[0].seen_ms);
    let want = [
        ("addresses", begun),
        ("country", begun),
        ("document", seen),
        ("network", begun),
    ];
    assert_eq!(
        rows,
        want.map(|(name, since)| (name.to_owned(), since, seen))
    );
    // The history has a row for each value that was another one.
    let sql = "SELECT name, count() FROM relay_facts GROUP BY name ORDER BY name";
    let history: Vec<(String, u64)> = db.clickhouse().query(sql).fetch_all().await.unwrap();
    let want = [
        ("addresses", 1),
        ("country", 1),
        ("document", 2),
        ("network", 1),
    ];
    assert_eq!(history, want.map(|(name, rows)| (name.to_owned(), rows)));

    // Behind a CDN the network says so, and nobody knows the country.
    let (ask_cdn, _) = asks(
        OwnHosts::default(),
        "127.0.0.0/8 example https://example.com",
    )
    .await;
    let behind = ask_cdn(id, url.clone()).await;
    let names: Vec<FactName> = behind.iter().map(|f| f.name).collect();
    assert_eq!(
        names,
        [FactName::Document, FactName::Addresses, FactName::Network]
    );
    let network: Value = serde_json::from_str(&behind[2].value).unwrap();
    assert_eq!(network["cdn"], "example");
    let (ask_own, _) = asks(OwnHosts::new([HOST.to_owned()]), "").await;
    let own = ask_own(id, url.clone()).await;
    assert_eq!(
        own.iter().map(|f| f.name).collect::<Vec<_>>(),
        [FactName::Document]
    );

    drop(net);
    let gone = ask(id, url.clone()).await;
    assert!(
        gone.iter()
            .all(|f| f.name != FactName::Document && !f.is_new)
    );
    table.refused(&url, Refusal::Http(403), None, 0);
    assert_eq!(ask(id, url).await, []);
}

/// The answers that bring the documents tell the time too: from five hosts on, how far our clock is off is known.
#[tokio::test(flavor = "multi_thread")]
async fn the_answer_tells_the_time() {
    let db = TempDb::new().await;
    let net = relay().await;
    net.set_nip11(0, Some(json!({"name": "a"})));
    let behind = || u64::try_from(clock::now_ms() / 1_000 - 90).unwrap();
    net.set_date(0, Some(Arc::new(behind)));
    let clock = Arc::new(TokioClock::default());
    let offset = Offset::default();
    let ask = facts(
        Guard::default(),
        Arc::new(Names),
        Table::with_cdn(clock, &NetMetrics::default(), CdnRanges::parse("").unwrap()),
        Coordination::connect(&db.postgres_url()).await.unwrap(),
        OwnHosts::default(),
        (Arc::new(Places::new(None, None)), offset.clone()),
    );
    for n in 1..=5 {
        assert_eq!(offset.seconds(), None);
        let url = format!("ws://{n}.{HOST}:{}", net.addr(0).port());
        ask(RelayId(n), canonical(&url).unwrap()).await;
    }
    // a date has whole seconds
    assert!(offset.seconds().is_some_and(|s| (89..=91).contains(&s)));
}

/// A value that is stored and cannot be read back takes the relay out of the questions of each day, for good. So whatever a
/// relay nests in its document, what stands of it is read.
#[tokio::test(flavor = "multi_thread")]
async fn what_a_relay_nested_is_read_back() {
    let db = TempDb::new().await;
    let pg = Coordination::connect(&db.postgres_url()).await.unwrap();
    let url = canonical("wss://relay.example.com").unwrap();
    let relay = db.store().relay_id(&url, "operator").await.unwrap();
    for lists in [5, 63, 64, 125, 126, 127] {
        let body = format!(r#"{{"a":{}{}}}"#, "[".repeat(lists), "]".repeat(lists));
        let value = relay_fact::storable(relay_fact::document(body.as_bytes()));
        let fact = Fact {
            relay,
            name: FactName::Document,
            value: value.to_string(),
            seen_ms: clock::now_ms(),
            is_new: true,
        };
        keep(&db, &[fact]).await;
        let read = pg.relay_facts(relay).await;
        let read = read.unwrap_or_else(|e| panic!("{lists} lists: {e}"));
        assert_eq!(read[&FactName::Document], value, "{lists} lists");
    }
}
