//! Load test row 0, completeness (docs/spec/code.md#load-test): the served log of the replay server against
//! `sightings FINAL`, by the harness's own SQL, never through `doctor`. A pair served and with no sighting for that
//! relay is `missing`, but an id that a `neg` session which covers its window counted unserved (docs/spec/collect.md#nip77); a sighting
//! of a pair that the log never holds is `extra`. During row 3 also each `ok` history session against every event
//! that its relay holds in the session's window, read from the history store (`held`).

use std::collections::HashMap;
use std::fs::File;
use std::io::{self, Read, Seek, SeekFrom, Write};
use std::path::{Path, PathBuf};

use super::ch::Ch;
use crate::Store;

/// The harness tables, in the database `harness`: the served log by step, the registry id of each served URL, and the
/// pairs of the history store that `held` judges (`history`; the table `held` is of row 5).
pub fn create(ch: &Ch, harness: &str) -> io::Result<()> {
    ch.query(&format!(
        "CREATE TABLE IF NOT EXISTS {harness}.served (url LowCardinality(String), id FixedString(32), \
         method LowCardinality(String), ms UInt64, step UInt32) ENGINE = MergeTree ORDER BY (step, url, id)"
    ))?;
    ch.query(&format!(
        "CREATE TABLE IF NOT EXISTS {harness}.relay_map (url String, relay UInt32) ENGINE = MergeTree ORDER BY url"
    ))?;
    ch.query(&format!(
        "CREATE TABLE IF NOT EXISTS {harness}.history (relay UInt32, id FixedString(32), session UInt64) \
         ENGINE = MergeTree ORDER BY (relay, id)"
    ))?;
    Ok(())
}

/// Maps the URL under which the replay server logs each relay to its id in `registry`, a table expression with the
/// columns `id` and `url` (the PostgreSQL `relay` table through `postgresql()`): `names` pairs the served URL
/// (`ws://<address>:<port>`) with the URL that collect registered (a name of `BB_TEST_HOSTS`).
pub fn map_relays(
    ch: &Ch,
    registry: &str,
    harness: &str,
    names: &[(String, String)],
) -> io::Result<()> {
    ch.query(&format!("TRUNCATE TABLE {harness}.relay_map"))?;
    let mut tsv = String::new();
    for (served, url) in names {
        tsv.push_str(&format!("{served}\t{url}\n"));
    }
    ch.insert(
        &format!(
            "INSERT INTO {harness}.relay_map SELECT n.served, r.id \
             FROM input('served String, url String') AS n INNER JOIN {registry} AS r ON r.url = n.url FORMAT TSV"
        ),
        tsv.as_bytes(),
    )
}

/// Loads lines of the served log (`url TAB id hex TAB method TAB ms`) as the copies of `step`.
pub fn load(ch: &Ch, harness: &str, step: u32, lines: &[u8]) -> io::Result<()> {
    if lines.is_empty() {
        return Ok(());
    }
    ch.insert(
        &format!(
            "INSERT INTO {harness}.served SELECT url, unhex(id), method, ms, {step} \
             FROM input('url String, id String, method String, ms UInt64') FORMAT TSV"
        ),
        lines,
    )
}

/// The length limit of the `unserved` list of a session (docs/spec/data.md#sessions). The harness is an oracle and
/// shares no code with collect, so it holds the limit itself.
const UNSERVED_LIST: u64 = 100;

/// The `sessions` rows that cover their window whole: an `ok` one, and a `neg` one that the room of `wanted` cut, whose
/// window is the stretch of the pieces that it finished (docs/spec/collect.md#nip77, "Pieces").
const COVERS: &str = "(status = 'ok' OR method = 'neg' AND status = 'no_credit' AND t_from < t_to)";

/// The result of row 0 for one step. `unserved` counts the pairs with no sighting that a `neg` session of `COVERS`
/// counted unserved: they are not in `missing`.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Completeness {
    pub missing: u64,
    pub extra: u64,
    pub unserved: u64,
}

/// Row 0 for `step`: `missing` counts the pairs served in the step with no sighting of that relay and id, by any
/// method; `extra` counts the pairs with a sighting first seen in `[from_ms, to_ms)` that no step served. A served URL
/// with no registry id counts as missing.
pub fn check(
    ch: &Ch,
    record: &str,
    harness: &str,
    step: u32,
    from_ms: u64,
    to_ms: u64,
) -> io::Result<Completeness> {
    check_where(ch, record, harness, step, from_ms, to_ms, "1")
}

