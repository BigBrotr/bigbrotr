//! The pages under one relay (docs/spec/api.md#res-relay): its checks (`-/checks`) and its sessions (`-/sessions`),
//! newest first. Each page reads the rows after its cursor from ClickHouse, in the order of its key, so a walk gives
//! every row once whatever the size of the history.

use std::net::Ipv6Addr;

use bigbrotr_core::doc::{
    CheckItem, CheckType, ChecksDoc, ChecksFormat, SessionItem, SessionsDoc, SessionsFormat,
};
use bigbrotr_core::session::Status;
use bigbrotr_core::url::RelayUrl;
use bigbrotr_core::{Access, Method};
use serde::{Deserialize, Serialize};

use super::check::{self, ADDRESS, Check};
use super::registry::{self, Registered};
use super::{Door, LookupError, Reads, cursor};
use crate::census_reads::word;
use crate::{Store, ch_error};

/// The filters of `-/checks`: the check type, and the window of `at` in Unix milliseconds, both ends
/// included.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct CheckFilter {
    pub kind: Option<CheckType>,
    pub since_ms: Option<u64>,
    pub until_ms: Option<u64>,
}

/// The filters of `-/sessions`: the method, the status, and the window of `started` in Unix milliseconds, both ends
/// included.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct SessionFilter {
    pub method: Option<Method>,
    pub status: Option<Status>,
    pub since_ms: Option<u64>,
    pub until_ms: Option<u64>,
}

/// The relay of a page, and the hash that binds its cursors to the relay and the filter.
async fn subject(
    store: &Store,
    url: &RelayUrl,
    mut fields: cursor::Fields,
) -> Result<(Registered, String), LookupError> {
    let r = registry::one(store, url.as_str())
        .await?
        .ok_or(LookupError::NoRelay)?;
    fields.insert("relay", r.url.as_str().into());
    Ok((r, cursor::hash(&fields)))
}

/// The window as a condition on a column of milliseconds. A bound past `i64::MAX` is held to it: ClickHouse reads a
/// larger literal as a negative time, and up to it holds the time at 9999-12-31.
fn window(column: &str, since_ms: Option<u64>, until_ms: Option<u64>) -> String {
    let bound = |op: &str, at: Option<u64>| {
        at.map_or_else(String::new, |at| {
            let at = i64::try_from(at).unwrap_or(i64::MAX);
            format!(" AND {column} {op} fromUnixTimestamp64Milli({at})")
        })
    };
    bound(">=", since_ms) + &bound("<=", until_ms)
}

fn window_fields(f: &mut cursor::Fields, since_ms: Option<u64>, until_ms: Option<u64>) {
    if let Some(s) = since_ms {
        f.insert("since", s.into());
    }
    if let Some(u) = until_ms {
        f.insert("until", u.into());
    }
}

/// The key of a check row: `at`, then the type, the method, the monitor and the address of the rows of one instant (a
/// new edition of the address database is looked up for every address of a host at once).
type CheckKey = (i64, String, u8, u16, Ipv6Addr);

/// The checks of the relay of `url`, of both writers: its own rows and those of its host (`relay` 0), of them the `ssl`
/// rows of the port of the URL, with no `live` row (a bucket of collect's socket, never a check).
pub(super) async fn checks(
    door: Door<'_>,
    url: &RelayUrl,
    filter: &CheckFilter,
    limit: usize,
    after: Option<&str>,
) -> Result<ChecksDoc, LookupError> {
    let limit = limit.max(1);
    let mut fields = cursor::Fields::new();
    if let Some(k) = filter.kind {
        fields.insert("type", serde_word(&k).into());
    }
    window_fields(&mut fields, filter.since_ms, filter.until_ms);
    let (r, hash) = subject(door.store, url, fields).await?;
    let after: Option<CheckKey> = after
        .map(|c| cursor::key(c, &hash).ok_or(LookupError::Cursor))
        .transpose()?;
    // the type of a cursor is a word of the enum, never text of the client in the statement
    if let Some((_, t, ..)) = &after {
        word::<CheckType>(t, "read a cursor of checks").map_err(|_| LookupError::Cursor)?;
    }
    let reads = Reads::of(door).await?;
    let kind = match filter.kind {
        Some(k) => format!(" AND type = '{}'", serde_word(&k)),
        None => " AND type != 'live'".to_owned(),
    };
    let after_sql = if after.is_some() {
        format!(
            " AND (at < fromUnixTimestamp64Milli(?) OR (at = fromUnixTimestamp64Milli(?) \
               AND (toString(type), method, monitor, {ADDRESS}) > (?, ?, ?, toIPv6(?))))"
        )
    } else {
        String::new()
    };
    let mut query = reads
        .query(&check::select(&format!(
            "WHERE host = ? AND (relay = ? OR relay = 0) AND (type != 'ssl' OR port = ?){kind}{}{after_sql} \
             ORDER BY at DESC, toString(type), method, monitor, {ADDRESS} LIMIT ?",
            window("at", filter.since_ms, filter.until_ms)
        )))
        .bind(r.host.0)
        .bind(r.id)
        .bind(url.port());
    if let Some((at, t, method, monitor, ip)) = &after {
        query = query
            .bind(at)
            .bind(at)
            .bind(t)
            .bind(method)
            .bind(monitor)
            .bind(ip.to_string());
    }
    let rows: Vec<Check> = query
        .bind(limit.saturating_add(1))
        .fetch_all()
        .await
        .map_err(ch_error("read a page of checks"))?;
    let key = |c: &Check| -> CheckKey {
        let ip = c.ip.map_or(Ipv6Addr::UNSPECIFIED, Ipv6Addr::from);
        (c.at_ms, c.kind.clone(), c.method, c.monitor, ip)
    };
    let next = (rows.len() > limit)
        .then(|| rows.get(limit - 1).map(|c| cursor::next(key(c), &hash)))
        .flatten();
    let items: Vec<CheckItem> = rows
        .iter()
        .take(limit)
        .map(Check::item)
        .collect::<Result<_, _>>()?;
    Ok(ChecksDoc {
        format: ChecksFormat::V1,
        relay: r.url,
        items,
        next,
        plan: "checks".to_owned(),
        as_of_ms: reads.as_of().await?,
    })
}

