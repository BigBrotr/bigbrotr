//! The one log setup of every role and command (docs/spec/code.md#logs, docs/spec/cli.md#output): logs go to stderr,
//! as compact text on a terminal and as JSON lines everywhere else. A JSON line has `ts`, `level`, `target`, `msg`,
//! the fields of the event, and the fields of each span around it as `<span>.<field>`: `epoch.id`, `session.id`,
//! `session.relay`, `session.method`, `job.id`, `request.id`.
//!
//! What a line may hold is the rule of docs/spec/security.md#logs: ids and counts, never a byte that a relay sent. The
//! crates of other projects log at `warn` at most: their debug lines can hold frames and close reasons.

use std::io::{IsTerminal, Write};
use std::time::SystemTime;

use serde_json::{Map, Value};
use tracing::field::{Field, Visit};
use tracing::span::{Attributes, Id, Record};
use tracing::{Event, Subscriber};
use tracing_subscriber::filter::{LevelFilter, Targets};
use tracing_subscriber::fmt::MakeWriter;
use tracing_subscriber::layer::{Context, Layer, SubscriberExt};
use tracing_subscriber::registry::LookupSpan;
use tracing_subscriber::util::SubscriberInitExt;

use crate::cli::{Color, Global};
use crate::date::unix_ms;
use crate::render::form::{clock, day};

/// Sets the global subscriber; `main` calls it once, before the dispatch. A role logs from `info`, a command from
/// `warn`; each `-v` adds one level, `-q` keeps only errors.
pub(crate) fn init(global: &Global, role: bool) {
    let filter = filter(level(global.quiet, global.verbose, role), role);
    let registry = tracing_subscriber::registry().with(filter);
    if std::io::stderr().is_terminal() {
        let ansi = match global.color {
            Color::Always => true,
            Color::Never => false,
            Color::Auto => !crate::cli::no_color(),
        };
        registry
            .with(
                tracing_subscriber::fmt::layer()
                    .compact()
                    .with_ansi(ansi)
                    .with_writer(std::io::stderr),
            )
            .init();
    } else {
        registry.with(JsonLines::new(std::io::stderr)).init();
    }
}

fn level(quiet: bool, verbose: u8, role: bool) -> LevelFilter {
    const STEPS: [LevelFilter; 4] = [
        LevelFilter::WARN,
        LevelFilter::INFO,
        LevelFilter::DEBUG,
        LevelFilter::TRACE,
    ];
    if quiet {
        return LevelFilter::ERROR;
    }
    let step = usize::from(verbose) + usize::from(role);
    STEPS[step.min(STEPS.len() - 1)]
}

/// The crates of this workspace (targets `bigbrotr`, `bigbrotr_net::actor`, …) at `level`; every other crate at
/// `warn` at most. A command runs on the host of its user, whose hosts file can hold lines that the resolver does not
/// read: it skips them, and its warning of each would stand in the text of the command.
fn filter(level: LevelFilter, role: bool) -> Targets {
    let targets = Targets::new()
        .with_target("bigbrotr", level)
        .with_default(level.min(LevelFilter::WARN));
    if role {
        // a statement names the ids that a reader asked for
        targets.with_target("bigbrotr_store::reading", level.min(LevelFilter::WARN))
    } else {
        targets.with_target("hickory_resolver::hosts", LevelFilter::ERROR)
    }
}

/// The JSON line layer: one line per event, written whole by one `write_all`, so lines of two threads never mix.
struct JsonLines<W> {
    writer: W,
}

impl<W> JsonLines<W> {
    fn new(writer: W) -> Self {
        Self { writer }
    }
}

/// The fields of a span, kept in its extensions until it closes.
struct SpanFields(Map<String, Value>);

