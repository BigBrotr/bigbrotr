//! `bigbrotr reconcile`: the coordination in PostgreSQL computed again from the record in ClickHouse
//! (docs/spec/cli.md#short-commands, docs/spec/collect.md#start-stop-crash, docs/spec/data.md#write-chain). Three
//! steps, each idempotent, none deletes a row. collect's start repair calls `cursors` alone, for every relay.

use std::collections::{HashMap, HashSet};

use bigbrotr_core::RelayId;
use bigbrotr_core::url::canonical;
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

use crate::writer::Stream;
use crate::{Error, Store, ch_error, pg_error};

/// The three steps, in the order of docs/spec/cli.md#short-commands. The sequences go last: the copied relay and host
/// rows keep their ids, so the sequences must then move above them.
pub async fn run(store: &Store) -> Result<ReconcileDoc, Error> {
    let moved = cursors(store, None).await?;
    let copied = relays(store).await?;
    let sequences = sequences(store).await?;
    Ok(ReconcileDoc {
        format: ReconcileFormat::V1,
        ok: true,
        cursors: CursorsDone {
            checked: moved.checked,
            moved_back: u64::try_from(moved.back.len()).unwrap_or(u64::MAX),
        },
        relays: copied,
        sequences,
    })
}

/// A cursor that claimed more than the record proves, and where it went.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct CursorBack {
    pub relay: RelayId,
    pub stream: Stream,
    pub from: i64,
    /// `None`: nothing proves any progress, so the cursor is as before its first move.
    pub to: Option<i64>,
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Moved {
    /// The cursors with a position, of the relays asked.
    pub checked: u64,
    pub back: Vec<CursorBack>,
}

/// Moves each cursor of `relays` (every relay with `None`) that claims more than the record proves (`beyond`) back to
/// what it proves; never forward. Each move is logged.
pub async fn cursors(store: &Store, relays: Option<&[RelayId]>) -> Result<Moved, Error> {
    // collect's start repair calls this with no command around it.
    let pg = super::open_postgres(store).await?;
    let asked: Option<Vec<i32>> =
        relays.map(|r| r.iter().filter_map(|r| i32::try_from(r.0).ok()).collect());
    let rows = pg
        .query(
            "SELECT relay, stream, pos FROM cursor \
             WHERE pos IS NOT NULL AND ($1::integer[] IS NULL OR relay = ANY($1)) ORDER BY relay, stream",
            &[&asked],
        )
        .await
        .map_err(pg_error("read the cursors"))?;
    // After the cursors: a live cursor moves in the transaction that moves W, and W only grows.
    let w: Option<i64> = pg
        .query_one(
            "SELECT (extract(epoch FROM max(w)) * 1000)::bigint FROM batch WHERE writer = 'collect'",
            &[],
        )
        .await
        .map_err(pg_error("read W"))?
        .get(0);
    let held: Vec<Cursor> = rows
        .iter()
        .filter_map(|r| Cursor::of(r.get(0), r.get(1), r.get(2)))
        .collect();
    let back = beyond(store, &held, w).await?;

    let mut moved = Vec::with_capacity(back.len());
    for b in back {
        let relay = i32::try_from(b.relay.0).unwrap_or(i32::MAX);
        // Only from the position read: a cursor that collect moved since then keeps its new place.
        let n = pg
            .execute(
                "UPDATE cursor SET pos = $3 WHERE relay = $1 AND stream = $2 AND pos = $4",
                &[&relay, &b.stream.as_str(), &b.to, &b.from],
            )
            .await
            .map_err(pg_error("move a cursor back"))?;
        if n == 1 {
            tracing::info!(relay = b.relay.0, stream = b.stream.as_str(), from = b.from, to = ?b.to,
                "cursor moved back: the sessions prove less");
            moved.push(b);
        }
    }
    Ok(Moved {
        checked: u64::try_from(rows.len()).unwrap_or(u64::MAX),
        back: moved,
    })
}

/// A cursor with a position, as PostgreSQL holds it.
#[derive(Clone, Copy, Debug)]
pub(super) struct Cursor {
    relay: RelayId,
    stream: Stream,
    pos: i64,
}

