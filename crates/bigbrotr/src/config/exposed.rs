//! The block `exposed` of `config check` (docs/spec/config.md#config-check): what this installation serves and sends
//! with the values of the file. The numbers and the paths are those of the code that enforces them.

use bigbrotr_core::doc::RouteAccess;
use bigbrotr_query::{ANONYMOUS_MEMORY, Budget};
use bigbrotr_serve::http::Limits;
use bigbrotr_serve::settings::Access;
use schemars::JsonSchema;
use serde::Serialize;

use super::Config;

/// What goes to strangers, what needs a token, and what stands in front.
#[derive(Debug, Serialize, JsonSchema)]
pub(crate) struct ExposedDoc {
    /// `[serve] access`: `private` or `public`.
    pub(crate) access: String,
    /// `[serve] surfaces`.
    pub(crate) surfaces: Vec<String>,
    /// The paths that only a token with the scope `ops` opens, in both modes.
    pub(crate) needs_ops: Vec<String>,
    /// The limits of a reader without a token; `null` in `private` mode, in which nobody reads without one.
    pub(crate) anonymous: Option<AnonymousPlan>,
    /// What a reader without a token gets of an event that is marked deleted, vanished or expired; `null` in `private`
    /// mode.
    pub(crate) events: Option<String>,
    /// `[census.publish] enabled`: the NIP-66 events go out.
    pub(crate) publishes_nip66: bool,
    /// `[rank.publish] enabled`: the NIP-85 assertions go out.
    pub(crate) publishes_nip85: bool,
    /// `null` in `private` mode.
    pub(crate) proxy: Option<ProxyPlan>,
}

/// What a reader without a token can take (docs/spec/api.md#budget).
#[derive(Debug, Serialize, JsonSchema)]
pub(crate) struct AnonymousPlan {
    pub(crate) request_rows: u64,
    pub(crate) request_s: u64,
    pub(crate) request_memory_bytes: u64,
    pub(crate) address_rows_per_minute: u64,
    pub(crate) address_requests: usize,
    /// Of all addresses together.
    pub(crate) rows_per_minute: u64,
    pub(crate) requests: usize,
    pub(crate) waiting: usize,
}

/// What stands between a public serve and the internet.
#[derive(Clone, Copy, Debug, Serialize, JsonSchema)]
pub(crate) struct ProxyPlan {
    /// `COMPOSE_PROFILES` holds `proxy`.
    pub(crate) profile: bool,
    /// `BIGBROTR_DOMAIN` has a value.
    pub(crate) domain: bool,
    /// The entries of `[serve] trusted_proxies`.
    pub(crate) trusted_proxies: usize,
}

/// The line `events`, in its lines on a terminal: the command stands whole. No key changes what is served of a marked
/// event (docs/spec/config.md#marked).
pub(crate) const MARKED: [&str; 3] = [
    "marked deleted, vanished or expired: served as they are",
    "stored, with their marks. To take their content out:",
    "bigbrotr prune --marked --to lean",
];

impl ExposedDoc {
    /// `profile`: the profile `proxy` is on; `domain`: the public name is set.
    pub(crate) fn of(config: &Config, profile: bool, domain: bool) -> ExposedDoc {
        let serve = &config.serve;
        let is_public = serve.access == Access::Public;
        let paths = bigbrotr_serve::marks(&serve.surfaces).into_iter();
        ExposedDoc {
            access: serve.access.as_str().to_owned(),
            surfaces: serve
                .surfaces
                .iter()
                .map(|s| s.as_str().to_owned())
                .collect(),
            needs_ops: paths
                .filter(|(_, mark)| *mark == RouteAccess::Ops)
                .map(|(path, _)| path)
                .collect(),
            anonymous: is_public.then(AnonymousPlan::of_serve),
            events: is_public.then(|| MARKED.join(" ")),
            publishes_nip66: config.publish.enabled,
            publishes_nip85: config.rank.publish.enabled,
            proxy: is_public.then_some(ProxyPlan {
                profile,
                domain,
                trusted_proxies: serve.trusted_proxies.len(),
            }),
        }
    }
}

impl AnonymousPlan {
    fn of_serve() -> AnonymousPlan {
        let (request, limits) = (Budget::ANONYMOUS, Limits::START);
        AnonymousPlan {
            request_rows: request.max_rows_to_read,
            request_s: request.max_time.as_secs(),
            request_memory_bytes: ANONYMOUS_MEMORY,
            address_rows_per_minute: limits.address_rows,
            address_requests: limits.address_open,
            rows_per_minute: limits.anonymous_rows,
            requests: limits.anonymous_slots,
            waiting: limits.waiting,
        }
    }
}
