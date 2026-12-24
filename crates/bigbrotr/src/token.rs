//! `bigbrotr token new|list|remove` (docs/spec/cli.md#short-commands): the tokens of serve, on the tokens file. The file
//! is written in place: Compose mounts the one file, and after a rename serve would read the old one.

use std::fmt::Write as _;
use std::fs::{File, OpenOptions};
use std::io::{Seek, SeekFrom, Write as _};
use std::path::Path;

use bigbrotr_core::doc::Sought;
use bigbrotr_core::shell_word;
use bigbrotr_serve::tokens::{self, Scope, Token};
use bigbrotr_store::migrations::secret::MOST_BYTES;
use schemars::JsonSchema;
use serde::Serialize;

use crate::cli::{Action, Confirm, Failure, Out, Style, TokenCmd};
use crate::deploy::env;
use crate::open;
use crate::render::form::{Columns, DOT, table};

/// serve reads the file again on this signal (docs/spec/api.md#access).
const THEN: &str = "docker compose kill -s HUP serve";
/// The most characters of a new name (docs/spec/cli.md#short-commands).
const NAME_MAX: usize = 32;

/// `bigbrotr.token.new/1`: the token that was made. It holds its secret, which no other command prints but the login
/// link of `open`.
#[derive(Debug, Serialize, JsonSchema)]
pub(crate) struct NewDoc {
    format: NewFormat,
    ok: bool,
    /// The name of the token.
    name: String,
    /// The token itself. It is shown once.
    secret: String,
    /// `read` or `ops`.
    scope: String,
    /// The rows that its requests may read in a minute; `null`: no limit.
    rows_per_minute: Option<u64>,
    /// The header of a script: `Authorization: Bearer <secret>`.
    header: String,
    /// The link that logs a browser in on the host of the installation.
    link: String,
    /// The link on the public name; `null` with the profile `proxy` off.
    public_link: Option<String>,
    /// The command from which on serve knows the token.
    then: String,
}

#[derive(Debug, Serialize, JsonSchema)]
enum NewFormat {
    #[serde(rename = "bigbrotr.token.new/1")]
    V1,
}

/// `bigbrotr.tokens/1`: the tokens of the file, of `token remove` those that stay. Never a secret.
#[derive(Debug, Serialize, JsonSchema)]
pub(crate) struct ListDoc {
    format: ListFormat,
    ok: bool,
    items: Vec<TokenItem>,
    /// Always `null`: the file is one page.
    next: Option<String>,
}

#[derive(Debug, Serialize, JsonSchema)]
enum ListFormat {
    #[serde(rename = "bigbrotr.tokens/1")]
    V1,
}

#[derive(Debug, Serialize, JsonSchema)]
struct TokenItem {
    /// The name of the token.
    name: String,
    /// The rows that its requests may read in a minute; `null`: no limit.
    rows_per_minute: Option<u64>,
    /// `read` or `ops`.
    scope: String,
}

pub(crate) fn command(cmd: &TokenCmd, out: &Out) -> Result<u8, Failure> {
    let path = open::file(|name| std::env::var(name).ok());
    match cmd {
        TokenCmd::New {
            name,
            ops,
            rows_per_minute,
        } => {
            let scope = if *ops { Scope::Ops } else { Scope::Read };
            let port = match crate::runtime(out) {
                Ok(runtime) => runtime.block_on(open::port()).now,
                Err(code) => return Ok(code),
            };
            let doc = new(&path, name, scope, rows_per_minute, &port)?;
            Ok(out.document(&doc, |style| new_text(&doc, style)))
        }
        TokenCmd::List => {
            let doc = list(&open::read(&path)?);
            Ok(out.document(&doc, |style| list_text(&doc, style)))
        }
        TokenCmd::Remove { name, confirm } => {
            // Everything that a retry cannot change is said before the question.
            removable(&open::read(&path)?, name)?;
            let action = Action {
                title: "token remove",
                effect: "ends the token and every session made with it",
                command: &format!("bigbrotr token remove {}", shell_word(name)),
                name,
                also: None,
                asks: "the name",
            };
            if action.confirm(confirm.as_deref())? == Confirm::Ask {
                action.ask(out, |_| format!("Remove the token {name}?\n"))?;
            }
            let doc = remove(&path, name)?;
            Ok(out.document(&doc, |style| {
                format!("{} removed {name}\n{}", style.ok(), then(style))
            }))
        }
    }
}

