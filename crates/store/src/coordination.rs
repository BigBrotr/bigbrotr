//! `Coordination`: the status rows, from PostgreSQL alone, so `status` works while ClickHouse is down and shows the
//! last state while collect is stopped (docs/spec/flow.md#status, DECISIONS.md "The status rows"): their reads, the
//! writes of collect into `relay_status`, the tick and the host pause (docs/spec/collect.md#backoff), and the row of
//! each other role at its tick (`role_status`, docs/spec/data.md#postgresql). The user transitions of `relay add`,
//! `relay block` and `relay unblock` are in `registry`.
//!
//! One connection, opened again after it ended (a restart of PostgreSQL, a terminated backend): a read or an
//! idempotent write runs again once on the new connection, a count only when it did not go out (`pg::Again::Unless`).
//! Calls take the connection one at a time; a connect that timed out is the answer of each call that waited for it
//! (`pg::Timeouts`), so no call waits for more than one connect timeout of other calls.
//!
//! A read of more than one statement runs in one REPEATABLE READ READ ONLY transaction: its rows come from one
//! committed state, and it writes nothing. A call cancelled in flight drops the client, and the next call opens a new
//! connection; the old one closes once PostgreSQL has answered the queries already sent, and its open transaction is
//! rolled back then (`pg::Connection::run`).

use std::collections::{BTreeMap, HashMap};
use std::future::Future;
use std::time::SystemTime;

use bigbrotr_core::asks::Asked;
use bigbrotr_core::doc::RelayState;
use bigbrotr_core::named::NamedIn;
use bigbrotr_core::path::{Kept, Opens};
use bigbrotr_core::relay_check::Standing;
use bigbrotr_core::relay_fact::FactName;
use bigbrotr_core::same_relay::Compared;
use bigbrotr_core::url::{Network, RelayUrl, canonical};
use bigbrotr_core::{RelayId, Window};
use serde_json::Value;
use tokio_postgres::{Client, IsolationLevel, Transaction};

use crate::applied::STALE_MS;
use crate::census_reads::{Word, get};
use crate::coverage::unix_ms;
use crate::lookup::Relays;
use crate::pg::rows::batch::{self, Batch};
use crate::pg::rows::candidate;
use crate::pg::rows::governor::{self, Governor};
use crate::pg::rows::health::{self, Words};
use crate::pg::rows::job;
use crate::pg::rows::named_url;
use crate::pg::rows::open_epoch::{self, BodyWriter};
use crate::pg::rows::own_events;
use crate::pg::rows::path_pace;
use crate::pg::rows::registry;
use crate::pg::rows::relay_compared::{self, Beside};
use crate::pg::rows::relay_fact;
use crate::pg::rows::relay_standing;
use crate::pg::rows::relay_status::{
    self, Asking, Histories, HostStatus, Listed, RelayStatus, Tick,
};
use crate::pg::rows::removal::{self, Gone};
use crate::pg::rows::role_status::{self, Role, RoleStatus, Sessions, State};
use crate::pg::rows::seen::{self, Seen};
use crate::pg::{Again, Connection, Slot, relay_key};
use crate::reach::{self, Patience};
use crate::writer::{Lane, Lanes};
use crate::{Error, pg, pg_error};

/// The role name of collect in `role_start`.
pub(crate) const COLLECT: &str = "collect";

/// One PostgreSQL connection of the coordination database.
pub struct Coordination {
    pg: Slot,
}

/// The rows of `status` from one committed state.
#[derive(Clone, Debug, PartialEq)]
pub struct Snapshot {
    /// The `governor` row, or `None` before the first tick of a governor.
    pub governor: Option<Governor>,
    /// The newest `batch` rows of the live lane, the highest epoch first.
    pub epochs: Vec<Batch>,
    /// The `role_status` row of each role but collect that ever ran, in role order.
    pub roles: Vec<RoleStatus>,
    /// The roles whose process lives.
    pub sessions: Sessions,
    /// The oldest epoch of each lane of collect that is not acknowledged, by its number.
    pub open_epoch: Lanes<Option<i64>>,
    /// What collect has written since its first epoch, or `None` before it.
    pub seen: Option<Seen>,
    /// The events that the record has got (`seen::stored`).
    pub stored: Option<u64>,
    /// The `path_pace` row with its time (`Kept::at`).
    pub path: Option<(i64, Kept)>,
}

/// Whether collect and the census run.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Askers {
    pub collect: bool,
    pub census: bool,
}

/// What the PostgreSQL ledger `schema_migrations` says (docs/spec/data.md#migrations); nothing with no row.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Ledger {
    /// The highest `version`.
    pub version: Option<i32>,
    /// When the first migration was applied: the age of the installation.
    pub made: Option<SystemTime>,
}

/// The relay row that counts the dials to a URL: that of the relay with the URL when the registry has it, else that of
/// the lowest relay id of its host.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct UrlRow {
    relay: i32,
    host: i32,
    /// The canonical URL of the relay of the row: the URL that was asked for, or that of another relay of its host.
    pub url: String,
    pub state: RelayState,
    /// When every new connection of the budget of the relay of the row is back (`pace::RELAY_CONNS`).
    pub conns_full: Option<SystemTime>,
}

impl UrlRow {
    /// The relay of the row.
    pub fn relay(&self) -> RelayId {
        RelayId(u32::try_from(self.relay).unwrap_or(0))
    }

