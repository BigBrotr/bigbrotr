//! `bigbrotr reconcile`: the coordination in PostgreSQL computed again from the record in ClickHouse
//! (docs/spec/cli.md#short-commands, docs/spec/data.md#write-chain). Two steps, each idempotent, none deletes a row.

use std::collections::HashSet;

use bigbrotr_core::clock;
use bigbrotr_core::url::canonical;
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

use crate::{Error, Store, ch_error, pg_error};

/// The sequences go last: the copied relay and host rows keep their ids, so the sequences must then move above them.
pub async fn run(store: &Store) -> Result<ReconcileDoc, Error> {
    let copied = relays(store).await?;
    let sequences = sequences(store).await?;
    Ok(ReconcileDoc {
        format: ReconcileFormat::V1,
        ok: true,
        relays: copied,
        sequences,
    })
}

/// The relay rows copied between the engines.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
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
    // A restore comes here after hours of ClickHouse, in which the connection of PostgreSQL can have ended.
    let (ch, pg) = (store.clickhouse(), super::open_postgres(store).await?);
    let in_clickhouse: Vec<RelayCopy> = ch
        .query("SELECT ?fields FROM relay_urls FINAL ORDER BY id")
        .fetch_all()
        .await
        .map_err(ch_error("read the relays copies"))?;
    let in_postgres: Vec<RelayCopy> = pg
        .query(
            "SELECT id, url, network, coalesce(host, 0), norm_version, secret_path, \
             floor(extract(epoch FROM discovered_at) * 1000)::bigint, discovered_source FROM relay_url ORDER BY id",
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
        ch.insert::<RelayCopy>("relay_urls", &to_clickhouse, &[])
            .await
            .map_err(ch_error("insert relays"))?;
        copied.to_clickhouse = u64::try_from(to_clickhouse.len()).unwrap_or(u64::MAX);
    }

    for c in in_clickhouse.iter().filter(|c| !pg_ids.contains(&c.id)) {
        let host = host_row(store, c).await?;
        // The rebuilt row keeps the host id of its copy, or it is not written: a host id that another name took
        // would put the relay under no host, out of its per-host budget.
        if c.host > 0 && host != i32::try_from(c.host).ok() {
            tracing::warn!(
                relay_id = c.id,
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
                "INSERT INTO relay_url (id, url, norm_version, host, network, state, state_at, secret_path, \
                                    discovered_at, discovered_source) OVERRIDING SYSTEM VALUE \
                 VALUES ($1, $2, $3, $4, $5, 'active', $9, $6, \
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
                    &clock::now(),
                ],
            )
            .await
            .map_err(pg_error("insert a relay row"))?;
        if inserted == 1 {
            copied.to_postgres += 1;
        } else {
            tracing::warn!(
                relay_id = c.id,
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
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct SequenceMove {
    /// `relay`, `host`, `import` or `rank`.
    pub name: String,
    /// The next value before.
    pub from: i64,
    /// The next value after.
    pub to: i64,
}

/// The highest number of an import that the record names, as SQL: a run that a restore cut can have copies and no
/// `imports` row, and of one that `prune --import` removed only the `prune_log` row is left. It reads every copy;
/// without `copy_changes`, the two small tables alone.
pub(crate) fn highest_import(copies: bool) -> String {
    let copies = if copies {
        "UNION ALL SELECT max(import_id) FROM copy_changes "
    } else {
        ""
    };
    format!(
        "assumeNotNull((SELECT max(id) FROM (SELECT id FROM imports {copies}\
         UNION ALL SELECT toUInt16(JSONExtractUInt(arg, 'import')) FROM prune_log WHERE what = 'import')))"
    )
}

/// Moves the identity sequences above the highest id that either engine holds, so that no id is used twice
/// (docs/spec/data.md#write-chain): `relay` above `relays.id` and `relay.id`, `host` above `relays.host` and
/// `host.id`, `import_id` above `imports.id`, `copy_changes.import_id` and each run that `prune_log` says was
/// removed, `rank_run` above `rank_runs.run`. A sequence never moves down.
pub async fn sequences(store: &Store) -> Result<Vec<SequenceMove>, Error> {
    let (ch_relay, ch_host, ch_import, ch_rank): (u32, u32, u16, u32) = store
        .clickhouse()
        // A scalar subquery is Nullable; max over no row is 0.
        .query(&format!(
            "SELECT assumeNotNull((SELECT max(id) FROM relay_urls)), assumeNotNull((SELECT max(host) FROM relay_urls)), \
                    {}, assumeNotNull((SELECT max(run) FROM rank_runs))",
            highest_import(true)
        ))
        .fetch_one()
        .await
        .map_err(ch_error("read the largest ids"))?;
    let pg = store.postgres();
    let row = pg
        .query_one(
            "SELECT (SELECT coalesce(max(id), 0) FROM relay_url), (SELECT coalesce(max(id), 0) FROM host)",
            &[],
        )
        .await
        .map_err(pg_error("read the largest ids"))?;
    let (pg_relay, pg_host): (i32, i32) = (row.get(0), row.get(1));
    let wide = |n: u64| i64::try_from(n).unwrap_or(i64::MAX);
    // (name, the sequence, the highest id held)
    let targets = [
        (
            "relay",
            "relay_url_id_seq",
            wide(u64::from(ch_relay)).max(i64::from(pg_relay)),
        ),
        (
            "host",
            "host_id_seq",
            wide(u64::from(ch_host)).max(i64::from(pg_host)),
        ),
        ("import", "import_id", i64::from(ch_import)),
        ("rank", "rank_run", i64::from(ch_rank)),
    ];
    let mut moved = Vec::new();
    for (name, sequence, max) in targets {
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
        if next > max {
            continue;
        }
        // setval(s, v) makes v the last value given, so the next one is v + 1.
        pg.execute(&format!("SELECT setval('{sequence}', $1)"), &[&max])
            .await
            .map_err(pg_error(format!("move the sequence {sequence}")))?;
        tracing::info!(
            sequence = name,
            from = next,
            to = max + 1,
            "sequence moved above the record"
        );
        moved.push(SequenceMove {
            name: name.to_owned(),
            from: next,
            to: max + 1,
        });
    }
    Ok(moved)
}

// docs/spec/cli.md#short-commands.
/// `bigbrotr.reconcile/1`: what one `reconcile` changed.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct ReconcileDoc {
    // The first two keys of a command document (docs/spec/cli.md#json-contract): serde writes the fields in order.
    pub format: ReconcileFormat,
    /// True when every step ran: reconcile repairs what the record proves and reports the rest.
    pub ok: bool,
    pub relays: Copied,
    /// The sequences that moved; empty when each was above the record.
    pub sequences: Vec<SequenceMove>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub enum ReconcileFormat {
    #[serde(rename = "bigbrotr.reconcile/1")]
    V1,
}
