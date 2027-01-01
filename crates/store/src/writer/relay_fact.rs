//! A fact of a relay with a value that it did not have before, as a row of `relay_facts`.

use bigbrotr_core::relay_fact::in_history;
use serde::{Deserialize, Serialize};

use crate::pg::rows::relay_fact::Fact;

#[derive(Clone, Debug, clickhouse::Row, Serialize, Deserialize)]
pub(super) struct Record {
    relay_url_id: u32,
    name: String,
    at: i64,
    value: String,
}

impl From<&Fact> for Record {
    fn from(f: &Fact) -> Record {
        Record {
            relay_url_id: f.relay.0,
            name: f.name.word().to_owned(),
            at: f.seen_ms,
            value: in_history(&f.value),
        }
    }
}
