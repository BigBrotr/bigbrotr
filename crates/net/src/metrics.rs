//! The metrics of `net` (docs/spec/code.md#metrics, docs/spec/flow.md#metrics): one `register` into the registry of
//! the process, with the prefix `bb_net`. No metric has a relay label.

use prometheus_client::metrics::counter::Counter;
use prometheus_client::registry::Registry;

/// The counters of the politeness row of docs/spec/flow.md#metrics. A clone counts into the same series.
#[derive(Clone, Debug, Default)]
pub struct NetMetrics {
    /// `bb_net_requests_total`: every request that went out under the host ceiling.
    pub requests: Counter,
    /// `bb_net_connections_opened_total`: every new connection that the host budget let through.
    pub connections_opened: Counter,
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
    metrics
}
