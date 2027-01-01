//! `build`: `config/seeds.txt` from the record of a window of the staging instance (docs/spec/census.md#seeds).
//!
//! It reads the ClickHouse record only: the registry copies `relays` and `relay_state_log`, `rounds`, `checks`,
//! `sessions`, `sightings` and `events`. The one write is the scratch database of the bytes per kind group
//! (docs/spec/data.md#kind-group-ids), which it drops at the end (scratch.rs); so it needs a user that may create a
//! database, never `reader`. The file is written whole after every read, or not at all.
//!
//! The rounds of the census with status `ok` cover at least 90% of the window, else nothing is built: in a window in
//! which the installation was stopped, its data was dropped or its canary failed, a relay would be judged by few rounds,
//! and `network_rate` would be the events of some hours over all of them.
//!
//! How each criterion of census.md#seeds is read, in the window [FROM, TO):
//! - answered: of the census rounds (`checks` rows of a round whose `rounds.status` is `ok`; a row of collect has
//!   round 0, which is no round) with an `open` of status `ok` or `fail`, those whose `read` answered as the life cycle
//!   says (census.md#health-evidence: `ok`, an AUTH challenge, or a `CLOSED` prefix other than `rate-limited` and
//!   `blocked`), at least 90%. A `refused` answer (census.md#refused) and a `read` of status `unknown` are no attempt.
//! - history sessions: of the `req` and `neg` sessions that started in the window, at least one ended `ok` and none
//!   `violation` or `inconsistent`.
//! - a verified event: a sighting of this installation (`src` 0) first seen in the last 7 days of the window, or in
//!   the whole window when it is shorter. Collect stores only events whose id and signature it verified.
//! - read without AUTH or payment: a sighting of an anonymous method (`live`, `req`, `neg`) in the window, and no
//!   `read` row of the window with reason `auth-required` or `payment-required`.
//! - not an alias: the newest `relay_state_log` row is not `alias`; a `blocked` relay, which nothing contacts, is
//!   left out too. A URL with a secret path (URL rule R11) is never published, so it is never listed.
//! - a URL that lasts: no address and no name that does not last, and no path that a bot made up (list.rs, `passing`).
//! - one URL per host: the order takes the first relay of each host (greedy.rs).
//! - left out on request: its host is in `config/seeds-exclude.txt` (census.md#seeds-exclude). With no such file nothing
//!   is built.
//!
//! The text is held to the rules of list.rs before it is written, so a list with no relay is an error too.
//!
//! The distinct events of the window are the events with `created_at` in the window that this installation saw: the
//! tie of the order, the two numbers of each line, `network_rate` and `relays_per_event` all count them. Authors:
//! a declaring author has a kind 10002 version and a kind 0 author a kind 0, so neither is a one-time key, whose
//! every stored event is a gift wrap or a group message (docs/spec/README.md#vocabulary).

use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};

use bigbrotr_core::kinds::{ENCRYPTED, READABLE};
use bigbrotr_store::disk;
use clickhouse::Client;
use serde::Deserialize;

use crate::file;
use crate::greedy::{self, Relay};
use crate::list::{self, Exclude};
use crate::scratch::{Hold, NO_DROP_LIMIT};

/// The criteria line: the text of census.md#seeds.
pub(crate) const CRITERIA: &str = "open+read answered >= 0.90 · history sessions ok, never violation or inconsistent · a verified \
                        event in the last 7 days · read without AUTH or payment · not an alias · one URL per host";
const WEEK_S: u64 = 7 * 86_400;
/// The sighting methods of an event that the relay served. A `neg` sighting is an id the relay announced, not an
/// event it served (collect.md#nip77, data.md#presence); `import` rows have a `src` other than 0.
const SERVED: &str = "'live', 'req', 'live_auth', 'req_auth'";
/// The `read` reasons that come from a `CLOSED` prefix and answer NIP-01 (census.md#check-result): every relay
/// answer but `rate-limited` and `blocked`, which are `refused`.
const CLOSED_ANSWERS: &str = "'auth-required', 'payment-required', 'pow', 'restricted', 'invalid', \
                              'unsupported', 'duplicate', 'mute', 'error'";
