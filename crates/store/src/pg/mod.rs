//! The coordination rows in PostgreSQL (docs/spec/data.md#postgresql): the collect lock, the registry row of a
//! relay, the session ids, the cursors and the transaction of an epoch. `rows` holds the row functions of lane
//! store-schema.

pub(crate) mod lock;
pub mod rows;
mod shared;

pub(crate) use shared::{Again, Ended, Shared, Timeouts, server_end};

use std::collections::{BTreeMap, HashMap, HashSet};
use std::future::Future;
use std::hash::{Hash, Hasher};
use std::sync::Arc;
use std::time::SystemTime;

use bigbrotr_core::url::{RelayUrl, canonical};
use bigbrotr_core::{Class, EventId, RelayId, SessionId};
use tokio::sync::Mutex;
use tokio_postgres::{Client, GenericClient};

use crate::chain::Clock;
use crate::writer::{Ack, Change, Epoch, Lane};
use crate::{Error, Store, pg_error, registry};
use lock::Key;
use rows::endpoint::{self, Endpoint, Random, Scheme, Step1};
use rows::marked_day::{self, Locator};
use rows::open_epoch::BodyWriter;
use rows::{
    batch, collect_fence, collect_stop, epoch_journal, level_raise, open_epoch, relay_status,
    repeats, seen, text_enum, wanted,
};

/// The session ids of one `nextval('session_id')` (docs/spec/collect.md#sessions).
const SESSION_BLOCK: u64 = 1_000;
/// The longest wait for the last backend of the writer of collect to release the collect lock as it ends. That backend
/// ends at the latest at the `statement_timeout` of its statement, the limit of its epoch transaction
/// (`commit_epoch`): 5 s unless commits are slow. A take that waits longer fails, and the chain sends the epoch again.
const LOCK_WAIT_MS: u32 = 5_000;
/// The need ids of one INSERT of `Store::want`: 360 kB of parameters. A session brings up to 1,000,000
/// (`net::neg::SET_MAX`), and one statement of them would hold the one connection of the store for seconds.
const WANT_STATEMENT_IDS: usize = 10_000;

