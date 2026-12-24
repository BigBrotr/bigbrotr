//! The four marks of an event of a page (docs/spec/data.md#current-state): `expired` from its own tags, the others
//! from the keys of `deletion` and `current`, which the statistics job writes for each closed insert day. They are read
//! for the items of the page only, after their bodies: the keys are in the body. So a walk keeps a part of its budget
//! for them (`Reads::kept`).

use std::cmp::Reverse;
use std::collections::HashMap;

use bigbrotr_core::Kind;
use bigbrotr_core::doc::Marks;
use bigbrotr_core::policy::KindClass;

use super::{Beside, Body, FINAL, Group, Reads, TERMS, join, now, seen};
use crate::ReadError;
use crate::filter::Filter;
use crate::presence::{DELETION, Periods, VANISH};

/// The parts of the rows and of the time of a page that its other reads leave for the marks.
const KEPT: u64 = 16;
const KEPT_TIME: u32 = 8;
/// A `d` over this many bytes goes into a statement as its first bytes and its hash: it can be longer than a statement.
const WHOLE_D: usize = 128;
/// The most bytes of keys in one statement, under the 256 KiB of `max_query_size`.
const KEYS: usize = 200_000;

/// The time of the newest request, by the kind and the hash of its target.
type Requests = HashMap<(String, String), u64>;
/// The `created_at` and id of the winner, by kind, pubkey and the hash of `d`.
type Winners = HashMap<(u16, String, String), (u64, String)>;

/// What is known of the requests of the authors about the items of a page.
#[derive(Clone, Copy)]
pub(crate) struct Asked {
    /// The last closed insert day of `deletion`: a request that arrived after it marks no item. 0 before the first one.
    pub(crate) to: u16,
    /// Whether the table can have every kind 5 up to that day, and every kind 62.
    pub(crate) has: [bool; 2],
}

/// A key of a table: a tuple of the values of its first columns, or a condition of its own.
#[derive(PartialEq, Eq, PartialOrd, Ord)]
enum Term {
    Tuple(String),
    Condition(String),
}

/// What the marks of one body read.
struct Of<'b> {
    body: &'b Body,
    /// The coordinate of a replaceable or addressable body: its `d`, `''` for a replaceable one.
    d: Option<&'b str>,
}

fn of(body: &Body) -> Of<'_> {
    let d = match Kind(body.kind).class() {
        Some(KindClass::Replaceable) => Some(""),
        Some(KindClass::Addressable) => Some(body.first_tag("d").unwrap_or_default()),
        _ => None,
    };
    Of { body, d }
}

impl Of<'_> {
    /// The coordinate as an `a` tag writes it, from its `d`.
    fn address(&self, d: &str) -> String {
        format!("{}:{}:{d}", self.body.kind, self.body.pubkey)
    }

    /// The keys of `deletion`: the id, the coordinate and the author. A request to delete a request has no effect.
    fn requests(&self) -> Vec<Term> {
        let (id, pubkey) = (&self.body.id, &self.body.pubkey);
        let bytes = |tk: &str, hex: &str| {
            Term::Tuple(format!("('{tk}', unhex('{hex}'), unhex('{pubkey}'))"))
        };
        let mut terms = vec![bytes("v", pubkey)];
        if self.body.kind != DELETION {
            terms.push(bytes("e", id));
        }
        match self.d {
            Some(d) if d.len() <= WHOLE_D => {
                terms.push(bytes("a", &hex::encode(self.address(d))));
            }
            Some(d) => {
                let is_target = long("target", &self.address(d), self.address("").len());
                terms.push(Term::Condition(format!(
                    "(tk = 'a' AND {is_target} AND author = unhex('{pubkey}'))"
                )));
            }
            None => {}
        }
        terms
    }

    /// The key of `current`.
    fn winner(&self) -> Option<Term> {
        let (kind, pubkey, d) = (self.body.kind, &self.body.pubkey, self.d?);
        Some(if d.len() <= WHOLE_D {
            Term::Tuple(format!(
                "({kind}, unhex('{pubkey}'), unhex('{}'))",
                hex::encode(d)
            ))
        } else {
            Term::Condition(format!(
                "(kind = {kind} AND pubkey = unhex('{pubkey}') AND {})",
                long("d", d, 0)
            ))
        })
    }

    /// `requests`: `None` while the statistics job has closed no day of `deletion`, so nothing is known of them.
    fn marks(&self, now: u64, requests: Option<&Requests>, winners: &Winners) -> Marks {
        let b = self.body;
        let bytes = |text: &str| hex::decode(text).unwrap_or_default();
        let is_after = |at: Option<u64>| at.is_some_and(|at| at >= b.created_at);
        let winner = self
            .d
            .and_then(|d| winners.get(&(b.kind, b.pubkey.clone(), hash(d.as_bytes()))));
        let is_deleted = |requests: &Requests| {
            at(requests, "e", &bytes(&b.id)).is_some()
                || self
                    .d
                    .is_some_and(|d| is_after(at(requests, "a", self.address(d).as_bytes())))
        };
        Marks {
            deletion_requested: requests.map(is_deleted),
            expired: Some(b.expiration().is_some_and(|at| at <= now)),
            vanish_requested: requests.map(|r| is_after(at(r, "v", &bytes(&b.pubkey)))),
            replaced: winner
                .is_some_and(|(at, id)| (*at, Reverse(id)) > (b.created_at, Reverse(&b.id))),
        }
    }
}

