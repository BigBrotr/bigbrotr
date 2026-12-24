//! Whether the services run the files of the installation (docs/spec/config.md#reload, "What `applied` means"). A role
//! computes the hash of what it loaded at its start and writes it into its status row at each tick; an engine has the
//! hash of its settings in its container, and maintain reads it. The app gives the hash of each service from the
//! install folder. `status`, `doctor` and `config check` compare the two here.

use bigbrotr_core::service::Service;
use bigbrotr_core::unix_ms;
use serde_json::Value;

use crate::coordination::Coordination;
use crate::pg::Again;
use crate::pg::rows::governor::Governor;
use crate::pg::rows::role_status::{Role, RoleStatus, State};
use crate::{Error, Store, ch_error, pg_error};

/// The key of the hash that a role loaded: in the `collect` part of `governor.stages`, which the tick of a job keeps
/// while collect is away, and in `role_status.fields` of the other roles.
pub const LOADED: &str = "config_loaded";
/// The key of the hashes of the two engines, by name, in the `fields` of maintain.
pub const ENGINES: &str = "engines_loaded";
/// The macro of ClickHouse and the setting of PostgreSQL that hold the hash that `config env` gave the container.
pub const MACRO: &str = "bigbrotr";
pub const SETTING: &str = "bigbrotr.applied";
/// A role whose row is older than 3 ticks is `stale` (docs/spec/flow.md#status).
pub const STALE_MS: i64 = 30_000;

/// The file of `-c` in its install folder, and what `config env` makes of the folder now.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct File {
    /// The path of `-c`.
    pub path: String,
    /// The hash of its bytes, which only names it; `None` when it cannot be read.
    pub hash: Option<String>,
    /// The first error that `config check` finds in it.
    pub error: Option<String>,
    /// `None`: the file or the folder has an error, which `config check` names.
    pub installed: Option<Installed>,
}

/// The install folder now.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Installed {
    /// The hash of each role that can run.
    pub collect: String,
    pub census: String,
    pub serve: String,
    pub maintain: String,
    /// The hash of what each engine starts with.
    pub clickhouse: String,
    pub postgres: String,
    /// No input of `config env` changed after its last run.
    pub current: bool,
}

/// The hash that each role that runs loaded, from its row. `None`: a role that is stopped, whose last tick is old (late or
/// stale), or that has given no tick since its start: its row says what an earlier run loaded.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Loaded<'a> {
    pub collect: Option<&'a str>,
    pub census: Option<&'a str>,
    pub serve: Option<&'a str>,
    pub maintain: Option<&'a str>,
    /// `None` also for an engine that was started with no hash.
    pub clickhouse: Option<&'a str>,
    pub postgres: Option<&'a str>,
}

impl<'a> Loaded<'a> {
    pub fn of(governor: Option<&'a Governor>, roles: &'a [RoleStatus], now_ms: i64) -> Loaded<'a> {
        let ticks = |at_ms: i64| now_ms.saturating_sub(at_ms) <= STALE_MS;
        let of_this_run = |c: &Value| c["stopped"] != true && c.get("started_ms").is_none();
        let collect = governor
            .and_then(|g| g.stages.get("collect"))
            .filter(|c| c["at_ms"].as_i64().is_some_and(ticks) && of_this_run(c));
        let of = |role: Role, key: &str| {
            let row = roles.iter().find(|r| r.role == role)?;
            let runs = row.state != State::Stopped && ticks(unix_ms(row.at));
            row.fields.get(key).filter(|_| runs)
        };
        let other = |role: Role| of(role, LOADED)?.as_str();
        let engine = |engine: Service| of(Role::Maintain, ENGINES)?.get(engine.name())?.as_str();
        Loaded {
            // A collect that says no hash runs no file of the installation.
            collect: collect.map(|c| c[LOADED].as_str().unwrap_or_default()),
            census: other(Role::Census),
            serve: other(Role::Serve),
            maintain: other(Role::Maintain),
            clickhouse: engine(Service::Clickhouse),
            postgres: engine(Service::Postgres),
        }
    }
}

