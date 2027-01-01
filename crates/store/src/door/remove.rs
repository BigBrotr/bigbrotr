//! Acts A and B: a pubkey, an event, an import or the copies of lost events leave the record. Nothing remembers how far an
//! act came: each step asks the record what is left, so a kill costs the step that ran, and every step can be done twice.
//!
//! The copies of an event go before the event, as only it names them, and a row of an index goes after it: two events can
//! give one row, for an index holds the start of an id, so a row goes only when no event gives it any more.

use std::collections::HashSet;
use std::hash::{BuildHasher, RandomState};
use std::num::NonZeroU16;

use bigbrotr_core::EventId;
use bigbrotr_core::clock;
use bigbrotr_core::keep::pubkey8;
use bigbrotr_core::time::Date;

use super::{EVENT, Removal, What, beginnings, tables};
use crate::dedupe::fallback::{self, Key as EventKey};
use crate::locator::{Locator, short_key};
use crate::lookup::LookupError;
use crate::migrations::Target;
use crate::ops::{bulk, repair};
use crate::pg::Again;
use crate::pg::lock::{JobLock, Key};
use crate::pg::rows::open_epoch::{self, BodyWriter};
use crate::pg::rows::{collect_start, job, removal};
use crate::save::{self, Month};
use crate::upkeep::fit::{INDEXES, delete, first};
use crate::upkeep::{Turn, Waits};
use crate::writer::{Lane, Runs};
use crate::{Error, Store, ch_error};

/// The keys that one statement holds in memory (start value): some 200 MB. A delete reads the columns of its condition in
/// each part whole, so the fewer statements the better.
const MOST: u64 = 4_000_000;
/// A statement that reads the keys of a month in their order holds one event at a time.
const IN_ORDER: &str = "SETTINGS optimize_aggregation_in_order = 1";

/// What a removal takes, as a person sees it before the yes.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Plan {
    pub events: u64,
    /// Of an import also those of events that stay, as somebody else brought them too.
    pub copies: u64,
}

/// What would go with `what` now. What comes in until the yes goes with it too.
pub async fn plan(store: &Store, what: What) -> Result<Plan, Error> {
    let ch = bulk::limited(store.clickhouse());
    let sql = match &what {
        What::Import(run) => format!(
            "SELECT countIf(own = all), sum(copies) FROM ( \
               SELECT countIf(import_id = {run}) AS own, count() AS all, \
                      countIf(import_id = {run} AND change_number = 0) AS copies FROM copy_changes FINAL \
               WHERE _partition_id IN (SELECT DISTINCT _partition_id FROM copy_changes WHERE import_id = {run}) \
               GROUP BY created_at, id HAVING own > 0) {IN_ORDER}"
        ),
        what => {
            let events = of_events(what);
            format!(
                "SELECT e.n, c.n FROM (SELECT uniqExact(created_at, id) AS n FROM events WHERE {events}) AS e, \
                   (SELECT count() AS n FROM copy_changes FINAL WHERE change_number = 0 AND (created_at, id) IN \
                      (SELECT created_at, id FROM events WHERE {events})) AS c"
            )
        }
    };
    let (events, copies): (u64, u64) =
        (ch.query(&sql).fetch_one().await).map_err(ch_error("count what a removal takes"))?;
    Ok(Plan { events, copies })
}

/// The key of the stored event `id`; `None`: it is not here. An error while `ids` can lack it.
pub async fn find(store: &Store, id: EventId) -> Result<Option<EventKey>, LookupError> {
    let before = store.look(Locator::Ids).await?;
    let id8 = format!("id8 = unhex('{}')", hex::encode(&id.0[..8]));
    let sql = format!(
        "SELECT kind, pubkey, created_at, id, insert_day FROM events \
         WHERE (kind, created_at, pk4) IN (SELECT kind, created_at, pk4 FROM ids WHERE {id8}) AND id = unhex('{}') LIMIT 1",
        hex::encode(id.0)
    );
    let ch = store.clickhouse();
    let found = ch.query(&sql).fetch_optional::<fallback::Row>().await;
    let found = found.map_err(ch_error("look for an event by its id"))?;
    if let Some(row) = found {
        return Ok(Some(row.key()));
    }
    let database = store.database().await?.to_owned();
    let on_its_way = Target { database }.statement(&before.unfinished(&id8));
    let is_open = ch.query(&on_its_way).fetch_one().await;
    let is_open = is_open.map_err(ch_error("look for an event that is on its way"))?;
    before.proves_absence(&store.look_again(Locator::Ids).await?, is_open)?;
    Ok(None)
}

