//! The epochs of the rounds (docs/spec/census.md#storage): the one way from a round to the census chain of the store. A
//! round is opened, takes the rows of its checks and the copies of its changes, and is sent as one epoch with its
//! `rounds` row. The types close three sequences that the writer of the store leaves to its caller:
//!
//! - Two rounds open at once, so that the later one could be sent first, do not compile: an open round borrows the
//!   `Epochs` until it is sent or dropped.
//!
//!   ```compile_fail,E0499
//!   # async fn twice(epochs: &mut bigbrotr_census::epochs::Epochs) -> Result<(), bigbrotr_census::Error> {
//!   let one = epochs.open().await?;
//!   let two = epochs.open().await?;
//!   drop(one);
//!   # Ok(())
//!   # }
//!   ```
//!
//! - The checks of a round that is dropped give no `relay_latest` row: their tokens are in the round, which gives none
//!   of them out, and go with it.
//!
//!   ```compile_fail,E0382
//!   # use bigbrotr_core::doc::Health;
//!   # async fn dropped(
//!   #     epochs: &mut bigbrotr_census::epochs::Epochs,
//!   #     row: bigbrotr_store::writer::RoundRow,
//!   # ) -> Result<(), bigbrotr_census::Error> {
//!   let round = epochs.open().await?;
//!   drop(round);
//!   round.send(row, |_| Health::Up).await?;
//!   # Ok(())
//!   # }
//!   ```
//!
//! - A number is given by `Epochs` alone, never by the caller, and moves on only when its round is sent: no two rounds
//!   sent have one number, and a round that is not stored leaves its number to the next.

use std::collections::HashSet;
use std::future::Future;

use bigbrotr_core::RelayId;
use bigbrotr_core::doc::{CheckStatus, Health};
use bigbrotr_core::relay_state::CheckReason;
use bigbrotr_store::Store;
use bigbrotr_store::census::CensusLock;
use bigbrotr_store::writer::{
    CensusAck, CensusEpoch, CertRow, CheckKind, CheckRow, Checked, DocRow, IpInfoRow, Round,
    RoundRow,
};
use tokio::sync::{mpsc, watch};

use crate::Error;
use crate::cycle::MONITOR;

/// The way of the rounds of a run into its census chain: the sender of its rows, its acknowledgements and the number
/// of the next round.
pub struct Epochs {
    rows: mpsc::Sender<CensusEpoch>,
    acked: watch::Receiver<Option<CensusAck>>,
    next: u32,
    /// An epoch was sent and its acknowledgement is not seen yet.
    in_flight: bool,
}

impl Epochs {
    /// The rounds from number `first` on, into the chain that takes `rows` and tells `acked`.
    pub fn new(
        rows: mpsc::Sender<CensusEpoch>,
        acked: watch::Receiver<Option<CensusAck>>,
        first: u32,
    ) -> Epochs {
        Epochs {
            rows,
            acked,
            next: first,
            in_flight: false,
        }
    }

    /// The number of the next round that is sent.
    pub fn next(&self) -> u32 {
        self.next
    }

    /// Ends once the chain has committed the last round that was sent, at once with none; false when the chain ended.
    pub fn stored(&self) -> impl Future<Output = bool> + use<> {
        let (mut acked, waits) = (self.acked.clone(), self.in_flight);
        async move { !waits || acked.changed().await.is_ok() }
    }

    /// Opens the next round once the chain has committed the last one: every row of every round before it, the copies
    /// of its changes among them, is stored. `Err(ChainEnded)` when the chain ended with a round not acknowledged.
    pub async fn open(&mut self) -> Result<OpenRound<'_>, Error> {
        if self.in_flight {
            self.acked.changed().await.map_err(|_| Error::ChainEnded)?;
            self.in_flight = false;
        }
        Ok(OpenRound {
            round: Round::open(self.next, MONITOR),
            epochs: self,
            epoch: CensusEpoch::new(),
            checks: Vec::new(),
            subjects: HashSet::new(),
        })
    }
}

/// What the checks of a round name by their hash or their address, and is not stored yet.
#[derive(Debug, Default)]
pub struct Contents {
    pub docs: Vec<DocRow>,
    pub certs: Vec<CertRow>,
    pub ip_info: Vec<IpInfoRow>,
}

/// An open round: the epoch that it fills and the checks that the epoch took. Dropped, it stores nothing.
#[must_use = "a round that is not sent stores nothing"]
pub struct OpenRound<'e> {
    epochs: &'e mut Epochs,
    round: Round,
    epoch: CensusEpoch,
    checks: Vec<(RelayId, Checked)>,
    subjects: HashSet<RelayId>,
}

