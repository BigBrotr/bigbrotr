//! collect's evidence for the census (docs/spec/collect.md#backoff, docs/spec/census.md#check-result): the `checks`
//! rows of its own connections, with `method` = `collect-v1` and `round` 0. An `open` row for each dial that tried a
//! connection (`Report::Dial`: live, history, body fetch), and a `read` row for the first answer to the first live
//! `REQ` of each new live connection (`Report::Answered`). The rows go to the chain as `Item::Check`
//! (`admit::stage`); collect writes no relay state and no health (docs/spec/collect.md#role).
//!
//! The census maps a dial and a read to its rows with the same functions (`bigbrotr_census::monitor::Check::row`), so
//! the reasons, the kept headers and the text rules are one path. collect records only the family that won, never
//! the TCP outcome of each family (`tcp_v4`, `tcp_v6`). The `read` row of a connection has the `at` of its `open` row,
//! as the census writes its own two rows of one connection.

use std::collections::HashMap;

use bigbrotr_census::monitor::{Check, Open, Read, ReadEnd, Subject};
use bigbrotr_core::RelayId;
use bigbrotr_core::doc::CheckStatus;
use bigbrotr_net::actor::{Dial, FirstAnswer};
use bigbrotr_net::addr::{Kind, Table};
use bigbrotr_store::writer::{CheckKind, CheckRow};

/// `collect-v1`: the check definition of collect's connections (docs/spec/census.md#check-result).
pub(super) const METHOD: u8 = 128;

/// What the admission stage keeps to write the rows: the CDN ranges of the dial table, and the live connections that
/// wait for the first answer to their first live `REQ`.
pub(super) struct Evidence {
    table: Table,
    /// The `at` of the `open` row of the live connection of each relay whose first live `REQ` has no answer yet. A
    /// later `REQ` on the same connection (the 24 h renewal, a subscription again after `CLOSED`) is no new connection:
    /// its answer gives no row.
    waits: HashMap<RelayId, i64>,
}

impl Evidence {
    pub(super) fn new(table: Table) -> Evidence {
        Evidence {
            table,
            waits: HashMap::new(),
        }
    }

    /// The `open` row of `d`, of a relay on host `host`. A live dial that opened its socket waits for its `read` row;
    /// any other live dial of the relay ends that wait.
    pub(super) fn dial(&mut self, d: &Dial, host: u32) -> CheckRow {
        if d.kind == Kind::Live {
            match d.outcome {
                Ok(_) => self.waits.insert(d.relay, d.at_ms),
                Err(_) => self.waits.remove(&d.relay),
            };
        }
        let peer = match &d.outcome {
            Ok(o) => Some(o.peer),
            Err(u) => u.peer,
        };
        let cdn = peer.and_then(|p| self.table.cdn(p.ip()));
        open_row(d, host, cdn)
    }

    /// The `read` row of the first answer to a live `REQ` of `relay`, on host `host`, when that `REQ` is the first of
    /// a new live connection; `ms` from the `REQ` to the answer, `None` when collect stopped reading in between.
    pub(super) fn answered(
        &mut self,
        relay: RelayId,
        host: u32,
        ms: Option<i64>,
        answer: &FirstAnswer,
    ) -> Option<CheckRow> {
        let at_ms = self.waits.remove(&relay)?;
        Some(read_row(Subject { relay, host, at_ms }, ms, answer))
    }
}

/// The `open` row of one dial: `ok` with its phases, address, family and `cdn`, or `fail` with its reason, its phases
/// up to the failure, the address, family and `cdn` when TCP connected and, for an answer other than `101`, its status
/// and kept headers.
pub(super) fn open_row(d: &Dial, host: u32, cdn: Option<&str>) -> CheckRow {
    let host_sockets = u16::try_from(d.host_sockets).unwrap_or(u16::MAX);
    let open = match &d.outcome {
        Ok(o) => Open {
            phases: o.phases,
            peer: Some(o.peer.ip()),
            cdn: cdn.map(str::to_owned),
            host_sockets,
            ..Open::default()
        },
        Err(u) => Open {
            failure: Some(u.reason),
            phases: u.phases,
            peer: u.peer.map(|p| p.ip()),
            cdn: cdn.map(str::to_owned),
            kept: u.kept.clone(),
            host_sockets,
            ..Open::default()
        },
    };
    let mut row = Check::Open(open).row(Subject {
        relay: d.relay,
        host,
        at_ms: d.at_ms,
    });
    row.method = METHOD;
    row
}

