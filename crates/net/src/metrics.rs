//! The metrics of `net` (docs/spec/code.md#metrics, docs/spec/flow.md#metrics): one `register` into the registry of
//! the process, with the prefix `bb_net`. No metric has a relay label.

use std::sync::atomic::AtomicU64;

use bigbrotr_core::Method;
use bigbrotr_core::refusal::Refusal;
use prometheus_client::encoding::EncodeLabelSet;
use prometheus_client::metrics::counter::Counter;
use prometheus_client::metrics::family::Family;
use prometheus_client::metrics::gauge::Gauge;
use prometheus_client::registry::Registry;

/// The label of `bb_net_refused_total`: the refused answer, by the names of the refusal measure
/// (docs/spec/collect.md#limits): `429`, `403`, `503`, `rate-limited`, `notice`.
#[derive(Clone, Debug, Hash, PartialEq, Eq, EncodeLabelSet)]
pub struct AnswerLabel {
    pub answer: String,
}

impl AnswerLabel {
    pub fn of(refusal: Refusal) -> Self {
        let answer = match refusal {
            Refusal::Http(status) => status.to_string(),
            Refusal::ClosedRateLimited => "rate-limited".to_owned(),
            Refusal::Notice(_) => "notice".to_owned(),
        };
        Self { answer }
    }
}

/// The label of `bb_net_received_bytes_total`: the method of the session that the bytes are read for, `live`, `req` or
/// `neg` (docs/spec/flow.md#metrics); a request by ids is `req`. A history socket counts each request under its
/// method; a live socket counts the bytes read up to each frame under the method of the frame's subscription, so the
/// frames of a recovery count `req`.
#[derive(Clone, Debug, Hash, PartialEq, Eq, EncodeLabelSet)]
pub struct MethodLabel {
    pub method: String,
}

impl MethodLabel {
    pub fn of(method: Method) -> Self {
        Self {
            method: method.as_str().to_owned(),
        }
    }
}

/// The label of `bb_net_sockets{state}`: the socket state of docs/spec/collect.md#backoff, `probe`, `connected`,
/// `backoff`, `refused` or `revisit` (`actor::status::Socket::as_str`).
#[derive(Clone, Debug, Hash, PartialEq, Eq, EncodeLabelSet)]
pub struct StateLabel {
    pub state: String,
}

/// The counters of the politeness row of docs/spec/flow.md#metrics. A clone counts into the same series.
#[derive(Clone, Debug, Default)]
pub struct NetMetrics {
    /// `bb_net_requests_total`: every request that went out under the host ceiling.
    pub requests: Counter,
    /// `bb_net_connections_opened_total`: every new connection that the host budget let through.
    pub connections_opened: Counter,
    /// `bb_net_refused_total{answer}`: every refused answer.
    pub refused: Family<AnswerLabel, Counter>,
    /// `bb_net_hosts_paused`: the hosts whose refusal pause runs.
    pub hosts_paused: Gauge,
    /// `bb_net_read_pause_seconds_total`: the time live sockets were not read: no token of the bucket, no permit, the
    /// cold quota, or a full channel to collect (docs/spec/collect.md#live).
    pub read_pause_seconds: Counter<f64, AtomicU64>,
    /// `bb_net_live_pause_ends_total`: the live sessions that the pause limit ended.
    pub live_pause_ends: Counter,
    /// `bb_net_received_bytes_total{method}`: every byte read from a relay socket of an actor.
    pub received: Family<MethodLabel, Counter>,
    /// `bb_net_sockets{state}`: the actors with a live part, by the socket state of that part.
    pub sockets: Family<StateLabel, Gauge>,
}

impl NetMetrics {
    /// The series of `bb_net_received_bytes_total` of `method`.
    pub fn received(&self, method: Method) -> Counter {
        self.received
            .get_or_create(&MethodLabel::of(method))
            .clone()
    }
}

pub fn register(registry: &mut Registry) -> NetMetrics {
    let metrics = NetMetrics::default();
    let r = registry.sub_registry_with_prefix("bb_net");
    // A counter gets the suffix `_total` from the encoder.
    r.register(
        "requests",
        "Requests sent to relays: REQ, COUNT, NEG-OPEN and requests by ids",
        metrics.requests.clone(),
    );
    r.register(
        "connections_opened",
        "New connections to relays that the host budget let through",
        metrics.connections_opened.clone(),
    );
    r.register(
        "refused",
        "Answers of the refused class, by answer: 429, 403, 503, rate-limited, notice",
        metrics.refused.clone(),
    );
    r.register(
        "hosts_paused",
        "Hosts whose refusal pause runs now",
        metrics.hosts_paused.clone(),
    );
    r.register(
        "read_pause_seconds",
        "Seconds in which a live socket was not read: no token, no permit, the cold quota or a full channel",
        metrics.read_pause_seconds.clone(),
    );
    r.register(
        "live_pause_ends",
        "Live sessions that the live pause limit ended",
        metrics.live_pause_ends.clone(),
    );
    r.register(
        "received_bytes",
        "Bytes read from relay sockets, by the method of the sessions the socket reads for: live, req, neg",
        metrics.received.clone(),
    );
    r.register(
        "sockets",
        "Relays with a live part, by its socket state: probe, connected, backoff, refused, revisit",
        metrics.sockets.clone(),
    );
    metrics
}
