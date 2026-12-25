//! What a serve says of its installation without ClickHouse (docs/spec/api.md#res-status): the status from the rows of
//! PostgreSQL, over a connection of its own, and the configuration that it loaded.

use std::time::SystemTime;

use bigbrotr_core::doc::{Last, StatusDoc, StatusHoursDoc};
use bigbrotr_store::coordination::Coordination;
use tokio::sync::Mutex;

use crate::config::{ConfigDoc, Loaded};
use crate::meta::About;
use crate::status::{Limits, ScreenLine};
use crate::{Query, ReadError};

/// What every page says of the installation around its own document.
pub struct Frame {
    /// `[identity] name`.
    pub name: Option<String>,
    /// The hash of what this serve loaded (docs/spec/config.md#reload).
    pub config_hash: String,
    /// What relays read in each connection and request (docs/spec/config.md#identity).
    pub user_agent: String,
    /// The first screen of `bigbrotr status` for a document.
    pub screen: fn(&StatusDoc) -> Vec<ScreenLine>,
}

/// A `Query` needs both engines at its start, so this holds none.
pub struct Installation {
    coordination: Mutex<Coordination>,
    limits: Limits,
    loaded: Loaded,
    /// What `Query::meta` takes of the file and the build.
    pub about: About,
    frame: Frame,
}

impl Installation {
    pub fn new(
        coordination: Coordination,
        limits: Limits,
        loaded: Loaded,
        about: About,
        frame: Frame,
    ) -> Installation {
        Installation {
            coordination: Mutex::new(coordination),
            limits,
            loaded,
            about,
            frame,
        }
    }

    pub fn name(&self) -> Option<&str> {
        self.frame.name.as_deref()
    }

    pub fn config_hash(&self) -> &str {
        &self.frame.config_hash
    }

    pub fn user_agent(&self) -> &str {
        &self.frame.user_agent
    }

    /// The lines of `bigbrotr status` for `doc`.
    pub fn screen(&self, doc: &StatusDoc) -> Vec<ScreenLine> {
        (self.frame.screen)(doc)
    }

    /// `bigbrotr.status/1` of now.
    pub async fn status(&self) -> Result<StatusDoc, ReadError> {
        let mut coordination = self.coordination.lock().await;
        Query::status(&mut coordination, &self.limits, SystemTime::now()).await
    }

    /// `bigbrotr.status.hours/1` of now.
    pub async fn hours(&self, last: Last) -> Result<StatusHoursDoc, ReadError> {
        let mut coordination = self.coordination.lock().await;
        Query::status_hours(&mut coordination, last, SystemTime::now()).await
    }

    /// `bigbrotr.config/1` of now.
    pub async fn config(&self) -> Result<ConfigDoc, ReadError> {
        let mut coordination = self.coordination.lock().await;
        Query::config(&mut coordination, &self.loaded, SystemTime::now()).await
    }
}
