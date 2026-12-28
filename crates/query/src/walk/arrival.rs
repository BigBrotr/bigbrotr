//! The walk by arrival (docs/spec/api.md#arrival): the rows of `by_arrival` in the order (epoch, id), up to the end of
//! the walk at its start, in slices of epochs. A row is decided when every read that follows it is made: its body, its
//! sightings for a `relay` condition, the marks of its item. The position moves over decided rows and over read slices
//! only, so a page that the budget ends early is short and never skips a row. The table holds the arrivals of a window
//! (docs/spec/data.md#arrival-window): a position before it is refused.

mod tail;

use std::collections::{HashMap, HashSet};
use std::iter;

use bigbrotr_core::EventId;
use bigbrotr_core::doc::EventItem;
use bigbrotr_store::locator::Look;
use bigbrotr_store::pg::rows::marked_day::Locator;
use serde::Deserialize;

use self::tail::{By, is_new};
use super::estimate::of_keys;
use super::{
    Absent, BATCH, Body, Group, IN_ORDER, Item, Loc, Member, OF_BODY, OF_SEEN, RUN, Read, Reads,
    bodies_of, exact, join, last_with_room, one_of, prefix, runs_of, sightings, unhex,
    whole_groups, window,
};
use crate::cursor::Key;
use crate::doors::{AGAIN, USE_SQL};
use crate::filter::Filter;
use crate::slice::{At, Epochs, Span};
use crate::{ReadError, TooBroad};

/// A row of `by_arrival`: the epoch, and the key range of its body in `events`.
#[derive(Clone, Debug, clickhouse::Row, Deserialize)]
struct Arrival {
    epoch: u64,
    /// The first 8 bytes of the id, lower-case hex.
    idp: String,
    kind: u16,
    created_at: u64,
    /// The first 4 bytes of the pubkey, lower-case hex.
    pk: String,
}

/// A page by arrival as the walk fills it.
struct Arrivals {
    items: Vec<EventItem>,
    /// The position that the request reached; `None` before it reached one, and when `arrived_until` ended the walk.
    at: Option<Key>,
    /// The end of the walk when the request began; `None` before the first epoch.
    end: Option<Key>,
}

/// The rows of `by_arrival` in a statement after the first one of a request: each statement reads the granule of its
/// start again, so few take many rows. A row takes about 40 bytes.
const ROWS: usize = 8_192;

/// The fewest rows of a batch that a page needs (start value). The bodies of the first one say how large the events are, so
/// that the next one has those that the page has room for, and not a body of each row.
const FIRST: usize = 100;

/// Whether two rows are of one (epoch, `id8`) group.
fn is_one(a: &Arrival, b: &Arrival) -> bool {
    a.at() == b.at()
}

/// How many of the first `n` of `rows` their `bodies` decide, in the order of `rows`: up to the last one with room.
fn decided(rows: &[Arrival], n: usize, bodies: &[Body]) -> usize {
    let last = last_with_room(bodies).map(|last| prefix(&last.id));
    let last = last.and_then(|last| rows.iter().position(|r| r.idp == last));
    last.map_or(n, |last| whole_groups(rows, last + 1, is_one))
}

/// What a client changes when its request was refused and its position did not move. The time can be enough at the next
/// try; the rows are the same at each try and each cursor. Those that a filter brings with it are its ids and the
/// versions of its coordinates, all read before the first slice. The cursor belongs to the filter with all of them.
fn fix(f: &Filter, cause: TooBroad, has_cursor: bool) -> Vec<String> {
    let mut fix = Vec::new();
    if matches!(cause, TooBroad::Time(_)) {
        fix.push(AGAIN.to_owned());
    }
    let start = if has_cursor {
        ", without the cursor"
    } else {
        ""
    };
    for (field, n) in [("ids", f.ids.len()), ("coordinates", f.coordinates.len())] {
        if n > 1 {
            fix.push(format!("fewer {field}{start}"));
        }
    }
    // the first batch has the rows of a page, but at most `FIRST`
    if matches!(cause, TooBroad::Memory(_)) && f.limit > 1 {
        fix.push("lower limit".to_owned());
    }
    fix.push(USE_SQL.to_owned());
    fix
}

