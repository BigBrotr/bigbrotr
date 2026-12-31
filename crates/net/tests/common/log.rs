//! The log of a test: the text of every event and span, of any level, that its thread writes. An actor test runs on one
//! thread, so it is the log of its actors and of no parallel test.
//!
//! One subscriber for the process, and not one per test: tracing keeps one interest per callsite for the whole process and
//! asks only the thread that comes first, so a test with no subscriber can switch a line off for another one. The kit
//! installs it before it starts an actor.

// Test code: clippy.toml allows this in #[test] functions only.
#![allow(clippy::expect_used)]

use std::cell::RefCell;
use std::fmt::{self, Write as _};
use std::marker::PhantomData;
use std::sync::Once;

use tracing::field::{Field, Visit};
use tracing::span::{Attributes, Id, Record};
use tracing::{Event, Metadata, Subscriber};

thread_local! {
    static TEXT: RefCell<Option<String>> = const { RefCell::new(None) };
}

pub(crate) fn install() {
    static ONCE: Once = Once::new();
    ONCE.call_once(|| {
        tracing::subscriber::set_global_default(Capture)
            .expect("no other subscriber in a test binary");
    });
}

/// The log of the thread that made it, from then on. It stays on that thread: it is not `Send`.
pub(crate) struct Text(PhantomData<*const ()>);

impl Text {
    pub(crate) fn of_this_thread() -> Self {
        install();
        TEXT.set(Some(String::new()));
        Self(PhantomData)
    }

    pub(crate) fn take(self) -> String {
        TEXT.take().unwrap_or_default()
    }
}

struct Capture;

impl Subscriber for Capture {
    fn enabled(&self, _: &Metadata<'_>) -> bool {
        true
    }

    fn new_span(&self, span: &Attributes<'_>) -> Id {
        keep(|fields| span.record(fields));
        Id::from_u64(1)
    }

    fn record(&self, _: &Id, values: &Record<'_>) {
        keep(|fields| values.record(fields));
    }

    fn record_follows_from(&self, _: &Id, _: &Id) {}

    fn event(&self, event: &Event<'_>) {
        keep(|fields| event.record(fields));
    }

    fn enter(&self, _: &Id) {}

    fn exit(&self, _: &Id) {}
}

fn keep(record: impl FnOnce(&mut Fields<'_>)) {
    TEXT.with_borrow_mut(|text| {
        if let Some(text) = text {
            record(&mut Fields(text));
            text.push('\n');
        }
    });
}

struct Fields<'a>(&'a mut String);

impl Visit for Fields<'_> {
    fn record_str(&mut self, field: &Field, value: &str) {
        let _ = write!(self.0, " {}={value}", field.name());
    }

    fn record_debug(&mut self, field: &Field, value: &dyn fmt::Debug) {
        let _ = write!(self.0, " {}={value:?}", field.name());
    }
}
