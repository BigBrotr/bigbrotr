//! `bigbrotr export`, `import` and `refetch` (docs/spec/cli.md#export, #import, #refetch): what the commands of
//! `crates/jobs` take from the file of `-c`, the engines, Ctrl-C and the printed result.

use std::ffi::OsString;
use std::fmt::Display;
use std::path::Path;
use std::time::SystemTime;

use bigbrotr_core::shell_word;
use bigbrotr_core::sign::Signer;
use bigbrotr_jobs::io::{self, IoCmd, Name, export, import, refetch};
use bigbrotr_jobs::stats::run::Job;
use bigbrotr_store::ops::Facts;
use bigbrotr_store::{Error, Store, interrupt};

use crate::cli::{Failure, Global, Out};
use crate::deploy::owner::Owner;
use crate::key;
use crate::login::User;
use crate::render::{self, inert};

pub(crate) fn command(cmd: IoCmd, global: &Global, out: &Out) -> u8 {
    let name = cmd.name();
    let typed = match typed(std::env::args_os().skip(1)) {
        Ok(typed) => typed,
        Err(e) => return failed(&e, name, out),
    };
    if let Err(e) = cmd.check_place(&typed) {
        return failed(&e, name, out);
    }
    let without = match name {
        Name::Export => "export does not start: it needs disk_free_min of [resources]",
        Name::Import => {
            "import does not start: it needs [collect] and disk_free_min of [resources]"
        }
        Name::Refetch => "refetch does not start: it needs the levels of [collect.kinds]",
    };
    let (config, _) = match crate::checked_file(global, out, without) {
        Ok(file) => file,
        Err(code) => return code,
    };
    let signer = match name {
        Name::Export => match signer() {
            Ok(signer) => signer,
            Err(e) => return failed(&e, name, out),
        },
        Name::Import | Name::Refetch => None,
    };
    let ((ch, pg), runtime) = match crate::engines_and_runtime(User::Admin, out) {
        Ok(ready) => ready,
        Err(code) => return code,
    };
    runtime.block_on(async {
        let connected = async {
            let store = Store::connect(&ch, &pg).await?;
            store.with_disk(crate::machine::disk_folder().as_deref()).await
        };
        let store = match connected.await {
            Ok(store) => store,
            Err(e) => return store_failed(&e, out),
        };
        let job = Job {
            store: &store,
            postgres_url: &pg,
            disk_free_min: config.disk_free_min.of_store(),
            turns: None,
        };
        let now_ms = bigbrotr_core::unix_ms(SystemTime::now());
        match cmd {
            IoCmd::Export(cmd) => {
                let version = bigbrotr_net::VERSION;
                let (version, commit) = version.split_once('+').unwrap_or((version, ""));
                let networks: Vec<String> = config
                    .networks
                    .iter()
                    .map(|network| network.as_str().to_owned())
                    .collect();
                let run = export::Run {
                    job,
                    version,
                    commit,
                    site: crate::site::HOME,
                    name: config.identity.name.as_deref(),
                    signer: signer.as_ref(),
                    licence: config.identity.licence.as_deref(),
                    networks: &networks,
                    ranks: !config.rank.seeds.is_empty(),
                    now_ms,
                };
                let target = cmd.out.display().to_string();
                let mut done = String::new();
                let mut said = |said: export::Said<'_>| match said {
                    export::Said::Done { .. } => done = text(&said),
                    _ => out.step(|_| text(&said)),
                };
                let work = Box::pin(cmd.run(run, &mut said));
                match interrupt::until(interrupt::ctrl_c(), work).await {
                    Some(Ok(export::Done::Folder(doc))) => out.document(&*doc, |_| done),
                    // Its plan is on the screen already.
                    Some(Ok(export::Done::Plan(doc))) => out.document(&*doc, |_| String::new()),
                    Some(Err(e)) => failed(&e, name, out),
                    None => interrupted(
                        format!("export stopped: with no MANIFEST.json {target} is not complete"),
                        format!("delete what it wrote in {target}, then {typed}"),
                        out,
                    ),
                }
            }
            IoCmd::Refetch(cmd) => {
                let run = refetch::Run {
                    job,
                    policy: config.kinds.policy(),
                    now: SystemTime::now(),
                };
                let work = Box::pin(cmd.run(run));
                match interrupt::until(interrupt::ctrl_c(), work).await {
                    Some(Ok(doc)) => out.document(&doc, |style| render::refetch::refetch(&doc, style)),
                    Some(Err(e)) => failed(&e, name, out),
                    None => interrupted(
                        if cmd.cancel {
                            "refetch --cancel stopped: no refetch was cancelled".to_owned()
                        } else {
                            "refetch stopped: no refetch was started".to_owned()
                        },
                        typed,
                        out,
                    ),
                }
            }
            IoCmd::Import(cmd) => {
                let writing = import::Writing::default();
                let run = import::Run {
                    job,
                    policy: config.kinds.policy(),
                    max_event_size: u32::try_from(config.max_event_size).unwrap_or(u32::MAX),
                    home: Path::new("."),
                    command: &typed,
                    now_ms,
                    writing: &writing,
                };
                let mut done = String::new();
                let mut said = |said: import::Said<'_>| match said {
                    import::Said::Done(_) | import::Said::NothingToDo(_) => done = text(&said),
                    _ => out.step(|_| text(&said)),
                };
                let work = Box::pin(cmd.run(run, &mut said));
                let stop = writing.stop(
                    interrupt::ctrl_c(),
                    || out.step(|_| text(&import::Said::Stops)),
                    interrupt::ctrl_c(),
                );
                match interrupt::until(stop, work).await {
                    Some(Ok(report)) => match out.document(&report, |_| done) {
                        0 => report.exit_code(),
                        code => code,
                    },
                    Some(Err(e)) => failed(&e, name, out),
                    None => interrupted(
                        "import stopped: each block that it wrote whole stays, under the number of the import"
                            .to_owned(),
                        format!("{typed}: it goes on after the last whole block"),
                        out,
                    ),
                }
            }
        }
    })
}

