//! The serve role and `health serve` (docs/spec/config.md#access-modes, docs/spec/api.md#access): the file of `-c`, the
//! secret files, the listen address, the engines and the exit codes. The surfaces are `bigbrotr_serve::router`.

use std::net::SocketAddr;
use std::path::Path;
use std::sync::Arc;
use std::time::Duration;

use bigbrotr_core::doc::{ProblemType, Source};
use bigbrotr_core::shell_word;
use bigbrotr_query::Query;
use bigbrotr_serve::http::{self, App};
use bigbrotr_serve::tokens::Token;
use bigbrotr_store::coordination::Coordination;
use bigbrotr_store::governor::TICK;
use bigbrotr_store::migrations::secret::{Refused, read_secret};
use bigbrotr_store::migrations::{self, Mode, SchemaLock};
use bigbrotr_store::{Error, Store};
use tokio::net::TcpListener;
use tokio::sync::oneshot;

use crate::cli::{Class, Failure, Global, Out, Role};
use crate::collect::{Signals, Stopped, cause, schema};
use crate::config::seeds::Seeds;
use crate::config::serve::{NO_PROXY, public_without_proxy};
use crate::config::{self, Config, Service};
use crate::deploy::env;
use crate::open;

const ROLE: &str = "serve";
const LISTEN: &str = "BIGBROTR_LISTEN";
/// The variable of the release `compose.yaml` that names the network of its proxy service. There the listen address is
/// the one of the container, and the host publishes it on its loopback address only (docs/spec/deploy.md#services).
const EDGE: &str = "BIGBROTR_EDGE_SUBNET";
/// The file of `init` with the MAC key of the session cookie (docs/spec/security.md#secrets).
const COOKIE_KEY: &str = "serve_cookie_key";
/// At the stop, the answers in flight get this long: under the 10 s after which Compose kills the process.
const STOP_WAIT: Duration = Duration::from_secs(8);

/// `bigbrotr serve`: exit 0 after SIGTERM once the open answers are written, 130 after SIGINT; 2 with a file that
/// `config check` refuses, with no tokens file, no cookie key or one that breaks a file rule, and with a listen address
/// that is none, before any engine is reached; 1 when an engine does not answer or the address is taken.
pub(crate) fn role(global: &Global, out: &Out) -> u8 {
    let seeds = Seeds::load();
    let config = match config::start(&global.config, Service::Serve, seeds, out) {
        Ok(start) => start.config,
        Err(code) => return code,
    };
    let env = |name: &str| std::env::var(name).ok();
    let ready = || {
        let tokens = open::read(&open::file(env))?;
        cookie_key(&open::secret(env, COOKIE_KEY))?;
        Ok((tokens, listen_addr(env(LISTEN).as_deref())?))
    };
    let (tokens, addr) = match ready() {
        Ok(ready) => ready,
        Err(failure) => return Failure::print(failure, out),
    };
    let ((ch, pg), runtime) = match crate::engines_and_runtime(out) {
        Ok(ready) => ready,
        Err(code) => return code,
    };
    crate::metrics::serving(Role::Serve, out, |_| {
        match runtime.block_on(run(&config, &tokens, addr, (&ch, &pg))) {
            Ok(Stopped::Interrupt) => 130,
            Ok(Stopped::Term) => 0,
            Err(failure) => failure.print(out),
        }
    })
}

/// The run on the engines at the URLs `ch` and `pg`, to its clean stop.
async fn run(
    config: &Config,
    tokens: &[Token],
    addr: SocketAddr,
    (ch, pg): (&str, &str),
) -> Result<Stopped, Failure> {
    let mut signals = Signals::new()
        .map_err(|e| Failure::internal("the signal handlers do not start".into(), e.to_string()))?;
    let store = Store::connect(ch, pg)
        .await
        .map_err(|e| Failure::store(&e))?;
    let lock = tokio::select! {
        lock = schema(&store, ROLE) => lock.map_err(|e| Failure::store(&e))?,
        how = signals.next() => return Ok(how),
    };
    let app = App {
        query: core(config, (ch, pg)).await?,
    };
    let listener = TcpListener::bind(addr).await.map_err(|e| {
        Failure::new(
            Class::Runtime,
            ProblemType::Internal,
            format!("the listen address {addr} cannot be bound"),
            e.to_string(),
            vec![format!("set {LISTEN} to a free address and port")],
        )
    })?;
    let addr = listener.local_addr().unwrap_or(addr);
    say(config, tokens, addr);
    let (stop, stopped) = oneshot::channel::<()>();
    let router = bigbrotr_serve::router(Arc::new(app), &config.serve.surfaces);
    let mut served = tokio::spawn(http::serve(listener, router, async {
        let _ = stopped.await;
    }));
    let how = tokio::select! {
        how = signals.next() => how,
        e = hold(&store, lock) => return Err(Failure::store(&e)),
        // The listener answers until the stop, so its end here is a fault.
        ended = &mut served => {
            let why = match ended {
                Ok(Ok(())) => "it ended by itself".to_owned(),
                Ok(Err(e)) => e.to_string(),
                Err(e) => e.to_string(),
            };
            return Err(Failure::internal("the listener ended".into(), why));
        }
    };
    let _ = stop.send(());
    if tokio::time::timeout(STOP_WAIT, served).await.is_err() {
        tracing::warn!("an answer did not end in {} s: cut", STOP_WAIT.as_secs());
    }
    tracing::info!("serve stopped");
    Ok(how)
}

