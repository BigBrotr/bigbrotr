//! The installation that a backup target belongs to (docs/spec/deploy.md#target-owner). Two installations that write to
//! one target expire each other's pieces, and the job lock `backup` holds only the commands of one. So the target names
//! its installation in `INSTALLATION.json`, and every write there asks first: `backup run`, `backup verify` and each
//! expiry. A read (`backup list`, `restore`, `doctor`) needs no owner.
//!
//! The file is data: its id is compared, and is never a path or a part of a statement. With a file that does not read, or
//! none beside backups, the text says whose the newest backup is, and a person decides, never this code.

use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

use super::Backups;
use super::target::{Target, failed};
use crate::Error;
use crate::pg::rows::installation;

const PATH: &str = "INSTALLATION.json";

/// What a target of another installation is, after its name.
const OF_ANOTHER: &str = "holds the backups of another installation";
/// The same of a target of this installation whose file is gone or damaged.
const LOST: &str =
    "holds the backups of this installation, but its file INSTALLATION.json is gone or damaged";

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
    /// Its file is gone or does not read, and its newest backup is of this installation.
    Lost,
}

impl Owner {
    /// What a person reads of a target that this installation may not write to, and the way on; `None` when it may.
    pub(crate) fn refusal(self) -> Option<(String, String)> {
        match self {
            Owner::This | Owner::Nobody => None,
            Owner::Another => Some((format!("the backup target {OF_ANOTHER}"), ways())),
            Owner::Lost => Some((
                format!("the backup target {LOST}"),
                "bigbrotr backup run --take-over: it writes the file again, and the backups there stay the ones of this \
                 installation"
                    .to_owned(),
            )),
        }
    }
}

impl Own {
    pub(crate) async fn read(pg: &tokio_postgres::Client) -> Result<Own, Error> {
        let id = installation::id(pg).await?;
        Ok(Own { id })
    }

    pub(crate) async fn at(&self, target: &Target) -> Result<Owner, Error> {
        let file = target.get(PATH).await?;
        let doc = file.as_deref().map(serde_json::from_slice::<OwnerDoc>);
        if let Some(Ok(doc)) = doc {
            let this = doc.id == self.id;
            return Ok(if this { Owner::This } else { Owner::Another });
        }
        let found = Backups::read(target).await?;
        if found.all.last().is_some_and(|m| m.installation == self.id) {
            return Ok(Owner::Lost);
        }
        if file.is_some() {
            return Ok(Owner::Another);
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
            owner if !take_over => refused(owner)?,
            _ => {}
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
        refused(self.at(target).await?)
    }

    /// Ends a run whose target another installation took over since it began, before its next write or delete.
    pub(crate) async fn still(&self, target: &Target) -> Result<(), Error> {
        let (detail, fix) = match self.at(target).await? {
            Owner::This => return Ok(()),
            Owner::Nobody | Owner::Another => (
                "another installation took the backup target over while this command ran"
                    .to_owned(),
                ways(),
            ),
            lost @ Owner::Lost => {
                let (detail, fix) = lost.refusal().unwrap_or_default();
                (format!("{detail}, since this command began"), fix)
            }
        };
        Err(Error::BackupFailed { detail, fix })
    }
}

/// The address of the target is not in it: `status backup` and a report show the text (docs/spec/cli.md#doctor).
fn refused(owner: Owner) -> Result<(), Error> {
    match owner.refusal() {
        None => Ok(()),
        Some((reason, fix)) => Err(Error::BackupRefused { reason, fix }),
    }
}

/// The two ways on, of which a person takes one.
pub fn ways() -> String {
    "when the machine that made them is gone, or this record was restored from them: bigbrotr backup run --take-over. \
     Else give this installation a target of its own: write it as BIGBROTR_BACKUP_URL in .env, then bigbrotr config \
     env && docker compose up -d"
        .to_owned()
}