/// `check`, with `missing` over the lines of the served log whose `relay` (the registry id, 0 for a URL with none)
/// and `method` hold the condition `keep`: row 0 during row 5 leaves out the hostile relays, whose announced ids and
/// false signatures are lines of the served log that no sighting may answer; row 5 judges them by its own parts. Row 0
/// during row 3 leaves out the `neg` lines: the sessions of `COVERS` are judged against the store (`held`).
///
/// A `neg` session S of `COVERS` of relay R may end with ids that R announced and never served
/// (docs/spec/collect.md#nip77): A(S) are the ids that the log has R announce (`neg`) between the `started` and the
/// `ended` of S, with no sighting on R and no body served by R (a body served and not recorded is lost, whatever a
/// session says). With `missing` of S at most the list limit, the ids of A(S) in its `unserved` are exempt when they
/// are at most its `missing`; above the limit, all of A(S) are exempt when they are at most its `missing`. An exempt
/// pair counts in `unserved`, every other pair with no sighting in `missing`.
pub fn check_where(
    ch: &Ch,
    record: &str,
    harness: &str,
    step: u32,
    from_ms: u64,
    to_ms: u64,
    keep: &str,
) -> io::Result<Completeness> {
    check_bounded(
        ch,
        record,
        harness,
        step,
        from_ms,
        to_ms,
        keep,
        server_bound(ch)?,
    )
}

/// `check_where`, with the memory of each query held by `bound`. A query past its bound fails the check, with the
/// step, the count and the bound in its error: no count comes from a query that stopped.
#[allow(clippy::too_many_arguments)]
pub fn check_bounded(
    ch: &Ch,
    record: &str,
    harness: &str,
    step: u32,
    from_ms: u64,
    to_ms: u64,
    keep: &str,
    bound: Bound,
) -> io::Result<Completeness> {
    let counted = |what: &str, sql: String| {
        ch.number(&format!("{sql} {}", bound.settings()))
            .map(count)
            .map_err(|e| io::Error::other(format!("row 0 of step {step}, {what}, {bound:?}: {e}")))
    };
    let sighted = sighted(record);
    // DISTINCT runs on the output of a join only, the pairs lost or extra: few in a run that passes. A DISTINCT of
    // the log or of the record holds each of their pairs in memory.
    let lost = format!(
        "SELECT DISTINCT relay, id FROM (SELECT v.relay AS relay, v.id AS id FROM (SELECT relay, id FROM ({}) \
         WHERE {keep}) AS v LEFT ANTI JOIN ({sighted}) AS g ON v.relay = g.relay AND v.id = g.id)",
        lines(harness, &format!("WHERE s.step = {step}"))
    );
    let lost_n = counted("missing", format!("SELECT count() FROM ({lost})"))?;
    let extra = counted(
        "extra",
        format!(
            "SELECT count() FROM (SELECT DISTINCT relay, id FROM (SELECT g.relay AS relay, g.id AS id FROM \
             (SELECT relay, id FROM {record}.sightings FINAL WHERE src = 0 \
             AND first_seen >= fromUnixTimestamp64Milli({from_ms}) AND first_seen < fromUnixTimestamp64Milli({to_ms})) \
             AS g LEFT ANTI JOIN (SELECT relay, id FROM ({})) AS v ON g.relay = v.relay AND g.id = v.id))",
            lines(harness, "")
        ),
    )?;
    // Only a pair that its relay announced and never served can be exempt: with none lost, or no `neg` line in the
    // log (the read load has none), no session is read.
    let neg_lines = || {
        ch.number(&format!(
            "SELECT count() FROM {harness}.served WHERE method = 'neg'"
        ))
    };
    let unserved = if lost_n > 0 && neg_lines()? > 0.0 {
        counted(
            "unserved",
            format!(
                "SELECT count() FROM ({lost}) AS l LEFT SEMI JOIN ({}) AS e ON l.relay = e.relay AND l.id = e.id",
                exempt(record, harness, &sighted)
            ),
        )?
    } else {
        0
    };
    Ok(Completeness {
        missing: lost_n - unserved,
        extra,
        unserved,
    })
}