impl Cursor {
    /// The columns `relay`, `stream` and `pos` of its row.
    pub(super) fn of(relay: i32, stream: &str, pos: i64) -> Option<Cursor> {
        Some(Cursor {
            relay: RelayId(u32::try_from(relay).ok()?),
            stream: match stream {
                "history" => Stream::History,
                _ => Stream::Live,
            },
            pos,
        })
    }
}

/// The history cursors per read of `beyond`. Their relays and positions go in the query text, which the engine takes
/// up to 262,144 bytes (`max_query_size`); a cursor takes at most 43 bytes, so 4,096 take at most 176,128.
const CURSORS_READ: usize = 4_096;

/// The cursors of `cursors` that claim more than the record proves, each with the place that it proves: the one rule of
/// `cursors`, which moves them, and of `doctor`, which counts them (docs/spec/collect.md#start-stop-crash, step 3.1). A
/// history cursor is the oldest `created_at` that the walk reached, and a walk goes from newest to oldest. It holds
/// when the written window `[t_from, t_to)` of a closed `req` or `neg` session of its relay holds it: that window is
/// exactly what the session covers (docs/spec/data.md#sessions), and a cursor move goes out with the final row of its
/// session, at its `t_from`. Otherwise it goes up to the nearest `t_from` above it, or to no position when no window is
/// above it. A live cursor holds at or below `w`, the W of the newest `batch` row of collect (docs/spec/flow.md#epoch);
/// `None`: nothing was acknowledged, and no live cursor holds. The sessions are read here, after the cursors: a history
/// cursor moves only once its final session row is written.
pub(super) async fn beyond(
    store: &Store,
    cursors: &[Cursor],
    w: Option<i64>,
) -> Result<Vec<CursorBack>, Error> {
    let (history, live): (Vec<Cursor>, Vec<Cursor>) =
        cursors.iter().partition(|c| c.stream == Stream::History);
    let mut back = Vec::new();
    let mut push = |c: Cursor, to: Option<i64>| {
        back.push(CursorBack {
            relay: c.relay,
            stream: c.stream,
            from: c.pos,
            to,
        });
    };
    for part in history.chunks(CURSORS_READ) {
        let (ids, positions): (Vec<u32>, Vec<i64>) =
            part.iter().map(|c| (c.relay.0, c.pos)).unzip();
        // Per relay: whether a window holds the cursor, and the nearest t_from above it.
        let proofs: HashMap<u32, (u8, u64, u64)> = store
            .clickhouse()
            .query(
                "SELECT relay, max(t_from <= p AND p < t_to), countIf(t_from > p), minIf(t_from, t_from > p) \
                 FROM (SELECT relay, t_from, t_to, \
                         transform(relay, CAST(? AS Array(UInt32)), CAST(? AS Array(Int64)), toInt64(0)) AS p \
                       FROM sessions FINAL \
                       WHERE relay IN ? AND method IN ('req', 'neg') AND status != 'open' AND t_from < t_to) \
                 GROUP BY relay",
            )
            .bind(&ids)
            .bind(&positions)
            .bind(&ids)
            .fetch_all::<(u32, u8, u64, u64)>()
            .await
            .map_err(ch_error("read the windows of the history sessions"))?
            .into_iter()
            .map(|(relay, holds, above, nearest)| (relay, (holds, above, nearest)))
            .collect();
        for &c in part {
            match proofs.get(&c.relay.0) {
                Some((1, _, _)) => {}
                Some(&(_, above, nearest)) if above > 0 => push(c, i64::try_from(nearest).ok()),
                _ => push(c, None),
            }
        }
    }
    for c in live {
        if w.is_none_or(|w| c.pos > w) {
            push(c, w);
        }
    }
    Ok(back)
}

/// The relay rows copied between the engines.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, JsonSchema)]
pub struct Copied {
    /// Registry rows of PostgreSQL that had no copy in the ClickHouse table `relays`.
    pub to_clickhouse: u64,
    /// Copies in `relays` that had no registry row in PostgreSQL, inserted with their `id`.
    pub to_postgres: u64,
    /// The ids of copies not inserted into PostgreSQL: their URL or their host has another id there. No relay row is
    /// written for them.
    pub conflicts: Vec<u32>,
}

