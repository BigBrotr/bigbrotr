//! `parquet_pages` (docs/spec/code.md#fuzz): a Parquet file of another maker, before ClickHouse gets it. No panic; the
//! walk over the pages ends; a file that it takes has the same answer again, also from a reader that gives a byte at a
//! time, and a limit of no byte lets no packed page through.
#![no_main]

use std::io::{BufReader, Cursor};

use bigbrotr_jobs::io::import::parquet;
use libfuzzer_sys::fuzz_target;

fuzz_target!(|data: &[u8]| {
    let most = 1 << 20;
    let said = parquet::check(&mut Cursor::new(data), most);
    let slowly = parquet::check(&mut BufReader::with_capacity(1, Cursor::new(data)), most);
    assert_eq!(said, slowly);
    if parquet::check(&mut Cursor::new(data), 0).is_ok() {
        assert_eq!(said, Ok(()));
    }
});