/// The identity key of the installation, which signs the manifest of a folder and names its maker there: never the npub
/// of `.env`, which can be older (docs/spec/data.md#export). `None`: there is no key file.
fn signer() -> Result<Option<Signer>, io::Error> {
    let file = Facts::default().secrets.join("identity_key");
    key::signer_of(&file, Owner::default()).map_err(|why| io::Error::Refused {
        reason: format!(
            "the identity key file {} cannot be used: {why}",
            key::shown(&file)
        ),
        fix: "bigbrotr key show".to_owned(),
    })
}

/// The command as it was typed: the steps after a stop or a refusal name it. A word that is no UTF-8 has no text to name.
pub(crate) fn typed(words: impl Iterator<Item = OsString>) -> Result<String, io::Error> {
    let mut line = "bigbrotr".to_owned();
    for word in words {
        let Some(word) = word.to_str() else {
            return Err(io::Error::Refused {
                reason: format!("{} is not UTF-8", word.display()),
                fix: "give the file or the folder a name in UTF-8, and run the command again"
                    .to_owned(),
            });
        };
        line.push(' ');
        line.push_str(&shell_word(word));
    }
    Ok(line)
}

/// What a command says, with each hidden character of a path or a URL as a visible escape.
fn text(said: &impl Display) -> String {
    let lines = said.to_string();
    lines.lines().map(|line| inert(line) + "\n").collect()
}

fn failed(e: &io::Error, name: Name, out: &Out) -> u8 {
    match e {
        io::Error::Job(bigbrotr_jobs::Error::Store(e)) => store_failed(e, out),
        e => Failure::exit(e.problem(name), e.exit_code()).print(out),
    }
}

fn store_failed(e: &Error, out: &Out) -> u8 {
    Failure::store(e).print(out)
}

fn interrupted(done: String, fix: String, out: &Out) -> u8 {
    store_failed(&Error::Interrupted { done, fix }, out)
}