/// The settings of the PostgreSQL server of an installation from its part of `memory`, in bytes
/// (docs/spec/deploy.md#sizing): an eighth for the buffers of every session together, because each session has memory of
/// its own beside them; a 16th for a `VACUUM`, a 256th for one sort or hash, so that a large one in every session at once
/// fits too. The defaults are of a server of no known size: three autovacuum workers with 64 MB each, and a hundred
/// sessions, are more than the part. A session past the last one is refused, where one more would make the kernel end
/// them all. A session gives what it writes to the disk every 256 kB: the kernel can take a file page back only when it
/// is on the disk, and pages that wait for a slow disk count in the part.
pub fn server_settings(part: u64) -> [(&'static str, String); 9] {
    [
        ("shared_buffers", format!("{}MB", part / 8 / (1 << 20))),
        (
            "maintenance_work_mem",
            format!("{}kB", part / 16 / (1 << 10)),
        ),
        ("work_mem", format!("{}kB", part / 256 / (1 << 10))),
        ("hash_mem_multiplier", "1".to_owned()),
        ("max_connections", "50".to_owned()),
        ("backend_flush_after", "256kB".to_owned()),
        ("autovacuum_max_workers", "2".to_owned()),
        ("max_parallel_workers_per_gather", "0".to_owned()),
        ("jit", "off".to_owned()),
    ]
}

impl Store {
    /// Takes the collect lock on a new PostgreSQL connection: the connection of the live lane of the writer of collect
    /// (`Store::collect_writers`). Each lane has a connection that holds the lock while it lives, and each new
    /// connection of a lane takes the lock again before its first request, so the writer of collect writes nothing
    /// without the lock. `Err(CollectLocked)` when another process holds it: collect exits 1
    /// (docs/spec/collect.md#role). The take writes a new token of the collect fence, which every later take of this
    /// writer compares (docs/spec/collect.md#collect-fence), and then clears the clean-stop mark
    /// (docs/spec/statistics.md#clean-stop). Both are tables of `migrate`, so the caller first waits until the ledgers
    /// are those of this binary.
    pub async fn collect_lock(&self) -> Result<CollectLock, Error> {
        let mut pg = Connection::new(self.pg_config.clone(), Some(Held::first()));
        pg.client().await?;
        Ok(CollectLock(pg))
    }

    /// The clean-stop mark of collect: true only after the chain of collect ended normally and before the next writer
    /// of collect took its lock (docs/spec/statistics.md#clean-stop). A table with no row is an error.
    pub async fn collect_clean(&self) -> Result<bool, Error> {
        self.postgres_run(
            Again::Always,
            |pg| async move { collect_stop::read(pg).await },
        )
        .await
    }

    /// Replaces the token of the collect fence: a writer of collect that has no lock session now ends with
    /// `CollectFenced` at its next take (docs/spec/collect.md#collect-fence). A prune that removes events calls it
    /// after it takes `prune_pause` and before it reads the collect lock. A second run writes another token, which
    /// fences the same writers.
    pub async fn fence_collect(&self) -> Result<(), Error> {
        self.postgres_run(Again::Always, |pg| async move {
            collect_fence::replace(pg).await.map(drop)
        })
        .await
    }

    /// The registry id of `url`, as `relay_host` gives it.
    pub async fn relay_id(&self, url: &RelayUrl, source: &str) -> Result<RelayId, Error> {
        self.relay_host(url, source).await.map(|(relay, _)| relay)
    }

    /// The registry id of `url` and the id of its host: the `host` and `relay` rows are inserted when missing, with
    /// `source` as the discovery source (docs/spec/data.md#postgresql). A candidate of the URL, `waiting` or `expired`,
    /// gives way to the relay, which takes its discovery columns: one URL has one row (docs/spec/census.md#registry-writes).
    /// The URL is one of a `[collect] relays` list: a new relay enters `active` with a `relay_state_log` row of the
    /// reason `listed`, in the same transaction (docs/spec/census.md#scope). One transaction on the store's transaction
    /// connection: the URL lock, then the relay, so a writer of the same URL
    /// at once (the census, `relay add`, `relay block`, a seed) waits or is waited for, and never leaves a second row.
    /// The writer copies the row into `relays` in the first step of the first epoch that cites the id, so the copy is in
    /// ClickHouse before any row of the relay. Collect writes the host into each `checks` row of its own connections
    /// (docs/spec/census.md#check-result). A relay row that is there keeps its host, also none: the host is then 0
    /// (`host_id`), which `Epoch::push_check` refuses.
    pub async fn relay_host(&self, url: &RelayUrl, source: &str) -> Result<(RelayId, u32), Error> {
        let at = "enter a relay row";
        let now = SystemTime::now();
        let (mut slot, seen) = self.pg_tx.lock().await;
        // The transaction finds the row that a first run committed: after an end of its connection it runs again whole.
        let (id, host) = slot
            .run(Again::Always, seen, |mut c| async move {
                let entered = async {
                    let tx = c.transaction().await.map_err(pg_error(at))?;
                    let entered = registry::relay_of_url(&tx, url, source, now).await?;
                    tx.commit().await.map_err(pg_error(at))?;
                    Ok(entered)
                }
                .await;
                (c, entered)
            })
            .await?;
        let id = u32::try_from(id).map_err(|_| Error::NoRelay { relay: 0 })?;
        Ok((RelayId(id), host_id(host)))
    }

    /// The start of the oldest gap of `relay` that no recovery answered, in Unix milliseconds; `None`: it has none
    /// (docs/spec/collect.md#live).
    pub async fn cursor(&self, relay: RelayId) -> Result<Option<i64>, Error> {
        let relay = relay_key(relay)?;
        let row = self
            .postgres_run(Again::Always, |pg| async move {
                pg.query_opt("SELECT pos FROM cursor WHERE relay = $1", &[&relay])
                    .await
                    .map_err(pg_error("read a cursor"))
            })
            .await?;
        Ok(row.and_then(|r| r.get::<_, Option<i64>>(0)))
    }

    /// W, in Unix milliseconds: the receive time up to which every live row of every relay is in a confirmed epoch
    /// (docs/spec/collect.md, W). `None` before the first epoch of collect.
    pub async fn w_ms(&self) -> Result<Option<i64>, Error> {
        self.postgres_run(Again::Always, |pg| async move {
            w_ms(pg, Lane::Live).await.map_err(pg_error("read W"))
        })
        .await
    }

    /// Up to when an answer is whole, in Unix milliseconds: the smaller W of the two lanes, because each can hold rows
    /// that the other has passed, for as long as its chain stands (docs/spec/flow.md#lanes). A lane counts from its first
    /// epoch on; `None` before any.
    pub async fn as_of_ms(&self) -> Result<Option<i64>, Error> {
        self.postgres_run(Again::Always, |pg| async move {
            // One look into the index for each lane: a `GROUP BY writer` reads every epoch since the start.
            let sql = "SELECT (extract(epoch FROM min(w)) * 1000)::bigint \
                       FROM (SELECT (SELECT max(w) FROM batch WHERE writer = lane) AS w \
                             FROM unnest($1::text[]) AS lane) AS lanes";
            let lanes = Lane::ALL.map(Lane::as_str);
            let row = pg.query_one(sql, &[&lanes.as_slice()]).await;
            row.map(|r| r.get(0))
                .map_err(pg_error("read W of both lanes"))
        })
        .await
    }

    /// The number of the newest acknowledged epoch of any writer, also one above an open number, which no walk by arrival
    /// reads yet (docs/spec/flow.md#epoch-number); `None` before the first one.
    pub async fn newest_epoch(&self) -> Result<Option<u64>, Error> {
        self.postgres_run(Again::Always, |pg| async move {
            let row = pg.query_one("SELECT max(epoch) FROM batch", &[]).await;
            let epoch: Option<i64> = row.map_err(pg_error("read the newest epoch"))?.get(0);
            Ok(epoch.map(|n| u64::try_from(n).unwrap_or(0)))
        })
        .await
    }

    /// Writes a `wanted` row, with time `at` and no attempt, for each id of `ids` that `relay` announced in a NIP-77
    /// `need` and whose body is not in hand (docs/spec/collect.md#nip77): the pending sighting, on disk. A pair (id,
    /// relay) that has a row keeps it, its time and its attempts, so an id named twice, or again after a restart, is
    /// one row. Returns the rows added. The ids go in statements of `WANT_STATEMENT_IDS`, each one committed alone: on
    /// an error the earlier statements are kept, and the same call again adds only the rest. A statement whose
    /// connection ended runs again on a new one: when the first run committed, its rows count as kept, not added.
    /// Every new pair is kept: the caller holds the caps of `wanted` (docs/spec/collect.md#wanted-room).
    pub async fn want(
        &self,
        relay: RelayId,
        at: SystemTime,
        ids: &[EventId],
    ) -> Result<u64, Error> {
        let relay = relay_key(relay)?;
        let mut added = 0;
        for part in ids.chunks(WANT_STATEMENT_IDS) {
            let part: &[[u8; 32]] = &part.iter().map(|id| id.0).collect::<Vec<_>>();
            added += self
                .postgres_run(Again::Always, |pg| async move {
                    wanted::insert(pg, relay, at, part).await
                })
                .await?;
        }
        Ok(added)
    }

    /// Every relay of the registry, in id order: collect reads it every 30 s and gives an actor only to the relays
    /// that its rules admit (docs/spec/collect.md#relays). The URL is the stored text: the caller reads it with the
    /// URL rules, so a row that they refuse costs that relay only. A row with an id below 0 has no relay id (no
    /// `relays` copy can name it) and is left out.
    pub async fn relays(&self) -> Result<Vec<Registered>, Error> {
        self.postgres_run(Again::Always, |pg| async move { registered(pg).await })
            .await
    }

    /// What collect stored of each relay of `relays` that has a `relay_status` row, in relay order: the probe fields
    /// and the depth limit (docs/spec/collect.md#class), and where its failure ladder stands
    /// (docs/spec/collect.md#backoff). A relay with no row has never been probed.
    pub async fn probes(&self, relays: &[RelayId]) -> Result<Vec<Probed>, Error> {
        let at = "read the probe fields";
        let keys = &relays
            .iter()
            .map(|r| relay_key(*r))
            .collect::<Result<Vec<i32>, Error>>()?;
        let rows = self
            .postgres_run(Again::Always, |pg| async move {
                pg.query(
                    "SELECT relay, class, probed_at, page, auth_required, broad_filters_refused, depth_limit, \
                       history_filter, socket, attempts, next_attempt, last_error \
                     FROM relay_status WHERE relay = ANY($1) ORDER BY relay",
                    &[&keys],
                )
                .await
                .map_err(pg_error(at))
            })
            .await?;
        rows.iter()
            .map(|r| {
                let get = |e| pg_error(at)(e);
                let relay: i32 = r.try_get(0).map_err(get)?;
                let class: Option<relay_status::Class> = r.try_get(1).map_err(get)?;
                let waits = r.try_get::<_, relay_status::Socket>(8).map_err(get)?
                    == relay_status::Socket::Backoff;
                let attempts: i32 = r.try_get(9).map_err(get)?;
                Ok(Probed {
                    relay: RelayId(u32::try_from(relay).unwrap_or(0)),
                    probe: Probe {
                        class: class.map(Class::from),
                        probed_at: r.try_get(2).map_err(get)?,
                        auth_required: r.try_get(4).map_err(get)?,
                        broad_filters_refused: r.try_get(5).map_err(get)?,
                        history_filter: r.try_get(7).map_err(get)?,
                    },
                    page: r
                        .try_get::<_, Option<i32>>(3)
                        .map_err(get)?
                        .map(i32::unsigned_abs),
                    depth_limit: r.try_get(6).map_err(get)?,
                    backoff: waits.then_some(Backoff {
                        attempts: u32::try_from(attempts).unwrap_or(0),
                        next: r.try_get(10).map_err(get)?,
                        error: r.try_get(11).map_err(get)?,
                    }),
                })
            })
            .collect()
    }

    /// Writes the result of a probe of `relay` into its `relay_status` row and clears its depth limit and its page: a new
    /// probe lets history ask below the one, and more than the other, again (docs/spec/collect.md#class). Every other
    /// column keeps its value; a relay with no row gets the row of `Tick::new`, at `at`, with the probe fields. One
    /// statement: a count or a pause of another role at the same time keeps its own columns.
    pub async fn write_probe(
        &self,
        relay: RelayId,
        at: SystemTime,
        probe: &Probe,
    ) -> Result<(), Error> {
        let new = relay_status::Tick::new(relay_key(relay)?);
        let class = probe.class.map(|c| match c {
            Class::Nip77 => relay_status::Class::Nip77.as_str(),
            Class::Paged => relay_status::Class::Paged.as_str(),
            Class::Live => relay_status::Class::Live.as_str(),
        });
        // The row gets the same values again: the write runs again after an end of its connection.
        self.postgres_run(Again::Always, |pg| async move {
            pg.execute(
                "INSERT INTO relay_status AS s (relay, at, socket, attempts, failed_run, class, probed_at, \
                   auth_required, broad_filters_refused, history_filter, depth_limit) \
                 VALUES ($1, $2, $3, $4, $5, $6, $7, $8, $9, $10, NULL) \
                 ON CONFLICT (relay) DO UPDATE SET class = EXCLUDED.class, probed_at = EXCLUDED.probed_at, \
                   page = NULL, auth_required = EXCLUDED.auth_required, \
                   broad_filters_refused = EXCLUDED.broad_filters_refused, \
                   history_filter = EXCLUDED.history_filter, depth_limit = NULL",
                &[
                    &new.relay,
                    &at,
                    &new.socket.as_str(),
                    &new.attempts,
                    &new.failed_run,
                    &class,
                    &probe.probed_at,
                    &probe.auth_required,
                    &probe.broad_filters_refused,
                    &probe.history_filter.map(relay_status::ReqFilter::as_str),
                ],
            )
            .await
            .map_err(pg_error("write the probe fields"))
        })
        .await?;
        Ok(())
    }

    /// The `wanted` rows of `relay` whose id is in `ids`, in id order, with their attempts: the rows of the ids of one
    /// NIP-77 session, never every row of a relay, which can be 1,000,000 (docs/spec/collect.md#nip77). The ids go in
    /// statements of `WANT_STATEMENT_IDS` on the primary key `(id, relay)`; an id named twice gives its row once, and
    /// an id with no row of `relay` gives none.
    pub async fn wanted(
        &self,
        relay: RelayId,
        ids: &[EventId],
    ) -> Result<Vec<wanted::Wanted>, Error> {
        let relay = relay_key(relay)?;
        let mut ids: Vec<&[u8]> = ids.iter().map(|id| &id.0[..]).collect();
        // Sorted and whole: the statements give their rows in id order one after the other, each id once.
        ids.sort_unstable();
        ids.dedup();
        let mut out = Vec::new();
        for part in ids.chunks(WANT_STATEMENT_IDS) {
            let rows = self
                .postgres_run(Again::Always, |pg| async move {
                    pg.query(
                        "SELECT id, relay, at, attempts, job FROM wanted WHERE id = ANY($1) AND relay = $2 ORDER BY id",
                        &[&part, &relay],
                    )
                    .await
                    .map_err(pg_error(WANTED_READ))
                })
                .await?;
            for r in &rows {
                out.extend(wanted_row(r)?);
            }
        }
        Ok(out)
    }

    /// At most `limit` `wanted` rows in `(id, relay)` order after `after`, from the first row with `None`; fewer only
    /// at the end of the table: collect pages through `wanted` on the primary key and holds one page at a time
    /// (docs/spec/collect.md#nip77). Each statement reads the committed rows on the primary key and stops at its
    /// `LIMIT`, so a page costs its own rows at any size of the table; a row present at two reads comes once, in its
    /// place, whatever is added or deleted between them. A row of a refetch (`refetch_rows` reads these) is skipped,
    /// and so is a row whose id is not 32 bytes (no door writes one), which is no wanted id: here, never in the
    /// statement, where a test of them makes PostgreSQL scan and sort the whole table for each page (#1931). The next
    /// statement reads on after the last row read, kept or not, so such rows neither end a page early nor hold the
    /// pages back.
    pub async fn wanted_after(
        &self,
        after: Option<wanted::Key>,
        limit: u32,
    ) -> Result<Vec<wanted::Wanted>, Error> {
        let limit = usize::try_from(limit).unwrap_or(usize::MAX);
        let mut out = Vec::new();
        // The key of the last row read: its id can have any length.
        let mut from: Option<(Vec<u8>, i32)> = after.map(|k| (k.id.to_vec(), k.relay));
        while out.len() < limit {
            let ask = limit - out.len();
            let (from_key, n) = (&from, i64::try_from(ask).unwrap_or(i64::MAX));
            let rows = self
                .postgres_run(Again::Always, |pg| async move {
                    let page = match from_key {
                        None => {
                            pg.query(
                                "SELECT id, relay, at, attempts, job FROM wanted ORDER BY id, relay LIMIT $1",
                                &[&n],
                            )
                            .await
                        }
                        Some((id, relay)) => {
                            pg.query(
                                "SELECT id, relay, at, attempts, job FROM wanted \
                                 WHERE (id, relay) > ($1, $2) ORDER BY id, relay LIMIT $3",
                                &[id, relay, &n],
                            )
                            .await
                        }
                    };
                    page.map_err(pg_error(WANTED_READ))
                })
                .await?;
            for r in &rows {
                out.extend(wanted_row(r)?);
            }
            let Some(last) = rows.last() else {
                break;
            };
            from = Some((
                last.try_get(0).map_err(pg_error(WANTED_READ))?,
                last.try_get(1).map_err(pg_error(WANTED_READ))?,
            ));
            if rows.len() < ask {
                break;
            }
        }
        Ok(out)
    }

    /// The number of `wanted` rows of `relay`, from the counts beside the table (docs/spec/data.md#wanted-count): the
    /// history runner reads it for each NIP-77 relay at each plan step, and reads no row of `wanted` for it.
    pub async fn wanted_count(&self, relay: RelayId) -> Result<u64, Error> {
        let relay = relay_key(relay)?;
        let n = self
            .postgres_run(Again::Always, |pg| async move {
                wanted::count_relay(pg, relay).await
            })
            .await?;
        // Below 0 only when rows left `wanted` with its triggers off: then the next start of collect counts them again.
        Ok(u64::try_from(n).unwrap_or(0))
    }

    /// The relays that announced each id of `ids` in a NIP-77 set and still want its body, in (id, relay) order: the
    /// body fetch chooses among them (docs/spec/collect.md#nip77).
    pub async fn announcers(&self, ids: &[EventId]) -> Result<Vec<(EventId, RelayId)>, Error> {
        let sql = "SELECT id, relay FROM wanted WHERE id = ANY($1) AND relay >= 0 AND job IS NULL \
                   ORDER BY id, relay";
        self.rows_of(ids, sql).await
    }

    /// The rows of a refetch for each id of `ids`, as (id, relay) pairs in that order (docs/spec/collect.md#refetch).
    pub async fn refetched(&self, ids: &[EventId]) -> Result<Vec<(EventId, RelayId)>, Error> {
        let sql = "SELECT id, relay FROM wanted WHERE id = ANY($1) AND relay >= 0 AND job IS NOT NULL \
                   ORDER BY id, relay";
        self.rows_of(ids, sql).await
    }

    /// Every row that a refetch wrote, the oldest job first, in (id, relay) order: the jobs hold their number low
    /// (docs/spec/collect.md#refetch).
    pub async fn refetch_rows(&self) -> Result<Vec<wanted::Wanted>, Error> {
        let rows = self
            .postgres_run(Again::Always, |pg| async move {
                pg.query(
                    "SELECT id, relay, at, attempts FROM wanted WHERE job IS NOT NULL ORDER BY job, id, relay",
                    &[],
                )
                .await
                .map_err(pg_error(WANTED_READ))
            })
            .await?;
        let rows: Vec<Option<wanted::Wanted>> =
            rows.iter().map(wanted_columns).collect::<Result<_, _>>()?;
        Ok(rows.into_iter().flatten().collect())
    }

    /// Deletes the rows of a refetch for each id of `ids`: no holder of it can be asked. Returns the rows deleted.
    pub async fn drop_refetch(&self, ids: &[EventId]) -> Result<u64, Error> {
        let ids: &[&[u8]] = &ids.iter().map(|id| &id.0[..]).collect::<Vec<_>>();
        self.postgres_run(Again::Always, |pg| async move {
            wanted::drop_refetch(pg, ids).await
        })
        .await
    }

    /// The (id, relay) pairs that `sql` reads of `ids`.
    async fn rows_of(
        &self,
        ids: &[EventId],
        sql: &'static str,
    ) -> Result<Vec<(EventId, RelayId)>, Error> {
        let at = "read the relays of wanted ids";
        let mut out = Vec::new();
        for part in ids.chunks(WANT_STATEMENT_IDS) {
            let part: &[&[u8]] = &part.iter().map(|id| &id.0[..]).collect::<Vec<_>>();
            let rows = self
                .postgres_run(Again::Always, |pg| async move {
                    pg.query(sql, &[&part]).await.map_err(pg_error(at))
                })
                .await?;
            for r in &rows {
                let id: Vec<u8> = r.try_get(0).map_err(pg_error(at))?;
                let relay: i32 = r.try_get(1).map_err(pg_error(at))?;
                // `id = ANY` of ids of 32 bytes matches only rows of 32 bytes.
                if let Ok(id) = <[u8; 32]>::try_from(id) {
                    out.push((EventId(id), RelayId(u32::try_from(relay).unwrap_or(0))));
                }
            }
        }
        // An id named in two statements comes back from each.
        out.sort_unstable();
        out.dedup();
        Ok(out)
    }

    /// Counts one failed fetch of each id of `ids` on every relay that wants it (docs/spec/collect.md#nip77). When one
    /// row of an id has its third failure, every row of the id leaves, also one that a relay added after the first
    /// failure; but a row named in `keep` stays with one attempt left: its relay has an open session and was never
    /// asked for the id. Returns those ids, in id order: the sessions of the other relays count them in `missing`.
    /// One transaction: its rows are locked in (id, relay) order before the count, so a fetch that fails at the same
    /// time in another process waits and then counts on the rows as this one left them. A row at or above `ATTEMPTS`
    /// (no row stays there: one written by hand) is at its third failure at once.
    /// A transaction whose connection ended before its `COMMIT` went out wrote nothing, and runs again once on a new
    /// connection; one that ended in its `COMMIT` is not run again, as it can have counted.
    pub async fn fetch_failed(
        &self,
        ids: &[EventId],
        keep: &[(EventId, RelayId)],
    ) -> Result<Vec<EventId>, Error> {
        let keep: HashSet<wanted::Key> = keep
            .iter()
            .map(|(id, relay)| {
                Ok(wanted::Key {
                    id: id.0,
                    relay: relay_key(*relay)?,
                })
            })
            .collect::<Result<_, Error>>()?;
        let mut ids: Vec<&[u8]> = ids.iter().map(|id| &id.0[..]).collect();
        ids.sort_unstable();
        ids.dedup();
        let (mut slot, seen) = self.pg_tx.lock().await;
        let gone = match fetch_failed(&mut slot, seen, &ids, &keep).await {
            Err((e, false)) if slot.again(Again::Always, &e).await => {
                fetch_failed(&mut slot, seen, &ids, &keep)
                    .await
                    .map_err(|(e, _)| e)?
            }
            done => done.map_err(|(e, _)| e)?,
        };
        Ok(gone.into_iter().map(EventId).collect())
    }

    /// Deletes the `wanted` rows `(id, relay)` of each id of `ids`, outside the chain: the rows of the own ids of a
    /// NIP-77 session that ends `inconsistent` or `violation` (docs/spec/collect.md#spot-checks). Returns the rows
    /// deleted; a row of another relay stays, also of the same id. The ids go sorted, each once, in statements of
    /// `WANTED_STATEMENT_KEYS`, each in key order: the statements and the lock order of the epoch delete
    /// (docs/spec/flow.md#wanted-delete) and of `fetch_failed`. Each statement commits alone, so no row is held past
    /// its statement, and a call of the 1,000,000 rows of a relay (about 1,000 s at 1 ms a key on the share of
    /// staging) holds no transaction. An epoch transaction sorts its keys per statement only, so it can hold a key of
    /// a statement of this call and wait on another that the statement holds: PostgreSQL then ends one of the two
    /// (40P01) and rolls it back whole. A statement so ended runs again, `UNWANT_TRIES` times in all. A call that
    /// failed or stopped (its future dropped, its process killed) keeps the statements that committed, and the same
    /// call again deletes what is left. A statement whose connection ended runs again on a new one: when the first run
    /// committed, its rows count as gone, not deleted.
    ///
    /// The order of the caller. The key has no session: a `want` of the same key that runs before the statement keeps
    /// the old row, which the statement then deletes; one that runs while the statement holds the row waits for it and
    /// then writes its own row. So the relay stays out of the plan until a call returns `Ok`, a failed call is made
    /// again only before that, and the final row of the session goes only after the `Ok`. A call on a task of its own
    /// frees the caller, not the relay.
    pub async fn unwant(&self, relay: RelayId, ids: &[EventId]) -> Result<u64, Error> {
        let relay = relay_key(relay)?;
        let mut ids: Vec<&[u8; 32]> = ids.iter().map(|id| &id.0).collect();
        ids.sort_unstable();
        ids.dedup();
        let mut deleted = 0;
        for part in ids.chunks(WANTED_STATEMENT_KEYS) {
            let keys: &[wanted::Key] = &part
                .iter()
                .map(|&&id| wanted::Key { id, relay })
                .collect::<Vec<_>>();
            let mut tries = 1;
            deleted += loop {
                match self
                    .postgres_run(Again::Always, |pg| async move {
                        wanted::delete_in(pg, keys).await
                    })
                    .await
                {
                    Err(e) if tries < UNWANT_TRIES && deadlock(&e) => tries += 1,
                    done => break done?,
                }
            };
        }
        Ok(deleted)
    }

    /// Whether a process holds the collect lock of this database: `relay check` writes the class of a relay only
    /// while no collect uses it (docs/spec/collect.md#class). Any holder of the key counts, also a shared one: a
    /// collect could not take the lock then either.
    pub async fn collect_locked(&self) -> Result<bool, Error> {
        self.postgres_run(Again::Always, |pg| async move {
            lock::held(pg, &Key::COLLECT).await
        })
        .await
    }

    /// Every relay of the registry, as `relays` gives it, with the key of the endpoint and parent path of its URL and
    /// the `endpoint` row of that key: the result of step 1 of the path test (docs/spec/census.md#alias-test), which
    /// the census reads for its round and collect for the one walk per endpoint (docs/spec/collect.md#one-walk). The
    /// key comes from the stored URL by the URL rules of `core`. A relay with no host row (an import pseudo relay) or
    /// whose stored URL the rules refuse has no key; the others go on. A row that breaks the rule of the table
    /// (`catch_all` true with no `random_access` or `random_event`, or a `random_doc_norm` not of 32 bytes) counts as
    /// none, in one log line: the census tests that key again and its result replaces the row. Two statements, the
    /// registry, then the whole `endpoint` table (one row per tested key, fewer than the relays): a result written
    /// between them shows at the next read.
    pub async fn relay_endpoints(&self) -> Result<Vec<RelayEndpoint>, Error> {
        self.postgres_run(Again::Always, |pg| async move { endpoints(pg, None).await })
            .await
            .map(|(relays, _)| relays)
    }

    /// As `relay_endpoints`, of the relays of the host name `host`, `None` for all of them, with every `endpoint` row of
    /// the hosts read: also one of a parent path that no relay has, which a candidate can have.
    pub async fn alias_registry(
        &self,
        host: Option<&str>,
    ) -> Result<(Vec<RelayEndpoint>, HashMap<EndpointKey, Endpoint>), Error> {
        self.postgres_run(Again::Always, |pg| async move { endpoints(pg, host).await })
            .await
    }

    /// Writes one result of step 1 of the path test into the `endpoint` row of its key: a new row, or every column of
    /// the row that has it, so a second result replaces the first with its `catch_all_at`
    /// (docs/spec/census.md#alias-test). A key whose host has no `host` row is refused by its foreign key, and nothing
    /// is written. The write runs again after an end of its connection: it gives the row the same values.
    pub async fn endpoint_result(&self, e: &Endpoint) -> Result<(), Error> {
        self.postgres_run(
            Again::Always,
            |pg| async move { endpoint::upsert(pg, e).await },
        )
        .await
    }
}

/// The transaction of `Store::fetch_failed` on the connection of `slot`, a new one when it ended (`seen`: the count of
/// `Timeouts` before the call waited for the slot). The error says whether the `COMMIT` went out. An error before
/// `put_client` drops the client: its connection closes, PostgreSQL rolls the transaction back, and the next call
/// opens a new connection.
async fn fetch_failed(
    slot: &mut Connection,
    seen: u64,
    ids: &[&[u8]],
    keep: &HashSet<wanted::Key>,
) -> Result<Vec<[u8; 32]>, (Error, bool)> {
    let at = "count a failed fetch";
    let before = |e: Error| (e, false);
    let failed = |e: tokio_postgres::Error| (pg_error(at)(e), false);
    let mut client = slot.take_client(seen).await.map_err(before)?;
    let tx = client.transaction().await.map_err(failed)?;
    let rows = tx
        .query(
            "SELECT id, relay, attempts FROM wanted WHERE id = ANY($1) ORDER BY id, relay FOR UPDATE",
            &[&ids],
        )
        .await
        .map_err(failed)?;
    let mut held: Vec<(wanted::Key, i16)> = Vec::with_capacity(rows.len());
    for r in &rows {
        let id: Vec<u8> = r.try_get(0).map_err(failed)?;
        let relay: i32 = r.try_get(1).map_err(failed)?;
        let attempts: i16 = r.try_get(2).map_err(failed)?;
        if let Ok(id) = <[u8; 32]>::try_from(id) {
            held.push((wanted::Key { id, relay }, attempts));
        }
    }
    let last = wanted::ATTEMPTS - 1;
    let (mut stay, mut leave, mut gone) = (Vec::new(), Vec::new(), Vec::new());
    for of_id in held.chunk_by(|(a, _), (b, _)| a.id == b.id) {
        if of_id.iter().all(|(_, n)| *n < last) {
            stay.extend(of_id.iter().map(|(key, n)| (*key, n + 1)));
            continue;
        }
        gone.push(of_id[0].0.id);
        for (key, _) in of_id {
            if keep.contains(key) {
                stay.push((*key, last));
            } else {
                leave.push(*key);
            }
        }
    }
    wanted::set_attempts(&tx, &stay).await.map_err(before)?;
    wanted::delete_in(&tx, &leave).await.map_err(before)?;
    tx.commit().await.map_err(|e| (pg_error(at)(e), true))?;
    slot.put_client(client);
    Ok(gone)
}

/// One relay of the registry (docs/spec/data.md#postgresql, `relay`).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Registered {
    pub id: RelayId,
    /// The stored URL, as written.
    pub url: String,
    pub network: Network,
    pub state: State,
    /// The id of its host row; 0 for a row with none, as an import pseudo relay (`host_id`).
    pub host: u32,
}

