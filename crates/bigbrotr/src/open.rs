//! `bigbrotr open` (docs/spec/cli.md#short-commands): the login link of the pages, from the tokens file, once serve
//! answers. It starts no browser and no other process, whose arguments every user of the host could read.

use std::fmt::Write as _;
use std::net::SocketAddr;
use std::path::{Path, PathBuf};
use std::time::Duration;

use bigbrotr_core::doc::{ProblemType, Sought};
use bigbrotr_core::service::Service;
use bigbrotr_core::shell_word;
use bigbrotr_jobs::io::in_cli_service;
use bigbrotr_serve::tokens::{self, OPS, Token};
use bigbrotr_store::coordination::Coordination;
use bigbrotr_store::migrations::secret::{Refused, Secret, read_secret};
use bigbrotr_store::pg::rows::role_status::{Role, RoleStatus, State};
use http_body_util::{BodyExt, Full, Limited};
use hyper::Request;
use hyper::header::USER_AGENT;
use schemars::JsonSchema;
use serde::Serialize;

use crate::cli::{Failure, Out};
use crate::deploy::env;
use crate::deploy::owner::Owner;
use crate::https;

/// The variable that names the tokens file (docs/spec/config.md#serve).
const VARIABLE: &str = "BIGBROTR_TOKENS_FILE";
/// The name of the file in the folder of the secrets.
pub(crate) const FILE: &str = "serve_tokens";
/// serve on the network of Compose, where the `cli` service finds it: 127.0.0.1 is the container itself there.
const IN_COMPOSE: &str = "serve:7070";
/// The longest wait for its answer: `init` gives this command right after the start of serve.
const WITHIN: Duration = Duration::from_secs(5);
/// The wait after a connection that serve did not take.
const AGAIN: Duration = Duration::from_millis(500);
/// What gives serve the port of `.env`.
const APPLY: &str = "docker compose up -d";
/// Its answer has the routes of the API, some KiB.
const ANSWER_MAX: usize = 1024 * 1024;

/// `bigbrotr.open/1`: the login link of one token. It holds the secret of the token.
#[derive(Debug, Serialize, JsonSchema)]
pub(crate) struct OpenDoc {
    format: OpenFormat,
    ok: bool,
    /// The name of the token.
    token: String,
    /// The link for a browser on the host of the installation, or behind `tunnel`.
    link: String,
    /// The command for another machine, with the name of the host to fill in; it runs before the link opens there.
    tunnel: String,
    /// The link on the public name; `null` with the profile `proxy` off.
    public_link: Option<String>,
    /// The port that `.env` names and that serve gets at the next `docker compose up -d`; `null` when the link has it.
    next_port: Option<String>,
}

#[derive(Debug, Serialize, JsonSchema)]
enum OpenFormat {
    #[serde(rename = "bigbrotr.open/1")]
    V1,
}

pub(crate) fn command(name: Option<&str>, out: &Out) -> Result<u8, Failure> {
    let tokens = read(&file(|name| std::env::var(name).ok()))?;
    let name = name.unwrap_or(OPS);
    let Some(token) = tokens.iter().find(|t| t.name == name) else {
        let names: Vec<&str> = tokens.iter().map(|t| t.name.as_str()).collect();
        let first = names.first().map_or("", |n| n);
        return Err(Failure::not_found(
            Sought::Token,
            "the tokens file has no token of that name".into(),
            format!("its names: {}", names.join(", ")),
            vec![format!("bigbrotr open --token {}", shell_word(first))],
        ));
    };
    let runtime = match crate::runtime(out) {
        Ok(runtime) => runtime,
        Err(code) => return Ok(code),
    };
    let port = runtime.block_on(port());
    let address = if in_cli_service() {
        IN_COMPOSE.to_owned()
    } else {
        format!("127.0.0.1:{}", port.now)
    };
    runtime.block_on(answers(&address))?;
    let doc = document(token, port, env::public_name());
    Ok(out.document(&doc, |_| text(&doc)))
}

/// The port of this host where serve answers.
pub(crate) struct Port {
    /// The one of the serve that runs, by its status row; without one that of `.env`.
    pub(crate) now: String,
    /// The one of `.env` when that is another: no container has it yet.
    pub(crate) next: Option<String>,
}

pub(crate) async fn port() -> Port {
    let of_env = env::http_port();
    let of_serve = async {
        let c = Coordination::connect_now(&crate::postgres_url().ok()?)
            .await
            .ok()?;
        let rows = c.role_statuses().await.ok()?;
        applied(&rows)
    };
    Port::of(of_serve.await, of_env)
}