fn new(
    path: &Path,
    name: &str,
    scope: Scope,
    quota: &str,
    port: &str,
) -> Result<NewDoc, Failure> {
    let word = |b: u8| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-' || b == b'_';
    if name.is_empty() || name.len() > NAME_MAX || !name.bytes().all(word) {
        // The text itself is not repeated: it can be a secret on the wrong place.
        return Err(Failure::usage(
            "the name of a token is refused".into(),
            format!("a name is 1 to {NAME_MAX} characters of a-z, 0-9, \"-\" and \"_\""),
            vec!["bigbrotr token new reader".into()],
        ));
    }
    let random = crate::key::random::<24>().map_err(|e| {
        Failure::internal(
            "the random source of the kernel cannot be read".into(),
            format!("/dev/urandom: {e}; nothing was changed"),
        )
    })?;
    let line = tokens::line(name, &random, quota, scope);
    // A quota that holds a line end parses too, as a token or a comment that nobody asked for.
    let made = tokens::parse(&line).ok().and_then(|mut one| one.pop());
    let made = made.filter(|_| !quota.contains(char::is_whitespace));
    let Some(token) = made else {
        return Err(Failure::usage(
            "the quota is refused".into(),
            tokens::QUOTA_FORM.into(),
            vec![format!("bigbrotr token new {name} --rows-per-minute 200M")],
        ));
    };
    change(path, |text, known| {
        if known.iter().any(|t| t.name == name) {
            return Err(Failure::usage(
                format!("a token {name} exists"),
                "each name stands once in the tokens file; nothing was changed".into(),
                vec![
                    format!("bigbrotr open --token {name}"),
                    format!("bigbrotr token remove {name}"),
                ],
            ));
        }
        // A file that a person wrote can end inside its last line.
        let end = if text.is_empty() || text.ends_with('\n') {
            ""
        } else {
            "\n"
        };
        Ok(format!("{text}{end}{line}"))
    })?;
    let link = |origin: String| format!("{origin}/login?token={}", token.secret());
    Ok(NewDoc {
        format: NewFormat::V1,
        ok: true,
        name: token.name.clone(),
        secret: token.secret().to_owned(),
        scope: token.scope.as_str().to_owned(),
        rows_per_minute: token.rows_per_minute,
        header: format!("Authorization: Bearer {}", token.secret()),
        link: link(format!("http://127.0.0.1:{port}")),
        public_link: env::public_name().map(|domain| link(format!("https://{domain}"))),
        then: THEN.to_owned(),
    })
}

fn remove(path: &Path, name: &str) -> Result<ListDoc, Failure> {
    let left = change(path, |text, known| {
        removable(known, name)?;
        let is_its = |line: &&str| line.split_whitespace().next() == Some(name);
        Ok(text.split_inclusive('\n').filter(|l| !is_its(l)).collect())
    })?;
    Ok(list(&left))
}

/// Refuses the removal of a token that is not there, of the last one that opens the operator resources: after it nobody
/// could read the status of the installation in a browser; and of the last one of all: serve refuses a file with none
/// and goes on with the list it has, so the token would open on.
fn removable(known: &[Token], name: &str) -> Result<(), Failure> {
    let Some(token) = known.iter().find(|t| t.name == name) else {
        return Err(Failure::not_found(
            Sought::Token,
            "the tokens file has no token of that name".into(),
            "nothing was changed".into(),
            vec!["bigbrotr token list".into()],
        ));
    };
    let ops = known.iter().filter(|t| t.scope == Scope::Ops).count();
    if token.scope == Scope::Ops && ops == 1 {
        return Err(Failure::usage(
            format!("{name} is the last token with the scope ops"),
            "without one nobody opens the status and the configuration; nothing was changed".into(),
            vec![
                "bigbrotr token new <another name> --ops".into(),
                format!("bigbrotr token remove {}", shell_word(name)),
            ],
        ));
    }
    if known.len() == 1 {
        return Err(Failure::usage(
            format!("{name} is the last token"),
            "serve needs one, and with none in the file it goes on with those it has; nothing was changed".into(),
            vec![
                "bigbrotr token new <another name> --ops".into(),
                format!("bigbrotr token remove {}", shell_word(name)),
            ],
        ));
    }
    Ok(())
}