/// The key of an `endpoint` row: the host row, scheme and port of a relay URL, and its parent path, the path without
/// its last segment: `""` at the root and for a path of one segment, `/relay` for `/relay/x`
/// (docs/spec/census.md#alias-test).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct EndpointKey {
    pub host: i32,
    pub scheme: Scheme,
    /// The port to dial, the default port of the scheme included.
    pub port: i32,
    pub parent: String,
}

impl EndpointKey {
    /// The key of `url`, whose host has the id `host`. The canonical path is `""` or `/` and segments, none empty.
    pub fn of_url(host: i32, url: &RelayUrl) -> EndpointKey {
        let parent = url.path().rsplit_once('/').map_or("", |(parent, _)| parent);
        EndpointKey {
            host,
            scheme: if url.tls() { Scheme::Wss } else { Scheme::Ws },
            port: i32::from(url.port()),
            parent: parent.to_owned(),
        }
    }

    fn of(e: &Endpoint) -> EndpointKey {
        EndpointKey {
            host: e.host,
            scheme: e.scheme,
            port: e.port,
            parent: e.parent.clone(),
        }
    }
}

/// By hand: `Scheme`, of lane store-schema, has no `Hash`.
impl Hash for EndpointKey {
    fn hash<H: Hasher>(&self, state: &mut H) {
        (self.host, self.scheme.as_str(), self.port, &self.parent).hash(state);
    }
}