/// The name of the import `run`; `None`: there is none.
pub async fn import_name(store: &Store, run: NonZeroU16) -> Result<Option<String>, Error> {
    let name = (store.clickhouse())
        .query("SELECT source FROM imports FINAL WHERE id = ?")
        .bind(run.get())
        .fetch_optional()
        .await;
    name.map_err(ch_error("read the name of an import"))
}

/// The events that a pubkey or an event names, as a condition on `events` and on its tray.
fn of_events(what: &What) -> String {
    match what {
        What::Pubkey(pubkey) => format!("pubkey = unhex('{}')", hex::encode(pubkey.0)),
        What::Event(key) => format!(
            "kind = {} AND pubkey = unhex('{}') AND created_at = {} AND id = unhex('{}')",
            key.kind.0,
            hex::encode(key.pubkey.0),
            key.created_at,
            hex::encode(key.id.0)
        ),
        What::Import(run) => {
            format!(
                "(created_at, id) IN (SELECT created_at, id FROM undone_events WHERE import_id = {run})"
            )
        }
        What::Lost(_) => "false".to_owned(),
    }
}

/// One of `of` parts of the events, by a hash that nobody can foresee: as many keys as fit in memory, whoever chose them.
struct Slice {
    key: [u64; 2],
    of: u64,
}

impl Slice {
    fn for_rows(rows: u64) -> Slice {
        Slice {
            key: [0, 1].map(|n| RandomState::new().hash_one(n)),
            of: rows.div_ceil(MOST).max(1),
        }
    }

    /// The condition of part `n`, on a row whose id, or the start of it, is `id`.
    fn part(&self, n: u64, id: &str) -> String {
        let ([a, b], of) = (self.key, self.of);
        match of {
            1 => "true".to_owned(),
            _ => format!("sipHash64Keyed((toUInt64({a}), toUInt64({b})), {id}) % {of} = {n}"),
        }
    }
}

/// Whether collect starts now: it writes rows again that its last process left, as they were when it read them. Beside a
/// restore it only looks whether that is over.
async fn collect_starts(store: &Store) -> Result<bool, Error> {
    let start = store
        .postgres_run(Again::Always, collect_start::read)
        .await?;
    let collect = BodyWriter::Collect(Lane::Live);
    let starts = start.is_none() && store.what_runs(collect).await? != Runs::Nothing;
    Ok(starts && !save::is_restoring(store).await?)
}

/// The writers that run and may not know the rule: those with an open number at or below `epoch`, and a start of collect.
async fn running(store: &Store, epoch: i64) -> Result<u64, Error> {
    let of = |pg| open_epoch::writers_to(pg, epoch);
    let mut running = u64::from(collect_starts(store).await?);
    for writer in store.postgres_run(Again::Always, of).await? {
        running += u64::from(store.what_runs(writer).await? != Runs::Nothing);
    }
    Ok(running)
}