/// The most bytes that one join of row 0 holds in memory; past them ClickHouse splits both of its sides into buckets
/// on disk and joins one bucket at a time (a grace hash join). A hash join holds its whole right side, and row 0 reads
/// every pair of the run. Measured at the size of one read load phase, 360 M served lines against 360 M sightings, on
/// a ClickHouse of 11 GiB: a hash join of 20 M of the pairs, one piece of the ids in 18, passed the 11 GiB
/// alone; with this bound the `missing` join of all of them peaked at 1.63 GiB in 9.7 min, the `extra` join at
/// 1.69 GiB in 8.8 min, each with 26 to 27 GiB on disk.
pub const JOIN_BYTES: u64 = 1_000_000_000;

/// The most buckets that one join of row 0 goes to disk in, the default of ClickHouse. Each one holds 4 MiB of file
/// buffers, whatever its rows and the threads of the query (measured on 26.8.74: 60 MiB for 16 buckets, 3.98 GiB for
/// 1,024). So a join that needs too many of them ends at the memory bound of its query first, on a server below 8 GiB;
/// both are an error and give no count.
pub const JOIN_BUCKETS: u64 = 1_024;

/// The memory bounds of a query of row 0, in bytes.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Bound {
    /// `max_memory_usage` of the query: past it the query fails, not a query of the product beside it.
    pub query: u64,
    /// `max_bytes_in_join` of each join of the query, a grace hash join.
    pub join: u64,
    /// `grace_hash_join_max_buckets` of each join. With more buckets the query fails: no count comes from a join past
    /// its bound.
    pub buckets: u64,
}

impl Bound {
    /// The bounds on a server whose memory is `server` bytes (`max_server_memory_usage`): a query takes at most half
    /// of it, because the merges and inserts of the product run while row 0 counts; a join holds a third of the
    /// query, at most `JOIN_BYTES`. Measured (#2025) on 26.8.59 at the size of the step at 10 × live of the small
    /// machine (`--machine`, a server of 2.83 GiB: 15.3 M served lines, 10 relays an id, 16.8 M sightings), with 4
    /// threads as on its 4 cores, the peak of the `missing` and the `extra` query: 1.43 and 1.44 GiB with joins of
    /// `JOIN_BYTES`, above half of the server; 717 and 734 MiB with these bounds (joins of 506 MB); 577 and 591 MiB
    /// with joins of 250 MB. Both bounds are at least 1 B: ClickHouse reads 0 as no limit.
    pub fn of(server: u64) -> Bound {
        let query = (server / 2).max(1);
        Bound {
            query,
            join: (query / 3).clamp(1, JOIN_BYTES),
            buckets: JOIN_BUCKETS,
        }
    }

    /// The `SETTINGS` of a query of row 0.
    fn settings(self) -> String {
        format!(
            "SETTINGS join_algorithm = 'grace_hash', max_bytes_in_join = {}, grace_hash_join_max_buckets = {}, \
             max_memory_usage = {}",
            self.join, self.buckets, self.query
        )
    }
}

/// The bounds of row 0 on the server of `ch`, from its `max_server_memory_usage` now: ClickHouse moves that limit while
/// it runs, with the memory that is free (`memory_worker_dynamic_hard_limit`), so two readings can differ.
pub fn server_bound(ch: &Ch) -> io::Result<Bound> {
    bound_of(&ch.query(
        "SELECT value FROM system.server_settings WHERE name = 'max_server_memory_usage' FORMAT TSV",
    )?)
}

/// `Bound::of` the server memory in `text`, the answer of `server_bound`. A text that is no number of bytes above 0
/// is an error: 0 is no limit to ClickHouse, and the server always has one.
pub fn bound_of(text: &str) -> io::Result<Bound> {
    match text.trim().parse::<u64>() {
        Ok(server) if server > 0 => Ok(Bound::of(server)),
        _ => Err(io::Error::new(
            io::ErrorKind::InvalidData,
            format!(
                "row 0: max_server_memory_usage of ClickHouse is {:?}",
                text.trim()
            ),
        )),
    }
}