/// One relay of the registry with the endpoint and parent path of its URL (`Store::relay_endpoints`).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RelayEndpoint {
    pub relay: Registered,
    /// `None` for a relay with no host row, an import pseudo relay, and for a stored URL that the URL rules refuse.
    pub key: Option<EndpointKey>,
    /// The `endpoint` row of `key`; `None` when that key has none.
    pub row: Option<Endpoint>,
    pub alias: AliasColumns,
}

/// The columns of a `relay` row that say when an alias test of it is due (docs/spec/census.md#alias-retest); the
/// times in Unix ms.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct AliasColumns {
    /// `alias_of` of a row in state `alias`.
    pub of: Option<RelayId>,
    /// The latest alias decision is the user's: only `relay alias` changes it again.
    pub operator: bool,
    pub at_ms: Option<i64>,
    pub recheck_ms: Option<i64>,
    pub state_ms: i64,
    /// Its health is `down`.
    pub down: bool,
    pub mentioned_ms: Option<i64>,
}

/// The relays of the host name `host`, `None` for all of them, in id order, and the `endpoint` rows of the hosts read.
/// Two statements: `Store::relay_endpoints`.
pub(crate) async fn endpoints(
    pg: &impl GenericClient,
    host: Option<&str>,
) -> Result<(Vec<RelayEndpoint>, HashMap<EndpointKey, Endpoint>), Error> {
    let at = "read the endpoint rows";
    let relays = pg
        .query(
            "SELECT r.id, r.url, r.network, r.state, r.host, \
               CASE WHEN r.state = 'alias' THEN r.alias_of END, coalesce(r.alias_method = 'operator', false), \
               floor(extract(epoch FROM r.alias_at) * 1000)::bigint, \
               floor(extract(epoch FROM r.recheck_at) * 1000)::bigint, \
               floor(extract(epoch FROM r.state_at) * 1000)::bigint, r.health = 'down', \
               floor(extract(epoch FROM r.last_mentioned_at) * 1000)::bigint \
             FROM relay r WHERE r.id >= 0 AND ($1::text IS NULL OR r.host = (SELECT id FROM host WHERE name = $1)) \
             ORDER BY r.id",
            &[&host],
        )
        .await
        .map_err(pg_error(at))?;
    let rows = pg
        .query(
            "SELECT host, scheme, port, parent, catch_all, catch_all_at, random_access, random_event, \
               random_doc_norm FROM endpoint \
             WHERE $1::text IS NULL OR host = (SELECT id FROM host WHERE name = $1)",
            &[&host],
        )
        .await
        .map_err(pg_error(at))?;
    let mut stored = HashMap::with_capacity(rows.len());
    let mut bad = 0_usize;
    for r in &rows {
        match endpoint_row(r).map_err(pg_error(at))? {
            Some(e) => {
                stored.insert(EndpointKey::of(&e), e);
            }
            None => bad += 1,
        }
    }
    if bad > 0 {
        tracing::warn!(
            rows = bad,
            "endpoint rows with catch_all true and no valid answers of the random path: read as none"
        );
    }
    let relays = relays
        .iter()
        .map(|r| {
            let id: i32 = r.try_get(0)?;
            let relay = Registered {
                id: RelayId(u32::try_from(id).unwrap_or(0)),
                url: r.try_get(1)?,
                network: r.try_get(2)?,
                state: r.try_get(3)?,
                host: host_id(r.try_get(4)?),
            };
            let key = endpoint_key(&relay);
            Ok(RelayEndpoint {
                row: key.as_ref().and_then(|k| stored.get(k)).cloned(),
                key,
                relay,
                alias: AliasColumns {
                    of: r
                        .try_get::<_, Option<i32>>(5)?
                        .and_then(|of| u32::try_from(of).ok())
                        .map(RelayId),
                    operator: r.try_get(6)?,
                    at_ms: r.try_get(7)?,
                    recheck_ms: r.try_get(8)?,
                    state_ms: r.try_get(9)?,
                    down: r.try_get(10)?,
                    mentioned_ms: r.try_get(11)?,
                },
            })
        })
        .collect::<Result<Vec<_>, tokio_postgres::Error>>()
        .map_err(pg_error(at))?;
    Ok((relays, stored))
}

