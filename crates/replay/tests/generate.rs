//! The event generator against its sources of truth: the full admission of core (`core::parse`, `verify::admit`)
//! and the table `crates/replay/data/corpus-shape.tsv`, which `gates/corpus/kind-sizes` measured on the test corpus
//! with DuckDB.

// clippy.toml allows unwrap and panic in #[test] functions only; the helpers below are test code too.
#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

use std::collections::{HashMap, HashSet};
use std::io::{BufRead, BufReader};
use std::path::{Path, PathBuf};

use bigbrotr_core::verify::admit;
use bigbrotr_core::{KindPolicy, Level};
use bigbrotr_replay::fixtures;
use bigbrotr_replay::generate::{self, Args, SPAN, Shape, UNIT, UNTIL};
use serde_json::Value;

/// A file of its own under the target folder of the integration tests, never /tmp (RAM on the host); removed when
/// the test ends, since the files of one run hold about 500 MB.
struct Out(PathBuf);

impl Drop for Out {
    fn drop(&mut self) {
        let _ = std::fs::remove_file(&self.0);
    }
}

fn out(name: &str) -> Out {
    let file = format!("generate-{}-{name}", std::process::id());
    Out(Path::new(env!("CARGO_TARGET_TMPDIR")).join(file))
}

/// The lines of a written file, decoded as one zstd stream.
fn lines(path: &Path) -> impl Iterator<Item = Vec<u8>> {
    let reader = BufReader::new(zstd::Decoder::new(std::fs::File::open(path).unwrap()).unwrap());
    reader.split(b'\n').map(Result::unwrap)
}

fn generate(events: u64, seed: u64, threads: usize, name: &str) -> Out {
    let path = out(name);
    generate::write(&Shape::corpus().unwrap(), events, seed, threads, &path.0).unwrap();
    path
}

/// Property: the same seed gives the same bytes, whatever the thread count (the default of the CLI, 1, 2, 8), and
/// another seed another file; no `.part` file is left. The file has 3 blocks, the last one short, so 1 thread writes
/// one at a time, 2 threads write two rounds and 8 threads have more places than blocks. Source of truth: byte
/// comparison of the files.
#[test]
fn same_seed_same_file() {
    let n = 33_000;
    let cli = out("seed7-default.jsonl.zst");
    generate::run(&Args {
        events: n,
        seed: 7,
        out: cli.0.clone(),
        threads: None,
    })
    .unwrap();
    let a = std::fs::read(&cli.0).unwrap();
    for threads in [1, 2, 8] {
        let b = generate(n, 7, threads, &format!("seed7-{threads}.jsonl.zst"));
        let b = std::fs::read(&b.0).unwrap();
        assert!(
            a == b,
            "seed 7 with {threads} threads differs from the default thread count"
        );
    }
    let other = generate(n, 8, 8, "seed8.jsonl.zst");
    let other = std::fs::read(&other.0).unwrap();
    assert!(a != other, "seed 8 wrote the file of seed 7");
    assert_eq!(lines(&cli.0).count(), 33_000);
    let mut part = cli.0.clone().into_os_string();
    part.push(".part");
    assert!(!Path::new(&part).exists());
}

/// Property: every line is an event that passes the full admission of core (id computed again, Schnorr signature
/// checked), ids are distinct, also between the two blocks of the file, `created_at` is in the 5 years before
/// `UNTIL`, and the events have many authors: 20,000 draws of 10,000 keys give 8,647 on average, with a standard
/// deviation of 28. Source of truth: `core::parse` and `verify::admit`, which `crates/core/tests/differential.rs`
/// checks against the `nostr` crate; never a check of the generator by itself.
#[test]
fn events_verify() {
    let path = generate(20_000, 3, 8, "verify.jsonl.zst");
    let policy = KindPolicy::all(Level::Full);
    let mut ids = HashSet::new();
    let mut authors = HashSet::new();
    let mut count = 0;
    for line in lines(&path.0) {
        let parsed = bigbrotr_core::parse(&line).unwrap();
        assert_eq!(parsed.extra_keys, 0);
        let r = fixtures::received(line).unwrap();
        // No size limit here: the largest kinds of the corpus pass 512 KiB at p99.9, as the corpus does.
        let admitted = admit(&r, &policy, u32::MAX, |_| None).unwrap();
        let e = admitted.event();
        assert!(
            UNTIL - SPAN < e.created_at && e.created_at <= UNTIL,
            "{}",
            e.created_at
        );
        assert!(ids.insert(e.id), "id twice: {:?}", e.id);
        authors.insert(e.pubkey);
        count += 1;
    }
    assert_eq!(count, 20_000);
    assert!(authors.len() > 8_400, "{} authors", authors.len());
}

