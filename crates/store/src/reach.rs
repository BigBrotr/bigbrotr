//! The first contact with an engine (docs/spec/cli.md#errors): how often it is tried, and what a person reads when no try
//! got through. PostgreSQL is asked when a store opens, and ClickHouse by the first statement of the store: how an
//! installation is can be told without it.

use std::error::Error as StdError;
use std::fmt;
use std::io::{self, ErrorKind};
use std::sync::OnceLock;
use std::time::{Duration, Instant};

use tokio::sync::Mutex;
use tokio_postgres::config::Host;

use crate::problem::{clickhouse_answered, postgres_answered};
use crate::{Engine, Error};

/// The waits between the tries of a command: 3 tries in 6 s carry the restart of an engine that is up again at once,
/// and a person at a terminal still gets the answer while looking at it.
const WAITS: [Duration; 2] = [Duration::from_secs(2), Duration::from_secs(4)];
/// The tries themselves may take this long together: the name of a container that does not run takes the resolver 5 s,
/// and another try is no news then.
const TRYING: Duration = Duration::from_secs(4);
/// The whole contact of a command that says how the installation is: a dead engine is its answer.
pub(crate) const NOW: Duration = Duration::from_secs(3);
/// Its waits: an engine that is up again at once is no dead one.
const NOW_WAITS: [Duration; 2] = [Duration::from_secs(1), Duration::from_secs(1)];

/// The longest wait for the first answer of an engine, and for each new PostgreSQL connection whose URL sets no
/// `connect_timeout`. A started engine answers in milliseconds; one that takes the connection and says nothing would
/// hold the caller for good.
pub(crate) const ANSWER: Duration = Duration::from_secs(30);

/// An engine that took no connection in any try.
#[derive(Clone, Debug)]
pub struct Unreachable {
    pub engine: Engine,
    pub address: String,
    pub cause: String,
    pub tries: u32,
    pub after_s: u64,
}

impl fmt::Display for Unreachable {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}: {}", self.address, self.cause)
    }
}

impl StdError for Unreachable {}

/// How long somebody waits for an engine that takes no connection.
#[derive(Clone, Copy, Debug)]
pub(crate) enum Patience {
    /// A person waits for the answer of a command, and a role starts.
    Command,
    /// `NOW`.
    Now,
    /// A check that says how an engine is now, or a caller with a loop of its own.
    Once,
}

impl Patience {
    fn tries(self) -> Tries {
        Tries::with(match self {
            Patience::Command => &WAITS,
            Patience::Now => &NOW_WAITS,
            Patience::Once => &[],
        })
    }

    /// What `try_it` gives, tried again while `engine` at `address` takes no connection.
    async fn first<T, F: Future<Output = Result<T, Error>>>(
        self,
        engine: Engine,
        address: impl Fn() -> String,
        mut try_it: impl FnMut() -> F,
    ) -> Result<T, Error> {
        let mut tries = self.tries();
        let contact = async {
            loop {
                match try_it().await {
                    Ok(made) => return Ok(made),
                    Err(e) => tokio::time::sleep(tries.next(engine, &address, e)?).await,
                }
            }
        };
        if !matches!(self, Patience::Now) {
            return contact.await;
        }
        let silent = |_| {
            Err(Error::Unreachable(Box::new(Unreachable {
                engine,
                address: address(),
                cause: TIMED_OUT.to_owned(),
                tries: 1,
                after_s: NOW.as_secs(),
            })))
        };
        tokio::time::timeout(NOW, contact)
            .await
            .unwrap_or_else(silent)
    }
}

/// The first contact of a store with ClickHouse: who sends the first statement makes it, and who comes meanwhile gets what
/// it gives: a hundred statements wait for a dead engine as long as one. The next statement after one that failed tries
/// again.
#[derive(Debug)]
pub(crate) struct First {
    address: String,
    patience: Patience,
    made: OnceLock<()>,
    failed: Mutex<Option<(Instant, Unreachable)>>,
}

impl First {
    pub(crate) fn new(address: String, patience: Patience) -> First {
        First {
            address,
            patience,
            made: OnceLock::new(),
            failed: Mutex::default(),
        }
    }

    /// An engine that took no connection is the `Unreachable` in a `Network`, which `Error::of_clickhouse` takes out.
    pub(crate) async fn with(
        &self,
        ch: &clickhouse::Client,
    ) -> Result<(), clickhouse::error::Error> {
        if self.made.get().is_some() {
            return Ok(());
        }
        let asked = Instant::now();
        let mut failed = self.failed.lock().await;
        if self.made.get().is_some() {
            return Ok(());
        }
        let unreachable = |why| Err(clickhouse::error::Error::Network(Box::new(why)));
        if let Some((_, why)) = failed.as_ref().filter(|(at, _)| *at > asked) {
            return unreachable(why.clone());
        }
        // The client connects at the first request: this one fails at once on a wrong address, user or database.
        let asks = || async {
            let answer = tokio::time::timeout(ANSWER, crate::answers(ch)).await;
            let silent = |_| crate::ch_error("connect")(clickhouse::error::Error::TimedOut);
            answer.map_err(silent).flatten()
        };
        let address = || self.address.clone();
        let contact = self.patience.first(Engine::ClickHouse, address, asks);
        match contact.await {
            Ok(()) => {
                let _ = self.made.set(());
                Ok(())
            }
            Err(Error::Unreachable(why)) => {
                *failed = Some((Instant::now(), (*why).clone()));
                unreachable(*why)
            }
            Err(Error::ClickHouse { source, .. }) => Err(source),
            Err(e) => Err(clickhouse::error::Error::Other(Box::new(e))),
        }
    }
}