/// Whether each service runs the files; `None`: one that `Loaded` does not name is not compared.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Applied {
    pub collect: Option<bool>,
    pub census: Option<bool>,
    pub serve: Option<bool>,
    pub maintain: Option<bool>,
    pub clickhouse: Option<bool>,
    pub postgres: Option<bool>,
    /// The start of a collect that is compared.
    pub collect_since_ms: Option<i64>,
}

impl Applied {
    pub fn of(
        now: &Installed,
        governor: Option<&Governor>,
        roles: &[RoleStatus],
        now_ms: i64,
    ) -> Applied {
        let runs = Loaded::of(governor, roles, now_ms);
        let since_ms = || governor?.stages.get("collect")?["since_ms"].as_i64();
        Applied {
            collect: runs.collect.map(|hash| hash == now.collect),
            census: runs.census.map(|hash| hash == now.census),
            serve: runs.serve.map(|hash| hash == now.serve),
            maintain: runs.maintain.map(|hash| hash == now.maintain),
            clickhouse: runs.clickhouse.map(|hash| hash == now.clickhouse),
            postgres: runs.postgres.map(|hash| hash == now.postgres),
            collect_since_ms: runs.collect.and_then(|_| since_ms()),
        }
    }

    fn compared(self) -> [(Service, Option<bool>); 6] {
        [
            (Service::Collect, self.collect),
            (Service::Census, self.census),
            (Service::Serve, self.serve),
            (Service::Maintain, self.maintain),
            (Service::Clickhouse, self.clickhouse),
            (Service::Postgres, self.postgres),
        ]
    }

    /// Whether every service that is compared runs the files; `None` with none to compare.
    pub fn all(self) -> Option<bool> {
        let compared = self
            .compared()
            .into_iter()
            .filter_map(|(_, applied)| applied);
        compared.reduce(|a, b| a && b)
    }

    /// The services that run something else, the roles first.
    pub fn not_applied(self) -> Vec<&'static str> {
        let left = self
            .compared()
            .into_iter()
            .filter(|(_, applied)| *applied == Some(false));
        left.map(|(service, _)| service.name()).collect()
    }
}

/// The engines among `not_applied`, which hold every role while they start again.
pub fn engines<'a>(not_applied: &[&'a str]) -> Vec<&'a str> {
    let engines = [Service::Clickhouse.name(), Service::Postgres.name()];
    let named = not_applied.iter().filter(|name| engines.contains(name));
    named.copied().collect()
}

/// What is left to do, a line each: `not applied: collect, census`, what that costs when an engine is one of them,
/// `generated files stale`; empty with nothing. Every surface prints these words, and `ops::APPLY` as the way on.
pub fn left(not_applied: &[&str], current: Option<bool>) -> Vec<String> {
    let services =
        (!not_applied.is_empty()).then(|| format!("not applied: {}", not_applied.join(", ")));
    let engines = engines(not_applied);
    let restarts = (!engines.is_empty()).then(|| {
        format!(
            "applying restarts {}: collection waits for them",
            engines.join(" and ")
        )
    });
    let files = (current == Some(false)).then(|| "generated files stale".to_owned());
    services.into_iter().chain(restarts).chain(files).collect()
}

impl Store {
    /// The hash that ClickHouse started with, by one statement that reads no table: an error when it does not answer
    /// now.
    pub async fn clickhouse_loaded(&self) -> Result<Option<String>, Error> {
        let sql = format!("SELECT max(substitution) FROM system.macros WHERE macro = '{MACRO}'");
        let hash: String = self
            .ch
            .query(&sql)
            .fetch_one()
            .await
            .map_err(ch_error("connect"))?;
        Ok(Some(hash).filter(|hash| !hash.is_empty()))
    }
}

impl Coordination {
    /// The hash that PostgreSQL started with.
    pub async fn postgres_loaded(&self) -> Result<Option<String>, Error> {
        self.run(Again::Always, |c| async move {
            let read = c
                .query_one("SELECT nullif(current_setting($1, true), '')", &[&SETTING])
                .await;
            let hash = read.and_then(|row| row.try_get(0));
            (c, hash.map_err(pg_error("read the settings of PostgreSQL")))
        })
        .await
    }
}
