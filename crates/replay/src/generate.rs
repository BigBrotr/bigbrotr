//! The event generator (docs/spec/flow.md#event-generator): N valid signed events with the kinds, content sizes and
//! `nsec1` rate of the test corpus, as zstd JSON lines, the same file for the same seed.
//!
//! The shape is `data/corpus-shape.tsv`, written once by `gates/corpus/kind-sizes`. The events come in fixed blocks
//! of `BLOCK`; block `b` draws from its own SplitMix64 stream of `(seed, b)` and is one zstd frame, so the bytes do
//! not depend on the thread count: the threads only change which block is made when. Concatenated zstd frames are
//! one valid zstd stream.

use std::fs::File;
use std::io::{self, BufWriter, Write};
use std::path::{Path, PathBuf};

use bigbrotr_core::Kind;
use secp256k1::Keypair;

use crate::fixtures::{signed, splitmix64};

/// The shape of the test corpus, as `gates/corpus/kind-sizes` wrote it.
const CORPUS_SHAPE: &str = include_str!("../data/corpus-shape.tsv");

/// The quantile points of the size columns of the shape, in millionths: p0, p5 .. p95, p99, p99.9.
const POINTS: [u64; 22] = [
    0, 50_000, 100_000, 150_000, 200_000, 250_000, 300_000, 350_000, 400_000, 450_000, 500_000,
    550_000, 600_000, 650_000, 700_000, 750_000, 800_000, 850_000, 900_000, 950_000, 990_000,
    999_000,
];

/// Shares and rates of the shape are fixed point with 8 decimals.
pub const UNIT: u64 = 100_000_000;

/// Events per block: one zstd frame, one unit of work of a thread.
const BLOCK: u64 = 16_384;

/// The authors: a pool of keys drawn from the seed.
const AUTHORS: u64 = 10_000;

/// `created_at` falls in the 5 years (of 365.25 days) before this second, 2026-06-15T00:00:00Z, the end of the test
/// corpus: a fixed second, never the clock, so the same seed gives the same file on any day.
pub const UNTIL: u64 = 1_781_481_600;
pub const SPAN: u64 = 157_788_000;

/// The characters of the filler of the content: 32, one per 5 bits of a draw. No digit, so the filler never holds
/// `nsec1` by chance; no character that JSON escapes, so the content size is its size in the line too.
const FILLER: &[u8; 32] = b"abcdefghijklmnopqrstuvwxyz    ,.";

/// The bech32 characters of the part of an `nsec1` string after its prefix.
const BECH32: &[u8; 32] = b"qpzry9x8gf2tvdw0s3jn54khce6mua7l";

/// The length of an `nsec1` string: a bech32 secret key.
const NSEC_LEN: usize = 63;

/// One row of the shape: a kind (or `all`), its share and `nsec1` rate (fixed point, `UNIT`), its size quantiles.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Row {
    pub kind: Option<Kind>,
    pub share: u64,
    pub nsec1: u64,
    pub sizes: [u64; 22],
}

/// The parsed shape: the rows of the kinds, and the row `all` over every kept event.
#[derive(Clone, Debug)]
pub struct Shape {
    pub kinds: Vec<Row>,
    pub all: Row,
}

impl Shape {
    /// The shape that the binary carries.
    pub fn corpus() -> io::Result<Shape> {
        Shape::parse(CORPUS_SHAPE)
    }

    /// Lines starting with `#` and the header are skipped. Each row: kind (or `all`), share, nsec1 and the 22 sizes,
    /// tab separated; the sizes do not fall.
    pub fn parse(text: &str) -> io::Result<Shape> {
        let mut kinds = Vec::new();
        let mut all = None;
        for (i, line) in text.lines().enumerate() {
            if line.starts_with('#') || line.starts_with("kind\t") || line.trim().is_empty() {
                continue;
            }
            let row = parse_row(line)
                .ok_or_else(|| bad(format!("corpus shape line {}: {line:?}", i + 1)))?;
            match row.kind {
                None if all.is_none() => all = Some(row),
                None => {
                    return Err(bad(format!(
                        "corpus shape line {}: a second row all",
                        i + 1
                    )));
                }
                Some(_) => kinds.push(row),
            }
        }
        let all = all.ok_or_else(|| bad("corpus shape: no row all".into()))?;
        Ok(Shape { kinds, all })
    }
}