    /// The host of the row.
    pub fn host(&self) -> u32 {
        u32::try_from(self.host).unwrap_or(0)
    }

    /// The relay of the row when its URL is `url`: `None` when the row is that of another relay of the host.
    pub fn of(&self, url: &RelayUrl) -> Option<RelayId> {
        (self.url == url.as_str()).then(|| self.relay())
    }
}

/// The answer for one relay URL. "Not found" and "cannot answer" are different exits (docs/spec/cli.md#exit-codes).
#[derive(Clone, Debug, PartialEq)]
pub enum RelayLookup {
    /// No `relay` row has the URL.
    NoRelay,
    /// A relay with no `relay_status` row: collect has not written one for it yet.
    NoRow,
    Row(Box<RelayStatus>),
}

impl From<Option<Option<RelayStatus>>> for RelayLookup {
    fn from(row: Option<Option<RelayStatus>>) -> RelayLookup {
        match row {
            None => RelayLookup::NoRelay,
            Some(None) => RelayLookup::NoRow,
            Some(Some(row)) => RelayLookup::Row(Box::new(row)),
        }
    }
}

impl Coordination {
    /// `postgres_url`: a libpq URL, as for `Store::connect`, with its 3 tries in 6 s. No ClickHouse request: the
    /// connection is the only I/O.
    pub async fn connect(postgres_url: &str) -> Result<Coordination, Error> {
        Coordination::reach(postgres_url, Patience::Command).await
    }

    /// `connect` within 3 s, for a command whose answer says that the engine is down.
    pub async fn connect_now(postgres_url: &str) -> Result<Coordination, Error> {
        Coordination::reach(postgres_url, Patience::Now).await
    }

    /// `connect` with one try, as `Store::connect_once`.
    pub async fn connect_once(postgres_url: &str) -> Result<Coordination, Error> {
        Coordination::reach(postgres_url, Patience::Once).await
    }

    async fn reach(postgres_url: &str, patience: Patience) -> Result<Coordination, Error> {
        let config = crate::postgres_config(postgres_url)?;
        let opened = reach::postgres(&config, patience).await?;
        Ok(Coordination::on(config, opened))
    }

    fn on(
        config: tokio_postgres::Config,
        opened: (tokio_postgres::Client, pg::Ended),
    ) -> Coordination {
        Coordination {
            pg: Slot::new(Connection::opened(config, opened)),
        }
    }

    /// The governor row, the newest `n` epochs of the live lane, the role rows and what collect has
    /// seen, from one snapshot: a tick that commits while the read runs is in all or in none
    /// (docs/spec/data.md#postgresql, `role_status`).
    pub async fn snapshot(&mut self, n: u32) -> Result<Snapshot, Error> {
        self.run(Again::Always, |mut c| async move {
            let snapshot = snapshot(&mut c, n).await;
            (c, snapshot)
        })
        .await
    }

    /// Every `relay_status` row with the URL of its relay, in relay order, from one snapshot.
    pub async fn relay_statuses(&self) -> Result<Vec<Listed>, Error> {
        self.run(Again::Always, |c| async move {
            let rows = relay_status::list(&c).await;
            (c, rows)
        })
        .await
    }

    /// Whether collect asks at `now_ms` (`relay_status::asking`).
    pub async fn asking(&self, now_ms: i64) -> Result<Asking, Error> {
        self.run(Again::Always, |c| async move {
            let row = relay_status::asking(&c, now_ms).await;
            (c, row)
        })
        .await
    }

    /// Whether history goes on with each relay at `now_ms` (`relay_status::histories`).
    pub async fn histories(&self, now_ms: i64) -> Result<Histories, Error> {
        self.run(Again::Always, |c| async move {
            let rows = relay_status::histories(&c, now_ms).await;
            (c, rows)
        })
        .await
    }

    /// The rows of `relay_statuses` that an alert rule reads at `at` (`relay_status::of_rules`).
    pub async fn relay_statuses_of_rules(&self, at: SystemTime) -> Result<Vec<Listed>, Error> {
        self.run(Again::Always, |c| async move {
            let rows = relay_status::of_rules(&c, at).await;
            (c, rows)
        })
        .await
    }

    /// The ids of the `active` relays, with `urls` only of these (`registry::active`).
    pub async fn active_relays(&self, urls: Option<&[&str]>) -> Result<Vec<RelayId>, Error> {
        let ids = self
            .run(Again::Always, |c| async move {
                let ids = registry::active(&c, urls).await;
                (c, ids)
            })
            .await?;
        let ids = ids.into_iter().filter_map(|id| u32::try_from(id).ok());
        Ok(ids.map(RelayId).collect())
    }

    /// The relays that a census of `relays` on `networks` measures, by their word at `at` (`health::words`); `None` when no
    /// census runs.
    pub async fn relay_words(
        &self,
        relays: &Relays,
        networks: &[Network],
        at: SystemTime,
    ) -> Result<Option<Words>, Error> {
        self.run(Again::Always, |c| async move {
            let words = health::words(&c, relays.urls().as_deref(), networks, at).await;
            (c, words)
        })
        .await
    }