/// One row of the ClickHouse table `relays` (migrations/clickhouse/0001_record.sql), read and written.
#[derive(Clone, Debug, PartialEq, Eq, clickhouse::Row, Serialize, Deserialize)]
struct RelayCopy {
    id: u32,
    url: String,
    network: i8,
    host: u32,
    norm_version: u8,
    secret_path: u8,
    discovered_at: i64,
    discovered_source: String,
}

/// The values of the `Enum8` column `relays.network` and the words of `relay.network`.
const NETWORKS: [(&str, i8); 5] = [
    ("clearnet", 1),
    ("tor", 2),
    ("i2p", 3),
    ("loki", 4),
    ("import", 5),
];

/// Copies each relay row that one engine holds and the other does not, by `id`, with its URL and identity columns
/// (docs/spec/data.md#write-chain). A relay row rebuilt in PostgreSQL is `active` from now: the copy holds no state,
/// and the states of `relay_state_log` are not read. Its host row is inserted with the copy's host id when missing.
pub async fn relays(store: &Store) -> Result<Copied, Error> {
    let (ch, pg) = (store.clickhouse(), store.postgres());
    let in_clickhouse: Vec<RelayCopy> = ch
        .query("SELECT ?fields FROM relays FINAL ORDER BY id")
        .fetch_all()
        .await
        .map_err(ch_error("read the relays copies"))?;
    let in_postgres: Vec<RelayCopy> = pg
        .query(
            "SELECT id, url, network, coalesce(host, 0), norm_version, secret_path, \
             (extract(epoch FROM discovered_at) * 1000)::bigint, discovered_source FROM relay ORDER BY id",
            &[],
        )
        .await
        .map_err(pg_error("read the registry"))?
        .iter()
        .map(|r| RelayCopy {
            id: u32::try_from(r.get::<_, i32>(0)).unwrap_or(0),
            url: r.get(1),
            network: NETWORKS
                .iter()
                .find(|(word, _)| *word == r.get::<_, &str>(2))
                .map_or(0, |(_, n)| *n),
            host: u32::try_from(r.get::<_, i32>(3)).unwrap_or(0),
            norm_version: u8::try_from(r.get::<_, i16>(4)).unwrap_or(0),
            secret_path: u8::from(r.get::<_, bool>(5)),
            discovered_at: r.get(6),
            discovered_source: r.get(7),
        })
        .collect();
    let ch_ids: HashSet<u32> = in_clickhouse.iter().map(|c| c.id).collect();
    let pg_ids: HashSet<u32> = in_postgres.iter().map(|c| c.id).collect();

    let mut copied = Copied::default();
    let to_clickhouse: Vec<&RelayCopy> = in_postgres
        .iter()
        .filter(|c| !ch_ids.contains(&c.id))
        .collect();
    if !to_clickhouse.is_empty() {
        let mut insert = ch
            .insert::<RelayCopy>("relays")
            .await
            .map_err(ch_error("insert relays"))?;
        for c in &to_clickhouse {
            insert.write(c).await.map_err(ch_error("insert relays"))?;
        }
        insert.end().await.map_err(ch_error("insert relays"))?;
        copied.to_clickhouse = u64::try_from(to_clickhouse.len()).unwrap_or(u64::MAX);
    }

    for c in in_clickhouse.iter().filter(|c| !pg_ids.contains(&c.id)) {
        let host = host_row(store, c).await?;
        // The rebuilt row keeps the host id of its copy, or it is not written: a host id that another name took
        // would put the relay under no host, out of its per-host budget.
        if c.host > 0 && host != i32::try_from(c.host).ok() {
            tracing::warn!(
                relay = c.id,
                host = c.host,
                "relay copy not inserted: its host has another id in postgres"
            );
            copied.conflicts.push(c.id);
            continue;
        }
        let network = NETWORKS
            .iter()
            .find(|(_, n)| *n == c.network)
            .map_or("import", |(word, _)| word);
        let id = i32::try_from(c.id).unwrap_or(i32::MAX);
        let inserted = pg
            .execute(
                "INSERT INTO relay (id, url, norm_version, host, network, state, state_at, secret_path, \
                                    discovered_at, discovered_source) OVERRIDING SYSTEM VALUE \
                 VALUES ($1, $2, $3, $4, $5, 'active', now(), $6, \
                         timestamptz 'epoch' + $7::bigint * interval '1 millisecond', $8) \
                 ON CONFLICT DO NOTHING",
                &[
                    &id,
                    &c.url,
                    &i16::from(c.norm_version),
                    &host,
                    &network,
                    &(c.secret_path != 0),
                    &c.discovered_at,
                    &c.discovered_source,
                ],
            )
            .await
            .map_err(pg_error("insert a relay row"))?;
        if inserted == 1 {
            copied.to_postgres += 1;
        } else {
            tracing::warn!(
                relay = c.id,
                "relay copy not inserted: its URL has another id in postgres"
            );
            copied.conflicts.push(c.id);
        }
    }
    Ok(copied)
}