/// Act A: a pubkey or an event goes, one month at a time. An event alone names its copies, so it goes only after a look that
/// found no writer and then no copy of it: else a copy that was on its way would stay, and nobody could find it again.
pub(super) async fn take(store: &Store, removal: &Removal) -> Result<Turn, Error> {
    let running = running(store, removal.epoch).await?;
    let waits = Turn::Waits(Waits::Writers(running));
    let events = of_events(&removal.what);
    if let Some(month) = first(store, "events", &events).await? {
        let here = format!("_partition_id = '{month}' AND {events}");
        let slice = Slice::for_rows(rows_of(store, "events", &here).await?);
        let mut took = false;
        for n in 0..slice.of {
            let copies = format!(
                "(created_at, id) IN (SELECT created_at, id FROM events WHERE {here} AND {})",
                slice.part(n, "id")
            );
            if first(store, "copy_changes", &copies).await?.is_some() {
                take_copies(store, removal.rules, &month, &copies).await?;
                took = true;
            }
            took |= clear(store, "tray_copy_changes", &copies).await?;
        }
        if !took && running > 0 {
            return Ok(waits);
        }
        if !took {
            on_disk(store).await?;
            delete(store, "events", Some(&month), &events).await?;
        }
        return Ok(Turn::More);
    }
    // What is only in the tray: of a block that was cut, whose events come into the record again from there.
    let copies = match &removal.what {
        What::Event(key) => format!(
            "created_at = {} AND id = unhex('{}')",
            key.created_at,
            hex::encode(key.id.0)
        ),
        What::Pubkey(pubkey) => format!(
            "(first.pubkey8 = unhex('{}') OR (created_at, id) IN (SELECT created_at, id FROM tray_events WHERE {events}))",
            hex::encode(pubkey8(&pubkey.0))
        ),
        What::Import(_) | What::Lost(_) => return Ok(Turn::Done),
    };
    if clear(store, "tray_copy_changes", &copies).await? {
        return Ok(Turn::More);
    }
    if running > 0 {
        return Ok(waits);
    }
    if clear(store, "tray_events", &events).await? {
        return Ok(Turn::More);
    }
    leave_indexes(store, removal).await?;
    tables::leave(store, removal).await?;
    on_disk(store).await?;
    end(store, removal).await
}

/// Deletes the rows of `filter` in a table of the tray, and says if there were some.
async fn clear(store: &Store, table: &str, filter: &str) -> Result<bool, Error> {
    let is_there = first(store, table, filter).await?.is_some();
    if is_there {
        delete(store, table, None, filter).await?;
    }
    Ok(is_there)
}

/// Waits until every delete before it is on the disk. A power cut takes nothing back of what PostgreSQL has: rows that came
/// back after their removal is done would stay, as nobody looks for them again, and so would copies whose event is gone.
async fn on_disk(store: &Store) -> Result<(), Error> {
    let disk = store.disk();
    disk.sync(disk.since()).await
}

async fn end(store: &Store, removal: &Removal) -> Result<Turn, Error> {
    let (id, now) = (removal.id, clock::now());
    store
        .postgres_run(Again::Always, |pg| removal::done(pg, id, now))
        .await?;
    Ok(Turn::Done)
}

/// Deletes the copies of `filter` in a month. What the counts hold of them goes with the next night, by the rows that are
/// kept here first; a second run writes the same rows.
async fn take_copies(store: &Store, rules: i64, month: &str, filter: &str) -> Result<(), Error> {
    let sql = format!(
        "INSERT INTO removed_copies (removal, created_at, id, relay_url_id, change_number, method, with_auth, import_id, \
           insert_day, noticed_at, kind) \
         SELECT {rules}, created_at, id, relay_url_id, change_number, method, with_auth, import_id, insert_day, noticed_at, kind \
         FROM copy_changes WHERE _partition_id = '{month}' AND {filter}"
    );
    (bulk::limited(store.clickhouse())
        .query(&sql)
        .execute()
        .await)
        .map_err(ch_error("keep the removed copies for the counts"))?;
    delete(store, "copy_changes", Some(month), filter).await
}

async fn rows_of(store: &Store, table: &str, filter: &str) -> Result<u64, Error> {
    let sql = format!("SELECT count() FROM {table} WHERE {filter}");
    let rows = bulk::limited(store.clickhouse())
        .query(&sql)
        .fetch_one()
        .await;
    rows.map_err(ch_error(format!("count rows of {table}")))
}

