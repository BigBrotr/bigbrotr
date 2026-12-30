//! The signed events that the rows of a list name (docs/spec/api.md#extras), for a list whose rows are counted: the texts of
//! its first rows come first.

use std::collections::HashMap;
use std::time::Instant;

use bigbrotr_core::EventId;
use bigbrotr_core::doc::{EventItem, Missing, MissingWord};

use crate::doors::Rest;
use crate::filter::Filter;
use crate::plan::Plan;
use crate::walk::{self, FIRST, Loc, PAGE_BYTES, next_step};
use crate::{Query, ReadError};

/// The event of a row.
#[derive(Debug)]
pub(crate) struct Named {
    pub(crate) id: EventId,
    /// Where its body lies, as the row says it; none: `id_index` is asked.
    pub(crate) places: Vec<Loc>,
}

/// The events of the first rows.
#[derive(Debug, Default)]
pub(crate) struct Texts {
    /// The stored ones, by id.
    pub(crate) of: HashMap<String, EventItem>,
    /// What is not known of their marks.
    pub(crate) missing: Missing,
    /// The rows that were looked up: an event of these that is not in `of` is not stored.
    pub(crate) rows: usize,
    /// Why the rows after them were not. None: the page has no room for one more.
    pub(crate) word: Option<MissingWord>,
    /// The bytes of the events, as JSON.
    bytes: u64,
}

impl Query {
    /// The events that the rows `named` of a list name, as an extra of its answer.
    pub(crate) async fn texts(&self, named: &[Named], rest: Rest) -> Result<Texts, ReadError> {
        let mut texts = Texts::default();
        let read = rest.extra(async |rest| self.add_texts(named, rest, &mut texts).await);
        texts.word = read.await?.err();
        Ok(texts)
    }

    async fn add_texts(
        &self,
        named: &[Named],
        rest: Rest,
        texts: &mut Texts,
    ) -> Result<(), ReadError> {
        let (mut step, mut most) = (FIRST, named.len());
        while let Some(rows) = named.get(texts.rows..).filter(|rows| !rows.is_empty()) {
            let rows = &rows[..rows.len().min(step).min(most)];
            let filter = Filter {
                limit: u16::try_from(rows.len()).unwrap_or(u16::MAX),
                ids: rows.iter().map(|row| row.id).collect(),
                ..Filter::default()
            };
            let places = rows.iter().flat_map(|row| row.places.iter().cloned());
            let begun = Instant::now();
            let page = walk::Reads::new(self, Plan::IdIndex, rest.left(), None)
                .placed(places.collect())
                .by_created_at(&filter, None, None);
            let page = Box::pin(page).await?;
            let bytes = page.items.iter().map(json_bytes).sum::<u64>();
            // one event always has room
            let is_over = page.next.is_some() || texts.rows > 0 && texts.bytes + bytes > PAGE_BYTES;
            if is_over && rows.len() > 1 {
                most = rows.len() / 2;
                continue;
            }
            if is_over {
                break;
            }
            texts.bytes += bytes;
            texts.rows += rows.len();
            if let Some(marked) = page.marked {
                for word in self.unknown_of(&page.items, marked).0 {
                    if !texts.missing.0.contains(&word) {
                        texts.missing.0.push(word);
                    }
                }
            }
            let items = page.items.into_iter();
            texts
                .of
                .extend(items.map(|item| (item.event.id.clone(), item)));
            step = next_step(rows.len(), begun.elapsed(), rest.left().max_time);
        }
        Ok(())
    }
}

fn json_bytes(item: &EventItem) -> u64 {
    let json = serde_json::to_vec(item).map_or(0, |json| json.len());
    u64::try_from(json).unwrap_or(u64::MAX)
}
