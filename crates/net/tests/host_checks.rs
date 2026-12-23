//! The `dns` and `ssl` checks of the census against servers of the test on 127.0.0.1: a DNS server in process, and the
//! TLS front of the tests (docs/spec/census.md#checks).

// clippy.toml allows unwrap and panic in #[test] functions only; the helpers below are test code too.
#![allow(clippy::unwrap_used, clippy::panic)]

mod common;

use std::collections::HashMap;
use std::net::SocketAddr;
use std::sync::{Arc, Mutex};

use bigbrotr_core::url::canonical;
use bigbrotr_net::addr::{Table, TokioClock};
use bigbrotr_net::dial::{DialError, Guard, HostResolver, Resolve};
use bigbrotr_net::metrics::NetMetrics;
use bigbrotr_net::records::{self, Records, Unanswered};
use bigbrotr_net::ssl::{Chain, handshake};
use common::tls::{EXPIRED, Front, LEAF, SELF_SIGNED, roots};
use common::{At, LOOPBACK};
use hickory_resolver::proto::op::{Message, ResponseCode};
use hickory_resolver::proto::rr::rdata::{A, AAAA, CNAME, NS, PTR};
use hickory_resolver::proto::rr::{Name, RData, Record, RecordType};
use tokio::net::{TcpListener, UdpSocket};

/// What the DNS server answers to a question; no entry: it does not answer.
type Zone = HashMap<(String, RecordType), Result<Vec<RData>, ResponseCode>>;

/// The questions that a DNS server got.
type Asked = Arc<Mutex<Vec<(String, RecordType)>>>;

fn name(text: &str) -> Name {
    Name::from_ascii(text).unwrap()
}

/// A DNS server on 127.0.0.1 that answers from `zone`. A question with no entry gets no answer: the clock of the test
/// stands from then on and goes to the next deadline when nothing else is left to do.
async fn dns(zone: Zone) -> (SocketAddr, Asked) {
    let socket = UdpSocket::bind("127.0.0.1:0").await.unwrap();
    let addr = socket.local_addr().unwrap();
    let asked = Asked::default();
    let got = Arc::clone(&asked);
    tokio::spawn(async move {
        let mut buffer = [0; 4096];
        while let Ok((n, from)) = socket.recv_from(&mut buffer).await {
            let mut message = Message::from_vec(&buffer[..n]).unwrap().into_response();
            let query = message.queries[0].clone();
            let key = (query.name().to_ascii(), query.query_type());
            got.lock().unwrap().push(key.clone());
            match zone.get(&key) {
                None => {
                    tokio::time::pause();
                    continue;
                }
                Some(Err(code)) => message.metadata.response_code = *code,
                Some(Ok(records)) => {
                    for data in records {
                        message.add_answer(Record::from_rdata(
                            query.name().clone(),
                            60,
                            data.clone(),
                        ));
                    }
                }
            }
            socket
                .send_to(&message.to_vec().unwrap(), from)
                .await
                .unwrap();
        }
    });
    (addr, asked)
}

/// A zone where `host` has the answers of `rows`, and every other question of it is answered with no record.
fn zone(host: &str, rows: &[(RecordType, Result<Vec<RData>, ResponseCode>)]) -> Zone {
    let kinds = [
        RecordType::A,
        RecordType::AAAA,
        RecordType::CNAME,
        RecordType::NS,
    ];
    let mut zone: Zone = kinds
        .into_iter()
        .map(|k| ((format!("{host}."), k), Ok(Vec::new())))
        .collect();
    for (kind, answer) in rows {
        zone.insert((format!("{host}."), *kind), answer.clone());
    }
    zone
}

async fn records_of(zone: Zone) -> Records {
    records_and_ptrs(&Guard::strict(), zone).await.0
}