fn parse_row(line: &str) -> Option<Row> {
    let cells: Vec<&str> = line.split('\t').collect();
    let [kind, share, nsec1, sizes @ ..] = cells.as_slice() else {
        return None;
    };
    let kind = match *kind {
        "all" => None,
        k => Some(Kind(k.parse().ok()?)),
    };
    let mut out = [0u64; 22];
    if sizes.len() != out.len() {
        return None;
    }
    for (o, s) in out.iter_mut().zip(sizes) {
        *o = s.parse().ok()?;
    }
    if out.windows(2).any(|w| w[0] > w[1]) {
        return None;
    }
    let (share, nsec1) = (fixed8(share)?, fixed8(nsec1)?);
    (share <= UNIT && nsec1 <= UNIT).then_some(Row {
        kind,
        share,
        nsec1,
        sizes: out,
    })
}

/// `0.12345678` as `12_345_678`: exactly 8 decimals, no float.
fn fixed8(s: &str) -> Option<u64> {
    let (int, frac) = s.split_once('.')?;
    if frac.len() != 8 || !int.bytes().chain(frac.bytes()).all(|b| b.is_ascii_digit()) {
        return None;
    }
    int.parse::<u64>()
        .ok()?
        .checked_mul(UNIT)?
        .checked_add(frac.parse().ok()?)
}

fn bad(text: String) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, text)
}

#[derive(clap::Args, Clone, Debug)]
pub struct Args {
    /// Events to write.
    #[arg(long)]
    pub events: u64,
    /// The seed: the same seed and count give the same file.
    #[arg(long, default_value_t = 0)]
    pub seed: u64,
    /// The file to write (zstd JSON lines); written as `<out>.part`, then renamed.
    #[arg(long, default_value = "events.jsonl.zst")]
    pub out: PathBuf,
    /// Threads; the default is one per core. The file does not depend on it.
    #[arg(long)]
    pub threads: Option<usize>,
}

/// Writes `args.events` events to `args.out` and returns the bytes written.
pub fn run(args: &Args) -> io::Result<u64> {
    let threads = match args.threads {
        Some(0) => return Err(io::Error::new(io::ErrorKind::InvalidInput, "--threads 0")),
        Some(t) => t,
        None => std::thread::available_parallelism().map_or(1, usize::from),
    };
    let shape = Shape::corpus()?;
    write(&shape, args.events, args.seed, threads, &args.out)
}

/// The generator on a given shape: `events` events of `seed` into `out`, made by `threads` threads.
pub fn write(shape: &Shape, events: u64, seed: u64, threads: usize, out: &Path) -> io::Result<u64> {
    let draws = Generator::new(shape, seed)?;
    let mut part = out.as_os_str().to_owned();
    part.push(".part");
    let part = PathBuf::from(part);
    let written = write_part(&draws, events, threads, &part).and_then(|bytes| {
        std::fs::rename(&part, out)?;
        Ok(bytes)
    });
    if written.is_err() {
        // A file that stopped half way must not look like a generated one.
        let _ = std::fs::remove_file(&part);
    }
    written
}

fn write_part(draws: &Generator, events: u64, threads: usize, part: &Path) -> io::Result<u64> {
    let mut file = BufWriter::new(File::create(part)?);
    let blocks = events.div_ceil(BLOCK);
    let step = u64::try_from(threads.max(1)).unwrap_or(1);
    let mut bytes = 0u64;
    let mut first = 0;
    // A round makes `threads` blocks at once and writes them in order: the memory is `threads` blocks.
    while first < blocks {
        let last = blocks.min(first.saturating_add(step));
        let frames: Vec<io::Result<Vec<u8>>> = std::thread::scope(|s| {
            let handles: Vec<_> = (first..last)
                .map(|b| {
                    let n = BLOCK.min(events - b * BLOCK);
                    s.spawn(move || zstd::bulk::compress(&draws.block(b, n), 3))
                })
                .collect();
            handles
                .into_iter()
                .map(|h| {
                    h.join()
                        .unwrap_or_else(|_| Err(io::Error::other("a generator thread panicked")))
                })
                .collect()
        });
        for frame in frames {
            let frame = frame?;
            file.write_all(&frame)?;
            bytes += u64::try_from(frame.len()).unwrap_or(u64::MAX);
        }
        first = last;
    }
    file.into_inner()
        .map_err(io::IntoInnerError::into_error)?
        .sync_all()?;
    Ok(bytes)
}

