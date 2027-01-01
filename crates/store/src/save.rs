//! Saving and bringing back (acts D, E and F): what was written on a day goes to the target once, each month anew in turn, and
//! the small tables each night. `tables` says of each table how it is saved, and no other place names one. What a fault
//! costs is told: on `status` as what an act waits for, or in `not_read` as what the record does not have.

mod back;
mod here;
mod list;
mod out;
mod place;
mod plan;
mod postgres;
mod rows;
mod told;

use std::time::Duration;

use bigbrotr_core::time::Date;

pub use self::back::{Checked, Mended, Restore, check};
pub use self::here::{COPIED, COPIES, COPIES_MOUNTED, files, target, target_of, url};
pub use self::list::What;
pub use self::out::{Due, at_once as now, new_target};
pub use self::place::{Address, FILE_MOUNT, Target};
pub use self::told::{
    Nights, RestorePlan, Restoring, Standing, ended, nights, restoring, standing,
};
use crate::pg::Again;
use crate::pg::lock::{JobLock, Key};
use crate::tables::{Saved, TABLES};
use crate::upkeep::{Turn, Waits};
use crate::{Error, Store, pg_error};

/// A month of the tables of one kind, by the value of its partition: `2` is that of the profiles and lists.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct Month {
    pub table: &'static str,
    pub partition: u32,
}

impl Month {
    /// Its rows passed the tray, so the copies of the days have those that came since its own copy.
    fn is_of_tray(&self) -> bool {
        TABLES
            .iter()
            .any(|t| t.name == self.table && t.saved == Saved::Tray)
    }
}

/// Saves a day of the tray: one that is over once, and of the day of today what is there.
pub async fn day(store: &Store, target: &Target, day: Date) -> Result<Turn, Error> {
    out::day(store, target, day).await.or_else(waits)
}

/// Saves PostgreSQL, the whole tables, `settings` (the files that a person wrote, by name), the new counts, and each month
/// without a tray that changed since it was saved. First it takes away what nobody needs at the target: so many `nights` can be
/// brought back, and with `None` no night goes.
pub async fn state(
    store: &Store,
    target: &Target,
    settings: Vec<(String, Vec<u8>)>,
    nights: Option<u32>,
) -> Result<Turn, Error> {
    out::state(store, target, settings, nights)
        .await
        .or_else(waits)
}

/// The months and counts that are still to save on the day `today`, in this order: those that would not come back whole, and
/// then the oldest copies. What was saved is not in the next answer.
pub async fn due(store: &Store, target: &Target, today: Date) -> Result<Due, Error> {
    out::due(store, target, today).await
}

/// Saves one of `due` anew.
pub async fn anew(store: &Store, target: &Target, what: What) -> Result<Turn, Error> {
    out::anew(store, target, what).await.or_else(waits)
}

/// Mends a month of which the engine lost a part (act E), as far as the tray and the copies go; `None`: there is no target.
pub async fn mend(store: &Store, target: Option<&Target>, month: Month) -> Result<Mended, Error> {
    match back::mend(store, target, month).await {
        Err(Error::BackupFailed { detail, .. }) => Ok(Mended::Waits(Waits::Target(detail))),
        mended => mended,
    }
}

/// Goes on with the restore that `Restore::begin` began (act F); `Done` also when none goes on.
pub async fn bring_back(store: &Store, target: &Target) -> Result<Turn, Error> {
    back::goes_on(store, target).await.or_else(waits)
}

/// Whether a restore goes on. A role asks with its lock, which a restore takes too: so none begins after the answer.
pub async fn is_restoring(store: &Store) -> Result<bool, Error> {
    store
        .postgres_run(Again::Always, |pg| async move {
            pg.query_one("SELECT EXISTS (SELECT FROM restoring)", &[])
                .await
                .map(|row| row.get(0))
                .map_err(pg_error("read whether a restore goes on"))
        })
        .await
}

/// Waits for the end of a restore, without the lock of the role: a removal that runs again in it can wait for the next
/// start of collect.
pub async fn after_restore(store: &Store) -> Result<(), Error> {
    const LOOK: Duration = Duration::from_secs(10);
    let mut said = false;
    while is_restoring(store).await? {
        if !said {
            tracing::warn!("nothing is written until the restore has ended");
            said = true;
        }
        tokio::time::sleep(LOOK).await;
    }
    Ok(())
}

/// The lock of each act: one of them runs at a time. `None`: another process has it. That of the act before ends with its
/// session, a moment after the act.
async fn lock(store: &Store) -> Result<Option<JobLock>, Error> {
    JobLock::take_within(store, Key::BACKUP, MOMENT).await
}

const MOMENT: Duration = Duration::from_secs(5);

/// What the target does not take or give is no fault of the act: it is said on `status`, and done again.
fn waits(e: Error) -> Result<Turn, Error> {
    match e {
        Error::BackupFailed { detail, .. } => Ok(Turn::Waits(Waits::Target(detail))),
        e => Err(e),
    }
}
