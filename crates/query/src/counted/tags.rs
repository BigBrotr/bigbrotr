//! What the nights counted of tags: the events of each name by month and kind, and the names and the most used values of the
//! 30 days.

use clickhouse::Row;
use serde::Deserialize;

use super::Night;
use crate::ReadError;
use crate::reader::Reader;

/// A name of a tag.
#[derive(Clone, Debug, Row, Deserialize)]
pub(crate) struct OfTag {
    pub(crate) tag: String,
    pub(crate) events: u64,
    /// The kind with the most of them.
    pub(crate) first_kind: u16,
    /// Of the 30 days, about.
    pub(crate) pubkeys: u64,
    /// The names that were asked for.
    pub(crate) total: u64,
}

/// A value of a tag in the 30 days.
#[derive(Clone, Debug, Row, Deserialize)]
pub(crate) struct OfValue {
    pub(crate) tag: String,
    pub(crate) value: String,
    pub(crate) events: u64,
    pub(crate) pubkeys: u64,
}

/// What the events of a kind are like, each with how many they are.
#[derive(Clone, Debug, Default)]
pub(crate) struct Facets {
    /// By the number of bits of the bytes of their text.
    pub(crate) length: Vec<(u32, u64)>,
    /// Of kind 1: `note`, `reply`, `quote`.
    pub(crate) note: Vec<(String, u64)>,
    /// Of kind 1984: the words of the reports, of which one can have some.
    pub(crate) report: Vec<(String, u64)>,
}

/// Which names of tags a reader wants, and in which order.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(crate) struct TagsAsked {
    /// A part of the name, which then is no URL.
    pub(crate) name: Option<String>,
    pub(crate) kind: Option<u16>,
    /// The names that a NIP defines, or all others.
    pub(crate) in_a_nip: Option<bool>,
    pub(crate) in_30_days: bool,
    /// The column of the order, and the way.
    pub(crate) order: &'static str,
}

/// The nights cut the name and the value of a tag to so many characters, and the word of a report.
pub(crate) const TAG_TEXT: usize = 64;
const REPORT: usize = 32;

/// A text of a stranger in a statement.
fn quoted(text: &str) -> String {
    format!("unhex('{}')", hex::encode(text))
}

fn among<'t>(texts: impl Iterator<Item = &'t str>) -> String {
    let texts: Vec<String> = texts.map(quoted).collect();
    match texts.is_empty() {
        true => "('')".to_owned(),
        false => format!("({})", texts.join(", ")),
    }
}

impl Night {
    /// The names of tags that `asked` takes, a part of them. `known`: the names that a NIP defines.
    pub(crate) async fn tags(
        &self,
        asked: &TagsAsked,
        known: &[&str],
        (before, limit): (usize, usize),
        db: Reader<'_>,
    ) -> Result<Vec<OfTag>, ReadError> {
        let mut only = String::new();
        if let Some(name) = &asked.name {
            only += &format!(
                " AND positionCaseInsensitiveUTF8(tag, {}) > 0 AND position(tag, '://') = 0",
                quoted(name)
            );
        }
        if let Some(is_in) = asked.in_a_nip {
            let not = if is_in { "" } else { "NOT " };
            only += &format!(" AND tag {not}IN {}", among(known.iter().copied()));
        }
        let kind = asked
            .kind
            .map_or(String::new(), |kind| format!(" AND kind = {kind}"));
        let events = match asked.in_30_days {
            true => "n.events",
            false => "a.events",
        };
        let order = if asked.order.is_empty() {
            "events DESC"
        } else {
            asked.order
        };
        let sql = format!(
            "SELECT a.tag AS tag, toUInt64(greatest({events}, 0)) AS events, a.first_kind AS first_kind, \
                    toUInt64(greatest(n.pubkeys, 0)) AS pubkeys, count() OVER () AS total \
             FROM (SELECT tag, sum(e) AS events, argMax(kind, e) AS first_kind FROM (\
                     SELECT tag, kind, sum(events) AS e FROM bigbrotr.tag_month WHERE {}{only}{kind} GROUP BY tag, kind HAVING e > 0) \
                   GROUP BY tag) AS a \
             LEFT JOIN (SELECT tag, sum(events) AS events, sum(pubkeys) AS pubkeys FROM bigbrotr.tag_30_days WHERE {}{only} \
                        GROUP BY tag) AS n ON n.tag = a.tag \
             WHERE {events} > 0 ORDER BY {order}, tag LIMIT {limit} OFFSET {before}",
            self.all(),
            self.of_30_days()
        );
        db.rows("names of tags", &sql).await
    }

    /// The events of each of `tags` by month.
    pub(crate) async fn tags_by_month(
        &self,
        tags: impl Iterator<Item = &str>,
        db: Reader<'_>,
    ) -> Result<Vec<(String, u32, u64)>, ReadError> {
        let sql = format!(
            "SELECT tag, month, toUInt64(sum(events)) FROM bigbrotr.tag_month WHERE {} AND tag IN {} \
             GROUP BY tag, month HAVING sum(events) > 0",
            self.all(),
            among(tags)
        );
        db.rows("tags by month", &sql).await
    }

