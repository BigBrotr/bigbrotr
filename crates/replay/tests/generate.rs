//! The event generator against its sources of truth: the full admission of core (`core::parse`, `verify::admit`)
//! and the table `crates/replay/data/corpus-shape.tsv`, which `gates/corpus/kind-sizes` measured on the test corpus
//! with DuckDB.

// clippy.toml allows unwrap and panic in #[test] functions only; the helpers below are test code too.
#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

use std::collections::{HashMap, HashSet};
use std::io::{BufRead, BufReader};
use std::path::{Path, PathBuf};

use bigbrotr_core::permit::{Pool, PoolKind};
use bigbrotr_core::verify::admit;
use bigbrotr_core::{KindPolicy, Level, Method, Received, RelayId, SessionId};
use bigbrotr_replay::generate::{self, Args, SPAN, Shape, UNIT, UNTIL};
use serde_json::Value;

/// A file of its own under the target folder of the integration tests, never /tmp (RAM on the host); removed when
/// the test ends, since the files of one run hold about 800 MB.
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

/// Property: the same seed gives the same bytes, whatever the thread count (the default of the CLI, 1, 8), and
/// another seed another file; no `.part` file is left. Source of truth: byte comparison of the files.
#[test]
fn same_seed_same_file() {
    let n = 100_000;
    let cli = out("seed7-default.jsonl.zst");
    generate::run(&Args {
        events: n,
        seed: 7,
        out: cli.0.clone(),
        threads: None,
    })
    .unwrap();
    let a = std::fs::read(&cli.0).unwrap();
    for threads in [1, 8] {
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
    assert_eq!(lines(&cli.0).count(), 100_000);
    let mut part = cli.0.clone().into_os_string();
    part.push(".part");
    assert!(!Path::new(&part).exists());
}

/// Property: every line is an event that passes the full admission of core (id computed again, Schnorr signature
/// checked), ids are distinct, `created_at` is in the 5 years before `UNTIL`, and the events have many authors.
/// Source of truth: `core::parse` and `verify::admit`, which `crates/core/tests/differential.rs` checks against the
/// `nostr` crate; never a check of the generator by itself.
#[test]
fn events_verify() {
    let path = generate(100_000, 3, 8, "verify.jsonl.zst");
    let policy = KindPolicy::all(Level::Full);
    let mut ids = HashSet::new();
    let mut authors = HashSet::new();
    let mut count = 0;
    for line in lines(&path.0) {
        let parsed = bigbrotr_core::parse(&line).unwrap();
        assert_eq!(parsed.extra_keys, 0);
        let len = u64::try_from(line.len()).unwrap();
        let r = Received {
            relay: RelayId(0),
            session: SessionId(0),
            method: Method::Req,
            raw: line.into(),
            recv_ms: 0,
            permit: Pool::new(len, 0, 0).try_take(PoolKind::Live, len).unwrap(),
        };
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
    assert_eq!(count, 100_000);
    assert!(authors.len() > 9_000, "{} authors", authors.len());
}

/// Property: on 1,000,000 events the share of each kind and the rate of `nsec1` in content (case-insensitive, as
/// the reference analyses match it) are within 1% absolute of the table, and the content-size quartiles within 5%.
/// Source of truth: `corpus-shape.tsv`, measured on the test corpus by DuckDB (the row `all` for the rate and the
/// quartiles).
#[test]
fn shape_matches_table() {
    let n = 1_000_000;
    let path = generate(n, 11, 8, "shape.jsonl.zst");
    let shape = Shape::corpus().unwrap();
    let mut kinds: HashMap<u64, u64> = HashMap::new();
    let mut sizes = Vec::with_capacity(1_000_000);
    let mut nsec1 = 0u64;
    for line in lines(&path.0) {
        let v: Value = serde_json::from_slice(&line).unwrap();
        *kinds.entry(v["kind"].as_u64().unwrap()).or_default() += 1;
        let content = v["content"].as_str().unwrap();
        sizes.push(content.len());
        nsec1 += u64::from(content.to_lowercase().contains("nsec1"));
    }
    assert_eq!(sizes.len(), 1_000_000);
    // Exact integer arithmetic: `got / n` is within `1 / 100` of `want / unit` when
    // `100 * |got * unit - want * n| <= n * unit`.
    let near = |got: u64, want: u64, unit: u64| {
        let (got, want, unit, n) = (
            i128::from(got),
            i128::from(want),
            i128::from(unit),
            i128::from(n),
        );
        100 * (got * unit - want * n).abs() <= n * unit
    };
    let total: u64 = shape.kinds.iter().map(|r| r.share).sum();
    for row in &shape.kinds {
        let got = kinds.remove(&u64::from(row.kind.unwrap().0)).unwrap_or(0);
        assert!(
            near(got, row.share, total),
            "kind {:?}: {got} of {n} against {} of {total}",
            row.kind,
            row.share
        );
    }
    assert!(kinds.is_empty(), "kinds outside the table: {kinds:?}");
    let rate = shape.all.nsec1;
    assert!(
        near(nsec1, rate, UNIT),
        "nsec1 {nsec1} of {n} against {rate} of {UNIT}"
    );
    assert!(
        nsec1 > 0,
        "no nsec1 at all: the reference analyses would find no set"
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
