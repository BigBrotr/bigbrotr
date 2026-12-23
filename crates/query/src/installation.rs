//! What a serve says of its installation without ClickHouse (docs/spec/api.md#res-status): the status from the rows of
//! PostgreSQL, over a connection of its own, and the configuration that it loaded.

use std::time::SystemTime;

use bigbrotr_core::doc::StatusDoc;
use bigbrotr_store::coordination::Coordination;
use tokio::sync::Mutex;

use crate::config::{ConfigDoc, Loaded};
use crate::status::{Limits, ScreenLine};
use crate::{Query, ReadError};

/// What a serve knows of its installation from its start.
pub struct About {
    pub limits: Limits,
    pub loaded: Loaded,
    /// `[identity] name`.
    pub name: Option<String>,
    /// The hash of what this serve loaded (docs/spec/config.md#reload).
    pub config_hash: String,
    /// The first screen of `bigbrotr status` for a document.
    pub screen: fn(&StatusDoc) -> Vec<ScreenLine>,
}

/// A `Query` needs both engines at its start, so this holds none.
pub struct Installation {
    coordination: Mutex<Coordination>,
    about: About,
}

impl Installation {
    pub fn new(coordination: Coordination, about: About) -> Installation {
        Installation {
            coordination: Mutex::new(coordination),
            about,
        }
    }

    pub fn name(&self) -> Option<&str> {
        self.about.name.as_deref()
    }

    pub fn config_hash(&self) -> &str {
        &self.about.config_hash
    }

    /// The lines of `bigbrotr status` for `doc`.
    pub fn screen(&self, doc: &StatusDoc) -> Vec<ScreenLine> {
        (self.about.screen)(doc)
    }

    /// `bigbrotr.status/1` of now.
    pub async fn status(&self) -> Result<StatusDoc, ReadError> {
        let mut coordination = self.coordination.lock().await;
        Query::status(&mut coordination, &self.about.limits, SystemTime::now()).await
    }

    /// `bigbrotr.config/1`.
    pub fn config(&self) -> ConfigDoc {
        Query::config(&self.about.loaded, SystemTime::now())
    }
}
