//! Where alerts go (docs/spec/flow.md#alerts, docs/spec/deploy.md#monitoring): one `bigbrotr.notify/1` POST to
//! `notify_url` per rule that starts or ends, retried 3 times; one GET to `heartbeat_url` every 5 min while the verdict
//! is not `fail`, never retried. Every request runs in a task of its own, so a tick never waits for a target: the
//! answers come back on a channel that the next tick reads. The targets are the operator's own, often on the local
//! network, so the dial guard does not apply (docs/spec/security.md#outbound). No URL is ever printed or logged: a
//! failed request names its target and the HTTP status only (docs/spec/security.md#secrets).

pub(crate) mod by_hand;

use std::collections::BTreeSet;
use std::path::Path;
use std::sync::Arc;
use std::time::Duration;

use bigbrotr_core::doc::{Verdict, VerdictState};
use bigbrotr_store::migrations::secret::{Refused, read_secret};
use bigbrotr_store::pg::rows::alert_state::{self, Alert};
use bytes::Bytes;
use http_body_util::Full;
use hyper::{Method, Request, StatusCode, Uri};
use hyper_rustls::HttpsConnector;
use hyper_util::client::legacy::Client;
use hyper_util::client::legacy::connect::HttpConnector;
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use tokio::sync::mpsc;

use super::eval::{Change, at};
use super::metrics::AlertMetrics;
use super::{PAGE, Severity, anchor};
use crate::date::unix_ms;
use crate::render::inert::inert_cut;
use crate::status::HEARTBEAT;

/// The variables that name the two secret files.
pub(crate) const NOTIFY_FILE: &str = "BIGBROTR_NOTIFY_URL_FILE";
pub(crate) const HEARTBEAT_FILE: &str = "BIGBROTR_HEARTBEAT_URL_FILE";
/// The retries of a failed post, as offsets from its first attempt (start values).
const RETRIES_MS: [i64; 3] = [60_000, 300_000, 900_000];
/// One heartbeat request every this long (start value).
const HEARTBEAT_MS: i64 = 300_000;
/// A request with no answer in this time failed: a target that hangs never holds a task for long.
pub(crate) const ANSWER_WITHIN: Duration = Duration::from_secs(10);

/// The most characters of the line for a chat: a Discord webhook refuses a post with a longer `content`, and the list of
/// relays of `ListedRelayDown` has no bound.
const LINE_MAX: usize = 2_000;

/// The name of the target of `notify_url`, in the logs (docs/spec/security.md#logs); that of `heartbeat_url` is
/// `HEARTBEAT`.
const NOTIFY: &str = "notify";

/// One target: its name and its URL, which no `Debug` and no log shows.
pub(crate) struct Target {
    name: &'static str,
    url: Uri,
}

impl std::fmt::Debug for Target {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(self.name)
    }
}

/// Both targets; `None` is a target that is off.
#[derive(Debug, Default)]
pub(crate) struct Targets {
    pub(crate) notify: Option<Target>,
    pub(crate) heartbeat: Option<Target>,
}

/// The URL in the secret file at `path`: `None` for a missing file or a file with no line. `Err` names the broken
/// file rule of docs/spec/security.md#secrets or says that the line is no `http://` or `https://` URL, never with a
/// byte of the file.
pub(crate) fn read_url(path: &Path) -> Result<Option<Uri>, String> {
    let secret = match read_secret(path) {
        Ok(s) => s,
        Err(Refused::Missing) => return Ok(None),
        Err(why) => return Err(why.to_string()),
    };
    let line = secret.bytes().trim_ascii();
    if line.is_empty() {
        return Ok(None);
    }
    let not_url = || "the file holds no single http:// or https:// URL".to_owned();
    if line.iter().any(|b| !b.is_ascii_graphic()) {
        return Err(not_url());
    }
    let url: Uri = std::str::from_utf8(line)
        .ok()
        .and_then(|s| s.parse().ok())
        .ok_or_else(not_url)?;
    match (url.scheme_str(), url.host()) {
        (Some("http" | "https"), Some(host)) if !host.is_empty() => Ok(Some(url)),
        _ => Err(not_url()),
    }
}

