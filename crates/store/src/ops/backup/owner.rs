//! The installation that a backup target belongs to (docs/spec/deploy.md#target-owner). Two installations that write to
//! one target expire each other's pieces, and the job lock `backup` holds only the commands of one. So the target names
//! its installation in `INSTALLATION.json`, and every write there asks first: `backup run`, `backup verify` and each
//! expiry. A read (`backup list`, `restore`, `doctor`) needs no owner.
//!
//! The file is data: its id is compared, and is never a path or a part of a statement. A file that does not read, and a
//! target that holds backups and no such file, are of another installation: a person decides, never this code.

use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

use super::target::{Target, failed};
use crate::Error;
use crate::pg::rows::installation;

const PATH: &str = "INSTALLATION.json";

/// What a target of another installation is, after its name.
pub(crate) const OF_ANOTHER: &str = "holds the backups of another installation";

/// `bigbrotr.backup.installation/1`, `INSTALLATION.json`: whose backups the target holds.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct OwnerDoc {
    pub format: OwnerFormat,
    /// The random id of the installation: no key, no name, no address.
    pub id: String,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub enum OwnerFormat {
    #[serde(rename = "bigbrotr.backup.installation/1")]
    V1,
}

/// This installation, as the owner of the target of one run.
#[derive(Clone, Debug)]
pub(crate) struct Own {
    pub(crate) id: String,
}

/// What the target says of its owner.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Owner {
    /// The target holds no backup and no `INSTALLATION.json`.
    Nobody,
    This,
    Another,
}

impl Own {
    pub(crate) async fn read(pg: &tokio_postgres::Client) -> Result<Own, Error> {
        let id = installation::id(pg).await?;
        Ok(Own { id })
    }

    pub(crate) async fn at(&self, target: &Target) -> Result<Owner, Error> {
        if let Some(bytes) = target.get(PATH).await? {
            let doc = serde_json::from_slice::<OwnerDoc>(&bytes).ok();
            let this = doc.is_some_and(|doc| doc.id == self.id);
            return Ok(if this { Owner::This } else { Owner::Another });
        }
        for folder in ["backups", "pieces"] {
            if !target.children(folder).await?.is_empty() {
                return Ok(Owner::Another);
            }
        }
        Ok(Owner::Nobody)
    }

    /// Makes the target the one of this installation: an empty one, or with `take_over` whatever one. Every other target
    /// is refused with both ways on.
    pub(crate) async fn claim(&self, target: &Target, take_over: bool) -> Result<(), Error> {
        match self.at(target).await? {
            Owner::This => return Ok(()),
            Owner::Another if !take_over => return Err(refused()),
            Owner::Nobody | Owner::Another => {}
        }
        let doc = OwnerDoc {
            format: OwnerFormat::V1,
            id: self.id.clone(),
        };
        let json = serde_json::to_vec_pretty(&doc)
            .map_err(|e| failed(format!("{PATH} cannot be written: {e}")))?;
        target.put(PATH, json).await?;
        // Two installations can find one empty target at the same time: the one whose file stays has it.
        self.still(target).await
    }

    /// Refuses a target of another installation; an empty one passes.
    pub(crate) async fn only(&self, target: &Target) -> Result<(), Error> {
        match self.at(target).await? {
            Owner::This | Owner::Nobody => Ok(()),
            Owner::Another => Err(refused()),
        }
    }

    /// Ends a run whose target another installation took over since `claim`, before its next write or delete.
    pub(crate) async fn still(&self, target: &Target) -> Result<(), Error> {
        match self.at(target).await? {
            Owner::This => Ok(()),
            Owner::Nobody | Owner::Another => Err(Error::BackupFailed {
                detail: "another installation took the backup target over while this backup ran"
                    .to_owned(),
                fix: ways(),
            }),
        }
    }
}

/// The address of the target is not in it: `status backup` and a report show the text (docs/spec/cli.md#doctor).
fn refused() -> Error {
    Error::BackupRefused {
        reason: format!("the backup target {OF_ANOTHER}"),
        fix: ways(),
    }
}

/// The two ways on, of which a person takes one.
pub fn ways() -> String {
    "when the machine that made them is gone, or this record was restored from them: bigbrotr backup run --take-over. \
     Else give this installation a target of its own: write it as BIGBROTR_BACKUP_URL in .env, then bigbrotr config \
     env && docker compose up -d"
        .to_owned()
}
