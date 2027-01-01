//! The door: every row of the record passes it, to the tray first and then to its table, so a kill leaves a row too many in
//! the tray and never one too few. It knows the rule in force, and it takes out what a person removed (acts A and B).

mod lost;
mod remove;
mod tables;
mod tray;

use std::sync::Arc;

use bigbrotr_core::clock;
use bigbrotr_core::keep::{Keep, Removed, Rule, pubkey8};
use tokio::sync::watch;
use tokio_postgres::Client;

use crate::dedupe::fallback;
use crate::pg::Again;
pub use crate::pg::rows::removal::{Gone, Removal, What};
use crate::pg::rows::{keep_rule, removal};
use crate::upkeep::Turn;
use crate::upkeep::fit::Misfit;
use crate::{Error, Store, ch_error, pg_error};
pub(crate) use lost::{COLLECT_STARTS, collect_starts, events_lost};
pub use lost::{NotRead, lone_copies_go, not_read};
pub use remove::{Plan, find, import_name, plan};
pub use tables::take_out;
pub(crate) use tables::{indexes_again, lists_again, made_again};
pub(crate) use tray::{OF_TRAY, fill};
pub use tray::{days, drop_day};

/// The columns of a row that the tray has in common with its table, as a copy between the two names them.
pub(crate) const EVENT: &str =
    "kind, pubkey, created_at, id, sig, tags, content, content_len, insert_day";
pub(crate) const COPY: &str =
    "created_at, id, relay_url_id, change_number, method, with_auth, import_id, first, kind";

/// What in the tray does not fit.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Misfits {
    /// So many removals, which go on again.
    pub removals: u64,
    /// Rows that the rule in force does not keep.
    pub rule: bool,
}

/// The rule in force, with what was removed, and the `rules_version` that it is of.
pub async fn rule(store: &Store) -> Result<(Rule, i64), Error> {
    store.postgres_run(Again::Always, in_force).await
}

/// The rule that a running collect goes by: one for its lanes and for what it asks. It only gets narrower. What left the
/// record under an older rule collect can still call known, so a wider one counts from the next start.
#[derive(Clone, Debug)]
pub struct RuleNow(Arc<watch::Sender<(Arc<Rule>, i64)>>);

impl RuleNow {
    pub(crate) async fn read(pg: &Client) -> Result<RuleNow, Error> {
        let (rule, version) = in_force(pg).await?;
        Ok(RuleNow(Arc::new(watch::Sender::new((
            Arc::new(rule),
            version,
        )))))
    }

    /// As the last epoch left it.
    pub fn get(&self) -> Arc<Rule> {
        Arc::clone(&self.0.borrow().0)
    }

    /// With what a person, or the night, changed since.
    pub(crate) async fn now(&self, pg: &Client) -> Result<Arc<Rule>, Error> {
        if removal::version(pg).await? != self.0.borrow().1 {
            let (rule, version) = in_force(pg).await?;
            self.0.send_modify(|(held, of)| {
                (*held, *of) = (Arc::new(held.and(&rule)), version.max(*of));
            });
        }
        Ok(self.get())
    }
}

/// `rule` on a session of the caller. The version comes first: what is read after it can only be newer, and then the next
/// look finds another version.
pub(crate) async fn in_force(pg: &Client) -> Result<(Rule, i64), Error> {
    let version = removal::version(pg).await?;
    let (keep, floor, text_floor) = match keep_rule::read(pg).await? {
        Some(rule) => (rule.keep, rule.floors.events, rule.floors.text),
        None => (Keep::ALL, 0, 0),
    };
    let mut removed = Removed::default();
    for removal in removal::all(pg).await?.into_iter().filter(Removal::stands) {
        match removal.what {
            What::Pubkey(pubkey) => removed.pubkeys.insert(pubkey8(&pubkey.0)),
            What::Event(key) => removed.events.insert(key.id),
            // Its writer asks for itself (`removal::is_undone`).
            What::Import(_) => false,
            // A relay may give it again.
            What::Lost(_) => false,
        };
    }
    let rule = Rule::new(&keep, floor, text_floor, removed).map_err(|e| Error::KeepRule {
        reason: format!("{e:?}"),
    })?;
    Ok((rule, version))
}

/// Every removal, the oldest first; those that are taken back too.
pub async fn removals(store: &Store) -> Result<Vec<Removal>, Error> {
    store.postgres_run(Again::Always, removal::all).await
}

/// The number of the last removal that took copies out, 0 with none; `None` while one takes some: a count that is made
/// between two reads that differ can hold half of it.
pub async fn last_taken(store: &Store) -> Result<Option<u64>, Error> {
    store.postgres_run(Again::Always, removal::last_taken).await
}

/// Writes that `what` is removed: from now on nobody stores it, and the worker takes out what is there. Asked twice, it is
/// one.
pub async fn ask(store: &Store, what: What) -> Result<Removal, Error> {
    let now = clock::now();
    let (mut slot, seen) = store.pg_tx.lock().await;
    slot.run(Again::Always, seen, |mut c| async move {
        let asked = removal::ask(&mut c, what, now).await;
        (c, asked)
    })
    .await
}