/// The PostgreSQL host id for the copy `c`: the host row of its URL's host name, inserted with `c.host` as its id
/// when missing. `None` for a relay with no host (host 0: import pseudo relays), a URL that the rules refuse, or a
/// host id that another name holds.
async fn host_row(store: &Store, c: &RelayCopy) -> Result<Option<i32>, Error> {
    let (Some(id), Ok(url)) = (
        i32::try_from(c.host).ok().filter(|h| *h > 0),
        canonical(&c.url),
    ) else {
        return Ok(None);
    };
    let pg = store.postgres();
    pg.execute(
        "INSERT INTO host (id, name, network) OVERRIDING SYSTEM VALUE VALUES ($1, $2, $3) ON CONFLICT DO NOTHING",
        &[&id, &url.host(), &url.network().as_str()],
    )
    .await
    .map_err(pg_error("insert a host row"))?;
    Ok(pg
        .query_opt("SELECT id FROM host WHERE name = $1", &[&url.host()])
        .await
        .map_err(pg_error("read a host row"))?
        .map(|r| r.get(0)))
}

/// A PostgreSQL sequence moved: the next value it gives, before and after.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, JsonSchema)]
pub struct SequenceMove {
    /// `relay`, `host`, `session`, `import` or `rank`.
    pub name: String,
    pub from: i64,
    pub to: i64,
}

/// The highest number of an import that the record names, as SQL: a run that a restore cut can have sightings and no
/// `imports` row, and of one that `prune --import` removed only the `prune_log` row is left. It reads every sighting;
/// without `sightings`, the two small tables alone.
pub(crate) fn highest_import(sightings: bool) -> String {
    let sightings = if sightings {
        "UNION ALL SELECT max(src) FROM sightings "
    } else {
        ""
    };
    format!(
        "assumeNotNull((SELECT max(id) FROM (SELECT id FROM imports {sightings}\
         UNION ALL SELECT toUInt16(JSONExtractUInt(arg, 'import')) FROM prune_log WHERE what = 'import')))"
    )
}