/// The lines of the served log that hold `filter` (on `s`, the table `served`): `relay` the registry id of the URL,
/// 0 for a URL with none, `id` and `method`.
fn lines(harness: &str, filter: &str) -> String {
    format!(
        "SELECT m.relay AS relay, s.id AS id, s.method AS method FROM {harness}.served AS s \
         LEFT JOIN {harness}.relay_map AS m ON s.url = m.url {filter}"
    )
}

/// The lines that row 0 during row 3 counts: the copies. A `neg` line is an announced id, judged by `held` for each
/// `ok` session; a `probe` line is a measurement of which collect writes no copy (docs/spec/code.md#load-row3).
pub const COPIES: &str = "method IN ('live', 'req')";

/// The pairs `(relay, id)` of the record, the local sightings, once per row: the right side of a join needs no
/// DISTINCT. `FINAL` merges only rows of one pair, so the pairs are the same without it.
fn sighted(record: &str) -> String {
    format!("SELECT relay, id FROM {record}.sightings WHERE src = 0")
}

/// The pairs of the store that `held` loads into ClickHouse at once: at most about 64 MB of TSV.
const HELD_PIECE: usize = 64 << 20;

/// Row 0 over held history (docs/spec/code.md#load-row3): every history session of `COVERS` (`req` or `neg`) of a relay
/// of the store against every event that the relay holds in the session's window `[t_from, t_to)`, read from `store`
/// into the harness table `history` (`create`) in pieces. `relays` pairs the registry id of each relay of the store
/// with its rank in the store. A held pair with no sighting of that relay and id is `missing`, but one that a `neg`
/// session of its window counted unserved (docs/spec/collect.md#nip77): when the pairs of that session without a
/// sighting are at most its `missing`, those in its `unserved` are exempt, and all of them when its `missing` is above
/// the limit of that list. An exempt pair counts in `unserved`. A sighting counts whenever it was written, also after
/// the session row. `extra` is a check of the served log alone, so it is 0 here. `bound` gives the memory of the count,
/// asked just before it: the load of the pairs takes its time, and the limit of the server moves (`server_bound`).
pub fn held(
    ch: &Ch,
    record: &str,
    harness: &str,
    store: &Store,
    relays: &[(u32, usize)],
    bound: impl FnOnce(&Ch) -> io::Result<Bound>,
) -> io::Result<Completeness> {
    ch.query(&format!("TRUNCATE TABLE {harness}.history"))?;
    if relays.is_empty() {
        return Ok(Completeness::default());
    }
    let ranks: HashMap<u32, usize> = relays.iter().copied().collect();
    let ids: Vec<String> = relays.iter().map(|(id, _)| id.to_string()).collect();
    let ids = ids.join(", ");
    let sessions = ch.query(&format!(
        "SELECT id, relay, t_from, t_to FROM {record}.sessions FINAL WHERE {COVERS} \
         AND method IN ('req', 'neg') AND t_from < t_to AND relay IN ({ids}) FORMAT TSV"
    ))?;
    let load = |piece: &mut Vec<u8>| {
        ch.insert(
            &format!(
                "INSERT INTO {harness}.history SELECT relay, unhex(id), session \
                 FROM input('relay UInt32, session UInt64, id String') FORMAT TSV"
            ),
            piece,
        )?;
        piece.clear();
        Ok::<(), io::Error>(())
    };
    let mut piece = Vec::new();
    for row in sessions.lines() {
        let bad = || io::Error::new(io::ErrorKind::InvalidData, format!("session row {row:?}"));
        let fields: Vec<u64> = row
            .split('\t')
            .map(|f| f.parse().map_err(|_| bad()))
            .collect::<io::Result<_>>()?;
        let [session, relay, from, to] = fields[..] else {
            return Err(bad());
        };
        let relay = u32::try_from(relay).map_err(|_| bad())?;
        let rank = ranks.get(&relay).copied().ok_or_else(bad)?;
        store.held(rank, from, to, |_, id| {
            writeln!(piece, "{relay}\t{session}\t{}", crate::wire::hex(&id.0))?;
            if piece.len() >= HELD_PIECE {
                load(&mut piece)?;
            }
            Ok(())
        })?;
    }
    if !piece.is_empty() {
        load(&mut piece)?;
    }
    // Per held pair without a sighting: `n` the pairs of its session without one; then per pair whether a session
    // exempts it. Only the sightings of the store relays can answer a held pair; the query is bounded as in
    // `check_where`.
    let lacking = format!(
        "SELECT h.relay AS relay, h.id AS id, h.session AS session, count() OVER (PARTITION BY h.session) AS n \
         FROM {harness}.history AS h LEFT ANTI JOIN ({} AND relay IN ({ids})) AS g \
         ON h.relay = g.relay AND h.id = g.id",
        sighted(record)
    );
    let judged = format!(
        "SELECT l.relay AS relay, l.id AS id, max(k.method = 'neg' AND l.n <= k.missing \
         AND (k.missing > {UNSERVED_LIST} OR has(k.unserved, l.id))) AS exempt FROM ({lacking}) AS l \
         INNER JOIN (SELECT id, method, missing, unserved FROM {record}.sessions FINAL WHERE {COVERS}) AS k \
         ON l.session = k.id GROUP BY relay, id"
    );
    let counts = ch.query(&format!(
        "SELECT countIf(exempt = 0), countIf(exempt = 1) FROM ({judged}) {}",
        bound(ch)?.settings()
    ))?;
    let mut counts = counts.split_whitespace().map(str::parse::<u64>);
    let (Some(Ok(missing)), Some(Ok(unserved))) = (counts.next(), counts.next()) else {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "no two counts of held pairs",
        ));
    };
    Ok(Completeness {
        missing,
        extra: 0,
        unserved,
    })
}

