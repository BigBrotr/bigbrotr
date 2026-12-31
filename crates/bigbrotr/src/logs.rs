//! The one log setup of every role and command (docs/spec/code.md#logs, docs/spec/cli.md#output): logs go to stderr,
//! as compact text on a terminal and as JSON lines everywhere else. A JSON line has `ts`, `level`, `msg` and `target`,
//! then the fields of the event in their order, then the fields of each span around it as `<span>.<field>`: `epoch.id`,
//! `session.id`, `session.relay_id`, `session.method`, `job.id`, `request.id`.
//!
//! What a line may hold is the rule of docs/spec/security.md#logs: ids and counts, never a byte that a relay sent. The
//! crates of other projects log at `warn` at most: their debug lines can hold frames and close reasons.

use std::io::Write;
use std::time::SystemTime;

use bigbrotr_core::clock;
use serde::Serializer;
use serde_json::Value;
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
    if crate::caller::stderr_is_terminal() {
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

/// The keys that begin each JSON line, in this order.
const FIXED: [&str; 4] = ["ts", "level", "msg", "target"];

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
struct SpanFields(Fields);

impl<S, W> Layer<S> for JsonLines<W>
where
    S: Subscriber + for<'a> LookupSpan<'a>,
    W: for<'a> MakeWriter<'a> + 'static,
{
    fn on_new_span(&self, attrs: &Attributes<'_>, id: &Id, ctx: Context<'_, S>) {
        let mut fields = Fields::default();
        attrs.record(&mut fields);
        if let Some(span) = ctx.span(id) {
            span.extensions_mut().insert(SpanFields(fields));
        }
    }

    fn on_record(&self, id: &Id, values: &Record<'_>, ctx: Context<'_, S>) {
        if let Some(span) = ctx.span(id)
            && let Some(SpanFields(fields)) = span.extensions_mut().get_mut::<SpanFields>()
        {
            values.record(fields);
        }
    }

    fn on_event(&self, event: &Event<'_>, ctx: Context<'_, S>) {
        let mut fields = Fields::default();
        event.record(&mut fields);
        let message = fields.0.iter().position(|(name, _)| name == "message");
        let msg = message.map_or(Value::from(""), |at| fields.0.remove(at).1);
        // A field of the same name never hides a fixed key.
        fields.0.retain(|(name, _)| !FIXED.contains(&name.as_str()));
        if let Some(scope) = ctx.event_scope(event) {
            for span in scope.from_root() {
                if let Some(SpanFields(of)) = span.extensions().get::<SpanFields>() {
                    for (name, value) in &of.0 {
                        fields.put(format!("{}.{name}", span.name()), value.clone());
                    }
                }
            }
        }
        let meta = event.metadata();
        let fixed = [
            Value::from(ts(clock::now())),
            Value::from(meta.level().as_str().to_ascii_lowercase()),
            msg,
            Value::from(meta.target()),
        ];
        let fields = fields.0.iter().map(|(name, value)| (name.as_str(), value));
        let mut text = Vec::new();
        // Nowhere to report a line that cannot be written: it is lost, the role goes on.
        let _ = serde_json::Serializer::new(&mut text)
            .collect_map(FIXED.into_iter().zip(&fixed).chain(fields));
        text.push(b'\n');
        let _ = self.writer.make_writer().write_all(&text);
    }
}

/// The values of a field set as JSON, in the order of the set: numbers and booleans as such, every other value as its
/// text. A name that comes again takes the new value.
#[derive(Default)]
struct Fields(Vec<(String, Value)>);

impl Fields {
    fn put(&mut self, name: String, value: Value) {
        match self.0.iter_mut().find(|(n, _)| *n == name) {
            Some((_, old)) => *old = value,
            None => self.0.push((name, value)),
        }
    }
}

impl Visit for Fields {
    fn record_f64(&mut self, field: &Field, value: f64) {
        self.put(field.name().into(), Value::from(value));
    }

    fn record_i64(&mut self, field: &Field, value: i64) {
        self.put(field.name().into(), Value::from(value));
    }

    fn record_u64(&mut self, field: &Field, value: u64) {
        self.put(field.name().into(), Value::from(value));
    }

    fn record_bool(&mut self, field: &Field, value: bool) {
        self.put(field.name().into(), Value::from(value));
    }

    fn record_str(&mut self, field: &Field, value: &str) {
        self.put(field.name().into(), Value::from(value));
    }

    fn record_debug(&mut self, field: &Field, value: &dyn std::fmt::Debug) {
        self.put(field.name().into(), Value::String(format!("{value:?}")));
    }
}

/// RFC 3339 in UTC with milliseconds: `2026-12-14T09:05:03.042Z`.
fn ts(at: SystemTime) -> String {
    let ms = unix_ms(at).max(0);
    format!("{}T{}.{:03}Z", day(ms), clock(ms), ms % 1000)
}

#[cfg(test)]
pub(crate) mod tests {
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

    /// Takes the lines of a role on this thread until the guard goes, and gives those there are.
    pub(crate) fn capture() -> (tracing::subscriber::DefaultGuard, impl Fn() -> Vec<Value>) {
        let capture = Capture::default();
        let subscriber = tracing_subscriber::registry()
            .with(filter(LevelFilter::INFO, true))
            .with(JsonLines::new(capture.clone()));
        let lines = move || {
            let text = String::from_utf8(capture.0.lock().unwrap().clone()).unwrap();
            let lines = text.lines().map(|l| serde_json::from_str(l).unwrap());
            lines.collect()
        };
        (tracing::subscriber::set_default(subscriber), lines)
    }

    fn text(level: LevelFilter, role: bool, log: impl FnOnce()) -> String {
        let capture = Capture::default();
        let subscriber = tracing_subscriber::registry()
            .with(filter(level, role))
            .with(JsonLines::new(capture.clone()));
        tracing::subscriber::with_default(subscriber, log);
        String::from_utf8(capture.0.lock().unwrap().clone()).unwrap()
    }

    fn lines(level: LevelFilter, role: bool, log: impl FnOnce()) -> Vec<Value> {
        text(level, role, log)
            .lines()
            .map(|l| serde_json::from_str(l).unwrap())
            .collect()
    }

    // Property: each line of a role and of a command begins with `ts`, `level` in lower case, `msg` and `target`; then
    // come the fields in the order of the event, not of the alphabet, and those of the span, a later value of a span
    // field in the place of the first; a field named like a fixed key is dropped, also in a line with no message.
    // Source of truth: docs/spec/code.md#logs, the lines written here by hand.
    #[test]
    fn line_starts_with_ts_level_msg() {
        for role in [true, false] {
            let got = text(LevelFilter::INFO, role, || {
                let job =
                    tracing::info_span!(target: "bigbrotr", "job", name = "prune", id = 1_u64);
                let _j = job.enter();
                job.record("id", 7_u64);
                tracing::warn!(target: "bigbrotr", zebra = 1_u64, level = "fake", apple = true, "a \"name\"");
                tracing::error!(target: "bigbrotr", ts = 1_u64);
            });
            let rest: Vec<&str> = got
                .lines()
                .map(|l| l.strip_prefix(r#"{"ts":""#).unwrap())
                .map(|l| l.split_at(24).1)
                .collect();
            let want = [
                r#"","level":"warn","msg":"a \"name\"","target":"bigbrotr","zebra":1,"apple":true,"job.name":"prune","job.id":7}"#,
                r#"","level":"error","msg":"","target":"bigbrotr","job.name":"prune","job.id":7}"#,
            ];
            assert_eq!(rest, want, "role: {role}");
        }
    }

    // Property: a line in nested spans carries the fixed keys, its own fields, and each span field as
    // `<span>.<field>` with its JSON type; a field named like a fixed key does not replace it.
    // Source of truth: docs/spec/code.md#logs (the spans and their fields), the keys of issue #647.
    #[test]
    fn spans_are_flat_keys() {
        let got = lines(LevelFilter::INFO, true, || {
            let epoch = tracing::info_span!(target: "bigbrotr_store::writer", "epoch", id = 7_u64);
            let _e = epoch.enter();
            let session = tracing::info_span!(target: "bigbrotr_net::actor", "session", id = 1001_u64, relay_id = 3_u32, method = "live");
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
        assert_eq!(l["session.relay_id"], 3);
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