/// The draws of one seed: the author pool and the cumulative kind weights.
struct Generator {
    seed: u64,
    keys: Vec<Keypair>,
    /// `(upper bound of the cumulative share, kind, row)`: a kind draw `d` in `0 .. total` takes the first bound
    /// above `d`.
    cumulative: Vec<(u64, Kind, Row)>,
    total: u64,
}

impl Generator {
    fn new(shape: &Shape, seed: u64) -> io::Result<Generator> {
        let mut state = seed ^ 0x6b65_7973_6b65_7973; // "keyskeys": the key stream is not the stream of a block
        let mut keys = Vec::new();
        while u64::try_from(keys.len()).unwrap_or(u64::MAX) < AUTHORS {
            let mut secret = [0u8; 32];
            for chunk in secret.chunks_mut(8) {
                chunk.copy_from_slice(&splitmix64(&mut state).to_le_bytes());
            }
            // A draw at or above the group order (about 2^-128) is skipped, not an error.
            if let Ok(key) = Keypair::from_secret_bytes(secret) {
                keys.push(key);
            }
        }
        let mut total = 0u64;
        let mut cumulative = Vec::new();
        for row in shape.kinds.iter().filter(|r| r.share > 0) {
            let Some(kind) = row.kind else { continue };
            total = total
                .checked_add(row.share)
                .ok_or_else(|| bad("corpus shape: shares overflow".into()))?;
            cumulative.push((total, kind, row.clone()));
        }
        if total == 0 {
            return Err(bad("corpus shape: no kind with a share".into()));
        }
        Ok(Generator {
            seed,
            keys,
            cumulative,
            total,
        })
    }

    /// The JSON lines of block `b`, `n` events.
    fn block(&self, b: u64, n: u64) -> Vec<u8> {
        let mut state = self.seed ^ b.wrapping_mul(0xd1b5_4a32_d192_ed03);
        splitmix64(&mut state);
        let mut out = Vec::new();
        for _ in 0..n {
            let draw = splitmix64(&mut state) % self.total;
            let at = self
                .cumulative
                .partition_point(|(bound, ..)| *bound <= draw);
            // draw < total, the last bound: `at` is always a row.
            let Some((_, kind, row)) = self.cumulative.get(at) else {
                break;
            };
            let size = size(&row.sizes, splitmix64(&mut state) % 1_000_000);
            let nsec = splitmix64(&mut state) % UNIT < row.nsec1;
            let content = content(
                &mut state,
                usize::try_from(size).unwrap_or(usize::MAX),
                nsec,
            );
            let key = &self.keys[usize::try_from(splitmix64(&mut state) % AUTHORS).unwrap_or(0)];
            let created_at = UNTIL - splitmix64(&mut state) % SPAN;
            out.extend(signed(key, created_at, *kind, Vec::new(), content).to_json());
            out.push(b'\n');
        }
        out
    }
}

/// The size at quantile `u` (millionths): linear between the two points around it, the top point from p99.9 up.
fn size(sizes: &[u64; 22], u: u64) -> u64 {
    let i = POINTS.partition_point(|p| *p <= u).saturating_sub(1);
    match (POINTS.get(i + 1), sizes.get(i + 1)) {
        (Some(&p_hi), Some(&hi)) => {
            let (p_lo, lo) = (POINTS[i], sizes[i]);
            // In u128: a size near u64::MAX times a step of a million does not overflow; the result is at most hi.
            let step = u128::from(hi - lo) * u128::from(u - p_lo) / u128::from(p_hi - p_lo);
            lo + u64::try_from(step).unwrap_or(hi - lo)
        }
        _ => sizes[i],
    }
}