impl OpenRound<'_> {
    /// Puts `rows`, the checks of the round, into its epoch: the copies of each relay that they cite and of its host,
    /// read on the session of `lock` (`CensusLock::copies`), then the rows. A row that the epoch refuses would be a
    /// fault of the census: it is not stored, and the log names its relay.
    pub async fn checks(&mut self, lock: &CensusLock, rows: Vec<CheckRow>) -> Result<(), Error> {
        let relays: Vec<RelayId> = rows.iter().map(|r| RelayId(r.relay)).collect();
        self.copies(lock, &relays).await?;
        for row in rows {
            let relay = RelayId(row.relay);
            // A `skip` is a check that did not run (docs/spec/census.md#check-result).
            let ran = row.kind == CheckKind::Open && row.status != CheckStatus::Skip;
            // `relay_latest` names the document and the certificate of its row, so one that this installation held back
            // leaves the row before it there.
            let is_held = matches!(row.kind, CheckKind::Nip11 | CheckKind::Ssl)
                && (row.status, row.reason) == (CheckStatus::Skip, Some(CheckReason::Monitor));
            match self.epoch.push_check(&self.round, row) {
                Ok(check) => {
                    if !is_held {
                        self.checks.push((relay, check));
                    }
                    if ran {
                        self.subjects.insert(relay);
                    }
                }
                Err(e) => {
                    tracing::warn!(relay_id = relay.0, error = %e, "a check of the census is refused: it is not stored");
                }
            }
        }
        Ok(())
    }

    /// Puts the copies of `relays` and of their hosts into the epoch. A check of a host cites no relay, so a round that
    /// checked a host and none of its relays gives the relay that it did it for here, before `checks`.
    pub async fn copies(&mut self, lock: &CensusLock, relays: &[RelayId]) -> Result<(), Error> {
        let copies = lock.copies(relays).await.map_err(Error::Store)?;
        for (relay, host) in copies {
            let id = relay.id.0;
            if let Err(e) = self
                .epoch
                .push_host_copy(host)
                .and_then(|()| self.epoch.push_relay_copy(relay))
            {
                tracing::warn!(relay_id = id, error = %e, "a copy is refused: the checks of its relay are not stored");
            }
        }
        Ok(())
    }

    /// Puts the contents that the checks of the round name into its epoch.
    pub fn contents(&mut self, contents: Contents) {
        let Contents {
            docs,
            certs,
            ip_info,
        } = contents;
        docs.into_iter().for_each(|d| self.epoch.push_doc(d));
        certs.into_iter().for_each(|c| self.epoch.push_cert(c));
        ip_info.into_iter().for_each(|i| self.epoch.push_ip_info(i));
    }

    /// The relays whose `open` check the epoch took, each once (docs/spec/data.md#census-tables, `subjects`).
    pub fn subjects(&self) -> u32 {
        u32::try_from(self.subjects.len()).unwrap_or(u32::MAX)
    }

    /// Puts the copies of the state log rows that PostgreSQL marks as not yet copied into the epoch
    /// (`CensusLock::copy_missing`). A call that fails puts none: it can be made again.
    pub async fn copy_log(&mut self, store: &Store, lock: &CensusLock) -> Result<u64, Error> {
        lock.copy_missing(store, &mut self.epoch)
            .await
            .map_err(Error::Store)
    }

    /// Puts the rows of the alias tests that no round has sent yet into the epoch (`CensusLock::take_tests`). A call that
    /// fails puts none: it can be made again.
    pub async fn alias_tests(&mut self, lock: &CensusLock) -> Result<u64, Error> {
        lock.take_tests(&mut self.epoch).await.map_err(Error::Store)
    }

    /// Sends the round to the chain: the `relay_latest` row of each check (`checks`), with the health that `health` gives its
    /// relay, and the `rounds` row `row`. The chain stores the checks and the copies before both
    /// (docs/spec/census.md#storage).
    pub async fn send(
        self,
        row: RoundRow,
        health: impl Fn(RelayId) -> Health,
    ) -> Result<(), Error> {
        let OpenRound {
            epochs,
            round,
            mut epoch,
            checks,
            subjects: _,
        } = self;
        for (relay, check) in checks {
            // A check of a host or of an address has no relay, and so no health.
            epoch.push_latest(check, (relay.0 != 0).then(|| health(relay)));
        }
        epoch.push_round(round, row);
        // Nothing is in flight, so each acknowledgement from here on is the one of this epoch.
        epochs.acked.mark_unchanged();
        epochs
            .rows
            .send(epoch)
            .await
            .map_err(|_| Error::ChainEnded)?;
        epochs.in_flight = true;
        // u32 rounds of 5 min last 40,000 years.
        epochs.next = epochs.next.saturating_add(1);
        Ok(())
    }
}
