//! The serve role and `health serve` (docs/spec/config.md#access-modes, docs/spec/api.md#access): the file of `-c`, the
//! secret files, the listen address, the engines, the signals and the exit codes. The surfaces are
//! `bigbrotr_serve::router`.

use std::net::SocketAddr;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::{Duration, SystemTime};

use bigbrotr_core::doc::ProblemType;
use bigbrotr_core::service::Service;
use bigbrotr_core::shell_word;
use bigbrotr_query::status::serve_fields;
use bigbrotr_query::{Installation, Query, Shown};
use bigbrotr_serve::access::Access;
use bigbrotr_serve::http::{self, App, Trust};
use bigbrotr_serve::metrics::ServeMetrics;
use bigbrotr_serve::relay;
use bigbrotr_serve::settings::{self, Block};
use bigbrotr_serve::tokens::Token;
use bigbrotr_store::client::Places;
use bigbrotr_store::coordination::Coordination;
use bigbrotr_store::governor::{Every, TICK};
use bigbrotr_store::metrics::StoreMetrics;
use bigbrotr_store::migrations::SchemaLock;
use bigbrotr_store::migrations::secret::{Refused, Secret, read_secret};
use bigbrotr_store::ops::APPLY;
use bigbrotr_store::pg::rows::role_status;
use bigbrotr_store::{Error, Store};
use tokio::net::TcpListener;
use tokio::sync::oneshot;
use tokio::time::MissedTickBehavior;

use crate::cli::{Class, Failure, Global, Out, Role};
use crate::collect::schema;
use crate::heartbeat::{ANSWER_WAIT, Heartbeat};
use crate::host::{Signals, Stopped, starts};
use crate::login::User;
use crate::settings::fit::Fit;
use crate::settings::{self as own, NO_PROXY, Settings, Start};
use crate::{open, read};

const ROLE: &str = "serve";
const LISTEN: &str = "BIGBROTR_LISTEN";
/// The address without that variable: this computer alone.
const LOOPBACK: &str = "127.0.0.1:7070";
/// The variable of the release `compose.yaml` that names the network of its proxy service. There the listen address is
/// the one of the container, and the host publishes it on its loopback address only.
const EDGE: &str = "BIGBROTR_EDGE_SUBNET";
/// The file of `init` with the MAC key of the session cookie (docs/spec/security.md#secrets).
const COOKIE_KEY: &str = "serve_cookie_key";
/// The ClickHouse user of the requests without a token, whose password is the file `ch_reader_public`.
const PUBLIC_USER: &str = "reader_public";
/// What a login takes that has no limit: that of `reader` on a large machine (docs/spec/flow.md#reader-limits).
const UNLIMITED: usize = 16;
/// The tokens file and the shown file are looked at this often (start value): a change of the tokens is in force after
/// two or three looks, within 10 s.
const LOOK: Duration = Duration::from_secs(2);
/// At the stop, the answers in flight get this long: under the 10 s after which Compose kills the process.
const STOP_WAIT: Duration = Duration::from_secs(8);

/// The address of `addr` for a person at this computer: in a container of the release that is the port which Compose
/// publishes (`port`), because the one of the listener is known in the container alone.
fn on_host(addr: SocketAddr, port: u32) -> String {
    match addr.ip().is_unspecified() {
        true => format!("127.0.0.1:{port}"),
        false => addr.to_string(),
    }
}