impl Targets {
    /// Both files, read once at the start under the file rules; `env` reads a variable. A variable that is not set or
    /// names a missing file is a target that is off. `Err` stops maintain with exit 2: it names the variable and the
    /// file, never a byte of it.
    pub(crate) fn load(env: impl Fn(&str) -> Option<String>) -> Result<Targets, String> {
        let read = |variable: &str, name: &'static str| {
            let Some(path) = env(variable).filter(|p| !p.trim().is_empty()) else {
                return Ok(None);
            };
            read_url(Path::new(&path))
                .map(|url| url.map(|url| Target { name, url }))
                .map_err(|why| format!("the secret file {path} of {variable}: {why}"))
        };
        Ok(Targets {
            notify: read(NOTIFY_FILE, NOTIFY)?,
            heartbeat: read(HEARTBEAT_FILE, HEARTBEAT)?,
        })
    }
}

/// `bigbrotr.notify/1`: one rule that started or ended, or a test by hand (docs/spec/deploy.md#monitoring). A relay
/// appears by id and host only, never with a byte of its URL or of what it sent (docs/spec/security.md#outbound).
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, JsonSchema)]
pub(crate) struct NotifyDoc {
    pub(crate) format: NotifyFormat,
    #[serde(rename = "type")]
    pub(crate) kind: Kind,
    /// The rule name, e.g. `BackupLate`; `Test` for a test by hand.
    pub(crate) alert: String,
    /// `critical` or `warn`.
    pub(crate) severity: String,
    /// The verdict of the tick that found the change; `ok` for a test, which reads no status.
    pub(crate) verdict: VerdictState,
    /// `[identity] name`, else `BIGBROTR_INSTANCE`, the name of the install folder that `init` writes; never the host
    /// name of the container.
    pub(crate) instance: String,
    /// The version of the binary.
    pub(crate) bigbrotr: String,
    /// When the rule started firing, RFC 3339 in UTC; not in a test.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(crate) since: Option<String>,
    /// When this change happened, RFC 3339 in UTC: `since` for `firing`, the end for `resolved`, now for a test. A
    /// receiver orders the posts of one alert by it.
    pub(crate) at: String,
    /// The value that fired it.
    pub(crate) value: String,
    /// What it says.
    pub(crate) says: String,
    /// The alert in one line for a person: the key that a webhook of Slack or Mattermost shows.
    pub(crate) text: String,
    /// The line of `text`: the key that a Discord webhook shows.
    pub(crate) content: String,
    /// The commands of its `fix`.
    pub(crate) fix: Vec<String>,
    /// `https://bigbrotr.com/docs/<version>/alerts#<kebab-name>`.
    pub(crate) doc: String,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub(crate) enum NotifyFormat {
    #[serde(rename = "bigbrotr.notify/1")]
    V1,
}

/// `test` comes only from `bigbrotr notify test`.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "lowercase")]
pub(crate) enum Kind {
    Firing,
    Resolved,
    Test,
}

impl NotifyDoc {
    /// The body of `change` under `verdict`.
    pub(crate) fn of(change: &Change, verdict: &Verdict, instance: &str) -> NotifyDoc {
        let row = &change.row;
        let doc = NotifyDoc {
            format: NotifyFormat::V1,
            kind: if row.resolved_at.is_some() {
                Kind::Resolved
            } else {
                Kind::Firing
            },
            alert: change.rule.name.to_owned(),
            severity: change.rule.severity.word().to_owned(),
            verdict: verdict.state,
            instance: instance.to_owned(),
            bigbrotr: env!("CARGO_PKG_VERSION").to_owned(),
            since: Some(rfc3339(row.since.map_or(0, unix_ms))),
            at: rfc3339(change.at_ms()),
            value: row.value.clone().unwrap_or_default(),
            says: change.rule.says.to_owned(),
            text: String::new(),
            content: String::new(),
            fix: change.rule.commands(),
            doc: anchor(change.rule.name),
        };
        doc.with_line()
    }

    /// The post of `bigbrotr notify test` at `now_ms`.
    fn test(instance: &str, now_ms: i64) -> NotifyDoc {
        let doc = NotifyDoc {
            format: NotifyFormat::V1,
            kind: Kind::Test,
            alert: "Test".to_owned(),
            severity: Severity::Warn.word().to_owned(),
            verdict: VerdictState::Ok,
            instance: instance.to_owned(),
            bigbrotr: env!("CARGO_PKG_VERSION").to_owned(),
            since: None,
            at: rfc3339(now_ms),
            value: "sent by hand".to_owned(),
            says: "the alerts of this installation reach this target".to_owned(),
            text: String::new(),
            content: String::new(),
            fix: vec!["bigbrotr status".to_owned()],
            doc: PAGE.to_owned(),
        };
        doc.with_line()
    }