impl Body {
    /// The value of the first tag of this name, `''` for a tag with none.
    fn first_tag(&self, name: &str) -> Option<&str> {
        let tag = self
            .tags
            .iter()
            .find(|t| t.first().is_some_and(|n| n == name))?;
        Some(tag.get(1).map_or("", String::as_str))
    }

    /// Its NIP-40 time: a text that is no number, 0 and a number over 64 bits are none that can pass.
    fn expiration(&self) -> Option<u64> {
        let at = self.first_tag("expiration")?;
        // `parse` takes a sign too
        let is_number = at.bytes().all(|b| b.is_ascii_digit());
        at.parse().ok().filter(|at| is_number && *at > 0)
    }
}

/// The time of the newest request of this kind and target.
fn at(requests: &Requests, tk: &str, target: &[u8]) -> Option<u64> {
    requests.get(&(tk.to_owned(), hash(target))).copied()
}

/// The condition for a long text in a column of a key: its start, which the key reads, and its hash. `head` is the
/// length of what comes before the `d` in it.
fn long(column: &str, text: &str, head: usize) -> String {
    let start = &text.as_bytes()[..head + WHOLE_D];
    format!(
        "startsWith({column}, unhex('{}')) AND BLAKE3({column}) = unhex('{}')",
        hex::encode(start),
        hash(text.as_bytes())
    )
}

fn hash(bytes: &[u8]) -> String {
    blake3::hash(bytes).to_hex().to_string()
}

/// The conditions that select `terms`, keys of `columns`: a statement for each `KEYS` bytes of them.
fn conditions(columns: &str, mut terms: Vec<Term>) -> Vec<String> {
    terms.sort();
    terms.dedup();
    let mut chunks: Vec<(usize, Vec<String>, Vec<String>)> = Vec::new();
    for term in terms {
        let len = match &term {
            Term::Tuple(t) | Term::Condition(t) => t.len(),
        };
        if chunks.last().is_none_or(|(bytes, ..)| bytes + len > KEYS) {
            chunks.push((0, Vec::new(), Vec::new()));
        }
        if let Some((bytes, tuples, conditions)) = chunks.last_mut() {
            *bytes += len;
            match term {
                Term::Tuple(t) => tuples.push(t),
                Term::Condition(t) => conditions.push(t),
            }
        }
    }
    chunks
        .into_iter()
        .map(|(_, tuples, mut any)| {
            if !tuples.is_empty() {
                any.push(format!("({columns}) IN ({})", join(tuples)));
            }
            format!("({})", any.join(" OR "))
        })
        .collect()
}

/// The reads of the marks of `rows`: those of `deletion`, each with a row `day` that has the last closed insert day of
/// the table and the rows of `Periods`, then those of `current`.
fn reads(rows: &[&Body]) -> (Vec<String>, Vec<String>) {
    let requests = rows.iter().flat_map(|b| of(b).requests()).collect();
    let winners = rows.iter().filter_map(|b| of(b).winner()).collect();
    let periods = Periods::sql();
    let requests = conditions("tk, target, author", requests)
        .into_iter()
        .map(|c| {
            format!(
                "SELECT toString(tk), lower(hex(BLAKE3(target))), max(del_ca) \
                 FROM bigbrotr.deletion WHERE {c} AND scope = '' GROUP BY tk, target \
                 UNION ALL SELECT 'day', '', toUInt64(max(done_ins)) \
                 FROM bigbrotr.derived_state FINAL WHERE tbl = 'deletion' \
                 UNION ALL {periods}"
            )
        });
    let winners = conditions("kind, pubkey, d", winners).into_iter().map(|c| {
        format!(
            "SELECT kind, lower(hex(pubkey)), lower(hex(BLAKE3(d))), max(w).1, lower(hex(bitNot(max(w).2))) \
             FROM bigbrotr.current WHERE {c} GROUP BY kind, pubkey, d"
        )
    });
    (requests.collect(), winners.collect())
}