/// Property: on 1,000,000 events the count of each kind, the count of events with `nsec1` in content
/// (case-insensitive, as the reference analyses match it) in each kind and in all, are each within 5 standard
/// deviations of their binomial mean, plus 1 for a mean under 1; a kind whose rate is 0 has none; and the content-size
/// quartiles are within 5%. So a kind of the smallest share (0.01%: mean 103) is drawn 52 to 155 times, never 0.
/// Source of truth: `corpus-shape.tsv`, measured on the test corpus by DuckDB (the row `all` for the quartiles), and
/// the binomial law: each event is one draw of its kind by the shares of the table, and one draw of `nsec1` by the
/// rate of the row of its kind.
#[test]
fn shape_matches_table() {
    let n = 1_000_000;
    let path = generate(n, 11, 8, "shape.jsonl.zst");
    let shape = Shape::corpus().unwrap();
    // Per kind: the events, and those with `nsec1`.
    let mut kinds: HashMap<u64, (u64, u64)> = HashMap::new();
    let mut sizes = Vec::with_capacity(1_000_000);
    for line in lines(&path.0) {
        let v: Value = serde_json::from_slice(&line).unwrap();
        let content = v["content"].as_str().unwrap();
        sizes.push(content.len());
        let kind = kinds.entry(v["kind"].as_u64().unwrap()).or_default();
        kind.0 += 1;
        kind.1 += u64::from(content.to_lowercase().contains("nsec1"));
    }
    assert_eq!(sizes.len(), 1_000_000);
    let float = |x: u64| f64::from(u32::try_from(x).unwrap());
    // `got` of `trials` draws, each a success with `p = share / unit`.
    let binomial = |got: u64, trials: u64, share: u64, unit: u64| {
        let p = float(share) / float(unit);
        let mean = float(trials) * p;
        (float(got) - mean).abs() <= 5.0 * (mean * (1.0 - p)).sqrt() + 1.0
    };
    let total: u64 = shape.kinds.iter().map(|r| r.share).sum();
    let smallest = shape.kinds.iter().map(|r| r.share).min().unwrap();
    assert!(
        !binomial(0, n, smallest, total),
        "a kind never drawn passes"
    );
    let mut nsec1 = 0;
    for row in &shape.kinds {
        let kind = row.kind.unwrap().0;
        let (got, with) = kinds.remove(&u64::from(kind)).unwrap_or((0, 0));
        assert!(
            binomial(got, n, row.share, total),
            "kind {kind}: {got} of {n} against {} of {total}",
            row.share
        );
        assert!(
            binomial(with, got, row.nsec1, UNIT) && (row.nsec1 > 0 || with == 0),
            "kind {kind}: nsec1 in {with} of {got} against {} of {UNIT}",
            row.nsec1
        );
        nsec1 += with;
    }
    assert!(kinds.is_empty(), "kinds outside the table: {kinds:?}");
    let rate = shape.all.nsec1;
    assert!(
        binomial(nsec1, n, rate, UNIT),
        "nsec1 {nsec1} of {n} against {rate} of {UNIT}"
    );
    sizes.sort_unstable();
    // p25, p50, p75 are columns 5, 10 and 15 of the sizes (p0, p5, ...); the index of quantile_disc of DuckDB.
    let last = sizes.len() - 1;
    for (name, at, column) in [
        ("p25", last / 4, 5),
        ("p50", last / 2, 10),
        ("p75", last * 3 / 4, 15),
    ] {
        let got = u64::try_from(sizes[at]).unwrap();
        let want = shape.all.sizes[column];
        assert!(
            20 * got.abs_diff(want) <= want,
            "{name}: {got} against {want}"
        );
    }
}

/// Property: a shape with no kind to draw is an error before any file exists, and a write that fails half way
/// (here: the folder of the file is gone) leaves neither the file nor its `.part`. Source of truth: the file
/// system after the call.
#[test]
fn failed_write_leaves_no_file() {
    let mut shape = Shape::corpus().unwrap();
    for row in &mut shape.kinds {
        row.share = 0;
    }
    let path = out("no-share.jsonl.zst");
    assert!(generate::write(&shape, 10, 1, 1, &path.0).is_err());
    assert!(!path.0.exists());
    let gone = out("gone").0.join("x.jsonl.zst");
    assert!(generate::write(&Shape::corpus().unwrap(), 10, 1, 1, &gone).is_err());
    assert!(!gone.exists() && !gone.with_extension("zst.part").exists());
}