/// The port of the host in the row of a serve that runs: one in a container of the release writes it. With port 0
/// Docker chose one that serve does not know.
fn applied(rows: &[RoleStatus]) -> Option<String> {
    let serve = rows
        .iter()
        .find(|r| r.role == Role::Serve && r.state != State::Stopped)?;
    let listen = serve.fields.get("listen")?.as_str()?;
    let address: SocketAddr = listen.parse().ok()?;
    let known = address.ip().is_loopback() && address.port() != 0;
    known.then(|| address.port().to_string())
}

impl Port {
    fn of(of_serve: Option<String>, of_env: String) -> Port {
        match of_serve {
            Some(now) if now != of_env => Port {
                now,
                next: Some(of_env),
            },
            _ => Port {
                now: of_env,
                next: None,
            },
        }
    }
}

/// Whether the serve of an installation is behind `address`: a link that leads nowhere, or to another program, which would
/// get the token, is not given. The request has no token for the same reason, so in `private` mode the answer is a problem
/// document.
async fn answers(address: &str) -> Result<(), Failure> {
    let no_serve = |title: String, detail: &str, fix: Vec<String>| {
        Failure::unavailable(ProblemType::ServeUnavailable, title, detail.to_owned(), fix)
    };
    let client = https::client()
        .map_err(|why| Failure::internal("the HTTP client does not start".into(), why))?;
    let request = Request::get(format!("http://{address}/v1"))
        .header(USER_AGENT, bigbrotr_net::USER_AGENT)
        .body(Full::default())
        .map_err(|e| Failure::internal("the request is not valid".into(), e.to_string()))?;
    let asked = async {
        let body = loop {
            match client.request(request.clone()).await {
                Ok(answer) => {
                    let body = Limited::new(answer.into_body(), ANSWER_MAX);
                    break body.collect().await.ok();
                }
                Err(e) if is_no_http(&e) => break None,
                // Docker takes a connection to the port of a container that does not listen yet, and closes it.
                Err(_) => tokio::time::sleep(AGAIN).await,
            }
        };
        body.map(|body| body.to_bytes()).unwrap_or_default()
    };
    let Ok(body) = tokio::time::timeout(WITHIN, asked).await else {
        return Err(no_serve(
            "serve does not run".into(),
            &format!(
                "nothing answers at {address}, so a login link would lead nowhere; a serve that starts answers after \
                 some seconds"
            ),
            vec![Service::Serve.start(), Service::Serve.log()],
        ));
    };
    let doc: serde_json::Value = serde_json::from_slice(&body).unwrap_or_default();
    let format = doc["format"].as_str().unwrap_or_default();
    if format.starts_with("bigbrotr.") {
        return Ok(());
    }
    Err(no_serve(
        format!("another program answers at {address}"),
        "it is not serve, and a login link would give it your token",
        vec![
            "set BIGBROTR_HTTP_PORT in .env to a port that is free".into(),
            "bigbrotr config env".into(),
            APPLY.into(),
        ],
    ))
}

/// The other side sent bytes that are no HTTP answer.
fn is_no_http(e: &hyper_util::client::legacy::Error) -> bool {
    let of_hyper = std::error::Error::source(e).and_then(|e| e.downcast_ref::<hyper::Error>());
    of_hyper.is_some_and(hyper::Error::is_parse)
}

fn document(token: &Token, port: Port, domain: Option<String>) -> OpenDoc {
    let Port { now: port, next } = port;
    let login = |origin: String| format!("{origin}/login?token={}", token.secret());
    OpenDoc {
        format: OpenFormat::V1,
        ok: true,
        token: token.name.clone(),
        link: login(format!("http://127.0.0.1:{port}")),
        tunnel: format!("ssh -L {port}:127.0.0.1:{port} <this host>"),
        public_link: domain.map(|domain| login(format!("https://{domain}"))),
        next_port: next,
    }
}

fn text(doc: &OpenDoc) -> String {
    let mut s = format!(
        "on this machine:  {}\nfrom another machine, first:  {}\n",
        doc.link, doc.tunnel
    );
    if let Some(link) = &doc.public_link {
        let _ = writeln!(s, "on its public name:  {link}");
    }
    if let Some(port) = &doc.next_port {
        let _ = writeln!(
            s,
            "the port {} of .env is not applied yet:  {APPLY}",
            crate::render::inert(port)
        );
    }
    s
}

/// The tokens file: the one of its variable, else the file of `init` in the folder of the secrets.
pub(crate) fn file(env: impl Fn(&str) -> Option<String>) -> PathBuf {
    let set = env(VARIABLE).filter(|value| !value.trim().is_empty());
    set.map_or_else(|| secret(env, FILE), PathBuf::from)
}