/// Deletes each row of an index that an event of the removal gave and that no stored event gives any more.
async fn leave_indexes(store: &Store, removal: &Removal) -> Result<(), Error> {
    for (index, id, id_bytes) in INDEXES {
        let of_id = short_key("id", id_bytes);
        let of = |part: &dyn Fn(&str) -> String| of_index(&removal.what, id, id_bytes, part);
        let held = match &removal.what {
            What::Import(run) => {
                rows_of(store, "undone_events", &format!("import_id = {run}")).await?
            }
            _ => rows_of(store, "events", &of(&|_| "true".to_owned()).1).await?,
        };
        let slice = Slice::for_rows(held);
        for n in 0..slice.of {
            let (rows, events) = of(&|id| slice.part(n, id));
            let gone = format!(
                "{rows} AND (created_at, {id}) NOT IN (SELECT created_at, {of_id} FROM events WHERE {events})"
            );
            delete(store, index, None, &gone).await?;
        }
    }
    Ok(())
}

/// The rows of an index that can be of `what`, and the stored events that can give one of these, each with `part` of its id.
/// The index holds the first `id_bytes` of an id in its column `id`.
fn of_index(
    what: &What,
    id: &str,
    id_bytes: u8,
    part: &dyn Fn(&str) -> String,
) -> (String, String) {
    let of_id = short_key("id", id_bytes);
    let both = |of_it: &dyn Fn(&str) -> String| {
        let of = |id: &str| format!("{} AND {}", of_it(id), part(id));
        (of(id), of(&of_id))
    };
    match what {
        What::Pubkey(pubkey) => {
            let pk4 = hex::encode(&pubkey.0[..4]);
            both(&|_| format!("pk4 = unhex('{pk4}')"))
        }
        What::Event(key) => both(&|id| {
            format!(
                "kind = {} AND created_at = {} AND pk4 = unhex('{}') AND {id} = unhex('{}')",
                key.kind.0,
                key.created_at,
                hex::encode(&key.pubkey.0[..4]),
                hex::encode(&key.id.0[..usize::from(id_bytes)])
            )
        }),
        What::Import(run) => {
            let list = format!("FROM undone_events WHERE import_id = {run}");
            let listed = format!("(SELECT created_at, {of_id} {list} AND {})", part(&of_id));
            (
                format!("(created_at, {id}) IN {listed}"),
                format!(
                    "_partition_id IN (SELECT _partition_id {list}) AND (created_at, {of_id}) IN {listed}"
                ),
            )
        }
        What::Lost(_) => ("false".to_owned(), "false".to_owned()),
    }
}

/// Act B: the import `run` is undone, while collect goes on. The events that it alone brought go only once nobody can call
/// them known any more: collect knows an event from its memory for as long as it runs, so they wait for its next start.
pub(super) async fn undo(store: &Store, removal: &Removal, run: NonZeroU16) -> Result<Turn, Error> {
    if removal.copies_gone_at.is_none() {
        // No process can go on with it from here on; one that starts later sees the rule first.
        let Some(mut lock) = JobLock::try_take(store, Key::import(run)).await? else {
            return Ok(Turn::Waits(Waits::Writers(1)));
        };
        // A block that was cut is whole first: each event of it is then counted, and has its copy.
        if store.finish_blocks(run, &mut lock).await?.is_none() {
            return Ok(Turn::Waits(Waits::Writers(1)));
        }
        let starts = collect_starts(store).await?;
        list(store, run).await?;
        let of_import = format!("import_id = {run}");
        let months = months(store, "copy_changes", &of_import).await?;
        for month in &months {
            take_copies(store, removal.rules, month, &of_import).await?;
        }
        // They are gone when a look finds no start of collect and then none of them.
        if clear(store, "tray_copy_changes", &of_import).await? || !months.is_empty() {
            return Ok(Turn::More);
        }
        if starts {
            return Ok(Turn::Waits(Waits::Writers(1)));
        }
        on_disk(store).await?;
        job::import_is_undone(&lock.pg, run).await?;
        let (id, now) = (removal.id, clock::now());
        let (mut slot, seen) = store.pg_tx.lock().await;
        slot.run(Again::Always, seen, |mut c| async move {
            let gone = removal::copies_are_gone(&mut c, id, now).await;
            (c, gone)
        })
        .await?;
        drop(slot);
        lock.release("let go of an import that is undone").await?;
        return Ok(Turn::More);
    }
    if removal.deletes_at.is_none() {
        if let Some(waits) = is_known(store, removal).await? {
            return Ok(Turn::Waits(waits));
        }
        let (id, now) = (removal.id, clock::now());
        store
            .postgres_run(Again::Always, |pg| removal::deletes(pg, id, now))
            .await?;
    }
    let (of_import, mut went) = (format!("import_id = {run}"), 0);
    for month in months(store, "undone_events", &of_import).await? {
        went += take_listed(store, removal, run, &month).await?;
    }
    leave_indexes(store, removal).await?;
    tables::leave(store, removal).await?;
    // The list goes next, and nobody else knows what was to go.
    on_disk(store).await?;
    store
        .postgres_run(Again::Always, |pg| job::went(pg, removal.id, went))
        .await?;
    delete(store, "undone_events", None, &of_import).await?;
    end(store, removal).await
}