/// The `read` row of a first answer, at the `at` of the `open` row of its connection (`s`): `ok` on `EOSE` or an
/// event, with `events` the events up to that answer (0 or 1); `fail` with the reason of the `CLOSED` prefix and its
/// cleaned text; `fail` `timeout` after the silence limit; `ok` with `auth_challenge` on an `AUTH` challenge, an answer
/// of the relay (docs/spec/census.md#health-evidence). `ms` only on an answer that is no failure
/// (docs/spec/census.md#checks: "A failure is never 0 ms").
pub(super) fn read_row(s: Subject, ms: Option<i64>, answer: &FirstAnswer) -> CheckRow {
    let ms = ms.map(|m| u32::try_from(m.max(0)).unwrap_or(u32::MAX));
    let read = |end, events| Read {
        end,
        ms,
        events,
        auth_challenge: false,
    };
    let mut row = match answer {
        FirstAnswer::Eose => Check::Read(Some(read(ReadEnd::Eose, 0))).row(s),
        FirstAnswer::Event => Check::Read(Some(read(ReadEnd::Event, 1))).row(s),
        FirstAnswer::Closed(message) => Check::Read(Some(read(
            ReadEnd::Closed {
                message: message.clone(),
                params: None,
            },
            0,
        )))
        .row(s),
        FirstAnswer::Silence => Check::Read(Some(read(ReadEnd::Silent, 0))).row(s),
        // No end of the census reader: the census reads on after a challenge, collect reports only the first answer.
        FirstAnswer::Auth => {
            let mut r = CheckRow::new(CheckKind::Read, s.host, s.relay.0, s.at_ms, CheckStatus::Ok);
            r.ms = ms;
            r.auth_challenge = true;
            r
        }
    };
    row.method = METHOD;
    row
}

#[cfg(test)]
mod tests {
    use std::net::{Ipv4Addr, Ipv6Addr, SocketAddr};

    use bigbrotr_core::relay_state::CheckReason;
    use bigbrotr_net::actor::{Opened, Unopened};
    use bigbrotr_net::dial::{DialError, Family, Kept, Phases};
    use bigbrotr_store::writer::Family as RowFamily;

    use super::*;

    const AT: i64 = 1_797_336_000_123;

    fn dial(kind: Kind, outcome: Result<Opened, Unopened>) -> Dial {
        Dial {
            relay: RelayId(7),
            kind,
            at_ms: AT,
            host_sockets: 3,
            outcome,
        }
    }

    fn opened(ip: [u8; 4]) -> Opened {
        Opened {
            peer: SocketAddr::from((ip, 443)),
            family: Family::V4,
            phases: Phases {
                dns_ms: Some(4),
                tcp_ms: Some(10),
                tls_ms: Some(20),
                upgrade_ms: Some(30),
                ms: Some(60),
            },
        }
    }