/// The kind groups of docs/spec/data.md#kind-group-ids, each with its condition on `kind`. `encrypted` is the group of
/// the kind registry, which an installation stores at the level of that group; ephemeral kinds are in none.
fn kind_groups() -> [(&'static str, String); 4] {
    const APP: &str = "30078, 1000, 334";
    const SOCIAL: &str = "0, 1, 3, 5, 6, 7, 9735, 10002";
    let encrypted = ENCRYPTED.map(|k| k.0.to_string()).join(", ");
    [
        ("encrypted", format!("kind IN ({encrypted})")),
        ("app", format!("kind IN ({APP})")),
        ("social", format!("kind IN ({SOCIAL})")),
        (
            "other",
            format!(
                "kind NOT IN ({encrypted}, {APP}, {SOCIAL}) AND NOT (kind >= 20000 AND kind < 30000)"
            ),
        ),
    ]
}

/// The folder of both files and of the relays that asked to leave, in this checkout.
pub(crate) fn config() -> PathBuf {
    let dir = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../config");
    dir.canonicalize().unwrap_or(dir)
}

#[derive(clap::Args)]
pub struct Args {
    /// The record: http://user:password@host:port/database (a user that may create a database)
    #[arg(
        long,
        env = "BIGBROTR_CLICKHOUSE_URL",
        hide_env_values = true,
        required_unless_present = "self_test"
    )]
    clickhouse: Option<String>,
    /// The window FROM..TO, each YYYY-MM-DD or YYYY-MM-DDTHH:MMZ (UTC), TO excluded
    #[arg(long, value_parser = parse_window, required_unless_present = "self_test")]
    window: Option<(u64, u64)>,
    /// The file to write
    #[arg(long, required_unless_present = "self_test")]
    out: Option<PathBuf>,
    /// The relays that asked to leave the list
    #[arg(long, value_name = "FILE", default_value_os_t = config().join("seeds-exclude.txt"))]
    exclude: PathBuf,
    /// The install folder of the staging instance, for the header
    #[arg(long, default_value = "/data/staging")]
    staging: String,
    /// The bigbrotr version that staging runs, for the header
    #[arg(long = "bigbrotr-version", required_unless_present = "self_test")]
    version: Option<String>,
    /// The commit that staging runs (40 hex), for the header
    #[arg(long, required_unless_present = "self_test")]
    commit: Option<String>,
    /// Run the self-test on a fixture record in a database of its own (BB_TEST_CLICKHOUSE, BB_TEST_POSTGRES)
    #[arg(long)]
    self_test: bool,
}

pub(crate) fn parse_window(text: &str) -> Result<(u64, u64), String> {
    let (f, t) = text.split_once("..").ok_or("the window is FROM..TO")?;
    let from =
        file::parse_time(f).ok_or_else(|| format!("{f} is not YYYY-MM-DD or YYYY-MM-DDTHH:MMZ"))?;
    let to =
        file::parse_time(t).ok_or_else(|| format!("{t} is not YYYY-MM-DD or YYYY-MM-DDTHH:MMZ"))?;
    if from >= to {
        return Err("the window ends before it starts".to_owned());
    }
    Ok((from, to))
}

pub async fn run(args: Args) -> Result<String, String> {
    if args.self_test {
        return self_test().await;
    }
    let (Some(url), Some(window), Some(out), Some(version), Some(commit)) = (
        args.clickhouse,
        args.window,
        args.out,
        args.version,
        args.commit,
    ) else {
        return Err(
            "--clickhouse, --window, --out, --bigbrotr-version and --commit are needed".to_owned(),
        );
    };
    let staging = staging(&args.staging, &version, &commit)?;
    let exclude = Exclude::read(&args.exclude)?;
    let ch = client(&url)?;
    let hold = may_build(&ch).await?;
    let (text, summary) = build(&ch, &hold, window, &staging, &exclude, file::now_s()).await?;
    file::replace_text(&out, &text)?;
    Ok(summary)
}

/// The value of the header line `staging`.
pub(crate) fn staging(folder: &str, version: &str, commit: &str) -> Result<String, String> {
    if version.split('.').count() != 3 || !version.split('.').all(|p| p.parse::<u32>().is_ok()) {
        return Err(format!("the version {version} is not MAJOR.MINOR.PATCH"));
    }
    let hex = |b: u8| b.is_ascii_digit() || (b'a'..=b'f').contains(&b);
    if commit.len() != 40 || !commit.bytes().all(hex) {
        return Err("the commit is not 40 lower-case hex characters".to_owned());
    }
    Ok(format!("{folder} · bigbrotr {version} · commit {commit}"))
}

/// The admin of the ClickHouse of the installation in `dir`, whose port the host has at `address`
/// (docs/spec/security.md#secrets).
pub(crate) fn admin(dir: &Path, address: &str) -> Result<Client, String> {
    let secret = dir.join("secrets/ch_admin");
    let password =
        std::fs::read_to_string(&secret).map_err(|e| format!("read {}: {e}", secret.display()))?;
    Ok(Client::default()
        .with_url(format!("http://{address}"))
        .with_user("admin")
        .with_password(password.trim_end_matches(['\r', '\n']))
        .with_database("bigbrotr"))
}

/// The hold on the record of `ch` for a `build`, when `ch` can do what `build` does last: the scratch database is made and
/// dropped, so that a login that may not, a database in the way and a disk with no room are known before the hours of a
/// window. No other run of this host works on the record until the hold is dropped.
pub(crate) async fn may_build(ch: &Client) -> Result<Hold, String> {
    let hold = Hold::take(ch).await?;
    hold.make(ch).await?;
    let room = room(ch).await;
    hold.discard(ch).await?;
    room.map(|()| hold)
}