/// The conditions of a request on the rows of `by_arrival`.
struct Conditions<'f> {
    f: &'f Filter,
    /// Those that the columns of `by_arrival` can hold.
    sql: String,
    /// The ids of the current versions of `f.coordinates`, lower-case hex.
    current: Option<Vec<String>>,
}

impl At {
    /// Where a walk goes on after `key`: at its group, whose other ids can come after it, or behind the group when the
    /// key is the end of one.
    fn after(key: Key) -> Option<At> {
        let (id8, rest) = key.id.0.split_at(8);
        let at = At {
            epoch: key.at,
            id8: id8.iter().fold(0, |n, b| (n << 8) | u64::from(*b)),
        };
        if rest.iter().all(|b| *b == 0xff) {
            at.next()
        } else {
            Some(at)
        }
    }

    /// The key after every id of this position.
    fn end(self) -> Key {
        let mut id = [0xff; 32];
        id[..8].copy_from_slice(&self.id8.to_be_bytes());
        Key {
            at: self.epoch,
            id: EventId(id),
        }
    }
}

impl Arrival {
    fn at(&self) -> At {
        At {
            epoch: self.epoch,
            // the column is `lower(hex(...))` of 8 bytes
            id8: u64::from_str_radix(&self.idp, 16).unwrap_or(u64::MAX),
        }
    }

    fn body(&self) -> Loc {
        Loc {
            kind: self.kind,
            created_at: self.created_at,
            pk: self.pk.clone(),
            idp: self.idp.clone(),
        }
    }
}

impl Conditions<'_> {
    /// `closed`: the ids of `f` that are not for this reader. They are no condition: a hidden row that starts a granule
    /// would take one more than an id that nothing has.
    fn new<'f>(
        f: &'f Filter,
        closed: &HashSet<EventId>,
        current: Option<Vec<String>>,
    ) -> Conditions<'f> {
        let kinds = f.kinds.iter().map(u16::to_string).collect();
        let authors = f.authors.iter().map(|a| unhex(&a.0[..4])).collect();
        let mut sql = window(f, "created_at");
        let lists: [(&str, Vec<String>); 2] = [("kind", kinds), ("pk4", authors)];
        for (column, values) in lists.iter().filter(|(_, values)| !values.is_empty()) {
            sql.push_str(&format!(" AND {}", one_of(column, values)));
        }
        let open = f.ids.iter().filter(|id| !closed.contains(id));
        let ids = (!f.ids.is_empty()).then(|| open.map(|id| unhex(&id.0[..8])).collect());
        let of_current = |id: &String| format!("unhex('{}')", prefix(id));
        let versions = current.as_ref().map(|c| c.iter().map(of_current).collect());
        for ids in [ids, versions].into_iter().flatten() {
            let ids: Vec<String> = ids;
            sql.push_str(&match ids.as_slice() {
                // none of them is stored: no row matches
                [] => " AND 0".to_owned(),
                ids => format!(" AND {}", one_of("id8", ids)),
            });
        }
        Conditions { f, sql, current }
    }

    /// The rows of `span` that can match.
    fn range(&self, span: &Span) -> String {
        let (from, to) = (span.from, span.to);
        format!(
            "SELECT DISTINCT epoch, lower(hex(id8)) AS idp, kind, created_at, lower(hex(pk4)) AS pk \
             FROM bigbrotr.by_arrival WHERE epoch >= {} AND epoch <= {} \
             AND (epoch > {} OR id8 >= unhex('{:016x}')) AND (epoch < {} OR id8 <= unhex('{:016x}')){}",
            from.epoch, to.epoch, from.epoch, from.id8, to.epoch, to.id8, self.sql
        )
    }

    /// The oldest `n` of them, and the others of the last position, with the `settings` of a read in key order.
    fn oldest(&self, span: &Span, n: usize, settings: &str) -> String {
        format!(
            "{} ORDER BY epoch, id8 LIMIT {n} WITH TIES {settings}",
            self.range(span)
        )
    }

    /// The read of the bodies of `rows` that the filter holds, in their order, up to `room` bytes. `new_s`: the border of the
    /// new ones, which are found by their times (`tail::full`). The others are found by their keys, in runs of `run`.
    fn bodies(&self, rows: &[Arrival], new_s: Option<u64>, run: usize, room: u64) -> String {
        let ids = join(rows.iter().map(|r| format!("unhex('{}')", r.idp)));
        let (new, old): (Vec<&Arrival>, Vec<&Arrival>) = rows
            .iter()
            .partition(|r| new_s.is_some_and(|new_s| is_new(r, new_s)));
        let new = (!new.is_empty()).then(|| tail::run(&new, By::Time));
        let old: Vec<Loc> = old.into_iter().map(Arrival::body).collect();
        let runs = new.into_iter().chain(runs_of(&old, run, &self.member()));
        bodies_of::<Body>(runs, &exact(self.f, None), Some(ids), room)
    }

    fn member(&self) -> Member<'_> {
        match &self.current {
            Some(ids) => Member::Ids(ids),
            None => Member::Prefix(8),
        }
    }
}