/// The key of the endpoint and parent path of `relay`: its host row, and the scheme, the port and the path of its
/// stored URL read by the URL rules.
fn endpoint_key(relay: &Registered) -> Option<EndpointKey> {
    let host = i32::try_from(relay.host).ok().filter(|h| *h > 0)?;
    Some(EndpointKey::of_url(host, &canonical(&relay.url).ok()?))
}

/// One row of `endpoint` read back, in the columns of `Store::relay_endpoints`. `None` for a row with `catch_all` true
/// and no `random_access`, no `random_event`, or a `random_doc_norm` not of 32 bytes: no `Step1` holds it. With
/// `catch_all` not true the answers of the random path are not read, as the table keeps them NULL then.
fn endpoint_row(r: &tokio_postgres::Row) -> Result<Option<Endpoint>, tokio_postgres::Error> {
    let step1 = match r.try_get::<_, Option<bool>>(4)? {
        None => Step1::NoResult,
        Some(false) => Step1::ByPath,
        Some(true) => {
            let access: Option<String> = r.try_get(6)?;
            let event: Option<bool> = r.try_get(7)?;
            let doc_norm = match r.try_get::<_, Option<Vec<u8>>>(8)? {
                None => None,
                Some(d) => match <[u8; 32]>::try_from(d) {
                    Ok(d) => Some(d),
                    Err(_) => return Ok(None),
                },
            };
            let (Some(access), Some(event)) = (access, event) else {
                return Ok(None);
            };
            Step1::CatchAll(Random {
                access,
                event,
                doc_norm,
            })
        }
    };
    Ok(Some(Endpoint {
        host: r.try_get(0)?,
        scheme: r.try_get(1)?,
        port: r.try_get(2)?,
        parent: r.try_get(3)?,
        step1,
        catch_all_at: r.try_get(5)?,
    }))
}

/// Every relay of the registry in id order, without the import pseudo relays.
pub(crate) async fn registered(pg: &tokio_postgres::Client) -> Result<Vec<Registered>, Error> {
    let at = "read the registry";
    let sql = "SELECT id, url, network, state, host FROM relay WHERE id >= 0 ORDER BY id";
    let rows = pg.query(sql, &[]).await.map_err(pg_error(at))?;
    rows.iter()
        .map(|r| {
            let id: i32 = r.try_get(0).map_err(pg_error(at))?;
            Ok(Registered {
                id: RelayId(u32::try_from(id).unwrap_or(0)),
                url: r.try_get(1).map_err(pg_error(at))?,
                network: r.try_get(2).map_err(pg_error(at))?,
                state: r.try_get(3).map_err(pg_error(at))?,
                host: host_id(r.try_get(4).map_err(pg_error(at))?),
            })
        })
        .collect()
}

/// The host id of a `relay` row as its `relays` copy holds it (`Writer::copy_registry`): 0 for none, the host of an
/// import pseudo relay, and for an id below 0, which no `hosts` copy can name.
fn host_id(host: Option<i32>) -> u32 {
    host.and_then(|h| u32::try_from(h).ok()).unwrap_or(0)
}

text_enum! {
    /// The network of a registry row: `import` is the placeholder relay of imported data.
    Network {
        Clearnet = "clearnet",
        Tor = "tor",
        I2p = "i2p",
        Loki = "loki",
        Import = "import",
    }
}

text_enum! {
    /// The registry state (docs/spec/census.md#life-cycle).
    State {
        Active = "active",
        Dormant = "dormant",
        Alias = "alias",
        Blocked = "blocked",
    }
}

/// The result of a probe in `relay_status` (docs/spec/collect.md#class): `None` is a NULL, a field not known.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Probe {
    pub class: Option<Class>,
    pub probed_at: Option<SystemTime>,
    pub auth_required: Option<bool>,
    pub broad_filters_refused: Option<bool>,
    /// The kinds of the history requests that the relay took.
    pub history_filter: Option<relay_status::ReqFilter>,
}

/// A relay whose live socket waits on the failure ladder: the failures of its run, the time of its next attempt and the
/// reason of the last failure, `relay_status.attempts`, `next_attempt` and `last_error`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Backoff {
    pub attempts: u32,
    pub next: Option<SystemTime>,
    pub error: Option<String>,
}

/// The probe fields of one relay as stored, with its depth limit, the `created_at` below which history asks nothing
/// until the next probe.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Probed {
    pub relay: RelayId,
    pub probe: Probe,
    /// The count at which the relay cut an answer (`relay_status.page`).
    pub page: Option<u32>,
    pub depth_limit: Option<i64>,
    /// `None`: no wait of the ladder runs.
    pub backoff: Option<Backoff>,
}

/// The W of a lane: the highest `w` of its `batch` rows, not the `w` of its newest row: the first epoch after a restart
/// is sealed with W 0 when the producer has sent no watermark yet (`chain::lane`). W alone is that of the live lane;
/// that of the bulk lane is the watermark of history, which no live cursor may pass for.
pub(crate) async fn w_ms(
    pg: &tokio_postgres::Client,
    lane: Lane,
) -> Result<Option<i64>, tokio_postgres::Error> {
    pg.query_one(
        "SELECT (extract(epoch FROM max(w)) * 1000)::bigint FROM batch WHERE writer = $1",
        &[&lane.as_str()],
    )
    .await
    .map(|r| r.get(0))
}

/// The session ids of one writer: blocks of 1,000 from the sequence `session_id`, taken on the connection of the
/// writer (`Writer::session_ids`), so those of collect are taken only under the collect lock. The value `n` of the
/// sequence gives the ids `1000 n` to `1000 n + 999`, so ids are never reused while the sequence only grows.
pub struct SessionIds {
    pg: Arc<Mutex<Connection>>,
    next: u64,
    end: u64,
}

impl SessionIds {
    pub(crate) fn new(pg: Arc<Mutex<Connection>>) -> SessionIds {
        SessionIds {
            pg,
            next: 0,
            end: 0,
        }
    }

    pub async fn next(&mut self) -> Result<SessionId, Error> {
        if self.next == self.end {
            let mut pg = self.pg.lock().await;
            let taken = pg
                .client()
                .await?
                .query_one("SELECT nextval('session_id')", &[])
                .await;
            let n: i64 = match taken {
                Ok(row) => row.get(0),
                Err(e) => {
                    // The backend can be gone before the client sees the end: the next block opens a new connection.
                    pg.reset();
                    return Err(pg_error("take a block of session ids")(e));
                }
            };
            self.next = u64::try_from(n).unwrap_or(0).saturating_mul(SESSION_BLOCK);
            self.end = self.next.saturating_add(SESSION_BLOCK);
        }
        let id = SessionId(self.next);
        self.next += 1;
        Ok(id)
    }
}

/// The collect lock, held by the connection that `Store::collect_writers` gives to the live lane.
#[must_use = "the collect lock is released when it drops"]
pub struct CollectLock(pub(crate) Connection);

