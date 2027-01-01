//! One connection to a relay, as a row of `relay_checks`: what it saw, and how the relay stood after it.

use std::net::IpAddr;

use bigbrotr_core::RelayId;
use bigbrotr_core::relay_check::{Answer, State};
use serde::{Deserialize, Serialize};

/// What a connection was opened for.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum OpenedFor {
    /// To see how the relay stands.
    Check,
    /// To read its past.
    Reading,
    /// To hear what comes; also one row for each hour in which it was heard.
    Live,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RelayCheck {
    pub relay: RelayId,
    /// Unix milliseconds: when the connection was counted, or when live last heard the relay.
    pub at_ms: i64,
    pub opened_for: OpenedFor,
    pub answer: Answer,
    /// The word of NIP-01, the HTTP status, or where the connection failed; empty when there is no more to say.
    pub detail: String,
    /// What the relay wrote, by `said::clean`.
    pub text: String,
    pub state: State,
    pub since_ms: i64,
    pub until_ms: i64,
    pub dns_ms: Option<u32>,
    pub tcp_ms: Option<u32>,
    pub tls_ms: Option<u32>,
    pub upgrade_ms: Option<u32>,
    /// From the first question to the first answer.
    pub answer_ms: Option<u32>,
    /// The address that it reached; `None` through a proxy, when it reached none, and for a host of `own_hosts`.
    pub ip: Option<IpAddr>,
}

#[derive(Clone, Debug, clickhouse::Row, Serialize, Deserialize)]
pub(super) struct Record {
    pub(super) relay_url_id: u32,
    at: i64,
    opened_for: i8,
    answer: i8,
    detail: String,
    text: String,
    state: i8,
    since: i64,
    until: i64,
    dns_ms: Option<u32>,
    tcp_ms: Option<u32>,
    tls_ms: Option<u32>,
    upgrade_ms: Option<u32>,
    answer_ms: Option<u32>,
    ip: Option<[u8; 16]>,
}

impl From<RelayCheck> for Record {
    fn from(c: RelayCheck) -> Record {
        Record {
            relay_url_id: c.relay.0,
            at: c.at_ms,
            opened_for: match c.opened_for {
                OpenedFor::Check => 1,
                OpenedFor::Reading => 2,
                OpenedFor::Live => 3,
            },
            answer: match c.answer {
                Answer::Online => 1,
                Answer::AuthRequired => 2,
                Answer::Refuses => 3,
                Answer::Error => 4,
                Answer::Later => 5,
                Answer::Silent => 6,
            },
            detail: c.detail,
            text: c.text,
            state: match c.state {
                State::Online => 1,
                State::AuthRequired => 2,
                State::Refuses => 3,
                State::NoAnswer => 4,
                State::NotChecked => 5,
                State::Error => 6,
            },
            since: c.since_ms,
            until: c.until_ms,
            dns_ms: c.dns_ms,
            tcp_ms: c.tcp_ms,
            tls_ms: c.tls_ms,
            upgrade_ms: c.upgrade_ms,
            answer_ms: c.answer_ms,
            ip: c.ip.map(|ip| match ip {
                IpAddr::V4(v4) => v4.to_ipv6_mapped().octets(),
                IpAddr::V6(v6) => v6.octets(),
            }),
        }
    }
}