/// The copies of a month whose event the engine lost, once nobody writes such a copy from its memory any more. An event comes into
/// the record before its copies, so none goes of an event that is on its way. In the tray they stay: what brings them back from
/// there begins each removal again. And none goes while the month waits for its mend, which brings events back and not their
/// copies.
pub(super) async fn take_lone(store: &Store, removal: &Removal, month: u32) -> Result<Turn, Error> {
    let of = Month {
        table: "events",
        partition: month,
    };
    if repair::lost_months(store).await?.contains(&of) {
        return Ok(Turn::Waits(Waits::Mend));
    }
    if removal.deletes_at.is_none() {
        if let Some(waits) = is_known(store, removal).await? {
            return Ok(Turn::Waits(waits));
        }
        let (id, now) = (removal.id, clock::now());
        store
            .postgres_run(Again::Always, |pg| removal::takes(pg, id, now))
            .await?;
        return Ok(Turn::More);
    }
    let month = month.to_string();
    let here = format!("_partition_id = '{month}'");
    let slice = Slice::for_rows(rows_of(store, "events", &here).await?);
    for n in 0..slice.of {
        let part = slice.part(n, "id");
        let lone = format!(
            "{part} AND (created_at, id) NOT IN (SELECT created_at, id FROM events WHERE {here} AND {part})"
        );
        let here = format!("{here} AND {lone}");
        if first(store, "copy_changes", &here).await?.is_some() {
            take_copies(store, removal.rules, &month, &lone).await?;
        }
    }
    let sql = format!(
        "SELECT count(), uniqExact(id) FROM removed_copies FINAL WHERE {here} AND removal = {}",
        removal.rules
    );
    let went = store.clickhouse().query(&sql).fetch_one().await;
    let (copies, events): (u64, u64) = went.map_err(ch_error("count the copies of lost events"))?;
    if copies > 0 {
        tracing::warn!(
            month,
            events,
            copies,
            "the copies of lost events are out: history asks the relays for these events again"
        );
    }
    on_disk(store).await?;
    end(store, removal).await
}

/// Who can still call an event known by a copy that goes: an import that runs under a number from before, and a process of
/// collect that began before, with what it left open.
async fn is_known(store: &Store, removal: &Removal) -> Result<Option<Waits>, Error> {
    let before = |pg| open_epoch::writers_to(pg, removal.epoch);
    let mut imports = 0;
    for writer in store.postgres_run(Again::Always, before).await? {
        if matches!(writer, BodyWriter::Import(_)) {
            imports += u64::from(store.what_runs(writer).await? != Runs::Nothing);
        }
    }
    if imports > 0 {
        return Ok(Some(Waits::Writers(imports)));
    }
    // Collect begins after a restore, and would be waited for for ever.
    if save::is_restoring(store).await? {
        return Ok(None);
    }
    // `collect_start` is written once the epochs of the process before are complete, and before the first event is judged.
    let is_new = if store.what_runs(BodyWriter::Collect(Lane::Live)).await? == Runs::Nothing {
        !store
            .postgres_run(Again::Always, open_epoch::collect_left_some)
            .await?
    } else {
        let start = store
            .postgres_run(Again::Always, collect_start::read)
            .await?;
        start.is_some_and(|rules| rules >= removal.rules)
    };
    Ok((!is_new).then_some(Waits::CollectStart))
}

