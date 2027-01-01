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
//!
//! A `live` row for each relay and 5-min UTC bucket in which a socket of its actor delivered (`Report::Delivered`,
//! docs/spec/collect.md#backoff): `at` the first message, `last_at` the last, `events` the `EVENT` messages. Each part
//! reports a bucket at its end, the live part also at the end of a socket and the history part at the end of a work
//! item: the reports of one relay and bucket add up into one row. The row goes out at the first tick of the stage after
//! its bucket ends on the clock of the actors, so a census round reads it one epoch after the bucket, and at the end of
//! the stage (a clean stop, a pause) for each bucket that has not gone out. A report that comes after the row of its
//! bucket went out adds nothing, and its `at`, `last_at` and `events` are in no row: never two rows for one relay and
//! bucket, also across a plain restart (`Evidence::after_restart`).

use std::collections::{BTreeMap, HashMap};
use std::sync::Arc;
use std::time::{Duration, UNIX_EPOCH};

use bigbrotr_census::monitor::{Check, Open, Read, ReadEnd, Subject};
use bigbrotr_core::RelayId;
use bigbrotr_core::doc::CheckStatus;
use bigbrotr_core::relay_state::Writer;
use bigbrotr_net::actor::{Delivered, Dial, FirstAnswer};
use bigbrotr_net::addr::{Clock, Kind, Table};
use bigbrotr_store::Store;
use bigbrotr_store::census_reads;
use bigbrotr_store::writer::{CheckKind, CheckRow};

/// `collect-v1`: the check definition of collect's connections (docs/spec/census.md#check-result).
pub(super) const METHOD: u8 = 128;

/// The span of the bucket of a `live` row.
const BUCKET_MS: i64 = 300_000;
/// The buckets of the last day before the newest row of a relay that `Buckets` knows to have a row. A report of an
/// older bucket adds nothing: a history part that reports a day late has no row of its own to give.
const DAY_BUCKETS: i64 = 288;

/// What the admission stage keeps to write the rows: the CDN ranges of the dial table, the live connections that
/// wait for the first answer to their first live `REQ`, and the buckets of each relay whose `live` row waits.
pub(super) struct Evidence {
    table: Table,
    /// The clock of the actors: the times of the deliveries, and the end of each bucket.
    clock: Arc<dyn Clock>,
    /// The `at` of the `open` row of the live connection of each relay whose first live `REQ` has no answer yet. A
    /// later `REQ` on the same connection (the 24 h renewal, a subscription again after `CLOSED`) is no new connection:
    /// its answer gives no row.
    waits: HashMap<RelayId, i64>,
    buckets: HashMap<RelayId, Buckets>,
}

/// The `live` rows of one relay: the buckets whose row waits, and the buckets whose row went out.
#[derive(Default)]
struct Buckets {
    /// The deliveries of each bucket with no row yet, by the start of the bucket, with the host of the relay.
    open: BTreeMap<i64, (Delivered, u32)>,
    /// The start of the newest bucket whose row went out, and bit `i` of the mask: the bucket `i` buckets before it has
    /// its row too.
    written: Option<(i64, [u64; 5])>,
}

impl Buckets {
    /// The bucket that starts at `bucket_ms` has its row, or is too old to get one.
    fn closed(&self, bucket_ms: i64) -> bool {
        let Some((top, mask)) = self.written else {
            return false;
        };
        let back = (top - bucket_ms).div_euclid(BUCKET_MS);
        match back {
            ..0 => false,
            0..DAY_BUCKETS => {
                let i = usize::try_from(back).unwrap_or(0);
                mask[i / 64] & (1 << (i % 64)) != 0
            }
            _ => true,
        }
    }

    /// The row of the bucket that starts at `bucket_ms` went out.
    fn wrote(&mut self, bucket_ms: i64) {
        let (top, mut mask) = self.written.unwrap_or((bucket_ms, [0; 5]));
        let (top, back) = if bucket_ms > top {
            let shift = (bucket_ms - top).div_euclid(BUCKET_MS);
            mask = shifted(mask, shift);
            (bucket_ms, 0)
        } else {
            (top, (top - bucket_ms).div_euclid(BUCKET_MS))
        };
        if let Ok(i) = usize::try_from(back)
            && back < DAY_BUCKETS
        {
            mask[i / 64] |= 1 << (i % 64);
        }
        self.written = Some((top, mask));
    }
}

