//! The seed list fixture of the tests (docs/spec/census.md#seeds), so their numbers do not move with each refresh of
//! the shipped list. Its numbers are those of the worked cases of docs/spec/config.md#shares: 1,812 relays, the share
//! of the first line 0.178 and of the first 20, 50, 100 and 300 lines 0.648, 0.754, 0.836 and 0.957 (the test corpus
//! curve, measured on bucket 00). The curve has points at those lines only, so a line between two points carries the
//! share of the next point: an upper bound, as the worked cases read it ("so the example names seeds:20"). The bytes
//! are those of the default levels in the table of docs/spec/deploy.md#sizing, shared by the kind groups as measured on
//! 523,848 events of bucket 00, and those of the text are measured on 647,568 events of it
//! (docs/spec/config.md#search-cost).
//! A file of the process tests (`super::seeds`) and of the unit tests of `config check` (`tests/config/check.rs`).

/// The relays of `"discovered"` in the worked cases.
pub(crate) const RELAYS: usize = 1812;

/// The URL of line `n` (1-based).
pub(crate) fn seed_url(n: usize) -> String {
    format!("wss://seed{n}.example.net")
}

/// The share and the mean relays per event of the first `n` lines.
fn numbers(n: usize) -> (&'static str, &'static str) {
    match n {
        1 => ("0.178", "1"),
        2..=20 => ("0.648", "1.56"),
        21..=50 => ("0.754", "1.8"),
        51..=100 => ("0.836", "2.04"),
        101..=300 => ("0.957", "2.5"),
        _ => ("1", "3"),
    }
}

/// The text of the fixture at a network rate of `rate` events a day.
pub(crate) fn text(rate: u64) -> String {
    let mut text = format!(
        "# date: 2027-01-20\n# staging: fixture\n# criteria: fixture\n# window: 2027-01-19T12:00Z/2027-01-19T18:30Z\n\
         # network_rate: {rate}\n# relays_per_event: 9.69\n# nip77_share: 0.41 0.72\n# bytes: encrypted 0.098 169 0\n# bytes: app 0.026 2070 1480\n\
         # bytes: social 0.764 220 0\n# bytes: other 0.112 390 60\n# bytes: total 1 481\n\
         # text: 143 42\n# text_all: 311 121\n"
    );
    for n in 1..=RELAYS {
        let (share, mean) = numbers(n);
        text.push_str(&format!("{}  # {share} {mean}\n", seed_url(n)));
    }
    text
}