/// A client of `http://[user[:password]@]host[:port]/database`. Errors never repeat the URL: it holds a password.
fn client(url: &str) -> Result<Client, String> {
    let rest = url
        .strip_prefix("http://")
        .ok_or("the ClickHouse URL is not http://")?;
    let (authority, db) = rest
        .split_once('/')
        .ok_or("the ClickHouse URL names no database")?;
    let (user, host) = authority.rsplit_once('@').unwrap_or(("default", authority));
    let (user, password) = user.split_once(':').unwrap_or((user, ""));
    let db = db.trim_end_matches('/');
    if db.is_empty() || db.contains(['/', '?', '#']) {
        return Err("the path of the ClickHouse URL is not one database name".to_owned());
    }
    Ok(Client::default()
        .with_url(format!("http://{host}"))
        .with_user(user)
        .with_password(password)
        .with_database(db))
}

#[derive(clickhouse::Row, Deserialize)]
struct RelayRow {
    id: u32,
    url: String,
    host: u32,
    secret_path: u8,
}

#[derive(clickhouse::Row, Deserialize)]
struct Answered {
    relay: u32,
    attempts: u64,
    answered: u64,
}

#[derive(clickhouse::Row, Deserialize)]
struct History {
    relay: u32,
    ok: u64,
    bad: u64,
    /// Sessions of NIP-77 that ended `ok`.
    neg: u64,
}

#[derive(clickhouse::Row, Deserialize)]
struct Served {
    relay: u32,
    recent: u8,
    anon: u8,
}

#[derive(clickhouse::Row, Deserialize)]
struct Count {
    relay: u32,
    n: u64,
}

#[derive(clickhouse::Row, Deserialize)]
struct Pair {
    pubkey: String,
    url: String,
}

#[derive(clickhouse::Row, Deserialize)]
struct Kind0 {
    relay: u32,
    pubkey: String,
}

/// Why relays are not on the list, counted per criterion; a relay counts under each criterion it fails.
#[derive(Default)]
struct Out {
    answered: usize,
    history: usize,
    event: usize,
    auth: usize,
    state: usize,
    secret: usize,
    passing: usize,
    asked: usize,
}