/// `bigbrotr serve`: exit 0 after SIGTERM once the open answers are written, 130 after SIGINT; 2 with a file that
/// `settings` refuses, with a secret file that is missing or breaks a rule, and with a listen address that is none,
/// before any engine is reached; 1 when an engine does not answer or the address is taken. Its status row is
/// `running` from its first tick on, and `stopped` after exit 0 and 130 alone.
pub(crate) fn role(global: &Global, out: &Out) -> u8 {
    let since = starts(role_status::Role::Serve);
    let start = match own::start(&global.running(), Service::Serve, out) {
        Ok((start, _)) => start,
        Err(code) => return code,
    };
    let env = |name: &str| std::env::var(name).ok();
    let ready = || {
        let secrets = Secrets::read(env, start.settings.serve.access)?;
        let trust = Trust {
            edge: edge(env(EDGE).as_deref())?,
            proxies: start.settings.serve.trusted_proxies.clone(),
        };
        Ok((secrets, trust, listen_addr(env(LISTEN).as_deref())?))
    };
    let (secrets, trust, addr) = match ready() {
        Ok(ready) => ready,
        Err(failure) => return Failure::print(failure, out),
    };
    let ((ch, pg), runtime) = match crate::engines_and_runtime(User::Reader, out) {
        Ok(ready) => ready,
        Err(code) => return code,
    };
    crate::metrics::serving(Role::Serve, out, |handles| {
        match runtime.block_on(run(
            (&start, global.running()),
            secrets,
            trust,
            addr,
            (&ch, &pg),
            since,
            (handles.store, handles.serve),
        )) {
            Ok(Stopped::Interrupt) => 130,
            Ok(Stopped::Term) => 0,
            Err(failure) => failure.print(out),
        }
    })
}

/// What serve holds of its secret files.
struct Secrets {
    tokens_file: PathBuf,
    tokens: Vec<Token>,
    cookie_key: [u8; 32],
    /// The password of `reader_public`, in `public` mode alone: in `private` mode nothing reads as that user.
    public: Option<String>,
}

impl Secrets {
    fn read(
        env: impl Fn(&str) -> Option<String> + Copy,
        access: settings::Access,
    ) -> Result<Secrets, Failure> {
        let tokens_file = open::file(env);
        let public = match access {
            settings::Access::Public => {
                Some(password(&open::secret(env, &format!("ch_{PUBLIC_USER}")))?)
            }
            settings::Access::Private => None,
        };
        Ok(Secrets {
            tokens: open::read(&tokens_file)?,
            tokens_file,
            cookie_key: cookie_key(&open::secret(env, COOKIE_KEY))?,
            public,
        })
    }
}

