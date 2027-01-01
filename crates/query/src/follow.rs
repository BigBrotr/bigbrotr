//! What came since: the events in the order in which this installation got them, by the numbers of their batches. An event
//! can come again after a stop of collect, which had it written twice.

use std::collections::{BTreeSet, HashMap};
use std::fmt;
use std::str::FromStr;

use bigbrotr_core::filter::Filter;

use clickhouse::Row;
use serde::Deserialize;

use crate::lists::Key;
use crate::reader::Reader;
use crate::stored::{Conditions, Kept, Stored, among};
use crate::{ReadError, TooBroad};

/// A place in what came: behind this event of this batch.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub struct Came {
    /// Its number, the millisecond of its end.
    pub batch: u64,
    pub id8: [u8; 8],
}

impl Came {
    /// Behind every event of `batch`.
    pub fn whole(batch: u64) -> Came {
        Came {
            batch,
            id8: [0xff; 8],
        }
    }

    /// The last batch of which nothing is left behind this place.
    pub(crate) fn whole_to(self) -> u64 {
        let is_end = self.id8 == [0xff; 8];
        self.batch.saturating_sub(u64::from(!is_end))
    }
}

impl fmt::Display for Came {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}-{}", self.batch, hex::encode(self.id8))
    }
}

impl FromStr for Came {
    type Err = ();

    fn from_str(text: &str) -> Result<Came, ()> {
        let (batch, id8) = text.split_once('-').ok_or(())?;
        let id8 = hex::decode(id8).ok().and_then(|id| id.try_into().ok());
        Ok(Came {
            batch: batch.parse().map_err(|_| ())?,
            id8: id8.ok_or(())?,
        })
    }
}

/// A row of `by_arrival`.
#[derive(Row, Deserialize)]
struct Arrival {
    epoch: u64,
    id8: [u8; 8],
    created_at: u64,
    kind: u16,
    pk4: [u8; 4],
}

impl Arrival {
    fn key(&self) -> Key {
        let [a, b, c, d, ..] = self.id8;
        Key {
            created_at: self.created_at,
            kind: self.kind,
            pk4: self.pk4,
            id4: [a, b, c, d],
        }
    }

    fn place(&self) -> Came {
        Came {
            batch: self.epoch,
            id8: self.id8,
        }
    }
}

/// The batches that a reader may see.
pub(crate) enum Batches {
    /// Up to this one: each has ended.
    UpTo(u64),
    /// These alone.
    These(Vec<u64>),
}

/// Some of what came, in its order, each with its batch, and the place behind it. `is_end`: there is no more now.
pub(crate) struct Page {
    pub(crate) events: Vec<(u64, Stored)>,
    pub(crate) at: Came,
    pub(crate) is_end: bool,
}

impl Reader<'_> {
    /// The events of `f` that came behind `after`, from at most `limit` places and with about `bytes` of text, or one; words
    /// are not asked here.
    pub(crate) async fn came(
        self,
        f: &Filter,
        kept: Kept,
        after: Came,
        batches: &Batches,
        limit: usize,
        bytes: u64,
    ) -> Result<Page, ReadError> {
        let (among_batches, end) = match batches {
            Batches::UpTo(end) => (format!("epoch BETWEEN {} AND {end}", after.batch), *end),
            Batches::These(these) => (
                format!("epoch IN ({})", among(these.iter())),
                these.iter().copied().max().unwrap_or(after.batch),
            ),
        };
        let at_end = Came::whole(end).max(after);
        if matches!(batches, Batches::These(these) if these.is_empty()) || at_end == after {
            return Ok(Page {
                events: Vec::new(),
                at: after,
                is_end: true,
            });
        }
        let mut of = vec![among_batches];
        if !f.kinds.is_empty() {
            of.push(format!("kind IN ({})", among(f.kinds.iter())));
        }
        if !f.authors.is_empty() {
            let starts = f
                .authors
                .iter()
                .map(|key| format!("unhex('{}')", hex::encode(&key.0[..4])));
            of.push(format!(
                "pk4 IN ({})",
                among(starts.collect::<BTreeSet<_>>().iter())
            ));
        }
        if !f.ids.is_empty() {
            let starts = f
                .ids
                .iter()
                .map(|id| format!("unhex('{}')", hex::encode(&id.0[..8])));
            of.push(format!("id8 IN ({})", among(starts)));
        }
        of.extend(f.since.map(|since| format!("created_at >= {since}")));
        of.extend(f.until.map(|until| format!("created_at <= {until}")));
        let sql = format!(
            "SELECT DISTINCT epoch, id8, created_at, kind, pk4 FROM bigbrotr.by_arrival \
             WHERE {} AND (epoch, id8) > ({}, unhex('{}')) ORDER BY epoch, id8 LIMIT {limit}",
            of.join(" AND "),
            after.batch,
            hex::encode(after.id8)
        );
        let rows: Vec<Arrival> = self.rows("what came", &sql).await?;
        let keys: Vec<Key> = rows.iter().map(Arrival::key).collect();
        let there = match self.relay_of(f).await? {
            Some(relay) => Some(self.found_there(&relay, &keys).await?),
            None => None,
        };
        let of = Conditions::new(f, kept, None);
        // a page whose texts are too many for it, or for the engine, gives its first half
        let mut n = rows.len();
        let read = loop {
            let mut keys = keys[..n].to_vec();
            if let Some(there) = &there {
                there.keys(&mut keys);
            }
            match self.events::<Stored>(&keys, &of, bytes).await {
                Err(ReadError::QueryTooBroad { cause, .. }) if n > 1 && cause != TooBroad::Time => {
                }
                Ok(read) if read.is_cut && n > 1 => {}
                read => break read?,
            }
            n /= 2;
        };
        let mut by_start: HashMap<&[u8], Vec<&Stored>> = HashMap::new();
        let is_there = |event: &&Stored| there.as_ref().is_none_or(|there| there.has(*event));
        for event in read.events.iter().filter(is_there) {
            by_start.entry(&event.id.0[..8]).or_default().push(event);
        }
        let events = rows[..n].iter().flat_map(|row| {
            let here = by_start.get(row.id8.as_slice()).into_iter().flatten();
            here.map(|event| (row.epoch, (*event).clone()))
        });
        let is_end = n == rows.len() && n < limit;
        let last = rows[..n].last().filter(|_| !is_end);
        Ok(Page {
            events: events.collect(),
            at: last.map_or(at_end, Arrival::place),
            is_end,
        })
    }
}