/// The tries of one connect. It only decides, so a test needs no clock: the caller sleeps what `next` gives.
pub(crate) struct Tries {
    waits: std::slice::Iter<'static, Duration>,
    made: u32,
    waited: Duration,
    began: Instant,
}

impl Tries {
    fn with(waits: &'static [Duration]) -> Tries {
        Tries {
            waits: waits.iter(),
            made: 0,
            waited: Duration::ZERO,
            began: Instant::now(),
        }
    }

    /// After a try on `engine` at `address` that ended with `e`: the wait before the next one, or the error of the
    /// connect. An engine that answered with a refusal gets no second try, and neither does one that was silent until
    /// the limit: in that time the host sent the connection request again by itself.
    pub(crate) fn next(
        &mut self,
        engine: Engine,
        address: impl FnOnce() -> String,
        e: Error,
    ) -> Result<Duration, Error> {
        let Some(cause) = no_connection(&e) else {
            return Err(e);
        };
        self.made += 1;
        let trying = self.began.elapsed().saturating_sub(self.waited);
        if cause != TIMED_OUT
            && trying < TRYING
            && let Some(wait) = self.waits.next()
        {
            self.waited += *wait;
            return Ok(*wait);
        }
        Err(Error::Unreachable(Box::new(Unreachable {
            engine,
            address: address(),
            cause,
            tries: self.made,
            after_s: self.waited.max(self.began.elapsed()).as_secs(),
        })))
    }
}

const TIMED_OUT: &str = "timed out";

/// Why `e` is a connection that did not come about; `None` for an answer of an engine.
fn no_connection(e: &Error) -> Option<String> {
    match e {
        Error::ClickHouse { source, .. } => {
            (!clickhouse_answered(&source.to_string())).then(|| in_words(source))
        }
        Error::Postgres { .. } if postgres_answered(e) => None,
        Error::Postgres { source, .. } => Some(in_words(source)),
        Error::Timeout { .. } => Some(TIMED_OUT.to_owned()),
        _ => None,
    }
}

/// The cause under an error of an engine client in the words of a person. The texts of the clients name their own
/// layers ("client error (Connect)"), and an answer that something between gave can hold anything.
pub(crate) fn in_words(e: &(dyn StdError + 'static)) -> String {
    if let Some(answer) = e.downcast_ref::<clickhouse::error::Error>() {
        match answer {
            clickhouse::error::Error::TimedOut => return TIMED_OUT.to_owned(),
            clickhouse::error::Error::BadResponse(_) => {
                return "the answer is not from ClickHouse".to_owned();
            }
            _ => {}
        }
    }
    // PostgreSQL that starts or stops says so.
    if let Some(db) = e
        .downcast_ref::<tokio_postgres::Error>()
        .and_then(tokio_postgres::Error::as_db_error)
    {
        return db.message().to_owned();
    }
    let mut deepest = e;
    loop {
        if let Some(io) = deepest.downcast_ref::<io::Error>()
            && let Some(words) = of_kind(io)
        {
            return words.to_owned();
        }
        match deepest.source() {
            Some(under) => deepest = under,
            None => return deepest.to_string(),
        }
    }
}

fn of_kind(e: &io::Error) -> Option<&'static str> {
    match e.kind() {
        ErrorKind::ConnectionRefused => Some("connection refused"),
        ErrorKind::TimedOut => Some(TIMED_OUT),
        ErrorKind::HostUnreachable | ErrorKind::NetworkUnreachable => Some("no route to the host"),
        ErrorKind::ConnectionReset
        | ErrorKind::ConnectionAborted
        | ErrorKind::BrokenPipe
        | ErrorKind::UnexpectedEof => Some("the connection was closed"),
        // The resolver of the C library has no kind of its own for a name that it does not find.
        _ if e.to_string().contains("failed to lookup address") => Some("name not found"),
        _ => None,
    }
}

/// One PostgreSQL connection.
pub(crate) async fn postgres(
    config: &tokio_postgres::Config,
    patience: Patience,
) -> Result<(tokio_postgres::Client, crate::pg::Ended), Error> {
    let address = || postgres_address(config);
    let opens = || crate::postgres_client(config);
    patience.first(Engine::Postgres, address, opens).await
}

