//! How a pass of discovery cuts what it reads (docs/spec/census.md#read-cut): each read takes the events between two
//! places in the order of `events`, so its size follows from its own rows, whatever one kind, one author or one second
//! holds, and each row is read about once. The places come from a random sample of the rows. The engine draws it, so
//! nobody can write ids that it misses.

use serde::{Deserialize, Serialize};

use super::{Arrived, Events};
use crate::{Error, Store, ch_error};

/// The sampled rows of one read, about. With 128 of them one read in 10^10 has 1.7 times its size (a Poisson count); a
/// read that does not fit, whatever its size, is cut again (`Store::cut_again`).
const SAMPLED: u64 = 128;
/// The sample of what arrived counts the ids of a kind up to so many (start value): an hour of a list has fewer, and
/// its read then counts none. What is more is counted by each read for its own part, so no statement holds every id.
const COUNTED: u64 = 10_000;

/// A place in the order of `events` (docs/spec/data.md#events): the key of an event that is there or is not. A row of
/// `by_arrival` gives one too, with zeros after the bytes that it holds of the author and of the id.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Place {
    pub kind: u16,
    #[serde(with = "hex32")]
    pub author: [u8; 32],
    pub created_at: u64,
    #[serde(with = "hex32")]
    pub id: [u8; 32],
}

/// 32 bytes as hex text: a checkpoint is JSON that a person can read.
mod hex32 {
    use serde::{Deserialize, Deserializer, Serializer, de::Error};

    pub(super) fn serialize<S: Serializer>(bytes: &[u8; 32], to: S) -> Result<S::Ok, S::Error> {
        to.serialize_str(&hex::encode(bytes))
    }

    pub(super) fn deserialize<'de, D: Deserializer<'de>>(from: D) -> Result<[u8; 32], D::Error> {
        let mut bytes = [0; 32];
        hex::decode_to_slice(String::deserialize(from)?, &mut bytes).map_err(D::Error::custom)?;
        Ok(bytes)
    }
}

/// The columns of a table with the author and the id, and how many of their bytes it holds.
#[derive(Clone, Copy)]
struct Columns {
    author: (&'static str, usize),
    id: (&'static str, usize),
}

const EVENTS: Columns = Columns {
    author: ("pubkey", 32),
    id: ("id", 32),
};
const BY_ARRIVAL: Columns = Columns {
    author: ("pk4", 4),
    id: ("id8", 8),
};

/// One read of `Store::mentions`: the events of a source in an `Arrived`, between two places in the order of `events`.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Cut {
    pub source: Events,
    pub arrived: Arrived,
    /// After this place; `None`: from the first event of the source.
    pub after: Option<Place>,
    /// Up to this place, with it; `None`: to the last event of the source.
    pub to: Option<Place>,
    /// With `epochs`, how many events arrived in it; `None`: its read counts them.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub events: Option<u64>,
}

impl Cut {
    /// Every event of `source` in `arrived`.
    pub fn all(source: Events, arrived: Arrived) -> Cut {
        Cut {
            source,
            arrived,
            after: None,
            to: None,
            events: None,
        }
    }

    /// Every event of the cut, whatever `by_arrival` holds by now, by whole insert days: also one that arrived with an
    /// older day (`Store::mentions`). With `epochs` it is more: the authors whose first bytes the cut ends with, whole,
    /// and what the other authors of it sent before.
    pub fn of_every_day(mut self) -> Cut {
        if self.arrived.epochs.take().is_some() {
            self.arrived.days.0 = 0;
            self.events = None;
            if let Some(to) = &mut self.to {
                to.author[BY_ARRIVAL.author.1..].fill(0xff);
                to.id[BY_ARRIVAL.id.1..].fill(0xff);
            }
        }
        self
    }

    /// The condition on the key in a table with these columns, after another one. It compares column by column, so the
    /// index of `events` skips what is outside; a comparison of tuples does not.
    fn between(&self, of: Columns) -> String {
        let bound = |place: Place, past: char, last: &str| {
            let ((author, author_bytes), (id, id_bytes)) = (of.author, of.id);
            let (kind, at) = (place.kind, place.created_at);
            let author_is = hex::encode(&place.author[..author_bytes]);
            let id_is = hex::encode(&place.id[..id_bytes]);
            format!(
                " AND (kind {past} {kind} OR kind = {kind} AND ({author} {past} unhex('{author_is}') \
                   OR {author} = unhex('{author_is}') AND (created_at {past} {at} \
                     OR created_at = {at} AND {id} {last} unhex('{id_is}'))))"
            )
        };
        let after = self.after.map(|place| bound(place, '>', ">"));
        let to = self.to.map(|place| bound(place, '<', "<="));
        after.into_iter().chain(to).collect()
    }

