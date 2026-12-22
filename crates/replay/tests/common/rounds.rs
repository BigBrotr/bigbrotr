//! The rounds and the seed of a random or race test whose round takes a good part of a second, for the test targets
//! of `store` and `net`.

use std::hash::{BuildHasher, RandomState};

/// `gate` rounds in the gate, which runs many times a day, each time with another `seed`; `PROPTEST_CASES` sets
/// another count for a longer run.
pub(crate) fn rounds(gate: u32) -> u32 {
    let set = std::env::var("PROPTEST_CASES").ok();
    set.and_then(|v| v.parse().ok()).unwrap_or(gate)
}

/// Another seed in each run, or `PROPTEST_RNG_SEED` when it is set. It is printed, and the test runner shows the
/// output of a failed test, so the variable repeats the rounds of a failure.
pub(crate) fn seed() -> u64 {
    let set = std::env::var("PROPTEST_RNG_SEED").ok();
    let seed = set
        .and_then(|v| v.parse().ok())
        .unwrap_or_else(|| RandomState::new().hash_one(0));
    eprintln!("PROPTEST_RNG_SEED={seed}");
    seed
}