/// The run on the engines at the URLs `ch` and `pg`, to its clean stop.
async fn run(
    (start, file): (&Start, PathBuf),
    secrets: Secrets,
    trust: Trust,
    addr: SocketAddr,
    (ch, pg): (&str, &str),
    since: SystemTime,
    (of_store, metrics): (StoreMetrics, ServeMetrics),
) -> Result<Stopped, Failure> {
    let config = &start.settings;
    let mut signals = Signals::new()
        .map_err(|e| Failure::internal("the signal handlers do not start".into(), e.to_string()))?;
    let begun = async {
        // How the installation is, is asked when an engine is down: PostgreSQL has the answer, so serve listens without
        // ClickHouse, and `hold` takes the lock when it is back.
        let failed = |e: Error| Failure::store(&e);
        let store = Store::connect_now(ch, pg).await.map_err(failed)?;
        let store = Arc::new(store.with_metrics(&of_store));
        let lock = unless_away(schema(&store, ROLE).await).map_err(failed)?;
        let is_there = lock.is_some();
        if !is_there {
            tracing::warn!("ClickHouse does not answer: serve opens without the record");
        }
        let reads = Store::connect_now(ch, pg).await.map_err(failed)?;
        let reads = reads.with_metrics(&of_store).ending_dropped_reads();
        let operator = readers(reads, Places::operator, pg, config, is_there).await?;
        let visitors = match &secrets.public {
            None => None,
            Some(password) => {
                let store = Store::connect_as(ch, pg, PUBLIC_USER, password).await;
                let store = store.map_err(|e| public_user(&e))?;
                if is_there {
                    unless_away(store.clickhouse_answers().await).map_err(|e| public_user(&e))?;
                }
                let store = store.with_metrics(&of_store);
                Some(readers(store, Places::visitors, pg, config, is_there).await?)
            }
        };
        let installation = installation(start, pg).await?;
        Ok::<_, Failure>((store, lock, operator, visitors, installation))
    };
    let (store, lock, (operator, operator_slots), visitors, installation) = tokio::select! {
        begun = begun => begun?,
        how = signals.next() => return Ok(how),
    };
    let names = names(&secrets.tokens);
    let in_force = Look::Tokens(secrets.tokens.clone());
    let access = Access::new(secrets.tokens, secrets.cookie_key);
    let edge = trust.edge.is_some();
    let mut limits = http::Limits {
        operator_slots,
        ..http::Limits::START
    };
    let operator = operator.sharing();
    let app = match visitors {
        None => App::private(access, operator, installation),
        Some((anonymous, slots)) => {
            limits.anonymous_slots = slots;
            App::public(access, operator, anonymous.sharing(), installation)
        }
    };
    let app = app.limited(limits);
    let origins = config.serve.allowed_origins.clone();
    let relay = relay::Settings {
        url: config.serve.url.relay(),
    };
    let split = &start.fit.split;
    let app = app
        .trusting(trust)
        .allowing(origins)
        .walking(split.graph, Duration::ZERO);
    let app = app.measured(metrics);
    let app = Arc::new(app.relaying(relay, relay::Limits::with_sessions_in(split.sessions)));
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
    say(config, &names, addr, edge);
    let fields = {
        let (app, listen) = (Arc::clone(&app), on_host(addr, config.serve.port.0));
        move || serve_fields(&listen, app.installation.about.access_mode, app.requests())
    };
    let role = role_status::Role::Serve;
    let (asked, of_run) = (Arc::clone(&store), (role, since, start.loaded.clone()));
    let heartbeat = Heartbeat::connect(pg, asked, of_run, fields, ANSWER_WAIT).await;
    let heartbeat = heartbeat.map_err(|e| Failure::store(&e))?;
    let (clean, ended) = oneshot::channel();
    let heartbeat = tokio::spawn(heartbeat.run(Every::new(), of_store.engines, ended));
    let (stop, stopped) = oneshot::channel::<()>();
    let router = bigbrotr_serve::router(Arc::clone(&app), &config.serve.doors);
    let mut served = tokio::spawn(http::serve(listener, router, async {
        let _ = stopped.await;
    }));
    let mut held = std::pin::pin!(hold(&store, lock));
    let replace = |tokens| app.access.replace(tokens);
    let mut watched = std::pin::pin!(watch(secrets.tokens_file, in_force, replace));
    let mut followed = std::pin::pin!(follow(file, |shown| app.installation.show(shown)));
    let how = loop {
        tokio::select! {
            how = signals.next() => break how,
            () = &mut watched => {}
            () = &mut followed => {}
            e = &mut held => return Err(Failure::store(&e)),
            // The listener answers until the stop, so its end here is a fault.
            ended = &mut served => {
                let why = match ended {
                    Ok(Ok(())) => "it ended by itself".to_owned(),
                    Ok(Err(e)) => e.to_string(),
                    Err(e) => e.to_string(),
                };
                return Err(Failure::internal("the listener ended".into(), why));
            }
        }
    };
    let _ = stop.send(());
    if tokio::time::timeout(STOP_WAIT, app.stop_relay())
        .await
        .is_err()
    {
        tracing::warn!("a client of the relay did not take its close: cut");
    }
    // `stopped` is the last write of a clean run. One that failed has returned above, and its row grows old.
    let _ = clean.send(());
    let answers = tokio::time::timeout(STOP_WAIT, served);
    let (answers, _) = tokio::join!(answers, tokio::time::timeout(STOP_WAIT, heartbeat));
    if answers.is_err() {
        tracing::warn!("an answer did not end in {} s: cut", STOP_WAIT.as_secs());
    }
    tracing::info!("serve stopped");
    Ok(how)
}

/// `None`: ClickHouse takes no connection now.
fn unless_away<T>(answer: Result<T, Error>) -> Result<Option<T>, Error> {
    match answer {
        Ok(answer) => Ok(Some(answer)),
        Err(Error::Unreachable(_)) => Ok(None),
        Err(e) => Err(e),
    }
}

/// The query core on `store`, in the places that `of` gives on its login, and as many slots for requests: one that finds
/// none waits in the queue of serve, never at the engine (docs/spec/api.md#public-slots). When ClickHouse is not there to
/// say what the login takes, it is the number of a login with no limit: the engine refuses what is too much, and the client
/// asks again.
async fn readers(
    store: Store,
    of: fn(usize) -> Places,
    pg: &str,
    config: &Settings,
    is_there: bool,
) -> Result<(Query, usize), Failure> {
    let most = match is_there {
        true => unless_away(store.login_most().await).map_err(|e| Failure::store(&e))?,
        false => None,
    };
    let most = most.flatten();
    let places = of(most.unwrap_or(UNLIMITED));
    let core = read::on(store.with_places(places), pg, config).await;
    Ok((core.map_err(|e| Failure::read(&e))?, places.most))
}