    /// The roles that ask relays, those of them that run at `at`.
    pub async fn askers(&self, at: SystemTime) -> Result<Askers, Error> {
        self.run(Again::Always, |c| async move {
            let read = async {
                let governor = governor::read(&c).await?;
                let roles = role_status::list(&c).await?;
                Ok(Askers {
                    collect: governor.is_some_and(|row| row.collect_runs(at)),
                    // a role that was killed leaves its last state
                    census: roles.iter().any(|r| {
                        let age_ms = unix_ms(at).saturating_sub(unix_ms(r.at));
                        r.role == Role::Census && r.state != State::Stopped && age_ms <= STALE_MS
                    }),
                })
            };
            let askers = read.await;
            (c, askers)
        })
        .await
    }

    /// The rows of the active relays that a live socket does not read at `at` (`relay_status::out_of_live`), with their
    /// URLs, in relay order.
    pub async fn out_of_live(&self, at: SystemTime) -> Result<Vec<Listed>, Error> {
        self.run(Again::Always, |c| async move {
            let rows = relay_status::out_of_live(&c, at).await;
            (c, rows)
        })
        .await
    }

    /// Every relay of the registry, as `Store::relays`.
    pub async fn relays(&self) -> Result<Vec<pg::Registered>, Error> {
        self.run(Again::Always, |c| async move {
            let relays = pg::registered(&c).await;
            (c, relays)
        })
        .await
    }

    /// The status of the relay whose stored URL is `url`, in one statement. `RelayUrl` is the canonical form that the
    /// `relay` table stores, so two spellings of one URL find one relay.
    pub async fn relay(&self, url: &RelayUrl) -> Result<RelayLookup, Error> {
        let row = self
            .run(Again::Always, |c| async move {
                let row = relay_status::read_url(&c, url.as_str()).await;
                (c, row)
            })
            .await?;
        Ok(row.into())
    }

    /// As `relay`, of the relay `relay` while the census measures it (`active` or `dormant`): `NoRelay` once it is an
    /// alias or blocked. What a check reads right before it dials.
    pub async fn measured(&self, relay: RelayId) -> Result<RelayLookup, Error> {
        let key = relay_key(relay)?;
        let row = self
            .run(Again::Always, |c| async move {
                let row = relay_status::read_measured(&c, key).await;
                (c, row)
            })
            .await?;
        Ok(row.into())
    }

    /// As `measured`, of a relay in any state, also an alias or a blocked one: a person asked for the check of it.
    pub async fn in_any_state(&self, relay: RelayId) -> Result<RelayLookup, Error> {
        let key = relay_key(relay)?;
        let row = self
            .run(Again::Always, |c| async move {
                let row = relay_status::read(&c, key).await;
                (c, row)
            })
            .await?;
        Ok(Some(row).into())
    }

    /// The URL of the relay with the number `relay`, for a command that names a relay by the number that logs and
    /// notifications print (docs/spec/cli.md#grammar); `None` when no relay has it. The pseudo relay of an import has
    /// no host and is no relay to name.
    pub async fn relay_url(&self, relay: RelayId) -> Result<Option<RelayUrl>, Error> {
        let Ok(id) = i32::try_from(relay.0) else {
            return Ok(None);
        };
        let rows = self
            .run(Again::Always, |c| async move {
                let rows = registry::relay_rows(&c, &[id]).await;
                (c, rows)
            })
            .await?;
        let row = rows.into_iter().find(|r| r.host.is_some());
        Ok(row.and_then(|r| canonical(&r.url).ok()))
    }

    /// The URLs of at most `most` relays whose host has `word`, the `active` ones first and of them the shortest, for a
    /// person who wrote a part of a host. None of them has a secret path.
    pub async fn relays_named(&self, word: &str, most: i64) -> Result<Vec<String>, Error> {
        let sql = "SELECT url FROM relay_url WHERE host IS NOT NULL AND state <> 'alias' AND NOT secret_path \
                   AND strpos(split_part(url, '/', 3), $1) > 0 \
                   ORDER BY state <> 'active', length(url), url LIMIT $2";
        let rows = self
            .run(Again::Always, |c| async move {
                let rows = c.query(sql, &[&word, &most]).await;
                (c, rows.map_err(pg_error("read the relays with a name")))
            })
            .await?;
        rows.iter()
            .map(|row| pg::rows::get(row, 0, "read the relays with a name"))
            .collect()
    }

    /// Queues `window` of `relay` for collect (`job::queue_sync`).
    pub async fn queue_sync(&self, relay: RelayId, window: Window) -> Result<(i64, bool), Error> {
        self.run(Again::Always, |c| async move {
            let queued = job::queue_sync(&c, relay, window).await;
            (c, queued)
        })
        .await
    }

    /// W, in Unix milliseconds: the highest `w` of the live lane, as `Store::w_ms` reads it; `None` before its first
    /// epoch.
    pub async fn w_ms(&self) -> Result<Option<i64>, Error> {
        self.run(Again::Always, |c| async move {
            let w = pg::w_ms(&c, Lane::Live).await.map_err(pg_error("read W"));
            (c, w)
        })
        .await
    }

    /// The events that collect has written since its first epoch; `None` before it.
    pub async fn events_seen(&self) -> Result<Option<u64>, Error> {
        self.run(Again::Always, |c| async move {
            let seen = seen::read(&c).await;
            (c, seen)
        })
        .await
        .map(|seen| seen.and_then(|seen| u64::try_from(seen.events).ok()))
    }