impl CollectLock {
    /// The connection of the bulk lane, not open yet. It holds the lock beside the one of the live lane, under the same
    /// fence token, so another writer waits for both.
    pub(crate) fn beside(&self) -> Connection {
        let held = self.0.lock.as_ref().map(|live| Held {
            lane: Lane::Bulk,
            last: None,
            token: live.token.clone(),
            fenced: false,
        });
        Connection::new(self.0.config.clone(), held)
    }
}

/// A `Connection` that calls take one at a time. A call reads the count of its connect timeouts before it waits, so a
/// connect that timed out while it waited is its answer too (`Timeouts`).
pub(crate) struct Slot {
    connection: Mutex<Connection>,
    timeouts: Arc<Timeouts>,
}

impl Slot {
    pub(crate) fn new(connection: Connection) -> Slot {
        Slot {
            timeouts: Arc::clone(&connection.timeouts),
            connection: Mutex::new(connection),
        }
    }

    /// The connection, and the count of `Timeouts` before this call waited for it.
    pub(crate) async fn lock(&self) -> (tokio::sync::MutexGuard<'_, Connection>, u64) {
        let seen = self.timeouts.seen();
        (self.connection.lock().await, seen)
    }
}

/// A PostgreSQL connection of its own, opened again on the first request after it ended or after `reset`. With the
/// collect lock, each new connection takes the lock and checks the collect fence before it serves a request: no
/// request runs on a connection without the lock, an epoch transaction commits only while its session holds the lock
/// (docs/spec/collect.md#role), and no request runs after a prune or another collect replaced the token while this
/// writer had no session (docs/spec/collect.md#collect-fence).
pub(crate) struct Connection {
    config: tokio_postgres::Config,
    client: Option<Client>,
    /// How the connection of `client`, or of the last one, ended.
    ended: Option<Ended>,
    /// Shared with the `Slot` of this connection, which reads the count before a call waits.
    timeouts: Arc<Timeouts>,
    /// `Some` with the collect lock.
    lock: Option<Held>,
}

/// What a lane of the writer of collect keeps of its takes of the collect lock. Each lane has a session, and the two
/// hold the lock in shared mode, so a session that ends frees it for nobody while the other one lives. The first take
/// of a writer is exclusive: no session of another writer is there. Each session also holds the lock of its lane, which
/// it waits for when its last backend still ends.
pub(crate) struct Held {
    lane: Lane,
    /// The backend that took the lock last; `None` before the first take.
    last: Option<Backend>,
    /// The token of the collect fence that the first take of the writer wrote, `None` before it; each later take, of
    /// either lane, compares.
    token: Option<String>,
    /// A take found another token: every later request is `CollectFenced`, with no new session.
    fenced: bool,
}

impl Held {
    /// The live lane of a new writer: its connection takes the lock first.
    fn first() -> Held {
        Held {
            lane: Lane::Live,
            last: None,
            token: None,
            fenced: false,
        }
    }

    /// Takes the locks of the lane on its new session `client`, and checks the fence.
    async fn hold(&mut self, client: &Client) -> Result<(), Error> {
        if let Some(token) = self.token.as_deref() {
            // The lock of the lane last: a lane that another collect fenced never has it, so the session that this
            // collect opens for the same lane finds it free.
            share(client, false).await?;
            fence(client, Some(token)).await?;
            self.last = Some(take(client, self.lane, self.last, false).await?);
            return Ok(());
        }
        // Kept before the rest: after an error below, this backend can still hold the locks while it ends, and the next
        // take waits for it as for its own.
        self.last = Some(take(client, self.lane, self.last, true).await?);
        share(client, true).await?;
        let token = fence(client, None).await?;
        // The first take of this writer clears the clean-stop mark, before the request that opened the connection: from
        // now on this writer can write rows, so the day closure must not take collect as stopped
        // (docs/spec/statistics.md#clean-stop). The token is kept only after the clear, so a clear that failed is tried
        // again, with a new token, at the next take.
        collect_stop::write(client, false).await?;
        keep_share(client).await?;
        self.token = Some(token);
        Ok(())
    }
}

/// One backend of PostgreSQL. The pid alone is not enough: after a restart, the pids are given again from the start.
/// `start` is `None` for a backend of another user: `pg_stat_activity` hides it, and such a backend is never this
/// writer's.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct Backend {
    pid: i32,
    start: Option<SystemTime>,
}

impl Connection {
    /// `lock`: the lane of the writer of collect that the connection is of; `None` for one without the collect lock.
    pub(crate) fn new(config: tokio_postgres::Config, lock: Option<Held>) -> Connection {
        Connection {
            config,
            client: None,
            ended: None,
            timeouts: Arc::default(),
            lock,
        }
    }

    /// A connection without the collect lock, on the session that `reach::postgres` opened.
    pub(crate) fn opened(
        config: tokio_postgres::Config,
        (client, ended): (Client, Ended),
    ) -> Connection {
        Connection {
            client: Some(client),
            ended: Some(ended),
            ..Connection::new(config, None)
        }
    }

    /// The open connection, or a new one.
    pub(crate) async fn client(&mut self) -> Result<&mut Client, Error> {
        let client = self.take_client(self.timeouts.seen()).await?;
        Ok(self.client.insert(client))
    }

    /// Runs `call` on the open connection, or on a new one; after an end of the connection in the call, runs it once
    /// more on a new connection when `again` allows it (`Again`). `seen`: the count of `Timeouts` before the call waited
    /// for this connection; a connect that timed out since then is the answer of the call. `call` takes the client and
    /// gives it back with its result, so it can hold a transaction and its future stays `Send`. A call dropped before
    /// its end drops the client, and the next call opens a new connection. The old one does not close at once:
    /// `tokio-postgres` first reads the answers of the queries already sent, so a query that runs goes on to its end;
    /// then the connection closes, and PostgreSQL rolls back what the call left open.
    pub(crate) async fn run<T, F, Fut>(
        &mut self,
        again: Again,
        seen: u64,
        call: F,
    ) -> Result<T, Error>
    where
        F: Fn(Client) -> Fut,
        Fut: Future<Output = (Client, Result<T, Error>)>,
    {
        let (client, done) = call(self.take_quiet(again, seen).await?).await;
        self.put_client(client);
        match done {
            Err(e) if self.again(again, &e).await => {
                self.reset();
                let (client, done) = call(self.take_quiet(again, seen).await?).await;
                self.put_client(client);
                done
            }
            done => done,
        }
    }

    /// The client for a call: for `Again::Unless`, one on which no request of an earlier call waits for its answer.
    /// Every statement sent as text is a prepared statement whose Close `tokio-postgres` sends with no wait when it
    /// drops, so each call leaves one; a session that ends while it waits is not `Ended::idle`, and a count that failed
    /// with "closed" there would not run again though it never went out (#2014). One Sync reads every earlier answer,
    /// as PostgreSQL answers in order: one round trip more for each call that counts. A Sync that fails ends that
    /// connection before the call sent anything, so the call takes a new one.
    async fn take_quiet(&mut self, again: Again, seen: u64) -> Result<Client, Error> {
        let client = self.take_client(seen).await?;
        if again == Again::Always || client.check_connection().await.is_ok() {
            return Ok(client);
        }
        drop(client);
        self.open(seen).await
    }

    /// Whether a call that failed with `e` on the last connection runs again on a new one (`Again::after`).
    async fn again(&self, again: Again, e: &Error) -> bool {
        match &self.ended {
            Some(ended) => again.after(e, ended).await,
            None => false,
        }
    }

    /// Sets the clean-stop mark: the chain of collect calls it once it ends normally, after its last acknowledged
    /// epoch (docs/spec/statistics.md#clean-stop). It runs as every request of the writer, on a session that holds the
    /// collect lock and has passed the fence, with `limit`, the limit of an epoch transaction, as its
    /// `statement_timeout`. A connection without the collect lock (census, an import) writes no mark.
    pub(crate) async fn mark_clean(&mut self, limit: std::time::Duration) -> Result<(), Error> {
        if self.lock.is_none() {
            return Ok(());
        }
        let seen = self.timeouts.seen();
        self.run(Again::Always, seen, |mut c| async move {
            let done = async {
                let at = "set the clean-stop mark";
                let tx = c.transaction().await.map_err(pg_error(at))?;
                tx.batch_execute(&format!(
                    "SET LOCAL statement_timeout = {}",
                    limit.as_millis()
                ))
                .await
                .map_err(pg_error(at))?;
                collect_stop::write(&tx, true).await?;
                tx.commit().await.map_err(pg_error(at))
            }
            .await;
            (c, done)
        })
        .await
    }

    /// Closes the connection after a failed or timed-out request: the next request opens a new one.
    pub(crate) fn reset(&mut self) {
        self.client = None;
    }

    /// The open connection, or a new one, taken out for one transaction. A caller that drops it before `put` (an
    /// error, a cancel) closes it, and PostgreSQL rolls its transaction back: no later request runs inside it.
    async fn take_client(&mut self, seen: u64) -> Result<Client, Error> {
        match self.client.take() {
            Some(c) if !c.is_closed() => Ok(c),
            _ => self.open(seen).await,
        }
    }

    fn put_client(&mut self, client: Client) {
        self.client = Some(client);
    }