/// Whether it is written already that the rule of `version` takes events out.
pub(crate) async fn is_taking(store: &Store, version: i64) -> Result<bool, Error> {
    store
        .postgres_run(Again::Always, |pg| keep_rule::is_taking(pg, version))
        .await
}

/// Writes that the rule of `version` takes events out of the record from now on. `false`: another one is in force since.
pub(crate) async fn rule_takes(store: &Store, version: i64) -> Result<bool, Error> {
    let (mut slot, seen) = store.pg_tx.lock().await;
    slot.run(Again::Always, seen, |mut c| async move {
        let takes = keep_rule::takes(&mut c, version).await;
        (c, takes)
    })
    .await
}

/// Takes the removal `id` back. `false`: there is none, or it goes on and has to end first.
pub async fn allow(store: &Store, id: i32) -> Result<bool, Error> {
    let now = clock::now();
    let (mut slot, seen) = store.pg_tx.lock().await;
    slot.run(Again::Always, seen, |mut c| async move {
        let allowed = removal::allow(&mut c, id, now).await;
        (c, allowed)
    })
    .await
}

/// Begins the removal `id` again, or each one that stands once a copy brought rows back (`removal::begin_again`).
pub async fn begin_again(store: &Store, id: Option<i32>) -> Result<(), Error> {
    let at = "begin a removal again";
    let (mut slot, seen) = store.pg_tx.lock().await;
    slot.run(Again::Always, seen, |mut c| async move {
        let again = async {
            let tx = c.transaction().await.map_err(pg_error(at))?;
            removal::begin_again(&tx, id).await?;
            tx.commit().await.map_err(pg_error(at))
        };
        let again = again.await;
        (c, again)
    })
    .await
}

/// One step of the first removal that can go on, a month at most; `Done`: none is open. One import is undone at a time:
/// the next one waits for its end.
pub async fn go_on(store: &Store) -> Result<Turn, Error> {
    let (mut waits, mut failed, mut undoes) = (None, None, false);
    for removal in removals(store).await? {
        let is_import = matches!(removal.what, What::Import(_));
        if removal.done_at.is_some() || is_import && undoes {
            continue;
        }
        match remove(store, &removal).await {
            Ok(Turn::More) => return Ok(Turn::More),
            Ok(Turn::Done) => {
                tracing::info!(id = removal.id, "a removal is done");
                return Ok(Turn::More);
            }
            Ok(Turn::Waits(why)) => waits = waits.or(Some(why)),
            Err(e) => failed = failed.or(Some(e)),
        }
        undoes |= is_import;
    }
    match failed {
        Some(e) => Err(e),
        None => Ok(waits.map_or(Turn::Done, Turn::Waits)),
    }
}

/// One step of a removal that has no `done_at` (acts A and B).
async fn remove(store: &Store, removal: &Removal) -> Result<Turn, Error> {
    match removal.what {
        What::Pubkey(_) | What::Event(_) => remove::take(store, removal).await,
        What::Import(run) => remove::undo(store, removal, run).await,
        What::Lost(month) => remove::take_lone(store, removal, month).await,
    }
}

/// Asks the tray what does not fit `rule`. A removal that has something there begins again: it was on its way when the
/// removal ended.
pub async fn misfits(store: &Store, rule: &Rule) -> Result<Misfits, Error> {
    let mut found = Misfits {
        rule: does_not_fit(store, &Misfit::of(rule)).await?,
        ..Misfits::default()
    };
    let done = |r: &Removal| r.stands() && r.done_at.is_some();
    let done: Vec<Removal> = removals(store).await?.into_iter().filter(done).collect();
    for removal in remove::in_tray(store, done).await? {
        begin_again(store, Some(removal.id)).await?;
        found.removals += 1;
    }
    Ok(found)
}

async fn does_not_fit(store: &Store, misfit: &Misfit) -> Result<bool, Error> {
    let bare = misfit
        .bare
        .as_ref()
        .map(|bare| format!("(content != '' AND {bare})"));
    let of_events: Vec<String> = misfit.gone.clone().into_iter().chain(bare).collect();
    for (table, parts) in [
        ("tray_events", of_events),
        (
            "tray_copy_changes",
            misfit.gone.clone().into_iter().collect(),
        ),
    ] {
        if parts.is_empty() {
            continue;
        }
        let sql = format!(
            "SELECT count() FROM (SELECT 1 FROM {table} WHERE {} LIMIT 1)",
            parts.join(" OR ")
        );
        let any: u64 = (store.clickhouse().query(&sql).fetch_one().await).map_err(ch_error(
            format!("look for rows of {table} that are not kept"),
        ))?;
        if any > 0 {
            return Ok(true);
        }
    }
    Ok(false)
}

/// The 8-byte beginnings of `of` as a list of a statement, with its parameters.
fn beginnings(of: impl Iterator<Item = [u8; 8]>) -> (String, Vec<String>) {
    fallback::id8s_of(&of.collect::<Vec<_>>())
}
