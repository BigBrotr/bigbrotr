//! `endpoint`: the result of step 1 of the path test, one row per (host, scheme, port, parent path), cached 30 days
//! (docs/spec/census.md#alias-test). The census runs the step; this keeps its result.

use std::time::SystemTime;

use tokio_postgres::GenericClient;

use super::text_enum;
use crate::{Error, pg_error};

text_enum! {
    Scheme {
        Ws = "ws",
        Wss = "wss",
    }
}

/// What the random path of a catch-all endpoint answered, for the document rule (docs/spec/census.md#document-rule).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Random {
    /// The access answer: `""`, `"auth"`, or the `CLOSED` prefix.
    pub access: String,
    /// Whether it returned an event.
    pub event: bool,
    /// The `doc_norm` of its NIP-11 document; `None` with no document.
    pub doc_norm: Option<[u8; 32]>,
}

/// The result of step 1. Only a catch-all endpoint has the answers of its random path: the type holds the rule "all
/// NULL when `catch_all` is not true" of docs/spec/data.md#postgresql.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Step1 {
    /// Not tested, or no result yet: `catch_all` NULL.
    NoResult,
    /// The host routes by path below the parent path: `catch_all` false.
    ByPath,
    CatchAll(Random),
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Endpoint {
    pub host: i32,
    pub scheme: Scheme,
    pub port: i32,
    /// `""` at the root, `/relay` for `/relay/x`.
    pub parent: String,
    pub step1: Step1,
    /// The time of the step; `None` when it was never made.
    pub catch_all_at: Option<SystemTime>,
}

/// Writes the row of `e`'s key: a new row, or every column of the row that has it.
pub async fn upsert(c: &impl GenericClient, e: &Endpoint) -> Result<(), Error> {
    let (catch_all, random) = match &e.step1 {
        Step1::NoResult => (None, None),
        Step1::ByPath => (Some(false), None),
        Step1::CatchAll(r) => (Some(true), Some(r)),
    };
    let access = random.map(|r| r.access.as_str());
    let event = random.map(|r| r.event);
    let doc_norm = random.and_then(|r| r.doc_norm.as_ref()).map(|d| &d[..]);
    c.execute(
        "INSERT INTO endpoint (host, scheme, port, parent, catch_all, catch_all_at, random_access, random_event, \
           random_doc_norm) VALUES ($1, $2, $3, $4, $5, $6, $7, $8, $9) \
         ON CONFLICT (host, scheme, port, parent) DO UPDATE SET catch_all = EXCLUDED.catch_all, \
           catch_all_at = EXCLUDED.catch_all_at, random_access = EXCLUDED.random_access, \
           random_event = EXCLUDED.random_event, random_doc_norm = EXCLUDED.random_doc_norm",
        &[
            &e.host,
            &e.scheme.as_str(),
            &e.port,
            &e.parent,
            &catch_all,
            &e.catch_all_at,
            &access,
            &event,
            &doc_norm,
        ],
    )
    .await
    .map_err(pg_error("upsert an endpoint"))?;
    Ok(())
}