/// What the operator resources say of this serve, over a connection of its own to PostgreSQL.
async fn installation(start: &Start, pg: &str) -> Result<Installation, Failure> {
    let coordination = Coordination::connect(pg).await;
    Ok(Installation::new(
        coordination.map_err(|e| Failure::store(&e))?,
        shown(&start.settings, &start.fit),
        read::about(&start.settings),
        start.settings.identity.name.0.clone(),
    ))
}

/// What the pages say of the settings.
fn shown(settings: &Settings, fit: &Fit) -> Shown {
    Shown {
        limits: settings.limits(fit),
        loaded: own::show::loaded(settings, fit),
    }
}

/// Gives each later copy of the settings in `file` to `show`; it does not end. A setting that serve does not read starts
/// it not again, and the pages show it all the same. `apply` renames a file into its place, so none is read half written;
/// one with an error, or away, changes nothing.
async fn follow(file: PathBuf, show: impl Fn(Shown)) {
    let file: Arc<Path> = file.into();
    let mut last = None;
    let mut every = tokio::time::interval(LOOK);
    every.set_missed_tick_behavior(MissedTickBehavior::Delay);
    loop {
        every.tick().await;
        // The disk can stand still: a task of its own holds no answer up.
        let of = Arc::clone(&file);
        let was = last.clone();
        let look = move || {
            let text = std::fs::read(&of).ok();
            let text = text.filter(|text| was.as_ref() != Some(text))?;
            let settings = own::File::read(&of).sound().ok()?;
            let fit = settings.fit().ok()?;
            Some((text, shown(&settings, &fit)))
        };
        if let Ok(Some((text, found))) = tokio::task::spawn_blocking(look).await
            && last.replace(text).is_some()
        {
            show(found);
            tracing::info!(file = %file.display(), "the pages show the settings of the last apply");
        }
    }
}

/// The number and the names of `tokens`, for a log line: a name is no secret, and a secret is in no line.
fn names(tokens: &[Token]) -> String {
    let names: Vec<&str> = tokens.iter().map(|t| t.name.as_str()).collect();
    format!("{} ({})", names.len(), names.join(", "))
}

/// What a look at the tokens file found.
#[derive(Clone, PartialEq, Eq)]
enum Look {
    Tokens(Vec<Token>),
    /// A start would refuse the file: why, with no byte of it.
    Refused(String),
}

impl Look {
    fn at(file: &Path) -> Look {
        open::read(file).map_or_else(
            |e| Look::Refused(format!("{}: {}", e.problem.title, e.problem.detail)),
            Look::Tokens,
        )
    }
}

/// Gives each change of the tokens `file` to `replace`, from the tokens `in_force` on; it does not end. A change counts once
/// two looks in a row found the same, so a file that is half written, or away for a moment, closes no door. One that a
/// start would refuse changes nothing, and the log says it once.
async fn watch(file: PathBuf, in_force: Look, replace: impl Fn(Vec<Token>)) {
    let file: Arc<Path> = file.into();
    let (mut last, mut said) = (in_force.clone(), in_force);
    let mut every = tokio::time::interval(LOOK);
    every.set_missed_tick_behavior(MissedTickBehavior::Delay);
    loop {
        every.tick().await;
        // The disk can stand still: a task of its own holds no answer up.
        let of = Arc::clone(&file);
        let Ok(found) = tokio::task::spawn_blocking(move || Look::at(&of)).await else {
            continue;
        };
        let settled = found == last;
        last = found;
        if !settled || last == said {
            continue;
        }
        match &last {
            Look::Tokens(tokens) => {
                replace(tokens.clone());
                tracing::info!(tokens = %names(tokens), "the tokens file is read again");
            }
            Look::Refused(why) => {
                tracing::error!(%why, "the tokens file is refused: the tokens in force stay");
            }
        }
        said = last.clone();
    }
}