/// The pairs `(relay, id)` that a `neg` session of `COVERS` exempts, as `check_where` says. The pairs with only `neg`
/// lines are grouped over the lines of the ids that have one, never over the whole log.
fn exempt(record: &str, harness: &str, sighted: &str) -> String {
    let only_announced = format!(
        "SELECT m.relay AS relay, s.id AS id FROM {harness}.served AS s \
         INNER JOIN {harness}.relay_map AS m ON s.url = m.url \
         WHERE s.id IN (SELECT id FROM {harness}.served WHERE method = 'neg') \
         GROUP BY relay, id HAVING min(s.method = 'neg') = 1"
    );
    let announced = format!(
        "SELECT DISTINCT k.id AS sid, k.relay AS relay, a.id AS id, has(k.unserved, a.id) AS listed, \
         k.missing AS missing FROM (SELECT m.relay AS relay, s.id AS id, s.ms AS ms FROM {harness}.served AS s \
         INNER JOIN {harness}.relay_map AS m ON s.url = m.url WHERE s.method = 'neg') AS a \
         INNER JOIN (SELECT id, relay, missing, unserved, toUnixTimestamp64Milli(started) AS started_ms, \
         toUnixTimestamp64Milli(ended) AS ended_ms FROM {record}.sessions FINAL \
         WHERE method = 'neg' AND {COVERS}) AS k ON a.relay = k.relay \
         WHERE a.ms >= k.started_ms AND a.ms <= k.ended_ms"
    );
    // Per session: `held` the ids of A(S), `listed_held` those in its `unserved`.
    format!(
        "SELECT DISTINCT relay, id FROM (SELECT relay, id, listed, missing, \
         count() OVER (PARTITION BY sid) AS held, countIf(listed) OVER (PARTITION BY sid) AS listed_held \
         FROM (SELECT x.sid AS sid, x.relay AS relay, x.id AS id, x.listed AS listed, x.missing AS missing \
         FROM ({announced}) AS x LEFT ANTI JOIN ({sighted}) AS g ON x.relay = g.relay AND x.id = g.id \
         LEFT SEMI JOIN ({only_announced}) AS o ON x.relay = o.relay AND x.id = o.id)) \
         WHERE if(missing <= {UNSERVED_LIST}, listed AND listed_held <= missing, held <= missing)"
    )
}

/// Row 0 of a step once the copies of the step were served: `check` counts, and while copies are missing and
/// `newer_epoch` says collect acknowledged a newer epoch, it counts again. A copy that was served but still waits in
/// a buffer of a socket that collect paused is late, not lost; one that never arrives stays missing when
/// `newer_epoch` gives false at its limit. `quiesced` is false when the step did not quiesce: the first count stands.
/// Returns the last count and whether the last wait ended in an epoch.
pub async fn recount<T>(
    mut quiesced: bool,
    mut check: impl FnMut() -> io::Result<(Completeness, T)>,
    mut newer_epoch: impl AsyncFnMut() -> bool,
) -> io::Result<(Completeness, T, bool)> {
    loop {
        let (c, at) = check()?;
        if c.missing == 0 || !quiesced {
            return Ok((c, at, quiesced));
        }
        quiesced = newer_epoch().await;
    }
}