    /// The document with its line for a person in `text` and `content`. A post that wakes nobody says so in place of the
    /// severity. A value that does not fit is cut, so the fix and the page always stand.
    fn with_line(self) -> NotifyDoc {
        let word = match self.kind {
            Kind::Firing => &self.severity,
            Kind::Resolved => "resolved",
            Kind::Test => "test",
        };
        let head = format!("[{}] {word} · {}: ", self.instance, self.alert);
        let fix = self.fix.first().map(|fix| format!(" · fix: {fix}"));
        let tail = format!("{} · {}", fix.unwrap_or_default(), self.doc);
        let room = LINE_MAX.saturating_sub(head.chars().count() + tail.chars().count());
        let line = format!("{head}{}{tail}", inert_cut(&self.value, room));
        NotifyDoc {
            text: line.clone(),
            content: line,
            ..self
        }
    }
}

/// `ms` as RFC 3339 in UTC, whole seconds.
fn rfc3339(ms: i64) -> String {
    format!("{}Z", crate::render::form::second(ms).replace(' ', "T"))
}

/// What a request was for.
#[derive(Clone, Debug, PartialEq)]
pub(crate) enum Sent {
    /// A post of `doc` about the change at `change_ms`, attempt `tries` (0 the first), first sent at `first_ms`.
    Notify {
        doc: Box<NotifyDoc>,
        change_ms: i64,
        first_ms: i64,
        tries: usize,
    },
    Heartbeat,
}

impl Sent {
    /// The alert of a post.
    fn alert(&self) -> Option<&str> {
        match self {
            Sent::Notify { doc, .. } => Some(&doc.alert),
            Sent::Heartbeat => None,
        }
    }
}

/// The answer of one request, as the tick that reads it reports it.
#[derive(Clone, Debug, PartialEq)]
pub(crate) struct Answer {
    pub(crate) sent: Sent,
    /// When the request went out, Unix ms.
    pub(crate) at_ms: i64,
    /// `None`: a 2xx answer; else `HTTP <code>`, `no answer` or `no answer in <n> s`.
    pub(crate) error: Option<String>,
}

/// The last heartbeat request: when it went out, Unix ms, and the error of the last one that was answered.
#[derive(Clone, Debug, PartialEq)]
struct Beat {
    at_ms: i64,
    error: Option<String>,
}

/// The client of both targets.
type Web = Client<HttpsConnector<HttpConnector>, Full<Bytes>>;

fn web() -> Result<Web, String> {
    // ring, never aws-lc-rs (docs/spec/code.md#admission), as the backup target of the store.
    #[allow(deprecated)]
    let provider = Arc::new(rustls::crypto::ring::default_provider());
    let https = hyper_rustls::HttpsConnectorBuilder::new()
        .with_provider_and_webpki_roots(provider)
        .map_err(|e| format!("TLS of the alert targets: {e}"))?
        .https_or_http()
        .enable_http1()
        .build();
    Ok(Client::builder(hyper_util::rt::TokioExecutor::new()).build(https))
}

/// Posts `doc` to `target`, or with no document sends the GET of a heartbeat: the status of the answer, or why there is
/// none. The error of the client is never shown: its text can hold the host of the target.
async fn ask(
    client: &Web,
    target: &Target,
    doc: Option<&NotifyDoc>,
    answer_within: Duration,
) -> Result<StatusCode, String> {
    let request = Request::builder()
        .uri(target.url.clone())
        .header(hyper::header::USER_AGENT, bigbrotr_net::USER_AGENT);
    let request = match doc {
        Some(doc) => request
            .method(Method::POST)
            .header(hyper::header::CONTENT_TYPE, "application/json")
            .body(Full::new(Bytes::from(
                serde_json::to_vec(doc).unwrap_or_default(),
            ))),
        None => request.method(Method::GET).body(Full::new(Bytes::new())),
    };
    let request = request.map_err(|_| "no request".to_owned())?;
    match tokio::time::timeout(answer_within, client.request(request)).await {
        Ok(Ok(answer)) => Ok(answer.status()),
        Ok(Err(_)) => Err("no answer".to_owned()),
        Err(_) => Err(format!("no answer in {} s", answer_within.as_secs())),
    }
}

/// The courier of maintain: the targets, the posts that wait and the requests in flight. The posts of one alert go
/// out one at a time and in the order of their changes: a change waits while a post of its alert is in flight, and a
/// newer change of an alert replaces its post that waits, so a late retry never follows a newer post.
pub(crate) struct Courier {
    targets: Arc<Targets>,
    instance: String,
    client: Web,
    /// A request with no answer in this time failed (`ANSWER_WITHIN`).
    answer_within: Duration,
    /// The posts that wait: (due, what); at most one per alert.
    queue: Vec<(i64, Sent)>,
    /// The alerts with a post in flight.
    in_flight: BTreeSet<String>,
    answers: (
        mpsc::UnboundedSender<Answer>,
        mpsc::UnboundedReceiver<Answer>,
    ),
    /// The last heartbeat request; `None` before the first.
    beat: Option<Beat>,
    pub(crate) metrics: AlertMetrics,
}

impl Courier {
    /// `instance` names the installation in each body.
    pub(crate) fn new(
        targets: Targets,
        instance: String,
        answer_within: Duration,
        metrics: AlertMetrics,
    ) -> Result<Courier, String> {
        Ok(Courier {
            targets: Arc::new(targets),
            instance,
            client: web()?,
            answer_within,
            queue: Vec::new(),
            in_flight: BTreeSet::new(),
            answers: mpsc::unbounded_channel(),
            beat: None,
            metrics,
        })
    }