impl Reads<'_> {
    /// From here on the reads leave the part of what the items have beside their bodies.
    pub(super) fn keep_for_items(&mut self) {
        self.kept = (
            self.budget.max_rows_to_read / KEPT,
            self.budget.max_time / KEPT_TIME,
        );
    }

    /// The marks of `rows`, items of a page in its order, and with `with=relays` their sightings. Where these reads do
    /// not fit what is left of the budget, those of the first half of the rows, down to one; then `422`. With no room for
    /// the sightings of the first row beside those of the page there is none.
    pub(crate) async fn beside(
        &mut self,
        f: &Filter,
        rows: &[&Body],
    ) -> Result<Vec<Beside>, ReadError> {
        if rows.is_empty() {
            return Ok(Vec::new());
        }
        // the rows and the time that the other reads left are for the estimates and for the reads
        let kept = std::mem::take(&mut self.kept);
        let beside = self.beside_of(f, rows).await;
        self.kept = kept;
        beside
    }

    async fn beside_of(&mut self, f: &Filter, rows: &[&Body]) -> Result<Vec<Beside>, ReadError> {
        let settings = self.q.settings(FINAL);
        let most = seen::PAGE_SEEN.saturating_sub(self.seen).max(1);
        let sightings = |rows: &[&Body]| f.with_relays.then(|| seen::read(rows, most, settings));
        let groups: Vec<Group> = rows.iter().map(|b| (b.created_at, b.id.clone())).collect();
        let (n, _) = self
            .fitting(f, &groups, TERMS.into(), |n, _| {
                let (requests, winners) = reads(&rows[..n]);
                let reads = requests.into_iter().chain(winners);
                reads.chain(sightings(&rows[..n])).collect()
            })
            .await?;
        let rows = &rows[..n];
        let (of_requests, of_winners) = reads(rows);
        let mut requests = Requests::new();
        let (mut to, mut periods) = (0, Vec::new());
        for sql in of_requests {
            for (tk, target, at) in self.fetch::<(String, String, u64)>(&sql, f).await? {
                match tk.as_str() {
                    "day" => to = u16::try_from(at).unwrap_or(u16::MAX),
                    "e" | "a" | "v" => {
                        requests.insert((tk, target), at);
                    }
                    _ => periods.push((tk, target, at)),
                }
            }
        }
        let requests = (to > 0).then_some(&requests);
        let periods = self.q.periods_of(periods).await?;
        self.asked = Some(Asked {
            // an earlier part of the page can have met a day less
            to: self.asked.map_or(to, |asked| asked.to.min(to)),
            has: [DELETION, VANISH].map(|kind| self.q.has_requests(kind, &periods)),
        });
        let mut winners = Winners::new();
        for sql in of_winners {
            let rows = self.fetch::<(u16, String, String, u64, String)>(&sql, f);
            for (kind, pubkey, d, at, id) in rows.await? {
                winners.insert((kind, pubkey, d), (at, id));
            }
        }
        let relays = match sightings(rows) {
            Some(sql) => Some(self.relays_of(f, rows, (&sql, most)).await?),
            None => None,
        };
        let rows = relays.as_ref().map_or(rows, |of| &rows[..of.len()]);
        let mut relays = relays.map(Vec::into_iter);
        let now = now();
        let beside = |b: &&Body| {
            let marks = of(b).marks(now, requests, &winners);
            // of an event that arrived after the last closed day the table knows nothing yet
            let requested = |mark: Option<bool>, kind| {
                let mark = mark.filter(|is_requested| *is_requested || b.ins <= to);
                self.q.requested(mark, kind, &periods)
            };
            Beside {
                marks: Marks {
                    deletion_requested: requested(marks.deletion_requested, DELETION),
                    vanish_requested: requested(marks.vanish_requested, VANISH),
                    ..marks
                },
                relays: relays.as_mut().map(|relays| relays.next().flatten()),
            }
        };
        Ok(rows.iter().map(beside).collect())
    }
}
