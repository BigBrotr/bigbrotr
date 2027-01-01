//! What a serve says of its installation without ClickHouse (docs/spec/api.md#res-status): the status from the rows of
//! PostgreSQL, over a connection of its own, and the configuration as the last `bigbrotr config env` read it.

use std::sync::{Arc, PoisonError, RwLock};

use bigbrotr_core::clock;
use bigbrotr_core::doc::{Last, StatusDoc, StatusHoursDoc};
use bigbrotr_store::coordination::Coordination;
use tokio::sync::Mutex;

use crate::config::{ConfigDoc, Loaded};
use crate::meta::About;
use crate::reader::whole;
use crate::status::Limits;
use crate::{Query, ReadError};

/// What the whole `bigbrotr.toml` gives the documents: a key that no request of a serve needs changes only this.
pub struct Shown {
    pub limits: Limits,
    pub loaded: Loaded,
}

/// A `Query` needs both engines at its start, so this holds none.
pub struct Installation {
    coordination: Mutex<Coordination>,
    shown: RwLock<Arc<Shown>>,
    /// What `Query::meta` takes of the file and the build.
    pub about: About,
    /// `[identity] name`.
    name: Option<String>,
}

impl Installation {
    pub fn new(
        coordination: Coordination,
        shown: Shown,
        about: About,
        name: Option<String>,
    ) -> Installation {
        Installation {
            coordination: Mutex::new(coordination),
            shown: RwLock::new(Arc::new(shown)),
            about,
            name,
        }
    }

    /// From now on the documents have what the file says since its last change.
    pub fn show(&self, shown: Shown) {
        *self.shown.write().unwrap_or_else(PoisonError::into_inner) = Arc::new(shown);
    }

    fn shown(&self) -> Arc<Shown> {
        Arc::clone(&self.shown.read().unwrap_or_else(PoisonError::into_inner))
    }

    pub fn name(&self) -> Option<&str> {
        self.name.as_deref()
    }

    /// The pubkeys from which the ranking starts, by the file: `[rank] seeds`.
    pub fn start_pubkeys(&self) -> u64 {
        let shown = self.shown();
        let seeds = shown
            .loaded
            .values
            .iter()
            .find(|one| one.key == "rank.seeds");
        let seeds = seeds.and_then(|one| one.value.as_array());
        seeds.map_or(0, |seeds| whole(seeds.len()))
    }

    /// `bigbrotr.status/1` of now.
    pub async fn status(&self) -> Result<StatusDoc, ReadError> {
        let (shown, mut coordination) = (self.shown(), self.coordination.lock().await);
        Query::status(&mut coordination, &shown.limits, clock::now()).await
    }

    /// `bigbrotr.status.hours/1` of now.
    pub async fn hours(&self, last: Last) -> Result<StatusHoursDoc, ReadError> {
        let mut coordination = self.coordination.lock().await;
        Query::status_hours(&mut coordination, last, clock::now()).await
    }

    /// `bigbrotr.config/1` of now.
    pub async fn config(&self) -> Result<ConfigDoc, ReadError> {
        let (shown, mut coordination) = (self.shown(), self.coordination.lock().await);
        Query::config(&mut coordination, &shown.loaded, clock::now()).await
    }
}
