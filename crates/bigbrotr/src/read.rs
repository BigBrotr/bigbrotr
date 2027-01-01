//! The query core as the commands that read have it, and what this build says of itself.

use bigbrotr_core::doc::{AccessMode, ProblemField, ProblemType, Software};
use bigbrotr_core::url::RelayUrl;
use bigbrotr_query::meta::About;
use bigbrotr_query::{Publication, Query, ReadError};
use bigbrotr_serve::settings::{Access, Surface};
use bigbrotr_store::Store;
use bigbrotr_store::coordination::Coordination;

use crate::cli::{Class, Failure, Out};
use crate::login::User;
use crate::settings::Settings;

/// Runs `work` on the query core of the engines of the environment, as `reader` when the URL names no user.
pub(crate) fn with_core(
    config: &Settings,
    out: &Out,
    work: impl AsyncFnOnce(Query) -> Result<u8, Failure>,
) -> u8 {
    from_core(config, out, work).unwrap_or_else(|code| code)
}

/// `with_core` for a command that goes on with what `work` read: `Err` is the exit code after the problem.
pub(crate) fn from_core<T>(
    config: &Settings,
    out: &Out,
    work: impl AsyncFnOnce(Query) -> Result<T, Failure>,
) -> Result<T, u8> {
    let ((ch, pg), runtime) = crate::engines_and_runtime(User::Reader, out)?;
    let read = runtime.block_on(async {
        let core = open(&ch, &pg, config).await;
        work(core.map_err(|e| Failure::read(&e))?).await
    });
    read.map_err(|failure| failure.print(out))
}

/// The query core on the engines `ch` and `pg`, as the user of the URL.
pub(crate) async fn open(ch: &str, pg: &str, config: &Settings) -> Result<Query, ReadError> {
    let store = Store::connect(ch, pg).await?.ending_dropped_reads();
    on(store, pg, config).await
}

/// The query core on `store`, whose PostgreSQL is `pg`.
pub(crate) async fn on(store: Store, pg: &str, config: &Settings) -> Result<Query, ReadError> {
    let coordination = Coordination::connect(pg).await?;
    let collect = crate::relay::collect(config);
    let source = config.source();
    let kinds = config.policy();
    let core = Query::new(store, coordination, collect, kinds, source).await?;
    let core = core.ranking(config.ranks());
    let publications = [
        (Publication::Nip66, config.monitor.publish),
        (Publication::Nip85, config.rank.publish),
    ];
    let on = publications.into_iter().filter(|(_, on)| *on);
    let on: Vec<Publication> = on.map(|(publication, _)| publication).collect();
    Ok(core.with_own_events(&on))
}

/// What `bigbrotr.meta/1` says of this build and of the file.
pub(crate) fn about(config: &Settings) -> About {
    let (version, commit) = match bigbrotr_net::VERSION.split_once('+') {
        Some((version, commit)) => (version, Some(commit.to_owned())),
        None => (bigbrotr_net::VERSION, None),
    };
    let serves = |surface| config.serve.doors.contains(&surface);
    let shown = |relays: &[RelayUrl]| relays.iter().map(|relay| relay.shown()).collect();
    About {
        software: Software {
            version: version.to_owned(),
            commit,
        },
        access_mode: match config.serve.access {
            Access::Private => AccessMode::Private,
            Access::Public => AccessMode::Public,
        },
        port: config.serve.port.0,
        contact: config.identity.contact.0.clone(),
        api: serves(Surface::Api),
        web: serves(Surface::Web),
        relay: serves(Surface::Relay),
        geo: config.census.geo_database.0.is_some() || config.census.asn_database.0.is_some(),
        nip66: config.monitor.publish,
        nip85: config.rank.publish,
        nip85_served: serves(Surface::Relay),
        nip66_to: shown(&config.monitor.publish_to),
        nip85_to: shown(&config.rank.publish_to),
    }
}

/// Refuses `since` after `until` (docs/spec/api.md#time-values); `names` are the two parameters.
pub(crate) fn in_order<T: Ord>(
    since: Option<T>,
    until: Option<T>,
    names: [&str; 2],
) -> Result<(), Failure> {
    if since.zip(until).is_none_or(|(since, until)| since <= until) {
        return Ok(());
    }
    let [start, end] = names.map(|name| format!("--{}", name.replace('_', "-")));
    Err(invalid_filter(
        (names[0], format!("after {}", names[1])),
        format!("{start} is after {end}"),
        "a range starts at or before its end".into(),
        format!("give a {start} that is not after {end}"),
    ))
}

/// The problem of a refused parameter, as the query core gives it (docs/spec/api.md#errors): `field` is its name and
/// the reason.
fn invalid_filter(
    (field, reason): (&str, String),
    title: String,
    detail: String,
    fix: String,
) -> Failure {
    let mut failure = Failure::new(
        Class::Usage,
        ProblemType::InvalidFilter,
        title,
        detail,
        vec![fix],
    );
    failure.problem.errors = vec![ProblemField::new(field, reason)];
    failure
}