    /// Whether each target is on: `notify_url`, `heartbeat_url`.
    pub(crate) fn on(&self) -> (bool, bool) {
        (
            self.targets.notify.is_some(),
            self.targets.heartbeat.is_some(),
        )
    }

    /// Takes the last heartbeat request of an earlier process from the `alert_state` rows `stored`, so a restart
    /// sends none before its 5 min are over.
    pub(crate) fn restore(&mut self, stored: &[Alert]) {
        self.beat = stored.iter().find(|r| r.alert == HEARTBEAT).and_then(|r| {
            Some(Beat {
                at_ms: unix_ms(r.notified_at?),
                error: r.notify_error.clone(),
            })
        });
    }

    /// The `alert_state` row of the last heartbeat request; `None` before the first.
    pub(crate) fn heartbeat_row(&self) -> Option<Alert> {
        self.beat.as_ref().map(|b| Alert {
            alert: HEARTBEAT.to_owned(),
            severity: alert_state::Severity::Warn,
            state: alert_state::State::Resolved,
            since: None,
            value: None,
            resolved_at: None,
            notified_at: Some(at(b.at_ms)),
            notify_error: b.error.clone(),
            reading: None,
        })
    }

    /// Takes the answers that came back since the last call: a failed post goes back into the queue for its next
    /// retry.
    pub(crate) fn answers(&mut self) -> Vec<Answer> {
        let mut taken = Vec::new();
        while let Ok(a) = self.answers.1.try_recv() {
            self.answered(&a);
            taken.push(a);
        }
        taken
    }

    /// Whether the tick at `now_ms` sends a heartbeat: the target is on, the verdict of the tick is not `fail`, and
    /// 5 min passed since the last request, or the clock was set back before it. `verdict` is `None` at a tick that
    /// could not evaluate the rules: nothing says that the installation is not `fail`. `true` counts as the request,
    /// so `heartbeat_row` holds it before `send` lets it go.
    pub(crate) fn beats(&mut self, verdict: Option<&Verdict>, now_ms: i64) -> bool {
        let due = self
            .beat
            .as_ref()
            .is_none_or(|b| !(0..HEARTBEAT_MS).contains(&(now_ms - b.at_ms)));
        let healthy = verdict.is_some_and(|v| v.state != VerdictState::Fail);
        let beats = self.targets.heartbeat.is_some() && healthy && due;
        if beats {
            self.beat = Some(Beat {
                at_ms: now_ms,
                error: self.beat.take().and_then(|b| b.error),
            });
        }
        beats
    }