/// Reads the record of the window and returns the file and the summary line.
pub(crate) async fn build(
    ch: &Client,
    hold: &Hold,
    (from, to): (u64, u64),
    staging: &str,
    exclude: &Exclude,
    now: u64,
) -> Result<(String, String), String> {
    let q = |sql: &str| ch.query(sql).param("f", from).param("t", to);
    let err = |what: &'static str| move |e: clickhouse::error::Error| format!("{what}: {e}");
    // A DateTime64 column in the window.
    let within = |col: &str| {
        format!(
            "{col} >= toDateTime64({{f:UInt64}}, 3, 'UTC') AND {col} < toDateTime64({{t:UInt64}}, 3, 'UTC')"
        )
    };

    let (rounds, rounds_ok, measured): (u64, u64, u64) = q(
        "SELECT toUInt64(count()), toUInt64(countIf(status = 'ok')), \
                toUInt64(intDiv(sumIf(least(toUnixTimestamp64Milli(finished), {t:Int64} * 1000) \
                                    - greatest(toUnixTimestamp64Milli(started), {f:Int64} * 1000), status = 'ok'), 1000)) \
         FROM rounds WHERE started < toDateTime64({t:UInt64}, 3, 'UTC') AND finished > toDateTime64({f:UInt64}, 3, 'UTC')",
    )
    .fetch_one()
    .await
    .map_err(err("rounds"))?;
    if measured * 10 < (to - from) * 9 {
        return Err(format!(
            "the census measured {} min of the {} min of the window, and a list needs 90% of them: the installation was \
             stopped or installed again, or its canary failed ({rounds_ok} of {rounds} rounds are ok)",
            measured / 60,
            (to - from) / 60
        ));
    }
    let relays: Vec<RelayRow> = ch
        .query("SELECT id, url, host, secret_path FROM relay_urls FINAL WHERE network != 'import' ORDER BY id")
        .fetch_all()
        .await
        .map_err(err("relays"))?;
    let states: Vec<u32> = ch
        .query(
            "SELECT relay_url_id FROM relay_state_log GROUP BY relay_url_id \
             HAVING argMax(to_state, at) IN ('alias', 'excluded')",
        )
        .fetch_all()
        .await
        .map_err(err("relay_state_log"))?;
    let answered: Vec<Answered> = q(&format!(
        "SELECT o.relay_url_id AS relay_url_id, toUInt64(countIf(ifNull(r.void, 0) = 0)) AS attempts, \
                toUInt64(countIf(ifNull(r.void, 0) = 0 AND o.status = 'ok' AND ifNull(r.answered, 0) = 1)) AS answered \
         FROM (SELECT relay_url_id, round, status FROM checks \
               WHERE type = 'open' AND status IN ('ok', 'fail') \
                 AND {open_at} \
                 AND NOT (status = 'fail' AND reason = 'http' \
                          AND (http_status IN (429, 403) OR (http_status = 503 AND retry_after IS NOT NULL))) \
                 AND round IN (SELECT round FROM rounds WHERE status = 'ok')) AS o \
         LEFT JOIN (SELECT relay_url_id, round, \
                           toUInt8(max(status = 'ok' OR auth_challenge = 1 \
                                       OR (status = 'fail' AND reason IN ({CLOSED_ANSWERS})))) AS answered, \
                           toUInt8(max(status = 'unknown' OR (status = 'fail' AND reason IN ('rate-limited', 'blocked')))) AS void \
                    FROM checks WHERE type = 'read' \
                      AND at >= toDateTime64({{f:UInt64}}, 3, 'UTC') \
                    GROUP BY relay_url_id, round) AS r ON o.relay_url_id = r.relay_url_id AND o.round = r.round \
         GROUP BY o.relay_url_id SETTINGS join_use_nulls = 1",
        open_at = within("at"),
    ))
    .fetch_all()
    .await
    .map_err(err("answered rounds"))?;
    let history: Vec<History> = q(&format!(
        "SELECT relay, toUInt64(countIf(status = 'ok')) AS ok, \
                toUInt64(countIf(status IN ('violation', 'inconsistent'))) AS bad, \
                toUInt64(countIf(status = 'ok' AND method = 'neg')) AS neg \
         FROM sessions FINAL WHERE method IN ('req', 'neg') AND {} GROUP BY relay",
        within("started")
    ))
    .fetch_all()
    .await
    .map_err(err("history sessions"))?;
    let served: Vec<Served> = q(&format!(
        "SELECT relay, toUInt8(max(first_seen >= toDateTime64({{c:UInt64}}, 3, 'UTC'))) AS recent, \
                toUInt8(max(method IN ('live', 'req'))) AS anon \
         FROM sightings WHERE src = 0 AND method IN ({SERVED}) AND {} GROUP BY relay",
        within("first_seen")
    ))
    .param("c", from.max(to.saturating_sub(WEEK_S)))
    .fetch_all()
    .await
    .map_err(err("sightings of the window"))?;
    let auth: Vec<u32> = q(&format!(
        "SELECT DISTINCT relay_url_id FROM checks WHERE type = 'read' \
           AND reason IN ('auth-required', 'payment-required') AND {}",
        within("at")
    ))
    .fetch_all()
    .await
    .map_err(err("read checks"))?;

    let pass = |rows: &[u32]| rows.iter().copied().collect::<HashSet<u32>>();
    let answered_ok = pass(
        &answered
            .iter()
            .filter(|a| a.attempts > 0 && a.answered * 10 >= a.attempts * 9)
            .map(|a| a.relay)
            .collect::<Vec<_>>(),
    );
    let history_ok = pass(
        &history
            .iter()
            .filter(|h| h.ok > 0 && h.bad == 0)
            .map(|h| h.relay)
            .collect::<Vec<_>>(),
    );
    let event_ok = pass(
        &served
            .iter()
            .filter(|s| s.recent == 1)
            .map(|s| s.relay)
            .collect::<Vec<_>>(),
    );
    let anon_ok = pass(
        &served
            .iter()
            .filter(|s| s.anon == 1)
            .map(|s| s.relay)
            .collect::<Vec<_>>(),
    );
    let (auth, states) = (pass(&auth), pass(&states));
    let mut out = Out::default();
    let mut eligible: Vec<&RelayRow> = Vec::new();
    for r in &relays {
        // A URL that the rules of today refuse is no canonical one, so it can be on no list.
        let url = bigbrotr_core::url::canonical(&r.url);
        let asked = url.as_ref().map_or(true, |u| exclude.holds(u));
        let passing = url.is_ok_and(|u| list::passing(&u));
        let fails = [
            (!answered_ok.contains(&r.id), &mut out.answered),
            (!history_ok.contains(&r.id), &mut out.history),
            (!event_ok.contains(&r.id), &mut out.event),
            (
                !anon_ok.contains(&r.id) || auth.contains(&r.id),
                &mut out.auth,
            ),
            (states.contains(&r.id), &mut out.state),
            (r.secret_path != 0, &mut out.secret),
            (passing, &mut out.passing),
            (asked, &mut out.asked),
        ];
        let mut ok = true;
        for (fail, n) in fails {
            if fail {
                *n += 1;
                ok = false;
            }
        }
        if ok {
            eligible.push(r);
        }
    }

    // The distinct events of the window: per relay, in all, and the (event, relay) pairs.
    let per_relay: Vec<Count> = q("SELECT relay, toUInt64(uniqExact(id)) AS n FROM sightings \
         WHERE src = 0 AND created_at >= {f:UInt64} AND created_at < {t:UInt64} GROUP BY relay")
    .fetch_all()
    .await
    .map_err(err("events per relay"))?;
    let (events, pairs): (u64, u64) = q(
        "SELECT toUInt64(uniqExact(id)), toUInt64(uniqExact(id, relay)) FROM sightings \
         WHERE src = 0 AND created_at >= {f:UInt64} AND created_at < {t:UInt64}",
    )
    .fetch_one()
    .await
    .map_err(err("events of the window"))?;
    let per_relay: HashMap<u32, u64> = per_relay.into_iter().map(|c| (c.relay, c.n)).collect();

    let [low, high] = nip77_share(&relays, &history, &per_relay);

    // Declaring authors: the input of write_relay_span (docs/spec/statistics.md#write-relay-span), its future rule
    // and its order at equal created_at, then the spans that overlap the window.
    let declared: Vec<Pair> = q(
        "WITH v AS ( \
           SELECT e.pubkey AS pubkey, e.created_at AS created_at, e.id AS id, argMax(e.tags, e.level) AS tags, \
                  max(e.level) AS level, min(e.insert_day) AS insert_day \
           FROM events AS e WHERE e.kind = 10002 GROUP BY e.pubkey, e.created_at, e.id), \
         a AS ( \
           SELECT created_at, id, min(first_seen) AS fs FROM sightings \
           WHERE (created_at, id) IN (SELECT created_at, id FROM v) GROUP BY created_at, id), \
         c AS ( \
           SELECT v.pubkey AS pubkey, v.created_at AS created_at, v.tags AS tags, v.level AS level, \
                  leadInFrame(v.created_at, 1, toUInt64(18446744073709551615)) \
                    OVER (PARTITION BY v.pubkey ORDER BY v.created_at ASC, v.id DESC \
                          ROWS BETWEEN CURRENT ROW AND UNBOUNDED FOLLOWING) AS t_to \
           FROM v LEFT JOIN a ON a.created_at = v.created_at AND a.id = v.id \
           WHERE v.created_at <= toUInt64(toUnixTimestamp(ifNull(a.fs, toDateTime64(toDate(v.insert_day) + 1, 3, 'UTC')))) + 86400) \
         SELECT DISTINCT hex(pubkey) AS pubkey, t[2] AS url FROM c ARRAY JOIN tags AS t \
         WHERE level != 'meta' AND t[1] = 'r' AND length(t) >= 2 AND (length(t) = 2 OR t[3] IN ('', 'write')) \
           AND created_at < {t:UInt64} AND t_to > {f:UInt64} AND t_to > created_at \
         SETTINGS join_use_nulls = 1",
    )
    .fetch_all()
    .await
    .map_err(err("kind 10002 versions"))?;
    // Kind 0 authors: authors with no stored kind 10002 whose kind 0 a relay served in the window.
    let kind0: Vec<Kind0> = q(&format!(
        "SELECT DISTINCT s.relay AS relay, hex(e.pubkey) AS pubkey FROM sightings AS s \
         INNER JOIN (SELECT DISTINCT created_at, id, pubkey FROM events WHERE kind = 0 \
                     AND pubkey NOT IN (SELECT pubkey FROM events WHERE kind = 10002)) AS e \
           ON s.created_at = e.created_at AND s.id = e.id \
         WHERE s.kind = 0 AND s.src = 0 AND s.method IN ({SERVED}) AND {}",
        within("s.first_seen")
    ))
    .fetch_all()
    .await
    .map_err(err("kind 0 authors"))?;

    // The input of the order. A declared URL counts in its canonical form (URL rules v1), as write_relay_span
    // stores it; a URL that the rules refuse names no relay.
    let index: HashMap<&str, usize> = eligible
        .iter()
        .enumerate()
        .map(|(i, r)| (r.url.as_str(), i))
        .collect();
    let by_id: HashMap<u32, usize> = eligible
        .iter()
        .enumerate()
        .map(|(i, r)| (r.id, i))
        .collect();
    let mut authors: HashMap<String, u32> = HashMap::new();
    let mut number = |pk: String| {
        let n = u32::try_from(authors.len()).unwrap_or(u32::MAX);
        *authors.entry(pk).or_insert(n)
    };
    let mut input: Vec<Relay> = eligible
        .iter()
        .map(|r| Relay {
            url: r.url.clone(),
            host: r.host,
            events: per_relay.get(&r.id).copied().unwrap_or(0),
            declarers: Vec::new(),
            kind0: Vec::new(),
        })
        .collect();
    for p in declared {
        let Ok(u) = bigbrotr_core::url::canonical(&p.url) else {
            continue;
        };
        if let Some(&i) = index.get(u.as_str()) {
            input[i].declarers.push(number(p.pubkey));
        }
    }
    for k in kind0 {
        if let Some(&i) = by_id.get(&k.relay) {
            input[i].kind0.push(number(k.pubkey));
        }
    }
    let list = greedy::order(&input);

    // The two numbers of each line: the events whose first listed relay is line k, from one read.
    let ids: Vec<u32> = list.iter().map(|&i| eligible[i].id).collect();
    let ranks: Vec<u32> = (1..=u32::try_from(ids.len()).unwrap_or(u32::MAX)).collect();
    let first: Vec<Count> = q(
        "SELECT r AS relay, toUInt64(count()) AS n FROM ( \
           SELECT min(transform(relay, {ids:Array(UInt32)}, {ranks:Array(UInt32)}, toUInt32(0))) AS r FROM ( \
             SELECT created_at, id, relay FROM sightings \
             WHERE src = 0 AND created_at >= {f:UInt64} AND created_at < {t:UInt64} \
               AND has({ids:Array(UInt32)}, relay)) \
           GROUP BY created_at, id) \
         GROUP BY r",
    )
    .param("ids", &ids)
    .param("ranks", &ranks)
    .fetch_all()
    .await
    .map_err(err("events of the listed relays"))?;
    let first: HashMap<u32, u64> = first.into_iter().map(|c| (c.relay, c.n)).collect();
    let firsts: Vec<u64> = ranks
        .iter()
        .map(|r| first.get(r).copied().unwrap_or(0))
        .collect();
    let listed_events: Vec<u64> = list.iter().map(|&i| input[i].events).collect();
    let numbers = greedy::lines(&firsts, &listed_events, events);

    let bytes = bytes(ch, hold).await?;

    let days = (to - from) as f64 / 86_400.0;
    let mut text = String::new();
    let mut line = |k: &str, v: String| text.push_str(&format!("# {k}: {v}\n"));
    line("date", file::date(now));
    line("staging", staging.to_owned());
    line("criteria", CRITERIA.to_owned());
    line(
        "window",
        format!("{}/{}", file::minute(from), file::minute(to)),
    );
    line("network_rate", format!("{:.0}", events as f64 / days));
    line("relays_per_event", format!("{:.2}", ratio(pairs, events)));
    line("nip77_share", format!("{low:.2} {high:.2}"));
    for (name, share, per_event, large) in &bytes.groups {
        line(
            "bytes",
            format!("{name} {share:.3} {per_event:.0} {large:.0}"),
        );
    }
    line("bytes", format!("total 1 {:.0}", bytes.total));
    line("text", format!("{:.0} {:.0}", bytes.text.0, bytes.text.1));
    let all = bytes.text_all;
    line("text_all", format!("{:.0} {:.0}", all.0, all.1));
    for (&i, (share, mean)) in list.iter().zip(&numbers) {
        text.push_str(&format!("{}  # {share:.6} {mean:.6}\n", input[i].url));
    }

    let summary = format!(
        "build: {} lines; {} relays, {} pass every criterion; not passed: answered {}, history {}, event {}, \
         AUTH or payment {}, alias or blocked {}, secret path {}, name that does not last or path of a bot {}, left out on request {}; {} left out as a \
         second URL of a listed host; {} distinct events in the window; {rounds_ok} of {rounds} rounds of the window are ok",
        list.len(),
        relays.len(),
        eligible.len(),
        out.answered,
        out.history,
        out.event,
        out.auth,
        out.state,
        out.secret,
        out.passing,
        out.asked,
        eligible.len() - list.len(),
        events
    );
    list::check(&text, exclude).map_err(|e| format!("no list was written: {e}; {summary}"))?;
    Ok((text, summary))
}