/// The partitions of the rows of `filter` in `table`.
async fn months(store: &Store, table: &str, filter: &str) -> Result<Vec<String>, Error> {
    let sql = format!("SELECT DISTINCT _partition_id AS p FROM {table} WHERE {filter} ORDER BY p");
    let months = bulk::limited(store.clickhouse())
        .query(&sql)
        .fetch_all()
        .await;
    months.map_err(ch_error(format!("read the months of {table}")))
}

/// Writes into `undone_events` what the import alone brought, before the first of its copies goes: nobody can tell these
/// events from others after it. Its last block can have been cut, and then only the tray names some of them.
async fn list(store: &Store, run: NonZeroU16) -> Result<(), Error> {
    let of_import = format!("import_id = {run}");
    let insert = async |rows: u64, select: &(dyn Fn(&str) -> String + Sync)| -> Result<(), Error> {
        let slice = Slice::for_rows(rows);
        for n in 0..slice.of {
            let sql = format!(
                "INSERT INTO undone_events (import_id, kind, pubkey, created_at, id) \
                 SELECT DISTINCT {run}, kind, pubkey, created_at, id {} {IN_ORDER}",
                select(&slice.part(n, "id"))
            );
            (bulk::limited(store.clickhouse())
                .query(&sql)
                .execute()
                .await)
                .map_err(ch_error("list the events of an import"))?;
        }
        Ok(())
    };
    for month in months(store, "copy_changes", &of_import).await? {
        let here = format!("_partition_id = '{month}'");
        let rows = rows_of(store, "copy_changes", &format!("{here} AND {of_import}")).await?;
        insert(rows, &|part| {
            format!(
                "FROM events WHERE {here} AND {part} AND (created_at, id) IN ( \
                   SELECT created_at, id FROM copy_changes WHERE {here} AND {part} GROUP BY created_at, id \
                   HAVING min(import_id) = {run} AND max(import_id) = {run})"
            )
        })
        .await?;
    }
    let rows = rows_of(store, "tray_copy_changes", &of_import).await?;
    insert(rows, &|part| {
        let its = format!("SELECT created_at, id FROM tray_copy_changes WHERE {of_import} AND {part}");
        format!(
            "FROM tray_events WHERE {of_import} AND {part} AND (created_at, id) IN ({its}) AND (created_at, id) NOT IN ( \
               SELECT created_at, id FROM copy_changes WHERE import_id != {run} AND (created_at, id) IN ({its}))"
        )
    })
    .await
}

/// Whether the tray of `day` has an event of an import that is undone.
pub(super) async fn has_undone(store: &Store, day: Date) -> Result<bool, Error> {
    let slice = Slice::for_rows(rows_of(store, "undone_events", "true").await?);
    for n in 0..slice.of {
        let part = slice.part(n, "id");
        let its = format!(
            "written = {} AND {part} AND (created_at, id) IN (SELECT created_at, id FROM undone_events WHERE {part})",
            day.days()
        );
        if first(store, "tray_events", &its).await?.is_some() {
            return Ok(true);
        }
    }
    Ok(false)
}

