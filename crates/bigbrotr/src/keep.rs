//! `[keep]` of the file at the start of a role that reads it: the store decides whether it is in force or waits for a yes
//! (`upkeep::keep`), and the log says so.

use bigbrotr_core::clock;
use bigbrotr_core::keep::Keep;
use bigbrotr_store::upkeep::keep::{self, Taken};
use bigbrotr_store::{Error, Store};

/// Takes the rule that the file asks for, before the role stores or removes anything.
pub(crate) async fn take(store: &Store, file: &Keep) -> Result<(), Error> {
    match keep::take(store, file, clock::now()).await? {
        Taken::Same => {}
        Taken::InForce => tracing::info!("[keep] of the file is in force"),
        Taken::Waits(wish, takes, _) => tracing::warn!(
            code = wish.code,
            ?takes,
            "[keep] of the file takes something away, so the rule before it stays in force until bigbrotr keep \
             --confirm with this code"
        ),
    }
    Ok(())
}
