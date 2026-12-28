//! The order of the relays in a page. A cursor names a relay by its number in the registry: two long URLs would not fit
//! in one.

use std::collections::HashMap;

use super::frame::Reads;
use super::groups::Sort;
use crate::ReadError;
use crate::cursor::not_one;

/// The place of a relay in the order of the URLs, of a row of `bigbrotr.relays`: that of `RelayPlace`, whose reason is
/// also the one here, although the cursor holds registry numbers.
const PLACE: &str = "if(relays.secret_path, (concat(extract(relays.url, '^[a-z]+://[^/]+'), '/…'), relays.id), \
                     (relays.url, toUInt32(0)))";
/// A place as text and number. The first one comes before every relay.
pub(super) type Place = (String, u32);

/// Each relay of the registry by its number, with its `url`, its `network` and its `place`, as a table of a statement.
pub(super) fn urls() -> String {
    format!(
        "(SELECT id, argMax(url, discovered_at) AS url, argMax(network, discovered_at) AS network, \
                 argMax({PLACE}, discovered_at) AS place FROM bigbrotr.relays GROUP BY id)"
    )
}

/// Each address of the registry by its number, with the number of the relay that it is of, as a table of a statement. The
/// relay map is asked once for each address: a call for each row of a statistics table is most of the cost of its read
/// (measured on 600,000 rows: 2 s of one thread beside 0.1 s).
pub(super) const ADDRESSES: &str = "(SELECT id, dictGetOrDefault('bigbrotr.canon', 'canonical', toUInt64(id), id) AS canonical \
      FROM (SELECT DISTINCT id FROM bigbrotr.relays))";

/// The condition of the rows of the relays with the numbers `ids`, whatever address of them `relay` holds.
pub(super) fn of_relays(ids: impl IntoIterator<Item = u32>) -> String {
    let ids: Vec<String> = ids.into_iter().map(|id| id.to_string()).collect();
    let ids = ids.join(", ");
    format!(" AND relay IN (SELECT id FROM {ADDRESSES} WHERE canonical IN ({ids}))")
}

/// The places of the relays with these registry numbers.
pub(super) async fn places(r: Reads<'_>, ids: &[u32]) -> Result<HashMap<u32, Place>, ReadError> {
    let ids: Vec<String> = ids.iter().map(u32::to_string).collect();
    let sql = format!(
        "SELECT id, (argMax({PLACE}, discovered_at) AS place).1, place.2 FROM bigbrotr.relays \
         WHERE id IN ({}) GROUP BY id",
        ids.join(", ")
    );
    let places: Vec<(u32, String, u32)> = r.rows("relays by number", &sql, &[]).await?;
    let place = |(id, text, number)| (id, (text, number));
    Ok(places.into_iter().map(place).collect())
}

/// The place of the relay of a cursor; `400 invalid-filter` for a number that no page gave.
pub(super) async fn place_of(r: Reads<'_>, relay: u64) -> Result<Place, ReadError> {
    let relay = u32::try_from(relay).map_err(|_| not_one())?;
    let mut places = places(r, &[relay]).await?;
    places.remove(&relay).ok_or_else(not_one)
}

/// The rows after a cursor of a page in the order of month or events, relay and kind.
pub(super) struct After {
    /// `WHERE …`, empty on the first page.
    pub(super) condition: String,
    place: Option<(String, String)>,
}

impl After {
    /// The parameters of `condition`.
    pub(super) fn params(&self) -> Vec<(&str, &str)> {
        let place = self.place.iter();
        let params = place.flat_map(|(text, number)| [("place", &**text), ("number", &**number)]);
        params.collect()
    }
}

/// The rows after the item with the key `after` in a statement whose relays are the table `u` of `urls`. A key begins with
/// `first`: the month of the item, or with `Sort::Events` its events.
pub(super) async fn after_relay(
    r: Reads<'_>,
    sort: Sort,
    (first, kind): (&str, &str),
    after: Option<[u64; 3]>,
) -> Result<After, ReadError> {
    let Some([m, relay, k]) = after else {
        return Ok(After {
            condition: String::new(),
            place: None,
        });
    };
    // the item of a month that is not recorded is of no relay, and a month has no other item then
    let (text, number) = match (relay, k) {
        (0, 0) => Place::default(),
        _ => place_of(r, relay).await?,
    };
    let place = "({place:String}, {number:UInt32})";
    let condition = match sort {
        Sort::Start => format!("WHERE ({first}, u.place, {kind}) > ({m}, {place}, {k})"),
        Sort::Events => {
            format!("WHERE ({first} < {m} OR {first} = {m} AND (u.place, {kind}) > ({place}, {k}))")
        }
    };
    Ok(After {
        condition,
        place: Some((text, number.to_string())),
    })
}