/// The share `f` of the copies of the window on relays whose NIP-77 session completes (docs/spec/collect.md#nip77), with
/// every URL counted and with one URL per host, the shortest: the lower one first. A relay that had no history session in
/// the window was not asked, so its copies are in no sum.
fn nip77_share(relays: &[RelayRow], history: &[History], copies: &HashMap<u32, u64>) -> [f64; 2] {
    let completes: HashMap<u32, bool> = history.iter().map(|h| (h.relay, h.neg > 0)).collect();
    let mut asked: Vec<(&RelayRow, bool)> = relays
        .iter()
        .filter_map(|r| Some((r, *completes.get(&r.id)?)))
        .collect();
    let share = |of: &[(&RelayRow, bool)]| {
        let n = |r: &RelayRow| copies.get(&r.id).copied().unwrap_or(0);
        let on = of.iter().filter(|(_, neg)| *neg).map(|(r, _)| n(r)).sum();
        ratio(on, of.iter().map(|(r, _)| n(r)).sum())
    };
    let every = share(&asked);
    asked.sort_by_key(|(r, _)| (r.host, r.url.len(), &r.url));
    asked.dedup_by_key(|(r, _)| r.host);
    let one = share(&asked);
    [every.min(one), every.max(one)]
}

fn ratio(a: u64, b: u64) -> f64 {
    if b == 0 { 0.0 } else { a as f64 / b as f64 }
}