/// An enum of `core` by the word that serde gives it: the word of its column.
fn serde_word<T: Serialize>(v: &T) -> String {
    serde_json::to_value(v)
        .ok()
        .and_then(|v| v.as_str().map(str::to_owned))
        .unwrap_or_default()
}

/// One row of `bb.session`, the words as text.
#[derive(clickhouse::Row, Deserialize)]
struct SessionRow {
    id: u64,
    method: String,
    access: String,
    t_from: u64,
    t_to: u64,
    started_ms: i64,
    ended_ms: Option<i64>,
    found: u64,
    missing: u64,
    status: String,
}

/// The sessions of the address of `url`, open ones included, by `started` and then by id, newest first.
pub(super) async fn sessions(
    door: Door<'_>,
    url: &RelayUrl,
    filter: &SessionFilter,
    limit: usize,
    after: Option<&str>,
) -> Result<SessionsDoc, LookupError> {
    let limit = limit.max(1);
    let mut fields = cursor::Fields::new();
    if let Some(m) = filter.method {
        fields.insert("method", m.as_str().into());
    }
    if let Some(s) = filter.status {
        fields.insert("status", serde_word(&s).into());
    }
    window_fields(&mut fields, filter.since_ms, filter.until_ms);
    let (r, hash) = subject(door.store, url, fields).await?;
    let after: Option<(i64, u64)> = after
        .map(|c| cursor::key(c, &hash).ok_or(LookupError::Cursor))
        .transpose()?;
    let reads = Reads::of(door).await?;
    let mut cond = window("started", filter.since_ms, filter.until_ms);
    if let Some(m) = filter.method {
        cond.push_str(&format!(" AND method = '{}'", m.as_str()));
    }
    if let Some(s) = filter.status {
        cond.push_str(&format!(" AND status = '{}'", serde_word(&s)));
    }
    if let Some((started, id)) = after {
        cond.push_str(&format!(
            " AND (toUnixTimestamp64Milli(started), id) < ({started}, {id})"
        ));
    }
    let rows: Vec<SessionRow> = reads
        .query(&format!(
            "SELECT id, toString(method) AS method, toString(access) AS access, t_from, t_to, \
               toUnixTimestamp64Milli(started) AS started_ms, toUnixTimestamp64Milli(ended) AS ended_ms, found, \
               missing, toString(status) AS status \
             FROM bb.session WHERE relay_id = ?{cond} \
             ORDER BY started DESC, id DESC LIMIT ?"
        ))
        .bind(r.id)
        .bind(limit.saturating_add(1))
        .fetch_all()
        .await
        .map_err(ch_error("read a page of sessions"))?;
    let next = (rows.len() > limit)
        .then(|| {
            rows.get(limit - 1)
                .map(|s| cursor::next((s.started_ms, s.id), &hash))
        })
        .flatten();
    let at = "read a page of sessions";
    let items = rows
        .iter()
        .take(limit)
        .map(|s| {
            Ok(SessionItem {
                id: s.id,
                method: word(&s.method, at)?,
                access: word::<Access>(&s.access, at)?,
                t_from: s.t_from,
                t_to: s.t_to,
                started_ms: s.started_ms,
                ended_ms: s.ended_ms,
                found: s.found,
                missing: s.missing,
                status: word(&s.status, at)?,
            })
        })
        .collect::<Result<_, crate::Error>>()?;
    Ok(SessionsDoc {
        format: SessionsFormat::V1,
        relay: r.url,
        items,
        next,
        plan: "sessions".to_owned(),
        as_of_ms: reads.as_of().await?,
    })
}