    /// The events that the record has got (`seen::stored`).
    pub async fn stored(&self) -> Result<Option<u64>, Error> {
        self.run(Again::Always, |c| async move {
            let stored = seen::stored(&c).await;
            (c, stored)
        })
        .await
    }

    /// Whether events left the record, and if some go now.
    pub async fn gone(&self) -> Result<Gone, Error> {
        self.run(Again::Always, |c| async move {
            let gone = removal::gone(&c).await;
            (c, gone)
        })
        .await
    }

    /// What collect has acknowledged, for the new events after the insert day `day` (`seen::acknowledged`).
    pub async fn acknowledged(&self, day: u16) -> Result<seen::Acknowledged, Error> {
        self.run(Again::Always, move |c| async move {
            let acknowledged = seen::acknowledged(&c, day).await;
            (c, acknowledged)
        })
        .await
    }

    /// The end of the walk by arrival (docs/spec/flow.md#epoch-number): the last acknowledged epoch below every open
    /// one; `None` before the first acknowledged epoch.
    pub async fn end_of_walk(&self) -> Result<Option<u64>, Error> {
        self.run(Again::Always, |c| async move {
            let end = open_epoch::end_of_walk(&c).await;
            (c, end)
        })
        .await
    }

    /// The last acknowledged epoch of `lane`; `None` before its first one.
    pub async fn last_epoch(&self, lane: Lane) -> Result<Option<u64>, Error> {
        self.run(Again::Always, |c| async move {
            let last = batch::last_epoch(&c, BodyWriter::Collect(lane)).await;
            (c, last)
        })
        .await
    }

    /// The epochs of `lane`, the acknowledged ones from the number `from` on, at most `limit`. An epoch that another
    /// writer holds open does not end them, as it ends the walk by arrival.
    pub async fn epochs(&self, lane: Lane, from: u64, limit: i64) -> Result<batch::Epochs, Error> {
        self.run(Again::Always, |c| async move {
            let epochs = batch::epochs_from(&c, BodyWriter::Collect(lane), from, limit).await;
            (c, epochs)
        })
        .await
    }

    /// `own_events::signers`.
    pub async fn own_signers(&self) -> Result<Vec<own_events::Signer>, Error> {
        self.run(Again::Always, |c| async move {
            let signers = own_events::signers(&c).await;
            (c, signers)
        })
        .await
    }

    /// `own_events::wanted`.
    pub async fn own_events(
        &self,
        wanted: &own_events::Wanted,
    ) -> Result<Vec<own_events::Stored>, Error> {
        self.run(Again::Always, |c| async move {
            let events = own_events::wanted(&c, wanted).await;
            (c, events)
        })
        .await
    }

    /// `own_events::wanted_keys`.
    pub async fn own_keys(
        &self,
        wanted: &own_events::Wanted,
    ) -> Result<Vec<(i64, [u8; 32])>, Error> {
        self.run(Again::Always, |c| async move {
            let keys = own_events::wanted_keys(&c, wanted).await;
            (c, keys)
        })
        .await
    }

    /// `own_events::wanted_count`.
    pub async fn own_count(&self, wanted: &own_events::Wanted) -> Result<u64, Error> {
        self.run(Again::Always, |c| async move {
            let count = own_events::wanted_count(&c, wanted).await;
            (c, count)
        })
        .await
    }

    /// `own_events::versions`.
    pub async fn own_versions(
        &self,
        pubkeys: &[[u8; 32]],
        addrs: Option<&[String]>,
    ) -> Result<Vec<own_events::Version>, Error> {
        self.run(Again::Always, |c| async move {
            let versions = own_events::versions(&c, pubkeys, addrs).await;
            (c, versions)
        })
        .await
    }

    /// What the PostgreSQL ledger says.
    pub async fn postgres_ledger(&self) -> Result<Ledger, Error> {
        self.run(Again::Always, |c| async move {
            let sql = "SELECT max(version), min(applied) FROM schema_migrations";
            let ledger = c.query_one(sql, &[]).await.and_then(|r| {
                Ok(Ledger {
                    version: r.try_get(0)?,
                    made: r.try_get(1)?,
                })
            });
            (
                c,
                ledger.map_err(pg_error("read the PostgreSQL schema version")),
            )
        })
        .await
    }

    /// Writes the pause of the host of `relay`, its end `until` and its wait `wait_s` in seconds, into the row of every
    /// relay of that host, at `at` (docs/spec/collect.md#backoff, rule 1). A row keeps the later end of two pauses,
    /// with the wait of that end, so a pause written late never shortens a newer one. A relay without a row gets one.
    /// Returns the rows written; `Error::NoRelay` when the registry has no `relay`.
    pub async fn pause_host(
        &self,
        relay: RelayId,
        at: SystemTime,
        until: SystemTime,
        wait_s: i32,
    ) -> Result<u64, Error> {
        // Both statements give the same rows again: the call runs again whole.
        self.run(Again::Always, |c| async move {
            let written = pause(&c, relay, at, until, wait_s).await;
            (c, written)
        })
        .await
    }

    /// Writes the tick columns of each relay of `ticks` whose values changed, at `at` (docs/spec/flow.md#status). The
    /// pause and the counters of a row keep their values. Returns the rows written.
    pub async fn upsert_relay_status(&self, at: SystemTime, ticks: &[Tick]) -> Result<u64, Error> {
        self.run(Again::Always, |c| async move {
            let written = relay_status::upsert_changed(&c, at, ticks).await;
            (c, written)
        })
        .await
    }