    /// The rows of `events` that hold the events of the cut, after a condition on the source. With `epochs` they hold a
    /// few others too: `by_arrival` has the first bytes of an author, and the index needs no more.
    pub(super) fn in_events(&self) -> String {
        if self.arrived.epochs.is_none() {
            return self.between(EVENTS);
        }
        let start = |place: Place| hex::encode(&place.author[..BY_ARRIVAL.author.1]);
        let after = self.after.map(|place| {
            let (kind, author) = (place.kind, start(place));
            format!(" AND (kind > {kind} OR kind = {kind} AND pubkey >= unhex('{author}'))")
        });
        let to = self.to.map(|place| {
            let (kind, author) = (place.kind, start(place));
            format!(" AND (kind < {kind} OR kind = {kind} AND pubkey <= unhex('{author:f<64}'))")
        });
        after.into_iter().chain(to).collect()
    }

    /// The rows of `by_arrival` of the cut, with a number over the first one of `epochs`, up to the second.
    pub(super) fn in_arrivals(&self, (after, to): (u64, u64)) -> String {
        let kinds = self.source.kinds();
        let between = self.between(BY_ARRIVAL);
        format!("epoch > {after} AND epoch <= {to} AND {kinds}{between}")
    }
}

/// The sampled rows of one kind, in the order of the key: author, time and id.
#[derive(clickhouse::Row, Deserialize)]
struct Sampled {
    kind: u16,
    /// Of what arrived, the ids up to one more than `COUNTED`.
    events: u64,
    places: Vec<([u8; 32], u64, [u8; 32])>,
}

impl Sampled {
    fn places(&self) -> impl Iterator<Item = Place> {
        let kind = self.kind;
        self.places
            .iter()
            .map(move |&(author, created_at, id)| Place {
                kind,
                author,
                created_at,
                id,
            })
    }
}

/// `cut` in reads of `each` places of its sample, in order. The rows after the last place go with the last read.
fn split(cut: &Cut, places: impl Iterator<Item = Place>, each: u64) -> Vec<Cut> {
    let (mut places, mut cuts, mut n) = (places.peekable(), Vec::new(), 0);
    let mut rest = Cut {
        events: None,
        ..*cut
    };
    while let Some(place) = places.next() {
        n += 1;
        // The copies of one event that are not merged yet stand at one place.
        if n >= each && places.peek().is_some_and(|next| *next != place) {
            cuts.push(Cut {
                to: Some(place),
                ..rest
            });
            rest.after = Some(place);
            n = 0;
        }
    }
    cuts.push(rest);
    cuts
}

/// For reads of about `most` events: one row of how many is in the sample, and how many sampled rows a read has.
fn sampling(most: u64) -> (u64, u64) {
    let share = (most / SAMPLED).max(1);
    (share, (most / share).max(1))
}

impl Store {
    /// The reads that take what `arrived` for `sources`, of about `most` events each: none for a source that got
    /// nothing. One read of `by_arrival` samples what arrived for all of them; of whole days each source has a sample
    /// of its own, and one read at least.
    pub async fn arrived_of(
        &self,
        sources: &[Events],
        arrived: Arrived,
        most: u64,
    ) -> Result<Vec<Cut>, Error> {
        let all = sources.iter().map(|&source| Cut::all(source, arrived));
        self.in_parts(&all.collect::<Vec<_>>(), most).await
    }