/// `mask` with each bit `by` places further back; the bits past the last place go.
fn shifted(mask: [u64; 5], by: i64) -> [u64; 5] {
    let Ok(by) = usize::try_from(by) else {
        return mask;
    };
    let mut out = [0; 5];
    for i in 0..320 {
        let to = i + by;
        if mask[i / 64] & (1 << (i % 64)) != 0 && to < 320 {
            out[to / 64] |= 1 << (to % 64);
        }
    }
    out
}

impl Evidence {
    pub(super) fn new(table: Table, clock: Arc<dyn Clock>) -> Evidence {
        Evidence {
            table,
            clock,
            waits: HashMap::new(),
            buckets: HashMap::new(),
        }
    }

    /// The `live` rows of collect in the record for the bucket in progress and the one before it count as written: a
    /// plain restart inside a bucket gives it no second row, and the deliveries of the new process in that bucket add
    /// nothing. A failed read leaves them unknown: the bucket may get a second row, which the census reads as one.
    pub(super) async fn after_restart(&mut self, store: &Store) {
        let now_ms = self.clock.unix_ms();
        let from_ms = now_ms - now_ms.rem_euclid(BUCKET_MS) - BUCKET_MS;
        let at = |ms: i64| UNIX_EPOCH + Duration::from_millis(u64::try_from(ms).unwrap_or(0));
        let rows = match store.census_rows(at(from_ms), at(now_ms + BUCKET_MS)).await {
            Ok(rows) => rows,
            Err(e) => {
                tracing::warn!(error = %e, "the live rows of the last buckets not read; a restart may add a second row");
                return;
            }
        };
        for r in rows {
            if let (Writer::Collect, census_reads::Check::Live { .. }) = (r.writer, r.check) {
                let b = self.buckets.entry(r.relay).or_default();
                b.wrote(r.at_ms - r.at_ms.rem_euclid(BUCKET_MS));
            }
        }
    }

    /// What a socket part of the actor of `relay`, on host `host`, received in one bucket: it adds up with the other
    /// reports of the bucket until its row goes out (`due`). A bucket whose row went out takes nothing more.
    pub(super) fn delivered(&mut self, d: &Delivered, host: u32) {
        let b = self.buckets.entry(d.relay).or_default();
        if b.closed(d.bucket_ms) {
            return;
        }
        b.open
            .entry(d.bucket_ms)
            .and_modify(|(sum, _)| {
                sum.first_ms = sum.first_ms.min(d.first_ms);
                sum.last_ms = sum.last_ms.max(d.last_ms);
                sum.events = sum.events.saturating_add(d.events);
                sum.messages = sum.messages.saturating_add(d.messages);
            })
            .or_insert((*d, host));
    }

    /// The `live` rows of the buckets that ended, on the clock of the actors.
    pub(super) fn due(&mut self) -> Vec<CheckRow> {
        let now_ms = self.clock.unix_ms();
        self.rows(|bucket_ms| bucket_ms + BUCKET_MS <= now_ms)
    }

    /// The `live` row of every bucket that has not gone out: at the end of the stage, once every actor has ended and
    /// reported the bucket in progress.
    pub(super) fn rest(&mut self) -> Vec<CheckRow> {
        self.rows(|_| true)
    }

