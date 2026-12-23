//! What a serve says of its installation without ClickHouse (docs/spec/api.md#res-status): the status from the rows of
//! PostgreSQL, over a connection of its own, and the configuration that it loaded.

use std::time::SystemTime;

use bigbrotr_core::doc::StatusDoc;
use bigbrotr_store::coordination::Coordination;
use tokio::sync::Mutex;

use crate::config::{ConfigDoc, Loaded};
use crate::status::Limits;
use crate::{Query, ReadError};

/// A `Query` needs both engines at its start, so this holds none.
pub struct Installation {
    coordination: Mutex<Coordination>,
    limits: Limits,
    loaded: Loaded,
    /// `[identity] name`.
    name: Option<String>,
    /// The hash of what this serve loaded (docs/spec/config.md#reload).
    config_hash: String,
}

impl Installation {
    pub fn new(
        coordination: Coordination,
        limits: Limits,
        loaded: Loaded,
        name: Option<String>,
        config_hash: String,
    ) -> Installation {
        Installation {
            coordination: Mutex::new(coordination),
            limits,
            loaded,
            name,
            config_hash,
        }
    }

    pub fn name(&self) -> Option<&str> {
        self.name.as_deref()
    }

    pub fn config_hash(&self) -> &str {
        &self.config_hash
    }

    /// `bigbrotr.status/1` of now.
    pub async fn status(&self) -> Result<StatusDoc, ReadError> {
        let mut coordination = self.coordination.lock().await;
        Query::status(&mut coordination, &self.limits, SystemTime::now()).await
    }

    /// `bigbrotr.config/1`.
    pub fn config(&self) -> ConfigDoc {
        Query::config(&self.loaded, SystemTime::now())
    }
}