/// `host:port` of each host of a libpq URL, or the folder of its socket.
pub(crate) fn postgres_address(config: &tokio_postgres::Config) -> String {
    let ports = config.get_ports();
    let port = |i: usize| ports.get(i).or_else(|| ports.first()).unwrap_or(&5432);
    let named: Vec<String> = config
        .get_hosts()
        .iter()
        .enumerate()
        .map(|(i, host)| match host {
            Host::Tcp(name) if name.contains(':') => format!("[{name}]:{}", port(i)),
            Host::Tcp(name) => format!("{name}:{}", port(i)),
            Host::Unix(folder) => folder.display().to_string(),
        })
        .collect();
    if !named.is_empty() {
        return named.join(", ");
    }
    let addresses = config.get_hostaddrs().iter().enumerate();
    let addresses: Vec<String> = addresses
        .map(|(i, ip)| std::net::SocketAddr::new(*ip, *port(i)).to_string())
        .collect();
    addresses.join(", ")
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;
    use std::sync::atomic::{AtomicUsize, Ordering};

    use super::*;

    fn closed(kind: ErrorKind) -> Error {
        let under = Box::new(io::Error::from(kind));
        Error::ClickHouse {
            at: "connect".into(),
            source: clickhouse::error::Error::Network(under),
        }
    }

    // Property: the statements that come while the first contact is tried share what it gives, and the next one tries again.
    // Source of truth: the connections that a port counts, which closes each.
    #[tokio::test]
    async fn statements_share_the_first_contact() {
        let port = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let url = format!("http://{}", port.local_addr().unwrap());
        let seen = Arc::new(AtomicUsize::new(0));
        let counts = Arc::clone(&seen);
        tokio::spawn(async move {
            while port.accept().await.is_ok() {
                counts.fetch_add(1, Ordering::SeqCst);
            }
        });
        let ch = clickhouse::Client::default().with_url(&url);
        let first = First::new(url, Patience::Once);
        for tries in 1..=2 {
            let (a, b, c) = tokio::join!(first.with(&ch), first.with(&ch), first.with(&ch));
            for answer in [a, b, c] {
                let e = Error::of_clickhouse("connect".to_owned(), answer.unwrap_err());
                assert!(matches!(e, Error::Unreachable(_)), "{e}");
            }
            assert_eq!(seen.load(Ordering::SeqCst), tries);
        }
    }

    // Property: a command waits 2 s, then 4 s, and the third refused connection is the end, with the address, the cause
    // and "3 tries in 6 s"; a check has one try; a connection that was silent until its limit has no second one; the
    // answer of the engine is the error itself, at the first try. Source of truth: docs/spec/cli.md#errors ("3 tries in
    // 6 s"). No clock: `next` only says how long to wait.
    #[test]
    fn three_tries_in_six_seconds() {
        let at = || "http://clickhouse:8123".to_owned();
        let mut tries = Patience::Command.tries();
        let mut next = |e| tries.next(Engine::ClickHouse, at, e);
        for wait in [2, 4] {
            let given = next(closed(ErrorKind::ConnectionRefused)).unwrap();
            assert_eq!(given, Duration::from_secs(wait));
        }
        let end = |e: Result<Duration, Error>| match e {
            Err(Error::Unreachable(u)) => (u.address, u.cause, u.tries, u.after_s),
            other => panic!("{other:?}"),
        };
        let refused = "connection refused".to_owned();
        assert_eq!(
            end(next(closed(ErrorKind::ConnectionRefused))),
            (at(), refused.clone(), 3, 6)
        );
        let mut one = Patience::Once.tries();
        assert_eq!(
            end(one.next(Engine::ClickHouse, at, closed(ErrorKind::ConnectionRefused))),
            (at(), refused, 1, 0)
        );
        let mut silent = Patience::Command.tries();
        let e = Error::Timeout {
            at: "connect".into(),
            after_s: 30,
        };
        let (_, cause, made, _) = end(silent.next(Engine::Postgres, at, e));
        assert_eq!((cause.as_str(), made), ("timed out", 1));

        let answer = Error::ClickHouse {
            at: "connect".into(),
            source: clickhouse::error::Error::BadResponse(
                "Code: 81. DB::Exception: Database x does not exist. (UNKNOWN_DATABASE)".into(),
            ),
        };
        let given = Patience::Command
            .tries()
            .next(Engine::ClickHouse, at, answer);
        assert!(matches!(given, Err(Error::ClickHouse { .. })), "{given:?}");
    }

    // Property: the address of a libpq URL is each host with its port, or the folder of the socket, and never the user
    // or the password. Source of truth: the URL forms of the libpq manual (34.1.1.2), read by hand.
    #[test]
    fn postgres_address_case_table() {
        for (url, want) in [
            ("postgres://u:s3cret@postgres/bb", "postgres:5432"),
            ("postgres://u:s3cret@postgres:15432/bb", "postgres:15432"),
            ("postgres://u:s3cret@[::1]:5433/bb", "[::1]:5433"),
            ("postgres://u:s3cret@a:1,b:2/bb", "a:1, b:2"),
            (
                "host=/run/postgresql user=u password=s3cret",
                "/run/postgresql",
            ),
            (
                "hostaddr=10.0.0.7 port=5433 user=u password=s3cret",
                "10.0.0.7:5433",
            ),
        ] {
            let config = crate::postgres_config(url).unwrap();
            assert_eq!(postgres_address(&config), want);
        }
    }
}