/// The working tables of the jobs (docs/spec/statistics.md#working-new), with their `_slice`, `_next` and `_part`: they hold the
/// rows of the last run, not of the record, so they are no part of its bytes per event.
const WORKING: [&str; 17] = [
    "day_bodies",
    "day_pairs",
    "day_events",
    "day_new",
    "day_tags",
    "day_faults",
    "list_versions",
    "month_bodies",
    "month_events",
    "author_month_work",
    "holder_groups",
    "absence_pairs",
    "rank_seeds",
    "rank_targets",
    "rank_follows",
    "rank_nodes",
    "rank_scores",
];

/// The bytes lines of the header (docs/spec/data.md#kind-group-ids).
struct Bytes {
    /// Per group: its share of the stored events, the bytes of its `events` rows per event, and those of them that are
    /// contents above 16 KiB of kinds that people do not read.
    groups: Vec<(&'static str, f64, f64, f64)>,
    /// The bytes of every table of the database but the working ones, per stored event.
    total: f64,
    /// The content of the readable kinds per stored event of the groups, uncompressed and compressed, and that of every
    /// kind.
    text: (f64, f64),
    text_all: (f64, f64),
}

/// Each group's rows copied into a scratch table with the DDL of `events` (`CREATE TABLE … AS`, in wide parts),
/// merged with `OPTIMIZE FINAL`, and the bytes on disk of its active parts over its rows. The scratch database is dropped at
/// the end, also after an error.
async fn bytes(ch: &Client, hold: &Hold) -> Result<Bytes, String> {
    hold.make(ch).await?;
    let result = measure(ch, &hold.record, &hold.name).await;
    let dropped = hold.discard(ch).await;
    let measured = result?;
    dropped?;
    Ok(measured)
}

/// Whether the disk of the record has room for the copies of `measure` above the history guard, so that they stop nothing
/// on the installation (docs/spec/flow.md#disk). A copy has its texts in two columns more, and `OPTIMIZE` writes it once
/// again beside itself: at most 4 times the bytes of `events`.
async fn room(ch: &Client) -> Result<(), String> {
    let (free, events, refuse): (u64, u64, u64) = ch
        .query(
            "SELECT disk.free, \
                    assumeNotNull((SELECT toUInt64(sum(bytes_on_disk)) FROM system.parts \
                                   WHERE active AND database = currentDatabase() AND table = 'events')), \
                    greatest( \
                      toUInt64OrZero(extract(engine_full, 'min_free_disk_bytes_to_perform_insert = ([0-9]+)')), \
                      toUInt64(toFloat64OrZero(extract(engine_full, \
                        'min_free_disk_ratio_to_perform_insert = ([0-9.e+-]+)')) * disk.total)) \
             FROM system.tables AS t, \
                  (SELECT min(free_space) AS free, argMin(total_space, free_space) AS total FROM system.disks \
                   WHERE name IN (SELECT arrayJoin(disks) FROM system.storage_policies \
                                  WHERE policy_name = 'record')) AS disk \
             WHERE t.database = currentDatabase() AND t.name = 'events'",
        )
        .fetch_one()
        .await
        .map_err(|e| format!("the room on the disk of the record: {e}"))?;
    let (copies, guard) = (events.saturating_mul(4), disk::thresholds(refuse).history);
    if free < copies.saturating_add(guard) {
        let gb = |bytes: u64| bytes.div_ceil(1_000_000_000);
        return Err(format!(
            "the disk of the record has {} GB free: the copies of the events by kind group take up to {} GB, and history \
             stops on the installation below {} GB",
            free / 1_000_000_000,
            gb(copies),
            gb(guard)
        ));
    }
    Ok(())
}

async fn measure(ch: &Client, db: &str, scratch: &str) -> Result<Bytes, String> {
    let err = |what: &'static str| {
        move |e: clickhouse::error::Error| format!("bytes per kind group, {what}: {e}")
    };
    room(ch).await?;
    let mut groups = Vec::new();
    let readable = READABLE.map(|k| k.0.to_string()).join(", ");
    let (mut rows_all, mut text) = (0u64, [0u64; 4]);
    for (name, kinds) in kind_groups() {
        let table = format!("{scratch}.{name}");
        let run = |sql: String| async move { ch.query(&sql).execute().await };
        run(format!("CREATE TABLE {table} AS {db}.events"))
            .await
            .map_err(err("create"))?;
        // Wide parts: the engine counts the bytes of each column only there, and the text lines need them. A part of the
        // record over 10 MB (min_bytes_for_wide_part) is wide already. The column and the index of the search are no
        // bytes of the record: the binary adds them from the text lines (docs/spec/config.md#search-cost).
        run(format!(
            "ALTER TABLE {table} MODIFY SETTING min_bytes_for_wide_part = 0, min_rows_for_wide_part = 0, \
             exclude_materialize_skip_indexes_on_merge = 'search_text'"
        ))
        .await
        .map_err(err("wide parts"))?;
        run(format!(
            "ALTER TABLE {table} MODIFY COLUMN search_text String \
             MATERIALIZED if(kind IN ({readable}), content, '') CODEC(ZSTD(3))"
        ))
        .await
        .map_err(err("the readable kinds"))?;
        // The third number of the line, the limit of `config::seeds::LARGE` in the binary: no bytes of the record too.
        run(format!(
            "ALTER TABLE {table} ADD COLUMN large String \
             MATERIALIZED if(content_len > 16384 AND kind NOT IN ({readable}), content, '') CODEC(ZSTD(6))"
        ))
        .await
        .map_err(err("the large contents"))?;
        run(format!(
            "INSERT INTO {table} SELECT * FROM {db}.events WHERE {kinds} \
             SETTINGS exclude_materialize_skip_indexes_on_insert = 'search_text'"
        ))
        .await
        .map_err(err("copy"))?;
        run(format!("OPTIMIZE TABLE {table} FINAL"))
            .await
            .map_err(err("merge"))?;
        let (rows, large_rows): (u64, u64) = ch
            .query(&format!(
                "SELECT toUInt64(count()), toUInt64(countIf(large != '')) FROM {table}"
            ))
            .fetch_one()
            .await
            .map_err(err("rows"))?;
        let (bytes, large, plain, packed, plain_all, packed_all): (u64, u64, u64, u64, u64, u64) = ch
            .query(
                "SELECT toUInt64(sum(bytes_on_disk) - any(t.packed) - any(t.large)), any(t.large), any(t.plain), \
                        any(t.packed), any(t.plain_all), any(t.packed_all) \
                 FROM system.parts, \
                      (SELECT sumIf(column_data_uncompressed_bytes, column = 'search_text') AS plain, \
                              sumIf(column_data_compressed_bytes, column = 'search_text') AS packed, \
                              sumIf(column_data_compressed_bytes, column = 'large') AS large, \
                              sumIf(column_data_uncompressed_bytes, column = 'content') AS plain_all, \
                              sumIf(column_data_compressed_bytes, column = 'content') AS packed_all \
                       FROM system.parts_columns \
                       WHERE database = {d:String} AND table = {n:String} AND active) AS t \
                 WHERE database = {d:String} AND table = {n:String} AND active",
            )
            .param("d", scratch)
            .param("n", name)
            .fetch_one()
            .await
            .map_err(err("parts"))?;
        run(format!("DROP TABLE {table} SYNC {NO_DROP_LIMIT}"))
            .await
            .map_err(err("drop"))?;
        // A column of empty texts takes some bytes too.
        let large = if large_rows == 0 { 0 } else { large };
        groups.push((name, rows, ratio(bytes, rows), ratio(large, rows)));
        rows_all += rows;
        for (sum, of_group) in text.iter_mut().zip([plain, packed, plain_all, packed_all]) {
            *sum += of_group;
        }
    }
    let (all, stored): (u64, u64) = ch
        .query(
            "SELECT toUInt64(sum(bytes_on_disk) - ifNull((SELECT sum(data_compressed_bytes) \
                    FROM system.data_skipping_indices \
                    WHERE database = currentDatabase() AND name = 'search_text'), 0) \
                    - ifNull((SELECT sum(data_compressed_bytes) FROM system.columns \
                    WHERE database = currentDatabase() AND name = 'search_text'), 0)), \
                    assumeNotNull((SELECT toUInt64(count()) FROM events FINAL)) \
             FROM system.parts WHERE database = currentDatabase() AND active \
               AND NOT match(table, {working:String})",
        )
        .param(
            "working",
            format!("^({})$|_(slice|next|part)$", WORKING.join("|")),
        )
        .fetch_one()
        .await
        .map_err(err("parts of the record"))?;
    // The installation goes on with its work, so the record grows between two copies: a share is of the events that were
    // copied, and the four add up to 1.
    let groups = groups
        .into_iter()
        .map(|(name, rows, bytes, large)| (name, ratio(rows, rows_all), bytes, large));
    Ok(Bytes {
        groups: groups.collect(),
        total: ratio(all, stored),
        text: (ratio(text[0], rows_all), ratio(text[1], rows_all)),
        text_all: (ratio(text[2], rows_all), ratio(text[3], rows_all)),
    })
}

/// The self-test: the atomic write, the order against a full scan, and a fixture record whose list is computed by
/// hand, in a database of its own with every migration and the real users (store's TempDb).
async fn self_test() -> Result<String, String> {
    // The file module and the order are pure; their self-tests run first.
    crate::file::self_test()?;
    crate::greedy::self_test()?;
    crate::fixture::run().await
}