    /// Lets go what the tick at `now_ms` sends, and never waits for a target: it queues a post for each change of
    /// `evaluated` but those of a warning, which wakes nobody, sends each post that is due and has no post of its alert
    /// in flight, and one heartbeat with `beat`. `evaluated` is `None` at a tick that could not evaluate the rules.
    pub(crate) fn send(
        &mut self,
        evaluated: Option<(&[Change], &Verdict)>,
        beat: bool,
        now_ms: i64,
    ) {
        if let (Some((changes, verdict)), Some(_)) = (evaluated, &self.targets.notify) {
            let wakes = |c: &&Change| c.rule.severity != Severity::Warning;
            for change in changes.iter().filter(wakes) {
                let doc = Box::new(NotifyDoc::of(change, verdict, &self.instance));
                // The newer change says all that a waiting post of its alert said: that post goes.
                self.queue
                    .retain(|(_, s)| s.alert() != Some(doc.alert.as_str()));
                self.queue.push((
                    now_ms,
                    Sent::Notify {
                        doc,
                        change_ms: change.at_ms(),
                        first_ms: now_ms,
                        tries: 0,
                    },
                ));
            }
        }
        for (at, sent) in std::mem::take(&mut self.queue) {
            let held = sent.alert().is_some_and(|a| self.in_flight.contains(a));
            if at <= now_ms && !held {
                self.request(sent, now_ms);
            } else {
                self.queue.push((at, sent));
            }
        }
        if beat {
            self.metrics.heartbeat_sent.inc();
            self.request(Sent::Heartbeat, now_ms);
        }
    }

    /// A failed post counts and waits for its next retry, until the third, unless a newer change of its alert waits:
    /// that post goes next, and the old one is not sent again. A heartbeat is never retried.
    fn answered(&mut self, a: &Answer) {
        match (a.sent.alert(), &mut self.beat) {
            (Some(alert), _) => {
                self.in_flight.remove(alert);
            }
            (None, Some(beat)) => beat.error.clone_from(&a.error),
            (None, None) => {}
        }
        let Some(error) = &a.error else { return };
        tracing::warn!(alert_target = target_name(&a.sent), answer = %error, "an alert request failed");
        if let Sent::Notify {
            doc,
            change_ms,
            first_ms,
            tries,
        } = &a.sent
        {
            self.metrics.notify_failed.inc();
            let newer = self
                .queue
                .iter()
                .any(|(_, s)| s.alert() == Some(doc.alert.as_str()));
            if let Some(offset) = RETRIES_MS.get(*tries).filter(|_| !newer) {
                self.queue.push((
                    first_ms + offset,
                    Sent::Notify {
                        doc: doc.clone(),
                        change_ms: *change_ms,
                        first_ms: *first_ms,
                        tries: tries + 1,
                    },
                ));
            }
        }
    }

    /// One request in a task of its own; its answer comes back on the channel.
    fn request(&mut self, sent: Sent, now_ms: i64) {
        if let Some(alert) = sent.alert() {
            self.in_flight.insert(alert.to_owned());
        }
        let answer_within = self.answer_within;
        let targets = Arc::clone(&self.targets);
        let client = self.client.clone();
        let tx = self.answers.0.clone();
        tokio::spawn(async move {
            let (target, doc) = match &sent {
                Sent::Notify { doc, .. } => (targets.notify.as_ref(), Some(&**doc)),
                Sent::Heartbeat => (targets.heartbeat.as_ref(), None),
            };
            let error = match target {
                // A target that is off: no post of it is queued, and no heartbeat is sent.
                None => Some("no target".to_owned()),
                Some(target) => match ask(&client, target, doc, answer_within).await {
                    Ok(status) if status.is_success() => None,
                    Ok(status) => Some(format!("HTTP {}", status.as_u16())),
                    Err(why) => Some(why),
                },
            };
            let _ = tx.send(Answer {
                sent,
                at_ms: now_ms,
                error,
            });
        });
    }

    /// The next answer, as it comes back: a test waits on it in place of a sleep. The courier holds a sender, so
    /// the channel never ends.
    #[cfg(test)]
    pub(crate) async fn answer(&mut self) -> Answer {
        let a = self.answers.1.recv().await.unwrap();
        self.answered(&a);
        a
    }
}

/// The name of the target of `sent`.
fn target_name(sent: &Sent) -> &'static str {
    match sent {
        Sent::Notify { .. } => NOTIFY,
        Sent::Heartbeat => HEARTBEAT,
    }
}

#[cfg(test)]
pub(crate) mod tests;