    /// The names of tags that events of `kind` have most, with their events, and how many names there are.
    pub(crate) async fn tags_of_kind(
        &self,
        kind: u16,
        limit: usize,
        db: Reader<'_>,
    ) -> Result<(Vec<(String, u64)>, u64), ReadError> {
        let sql = format!(
            "SELECT tag, toUInt64(sum(events)) AS n, count() OVER () FROM bigbrotr.tag_month WHERE {} AND kind = {kind} \
             GROUP BY tag HAVING sum(events) > 0 ORDER BY n DESC, tag LIMIT {limit}",
            self.all()
        );
        let rows: Vec<(String, u64, u64)> = db.rows("tags of a kind", &sql).await?;
        let total = rows.first().map_or(0, |(.., total)| *total);
        Ok((
            rows.iter()
                .map(|(tag, n, _)| (db.query.shown_cut(tag, TAG_TEXT), *n))
                .collect(),
            total,
        ))
    }

    pub(crate) async fn facets(&self, kind: u16, db: Reader<'_>) -> Result<Facets, ReadError> {
        let sql = format!(
            "SELECT toString(facet), value, toUInt64(sum(events)) AS n FROM bigbrotr.facet_month WHERE {} AND kind = {kind} \
             GROUP BY facet, value HAVING sum(events) > 0 ORDER BY facet, n DESC, value",
            self.all()
        );
        let rows: Vec<(String, String, u64)> = db.rows("what the events are like", &sql).await?;
        let mut facets = Facets::default();
        for (facet, value, n) in rows {
            match facet.as_str() {
                "length" => facets
                    .length
                    .extend(value.parse().ok().map(|bits| (bits, n))),
                "note" => facets.note.push((value, n)),
                _ => facets.report.push((db.query.shown_cut(&value, REPORT), n)),
            }
        }
        Ok(facets)
    }

    /// The events with `tag` by month and kind, and the tags in them.
    pub(crate) async fn of_tag(
        &self,
        tag: &str,
        db: Reader<'_>,
    ) -> Result<Vec<(u32, u16, u64, u64)>, ReadError> {
        let sql = format!(
            "SELECT month, kind, toUInt64(sum(events)), toUInt64(greatest(sum(tags), 0)) FROM bigbrotr.tag_month \
             WHERE {} AND tag = {} GROUP BY month, kind HAVING sum(events) > 0",
            self.all(),
            quoted(tag)
        );
        db.rows("events with a tag", &sql).await
    }

    /// Of the 30 days, the events with each of `tags`, their pubkeys and their different values, about.
    pub(crate) async fn tags_30_days(
        &self,
        tags: impl Iterator<Item = &str>,
        db: Reader<'_>,
    ) -> Result<Vec<(String, u64, u64, u64)>, ReadError> {
        let n = |of: &str| format!("toUInt64(greatest(sum({of}), 0))");
        let sql = format!(
            "SELECT tag, {}, {}, {} FROM bigbrotr.tag_30_days WHERE {} AND tag IN {} GROUP BY tag",
            n("events"),
            n("pubkeys"),
            n("tag_values"),
            self.of_30_days(),
            among(tags)
        );
        db.rows("tags of 30 days", &sql).await
    }

    /// The values of `tag` in the 30 days with `text` in them and no URL, which a part of a secret path would find; the first `limit`, and how many there are of those that are kept.
    pub(crate) async fn values_with(
        &self,
        tag: &str,
        text: &str,
        limit: usize,
        db: Reader<'_>,
    ) -> Result<(Vec<(String, u64)>, u64), ReadError> {
        let sql = format!(
            "SELECT value, toUInt64(sum(pubkeys)) AS n, count() OVER () FROM bigbrotr.tag_value_30_days \
             WHERE {} AND tag = {} AND positionCaseInsensitiveUTF8(value, {}) > 0 \
               AND position(value, '://') = 0 GROUP BY value HAVING sum(pubkeys) > 0 \
             ORDER BY n DESC, value LIMIT {limit}",
            self.of_30_days(),
            quoted(tag),
            quoted(text)
        );
        let rows: Vec<(String, u64, u64)> = db.rows("values with a text", &sql).await?;
        let total = rows.first().map_or(0, |(.., total)| *total);
        let rows = rows.into_iter().map(|(value, n, _)| (value, n)).collect();
        Ok((rows, total))
    }

    /// The values of each of `tags` that most pubkeys used in the 30 days, the first `limit` of each. The empty name has the
    /// hosts of files.
    pub(crate) async fn values(
        &self,
        tags: impl Iterator<Item = &str>,
        limit: usize,
        db: Reader<'_>,
    ) -> Result<Vec<OfValue>, ReadError> {
        let sql = format!(
            "SELECT tag, value, toUInt64(greatest(sum(v.events), 0)) AS events, toUInt64(greatest(sum(v.pubkeys), 0)) AS pubkeys \
             FROM bigbrotr.tag_value_30_days AS v WHERE {} AND tag IN {} GROUP BY tag, value HAVING pubkeys > 0 \
             ORDER BY tag, pubkeys DESC, events DESC, value LIMIT {limit} BY tag",
            self.of_30_days(),
            among(tags)
        );
        let mut values: Vec<OfValue> = db.rows("values of tags", &sql).await?;
        for one in &mut values {
            one.value = db.query.shown_cut(&one.value, TAG_TEXT);
        }
        Ok(values)
    }
}