    async fn open(&mut self, seen: u64) -> Result<Client, Error> {
        if self.lock.as_ref().is_some_and(|held| held.fenced) {
            return Err(Error::CollectFenced);
        }
        let (client, ended) = self.timeouts.connect(seen, &self.config).await?;
        self.ended = Some(ended);
        if let Some(held) = &mut self.lock {
            let again = held.last.is_some();
            if let Err(e) = held.hold(&client).await {
                held.fenced = matches!(e, Error::CollectFenced);
                // The locks are free when the error returns, not when PostgreSQL sees the end of the dropped client.
                // On a session that has ended the unlock fails, and the end frees them.
                let _ = client
                    .batch_execute("SELECT pg_advisory_unlock_all()")
                    .await;
                return Err(e);
            }
            if again {
                tracing::info!("the collect lock is held again, on a new connection");
            }
        }
        Ok(client)
    }
}

/// The check of the collect fence on a session that holds the collect lock, in statements of their own after the take,
/// so they read what was committed before the lock was granted (docs/spec/collect.md#collect-fence). The first take of
/// a writer (`kept` `None`) writes a new token, which fences every earlier writer; a later take reads the token and is
/// `CollectFenced` when it is not the kept one. Gives the token to keep.
async fn fence(client: &Client, kept: Option<&str>) -> Result<String, Error> {
    let Some(kept) = kept else {
        return collect_fence::replace(client).await;
    };
    let token = collect_fence::read(client).await?;
    if token == kept {
        Ok(token)
    } else {
        Err(Error::CollectFenced)
    }
}

/// Takes the lock of `lane` on `client`; `last` is the backend that held it for this writer before. That backend can
/// still hold it while it ends (it ends at the latest when a statement of it reaches `statement_timeout`): its end is
/// waited for, up to `LOCK_WAIT_MS`, in PostgreSQL. A hold by any other backend is `CollectLocked` for the `first`
/// session of a writer. A later one waits for it too: it has the collect lock and the token of its writer, so nobody
/// keeps the lane against it, and the holder is a collect that starts, finds the collect lock held and goes.
async fn take(
    client: &Client,
    lane: Lane,
    last: Option<Backend>,
    first: bool,
) -> Result<Backend, Error> {
    let at = "take the collect lock";
    let key = Key::lane(lane);
    let row = client
        .query_one(
            &format!(
                "SELECT pg_try_advisory_lock({}), pid, backend_start FROM pg_stat_activity WHERE pid = pg_backend_pid()",
                key.sql()
            ),
            &[],
        )
        .await
        .map_err(pg_error(at))?;
    let own = Backend {
        pid: row.get(1),
        start: row.get(2),
    };
    if row.get(0) {
        return Ok(own);
    }
    let holder = client
        .query_opt(
            &format!(
                "SELECT a.pid, a.backend_start FROM pg_stat_activity a WHERE a.pid IN (SELECT l.pid FROM {})",
                lock::holders_sql(key.sql())
            ),
            &[],
        )
        .await
        .map_err(pg_error(at))?
        .map(|r| Backend {
            pid: r.get(0),
            start: r.get(1),
        });
    if first && holder.is_some() && holder != last {
        return Err(Error::CollectLocked);
    }
    // The last backend of this writer, none (released between the two reads), or, for a later session, a start that
    // goes. A lock taken in a transaction is held by the session after the COMMIT. When another process takes the lock
    // first, this wait of a first session ends with the lock timeout, and its next try names that holder.
    client
        .batch_execute(&format!(
            "BEGIN; SET LOCAL lock_timeout = {LOCK_WAIT_MS}; SELECT pg_advisory_lock({}); COMMIT",
            key.sql()
        ))
        .await
        .map_err(pg_error(at))?;
    Ok(own)
}

/// Takes the collect lock on `client` with no wait: the `first` session of a writer alone, so no session of another
/// writer has it; a later one beside the other lane. `CollectLocked` when it is held against that.
async fn share(client: &Client, first: bool) -> Result<(), Error> {
    let mode = if first { "" } else { "_shared" };
    let taken: bool = client
        .query_one(
            &format!("SELECT pg_try_advisory_lock{mode}({})", Key::COLLECT.sql()),
            &[],
        )
        .await
        .map_err(pg_error("take the collect lock"))?
        .get(0);
    if taken {
        Ok(())
    } else {
        Err(Error::CollectLocked)
    }
}

/// The first session of a writer keeps the collect lock in shared mode, so the session of the other lane can join. Both
/// steps are in one statement: the lock is never free between them.
async fn keep_share(client: &Client) -> Result<(), Error> {
    let key = Key::COLLECT;
    let key = key.sql();
    client
        .batch_execute(&format!(
            "SELECT pg_advisory_lock_shared({key}), pg_advisory_unlock({key})"
        ))
        .await
        .map_err(pg_error("share the collect lock"))
}

/// The `wanted` keys of one epoch transaction, in statements of this many: 18 kB of parameters, and at about 1 ms a
/// key on the PostgreSQL share of staging with 5,000,000 rows (measured, #1782) a statement ends in about 0.5 s.
const WANTED_STATEMENT_KEYS: usize = 500;
/// The runs of one statement of `Store::unwant` when PostgreSQL ends each run to break a deadlock. After the rollback
/// of the statement the epoch transaction goes on to its end, and the next run waits for it. A further deadlock of
/// the same statement needs a later epoch transaction with keys of the statement in the other order: the third is an
/// error of the call.
const UNWANT_TRIES: u32 = 3;
/// An epoch transaction sends no `wanted` statement after its first once it is this old, in milliseconds of the chain's
/// clock: with the last statement, the rest of the transaction and its COMMIT it ends inside the limit of
/// `statement_timeout` and of the writer's wait, at least 5 s (`writer::COMMIT_FLOOR`). The keys that it does not
/// reach wait for the next epoch transactions (docs/spec/flow.md#epoch, step 5).
const WANTED_BUDGET_MS: i64 = 1_500;

/// The last epoch transaction that a writer sent: its epoch, its transaction id, and the `wanted` keys that it deleted.
pub(crate) struct Sent {
    epoch: u64,
    xid: String,
    deleted: usize,
}

/// The `wanted` keys that the transaction of `epoch` deletes: first `left`, the keys that the transactions of earlier
/// epochs did not reach, oldest first; then the keys of the bodies that arrived by this epoch, by relay.
pub(crate) fn wanted_keys(left: &[wanted::Key], epoch: &Epoch) -> Result<Vec<wanted::Key>, Error> {
    let mut keys = left.to_vec();
    for (&relay, ids) in epoch.arrived() {
        let relay = relay_key(relay)?;
        keys.extend(ids.iter().map(|id| wanted::Key { id: id.0, relay }));
    }
    Ok(keys)
}

