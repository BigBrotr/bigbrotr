//! The relay life cycle rule (docs/spec/census.md#life-cycle, docs/spec/census.md#refusals). The words of a run of
//! refusals come first, because the relay document carries them (`refused.words`, docs/spec/api.md#res-relay).

use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

/// The one rule for a run of refused rounds, as every surface names it (docs/spec/census.md#refusals). A relay
/// with no run has no word: `None`.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum Words {
    /// The run is shorter than 7 days: "paused (rate limit)".
    Paused,
    /// The run is 7 days or more: "refuses this installation".
    Refuses,
    /// 7 days of HTTP 403 with `cf-mitigated`: "blocked by the CDN's bot protection".
    BotProtection,
}