    // Property: the rows of collect are the census rows of the same dial and read with method 128 and round 0, the
    // winning family only, and the host of the relay; a later live `REQ` on the same connection and a read after a
    // failed live dial give no `read` row; the `read` row has the `at` of its `open` row. Source of truth:
    // docs/spec/collect.md#backoff ("collect's evidence for the census"), docs/spec/census.md#check-result, the cases
    // worked here by hand.
    #[test]
    fn rows_of_dials_and_answers() {
        let table = Table::new(
            std::sync::Arc::new(bigbrotr_net::addr::TokioClock::default()),
            &bigbrotr_net::metrics::NetMetrics::default(),
        );
        let mut e = Evidence::new(table);
        let r = e.dial(&dial(Kind::Live, Ok(opened([203, 0, 113, 9]))), 5);
        assert_eq!(
            (r.kind, r.host, r.relay, r.at_ms, r.method, r.round),
            (CheckKind::Open, 5, 7, AT, METHOD, 0)
        );
        assert_eq!((r.status, r.reason), (CheckStatus::Ok, None));
        assert_eq!(
            (r.ms, r.dns_ms, r.tcp_ms, r.tls_ms, r.upgrade_ms),
            (Some(60), Some(4), Some(10), Some(20), Some(30))
        );
        assert_eq!(r.family, Some(RowFamily::V4));
        assert_eq!(r.ip, Some(Ipv4Addr::new(203, 0, 113, 9).to_ipv6_mapped()));
        assert_eq!((r.tcp_v4, r.tcp_v6, r.host_sockets), (None, None, 3));
        let read = e
            .answered(RelayId(7), 5, Some(12), &FirstAnswer::Eose)
            .unwrap();
        assert_eq!(
            (read.kind, read.at_ms, read.status, read.ms, read.events),
            (CheckKind::Read, AT, CheckStatus::Ok, Some(12), Some(0))
        );
        assert_eq!(read.method, METHOD);
        assert_eq!(
            e.answered(RelayId(7), 5, Some(3), &FirstAnswer::Eose),
            None,
            "a renewal"
        );

        // A failed live dial ends the wait; a history dial does not start one.
        e.dial(&dial(Kind::Live, Ok(opened([203, 0, 113, 9]))), 5);
        let failed = Err(Unopened {
            reason: DialError::Timeout,
            kept: Kept::default(),
            phases: Phases {
                dns_ms: Some(4),
                ..Phases::default()
            },
            peer: None,
        });
        let r = e.dial(&dial(Kind::Live, failed), 5);
        assert_eq!(
            (r.status, r.reason, r.ip, r.family),
            (CheckStatus::Fail, Some(CheckReason::Timeout), None, None)
        );
        assert_eq!(e.answered(RelayId(7), 5, Some(1), &FirstAnswer::Eose), None);
        e.dial(&dial(Kind::Other, Ok(opened([203, 0, 113, 9]))), 5);
        assert_eq!(e.answered(RelayId(7), 5, Some(1), &FirstAnswer::Eose), None);

        // A refusal keeps its status, its headers and the address it reached; an IPv6 peer gives v6.
        let refused = Err(Unopened {
            reason: DialError::Http(429),
            kept: Kept {
                retry_after: Some("600".into()),
                server: Some("nginx".into()),
                cf_mitigated: None,
                via: Some("1.1 proxy".into()),
            },
            phases: Phases::default(),
            peer: Some(SocketAddr::from((Ipv6Addr::LOCALHOST, 443))),
        });
        let r = e.dial(&dial(Kind::Other, refused), 5);
        assert_eq!(
            (r.status, r.reason, r.http_status),
            (CheckStatus::Fail, Some(CheckReason::Http), Some(429))
        );
        assert_eq!(
            (
                r.retry_after.as_deref(),
                r.server.as_deref(),
                r.via.as_deref()
            ),
            (Some("600"), Some("nginx"), Some("1.1 proxy"))
        );
        assert_eq!(
            (r.family, r.ip),
            (Some(RowFamily::V6), Some(Ipv6Addr::LOCALHOST))
        );
        let v6 = Ok(Opened {
            peer: SocketAddr::from((Ipv6Addr::LOCALHOST, 443)),
            family: Family::V6,
            phases: Phases::default(),
        });
        assert_eq!(
            e.dial(&dial(Kind::Other, v6), 5).family,
            Some(RowFamily::V6)
        );
    }

    // Property: each first answer gives the `read` row that docs/spec/collect.md#backoff names: `ok` on `EOSE` or an
    // event with `ms`; `fail` with the reason of the `CLOSED` prefix, its text without URLs and addresses, and no
    // `ms`; `ok` with `auth_challenge` 1 on an `AUTH` challenge; `fail` `timeout` with no `ms` after the silence
    // limit; no `ms` when reading stopped. Source of truth: docs/spec/census.md#check-result (the reason list, the
    // `ms` row) and #checks ("A failure is never 0 ms"), the texts worked here by hand.
    #[test]
    fn read_rows_of_first_answers() {
        let s = Subject {
            relay: RelayId(7),
            host: 5,
            at_ms: AT,
        };
        let row = |ms, a: FirstAnswer| {
            let r = read_row(s, ms, &a);
            assert_eq!(
                (r.kind, r.method, r.round, r.host, r.relay, r.at_ms),
                (CheckKind::Read, METHOD, 0, 5, 7, AT)
            );
            (r.status, r.reason, r.ms, r.auth_challenge, r.reason_text)
        };
        assert_eq!(
            row(Some(9), FirstAnswer::Event),
            (CheckStatus::Ok, None, Some(9), false, String::new())
        );
        assert_eq!(
            row(None, FirstAnswer::Eose),
            (CheckStatus::Ok, None, None, false, String::new())
        );
        assert_eq!(
            row(
                Some(0),
                FirstAnswer::Closed(
                    "auth-required: see wss://a.example/x from 198.51.100.7:443".into()
                )
            ),
            (
                CheckStatus::Fail,
                Some(CheckReason::AuthRequired),
                None,
                false,
                "auth-required: see <url> from <address>".to_owned()
            )
        );
        assert_eq!(
            row(Some(5), FirstAnswer::Closed("rate-limited: slow".into())).1,
            Some(CheckReason::RateLimited)
        );
        assert_eq!(
            row(Some(5), FirstAnswer::Closed("no prefix".into())).1,
            Some(CheckReason::Error)
        );
        assert_eq!(
            row(Some(4), FirstAnswer::Auth),
            (CheckStatus::Ok, None, Some(4), true, String::new())
        );
        assert_eq!(
            row(None, FirstAnswer::Silence),
            (
                CheckStatus::Fail,
                Some(CheckReason::Timeout),
                None,
                false,
                String::new()
            )
        );
    }
}