/// The refusal of the second engine user, whose password comes from a file and not from the URL.
fn public_user(e: &Error) -> Failure {
    let mut failure = Failure::store(e);
    if e.refuses_login() {
        failure.problem.title = format!("ClickHouse refused the login of {PUBLIC_USER}");
        failure.problem.fix = vec![APPLY.to_owned()];
    }
    failure
}

/// What serves, for whom, and what stands open. `edge`: the environment names the network of the proxy service.
fn say(config: &Settings, tokens: &str, addr: SocketAddr, edge: bool) {
    let access = config.serve.access.as_str();
    tracing::info!(%addr, access, %tokens, "listening");
    if config.public_without_proxy() {
        tracing::warn!("{NO_PROXY}");
    }
    let behind = config.serve.https || edge || !config.serve.trusted_proxies.is_empty();
    if !addr.ip().is_loopback() && !behind {
        tracing::warn!(
            "plain HTTP on a non-loopback address; https = true in [serve] gives it TLS"
        );
    }
}

/// Keeps the schema lock beside the listener. At an announcement it goes, so `migrate`
/// applies; the pages answer on, for serve writes nothing but its status row; and once the migration is over the lock is taken again. An
/// engine that goes away ends no serve: the requests say so, and the lock comes back with the engine. It ends only
/// with the error of a schema that this binary does not know.
async fn hold(store: &Store, mut lock: Option<SchemaLock>) -> Error {
    let mut every = tokio::time::interval(TICK);
    loop {
        if let Some(held) = lock {
            loop {
                tokio::select! {
                    () = held.lost() => break,
                    _ = every.tick() => if !matches!(held.announced().await, Ok(None)) {
                        break;
                    },
                }
            }
            // A lock that was lost is released already.
            let _ = held.release().await;
        }
        lock = match schema(store, ROLE).await {
            Ok(held) => Some(held),
            Err(e) if e.exit_code() == 2 => return e,
            Err(e) => {
                tracing::warn!(error = %e.cause(), "serve has no schema lock; tried again at the next tick");
                every.tick().await;
                None
            }
        };
    }
}

/// The address of `BIGBROTR_LISTEN`, or the loopback address of this computer.
fn listen_addr(text: Option<&str>) -> Result<SocketAddr, Failure> {
    let text = text.map(str::trim).filter(|t| !t.is_empty());
    text.unwrap_or(LOOPBACK).parse().map_err(|_| {
        Failure::usage(
            format!("{LISTEN} is not an address and port"),
            format!("{LISTEN} takes the form {}", LOOPBACK),
            vec![format!("unset {LISTEN}")],
        )
    })
}

/// The network of `BIGBROTR_EDGE_SUBNET`, whose peers but the gateway are trusted to name their client.
fn edge(text: Option<&str>) -> Result<Option<Block>, Failure> {
    let text = text.map(str::trim).filter(|t| !t.is_empty());
    text.map(str::parse).transpose().map_err(|_| {
        Failure::usage(
            format!("{EDGE} is not a network"),
            format!("{EDGE} takes the form 172.31.255.0/28, with no bit set after the prefix"),
            vec![format!("unset {EDGE}")],
        )
    })
}

/// The secret file `what` at `path`, under the file rules. A refusal holds no byte of it.
fn secret(what: &str, path: &Path) -> Result<Secret, Failure> {
    read_secret(path).map_err(|why| match why {
        Refused::Missing => open::unusable(what, path, why.to_string(), vec![APPLY.to_owned()]),
        _ => open::refused(what, path, &why),
    })
}

/// The cookie key: 64 hex characters on one line.
fn cookie_key(path: &Path) -> Result<[u8; 32], Failure> {
    let what = "the key of the session cookie";
    let secret = secret(what, path)?;
    let mut key = [0; 32];
    if secret
        .line()
        .is_ok_and(|line| hex::decode_to_slice(line, &mut key).is_ok())
    {
        return Ok(key);
    }
    // A new key ends the open sessions and nothing else.
    let gone = format!("rm {}", shell_word(&crate::key::shown(path)));
    let why = "it is not one line of 64 hex characters".to_owned();
    Err(open::unusable(
        what,
        path,
        why,
        vec![gone, APPLY.to_owned()],
    ))
}

