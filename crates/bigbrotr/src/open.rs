//! `bigbrotr open` (docs/spec/cli.md#short-commands): the login link of the pages, from the tokens file. It starts no
//! browser and no other process, whose arguments every user of the host could read, and it asks nothing of serve.

use std::fmt::Write as _;
use std::path::{Path, PathBuf};

use bigbrotr_core::doc::Sought;
use bigbrotr_core::shell_word;
use bigbrotr_serve::tokens::{self, OPS, Token};
use bigbrotr_store::migrations::secret::{Refused, read_secret};
use schemars::JsonSchema;
use serde::Serialize;

use crate::cli::{Failure, Out};
use crate::deploy::env;

/// The variable that names the tokens file (docs/spec/config.md#serve).
const VARIABLE: &str = "BIGBROTR_TOKENS_FILE";
/// The name of the file in the folder of the secrets.
pub(crate) const FILE: &str = "serve_tokens";
/// Where the release `compose.yaml` publishes serve on the host.
pub(crate) const PUBLISHED: &str = "127.0.0.1:7070";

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
    let doc = document(token, env::public_name());
    Ok(out.document(&doc, |_| text(&doc)))
}

fn document(token: &Token, domain: Option<String>) -> OpenDoc {
    let login = |origin: String| format!("{origin}/login?token={}", token.secret());
    OpenDoc {
        format: OpenFormat::V1,
        ok: true,
        token: token.name.clone(),
        link: login(format!("http://{PUBLISHED}")),
        tunnel: format!("ssh -L 7070:{PUBLISHED} <this host>"),
        public_link: domain.map(|domain| login(format!("https://{domain}"))),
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
    let (_, tokens) = text_of(path)?;
    if tokens.is_empty() {
        return Err(none(path));
    }
    Ok(tokens)
}

/// The text of the tokens file at `path` and its tokens. A refusal holds no byte of the file.
pub(crate) fn text_of(path: &Path) -> Result<(String, Vec<Token>), Failure> {
    let what = "the tokens file";
    let secret = read_secret(path).map_err(|why| match why {
        Refused::Missing => none(path),
        _ => refused(what, path, &why),
    })?;
    let form = |why: String| {
        let form =
            "one token a line: name, secret, rows per minute, scope (docs/spec/api.md#access)";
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
        _ => "see the file rules: docs/spec/security.md#secrets".into(),
    };
    unusable(what, path, why.to_string(), vec![fix])
}

/// The secret file `what` at `path` is of no use: `why` holds no byte of it.
pub(crate) fn unusable(what: &str, path: &Path, why: String, fix: Vec<String>) -> Failure {
    let title = format!("{what} {} cannot be used", crate::key::shown(path));
    Failure::config(title, why, fix)
}
