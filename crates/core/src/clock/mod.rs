//! The clock of the product: every "now" that goes into a row, an answer, a statement or a decision by date is read
//! here, and no statement asks an engine for it. A wait, and the time that a work took, count on `Instant`.

#[cfg(feature = "test-clock")]
mod told;

use std::time::SystemTime;

/// The time of the host. In a test build it is the time that a test tells (`told`).
pub fn now() -> SystemTime {
    #[cfg(feature = "test-clock")]
    if let Some(now) = told::now() {
        return now;
    }
    SystemTime::now()
}

/// `now` in Unix ms.
pub fn now_ms() -> i64 {
    crate::unix_ms(now())
}

/// The time of the host in Unix ms, in a test build too: only for what the machine itself did, as a sleep.
pub fn host_ms() -> i64 {
    crate::unix_ms(SystemTime::now())
}

/// `then`, a time that the host gave to another program, as the start of a session in PostgreSQL, on this clock.
pub fn of_host(then: SystemTime) -> SystemTime {
    #[cfg(feature = "test-clock")]
    if let Some(then) = told::of_host(then) {
        return then;
    }
    then
}