/// The password of `reader_public`.
fn password(path: &Path) -> Result<String, Failure> {
    let what = "the password of reader_public";
    let secret = secret(what, path)?;
    let line = secret.line().map_err(|rule| {
        let fix = vec![
            format!("rm {}", shell_word(&crate::key::shown(path))),
            APPLY.to_owned(),
        ];
        open::unusable(what, path, rule.to_owned(), fix)
    })?;
    Ok(line.to_owned())
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used)]

    use std::cell::RefCell;
    use std::fs::{self, Permissions};
    use std::os::unix::fs::PermissionsExt as _;

    use bigbrotr_serve::tokens::Scope;

    use super::*;

    // Property: a change of the tokens file is in force within 10 s, and once. A file that is half written, or away,
    // for less than a look changes nothing, also when its half is a whole file; nor does one that a start would refuse:
    // away, open to others, with no right to read it, with a line that does not parse, or with no token. Source of
    // truth: docs/spec/api.md#access, and the files written here, on the paused clock.
    #[tokio::test(start_paused = true)]
    async fn a_change_of_the_tokens_file_comes_within_10_s() {
        const MOST: Duration = Duration::from_secs(10);
        let moment = LOOK / 2;
        let dir = std::env::temp_dir().join(format!("bb-tokens-{}", std::process::id()));
        fs::create_dir_all(&dir).unwrap();
        let path = dir.join("serve_tokens");
        let write = |text: &str, mode: u32| {
            let _ = fs::remove_file(&path);
            fs::write(&path, text).unwrap();
            fs::set_permissions(&path, Permissions::from_mode(mode)).unwrap();
        };
        let line =
            |name: &str, n: u8| bigbrotr_serve::tokens::line(name, &[n; 24], "5M", Scope::Ops);
        let (ops, lab) = (line("ops", 1), line("lab", 2));
        let both = format!("{ops}{lab}");
        write(&both, 0o600);
        let in_force = Look::at(&path);
        assert!(matches!(&in_force, Look::Tokens(t) if t.len() == 2));
        let taken = RefCell::new(Vec::new());
        let replace = |tokens: Vec<Token>| {
            let names: Vec<String> = tokens.into_iter().map(|t| t.name).collect();
            taken.borrow_mut().push(names.join(" "));
        };
        let steps = async {
            // Half of a longer file, which is a file of one token, then the whole.
            let three = format!("{ops}{lab}{}", line("new", 3));
            for (first, then) in [(&ops, &both), (&String::new(), &both), (&ops, &three)] {
                write(first, 0o600);
                tokio::time::sleep(moment).await;
                write(then, 0o600);
                tokio::time::sleep(MOST).await;
            }
            assert_eq!(*taken.borrow(), ["ops lab new"]);
            fs::remove_file(&path).unwrap();
            tokio::time::sleep(moment).await;
            write(&three, 0o600);
            tokio::time::sleep(MOST).await;
            for (text, mode) in [
                (&ops, 0o640),
                (&ops, 0o000),
                (&format!("{ops}lab\n"), 0o600),
                (&"# none\n".to_owned(), 0o600),
                (&String::new(), 0o600),
            ] {
                write(text, mode);
                tokio::time::sleep(MOST).await;
            }
            fs::remove_file(&path).unwrap();
            tokio::time::sleep(MOST).await;
            assert_eq!(taken.borrow().len(), 1, "{taken:?}");
            write(&lab, 0o600);
            tokio::time::sleep(MOST).await;
            assert_eq!(*taken.borrow(), ["ops lab new", "lab"]);
        };
        tokio::select! {
            () = watch(path.clone(), in_force, replace) => {}
            () = steps => {}
        }
        assert_eq!(taken.borrow().len(), 2);
        fs::remove_dir_all(&dir).unwrap();
    }

    // Property: in a container serve names the port that Compose publishes on this computer, not the one of its listener,
    // which nothing outside the container reaches; on an address of its own it names its listener.
    #[test]
    fn listens_where_a_person_finds_it() {
        let all: SocketAddr = "0.0.0.0:7070".parse().unwrap();
        let one: SocketAddr = "127.0.0.1:7171".parse().unwrap();
        assert_eq!(on_host(all, 8080), "127.0.0.1:8080");
        assert_eq!(on_host(one, 8080), "127.0.0.1:7171");
    }
}