/// `size` bytes of filler; with `nsec`, an `nsec1` string of up to 63 bytes at a drawn place, and at least `nsec1`
/// when `size` is below 5.
fn content(state: &mut u64, size: usize, nsec: bool) -> String {
    let mut bytes = vec![0u8; size];
    fill(state, &mut bytes, FILLER);
    if nsec {
        let len = size.clamp(5, NSEC_LEN);
        bytes.resize(size.max(len), b' ');
        let room = u64::try_from(bytes.len() - len + 1).unwrap_or(1);
        let at = usize::try_from(splitmix64(state) % room).unwrap_or(0);
        bytes[at..at + 5].copy_from_slice(b"nsec1");
        fill(state, &mut bytes[at + 5..at + len], BECH32);
    }
    // Every byte is ASCII: FILLER, BECH32 and "nsec1".
    String::from_utf8(bytes).unwrap_or_default()
}

/// Each byte of `out` a character of `alphabet`, 5 bits of a draw each, 12 per draw.
fn fill(state: &mut u64, out: &mut [u8], alphabet: &[u8; 32]) {
    for chunk in out.chunks_mut(12) {
        let mut bits = splitmix64(state);
        for b in chunk {
            *b = alphabet[usize::try_from(bits & 31).unwrap_or(0)];
            bits >>= 5;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Property: the size draw hits each point exactly and stays between the points around it. Source of truth:
    /// the points of the table, by hand.
    #[test]
    fn size_interpolates_between_points() {
        let mut sizes = [0u64; 22];
        for (i, s) in sizes.iter_mut().enumerate() {
            *s = u64::try_from(i).unwrap() * 100;
        }
        for (i, p) in POINTS.iter().enumerate() {
            assert_eq!(size(&sizes, *p), sizes[i]);
        }
        assert_eq!(size(&sizes, 25_000), 50);
        assert_eq!(size(&sizes, 999_999), 2_100);
    }

    /// Property: a content holds `nsec1` exactly when asked, has the drawn size (or 5 for a smaller one) and is
    /// ASCII. Source of truth: `str::contains`, `str::len`.
    #[test]
    fn content_has_its_size_and_nsec1_only_when_asked() {
        let mut state = 1;
        for size in [0usize, 1, 4, 5, 6, 62, 63, 64, 1_000] {
            for nsec in [false, true] {
                let c = content(&mut state, size, nsec);
                assert_eq!(c.contains("nsec1"), nsec, "size {size}");
                assert_eq!(c.len(), if nsec { size.max(5) } else { size });
                assert!(c.is_ascii());
            }
        }
    }

    /// Property: a broken shape is an error, never a panic or a silent default. Source of truth: the format rules
    /// of `Shape::parse`.
    #[test]
    fn broken_shapes_are_errors() {
        let sizes = vec!["1"; 22].join("\t");
        let good =
            format!("1\t1.00000000\t0.00000000\t{sizes}\nall\t1.00000000\t0.00000000\t{sizes}\n");
        assert!(Shape::parse(&good).is_ok());
        let falling = format!("{}\t0", vec!["1"; 21].join("\t"));
        for bad in [
            format!("1\t1.00000000\t0.00000000\t{sizes}\n"), // no all
            format!("1\t1.0\t0.00000000\t{sizes}\nall\t1.00000000\t0.00000000\t{sizes}\n"), // 1 decimal
            format!("1\t2.00000000\t0.00000000\t{sizes}\nall\t1.00000000\t0.00000000\t{sizes}\n"), // share above 1
            format!("1\t1.00000000\t0.00000000\t1\t2\nall\t1.00000000\t0.00000000\t{sizes}\n"), // few sizes
            format!("1\t1.00000000\t0.00000000\t{falling}\nall\t1.00000000\t0.00000000\t{sizes}\n"),
            format!(
                "70000\t1.00000000\t0.00000000\t{sizes}\nall\t1.00000000\t0.00000000\t{sizes}\n"
            ),
            format!("{good}all\t1.00000000\t0.00000000\t{sizes}\n"), // two all
        ] {
            assert!(Shape::parse(&bad).is_err(), "{bad}");
        }
    }
}
