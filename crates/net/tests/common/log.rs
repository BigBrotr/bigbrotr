//! The one subscriber of a test binary: it keeps the `warn` and `error` events of each thread apart, each with its
//! fields as text. An actor test runs on one thread, so the lines of its thread are every line of its actor, and no
//! line of a parallel test.
//!
//! Why not a subscriber per test (`tracing::subscriber::set_default`): tracing-core 0.1.36 keeps one interest per
//! callsite for the whole process, and with one subscriber alive it asks only the thread that is first at the
//! callsite. A parallel test with no subscriber was first at the `warn!` of the actor in 3 of 640 runs under
//! load, and the test that read the lines then got none. The global default answers for every thread, and
//! `common::actor` installs it before it spawns an actor, so no thread reaches a callsite of the actor before it.

// Test code: clippy.toml allows this in #[test] functions only.
#![allow(clippy::expect_used)]

use std::cell::RefCell;
use std::collections::BTreeMap;
use std::fmt;
use std::marker::PhantomData;
use std::sync::Once;

use tracing::field::{Field, Visit};
use tracing::span::{Attributes, Id, Record};
use tracing::{Event, Level, Metadata, Subscriber};

/// One event: its level, its message and its other fields.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct Line {
    pub(crate) level: Level,
    pub(crate) message: String,
    pub(crate) fields: BTreeMap<String, String>,
}

thread_local! {
    static LINES: RefCell<Vec<Line>> = const { RefCell::new(Vec::new()) };
}

/// Makes `Capture` the subscriber of the process; the first call does it, and a call at the same time waits for it.
pub(crate) fn install() {
    static ONCE: Once = Once::new();
    ONCE.call_once(|| {
        tracing::subscriber::set_global_default(Capture)
            .expect("no other subscriber in a test binary");
    });
}

/// The lines of the thread that made it, from then on. It stays on that thread: it is not `Send`.
pub(crate) struct Lines(PhantomData<*const ()>);

impl Lines {
    /// Drops the lines that this thread kept so far: libtest can run a test on the thread of an earlier one.
    pub(crate) fn start() -> Self {
        install();
        LINES.take();
        Self(PhantomData)
    }

    /// The lines kept since the last call.
    pub(crate) fn take(&self) -> Vec<Line> {
        LINES.take()
    }
}

struct Capture;

impl Subscriber for Capture {
    fn enabled(&self, metadata: &Metadata<'_>) -> bool {
        // More verbose levels are greater: WARN and ERROR only.
        *metadata.level() <= Level::WARN
    }

    // Spans are never enabled: they are all below `warn`, and a line here is its own fields only.
    fn new_span(&self, _: &Attributes<'_>) -> Id {
        Id::from_u64(1)
    }

    fn record(&self, _: &Id, _: &Record<'_>) {}

    fn record_follows_from(&self, _: &Id, _: &Id) {}

    fn event(&self, event: &Event<'_>) {
        let mut fields = Fields::default();
        event.record(&mut fields);
        let line = Line {
            level: *event.metadata().level(),
            message: fields.message,
            fields: fields.rest,
        };
        LINES.with_borrow_mut(|lines| lines.push(line));
    }

    fn enter(&self, _: &Id) {}

    fn exit(&self, _: &Id) {}
}

#[derive(Default)]
struct Fields {
    message: String,
    rest: BTreeMap<String, String>,
}

impl Visit for Fields {
    fn record_str(&mut self, field: &Field, value: &str) {
        self.put(field, value.to_owned());
    }

    // Numbers and `%` values come here: their `Debug` is the number, or the `Display` of the value.
    fn record_debug(&mut self, field: &Field, value: &dyn fmt::Debug) {
        self.put(field, format!("{value:?}"));
    }
}

impl Fields {
    fn put(&mut self, field: &Field, value: String) {
        if field.name() == "message" {
            self.message = value;
        } else {
            self.rest.insert(field.name().to_owned(), value);
        }
    }
}