    /// The rows of the open buckets that `out` takes, oldest first for each relay.
    fn rows(&mut self, out: impl Fn(i64) -> bool) -> Vec<CheckRow> {
        let mut rows = Vec::new();
        for b in self.buckets.values_mut() {
            let gone: Vec<i64> = b.open.keys().copied().take_while(|&k| out(k)).collect();
            for bucket_ms in gone {
                if let Some((d, host)) = b.open.remove(&bucket_ms) {
                    rows.push(live_row(&d, host));
                    b.wrote(bucket_ms);
                }
            }
        }
        rows.sort_by_key(|r| (r.relay, r.at_ms));
        rows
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
            Ok(o) => o.peer,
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
            peer: o.peer.map(|p| p.ip()),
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

/// The `live` row of the deliveries `d` of one relay and bucket, on host `host`: `ok`, `at` the first message,
/// `last_at` the last, `events` the `EVENT` messages (docs/spec/census.md#check-result), every other column empty.
fn live_row(d: &Delivered, host: u32) -> CheckRow {
    let mut row = CheckRow::new(
        CheckKind::Live,
        host,
        d.relay.0,
        d.first_ms,
        CheckStatus::Ok,
    );
    row.method = METHOD;
    row.last_at_ms = Some(d.last_ms);
    row.events = Some(u32::try_from(d.events).unwrap_or(u32::MAX));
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
        FirstAnswer::Silence | FirstAnswer::SlowDown => {
            Check::Read(Some(read(ReadEnd::Silent, 0))).row(s)
        }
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
    use bigbrotr_net::dial::{DialError, Family, Kept, Outcomes, Phases};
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
            peer: Some(SocketAddr::from((ip, 443))),
            family: Some(Family::V4),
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
        let clock: Arc<dyn Clock> = Arc::new(bigbrotr_net::addr::TokioClock::default());
        let table = Table::new(
            Arc::clone(&clock),
            &bigbrotr_net::metrics::NetMetrics::default(),
        );
        let mut e = Evidence::new(table, clock);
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
            families: Outcomes::default(),
        });
        let r = e.dial(&dial(Kind::Live, failed), 5);
        assert_eq!(
            (r.status, r.reason, r.ip, r.family),
            (CheckStatus::Fail, Some(CheckReason::Timeout), None, None)
        );
        assert_eq!(e.answered(RelayId(7), 5, Some(1), &FirstAnswer::Eose), None);
        e.dial(&dial(Kind::Other, Ok(opened([203, 0, 113, 9]))), 5);
        assert_eq!(e.answered(RelayId(7), 5, Some(1), &FirstAnswer::Eose), None);

