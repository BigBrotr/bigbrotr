//! A fill in slices, which is cut where it does not fit (docs/spec/statistics.md#slice-cut). A number of rows bounds no
//! memory: the tags of an event count too, and a stranger writes them.

use std::time::Duration;

use super::place::{self, Target};
use super::slices::Halves;
use super::{Job, Params, Rows, Session, Slice, open, send};
use crate::Error;

/// The bounds of the blocks that a statement of a slice holds: with those of the engine the blocks, not the keys, fill
/// the memory of a small machine (docs/spec/statistics.md#slice-cut, start values).
const BLOCKS: [(&str, &str); 3] = [
    ("min_insert_block_size_rows", "262144"),
    ("min_insert_block_size_bytes", "33554432"),
    ("aggregation_in_order_max_block_bytes", "8000000"),
];

/// The waits before a slice is sent again while the memory of the server is full (start values).
const WAITS: [Duration; 3] = [
    Duration::from_secs(5),
    Duration::from_secs(20),
    Duration::from_secs(60),
];

/// One fill of `target`, sent slice by slice.
#[derive(Clone, Copy, Debug)]
pub struct Sliced<'a> {
    pub target: Target<'a>,
    /// The `INSERT INTO <table>_slice … SELECT` of one slice: every read of `rows` in it names the parameters of its
    /// kind of `Rows`.
    pub sql: &'a str,
    /// The other parameters.
    pub params: Params<'a>,
    pub rows: Rows<'a>,
}

/// Puts the rows of `slice` in the target of `fill`, each once. A statement over its own memory limit is sent again for
/// each half of the slice, down to one event or one relay; when that does not fit alone, the fill fails with
/// `Error::TooLarge`. After any failure the target lacks rows of the slice, and only a new run makes it whole.
///
/// The proof of the lock before `<table>_slice` is made new keeps a run that lost its lock from emptying the one that
/// the run with the lock fills now; the one before the attach keeps its rows out of the tables of that run.
pub async fn sliced(
    job: Job<'_>,
    session: &Session,
    fill: Sliced<'_>,
    slice: Slice,
) -> Result<(), Error> {
    let kind = fill.target.table();
    // The next part is the last one, so the parts of a cut slice go in its place.
    let mut parts = vec![slice];
    let mut waits = WAITS.into_iter();
    while let Some(part) = parts.pop() {
        session.prove().await?;
        place::slice(job.store, fill.target).await?;
        let params = [fill.params, &fill.rows.params(part)].concat();
        let query = BLOCKS.iter().fold(
            open(job.store, fill.sql, &params, kind)?,
            |query, (k, v)| query.with_setting(*k, *v),
        );
        let Err(error) = send(job, session, query, kind).await else {
            session.prove().await?;
            place::add_slice(job.store, fill.target).await?;
            continue;
        };
        match (cause(&error), error) {
            (Cause::Slice, Error::Store(source)) => match fill.rows.halves(job, part).await? {
                Halves::Parts(halves) => parts.extend(halves.into_iter().rev()),
                Halves::One(what) => {
                    return Err(Error::TooLarge {
                        fill: kind,
                        what,
                        source,
                    });
                }
            },
            (Cause::Server, error) => {
                let Some(wait) = waits.next() else {
                    return Err(error);
                };
                tokio::time::sleep(wait).await;
                parts.push(part);
            }
            (_, error) => return Err(error),
        }
    }
    Ok(())
}

/// Why a statement failed.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Cause {
    /// Its slice needs more memory than one statement may take.
    Slice,
    /// The memory of the server or of all statements of the user is full, whatever the slice needs.
    Server,
    Other,
}

/// The engine gives one code to every memory limit, and names the limit in the words after it.
fn cause(error: &Error) -> Cause {
    const CODE: &str = "Code: 241. ";
    const OWN: &str = "DB::Exception: Query memory limit exceeded";
    let Error::Store(bigbrotr_store::Error::ClickHouse {
        source: clickhouse::error::Error::BadResponse(text),
        ..
    }) = error
    else {
        return Cause::Other;
    };
    match text.strip_prefix(CODE) {
        Some(text) if text.starts_with(OWN) => Cause::Slice,
        Some(_) => Cause::Server,
        None => Cause::Other,
    }
}
