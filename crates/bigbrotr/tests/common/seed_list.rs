//! The seed list fixture of the tests (docs/spec/census.md#seeds), so their numbers do not move with each refresh of
//! the shipped list. Its numbers are those of the worked cases of docs/spec/config.md#shares: 1,812 relays, the share
//! of the first line 0.178 and of the first 20, 50, 100 and 300 lines 0.648, 0.754, 0.836 and 0.957 (the test corpus
//! curve, measured on bucket 00), and 1.56 and 2.04 relays per event at 20 and 100 lines; between two of these lines the
//! share and the copies rise by the same step at each line, and no relay serves more alone than the first one. The bytes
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

/// The lines of the curve: the share and the mean relays per event of the first `n` lines, in thousandths and hundredths.
const CURVE: [(usize, usize, usize); 6] = [
    (1, 178, 100),
    (20, 648, 156),
    (50, 754, 180),
    (100, 836, 204),
    (300, 957, 250),
    (RELAYS, 1_000, 300),
];

/// The two numbers of line `n`, with six decimals: the share, and the copies over it.
fn numbers(n: usize) -> (String, String) {
    let after = CURVE
        .iter()
        .position(|(line, ..)| n <= *line)
        .unwrap_or(CURVE.len() - 1);
    let (to, share, mean) = CURVE[after];
    let (from, below, below_mean) = CURVE[after.saturating_sub(1)];
    let (steps, of) = (n - from, (to - from).max(1));
    // Millionths of the share, and of the copies.
    let rise = |from: usize, to: usize| from + (to - from) * steps / of;
    let copies = rise(below * below_mean * 10, share * mean * 10);
    let share = rise(below * 1_000, share * 1_000);
    let mean = (copies * 1_000_000 + share / 2) / share;
    let decimal = |ppm: usize| format!("{}.{:06}", ppm / 1_000_000, ppm % 1_000_000);
    (decimal(share), decimal(mean))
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
