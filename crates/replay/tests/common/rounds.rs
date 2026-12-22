//! The rounds and the seed of a random or race test whose round takes a good part of a second, for the test targets
//! of `store` and `net`.

use std::hash::{BuildHasher, DefaultHasher, Hash, Hasher, RandomState};

/// `gate` rounds in the gate, which runs many times a day, each time with another `seed`; `PROPTEST_CASES` sets
/// another count for a longer run.
pub(crate) fn rounds(gate: u32) -> u32 {
    let set = std::env::var("PROPTEST_CASES").ok();
    set.and_then(|v| v.parse().ok()).unwrap_or(gate)
}

/// Another seed in each run, or `PROPTEST_RNG_SEED` when it is set. The retry of a failed test is a new process of the
/// same run: the id that nextest gives to a run keeps the seed there, so a defect that the first try found is red
/// twice, never a flaky test. The seed is printed, and the test runner shows the output of a failed test, so the
/// variable repeats the rounds of a failure.
pub(crate) fn seed() -> u64 {
    let set = std::env::var("PROPTEST_RNG_SEED").ok();
    let seed = set.and_then(|v| v.parse().ok()).unwrap_or_else(|| {
        // The keys of `DefaultHasher::new` are fixed, those of `RandomState` are new in each process.
        std::env::var("NEXTEST_RUN_ID").map_or_else(
            |_| RandomState::new().hash_one(0),
            |id| {
                let mut hasher = DefaultHasher::new();
                id.hash(&mut hasher);
                hasher.finish()
            },
        )
    });
    eprintln!("PROPTEST_RNG_SEED={seed}");
    seed
}
