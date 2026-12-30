//! `bigbrotr notify test` (docs/spec/cli.md#short-commands): one post and one heartbeat request by hand, so a wrong URL
//! shows on the day it is set and not at the first real alert. It asks no engine and writes no `alert_state`.

use std::path::{Path, PathBuf};
use std::time::Instant;

use bigbrotr_core::clock;
use bigbrotr_store::ops::Facts;
use schemars::JsonSchema;
use serde::Serialize;

use super::{
    ANSWER_WITHIN, HEARTBEAT, HEARTBEAT_FILE, NOTIFY, NOTIFY_FILE, NotifyDoc, Target, Targets, ask,
    web,
};
use crate::cli::{Failure, Global, Out, Style};
use crate::config::{self, seeds::Seeds};
use crate::date::{self, unix_ms};
use crate::https::HttpsClient;
use crate::key::shown;

/// `bigbrotr.notify.test/1`: what each alert target answered, never with a byte of its URL.
#[derive(Debug, Serialize, JsonSchema)]
pub(crate) struct NotifyTestDoc {
    format: NotifyTestFormat,
    /// Each target that is on answered 2xx.
    ok: bool,
    /// `notify`, then `heartbeat`.
    targets: Vec<Tried>,
}

#[derive(Debug, Serialize, JsonSchema)]
enum NotifyTestFormat {
    #[serde(rename = "bigbrotr.notify.test/1")]
    V1,
}

#[derive(Debug, Serialize, JsonSchema)]
struct Tried {
    /// `notify` or `heartbeat`.
    name: String,
    state: TriedState,
    /// The HTTP status of the answer; null with no answer, and for a target that is off.
    http: Option<u16>,
    /// The time to the answer, or to the failure; null for a target that is off.
    took_s: Option<f64>,
    /// Why there is no HTTP status: `no answer`, or the secret file that is missing or empty.
    why: Option<String>,
}

/// How the try went: the target took the message, it did not, or no target is set. A closed list.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, JsonSchema)]
#[serde(rename_all = "lowercase")]
enum TriedState {
    Ok,
    Failed,
    Off,
}

/// `bigbrotr notify test`: exit 0 when each target that is on answered 2xx, 1 when one did not, 2 when none is on.
pub(crate) fn command(global: &Global, out: &Out) -> u8 {
    crate::ended(test(global, out), out)
}

fn test(global: &Global, out: &Out) -> Result<u8, Failure> {
    // The variables name the files as for maintain. The `cli` service has none of them: it reads the install folder.
    let secrets = Facts::default().secrets;
    let file = |variable: &str, name: &str| {
        let named = std::env::var(variable).ok();
        let named = named.filter(|path| !path.trim().is_empty());
        named.map_or_else(|| secrets.join(name), PathBuf::from)
    };
    let notify = file(NOTIFY_FILE, "notify_url");
    let heartbeat = file(HEARTBEAT_FILE, "heartbeat_url");
    let targets = Targets::load(|variable| {
        let path = if variable == NOTIFY_FILE {
            &notify
        } else {
            &heartbeat
        };
        Some(path.display().to_string())
    })
    .map_err(|why| {
        Failure::config(
            "no request was sent: an alert target file breaks a file rule".into(),
            why,
            vec!["bigbrotr config check".into()],
        )
    })?;
    if targets.notify.is_none() && targets.heartbeat.is_none() {
        let gaps = crate::status::setup_gaps(true, false, false, true);
        return Err(Failure::config(
            "no alert target is on".into(),
            format!("{}; {}", why_off(&notify), why_off(&heartbeat)),
            gaps.into_iter().next().map_or_else(Vec::new, |gap| gap.fix),
        ));
    }
    // A file that maintain refuses still leaves the targets to try, under the name of the install folder.
    let checked = config::check(&global.config, date::today(), Seeds::load());
    let config = checked
        .sound()
        .map(|(config, _)| config)
        .unwrap_or_default();
    let instance = crate::maintain::instance(&config, crate::env(crate::config::INSTANCE));
    let post = NotifyDoc::test(&instance, unix_ms(clock::now()));
    let client = web().map_err(|why| {
        Failure::internal("the TLS of the alert targets does not start".into(), why)
    })?;
    let runtime = match crate::runtime(out) {
        Ok(runtime) => runtime,
        Err(code) => return Ok(code),
    };
    let (posted, beat) = runtime.block_on(async {
        tokio::join!(
            tried(
                &client,
                NOTIFY,
                targets.notify.as_ref(),
                Some(&post),
                &notify
            ),
            tried(
                &client,
                HEARTBEAT,
                targets.heartbeat.as_ref(),
                None,
                &heartbeat
            ),
        )
    });
    let targets = vec![posted, beat];
    let doc = NotifyTestDoc {
        format: NotifyTestFormat::V1,
        ok: targets.iter().all(|t| t.state != TriedState::Failed),
        targets,
    };
    Ok(match out.document(&doc, |style| text(&doc, style)) {
        0 => u8::from(!doc.ok),
        failed => failed,
    })
}

/// Why the target of the secret file `path` is off.
fn why_off(path: &Path) -> String {
    let state = if path.exists() { "empty" } else { "missing" };
    format!("{} is {state}", shown(path))
}

/// One request to the target `name`: the post of `doc`, or with none the GET of a heartbeat.
async fn tried(
    client: &HttpsClient,
    name: &str,
    target: Option<&Target>,
    doc: Option<&NotifyDoc>,
    file: &Path,
) -> Tried {
    let Some(target) = target else {
        return Tried {
            name: name.to_owned(),
            state: TriedState::Off,
            http: None,
            took_s: None,
            why: Some(why_off(file)),
        };
    };
    let start = Instant::now();
    let answer = ask(client, target, doc, ANSWER_WITHIN).await;
    let took_s = Some(start.elapsed().as_secs_f64());
    let good = answer.as_ref().is_ok_and(|status| status.is_success());
    let (http, why) = match answer {
        Ok(status) => (Some(status.as_u16()), None),
        Err(why) => (None, Some(why)),
    };
    Tried {
        name: name.to_owned(),
        state: if good {
            TriedState::Ok
        } else {
            TriedState::Failed
        },
        http,
        took_s,
        why,
    }
}

/// One line per target: `notify     ✓ 200 in 0.31 s`, `heartbeat  off: secrets/heartbeat_url is missing`.
fn text(doc: &NotifyTestDoc, style: &Style) -> String {
    let mut lines = String::new();
    for t in &doc.targets {
        let why = t.why.as_deref().unwrap_or_default();
        let answer = match (t.http, t.took_s) {
            (Some(http), Some(took)) => format!("{http} in {took:.2} s"),
            _ => why.to_owned(),
        };
        let said = match t.state {
            TriedState::Ok => format!("{} {answer}", style.ok()),
            TriedState::Failed => format!("{} {answer}", style.fail()),
            TriedState::Off => format!("off: {why}"),
        };
        lines.push_str(&format!("{:<11}{said}\n", t.name));
    }
    lines
}
