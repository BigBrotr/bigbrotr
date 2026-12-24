//! The records of a host name for the `dns` check (docs/spec/census.md#checks): A, AAAA, CNAME, NS, and the PTR of the
//! first A record, when the dial guard lets a connection go to it, each list sorted. The five questions share one
//! timeout, and an answer that did not come leaves the others as they are.
//!
//! A record is text of the owner of its zone: a name holds only the ASCII form that the DNS library prints, a list
//! holds at most `MAX` records, and no caller logs one. An address of a record is stored and looked up in the
//! databases of the user, never dialled: a dial resolves for itself, through the guard (`crate::dial`).

use std::net::{IpAddr, Ipv4Addr, Ipv6Addr, SocketAddr};
use std::time::Duration;

use hickory_resolver::TokioResolver;
use hickory_resolver::proto::rr::{RData, RecordType};
use tokio::time::Instant;

use crate::dial::{Dns, Guard};

/// The timeout of the `dns` check, all its questions together (start value, docs/spec/census.md#checks).
pub const TIMEOUT: Duration = Duration::from_secs(5);
/// The records of one type that a check keeps, the first ones in the order of the list (start value).
pub const MAX: usize = 64;

/// Why a question has no answer.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Unanswered {
    /// The resolver gave none: a server failure, a refusal, no server.
    Failed,
    /// The time of the check ran out.
    Timeout,
    /// It was not asked: the dial guard refuses the address that it is about.
    NotAsked,
}

/// The answer to one question. `Ok` and empty: answered, no record.
pub type Answer<T> = Result<T, Unanswered>;

/// The records of a host name.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Records {
    /// The name does not exist (NXDOMAIN of the A or the AAAA question).
    pub no_name: bool,
    pub a: Answer<Vec<Ipv4Addr>>,
    pub aaaa: Answer<Vec<Ipv6Addr>>,
    pub cname: Answer<Option<String>>,
    pub ns: Answer<Vec<String>>,
    /// The name of the first address of `a`; `None` also when `a` has none to ask for.
    pub ptr: Answer<Option<String>>,
}

impl Records {
    /// The records that a lookup of addresses alone gives: no CNAME, no NS and no PTR.
    pub fn of_addresses(found: Result<Vec<IpAddr>, Dns>) -> Records {
        let (addresses, no_name) = match found {
            Ok(ips) => (Ok(ips), false),
            Err(Dns::NoName) => (Ok(Vec::new()), true),
            Err(Dns::NoAnswer) => (Ok(Vec::new()), false),
            Err(Dns::Error | Dns::Failed) => (Err(Unanswered::Failed), false),
        };
        Records {
            no_name,
            a: addresses.clone().map(|ips| {
                sorted(ips.into_iter().filter_map(|ip| match ip {
                    IpAddr::V4(v4) => Some(v4),
                    IpAddr::V6(_) => None,
                }))
            }),
            aaaa: addresses.map(|ips| {
                sorted(ips.into_iter().filter_map(|ip| match ip {
                    IpAddr::V6(v6) => Some(v6),
                    IpAddr::V4(_) => None,
                }))
            }),
            cname: Ok(None),
            ns: Ok(Vec::new()),
            ptr: Ok(None),
        }
    }
}

/// What a question found: its records, or that the name does not exist.
enum Found<T> {
    Records(Vec<T>),
    NoName,
}

impl<T> Found<T> {
    fn records(self) -> Vec<T> {
        match self {
            Found::Records(r) => r,
            Found::NoName => Vec::new(),
        }
    }
}

/// Asks `resolver` for the records of `host`, and for the PTR only of an address that `guard` lets a connection go to.
pub(crate) async fn ask(resolver: &TokioResolver, guard: &Guard, host: &str) -> Records {
    // The trailing dot makes the name absolute, as in the lookup of a dial.
    let name = format!("{host}.");
    let deadline = Instant::now() + TIMEOUT;
    let (a, aaaa, cname, ns) = tokio::join!(
        question(resolver, deadline, &name, RecordType::A, |r| match r {
            RData::A(a) => Some(a.0),
            _ => None,
        }),
        question(resolver, deadline, &name, RecordType::AAAA, |r| match r {
            RData::AAAA(a) => Some(a.0),
            _ => None,
        }),
        question(resolver, deadline, &name, RecordType::CNAME, |r| match r {
            RData::CNAME(n) => Some(text(&n.0)),
            _ => None,
        }),
        question(resolver, deadline, &name, RecordType::NS, |r| match r {
            RData::NS(n) => Some(text(&n.0)),
            _ => None,
        }),
    );
    let no_name = matches!(a, Ok(Found::NoName)) || matches!(aaaa, Ok(Found::NoName));
    let a = a.map(Found::records);
    let ptr = match a.as_deref().unwrap_or_default() {
        [] => Ok(None),
        // The resolver of an operator can answer with a name of the operator's own network. The rule reads no port.
        [first, ..] if guard.check(SocketAddr::from((*first, 0))).is_err() => {
            Err(Unanswered::NotAsked)
        }
        [first, ..] => {
            let arpa = reverse(*first);
            question(resolver, deadline, &arpa, RecordType::PTR, |r| match r {
                RData::PTR(n) => Some(text(&n.0)),
                _ => None,
            })
            .await
            .map(|found| found.records().into_iter().next())
        }
    };
    Records {
        no_name,
        a,
        aaaa: aaaa.map(Found::records),
        cname: cname.map(|found| found.records().into_iter().next()),
        ns: ns.map(Found::records),
        ptr,
    }
}

/// One question, answered before `deadline`: the values that `take` reads from its records.
async fn question<T: Ord>(
    resolver: &TokioResolver,
    deadline: Instant,
    name: &str,
    kind: RecordType,
    take: impl Fn(&RData) -> Option<T>,
) -> Answer<Found<T>> {
    match tokio::time::timeout_at(deadline, resolver.lookup(name, kind)).await {
        Ok(Ok(found)) => Ok(Found::Records(sorted(
            found.answers().iter().filter_map(|r| take(&r.data)),
        ))),
        Ok(Err(e)) if e.is_nx_domain() => Ok(Found::NoName),
        Ok(Err(e)) if e.is_no_records_found() => Ok(Found::Records(Vec::new())),
        Ok(Err(_)) => Err(Unanswered::Failed),
        Err(_) => Err(Unanswered::Timeout),
    }
}

/// The first `MAX` records in order, each once.
fn sorted<T: Ord>(records: impl Iterator<Item = T>) -> Vec<T> {
    let mut list: Vec<T> = records.collect();
    list.sort_unstable();
    list.dedup();
    list.truncate(MAX);
    list
}

/// A name of a record as the rows hold it: ASCII, in lower case, without the dot at its end.
fn text(name: &hickory_resolver::proto::rr::Name) -> String {
    let mut text = name.to_ascii().to_ascii_lowercase();
    if text.ends_with('.') && text.len() > 1 {
        text.pop();
    }
    text
}

/// The name of the PTR record of `ip`.
fn reverse(ip: Ipv4Addr) -> String {
    let [a, b, c, d] = ip.octets();
    format!("{d}.{c}.{b}.{a}.in-addr.arpa.")
}
