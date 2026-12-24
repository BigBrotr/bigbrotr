//! Whether the roles run the files of the installation (docs/spec/config.md#reload, "What `applied` means"). A role
//! computes the hash of what it loaded at its start and writes it into its status row at each tick; the app gives the
//! hash of each role from the install folder. `status`, `doctor` and `config check` compare the two here.

use bigbrotr_core::unix_ms;
use serde_json::Value;

use crate::pg::rows::governor::Governor;
use crate::pg::rows::role_status::{Role, RoleStatus, State};

/// The key of the hash that a role loaded: in the `collect` part of `governor.stages`, which the tick of a job keeps
/// while collect is away, and in `role_status.fields` of the other roles.
pub const LOADED: &str = "config_loaded";
/// A role whose row is older than 3 ticks is `stale` (docs/spec/flow.md#status).
pub const STALE_MS: i64 = 30_000;

/// The file of `-c` in its install folder, and what `config env` makes of the folder now.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct File {
    /// The path of `-c`.
    pub path: String,
    /// The hash of its bytes, which only names it.
    pub hash: String,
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
}

impl<'a> Loaded<'a> {
    pub fn of(governor: Option<&'a Governor>, roles: &'a [RoleStatus], now_ms: i64) -> Loaded<'a> {
        let ticks = |at_ms: i64| now_ms.saturating_sub(at_ms) <= STALE_MS;
        let of_this_run = |c: &Value| c["stopped"] != true && c.get("started_ms").is_none();
        let collect = governor
            .and_then(|g| g.stages.get("collect"))
            .filter(|c| c["at_ms"].as_i64().is_some_and(ticks) && of_this_run(c));
        let other = |role: Role| {
            let row = roles.iter().find(|r| r.role == role)?;
            let runs = row.state != State::Stopped && ticks(unix_ms(row.at));
            row.fields.get(LOADED).filter(|_| runs)?.as_str()
        };
        Loaded {
            // A collect that says no hash runs no file of the installation.
            collect: collect.map(|c| c[LOADED].as_str().unwrap_or_default()),
            census: other(Role::Census),
            serve: other(Role::Serve),
            maintain: other(Role::Maintain),
        }
    }
}

/// Whether each role runs the files; `None`: a role that `Loaded` does not name is not compared.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Applied {
    pub collect: Option<bool>,
    pub census: Option<bool>,
    pub serve: Option<bool>,
    pub maintain: Option<bool>,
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
            collect_since_ms: runs.collect.and_then(|_| since_ms()),
        }
    }

    /// Whether every role that is compared runs the files; `None` with none to compare.
    pub fn all(self) -> Option<bool> {
        let compared = [self.collect, self.census, self.serve, self.maintain];
        compared.into_iter().flatten().reduce(|a, b| a && b)
    }

    /// The roles that run something else.
    pub fn not_applied(self) -> Vec<&'static str> {
        [
            ("collect", self.collect),
            ("census", self.census),
            ("serve", self.serve),
            ("maintain", self.maintain),
        ]
        .into_iter()
        .filter(|(_, applied)| *applied == Some(false))
        .map(|(role, _)| role)
        .collect()
    }
}

/// What is left to do, a line each: `not applied: collect, census`, `generated files stale`; empty with nothing. Every
/// surface prints these words, and `ops::APPLY` as the way on.
pub fn left(not_applied: &[&str], current: Option<bool>) -> Vec<String> {
    let roles =
        (!not_applied.is_empty()).then(|| format!("not applied: {}", not_applied.join(", ")));
    let files = (current == Some(false)).then(|| "generated files stale".to_owned());
    roles.into_iter().chain(files).collect()
}