        // A proxy that is down is a local fault, no evidence about the relay (docs/spec/census.md#refused).
        let proxy_down = Err(Unopened {
            reason: DialError::ProxyUnreachable,
            kept: Kept::default(),
            phases: Phases::default(),
            peer: None,
            families: Outcomes::default(),
        });
        let r = e.dial(&dial(Kind::Live, proxy_down), 5);
        assert_eq!(
            (r.status, r.reason, r.reason_text.as_str()),
            (
                CheckStatus::Unknown,
                Some(CheckReason::Monitor),
                "tor: proxy not reachable"
            )
        );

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
            families: Outcomes::default(),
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
            peer: Some(SocketAddr::from((Ipv6Addr::LOCALHOST, 443))),
            family: Some(Family::V6),
            phases: Phases::default(),
        });
        assert_eq!(
            e.dial(&dial(Kind::Other, v6), 5).family,
            Some(RowFamily::V6)
        );
    }

    /// A clock whose Unix time the test sets.
    struct Set(std::sync::atomic::AtomicI64);

    impl Clock for Set {
        fn now(&self) -> std::time::Duration {
            std::time::Duration::ZERO
        }

        fn unix_ms(&self) -> i64 {
            self.0.load(std::sync::atomic::Ordering::SeqCst)
        }

        fn sleep(
            &self,
            _: std::time::Duration,
        ) -> std::pin::Pin<Box<dyn std::future::Future<Output = ()> + Send>> {
            Box::pin(std::future::ready(()))
        }
    }

    /// What one socket part reported of `relay` in the bucket of `first_ms`.
    fn delivered(relay: u32, first_ms: i64, last_ms: i64, events: u64) -> Delivered {
        Delivered {
            relay: RelayId(relay),
            bucket_ms: first_ms - first_ms.rem_euclid(BUCKET_MS),
            first_ms,
            last_ms,
            events,
            messages: events + 1,
        }
    }

    /// `(relay, at, last_at, events)` of each row, which must each be a `live` row of collect on host 5.
    fn live(rows: &[CheckRow]) -> Vec<(u32, i64, i64, u32)> {
        rows.iter()
            .map(|r| {
                assert_eq!(
                    (r.kind, r.method, r.round, r.host, r.status),
                    (CheckKind::Live, METHOD, 0, 5, CheckStatus::Ok)
                );
                (r.relay, r.at_ms, r.last_at_ms.unwrap(), r.events.unwrap())
            })
            .collect()
    }

    // evidence::live_buckets_add_up. Property: the reports of one relay and bucket, of the live part and of the history
    // part, in any order, give one `live` row with the first `at`, the last `last_at` and the sum of `events`; the row
    // goes out when its bucket ends, not a millisecond before, or at `rest`; a report after the row of its bucket went
    // out gives no second row, also a day later; a late report of a bucket with no row gives its row; relays do not
    // mix. Source of truth: docs/spec/collect.md#backoff (one `live` row per relay and 5-min bucket, `at` the first,
    // `last_at` the last, `events` the `EVENT` count), docs/spec/census.md#check-result; the buckets worked here by
    // hand.
    #[test]
    fn live_buckets_add_up() {
        // A bucket start: 2026-12-15T00:00:00Z.
        const B: i64 = 1_797_292_800_000;
        let clock = Arc::new(Set(std::sync::atomic::AtomicI64::new(B)));
        let table = Table::new(
            Arc::new(bigbrotr_net::addr::TokioClock::default()),
            &bigbrotr_net::metrics::NetMetrics::default(),
        );
        let actors: Arc<dyn Clock> = clock.clone();
        let mut e = Evidence::new(table, actors);
        let at = |ms: i64| clock.0.store(ms, std::sync::atomic::Ordering::SeqCst);
        // Bucket 0 of relay 7: history first, then live; relay 8 only live, in bucket 1.
        e.delivered(&delivered(7, B + 40_000, B + 90_000, 3), 5);
        e.delivered(&delivered(7, B + 1_000, B + 299_999, 10), 5);
        e.delivered(&delivered(8, B + BUCKET_MS + 5, B + BUCKET_MS + 6, 0), 5);
        at(B + BUCKET_MS - 1);
        assert_eq!(live(&e.due()), vec![]);
        at(B + BUCKET_MS);
        assert_eq!(live(&e.due()), vec![(7, B + 1_000, B + 299_999, 13)]);
        // Late reports of bucket 0: none gives a second row.
        e.delivered(&delivered(7, B + 500, B + 600, 1), 5);
        at(B + 3 * BUCKET_MS);
        assert_eq!(
            live(&e.due()),
            vec![(8, B + BUCKET_MS + 5, B + BUCKET_MS + 6, 0)]
        );
        // Relay 7 delivers again in bucket 5; a history report of bucket 2, which has no row, comes after.
        e.delivered(
            &delivered(7, B + 5 * BUCKET_MS, B + 5 * BUCKET_MS + 9, 2),
            5,
        );
        at(B + 7 * BUCKET_MS);
        assert_eq!(
            live(&e.due()),
            vec![(7, B + 5 * BUCKET_MS, B + 5 * BUCKET_MS + 9, 2)]
        );
        e.delivered(
            &delivered(7, B + 2 * BUCKET_MS + 3, B + 2 * BUCKET_MS + 4, 0),
            5,
        );
        e.delivered(
            &delivered(7, B + 5 * BUCKET_MS + 20, B + 5 * BUCKET_MS + 30, 9),
            5,
        );
        assert_eq!(
            live(&e.due()),
            vec![(7, B + 2 * BUCKET_MS + 3, B + 2 * BUCKET_MS + 4, 0)]
        );
        // A day of rows later, bucket 0 and bucket 5 still have theirs.
        let day = DAY_BUCKETS * BUCKET_MS;
        e.delivered(&delivered(7, B + day, B + day + 1, 0), 5);
        at(B + day + BUCKET_MS);
        assert_eq!(live(&e.due()), vec![(7, B + day, B + day + 1, 0)]);
        e.delivered(&delivered(7, B + 7, B + 8, 1), 5);
        e.delivered(
            &delivered(7, B + 5 * BUCKET_MS, B + 5 * BUCKET_MS + 1, 1),
            5,
        );
        // The bucket in progress goes out at `rest`, and only once.
        e.delivered(
            &delivered(7, B + day + BUCKET_MS + 1, B + day + BUCKET_MS + 2, 4),
            5,
        );
        assert_eq!(live(&e.due()), vec![]);
        assert_eq!(
            live(&e.rest()),
            vec![(7, B + day + BUCKET_MS + 1, B + day + BUCKET_MS + 2, 4)]
        );
        assert_eq!(live(&e.rest()), vec![]);
        e.delivered(
            &delivered(7, B + day + BUCKET_MS + 3, B + day + BUCKET_MS + 4, 4),
            5,
        );
        assert_eq!(live(&e.rest()), vec![]);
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