    /// The tick of collect: `upsert_relay_status`, and in the same statement the rows of `left`, each at the time
    /// beside it, and what `asked` holds of each relay of `ticks`, on top of its day counters. Sent again only as
    /// `count_connection` is.
    pub async fn tick_relay_status(
        &self,
        at: SystemTime,
        ticks: &[Tick],
        left: &[(SystemTime, Tick)],
        asked: &HashMap<RelayId, Asked>,
    ) -> Result<u64, Error> {
        self.run(Again::Unless, |c| async move {
            let written = relay_status::upsert_counted(&c, at, ticks, left, asked).await;
            (c, written)
        })
        .await
    }

    /// How each relay stood after its last check.
    pub async fn relay_standings(&self) -> Result<Vec<(RelayId, Standing)>, Error> {
        self.run(Again::Always, |c| async move {
            let rows = relay_standing::read(&c).await;
            (c, rows)
        })
        .await
    }

    pub async fn relay_facts_seen(&self) -> Result<Vec<(RelayId, i64)>, Error> {
        self.run(Again::Always, |c| async move {
            let rows = relay_fact::last_seen(&c).await;
            (c, rows)
        })
        .await
    }

    /// The next addresses to have a first look (`named_url::next`).
    pub async fn names_next(
        &self,
        now: SystemTime,
        networks: &[Network],
        had: &HashMap<String, i64>,
        most: u32,
    ) -> Result<Vec<named_url::Due>, Error> {
        self.run(Again::Always, |c| async move {
            let rows = named_url::next(&c, now, networks, had, most).await;
            (c, rows)
        })
        .await
    }

    /// A person names `url` and asks it now; collect does at `next_at`, when nobody has until then.
    pub async fn name_by_hand(
        &self,
        url: &RelayUrl,
        at: SystemTime,
        next_at: SystemTime,
    ) -> Result<Option<named_url::Due>, Error> {
        self.run(Again::Always, |c| async move {
            let due = named_url::by_hand(&c, url, at, next_at).await;
            (c, due)
        })
        .await
    }

    /// `named_url::add`.
    pub async fn names_add(&self, new: &[named_url::New], at: SystemTime) -> Result<u64, Error> {
        self.run(Again::Always, |mut c| async move {
            let added = named_url::add(&mut c, new, at).await;
            (c, added)
        })
        .await
    }

    pub async fn names_trust(&self, trust: &[(String, f64)]) -> Result<(), Error> {
        self.run(Again::Always, |mut c| async move {
            let written = named_url::trust(&mut c, trust).await;
            (c, written)
        })
        .await
    }

    pub async fn door_shut(&self, url: &RelayUrl, w: named_url::Waits<'_>) -> Result<(), Error> {
        self.run(Again::Always, |c| async move {
            let written = named_url::shut(&c, url, w).await;
            (c, written)
        })
        .await
    }

    pub async fn name_waits(&self, url: &RelayUrl, w: named_url::Waits<'_>) -> Result<(), Error> {
        self.run(Again::Always, |mut c| async move {
            let written = named_url::waits(&mut c, url, w).await;
            (c, written)
        })
        .await
    }

    /// `url` answered as a relay does: it is one from now on, found where somebody named it (`NamedIn`).
    pub async fn name_answered(&self, url: &RelayUrl, at: SystemTime) -> Result<RelayId, Error> {
        self.run(Again::Always, |mut c| async move {
            let written = name_answered(&mut c, url, at).await;
            (c, written)
        })
        .await
    }

    /// The addresses of each host that has more than one; one that is alone counts as a relay from here on.
    pub async fn addresses_to_compare(&self) -> Result<Vec<relay_compared::Stored>, Error> {
        self.run(Again::Always, |c| async move {
            let rows = match relay_compared::alone(&c).await {
                Ok(_) => relay_compared::read(&c, None).await,
                Err(e) => Err(e),
            };
            (c, rows)
        })
        .await
    }

    /// What the comparisons of `of` say after the last one, and what each address of its host counts as by it.
    pub async fn compared(
        &self,
        of: &relay_compared::Stored,
        rows: &[(Beside, Compared, String)],
        at: SystemTime,
    ) -> Result<(), Error> {
        self.run(Again::Always, |mut c| async move {
            let written = compared(&mut c, of, rows, at).await;
            (c, written)
        })
        .await
    }

    pub async fn keep_relay_standings(&self, rows: &[(RelayId, Standing)]) -> Result<(), Error> {
        self.run(Again::Always, |c| async move {
            let written = relay_standing::write(&c, rows).await;
            (c, written)
        })
        .await
    }

    /// What was last seen to stay at `relay`.
    pub async fn relay_facts(&self, relay: RelayId) -> Result<BTreeMap<FactName, Value>, Error> {
        self.run(Again::Always, |c| async move {
            let values = relay_fact::values(&c, relay).await;
            (c, values)
        })
        .await
    }

    /// Writes the row of `row.role` at its tick: the first tick inserts it, each later one replaces every column
    /// (docs/spec/data.md#postgresql, `role_status`). One statement that gives the same row again: after an end of the
    /// connection it runs again whole on a new one.
    pub async fn upsert_role_status(&self, row: &RoleStatus) -> Result<(), Error> {
        self.run(Again::Always, |c| async move {
            let written = role_status::upsert(&c, row).await;
            (c, written)
        })
        .await
    }

