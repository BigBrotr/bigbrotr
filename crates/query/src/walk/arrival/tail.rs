//! A page of the live tail of the archive relay (docs/spec/api.md#archive-relay): what a relay serves of the next rows of
//! the epochs of one lane. It takes the same few statements whatever its events are, so the tail follows what arrives.

use std::collections::{BTreeMap, BTreeSet};

use super::super::marks::winners;
use super::super::{Body, Group, IN_ORDER, ITEM_BYTES, Item, Reads, join, one_of, prefix};
use super::{Arrival, At, Conditions, whole_groups};
use crate::ReadError;
use crate::cursor::Key;
use crate::filter::Filter;
use crate::slice::Span;

/// The rows of a page.
const ROWS: usize = 500;

/// The read of the bodies of `rows` that are stored `full`, in the order of `rows`, up to `room` bytes. Those that share
/// the first 8 bytes of their ids stay together, for a position is behind such a group. `FINAL` would read every part
/// with an event of one of the authors, so the row that wins is taken here, by the version of the table
/// (docs/spec/data.md#events). The key has one condition for each kind, because the engine takes longer to plan one for
/// each body than to read them; the ids decide.
fn full(rows: &[Arrival], room: u64) -> String {
    let ids = join(rows.iter().map(|r| format!("unhex('{}')", r.idp)));
    let of_row = |r: &Arrival| format!("({}, unhex('{}'))", r.created_at, r.idp);
    let bodies = join(rows.iter().map(of_row));
    let mut kinds: BTreeMap<u16, BTreeSet<&str>> = BTreeMap::new();
    for r in rows {
        kinds.entry(r.kind).or_default().insert(&r.pk);
    }
    let of_kind = |(kind, authors): (&u16, &BTreeSet<&str>)| {
        let of = |pk: &&str| format!("startsWith(pubkey, unhex('{pk}'))");
        let authors: Vec<String> = authors.iter().map(of).collect();
        format!("(kind = {kind} AND ({}))", authors.join(" OR "))
    };
    let kinds: Vec<String> = kinds.iter().map(of_kind).collect();
    format!(
        "WITH indexOf([{ids}], substring(e.id, 1, 8)) AS place SELECT {} FROM ( \
           SELECT kind, pubkey, created_at, id, sig, tags, content, level, ins FROM bigbrotr.events \
           PREWHERE (created_at, substring(id, 1, 8)) IN ({bodies}) WHERE {} \
           ORDER BY ver DESC LIMIT 1 BY id) AS e WHERE e.level = 'full' \
         WINDOW w AS (ORDER BY place) QUALIFY sum(bytes + {ITEM_BYTES}) OVER w <= {room} OR rank() OVER w = 1 \
         ORDER BY place, id",
        Body::COLUMNS,
        kinds.join(" OR ")
    )
}

impl Reads<'_> {
    /// The events of the `epochs` of a lane after `after` that a relay serves, those created at `since` or later, each
    /// once and in the order of their arrival, and the position that the page reached: the end of the epochs when no row
    /// is left. They have at most the bytes of a page, or are one event.
    pub(crate) async fn tail(
        mut self,
        since: Option<u64>,
        epochs: &[u64],
        after: Key,
    ) -> Result<(Vec<Body>, Key), ReadError> {
        let (before, _) = self.kept_arrivals(Some(after.at)).await?;
        let (Some(from), Some(last)) = (At::after(after), epochs.last()) else {
            return Ok((Vec::new(), after));
        };
        if from.epoch > *last {
            return Ok((Vec::new(), after));
        }
        let to = At {
            epoch: *last,
            id8: u64::MAX,
        };
        let f = &Filter {
            since,
            ..Filter::default()
        };
        let mut c = Conditions::new(f, None);
        c.sql.push_str(&format!(" AND {}", one_of("epoch", epochs)));
        let sql = c.oldest(&Span { from, to }, ROWS, self.q.settings(IN_ORDER));
        let rows: Vec<Arrival> = self.fetch(&sql, f).await?;
        self.q.missed(&before).await?;
        if rows.is_empty() {
            return Ok((Vec::new(), to.end()));
        }

        // The other statements read by whole keys: only this one can take many rows.
        let groups: Vec<Group> = rows.iter().map(|r| (r.epoch, r.idp.clone())).collect();
        let room = self.room();
        let read = |n: usize| vec![full(&rows[..n], room)];
        let mut n = self.fitting(f, &groups, read).await?;
        let mut bodies: Vec<Body> = self.fetch(&full(&rows[..n], room), f).await?;
        let read = u64::try_from(bodies.len()).unwrap_or(u64::MAX);
        if let Some(last) = bodies.last().filter(|last| last.found() > read) {
            let last = prefix(last.id());
            let last = rows.iter().position(|r| r.idp == last);
            n = last.map_or(n, |last| whole_groups(&rows, last + 1));
        }
        let at = match rows[n - 1].at() {
            // the last row, and no other one waits
            _ if n == rows.len() && n < ROWS => to.end(),
            at => at.end(),
        };

        let versions = winners(bodies.iter().filter_map(|b| b.version()));
        let winners = self.winners(f, &versions).await?;
        bodies.retain(|b| b.version().is_none_or(|v| !v.is_replaced(&winners)));
        Ok((bodies, at))
    }
}
