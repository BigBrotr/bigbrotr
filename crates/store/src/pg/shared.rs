//! The PostgreSQL connection that the requests of a `Store` share, opened again after it ends (a restart of
//! PostgreSQL, a terminated backend), and the rule of when a call runs again on the new connection.

use std::future::Future;
use std::sync::OnceLock;
use std::sync::atomic::{AtomicU64, Ordering};

use tokio::sync::watch;
use tokio_postgres::Client;
use tokio_postgres::error::SqlState;

use crate::reach::{self, Patience};
use crate::{Error, connect_timed_out, postgres_client};

/// When a call runs again, once, on a new connection after its connection ended in the call.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Again {
    /// A read or an idempotent write: after any end of the connection.
    Always,
    /// A write that counts: only when its statement did not take effect. That is so when PostgreSQL answered it with
    /// the end of the session (it sends that answer instead of the answer of a statement that it did not commit), and
    /// when the session ended while no request waited for an answer (`Ended::idle`): then the request never went out.
    /// A request that waits makes `idle` false, also one that no call reads: the Close that `tokio-postgres` sends with
    /// no wait when a prepared statement drops. So such a call starts with no request of an earlier call waiting
    /// (`Connection::run`), and a count that is the first request of its call (`Coordination::count_connection`) runs
    /// again whenever it did not go out. In a call of more statements (`Coordination::count_url`, a transaction) the
    /// Close of an earlier one can still wait: a session that ends then is not `idle`, and the call returns its error.
    /// A connection that ended with a request sent and no answer can have ended after the commit: the call returns its
    /// error, and the next call opens a new connection.
    Unless,
}

impl Again {
    /// Whether a call that failed with `e` on the connection of `ended` runs again on a new connection.
    pub(crate) async fn after(self, e: &Error, ended: &Ended) -> bool {
        let Error::Postgres { source, .. } = e else {
            return false;
        };
        if server_end(source) {
            return true;
        }
        if !source.is_closed() {
            return false;
        }
        match self {
            Again::Always => true,
            Again::Unless => ended.idle().await,
        }
    }
}

/// An answer by which PostgreSQL ends the session: a terminated backend, a shutdown, a server that starts or stops.
pub(crate) fn server_end(e: &tokio_postgres::Error) -> bool {
    matches!(
        e.code(),
        Some(&SqlState::ADMIN_SHUTDOWN | &SqlState::CRASH_SHUTDOWN | &SqlState::CANNOT_CONNECT_NOW)
    )
}

/// How the connection of one client ended, set when its connection task ends.
#[derive(Clone, Debug)]
pub(crate) struct Ended(watch::Receiver<Option<bool>>);

impl Ended {
    pub(crate) fn new(rx: watch::Receiver<Option<bool>>) -> Ended {
        Ended(rx)
    }

    /// Whether PostgreSQL ended the session while no request of the client waited for an answer: `tokio-postgres`
    /// reads it as an answer of no request (an idle backend terminated, a shutdown), and it reads the socket before
    /// it sends a new request, so every request that failed with "closed" never went out. Waits for the end of the
    /// connection task: a request sees "closed" when the task drops the connection, just before it ends.
    async fn idle(&self) -> bool {
        let mut rx = self.0.clone();
        rx.wait_for(Option::is_some)
            .await
            .is_ok_and(|end| *end == Some(true))
    }

    /// Settles when the connection task has ended, for any cause: the session is gone.
    pub(crate) async fn wait(&self) {
        let mut rx = self.0.clone();
        // An error is a sender dropped with no value: the task ended too.
        let _ = rx.wait_for(Option::is_some).await;
    }
}

/// The new connections of one connection slot that PostgreSQL did not answer in the connect timeout, counted. The calls
/// that wait for a connect share its timeout: a call that read the count before a connect that timed out does not try
/// again, and returns that timeout. So with a hung server, each call that needs a connection returns within one connect
/// timeout after it starts to wait, not after one timeout for each call queued before it. Only a timeout is shared: a
/// connect that PostgreSQL refuses or answers with an error ends in one round trip, so a call that tries again waits
/// no longer, and returns its own error (an `Error::Postgres` cannot be copied).
#[derive(Debug, Default)]
pub(crate) struct Timeouts(AtomicU64);

impl Timeouts {
    /// The count now: a call reads it before it waits for the slot.
    pub(crate) fn seen(&self) -> u64 {
        self.0.load(Ordering::Acquire)
    }

    /// A new connection, or the timeout of a connect that ended after the count was `seen`, without a try.
    pub(crate) async fn connect(
        &self,
        seen: u64,
        config: &tokio_postgres::Config,
    ) -> Result<(Client, Ended), Error> {
        if self.seen() != seen {
            return Err(connect_timed_out(config));
        }
        let opened = postgres_client(config).await;
        if matches!(opened, Err(Error::Timeout { .. })) {
            self.0.fetch_add(1, Ordering::AcqRel);
        }
        opened
    }
}

/// One connection that many tasks use at once: `tokio-postgres` sends their requests in a pipeline. A request finds
/// the newest connection; when it is closed, the first request opens a new one and the others wait for it. An ended
/// connection stays in the chain until the store drops (a few hundred bytes for each end of the connection), so a
/// `&Client` that a caller holds is never freed under it: a call on it fails, and the next call takes the new one.
pub(crate) struct Shared {
    config: tokio_postgres::Config,
    first: Link,
    /// One new connection at a time.
    opening: tokio::sync::Mutex<()>,
    timeouts: Timeouts,
}

struct Link {
    client: Client,
    ended: Ended,
    /// The connection opened after this one ended.
    next: OnceLock<Box<Link>>,
}