/// The records of `relay.test`, and the names of the PTR questions that the server got for them.
async fn records_and_ptrs(guard: &Guard, zone: Zone) -> (Records, Vec<String>) {
    let (server, asked) = dns(zone).await;
    let records = HostResolver::at(server)
        .unwrap()
        .records(guard, "relay.test")
        .await;
    let ptrs = std::mem::take(&mut *asked.lock().unwrap())
        .into_iter()
        .filter(|(_, kind)| *kind == RecordType::PTR)
        .map(|(name, _)| name)
        .collect();
    (records, ptrs)
}

/// Property: the five record types come back sorted and once each, names in lower case without the last dot, with the
/// PTR of the first A record; a type with no record is answered and empty. Source of truth: the zone of the test.
#[tokio::test]
async fn records_of_a_host() {
    let a = |ip: &str| RData::A(A(ip.parse().unwrap()));
    let mut zone = zone(
        "relay.test",
        &[
            (
                RecordType::A,
                Ok(vec![a("8.8.8.9"), a("8.8.8.20"), a("8.8.8.9")]),
            ),
            (
                RecordType::AAAA,
                Ok(vec![
                    RData::AAAA(AAAA("2001:db8::2".parse().unwrap())),
                    RData::AAAA(AAAA("2001:db8::1".parse().unwrap())),
                ]),
            ),
            (
                RecordType::NS,
                Ok(vec![
                    RData::NS(NS(name("NS2.example."))),
                    RData::NS(NS(name("ns1.example."))),
                ]),
            ),
        ],
    );
    let ptr = RData::PTR(PTR(name("Edge.Example.")));
    let arpa = "9.8.8.8.in-addr.arpa.".to_owned();
    zone.insert((arpa, RecordType::PTR), Ok(vec![ptr]));
    let got = records_of(zone).await;
    let v4: Vec<String> = got.a.unwrap().iter().map(ToString::to_string).collect();
    assert_eq!(v4, ["8.8.8.9", "8.8.8.20"], "in the order of the addresses");
    let v6: Vec<String> = got.aaaa.unwrap().iter().map(ToString::to_string).collect();
    assert_eq!(v6, ["2001:db8::1", "2001:db8::2"]);
    assert_eq!(got.ns.unwrap(), ["ns1.example", "ns2.example"]);
    assert_eq!(got.cname, Ok(None));
    assert_eq!(got.ptr, Ok(Some("edge.example".to_owned())));
    assert!(!got.no_name);
}

/// Property: an answer that does not come is not an empty answer, and it takes nothing from the others: NXDOMAIN, a
/// server failure, a refusal, and a question that the server never answers (the 5 s of the check). A list of a hostile
/// zone is cut to `MAX`. Source of truth: docs/spec/census.md#check-result, the row `a`, `aaaa`, `cname`, `ns`, `ptr`.
#[tokio::test]
async fn records_that_do_not_come() {
    let nx = |k| (k, Err(ResponseCode::NXDomain));
    let got = records_of(zone(
        "relay.test",
        &[
            nx(RecordType::A),
            nx(RecordType::AAAA),
            nx(RecordType::CNAME),
            nx(RecordType::NS),
        ],
    ))
    .await;
    assert!(got.no_name);
    assert_eq!(
        (got.a, got.cname, got.ptr),
        (Ok(Vec::new()), Ok(None), Ok(None))
    );

    let many: Vec<RData> = (0..70)
        .map(|n| RData::A(A(std::net::Ipv4Addr::new(8, 8, 8, n))))
        .collect();
    let cname = RData::CNAME(CNAME(name("edge.example.")));
    let mut rows = zone(
        "relay.test",
        &[
            (RecordType::A, Ok(many)),
            (RecordType::AAAA, Err(ResponseCode::ServFail)),
            (RecordType::NS, Err(ResponseCode::Refused)),
            (RecordType::CNAME, Ok(vec![cname])),
        ],
    );
    let arpa = "0.8.8.8.in-addr.arpa.".to_owned();
    rows.insert((arpa, RecordType::PTR), Err(ResponseCode::ServFail));
    let got = records_of(rows).await;
    assert_eq!(got.a.unwrap().len(), records::MAX);
    assert_eq!(got.aaaa, Err(Unanswered::Failed));
    assert_eq!(got.ns, Err(Unanswered::Failed));
    assert_eq!(got.cname, Ok(Some("edge.example".to_owned())));
    assert_eq!(got.ptr, Err(Unanswered::Failed));
    assert!(!got.no_name);

    // The PTR question goes out when the other four have their answers: none of them can be late on the clock of the
    // test.
    let first = std::net::Ipv4Addr::new(8, 8, 8, 9);
    let rows = [(RecordType::A, Ok(vec![RData::A(A(first))]))];
    let got = records_of(zone("relay.test", &rows)).await;
    assert_eq!(got.ptr, Err(Unanswered::Timeout));
    assert_eq!((got.a, got.aaaa), (Ok(vec![first]), Ok(Vec::new())));
    assert_eq!((got.cname, got.ns), (Ok(None), Ok(Vec::new())));
}