impl Reads<'_> {
    /// The page of `f` by arrival after `page`, and the position that the request reached. A request that a limit of its
    /// budget ends keeps what it has once its position moved. An incomplete `by_arrival` lacks rows and does not show it,
    /// and a client never comes back to a position that it has passed: then no page leaves, one with a position neither.
    pub(crate) async fn by_arrival(
        mut self,
        f: &Filter,
        page: Option<Key>,
    ) -> Result<Read, ReadError> {
        // An instant is a position; with neither, the walk starts at the first row that the table has.
        let asked = page.map(|k| k.at).max(f.arrived_since);
        let (before, first_kept) = self.kept_arrivals(asked).await?;
        self.keep_for_items();
        let mut out = Arrivals {
            items: Vec::new(),
            at: page,
            end: None,
        };
        // Read once, and before the lookups: an event that they miss because it is stored meanwhile is in an epoch above
        // this end, so the next page has it.
        let end = self.q.end_of_walk().await?;
        let mut absent = None;
        let read = async {
            absent = self.looked_up(f).await?;
            let closed = absent.iter().filter(|_| self.q.whole.is_some());
            let closed = closed.flat_map(|absent| &absent.ids).copied().collect();
            self.arrive(f, &closed, (page, end), first_kept, &mut out)
                .await
        };
        match read.await {
            Err(ReadError::QueryTooBroad { .. }) if out.at != page => {}
            Err(ReadError::QueryTooBroad { budget, cause, .. }) => {
                return Err(ReadError::QueryTooBroad {
                    budget,
                    cause,
                    fix: fix(f, cause, page.is_some()),
                    fits: None,
                });
            }
            done => done?,
        }
        let not_found = self.not_found(absent, &out.items).await?;
        self.q.missed(&before).await?;
        Ok(Read {
            not_found,
            items: out.items,
            next: out.at,
            end: out.end,
            matching_at_most: None,
            marked: self.marked,
            plan: self.plan,
        })
    }

    /// The look at `by_arrival` before a read of it from the epoch `asked`, and the first epoch that the table keeps.
    async fn kept_arrivals(&self, asked: Option<u64>) -> Result<(Look, u64), ReadError> {
        let look = self.q.look(Locator::ByArrival).await?;
        look.complete()?;
        let from = look.first_kept().unwrap_or(0);
        if asked.is_some_and(|asked| asked < from) {
            return Err(ReadError::ArrivalNotKept { from });
        }
        Ok((look, from))
    }

    /// What `f` names and the record does not hold, read before the first slice. Every request reads the ids and the
    /// versions of the coordinates again. They leave half of the budget to the walk, so a list that passes at one cursor
    /// passes at the next one too.
    async fn looked_up(&mut self, f: &Filter) -> Result<Option<Absent>, ReadError> {
        let half = self.budget.max_rows_to_read / 2;
        let kept = std::mem::replace(&mut self.kept.0, half);
        let absent = self.absent(f, &HashSet::new()).await?;
        self.kept.0 = kept;
        Ok(absent)
    }

    async fn arrive(
        &mut self,
        f: &Filter,
        closed: &HashSet<EventId>,
        (page, end): (Option<Key>, Option<u64>),
        first_kept: u64,
        out: &mut Arrivals,
    ) -> Result<(), ReadError> {
        let want = usize::from(f.limit);
        self.find_relay(f).await?;
        let Some(end) = end else {
            // no epoch yet: the start of the data
            let start = Key {
                at: 0,
                id: EventId([0; 32]),
            };
            out.at = page.or(Some(start));
            return Ok(());
        };
        out.end = Some(Key {
            at: end,
            id: EventId([0xff; 32]),
        });
        // No epoch at or before the end can still come: a walk that reached its last one has ended.
        let is_over = f.arrived_until.is_some_and(|until| until <= end);
        let last = f.arrived_until.map_or(end, |until| until.min(end));
        // The row of the cursor is read again when its group is.
        let again = usize::from(page.is_some_and(|k| At::after(k).is_some_and(|at| at.end() != k)));
        // A number is a time, so an instant is a position: no table is read for it.
        let start = f.arrived_since.map(|epoch| At { epoch, id8: 0 });
        let end = At {
            epoch: end,
            id8: u64::MAX,
        };
        let mut from = match (page, start) {
            (Some(key), start) => At::after(key).map(|at| start.map_or(at, |start| at.max(start))),
            (None, Some(start)) => Some(start),
            (None, None) if f.is_from_now() => end.next(),
            (None, None) => Some(At {
                epoch: self.first_epoch(f).await?.max(first_kept),
                id8: 0,
            }),
        };
        if from.is_none_or(|from| from.epoch > last) {
            out.at = page.or(Some(end.end())).filter(|_| !is_over);
            return Ok(());
        }
        let current = if f.coordinates.is_empty() {
            None
        } else {
            let current = self.current_versions(f).await?;
            Some(current.into_iter().map(|c| c.body.idp).collect())
        };
        let c = Conditions::new(f, closed, current);
        // the slices share what the lists left, so that a quarter of it stays for the bodies and the marks
        let mut epochs = Epochs::new(
            last,
            self.budget.max_rows_to_read.saturating_sub(self.spent),
        );
        // The first statement takes the rows of the page, the next ones those of the slice; the rows are decided in
        // batches, so a page whose first rows match or fill it reads few bodies more.
        let (mut n, mut batch) = (want + again, (want + again).min(FIRST));
        let mut rows_decided = 0;
        while let Some(at) = from.filter(|from| epochs.reaches(*from)) {
            let (span, estimate) = self.span(&c, &mut epochs, at).await?;
            // with an estimate of 0 no granule can hold a row of the slice
            let mut left = (estimate > 0).then_some(span);
            while let Some(part) = left {
                let rows: Vec<Arrival> = self
                    .fetch(&c.oldest(&part, n, self.q.settings(IN_ORDER)), f)
                    .await?;
                let mut rest = rows.as_slice();
                while !rest.is_empty() {
                    let now = &rest[..whole_groups(rest, batch, is_one)];
                    let mut read = self.decide_arrivals(&c, page, now, want, out).await;
                    if read.as_ref().is_err_and(|e| self.makes_again(e)) {
                        read = self.decide_arrivals(&c, page, now, want, out).await;
                    }
                    let n = read?;
                    if n == 0 {
                        return Ok(());
                    }
                    rest = &rest[n..];
                    rows_decided += n;
                    batch = if n < now.len() {
                        (n * 2).min(BATCH)
                    } else {
                        self.with_room(rows_decided)
                            .min((batch * 2).max(want))
                            .min(BATCH)
                    };
                }
                left = rows
                    .last()
                    .filter(|_| rows.len() >= n)
                    .and_then(|last| last.at().next())
                    .filter(|from| *from <= span.to)
                    .map(|from| Span { from, ..span });
                n = ROWS;
                if let Some(Span { from, .. }) = left {
                    // the next statement reads the granule of its start again
                    let start = Span { from, to: from };
                    self.estimate(&c.range(&start), f).await?;
                }
            }
            out.at = Some(span.to.end());
            from = span.to.next();
        }
        if is_over {
            out.at = None;
        }
        Ok(())
    }

    /// The rows of the next batch, when the `rows` decided so far filled the page to where it is: those that fill the rest
    /// of it, and an eighth more, for the sizes differ.
    fn with_room(&self, rows: usize) -> usize {
        let rows = u64::try_from(rows).unwrap_or(u64::MAX);
        let fits = self.room().saturating_mul(rows).checked_div(self.held);
        let fits = fits.and_then(|n| usize::try_from(n + n / 8).ok());
        fits.map_or(usize::MAX, |fits| fits.max(FIRST))
    }

    /// The first epoch of the record; 0 for an empty one. The engine answers it from the smallest key of each part,
    /// with no row read, but not for a user with a row policy, who would read every row: the core of `reader` asks it.
    async fn first_epoch(&mut self, f: &Filter) -> Result<u64, ReadError> {
        let sql = "SELECT min(epoch) FROM bigbrotr.by_arrival";
        self.q = self.asked.whole();
        let first = match self.estimate(sql, f).await {
            Ok(_) => self.fetch::<u64>(sql, f).await,
            Err(e) => Err(e),
        };
        self.q = self.asked;
        Ok(first?.first().copied().unwrap_or(0))
    }

    /// The slice that the walk reads now from `from`, with its estimate, which is counted
    /// (docs/spec/api.md#arrival, "Slices of epochs").
    async fn span(
        &mut self,
        c: &Conditions<'_>,
        epochs: &mut Epochs,
        from: At,
    ) -> Result<(Span, u64), ReadError> {
        let whole = epochs.whole(from);
        let mut span = whole.unwrap_or_else(|| epochs.next(from));
        loop {
            let rows = self.estimated(&c.range(&span), c.f).await?;
            if let Some(rows) = rows
                && epochs.fits(&span, rows)
                && self.has_room(rows)
            {
                self.spent += rows;
                epochs.take(&span, rows);
                return Ok((span, rows));
            }
            span = if whole == Some(span) {
                epochs.next(from)
            } else {
                let half = epochs.halved(&span);
                // `by_arrival` says what to change
                half.ok_or_else(|| self.over(rows, Vec::new()))?
            };
        }
    }

    /// Makes every read that follows `rows`, for as many of them as fit, moves `out` over them and says how many they
    /// were. 0: the page ends here, because it is full or because the rest of the rows does not fit.
    async fn decide_arrivals(
        &mut self,
        c: &Conditions<'_>,
        page: Option<Key>,
        rows: &[Arrival],
        want: usize,
        out: &mut Arrivals,
    ) -> Result<usize, ReadError> {
        let (f, relay) = (c.f, self.relay.clone());
        let groups: Vec<Group> = rows.iter().map(|r| (r.epoch, r.idp.clone())).collect();
        let keys: Vec<Group> = rows.iter().map(|r| (r.created_at, r.idp.clone())).collect();
        let seen = |n: usize| f.relay.is_some().then(|| sightings(&relay, &keys[..n]));
        let of_seen = if f.relay.is_some() { OF_SEEN } else { 0 };
        let by_keys = |n: usize| of_keys(n, OF_BODY + of_seen);
        let room = self.room();
        let (n, run) = self
            .fitting(
                f,
                &groups,
                (RUN, by_keys(rows.len())),
                |n, run| {
                    let bodies = c.bodies(&rows[..n], None, run, room);
                    iter::once(bodies).chain(seen(n)).collect()
                },
            )
            .await?;
        let is_all = n == rows.len();
        // the versions of the coordinates are known by their whole ids
        let new_s = match c.current {
            Some(_) => None,
            None => self.border(f, &rows[..n], by_keys(n)).await?,
        };
        let sql = c.bodies(&rows[..n], new_s, run, room);
        let found: Vec<Body> = self.read(&sql, f).await?;
        let bytes = found.iter().map(Item::bytes).fold(0, u64::saturating_add);
        if bytes > room && self.held > 0 {
            // the first event is over the room, so it is for the next page
            return Ok(0);
        }
        let n = decided(rows, n, &found);
        let found = self.seen_on_relay(f, found).await?;

        let mut of: HashMap<(String, u16, u64, String), Vec<&Body>> = HashMap::new();
        for b in &found {
            let pk = b.pubkey.chars().take(8).collect();
            of.entry((prefix(&b.id), b.kind, b.created_at, pk))
                .or_default()
                .push(b);
        }
        // An id that two epochs hold has an item in each; a row whose body is not stored has none.
        let mut items: Vec<(Key, &Body)> = Vec::new();
        for r in &rows[..n] {
            let key = (r.idp.clone(), r.kind, r.created_at, r.pk.clone());
            for b in of.get(&key).into_iter().flatten() {
                let key = Key {
                    at: r.epoch,
                    id: b.key()?.id,
                };
                if page.is_none_or(|page| key > page) {
                    items.push((key, *b));
                }
            }
        }
        items.sort_by_key(|(key, _)| *key);
        items.truncate(want - out.items.len());
        let of_items: Vec<&Body> = items.iter().map(|(_, b)| *b).collect();
        let beside = self.beside(f, &of_items).await?;
        if beside.is_empty() && !items.is_empty() {
            // the sightings of the next event are for the next page
            return Ok(0);
        }
        let is_cut = beside.len() < items.len();
        items.truncate(beside.len());
        let last = items.last().map(|(key, _)| *key);
        for ((key, body), beside) in items.into_iter().zip(beside) {
            self.held += body.bytes();
            let arrived_ms = i64::try_from(key.at).ok();
            out.items.push(body.clone().item(beside, arrived_ms)?);
        }
        // a full page ends at its last item, and so does one whose other items do not fit
        let is_done = is_cut || out.items.len() == want;
        // one with no room for all of its bodies ends once it has an item
        let is_short = !is_all || (n < rows.len() && !out.items.is_empty());
        out.at = last
            .filter(|_| is_done)
            .or_else(|| Some(rows[n - 1].at().end()));
        Ok(if is_done || is_short { 0 } else { n })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    // Property: a walk goes on at the group of its cursor, whose other ids can come after it, and behind the group when
    // the cursor is its end; the end of the last group of an epoch goes on at the next epoch, and after the largest
    // cursor nothing is left. Source of truth: docs/spec/api.md#arrival (the order (epoch, id), "the end of an epoch has
    // the id `ff…ff`").
    #[test]
    fn position_after_a_cursor() {
        let key = |at: u64, head: u8, rest: u8| {
            let mut id = [rest; 32];
            id[..8].copy_from_slice(&[0, 0, 0, 0, 0, 0, 1, head]);
            Key {
                at,
                id: EventId(id),
            }
        };
        let at = |epoch: u64, id8: u64| Some(At { epoch, id8 });
        assert_eq!(At::after(key(9, 2, 0x00)), at(9, 0x102));
        assert_eq!(At::after(key(9, 2, 0xfe)), at(9, 0x102));
        assert_eq!(At::after(key(9, 2, 0xff)), at(9, 0x103));
        let last = |at: u64| Key {
            at,
            id: EventId([0xff; 32]),
        };
        assert_eq!(At::after(last(9)), at(10, 0));
        assert_eq!(At::after(last(u64::MAX)), None);
        assert_eq!(
            At {
                epoch: 9,
                id8: 0x102
            }
            .end(),
            key(9, 2, 0xff)
        );
    }
}
