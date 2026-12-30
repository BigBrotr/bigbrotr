//! The one door of the statements that write stored rows again (docs/spec/data.md#no-row-comes-back). Such a statement
//! reads its rows at its start and puts them there at its end, and ClickHouse goes on with it when its client has died:
//! beside a removal it brings back what the removal took. So each one goes through `CopyDoor`, which holds the lock `copies`
//! in shared mode and gives it an id, and a removal goes through `RemovalDoor`, which takes the lock alone and waits until no
//! query with such an id runs. The lock shows a copy whose process lives, the id one whose process died.

use std::sync::atomic::{AtomicU64, Ordering};
use std::time::Duration;

use tokio::time::Instant;

use super::chain_id::Installation;
use crate::client::{Client, Query};
use crate::pg::lock::{JobLock, Key};
use crate::{Error, Store, pg_error};

/// The least wait of a removal: the server lists a query for a moment after its answer.
const LISTED: Duration = Duration::from_secs(1);
/// The time between two reads of the copies that run.
const POLL: Duration = Duration::from_millis(100);

/// A session for the lock `copies`, and the ids `copy:<database>:<session>:<n>:<token>` of what it sends.
struct Session {
    lock: JobLock,
    ch: Client,
    installation: Installation,
    /// Of no other session: a copy whose process died can still run.
    id: String,
    sent: AtomicU64,
}

impl Session {
    async fn open(config: &tokio_postgres::Config, ch: &Client) -> Result<Session, Error> {
        let lock = JobLock::open(config, Key::COPIES).await?;
        let installation = Installation::read(ch, &lock.pg).await?;
        let id = lock.pg.query_one("SELECT gen_random_uuid()::text", &[]);
        let id = id.await.map_err(pg_error("name a session of copies"))?;
        Ok(Session {
            lock,
            ch: ch.clone(),
            installation,
            id: id.get(0),
            sent: AtomicU64::new(0),
        })
    }

    /// `copy:<database>:`, the start of every id.
    fn start(&self) -> String {
        format!("copy:{}:", self.installation.database)
    }

    /// Sends `query`, which writes stored rows again, with an id, after a proof that the session holds the lock. An error
    /// is one of the step `at`.
    async fn send(&self, at: &str, query: Query) -> Result<(), Error> {
        self.lock.prove(at).await?;
        let n = self.sent.fetch_add(1, Ordering::Relaxed);
        let id = format!("{}{}:{n}{}", self.start(), self.id, self.installation.end());
        let sent = query.with_setting("query_id", id).execute().await;
        sent.map_err(|e| self.installation.error(at, e))
    }
}

/// The right to write stored rows again, until it goes: no row is removed meanwhile. A removal waits for it, so it is held
/// for the copies alone.
pub(crate) struct CopyDoor(Session);

impl CopyDoor {
    /// Waits, with no bound, for a statement that removes rows.
    pub(crate) async fn hold(
        config: &tokio_postgres::Config,
        ch: &Client,
    ) -> Result<CopyDoor, Error> {
        let session = Session::open(config, ch).await?;
        session.lock.share().await?;
        Ok(CopyDoor(session))
    }

    /// `hold` with no wait: `None` while a statement removes rows, or waits for the copies that run.
    pub(crate) async fn try_hold(store: &Store) -> Result<Option<CopyDoor>, Error> {
        let session = Session::open(&store.pg_config, store.clickhouse()).await?;
        let holds = session.lock.try_share().await?;
        Ok(holds.then_some(CopyDoor(session)))
    }

    /// The client of the copies.
    pub(crate) fn ch(&self) -> &Client {
        &self.0.ch
    }

    /// The PostgreSQL session of the lock.
    pub(crate) fn pg(&self) -> &tokio_postgres::Client {
        &self.0.lock.pg
    }

    pub(crate) async fn send(&self, at: &str, query: Query) -> Result<(), Error> {
        self.0.send(at, query).await
    }
}

impl Store {
    pub(crate) async fn copy_door(&self) -> Result<CopyDoor, Error> {
        CopyDoor::hold(&self.pg_config, self.clickhouse()).await
    }
}

/// The door as a prune has it: closed to the copies while one of its statements removes rows.
pub(crate) struct RemovalDoor {
    session: Session,
    /// How long a removal waits for the copies that run.
    bound: Duration,
}

impl RemovalDoor {
    pub(crate) async fn open(store: &Store, bound: Duration) -> Result<RemovalDoor, Error> {
        Ok(RemovalDoor {
            session: Session::open(&store.pg_config, store.clickhouse()).await?,
            bound,
        })
    }

    /// Runs `removal` while nothing writes stored rows again. `Err(CollectNotStopped)`: a copy still runs at the bound,
    /// and nothing of `removal` has begun.
    pub(crate) async fn alone<T>(
        &self,
        removal: impl Future<Output = Result<T, Error>>,
    ) -> Result<T, Error> {
        self.no_copy_runs().await?;
        let done = removal.await;
        let at = "prove the lock copies: its session ended, so a copy could run beside a removal";
        let held = self.session.lock.unlock(at).await;
        let done = done?;
        held?;
        Ok(done)
    }

    /// Sends a removal that also writes stored rows again, inside `alone`: a partition that takes the place of another one.
    pub(crate) async fn send(&self, at: &str, query: Query) -> Result<(), Error> {
        self.session.send(at, query).await
    }

    /// Takes the lock alone, and waits until no copy runs.
    async fn no_copy_runs(&self) -> Result<(), Error> {
        let Session { lock, ch, .. } = &self.session;
        let (called, bound) = (Instant::now(), self.bound.max(LISTED));
        // A command shows its warnings.
        let says = || {
            tracing::warn!(
                "the prune waits, at most {} s, for a statement that writes stored rows again: beside it, what the prune \
                 removes would come back",
                bound.as_secs()
            );
        };
        let mut said = false;
        if !lock.lock_within(LISTED).await? {
            says();
            said = true;
            if !lock
                .lock_within(bound.saturating_sub(called.elapsed()))
                .await?
            {
                return Err(self.still_runs());
            }
        }
        while self
            .session
            .installation
            .running(ch, &self.session.start())
            .await?
            > 0
        {
            if called.elapsed() >= bound {
                lock.unlock("free the lock copies").await?;
                return Err(self.still_runs());
            }
            if called.elapsed() >= LISTED && !said {
                says();
                said = true;
            }
            tokio::time::sleep(POLL).await;
        }
        Ok(())
    }

    fn still_runs(&self) -> Error {
        Error::CollectNotStopped {
            detail: format!(
                "a statement that writes stored rows again, of collect, an import, maintain or a prune that was stopped, did \
                 not end in {} s",
                self.bound.as_secs()
            ),
            fix: "run the prune again: ClickHouse goes on with the statement to its end".to_owned(),
        }
    }
}