/// Property: the PTR question goes out only for an address that the dial guard lets a connection go to, so a relay that
/// points its name into the network of the operator gets no name of it stored. The server has a name for each address
/// here, as the resolver of an operator does. Hostile: a private A record alone and before a public one; the public
/// address of an engine. An IPv6 address has no PTR question, private or public. Source of truth:
/// docs/spec/census.md#checks, the row `dns`, and the addresses typed here.
#[tokio::test]
async fn ptr_only_of_an_address_that_the_guard_dials() {
    let engine: std::net::IpAddr = "8.8.4.4".parse().unwrap();
    let with_engine = Guard::strict().with_engines([engine]);
    let inside = Ok(Some("inside.example".to_owned()));
    for (guard, v4, v6, ptr, question) in [
        (
            Guard::strict(),
            vec!["8.8.8.9"],
            vec![],
            inside.clone(),
            Some("9.8.8.8"),
        ),
        (
            Guard::strict(),
            vec!["172.18.0.2"],
            vec![],
            Err(Unanswered::NotAsked),
            None,
        ),
        (
            Guard::strict(),
            vec!["10.0.0.7", "93.184.216.34"],
            vec![],
            Err(Unanswered::NotAsked),
            None,
        ),
        (
            with_engine,
            vec!["8.8.4.4"],
            vec![],
            Err(Unanswered::NotAsked),
            None,
        ),
        (Guard::strict(), vec![], vec!["fd00::5"], Ok(None), None),
        (
            Guard::strict(),
            vec!["8.8.8.9"],
            vec!["fd00::5"],
            inside,
            Some("9.8.8.8"),
        ),
    ] {
        let a = |ip: &&str| RData::A(A(ip.parse().unwrap()));
        let aaaa = |ip: &&str| RData::AAAA(AAAA(ip.parse().unwrap()));
        let mut zone = zone(
            "relay.test",
            &[
                (RecordType::A, Ok(v4.iter().map(a).collect())),
                (RecordType::AAAA, Ok(v6.iter().map(aaaa).collect())),
            ],
        );
        for ip in v4.iter().chain(&v6) {
            let arpa = Name::from(ip.parse::<std::net::IpAddr>().unwrap()).to_ascii();
            let named = RData::PTR(PTR(name("inside.example.")));
            zone.insert((arpa, RecordType::PTR), Ok(vec![named]));
        }
        let (got, ptrs) = records_and_ptrs(&guard, zone).await;
        assert_eq!(got.ptr, ptr, "{v4:?} {v6:?}");
        let question: Vec<String> = question
            .map(|q| format!("{q}.in-addr.arpa."))
            .into_iter()
            .collect();
        assert_eq!(ptrs, question, "{v4:?} {v6:?}");
        // The other records stay: the row says what the name points at.
        assert_eq!(
            (got.a.unwrap().len(), got.aaaa.unwrap().len()),
            (v4.len(), v6.len())
        );
    }
}