/// The transaction of an epoch, with `limit` as the `statement_timeout` of each statement, the limit of the writer's
/// wait for the whole (docs/spec/flow.md#commit-limit): its `batch` row with W, then the cursor positions and `pinned`
/// times that moved, the first of `wanted`, the keys whose bodies arrived (docs/spec/flow.md#epoch, step 5), the insert
/// days of the skipped locators in `marks`, marked since the seal of the epoch, the counts of `seen`, the `richer` rows
/// of stored ids that a rebuilt table has not read, and the deletes of the `epoch_journal` and `open_epoch` rows of the
/// epoch. Returns how many keys of `wanted` it deleted: in statements of `WANTED_STATEMENT_KEYS`, the first one always
/// and the next ones while the transaction is younger than `WANTED_BUDGET_MS` on `clock`. `sent` is the last
/// transaction sent before this one. When that transaction is of this epoch and committed, its answer was lost (or the
/// epoch is sent again after its ack): only the journal row, which a send after the ack wrote again, is deleted, and
/// the keys that it deleted are returned. Any other `batch` row of this epoch number, of another writer, makes the
/// INSERT fail: it never confirms this epoch. On both paths a journal row of this epoch number that this writer did not
/// write is `CollectLocked` (`end_journal`), and the transaction is not committed. `limit` is a whole number of
/// milliseconds (`writer::commit_limit`), the unit of `statement_timeout`: the server gets the limit of the writer.
#[allow(clippy::too_many_arguments, reason = "the parts of one transaction")]
pub(crate) async fn commit_epoch(
    pg: &tokio_postgres::Client,
    clock: &dyn Clock,
    limit: std::time::Duration,
    lane: Lane,
    ack: &Ack,
    epoch: &Epoch,
    journal: Option<&epoch_journal::Held>,
    wanted: &[wanted::Key],
    marks: &[(Locator, u16)],
    repeated: &[(repeats::Table, i32, u64)],
    added: &seen::Added,
    richer: &BTreeMap<u16, u64>,
    sent: &mut Option<Sent>,
) -> Result<usize, Error> {
    let at = "epoch transaction";
    if let Some(last) = sent.as_ref()
        && last.epoch == ack.epoch
    {
        let status: Option<String> = pg
            .query_one("SELECT pg_xact_status($1::text::xid8)", &[&last.xid])
            .await
            .map_err(pg_error(at))?
            .get(0);
        if status.as_deref() == Some("committed") {
            let deleted = last.deleted;
            return end_journal(pg, epoch, journal).await.map(|()| deleted);
        }
    }
    let begun = clock.now_ms();
    pg.batch_execute(&format!(
        "BEGIN; SET LOCAL statement_timeout = {}",
        limit.as_millis()
    ))
    .await
    .map_err(pg_error(at))?;
    let xid = batch::add(
        pg,
        BodyWriter::Collect(lane),
        ack.epoch,
        ack.w_ms,
        epoch.ins(),
        ack.rows,
        u64::from(ack.chain_ms),
    )
    .await?;
    // Kept before COMMIT is sent: an answer lost after it must still find this transaction.
    let sent = sent.insert(Sent {
        epoch: ack.epoch,
        xid,
        deleted: 0,
    });
    // One statement per column: a move writes only what it changes, and a cursor with no row gets one.
    let (mut pos, mut pinned) = (Moves::default(), Moves::default());
    for (&relay, m) in epoch.cursors() {
        let key = relay_key(relay)?;
        for (column, change) in [(&mut pos, m.pos), (&mut pinned, m.pinned)] {
            match change {
                Change::Keep => {}
                Change::Set(t) => column.push(key, Some(t)),
                Change::Clear => column.push(key, None),
            }
        }
    }
    for (column, moves) in [("pos", pos), ("pinned", pinned)] {
        if moves.relay.is_empty() {
            continue;
        }
        pg.execute(
            &format!(
                "INSERT INTO cursor (relay, {column}) \
                 SELECT * FROM unnest($1::integer[], $2::bigint[]) \
                 ON CONFLICT (relay) DO UPDATE SET {column} = EXCLUDED.{column}"
            ),
            &[&moves.relay, &moves.value],
        )
        .await
        .map_err(pg_error(at))?;
    }
    // Bounded statements, each in key order: no statement holds a large array, and each key is one descent of the
    // primary key, where one statement of 300,000 keys hashed the whole table in a backend of 68 MB (#1782). The first
    // statement goes whatever the time: a slow engine still deletes keys, so the keys that wait go down.
    let mut deleted = 0;
    for part in wanted.chunks(WANTED_STATEMENT_KEYS) {
        if deleted > 0 && clock.now_ms() - begun >= WANTED_BUDGET_MS {
            break;
        }
        let mut part = part.to_vec();
        part.sort_unstable();
        wanted::delete_in(pg, &part).await?;
        deleted += part.len();
    }
    sent.deleted = deleted;
    seen::add(pg, lane, added).await?;
    // A journal row exists exactly while its epoch is not acknowledged (docs/spec/flow.md#epoch, step 5).
    end_journal(pg, epoch, journal).await?;
    open_epoch::acknowledged(pg, ack.epoch).await?;
    // Last, the rows that the other lane writes too: it waits for one of them no longer than this COMMIT takes.
    for &(table, ins) in marks {
        marked_day::mark(pg, table, i32::from(ins), epoch.sealed_at()).await?;
    }
    // In the transaction of W: the rows count once, with the epoch that wrote them (docs/spec/data.md#compaction,
    // docs/spec/statistics.md#level-raise, rule 4).
    for &(tbl, part, rows) in repeated {
        repeats::add(pg, tbl, part, rows).await?;
    }
    level_raise::add_late(pg, richer).await?;
    pg.batch_execute("COMMIT").await.map_err(pg_error(at))?;
    Ok(deleted)
}

/// Deletes `journal`, the rows that this writer wrote for `epoch`, none for an epoch with neither entry nor sample. Any other row of that epoch number is `CollectLocked` and stays: another writer took
/// the lock after this one opened, or while the connection of this one was down between two tries, and only the
/// completion of collect may take its row (the caller ends the transaction that is open).
async fn end_journal(
    pg: &tokio_postgres::Client,
    epoch: &Epoch,
    journal: Option<&epoch_journal::Held>,
) -> Result<(), Error> {
    let own = match journal {
        None => epoch_journal::absent(pg, epoch.number()).await?,
        Some(held) => epoch_journal::delete(pg, held).await?,
    };
    if own {
        Ok(())
    } else {
        Err(Error::CollectLocked)
    }
}

/// The cursor changes of one column, as the arrays of one `unnest`.
#[derive(Default)]
struct Moves {
    relay: Vec<i32>,
    value: Vec<Option<i64>>,
}

impl Moves {
    fn push(&mut self, relay: i32, value: Option<i64>) {
        self.relay.push(relay);
        self.value.push(value);
    }
}

const WANTED_READ: &str = "read wanted rows";

/// One row of `SELECT id, relay, at, attempts, job FROM wanted`; `None` for a row of a refetch, and for an id that is
/// not 32 bytes: the reads skip such rows here, never in their statements (#1931).
fn wanted_row(r: &tokio_postgres::Row) -> Result<Option<wanted::Wanted>, Error> {
    let job: Option<i64> = r.try_get(4).map_err(pg_error(WANTED_READ))?;
    if job.is_some() {
        return Ok(None);
    }
    wanted_columns(r)
}

/// The id, the relay, the time and the attempts of a row; `None` for an id that is not 32 bytes.
fn wanted_columns(r: &tokio_postgres::Row) -> Result<Option<wanted::Wanted>, Error> {
    let id: Vec<u8> = r.try_get(0).map_err(pg_error(WANTED_READ))?;
    let Ok(id) = <[u8; 32]>::try_from(id) else {
        return Ok(None);
    };
    Ok(Some(wanted::Wanted {
        key: wanted::Key {
            id,
            relay: r.try_get(1).map_err(pg_error(WANTED_READ))?,
        },
        at: r.try_get(2).map_err(pg_error(WANTED_READ))?,
        attempts: r.try_get(3).map_err(pg_error(WANTED_READ))?,
    }))
}

/// Whether PostgreSQL ended the statement of `e` to break a deadlock (40P01): it rolled the statement back whole.
pub(crate) fn deadlock(e: &Error) -> bool {
    matches!(e, Error::Postgres { source, .. }
        if source.code() == Some(&tokio_postgres::error::SqlState::T_R_DEADLOCK_DETECTED))
}

pub(crate) fn relay_key(relay: RelayId) -> Result<i32, Error> {
    i32::try_from(relay.0).map_err(|_| Error::NoRelay { relay: relay.0 })
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used, clippy::panic)]

    use super::*;
    use crate::testkit::TempDb;

    async fn connect(db: &TempDb) -> Client {
        let (client, connection) = db
            .store()
            .pg_config
            .connect(tokio_postgres::NoTls)
            .await
            .unwrap();
        tokio::spawn(connection);
        client
    }

    // Property: a new connection of a lane of the writer of collect finds the lock of its lane held. By the last
    // backend of this writer (same pid and same start), the take waits for its release and then holds the lock; by a
    // backend with the same pid and another start (a pid given again after a PostgreSQL restart), or with no last
    // backend, it is `CollectLocked` at once. Source of truth: the pid and `backend_start` of the test connection that
    // holds the lock (`pg_advisory_lock`), and `pg_locks`, where the waiting take is an advisory lock not granted.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn take_waits_only_for_its_last_backend() {
        let db = TempDb::new().await;
        let pg = db.postgres();
        let key = Key::lane(Lane::Live);
        let key = key.sql();
        pg.execute(&format!("SELECT pg_advisory_lock({key})"), &[])
            .await
            .unwrap();
        let row = pg
            .query_one(
                "SELECT pid, backend_start FROM pg_stat_activity WHERE pid = pg_backend_pid()",
                &[],
            )
            .await
            .unwrap();
        let last = Backend {
            pid: row.get(0),
            start: row.get(1),
        };
        let reused = Backend {
            start: last
                .start
                .map(|t| t - std::time::Duration::from_secs(3_600)),
            ..last
        };
        let client = connect(&db).await;
        assert!(matches!(
            take(&client, Lane::Live, Some(reused), true).await,
            Err(Error::CollectLocked)
        ));
        assert!(matches!(
            take(&client, Lane::Live, None, true).await,
            Err(Error::CollectLocked)
        ));

        // The task gives the client back: the lock lives as long as its connection.
        let waiting = tokio::spawn(async move {
            let taken = take(&client, Lane::Live, Some(last), true)
                .await
                .map(|b| b.pid);
            (taken, client)
        });
        let not_granted = "SELECT count(*) FROM pg_locks WHERE locktype = 'advisory' AND NOT granted \
                           AND database = (SELECT oid FROM pg_database WHERE datname = current_database())";
        while pg
            .query_one(not_granted, &[])
            .await
            .unwrap()
            .get::<_, i64>(0)
            == 0
        {
            assert!(!waiting.is_finished(), "{:?}", waiting.await.unwrap().0);
        }
        pg.execute(&format!("SELECT pg_advisory_unlock({key})"), &[])
            .await
            .unwrap();
        let (taken, _client) = waiting.await.unwrap();
        let taker = taken.unwrap();
        assert_ne!(taker, last.pid);
        let holder: i32 = pg
            .query_one(
                "SELECT pid FROM pg_locks WHERE locktype = 'advisory' AND granted AND objsubid = 1 \
                 AND database = (SELECT oid FROM pg_database WHERE datname = current_database())",
                &[],
            )
            .await
            .unwrap()
            .get(0);
        assert_eq!(holder, taker);
    }
}