impl<S, W> Layer<S> for JsonLines<W>
where
    S: Subscriber + for<'a> LookupSpan<'a>,
    W: for<'a> MakeWriter<'a> + 'static,
{
    fn on_new_span(&self, attrs: &Attributes<'_>, id: &Id, ctx: Context<'_, S>) {
        let mut fields = Fields::default();
        attrs.record(&mut fields);
        if let Some(span) = ctx.span(id) {
            span.extensions_mut().insert(SpanFields(fields.0));
        }
    }

    fn on_record(&self, id: &Id, values: &Record<'_>, ctx: Context<'_, S>) {
        if let Some(span) = ctx.span(id)
            && let Some(SpanFields(map)) = span.extensions_mut().get_mut::<SpanFields>()
        {
            let mut fields = Fields(std::mem::take(map));
            values.record(&mut fields);
            *map = fields.0;
        }
    }

    fn on_event(&self, event: &Event<'_>, ctx: Context<'_, S>) {
        let mut fields = Fields::default();
        event.record(&mut fields);
        let mut line = fields.0;
        let msg = line
            .remove("message")
            .unwrap_or(Value::String(String::new()));
        if let Some(scope) = ctx.event_scope(event) {
            for span in scope.from_root() {
                if let Some(SpanFields(map)) = span.extensions().get::<SpanFields>() {
                    for (name, value) in map {
                        line.insert(format!("{}.{name}", span.name()), value.clone());
                    }
                }
            }
        }
        let meta = event.metadata();
        // The fixed keys last: a field of the same name never hides them.
        line.insert("ts".into(), Value::String(ts(SystemTime::now())));
        line.insert(
            "level".into(),
            Value::String(meta.level().as_str().to_ascii_lowercase()),
        );
        line.insert("target".into(), Value::String(meta.target().to_owned()));
        line.insert("msg".into(), msg);
        let mut text = Value::Object(line).to_string();
        text.push('\n');
        // Nowhere to report a failed log write: the line is lost, the role goes on.
        let _ = self.writer.make_writer().write_all(text.as_bytes());
    }
}

/// The values of a field set as JSON: numbers and booleans as such, every other value as its text.
#[derive(Default)]
struct Fields(Map<String, Value>);

impl Visit for Fields {
    fn record_f64(&mut self, field: &Field, value: f64) {
        self.0.insert(field.name().into(), Value::from(value));
    }

    fn record_i64(&mut self, field: &Field, value: i64) {
        self.0.insert(field.name().into(), Value::from(value));
    }

    fn record_u64(&mut self, field: &Field, value: u64) {
        self.0.insert(field.name().into(), Value::from(value));
    }

    fn record_bool(&mut self, field: &Field, value: bool) {
        self.0.insert(field.name().into(), Value::from(value));
    }

    fn record_str(&mut self, field: &Field, value: &str) {
        self.0.insert(field.name().into(), Value::from(value));
    }

    fn record_debug(&mut self, field: &Field, value: &dyn std::fmt::Debug) {
        self.0
            .insert(field.name().into(), Value::String(format!("{value:?}")));
    }
}

/// RFC 3339 in UTC with milliseconds: `2026-12-14T09:05:03.042Z`.
fn ts(at: SystemTime) -> String {
    let ms = unix_ms(at).max(0);
    format!("{}T{}.{:03}Z", day(ms), clock(ms), ms % 1000)
}

#[cfg(test)]
mod tests {
    use std::sync::{Arc, Mutex};
    use std::time::{Duration, UNIX_EPOCH};

    use super::*;

    #[derive(Clone, Default)]
    struct Capture(Arc<Mutex<Vec<u8>>>);

    impl Write for Capture {
        fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
            self.0.lock().unwrap().extend_from_slice(buf);
            Ok(buf.len())
        }