    /// `cuts`, each of another source of one `Arrived`, in reads of about `most` events.
    pub async fn in_parts(&self, cuts: &[Cut], most: u64) -> Result<Vec<Cut>, Error> {
        let (share, each) = sampling(most);
        let mut parts = Vec::new();
        let Some(epochs) = cuts.first().and_then(|cut| cut.arrived.epochs) else {
            for cut in cuts {
                let ((from, to), of) = (cut.arrived.days, cut.source);
                // The engine reads the key of the sampled rows alone.
                let sampled = self
                    .sampled(&format!(
                        "SELECT kind, toUInt64(0) AS events, arraySort(groupArray((pubkey, created_at, id))) AS places \
                         FROM events PREWHERE insert_day BETWEEN {from} AND {to} AND {} AND rand() % {share} = 0 WHERE {}{} \
                         GROUP BY kind ORDER BY kind",
                        of.levels(),
                        of.kinds(),
                        cut.in_events()
                    ))
                    .await?;
                let places = sampled.iter().flat_map(Sampled::places);
                parts.append(&mut split(cut, places, each));
            }
            return Ok(parts);
        };
        let counted = COUNTED.min(most);
        let rows: Vec<String> = cuts
            .iter()
            .map(|cut| format!("({})", cut.in_arrivals(epochs)))
            .collect();
        let sampled = self
            .sampled(&format!(
                "SELECT kind, length(groupUniqArray({})(reinterpretAsUInt64(id8))) AS events, \
                   arraySort(groupArrayIf((toFixedString(pk4, 32), created_at, toFixedString(id8, 32)), \
                     rand() % {share} = 0)) AS places \
                 FROM by_arrival WHERE {} GROUP BY kind ORDER BY kind",
                counted + 1,
                rows.join(" OR ")
            ))
            .await?;
        for cut in cuts {
            let mine: Vec<&Sampled> = sampled.iter().filter(|s| cut.source.has(s.kind)).collect();
            let events = mine.iter().map(|s| s.events).sum();
            if (1..=counted).contains(&events) {
                parts.push(Cut {
                    events: Some(events),
                    ..*cut
                });
            } else if !mine.is_empty() {
                let places = mine.into_iter().flat_map(Sampled::places);
                parts.append(&mut split(cut, places, each));
            }
        }
        Ok(parts)
    }

    async fn sampled(&self, sql: &str) -> Result<Vec<Sampled>, Error> {
        let query = self.pass_query(sql).await?;
        let at = "sample the events of a discovery pass";
        query.fetch_all().await.map_err(ch_error(at))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    // Property (`store::cuts_follow_the_key`): the reads of a cut follow each other from its start to its end, whatever
    // the sample holds: many events of one author and one second stand in several reads, copies of one event in one,
    // and the rows after the last place of the sample in the last read, so none is empty. Source of truth: the places
    // written here.
    #[test]
    fn cuts_follow_the_key() {
        let place = |kind, author, created_at, id| Place {
            kind,
            author: [author; 32],
            created_at,
            id: [id; 32],
        };
        let arrived = Arrived {
            days: (7, 7),
            epochs: None,
        };
        let day = Cut::all(Events::Links, arrived);
        let ends = |cut: &Cut, places: &[Place], each| {
            let cuts = split(cut, places.iter().copied(), each);
            assert_eq!(cuts[0].after, cut.after);
            assert_eq!(cuts[cuts.len() - 1].to, cut.to);
            for pair in cuts.windows(2) {
                assert!(pair[0].to.is_some() && pair[0].to == pair[1].after);
            }
            cuts.iter().map(|cut| cut.to).collect::<Vec<_>>()
        };
        let one_second: Vec<Place> = (0..5).map(|id| place(1, 0xff, 9, id)).collect();
        assert_eq!(ends(&day, &[], 1), [None]);
        assert_eq!(ends(&day, &one_second[..1], 1), [None]);
        let want = [Some(one_second[1]), Some(one_second[3]), None];
        assert_eq!(ends(&day, &one_second, 2), want);
        assert_eq!(ends(&day, &one_second[..4], 2), [want[0], None]);
        let copies = [1, 2, 2, 2, 3].map(|id| place(1, 0, 9, id));
        assert_eq!(ends(&day, &copies, 2), [Some(copies[1]), None]);
        let part = Cut {
            after: want[0],
            to: want[1],
            ..day
        };
        assert_eq!(
            ends(&part, &one_second[2..4], 1),
            [Some(one_second[2]), want[1]]
        );
        assert_eq!(
            [1, 200, 250_000].map(sampling),
            [(1, 1), (1, 200), (1_953, 128)]
        );
    }
}