    /// When PostgreSQL last started to take sessions, Unix ms. The kernel that kills one backend for its memory makes
    /// the server end them all and start again inside the same process, so the start of the server says nothing: the
    /// checkpointer is made anew each time.
    pub async fn postgres_started_ms(&self) -> Result<Option<i64>, Error> {
        self.run(Again::Always, |c| async move {
            const START: &str = "SELECT (extract(epoch FROM max(backend_start)) * 1000)::bigint FROM pg_stat_activity \
                                 WHERE backend_type = 'checkpointer'";
            let started = c.query_one(START, &[]).await;
            let started = started.map(|row| row.get(0)).map_err(pg_error("read the start of PostgreSQL"));
            (c, started)
        })
        .await
    }

    /// The start of `role` at `at`, in a row that says `stopped` (`role_status::start`). The same call again finds the
    /// row `running` and changes nothing.
    pub async fn start_role(
        &self,
        role: Role,
        at: SystemTime,
        past: &[&str],
        counts: bool,
    ) -> Result<(), Error> {
        self.run(Again::Always, |c| async move {
            let written = role_status::start(&c, role, at, past, counts).await;
            (c, written)
        })
        .await
    }

    /// The row of the governor.
    pub async fn governor(&self) -> Result<Option<Governor>, Error> {
        self.run(Again::Always, |c| async move {
            let row = governor::read(&c).await;
            (c, row)
        })
        .await
    }

    /// What the census learned of the path of the network, as of `now_ms`.
    pub async fn path(&self, now_ms: i64) -> Result<Kept, Error> {
        self.probed_path().await.map(|row| Kept::at(row, now_ms))
    }

    /// The same with the time of the probe that left it, however old.
    pub async fn probed_path(&self) -> Result<Option<(i64, Kept)>, Error> {
        self.run(Again::Always, |c| async move {
            let row = path_pace::read(&c).await;
            (c, row)
        })
        .await
    }

    /// What the probe of the census at `at` leaves of it (`path_pace::write`).
    pub async fn keep_path(&self, kept: Kept, at: SystemTime) -> Result<(), Error> {
        self.run(Again::Always, |c| async move {
            let written = path_pace::write(&c, kept, at).await;
            (c, written)
        })
        .await
    }

    /// The counts of the dials of collect at its last tick (`path_pace::collect_opens`).
    pub async fn collect_opens(&self) -> Result<Option<Opens>, Error> {
        self.run(Again::Always, |c| async move {
            let opens = path_pace::collect_opens(&c).await;
            (c, opens)
        })
        .await
    }

    /// Whether `url` is no relay of the registry yet and waits for the validation of the census.
    pub async fn waits_for_validation(&self, url: &RelayUrl) -> Result<bool, Error> {
        self.run(Again::Always, |c| async move {
            let waits = candidate::waits(&c, url.as_str()).await;
            (c, waits)
        })
        .await
    }

    /// The clean stop of collect, in its part of the `governor` row (`governor::stop_collect`).
    pub async fn stop_collect(&self) -> Result<(), Error> {
        self.run(Again::Always, |c| async move {
            let written = governor::stop_collect(&c).await;
            (c, written)
        })
        .await
    }

    /// The start of collect at `at_ms`, in a part that says `stopped` (`governor::start_collect`). The same call again
    /// finds no such part and changes nothing.
    pub async fn start_collect(&self, at_ms: i64, counts: bool) -> Result<(), Error> {
        self.run(Again::Always, |c| async move {
            let written = governor::start_collect(&c, at_ms, counts).await;
            (c, written)
        })
        .await
    }

    /// Counts one new connection attempt to `relay` at `at`, in the budgets of the relay and its host and in its day
    /// (docs/spec/collect.md#limits). A count whose connection ended with no answer is not sent again: it can have
    /// counted. Its error is the answer, and the next call opens a new connection.
    pub async fn count_connection(&self, relay: RelayId, at: SystemTime) -> Result<(), Error> {
        let key = relay_key(relay)?;
        self.run(Again::Unless, |c| async move {
            let counted = relay_status::count_connection(&c, key, at).await;
            (c, counted)
        })
        .await
    }

    /// Adds what a process asked of its relays, and how they refused, to the day counters of their rows at `at`, in one
    /// statement (docs/spec/data.md#postgresql, the day counters). Sent again only as `count_connection` is.
    pub async fn add_asked(
        &self,
        at: SystemTime,
        asked: &HashMap<RelayId, Asked>,
    ) -> Result<u64, Error> {
        self.run(Again::Unless, |c| async move {
            let written = relay_status::add_asked(&c, at, asked).await;
            (c, written)
        })
        .await
    }

    /// The counts, the budget and the pause of `host` at `at` (`relay_status::read_host`): what a new connection to the
    /// host must obey (docs/spec/collect.md#limits). A host with no relay counts 0.
    pub async fn host(&self, host: u32, at: SystemTime) -> Result<HostStatus, Error> {
        // An id above the range of `host.id` names no row: it reads as a host with no relay.
        let key = i32::try_from(host).unwrap_or(-1);
        self.run(Again::Always, |c| async move {
            let status = relay_status::read_host(&c, key, at).await;
            (c, status)
        })
        .await
    }