fn count(v: f64) -> u64 {
    // A count of ClickHouse: a whole number, never negative.
    format!("{v:.0}").parse().unwrap_or(0)
}

/// The text of row 0 over the steps: `0 missing · 0 extra over 4 steps`, with `· 1 unserved` before `over` when a
/// session exempted a pair.
pub fn summary(steps: &[Completeness]) -> String {
    let missing: u64 = steps.iter().map(|c| c.missing).sum();
    let extra: u64 = steps.iter().map(|c| c.extra).sum();
    let unserved: u64 = steps.iter().map(|c| c.unserved).sum();
    let unserved = if unserved == 0 {
        String::new()
    } else {
        format!(" · {unserved} unserved")
    };
    let n = steps.len();
    let s = if n == 1 { "" } else { "s" };
    format!("{missing} missing · {extra} extra{unserved} over {n} step{s}")
}

/// Reads the served log in whole lines while the replay server appends to it: each `take` returns the lines after
/// the last one it returned, up to the last newline it read, so a line that is half written stays for the next.
pub struct LogCursor {
    path: PathBuf,
    offset: u64,
}

impl LogCursor {
    pub fn new(path: &Path) -> LogCursor {
        LogCursor {
            path: path.to_owned(),
            offset: 0,
        }
    }

    /// At most `max` bytes; empty when no whole line is new.
    pub fn take(&mut self, max: u64) -> io::Result<Vec<u8>> {
        let mut file = File::open(&self.path)?;
        file.seek(SeekFrom::Start(self.offset))?;
        let mut bytes = Vec::new();
        file.take(max).read_to_end(&mut bytes)?;
        let whole = bytes
            .iter()
            .rposition(|b| *b == b'\n')
            .map_or(0, |at| at + 1);
        bytes.truncate(whole);
        self.offset += u64::try_from(whole).unwrap_or(0);
        Ok(bytes)
    }
}

#[cfg(test)]
mod tests {
    use bigbrotr_core::EventId;

    use super::*;
    use crate::served::{Method, ServedLog};

    // Property: while the replay server appends frames to the served log from another thread, the pieces that the
    // cursor takes hold only whole lines, and together they are the file, byte for byte: no copy is lost, split or
    // loaded twice at the cut of a step. Source of truth: the file after the writer ended.
    #[test]
    fn cursor_takes_whole_lines_while_the_log_grows() {
        let path = std::env::temp_dir().join(format!(
            "served-race-{}-{}.log",
            std::process::id(),
            super::super::now_ms()
        ));
        let log = ServedLog::create(&path).unwrap();
        let writer = std::thread::spawn(move || {
            for n in 0..20_000u32 {
                let ids: Vec<EventId> = (0..1 + n % 3)
                    .map(|k| EventId([u8::try_from((n + k) % 251).unwrap(); 32]))
                    .collect();
                log.append("ws://127.0.0.2:4000", Method::Live, &ids)
                    .unwrap();
            }
        });
        let mut cursor = LogCursor::new(&path);
        let mut taken = Vec::new();
        let mut pieces = 0;
        loop {
            let done = writer.is_finished();
            // A small piece, so most pieces end inside a line and the cut is tried.
            let piece = cursor.take(4_000).unwrap();
            if !piece.is_empty() {
                assert_eq!(piece.last(), Some(&b'\n'), "a piece ends with a whole line");
                pieces += 1;
            }
            taken.extend_from_slice(&piece);
            if done && piece.is_empty() {
                break;
            }
        }
        writer.join().unwrap();
        let file = std::fs::read(&path).unwrap();
        std::fs::remove_file(&path).unwrap();
        assert!(pieces > 10, "the log was read while it grew");
        assert_eq!(taken, file);
        let lines = file.split(|b| *b == b'\n').filter(|l| !l.is_empty());
        assert!(lines.clone().all(|l| l.split(|b| *b == b'\t').count() == 4));
        let copies: u32 = (0..20_000u32).map(|n| 1 + n % 3).sum();
        assert_eq!(lines.count(), usize::try_from(copies).unwrap());
    }
}
