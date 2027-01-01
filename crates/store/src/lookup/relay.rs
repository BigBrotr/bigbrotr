//! What the alerts say of a relay, and where this installation measures from.

use std::time::{Duration, SystemTime, UNIX_EPOCH};

use bigbrotr_core::doc::{Health, Vantage};

use super::{Door, LookupError};
use crate::Store;
use crate::census::StoredRound;
use crate::writer::Families;

/// `SeenOnNoOtherHigh` fires above this share (start value, docs/spec/flow.md#alerts).
pub const SEEN_ON_NO_OTHER_HIGH: f64 = 0.25;
/// It exists only where collect asks at least this many relays (start value): of a few, one has such a share by itself.
pub const SEEN_ON_NO_OTHER_OF: usize = 10;
/// `ListedRelayDown` fires when a listed relay has given no answer this long (docs/spec/flow.md#alerts).
pub const LISTED_DOWN_HOLD_S: u64 = 300;

/// Where this installation measures from, when the newest round has an area or an AS: with neither, nothing says where it
/// stands (docs/spec/census.md#canary).
pub async fn place(door: impl Into<Door<'_>>) -> Result<Option<Vantage>, LookupError> {
    let place = vantage(Store::newest_round(&door.into().clickhouse()).await?);
    Ok((place.geohash.is_some() || place.asn.is_some()).then_some(place))
}

/// Where the measurements come from, by the latest `rounds` row: the families whose canary passed, the geohash and
/// the AS of the egress (`null` when the round has none).
fn vantage(newest: Option<StoredRound>) -> Vantage {
    let row = newest.map(|r| r.row);
    let families = match row.as_ref().and_then(|r| r.families) {
        Some(Families::V4) => vec!["v4"],
        Some(Families::V6) => vec!["v6"],
        Some(Families::V4V6) => vec!["v4", "v6"],
        None => Vec::new(),
    };
    Vantage {
        families: families.into_iter().map(str::to_owned).collect(),
        geohash: row
            .as_ref()
            .map(|r| r.vantage.clone())
            .filter(|v| !v.is_empty()),
        asn: row.and_then(|r| r.vantage_asn),
    }
}

/// What `ListedRelayDown` says of a listed relay with no answer since a failed round.
pub fn silent_word(health: Health) -> &'static str {
    match health {
        Health::Down => "down",
        Health::Up | Health::Unknown => "failing",
    }
}

pub(crate) fn system_time(ms: i64) -> SystemTime {
    UNIX_EPOCH + Duration::from_millis(u64::try_from(ms).unwrap_or(0))
}