    /// The relay row that counts the dials to `url` (`count_url`), and the counts and the pause of its host at `at`:
    /// what a dial to a URL must obey, whether a relay has it or not (a candidate, `relay add`, a redirect). `None`
    /// when the host has no relay: nothing counts its connections yet (docs/spec/collect.md#limits).
    pub async fn url_host(
        &self,
        url: &RelayUrl,
        at: SystemTime,
    ) -> Result<Option<(UrlRow, HostStatus)>, Error> {
        self.run(Again::Always, |c| async move {
            let read = async {
                let Some(row) = url_row(&c, url).await? else {
                    return Ok(None);
                };
                let status = relay_status::read_host(&c, row.host, at).await?;
                Ok(Some((row, status)))
            }
            .await;
            (c, read)
        })
        .await
    }

    /// Counts one new connection attempt to `url` at `at`: in the row of its relay when the registry has it (a CLI
    /// command), else in the row of the lowest relay id of its host (a candidate), as `url_host` reads it. `false` when
    /// the host has no relay: nothing is written. Sent again only as `count_connection` is, but the Close of its read
    /// can wait when the count goes out (`pg::Again::Unless`): a session that ends then gives the error of the call.
    pub async fn count_url(&self, url: &RelayUrl, at: SystemTime) -> Result<bool, Error> {
        self.run(Again::Unless, |c| async move {
            let counted = async {
                let Some(row) = url_row(&c, url).await? else {
                    return Ok(false);
                };
                relay_status::count_connection(&c, row.relay, at).await?;
                Ok(true)
            }
            .await;
            (c, counted)
        })
        .await
    }

    /// Gives back a connection that `count_url` counted and whose dial never reached the relay
    /// (`relay_status::give_back`). Sent again as `count_url` is.
    pub async fn give_back(&self, url: &RelayUrl) -> Result<(), Error> {
        self.run(Again::Unless, |c| async move {
            let given = async {
                match url_row(&c, url).await? {
                    Some(row) => relay_status::give_back(&c, row.relay).await,
                    None => Ok(()),
                }
            }
            .await;
            (c, given)
        })
        .await
    }

    /// Writes a pause of the host of `url`, for a URL with no relay row, into the row of every relay of that host
    /// (`relay_status::pause_host`, docs/spec/collect.md#backoff). Returns the rows written: 0 when the host has no
    /// relay.
    pub async fn pause_url(
        &self,
        url: &RelayUrl,
        at: SystemTime,
        until: SystemTime,
        wait_s: i32,
    ) -> Result<u64, Error> {
        self.run(Again::Always, |c| async move {
            let written = async {
                let Some(row) = url_row(&c, url).await? else {
                    return Ok(0);
                };
                relay_status::pause_host(&c, row.host, at, until, wait_s).await
            }
            .await;
            (c, written)
        })
        .await
    }

    /// Runs `call` on the one connection, as `pg::Connection::run`: the user transitions of `registry` take it too.
    pub(crate) async fn run<T, F, Fut>(&self, again: Again, call: F) -> Result<T, Error>
    where
        F: Fn(Client) -> Fut,
        Fut: Future<Output = (Client, Result<T, Error>)>,
    {
        let (mut pg, seen) = self.pg.lock().await;
        // with a new connection in it this future is large, and it is inside that of each request of serve
        Box::pin(pg.run(again, seen, call)).await
    }
}

async fn compared(
    c: &mut Client,
    of: &relay_compared::Stored,
    rows: &[(Beside, Compared, String)],
    at: SystemTime,
) -> Result<(), Error> {
    let what = "write how the addresses of a host compare";
    let tx = c.transaction().await.map_err(pg_error(what))?;
    for (beside, compared, folder) in rows {
        relay_compared::write(&tx, of.relay, *beside, compared, folder).await?;
    }
    relay_compared::settle(&tx, of.host, at).await?;
    tx.commit().await.map_err(pg_error(what))
}

/// A transaction whose statements read one committed state and write nothing.
pub(crate) async fn read_only(c: &mut Client) -> Result<Transaction<'_>, Error> {
    c.build_transaction()
        .isolation_level(IsolationLevel::RepeatableRead)
        .read_only(true)
        .start()
        .await
        .map_err(pg_error("start a read-only transaction"))
}

/// The reads of `Coordination::snapshot`, in one transaction of `read_only`.
async fn snapshot(c: &mut Client, n: u32) -> Result<Snapshot, Error> {
    let tx = read_only(c).await?;
    let snapshot = Snapshot {
        governor: governor::read(&tx).await?,
        epochs: batch::newest(&tx, BodyWriter::Collect(Lane::Live), n).await?,
        roles: role_status::list(&tx).await?,
        sessions: role_status::sessions(&tx).await?,
        open_epoch: open_epoch::of_collect(&tx).await?,
        seen: seen::read(&tx).await?,
        stored: seen::stored(&tx).await?,
        path: path_pace::read(&tx).await?,
    };
    end(tx).await?;
    Ok(snapshot)
}

/// The pause of `Coordination::pause_host`: the host of `relay`, then the rows of that host.
async fn pause(
    c: &Client,
    relay: RelayId,
    at: SystemTime,
    until: SystemTime,
    wait_s: i32,
) -> Result<u64, Error> {
    let key = relay_key(relay)?;
    let host: i32 = c
        .query_opt("SELECT host FROM relay_url WHERE id = $1", &[&key])
        .await
        .map_err(pg_error("read the host of a relay"))?
        .ok_or(Error::NoRelay { relay: relay.0 })?
        .get(0);
    relay_status::pause_host(c, host, at, until, wait_s).await
}