/// Moves the identity sequences above the highest id that either engine holds, so that no id is used twice
/// (docs/spec/data.md#write-chain): `relay` above `relays.id` and `relay.id`, `host` above `relays.host` and
/// `host.id`, `session_id` above `sessions.id`, `import_id` above `imports.id`, `sightings.src` and each run that
/// `prune_log` says was removed, `rank_run` above `rank_runs.run`. One value `n` of `session_id` gives the ids `1000 n`
/// to `1000 n + 999` (crate::pg::SessionIds). A sequence never moves down.
pub async fn sequences(store: &Store) -> Result<Vec<SequenceMove>, Error> {
    let (ch_relay, ch_host, ch_session, ch_import, ch_rank): (u32, u32, u64, u16, u32) = store
        .clickhouse()
        // A scalar subquery is Nullable; max over no row is 0.
        .query(&format!(
            "SELECT assumeNotNull((SELECT max(id) FROM relays)), assumeNotNull((SELECT max(host) FROM relays)), \
                    assumeNotNull((SELECT max(id) FROM sessions)), {}, \
                    assumeNotNull((SELECT max(run) FROM rank_runs))",
            highest_import(true)
        ))
        .fetch_one()
        .await
        .map_err(ch_error("read the largest ids"))?;
    let pg = store.postgres();
    let row = pg
        .query_one(
            "SELECT (SELECT coalesce(max(id), 0) FROM relay), (SELECT coalesce(max(id), 0) FROM host)",
            &[],
        )
        .await
        .map_err(pg_error("read the largest ids"))?;
    let (pg_relay, pg_host): (i32, i32) = (row.get(0), row.get(1));
    let wide = |n: u64| i64::try_from(n).unwrap_or(i64::MAX);
    // (name, the sequence, ids per value, the highest id held)
    let targets = [
        (
            "relay",
            "relay_id_seq",
            1,
            wide(u64::from(ch_relay)).max(i64::from(pg_relay)),
        ),
        (
            "host",
            "host_id_seq",
            1,
            wide(u64::from(ch_host)).max(i64::from(pg_host)),
        ),
        ("session", "session_id", 1_000, wide(ch_session)),
        ("import", "import_id", 1, i64::from(ch_import)),
        ("rank", "rank_run", 1, i64::from(ch_rank)),
    ];
    let mut moved = Vec::new();
    for (name, sequence, block, max) in targets {
        let next: i64 = pg
            .query_one(
                &format!(
                    "SELECT CASE WHEN is_called THEN last_value + 1 ELSE last_value END FROM {sequence}"
                ),
                &[],
            )
            .await
            .map_err(pg_error(format!("read the sequence {sequence}")))?
            .get(0);
        if next.saturating_mul(block) > max {
            continue;
        }
        // setval(s, v) makes v the last value given, so the next one is v + 1.
        let last = max / block;
        pg.execute(&format!("SELECT setval('{sequence}', $1)"), &[&last])
            .await
            .map_err(pg_error(format!("move the sequence {sequence}")))?;
        tracing::info!(
            sequence = name,
            from = next,
            to = last + 1,
            "sequence moved above the record"
        );
        moved.push(SequenceMove {
            name: name.to_owned(),
            from: next,
            to: last + 1,
        });
    }
    Ok(moved)
}

/// `bigbrotr.reconcile/1`: what one `reconcile` changed (docs/spec/cli.md#short-commands).
#[derive(Clone, Debug, PartialEq, Eq, Serialize, JsonSchema)]
pub struct ReconcileDoc {
    // The first two keys of a command document (docs/spec/cli.md#json-contract): serde writes the fields in order.
    pub format: ReconcileFormat,
    /// True when every step ran: reconcile repairs what the record proves and reports the rest.
    pub ok: bool,
    pub cursors: CursorsDone,
    pub relays: Copied,
    /// The sequences that moved; empty when each was above the record.
    pub sequences: Vec<SequenceMove>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, JsonSchema)]
pub enum ReconcileFormat {
    #[serde(rename = "bigbrotr.reconcile/1")]
    V1,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, JsonSchema)]
pub struct CursorsDone {
    /// The cursors with a position.
    pub checked: u64,
    /// The cursors moved back to what the sessions and W prove.
    pub moved_back: u64,
}

impl ReconcileDoc {
    /// One line per step.
    pub fn text(&self) -> String {
        let c = &self.cursors;
        let r = &self.relays;
        let mut relays = format!(
            "{} copied to clickhouse · {} copied to postgres",
            r.to_clickhouse, r.to_postgres
        );
        if !r.conflicts.is_empty() {
            let ids: Vec<String> = r.conflicts.iter().map(u32::to_string).collect();
            relays.push_str(&format!(
                " · not copied, the URL or host has another id in postgres: relay {}",
                ids.join(", ")
            ));
        }
        let sequences = if self.sequences.is_empty() {
            "each above the record".to_owned()
        } else {
            let moves: Vec<String> = self
                .sequences
                .iter()
                .map(|s| format!("{} next {} → {}", s.name, s.from, s.to))
                .collect();
            format!("moved above the record: {}", moves.join(" · "))
        };
        format!(
            "cursors    {} of {} moved back to what the sessions prove\nrelays     {relays}\nsequences  {sequences}\n",
            c.moved_back, c.checked
        )
    }
}