/// Takes the listed events of a month that nobody else has a copy of by now, and puts back the ones that the tray has:
/// collect can have stored an event again just before the delete. Returns how many of the list are gone, also when another
/// call took them.
async fn take_listed(
    store: &Store,
    removal: &Removal,
    run: NonZeroU16,
    month: &str,
) -> Result<u64, Error> {
    let here = format!("_partition_id = '{month}'");
    let rows = rows_of(
        store,
        "undone_events",
        &format!("{here} AND import_id = {run}"),
    )
    .await?;
    let (slice, mut went) = (Slice::for_rows(rows), 0);
    for n in 0..slice.of {
        let listed = format!(
            "SELECT created_at, id FROM undone_events WHERE {here} AND import_id = {run} AND {}",
            slice.part(n, "id")
        );
        let gone = format!(
            "(created_at, id) IN ({listed} \
               AND (created_at, id) NOT IN (SELECT created_at, id FROM copy_changes WHERE {here} AND (created_at, id) IN ({listed})) \
               AND (created_at, id) NOT IN (SELECT created_at, id FROM tray_copy_changes WHERE (created_at, id) IN ({listed})))"
        );
        delete(store, "events", Some(month), &gone).await?;
        // Of the tray only what was written under a number from before, by whoever: all of these have ended, and a later row
        // is the one that comes back.
        delete(
            store,
            "tray_events",
            None,
            &format!("epoch <= {} AND {gone}", removal.epoch),
        )
        .await?;
        let sql = format!(
            "INSERT INTO events ({EVENT}) SELECT {EVENT} FROM tray_events WHERE (created_at, id) IN ({listed}) \
               AND (created_at, id) NOT IN (SELECT created_at, id FROM events WHERE {here} AND (created_at, id) IN ({listed}))"
        );
        (store.clickhouse().query(&sql).execute().await)
            .map_err(ch_error("put back the events that somebody else has"))?;
        let sql = format!(
            "SELECT count() FROM (SELECT DISTINCT created_at, id FROM ({listed}) WHERE (created_at, id) NOT IN ( \
               SELECT created_at, id FROM events WHERE {here} AND (created_at, id) IN ({listed})))"
        );
        let gone: u64 = (bulk::limited(store.clickhouse())
            .query(&sql)
            .fetch_one()
            .await)
            .map_err(ch_error("count the events that went with an import"))?;
        went += gone;
    }
    Ok(went)
}

/// Those of `done` of which the tray has a row: a pubkey or an event by its rows, an import by its copies, as an event that
/// it brought stays when somebody else has it too.
pub(super) async fn in_tray(store: &Store, done: Vec<Removal>) -> Result<Vec<Removal>, Error> {
    let pubkeys = done.iter().filter_map(|r| match r.what {
        What::Pubkey(pubkey) => Some(pubkey8(&pubkey.0)),
        _ => None,
    });
    let ids = done.iter().filter_map(|r| match r.what {
        What::Event(key) => Some(pubkey8(&key.id.0)),
        _ => None,
    });
    let (pubkeys, pubkey_fields) = beginnings(pubkeys);
    let (ids, id_fields) = beginnings(ids);
    let read = async |sql: String, fields: &[String]| -> Result<Vec<[u8; 32]>, Error> {
        let rows = fallback::with_fields(store.clickhouse().query(&sql), fields);
        let rows = rows.fetch_all::<fallback::IdRow>().await;
        let rows = rows.map_err(ch_error("look for removed rows in the tray"))?;
        Ok(rows.into_iter().map(|r| r.id).collect())
    };
    let pad = "toFixedString(first.pubkey8, 32) AS id";
    let starts = [
        read(
            format!(
                "SELECT DISTINCT {pad} FROM tray_copy_changes WHERE first.pubkey8 IN {pubkeys}"
            ),
            &pubkey_fields,
        )
        .await?,
        read(
            format!(
                "SELECT DISTINCT pubkey AS id FROM tray_events WHERE {} IN {pubkeys}",
                short_key("pubkey", 8)
            ),
            &pubkey_fields,
        )
        .await?,
    ];
    let starts: HashSet<[u8; 8]> = starts.iter().flatten().map(pubkey8).collect();
    let of_id = short_key("id", 8);
    let events: HashSet<[u8; 32]> = read(
        format!("SELECT DISTINCT id FROM tray_copy_changes WHERE {of_id} IN {ids}"),
        &id_fields,
    )
    .await?
    .into_iter()
    .collect();
    let sql = "SELECT DISTINCT import_id FROM tray_copy_changes WHERE import_id != 0";
    let imports: Vec<u16> = (store.clickhouse().query(sql).fetch_all().await)
        .map_err(ch_error("look for undone imports in the tray"))?;
    let is_there = |r: &Removal| match r.what {
        What::Pubkey(pubkey) => starts.contains(&pubkey8(&pubkey.0)),
        What::Event(key) => events.contains(&key.id.0),
        What::Import(run) => imports.contains(&run.get()),
        What::Lost(_) => false,
    };
    Ok(done.into_iter().filter(is_there).collect())
}