/// The relay row that counts the dials to `url`; `None` when its host has no relay.
async fn url_row(c: &Client, url: &RelayUrl) -> Result<Option<UrlRow>, Error> {
    let step = "read the relay row of a URL";
    // `host.name` and `relay.url` are unique: the relay with the URL comes first, then the lowest id.
    let row = c
        .query_opt(
            "SELECT r.id, r.host, r.url, r.state, s.conns_full \
             FROM host h JOIN relay_url r ON r.host = h.id LEFT JOIN relay_status s ON s.relay_url_id = r.id \
             WHERE h.name = $1 ORDER BY r.url = $2 DESC, r.id LIMIT 1",
            &[&url.host(), &url.as_str()],
        )
        .await
        .map_err(pg_error(step))?;
    let Some(row) = row else {
        return Ok(None);
    };
    Ok(Some(UrlRow {
        relay: get(&row, 0, step)?,
        host: get(&row, 1, step)?,
        url: get(&row, 2, step)?,
        state: get::<Word<RelayState>>(&row, 3, step)?.0,
        conns_full: get(&row, 4, step)?,
    }))
}

async fn name_answered(c: &mut Client, url: &RelayUrl, at: SystemTime) -> Result<RelayId, Error> {
    let what = "make a relay of an address that answered";
    let tx = c.transaction().await.map_err(pg_error(what))?;
    let named_in = named_url::answered(&tx, url).await?;
    // No row any more: the table made room while it was asked, and that takes only what nobody gave by hand.
    let source = named_in.as_deref().unwrap_or(NamedIn::Tag.word());
    let (id, _) = crate::registry::relay_of_url(&tx, url, source, at).await?;
    tx.commit().await.map_err(pg_error(what))?;
    u32::try_from(id)
        .map(RelayId)
        .map_err(|_| Error::NoRelay { relay: 0 })
}

/// Ends a read-only transaction. It wrote nothing, so `COMMIT` only frees its snapshot.
pub(crate) async fn end(tx: Transaction<'_>) -> Result<(), Error> {
    tx.commit()
        .await
        .map_err(pg_error("end a read-only transaction"))
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used, clippy::panic)]

    use std::time::{Duration, UNIX_EPOCH};

    use bigbrotr_core::url::canonical;

    use super::*;
    use crate::testkit::TempDb;

    // Property: a count runs again on a new connection, and counts once, when its session ends while a request of an
    // earlier call still waits for its answer, as the Close that `tokio-postgres` sends with no wait when a prepared
    // statement drops (#2014). Source of truth: a request that no call reads, left on the connection of the
    // `Coordination` and held unanswered by a lock of the test (`pg_locks`); the end of its backend by
    // `pg_terminate_backend`, seen gone in `pg_stat_activity` before the lock is released, so the backend answers no
    // request after it; `conns_day` by SQL.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn count_runs_again_after_an_unanswered_request() {
        let db = TempDb::new().await;
        let pg = db.postgres();
        let url = canonical("wss://unanswered.example.com").unwrap();
        let relay = db.store().relay_id(&url, "operator").await.unwrap();
        let c = Coordination::connect(&db.postgres_url()).await.unwrap();
        pg.batch_execute("BEGIN; LOCK TABLE relay_status IN ACCESS EXCLUSIVE MODE")
            .await
            .unwrap();
        let pid = {
            let (mut slot, _) = c.pg.lock().await;
            let client = slot.client().await.unwrap();
            let pid: i32 = client
                .query_one("SELECT pg_backend_pid()", &[])
                .await
                .unwrap()
                .get(0);
            let waits = format!("SELECT count(*) FROM pg_locks WHERE pid = {pid} AND NOT granted");
            let mut parse = std::pin::pin!(client.prepare("SELECT count(*) FROM relay_status"));
            loop {
                tokio::select! {
                    p = parse.as_mut() => panic!("the parse ended before it waited: {p:?}"),
                    n = pg.query_one(&waits, &[]) => if n.unwrap().get::<_, i64>(0) > 0 { break },
                }
            }
            pid
        };
        let end = async {
            pg.execute("SELECT pg_terminate_backend($1)", &[&pid])
                .await
                .unwrap();
            let alive = "SELECT count(*) FROM pg_stat_activity WHERE pid = $1";
            loop {
                // The statistics of the open transaction are a snapshot: clear it, so each round reads them again.
                pg.query_one("SELECT pg_stat_clear_snapshot()", &[])
                    .await
                    .unwrap();
                if pg.query_one(alive, &[&pid]).await.unwrap().get::<_, i64>(0) == 0 {
                    break;
                }
            }
            pg.batch_execute("ROLLBACK").await.unwrap();
        };
        let at = UNIX_EPOCH + Duration::from_secs(1_800_000_000);
        let (counted, ()) = tokio::join!(c.count_connection(relay, at), end);
        counted.unwrap();
        let day: i32 = pg
            .query_one(
                "SELECT conns_day FROM relay_status WHERE relay_url_id = $1",
                &[&relay_key(relay).unwrap()],
            )
            .await
            .unwrap()
            .get(0);
        assert_eq!(day, 1);
    }
}