/// The file `name` of the folder of the secrets.
pub(crate) fn secret(env: impl Fn(&str) -> Option<String>, name: &str) -> PathBuf {
    let folder = env("BIGBROTR_SECRETS_DIR").filter(|value| !value.trim().is_empty());
    Path::new(folder.as_deref().unwrap_or("/run/secrets")).join(name)
}

/// The tokens of the file at `path`, at least one. A refusal holds no byte of the file.
pub(crate) fn read(path: &Path) -> Result<Vec<Token>, Failure> {
    some(path, text_of(path)?.1)
}

/// `read` for a command that root runs for the `owner` of an installation.
pub(crate) fn read_of(path: &Path, owner: Owner) -> Result<Vec<Token>, Failure> {
    some(path, parsed(path, owner.read(path))?.1)
}

fn some(path: &Path, tokens: Vec<Token>) -> Result<Vec<Token>, Failure> {
    if tokens.is_empty() {
        return Err(none(path));
    }
    Ok(tokens)
}

/// The text of the tokens file at `path` and its tokens. A refusal holds no byte of the file.
pub(crate) fn text_of(path: &Path) -> Result<(String, Vec<Token>), Failure> {
    parsed(path, read_secret(path))
}

fn parsed(path: &Path, secret: Result<Secret, Refused>) -> Result<(String, Vec<Token>), Failure> {
    let what = "the tokens file";
    let secret = secret.map_err(|why| match why {
        Refused::Missing => none(path),
        _ => refused(what, path, &why),
    })?;
    let form = |why: String| {
        let form = "one token a line: name, secret, rows per minute, scope";
        unusable(what, path, why, vec![form.to_owned()])
    };
    let text = std::str::from_utf8(secret.bytes()).map_err(|_| form("not UTF-8 text".into()))?;
    let tokens =
        tokens::parse(text).map_err(|bad| form(format!("line {}: {}", bad.line, bad.why)))?;
    Ok((text.to_owned(), tokens))
}

fn none(path: &Path) -> Failure {
    let shown = crate::key::shown(path);
    Failure::config(
        format!("serve needs a tokens file with at least one token: {shown} is missing or empty"),
        "bigbrotr init writes it, and bigbrotr init --secrets writes a missing one; to add a token by hand:".into(),
        vec![format!(
            "printf 'ops bbt_%s unlimited ops\\n' \"$(openssl rand -hex 24)\" >> {}",
            shell_word(&shown)
        )],
    )
}

/// The secret file `what` at `path` breaks a file rule (docs/spec/security.md#secrets).
pub(crate) fn refused(what: &str, path: &Path, why: &Refused) -> Failure {
    let fix = match why {
        Refused::Mode(_) => format!("chmod 600 {}", shell_word(&crate::key::shown(path))),
        _ => "write it again as a file of at most 4 KiB that only you can read".into(),
    };
    unusable(what, path, why.to_string(), vec![fix])
}

/// The secret file `what` at `path` is of no use: `why` holds no byte of it.
pub(crate) fn unusable(what: &str, path: &Path, why: String, fix: Vec<String>) -> Failure {
    let title = format!("{what} {} cannot be used", crate::key::shown(path));
    Failure::config(title, why, fix)
}

#[cfg(test)]
mod tests {
    use std::time::UNIX_EPOCH;

    use serde_json::json;

    use super::*;

    // Property: the link has the port of the serve that runs; the one of `.env` that no container has yet comes beside
    // it, with nothing to say when they are the same. A serve that stopped, that never ran, whose address is none of
    // this computer, or whose port Docker chose gives no port, so the link has that of `.env`. Source of truth: the
    // ports typed here.
    #[test]
    fn the_link_has_the_port_that_answers() {
        let row = |state: State, fields: serde_json::Value| RoleStatus {
            role: Role::Serve,
            at: UNIX_EPOCH,
            state,
            since: UNIX_EPOCH,
            fields: fields.as_object().unwrap().clone(),
        };
        let on = |listen: &str| json!({ "listen": listen });
        let old = Some("7070");
        for (rows, port) in [
            (vec![row(State::Running, on("127.0.0.1:7070"))], old),
            (vec![row(State::Stopped, on("127.0.0.1:7070"))], None),
            (vec![row(State::Running, on("0.0.0.0:7070"))], None),
            (vec![row(State::Running, on("127.0.0.1:0"))], None),
            (vec![row(State::Running, json!({}))], None),
            (Vec::new(), None),
        ] {
            assert_eq!(applied(&rows).as_deref(), port, "{rows:?}");
        }
        for (serve, now, next) in [
            (old, "7070", Some("8080")),
            (Some("8080"), "8080", None),
            (None, "8080", None),
        ] {
            let port = Port::of(serve.map(str::to_owned), "8080".to_owned());
            assert_eq!((port.now.as_str(), port.next.as_deref()), (now, next));
        }
    }
}