        fn flush(&mut self) -> std::io::Result<()> {
            Ok(())
        }
    }

    impl<'a> MakeWriter<'a> for Capture {
        type Writer = Capture;

        fn make_writer(&'a self) -> Capture {
            self.clone()
        }
    }

    fn lines(level: LevelFilter, role: bool, log: impl FnOnce()) -> Vec<Value> {
        let capture = Capture::default();
        let subscriber = tracing_subscriber::registry()
            .with(filter(level, role))
            .with(JsonLines::new(capture.clone()));
        tracing::subscriber::with_default(subscriber, log);
        let text = String::from_utf8(capture.0.lock().unwrap().clone()).unwrap();
        text.lines()
            .map(|l| serde_json::from_str(l).unwrap())
            .collect()
    }

    // Property: a line in nested spans carries the fixed keys, its own fields, and each span field as
    // `<span>.<field>` with its JSON type; a field named like a fixed key does not replace it.
    // Source of truth: docs/spec/code.md#logs (the spans and their fields), the keys of issue #647.
    #[test]
    fn spans_are_flat_keys() {
        let got = lines(LevelFilter::INFO, true, || {
            let epoch = tracing::info_span!(target: "bigbrotr_store::writer", "epoch", id = 7_u64);
            let _e = epoch.enter();
            let session = tracing::info_span!(target: "bigbrotr_net::actor", "session", id = 1001_u64, relay = 3_u32, method = "live");
            let _s = session.enter();
            tracing::info!(target: "bigbrotr_net::actor", found = 2_u64, level = "fake", "session end");
        });
        assert_eq!(got.len(), 1, "{got:?}");
        let l = &got[0];
        assert_eq!(l["msg"], "session end");
        assert_eq!(l["level"], "info");
        assert_eq!(l["target"], "bigbrotr_net::actor");
        assert_eq!(l["found"], 2);
        assert_eq!(l["epoch.id"], 7);
        assert_eq!(l["session.id"], 1001);
        assert_eq!(l["session.relay"], 3);
        assert_eq!(l["session.method"], "live");
        let ts = l["ts"].as_str().unwrap();
        assert!(ts.len() == 24 && ts.ends_with('Z'), "{ts}");
    }

    // Property: the crates of the workspace log at the chosen level; any other crate never below `warn`, so its
    // debug lines (frames, close reasons) are never written.
    // Source of truth: docs/spec/code.md#logs (no Nostr bytes in logs).
    #[test]
    fn other_crates_stay_at_warn() {
        let got = lines(LevelFilter::TRACE, true, || {
            tracing::debug!(target: "bigbrotr_net::actor", "ours");
            tracing::debug!(target: "tungstenite::protocol", "theirs");
            tracing::warn!(target: "hyper::proto", "theirs, warn");
        });
        let msgs: Vec<&str> = got.iter().map(|l| l["msg"].as_str().unwrap()).collect();
        assert_eq!(msgs, ["ours", "theirs, warn"]);
    }

    // Property: the warning of the resolver for a line of the hosts file that it cannot read is written for a role and
    // not for a command, also with `-v`; its errors and a warning of our own are written for both.
    // Source of truth: the event of `hickory-resolver` (`hosts.rs`), as a hosted runner gave it.
    #[test]
    fn a_command_hides_the_hosts_file() {
        let read = |verbose, role| {
            let got = lines(level(false, verbose, role), role, || {
                tracing::warn!(target: "hickory_resolver::hosts", "could not parse an IP from hosts file ({:?})", "runner.internal");
                tracing::error!(target: "hickory_resolver::hosts", "theirs, error");
                tracing::warn!(target: "bigbrotr::relay", "ours");
            });
            let msgs = got.iter().map(|l| l["msg"].as_str().unwrap().to_owned());
            msgs.collect::<Vec<_>>()
        };
        let hosts = "could not parse an IP from hosts file (\"runner.internal\")";
        assert_eq!(read(0, true), [hosts, "theirs, error", "ours"]);
        assert_eq!(read(0, false), ["theirs, error", "ours"]);
        assert_eq!(read(3, false), ["theirs, error", "ours"]);
    }

    // Property: a command with `-vv` writes each statement that it sends to ClickHouse, with `-v` what the answer cost;
    // a role writes neither at any level. Source of truth: docs/spec/cli.md#output, docs/spec/security.md#logs.
    #[test]
    fn statements_are_for_the_person_who_asked() {
        let read = |verbose, role| {
            let got = lines(level(false, verbose, role), role, || {
                tracing::debug!(target: "bigbrotr_store::reading", rows = 5, "SELECT 1");
                tracing::info!(target: "bigbrotr_store::reading", rows = 5, "an answer is read");
            });
            got.len()
        };
        assert_eq!([0, 1, 2].map(|v| read(v, false)), [0, 1, 2]);
        assert_eq!([0, 1, 9].map(|v| read(v, true)), [0, 0, 0]);
    }

    // Property: a role starts at info and a command at warn; each -v is one level more; -q is errors only.
    // Source of truth: issue #647 (Design), docs/spec/cli.md#output.
    #[test]
    fn levels() {
        assert_eq!(level(false, 0, true), LevelFilter::INFO);
        assert_eq!(level(false, 1, true), LevelFilter::DEBUG);
        assert_eq!(level(false, 0, false), LevelFilter::WARN);
        assert_eq!(level(false, 2, false), LevelFilter::DEBUG);
        assert_eq!(level(false, 9, true), LevelFilter::TRACE);
        assert_eq!(level(true, 0, true), LevelFilter::ERROR);
    }

    // Property: the time is RFC 3339 UTC with milliseconds. Source of truth: `date -u -d @1765703103.042`.
    #[test]
    fn ts_is_rfc3339() {
        let at = UNIX_EPOCH + Duration::from_millis(1_765_703_103_042);
        assert_eq!(ts(at), "2025-12-14T09:05:03.042Z");
    }
}