impl Shared {
    pub(crate) async fn open(
        config: &tokio_postgres::Config,
        patience: Patience,
    ) -> Result<Shared, Error> {
        Ok(Shared {
            config: config.clone(),
            first: Link::from(reach::postgres(config, patience).await?),
            opening: tokio::sync::Mutex::new(()),
            timeouts: Timeouts::default(),
        })
    }

    /// The newest connection, open or not: it never opens one.
    pub(crate) fn client(&self) -> &Client {
        &self.newest().client
    }

    fn newest(&self) -> &Link {
        let mut link = &self.first;
        while let Some(next) = link.next.get() {
            link = next;
        }
        link
    }

    /// Runs `call` on the newest connection, or on a new one when it is closed; after an end of the connection in the
    /// call, runs it once more on a new connection when `again` allows it. A count (`Again::Unless`) runs on a
    /// `Connection` of its own: here the requests of other calls wait on the connection, so `Ended::idle` is seldom
    /// true.
    /// `call` borrows a client for the life of `self`, as every client of the chain lives: no higher-ranked lifetime,
    /// so the future of the caller stays `Send`.
    pub(crate) async fn run<'s, T, F, Fut>(&'s self, again: Again, call: F) -> Result<T, Error>
    where
        F: Fn(&'s Client) -> Fut,
        Fut: Future<Output = Result<T, Error>>,
    {
        let newest = self.newest();
        let link = if newest.client.is_closed() {
            self.reopen(newest).await?
        } else {
            newest
        };
        match call(&link.client).await {
            Err(e) if again.after(&e, &link.ended).await => {
                call(&self.reopen(link).await?.client).await
            }
            done => done,
        }
    }

    /// A new connection in the place of `ended`, or the one that another call opened in its place meanwhile, or the
    /// timeout of a connect that ended while this call waited (`Timeouts`). Only this function appends to the chain,
    /// under `opening`, so the newest link has no next one yet.
    async fn reopen(&self, ended: &Link) -> Result<&Link, Error> {
        let seen = self.timeouts.seen();
        let _one = self.opening.lock().await;
        let last = self.newest();
        if !std::ptr::eq(last, ended) && !last.client.is_closed() {
            return Ok(last);
        }
        let new = Link::from(self.timeouts.connect(seen, &self.config).await?);
        tracing::info!("the postgres connection of the store is open again");
        Ok(last.next.get_or_init(|| Box::new(new)))
    }
}

impl From<(Client, Ended)> for Link {
    fn from((client, ended): (Client, Ended)) -> Link {
        Link {
            client,
            ended,
            next: OnceLock::new(),
        }
    }
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used, clippy::panic)]

    use super::*;
    use crate::testkit::TempDb;

    /// The backend of `c`, read by a simple query, so that no request of `c` is left without its answer: `query_one`
    /// with a text prepares a named statement and, when it drops, sends its Close with no wait. A backend ended before
    /// that answer ends a client that waits for one, and `Ended::idle` is false.
    async fn backend(c: &Client) -> i32 {
        let answer = c.simple_query("SELECT pg_backend_pid()").await.unwrap();
        let pid = answer.iter().find_map(|m| match m {
            tokio_postgres::SimpleQueryMessage::Row(row) => row.get(0),
            _ => None,
        });
        pid.unwrap().parse().unwrap()
    }

    fn postgres(source: tokio_postgres::Error) -> Error {
        Error::Postgres {
            at: "test".to_owned(),
            source,
        }
    }

    // Property: `Ended` tells a connection that PostgreSQL ended while no request waited from one that ended with a
    // request sent: after the first a count that failed with "closed" runs again (it never went out), after the
    // second it does not; an answer that ends the session lets it run again in both. Source of truth: the real ends of
    // two backends by `pg_terminate_backend`, one idle, one in a statement that waits on a lock of the test, seen in
    // `pg_locks`; the protocol of `tokio-postgres`, which reads an answer of no request as the end of the connection.
    #[tokio::test]
    async fn ended_tells_unsent_from_unanswered() {
        let db = TempDb::new().await;
        let pg = db.postgres();
        let end = async |pid: i32| {
            pg.execute("SELECT pg_terminate_backend($1)", &[&pid])
                .await
                .unwrap();
        };

        let (idle, ended) = postgres_client(&db.store().pg_config).await.unwrap();
        end(backend(&idle).await).await;
        assert!(ended.idle().await);
        let unsent = postgres(idle.simple_query("SELECT 1").await.unwrap_err());
        assert!(unsent.to_string().contains("closed"), "{unsent}");
        assert!(Again::Unless.after(&unsent, &ended).await);

        let (busy, ended) = postgres_client(&db.store().pg_config).await.unwrap();
        let pid = backend(&busy).await;
        pg.batch_execute("BEGIN; LOCK TABLE job IN ACCESS EXCLUSIVE MODE")
            .await
            .unwrap();
        let waits = format!("SELECT count(*) FROM pg_locks WHERE pid = {pid} AND NOT granted");
        let answer = {
            let mut read = std::pin::pin!(busy.query_one("SELECT count(*) FROM job", &[]));
            loop {
                tokio::select! {
                    r = read.as_mut() => panic!("the read ended before it waited: {r:?}"),
                    n = pg.query_one(&waits, &[]) => if n.unwrap().get::<_, i64>(0) > 0 { break },
                }
            }
            end(pid).await;
            postgres(read.await.unwrap_err())
        };
        pg.batch_execute("ROLLBACK").await.unwrap();
        assert!(Again::Unless.after(&answer, &ended).await, "{answer}");
        assert!(!ended.idle().await);
        let unanswered = postgres(busy.simple_query("SELECT 1").await.unwrap_err());
        assert!(!Again::Unless.after(&unanswered, &ended).await);
        assert!(Again::Always.after(&unanswered, &ended).await);
    }
}