/// The query core of the installation on the engines at `ch` and `pg`.
async fn core(config: &Config, (ch, pg): (&str, &str)) -> Result<Query, Failure> {
    let connect = async {
        let store = Store::connect(ch, pg).await?;
        let coordination = Coordination::connect(pg).await?;
        Ok::<_, Error>((store, coordination))
    };
    let (store, coordination) = connect.await.map_err(|e| Failure::store(&e))?;
    // No route answers a statistic, whose cut names the installation.
    let source = Source {
        name: None,
        npub: None,
    };
    let collect = crate::relay::collect(config);
    let kinds = config.kinds.policy().clone();
    Query::new(store, coordination, collect, kinds, source)
        .await
        .map_err(|e| Failure::internal("the query core does not open".into(), e.to_string()))
}

/// What serves, for whom, and what stands open. A name of a token is no secret; its secret is in no line.
fn say(config: &Config, tokens: &[Token], addr: SocketAddr) {
    let names: Vec<&str> = tokens.iter().map(|t| t.name.as_str()).collect();
    let access = config.serve.access.as_str();
    let tokens = format!("{} ({})", names.len(), names.join(", "));
    tracing::info!(%addr, access, %tokens, "listening");
    let proxied = env::proxied();
    if public_without_proxy(&config.serve, proxied) {
        tracing::warn!("{NO_PROXY}");
    }
    let edge = std::env::var_os(EDGE).is_some_and(|v| !v.is_empty());
    let behind = proxied || edge || !config.serve.trusted_proxies.is_empty();
    if !addr.ip().is_loopback() && !behind {
        tracing::warn!("plain HTTP on a non-loopback address; turn on the proxy profile for TLS");
    }
}

/// Keeps the schema lock beside the listener (docs/spec/deploy.md#upgrade). At an announcement it goes, so `migrate`
/// applies; the pages answer on, for serve writes nothing; and once the migration is over the lock is taken again. An
/// engine that goes away ends no serve: the requests say so, and the lock comes back with the engine. It ends only
/// with the error of a schema that this binary does not know.
async fn hold(store: &Store, mut lock: SchemaLock) -> Error {
    loop {
        let mut every = tokio::time::interval(TICK);
        loop {
            tokio::select! {
                () = lock.lost() => break,
                _ = every.tick() => if !matches!(lock.announced().await, Ok(None)) {
                    break;
                },
            }
        }
        // A lock that was lost is released already.
        let _ = lock.release().await;
        lock = loop {
            match schema(store, ROLE).await {
                Ok(lock) => break lock,
                Err(e) if crate::store_exit(&e) == 2 => return e,
                Err(e) => {
                    tracing::warn!(error = %cause(&e), "serve has no schema lock; tried again at the next tick")
                }
            }
            every.tick().await;
        };
    }
}

/// The address of `BIGBROTR_LISTEN`, or the loopback address of this computer.
fn listen_addr(text: Option<&str>) -> Result<SocketAddr, Failure> {
    let text = text.map(str::trim).filter(|t| !t.is_empty());
    text.unwrap_or(open::PUBLISHED).parse().map_err(|_| {
        Failure::usage(
            format!("{LISTEN} is not an address and port"),
            format!("{LISTEN} takes the form {}", open::PUBLISHED),
            vec![format!("unset {LISTEN}")],
        )
    })
}

/// Refuses a cookie key that is missing, breaks a file rule or is not 64 hex characters on one line. The refusal holds
/// no byte of the file.
fn cookie_key(path: &Path) -> Result<(), Failure> {
    let what = "the key of the session cookie";
    let again = "bigbrotr init --secrets".to_owned();
    let secret = read_secret(path).map_err(|why| match why {
        Refused::Missing => open::unusable(what, path, why.to_string(), vec![again.clone()]),
        _ => open::refused(what, path, &why),
    })?;
    let bytes = secret.bytes();
    let line = bytes.strip_suffix(b"\n").unwrap_or(bytes);
    if line.len() == 64 && line.iter().all(u8::is_ascii_hexdigit) {
        return Ok(());
    }
    // A new key ends the open sessions and nothing else.
    let gone = format!("rm {}", shell_word(&crate::key::shown(path)));
    let why = "it is not one line of 64 hex characters".to_owned();
    Err(open::unusable(what, path, why, vec![gone, again]))
}

/// The check of `/readyz` and `bigbrotr health serve`: both engines answer and hold the schema of this binary. `Err` is
/// the line that says why serve is not ready.
pub(crate) async fn readiness(ch: &str, pg: &str) -> Result<(), String> {
    let pending = async {
        let store = Store::connect(ch, pg).await?;
        migrations::migrate(&store, Mode::Check).await
    };
    match pending.await {
        Ok(pending) if pending.is_empty() => Ok(()),
        Ok(_) => Err("serve is not ready: the schema is older than this binary".into()),
        Err(e) => Err(format!(
            "serve is not ready: {}: {}",
            crate::store_problem(&e).title,
            cause(&e)
        )),
    }
}