fn table() -> Table {
    Table::new(Arc::new(TokioClock::default()), &NetMetrics::default())
}

/// Property: one handshake gives the certificate, the verdict and the protocol, for a certificate that verifies and for
/// one that does not; the relay behind the front gets no byte. Source of truth: the certificates of
/// tests/data/tls/README.md.
#[tokio::test]
async fn one_handshake_for_each_certificate() {
    for (cert, host, chain) in [
        (LEAF, "relay.test", Chain::Ok),
        (EXPIRED, "relay.test", Chain::Expired),
        (LEAF, "other.test", Chain::Hostname),
        (SELF_SIGNED, "relay.test", Chain::UnknownIssuer),
    ] {
        let relay = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let front = Front::spawn(cert, relay.local_addr().unwrap())
            .await
            .unwrap();
        let url = canonical(&format!("wss://{host}:{}", front.addr.port())).unwrap();
        let guard = Guard::default().with_roots(roots());
        let table = table();
        let got = handshake(&url, &guard, &At(LOOPBACK), &table)
            .await
            .unwrap();
        let presented = got.presented.unwrap();
        assert_eq!((presented.chain, presented.others), (chain, 0), "{host}");
        assert_eq!(presented.leaf, cert);
        assert_eq!(got.version, Ok("TLSv1.3"));
        assert_eq!(got.peer, Some(front.addr));
        assert_eq!(table.host_sockets(&url), 0, "the connection has ended");
        // The front forwards the bytes inside TLS: there are none before the end.
        let (socket, _) = relay.accept().await.unwrap();
        assert_eq!(socket.peek(&mut [0; 1]).await.unwrap(), 0);
    }
}

/// Property: what is no certificate fault is no verdict: a host that takes the connection and never answers ends at
/// the open timeout, one that speaks no TLS ends the handshake, a closed port and a private address give no connection,
/// and a `ws` relay has no handshake. Source of truth: docs/spec/census.md#checks, row `ssl`, and the guard.
#[tokio::test(start_paused = true)]
async fn handshakes_that_do_not_end() {
    let guard = Guard::default().with_roots(roots());
    let silent = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let port = silent.local_addr().unwrap().port();
    let url = canonical(&format!("wss://relay.test:{port}")).unwrap();
    let got = handshake(&url, &guard, &At(LOOPBACK), &table())
        .await
        .unwrap();
    assert_eq!(
        (got.presented, got.version),
        (None, Err(DialError::Timeout))
    );

    let plain = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let port = plain.local_addr().unwrap().port();
    tokio::spawn(async move {
        while let Ok((mut socket, _)) = plain.accept().await {
            let _ =
                tokio::io::AsyncWriteExt::write_all(&mut socket, b"HTTP/1.1 400 no\r\n\r\n").await;
        }
    });
    let url = canonical(&format!("wss://relay.test:{port}")).unwrap();
    let got = handshake(&url, &guard, &At(LOOPBACK), &table())
        .await
        .unwrap();
    assert_eq!(got.presented, None);
    assert!(
        matches!(got.version, Err(DialError::Tls(_) | DialError::Closed)),
        "{:?}",
        got.version
    );

    let closed = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let port = closed.local_addr().unwrap().port();
    drop(closed);
    let url = canonical(&format!("wss://relay.test:{port}")).unwrap();
    let failed = handshake(&url, &guard, &At(LOOPBACK), &table())
        .await
        .unwrap_err();
    assert_eq!(failed.reason, DialError::PortClosed);

    let private = At("10.0.0.1".parse().unwrap());
    let failed = handshake(&url, &guard, &private, &table())
        .await
        .unwrap_err();
    assert_eq!(failed.to_string(), "blocked-address");

    let ws = canonical("ws://relay.test").unwrap();
    let failed = handshake(&ws, &guard, &At(LOOPBACK), &table())
        .await
        .unwrap_err();
    assert_eq!(failed.reason, DialError::NotApplicable);
}
