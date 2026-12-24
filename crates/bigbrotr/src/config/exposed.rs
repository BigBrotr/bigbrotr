//! The block `exposed` of `config check` (docs/spec/config.md#config-check): what this installation serves and sends
//! with the values of the file. The numbers and the paths are those of the code that enforces them.

use bigbrotr_core::doc::RouteAccess;
use bigbrotr_core::kinds::RESTRICTED;
use bigbrotr_core::url::RelayUrl;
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
    /// `[serve] url`, the address of the archive relay; `null`: a Nostr client cannot log in with its key there.
    pub(crate) relay_url: Option<String>,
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

// docs/spec/api.md#budget.
/// What a reader without a token can take.
#[derive(Debug, Serialize, JsonSchema)]
pub(crate) struct AnonymousPlan {
    /// The most rows of one request.
    pub(crate) request_rows: u64,
    /// The longest time of one request, in seconds.
    pub(crate) request_s: u64,
    /// The most memory of one request, in bytes.
    pub(crate) request_memory_bytes: u64,
    /// The rows that one address may read in a minute.
    pub(crate) address_rows_per_minute: u64,
    /// The requests at once of one address.
    pub(crate) address_requests: usize,
    /// Of all addresses together.
    pub(crate) rows_per_minute: u64,
    /// The requests at once of all addresses together.
    pub(crate) requests: usize,
    /// The requests that may wait for a place.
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

/// The line `events`, in its lines on a terminal. No key changes what is served of a marked event
/// (docs/spec/config.md#marked).
pub(crate) const MARKED: [&str; 4] = [
    "marked deleted, vanished or expired: served as they are",
    "stored, with their marks",
    "To take their content out:",
    "bigbrotr prune --marked --to lean",
];

/// The events that the archive relay gives to a party of them alone (docs/spec/api.md#restricted-events), and the pages
/// and the API only with a token (docs/spec/api.md#without-a-token), in words.
pub(crate) fn restricted_events() -> String {
    let kinds: Vec<String> = RESTRICTED.iter().map(|kind| kind.0.to_string()).collect();
    format!(
        "direct messages and private app data (kinds {})",
        kinds.join(", ")
    )
}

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
            relay_url: serve.url.as_ref().map(RelayUrl::shown),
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