/// Writes the text that `edit` makes of the tokens file at `path`, and gives its tokens. The lock holds back another
/// `token` command from the read to the write. Nothing is written when a line does not parse, before or after.
fn change(
    path: &Path,
    edit: impl FnOnce(&str, &[Token]) -> Result<String, Failure>,
) -> Result<Vec<Token>, Failure> {
    let failed = |step: &str, e: &std::io::Error| {
        open::unusable("the tokens file", path, format!("{step}: {e}"), Vec::new())
    };
    // The rules of a secret file first: they refuse a device and a file of another user.
    open::text_of(path)?;
    let mut file = OpenOptions::new()
        .read(true)
        .write(true)
        .open(path)
        .map_err(|e| failed("open it to write", &e))?;
    file.lock().map_err(|e| failed("lock it", &e))?;
    let (old, known) = open::text_of(path)?;
    let new = edit(&old, &known)?;
    if u64::try_from(new.len()).is_ok_and(|n| n > MOST_BYTES) {
        return Err(Failure::usage(
            "the tokens file is full".into(),
            format!("serve reads a secret file of at most {MOST_BYTES} bytes; nothing was changed"),
            vec!["bigbrotr token list, then bigbrotr token remove <name>".into()],
        ));
    }
    let tokens = tokens::parse(&new).map_err(|bad| {
        Failure::internal(
            "the new tokens file does not parse".into(),
            format!("line {}: {}; nothing was changed", bad.line, bad.why),
        )
    })?;
    write(&mut file, &old, &new).map_err(|e| failed("write it", &e))?;
    Ok(tokens)
}

/// Writes `new` over `old` from the first byte that differs, so a new token is only an append.
fn write(file: &mut File, old: &str, new: &str) -> std::io::Result<()> {
    let same = old.bytes().zip(new.bytes()).take_while(|(a, b)| a == b);
    let at = same.count();
    let from = u64::try_from(at).map_err(std::io::Error::other)?;
    let length = u64::try_from(new.len()).map_err(std::io::Error::other)?;
    file.seek(SeekFrom::Start(from))?;
    file.write_all(new.as_bytes().get(at..).unwrap_or_default())?;
    file.set_len(length)?;
    file.sync_all()
}

fn list(tokens: &[Token]) -> ListDoc {
    ListDoc {
        format: ListFormat::V1,
        ok: true,
        items: tokens
            .iter()
            .map(|t| TokenItem {
                name: t.name.clone(),
                rows_per_minute: t.rows_per_minute,
                scope: t.scope.as_str().to_owned(),
            })
            .collect(),
        next: None,
    }
}

fn new_text(doc: &NewDoc, style: &Style) -> String {
    let mut s = format!(
        "{} {}{DOT}scope {}{DOT}{} rows a minute\nsecret  {}\nheader  {}\nlogin   {}\n",
        style.ok(),
        doc.name,
        doc.scope,
        tokens::quota(doc.rows_per_minute),
        doc.secret,
        doc.header,
        doc.link
    );
    if let Some(link) = &doc.public_link {
        let _ = writeln!(s, "        {link}");
    }
    s + &then(style)
}

/// The way on: until then serve knows the old list.
fn then(style: &Style) -> String {
    if style.quiet {
        String::new()
    } else {
        format!("then: {THEN}\n")
    }
}

fn list_text(doc: &ListDoc, style: &Style) -> String {
    let rows: Vec<Vec<String>> = doc
        .items
        .iter()
        .map(|t| {
            let quota = tokens::quota(t.rows_per_minute);
            vec![t.name.clone(), quota, t.scope.clone()]
        })
        .collect();
    let columns = Columns {
        header: &["name", "rows a minute", "scope"],
        ..Columns::default()
    };
    let mut s = String::new();
    table(&mut s, style, "", &columns, &rows);
    s
}
