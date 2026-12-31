//! The walk over the pages of a foreign Parquet file (docs/spec/data.md#parquet-pages), with no engine. The files are
//! those that ClickHouse, Arrow, DuckDB and Polars wrote (the seeds of the fuzz target `parquet_pages`), and files that
//! this test writes byte by byte by the format: https://parquet.apache.org/docs/file-format/ and the compact protocol of
//! Thrift.

#![allow(clippy::unwrap_used)]

use std::io::Cursor;
use std::path::{Path, PathBuf};

use bigbrotr_jobs::io::import::parquet;

const MOST: u64 = 1_000_000;

fn says(file: &[u8]) -> Result<(), String> {
    parquet::check(&mut Cursor::new(file), MOST)
}

fn seeds() -> Vec<PathBuf> {
    let folder = Path::new(env!("CARGO_MANIFEST_DIR")).join("fuzz/corpus/parquet_pages");
    let files = std::fs::read_dir(folder).unwrap();
    let files = files.map(|e| e.unwrap().path());
    files
        .filter(|p| p.to_str().unwrap().contains("/seed-"))
        .collect()
}

fn varint(mut n: u64) -> Vec<u8> {
    let mut out = Vec::new();
    loop {
        let low = u8::try_from(n & 0x7f).unwrap();
        n >>= 7;
        if n == 0 {
            out.push(low);
            return out;
        }
        out.push(low | 0x80);
    }
}

fn size(n: usize) -> Vec<u8> {
    varint(u64::try_from(n).unwrap())
}

fn zigzag(n: i64) -> Vec<u8> {
    varint(((n << 1) ^ (n >> 63)).cast_unsigned())
}

/// `file`, a file whose first page is at byte 4 and starts with its type and its size before compression, with `more`
/// bytes added to that size: what one wrong byte of a disk or of a person does.
fn first_page_names(file: &[u8], more: i64) -> (Vec<u8>, i64) {
    let i32_field = 0x15;
    assert_eq!((file[4], file[6]), (i32_field, i32_field));
    let end = 7 + file[7..].iter().position(|b| b & 0x80 == 0).unwrap() + 1;
    let of = file[7..end]
        .iter()
        .rev()
        .fold(0, |n, b| n << 7 | i64::from(b & 0x7f))
        >> 1;
    let size = zigzag(of + more);
    assert_eq!(size.len(), end - 7);
    let file = [&file[..7], &size, &file[end..]].concat();
    (file, of + more)
}

// Property: a file of each writer that people use passes, whatever its format of pages, its dictionaries, its nulls, its
// index and its codecs, also with no row; one with brotli does not, nor one whose page names a byte more or less than it
// has, with the place and the size of that page, nor one whose row group names more rows than the file. Source of truth:
// the files of ClickHouse 26.8, Arrow 25, DuckDB 2.0 and Polars 2, and their first page header by the format.
#[test]
fn pages_of_each_writer() {
    let mut packed = 0;
    for path in seeds() {
        let name = path.file_name().unwrap().to_str().unwrap();
        let file = std::fs::read(&path).unwrap();
        if name.contains("brotli") {
            assert!(
                says(&file).unwrap_err().contains("packed with brotli"),
                "{name}"
            );
        } else if name.contains("endless") {
            assert!(
                says(&file)
                    .unwrap_err()
                    .contains("its page at byte 4 does not unpack"),
                "{name}"
            );
        } else if name.contains("false-rows") {
            assert!(
                says(&file)
                    .unwrap_err()
                    .contains("the rows of its row groups"),
                "{name}"
            );
        } else {
            assert_eq!(says(&file), Ok(()), "{name}");
        }
        // Arrow does not pack a page of nulls alone, so the engine unpacks none.
        let other = ["endless", "no-row", "nulls"];
        if !name.contains("-zstd") || other.iter().any(|of| name.contains(of)) {
            continue;
        }
        packed += 1;
        for more in [-1, 1] {
            let (file, size) = first_page_names(&file, more);
            let said = says(&file).expect_err(name);
            // Of a data page of format 2 the header names the levels too, which are not packed.
            let expected = if file[5] != 6 {
                format!(
                    "its page at byte 4 does not unpack to the {size} bytes that its header names"
                )
            } else {
                "its page at byte 4 does not unpack to the ".to_owned()
            };
            assert!(said.starts_with(&expected), "{name}: {said}");
        }
    }
    assert!(packed >= 7, "{packed}");
}

/// The value of a field.
enum Of {
    I32(i64),
    I64(i64),
    Text(&'static str),
    True,
    False,
    Struct(Vec<u8>),
    Structs(Vec<Vec<u8>>),
    /// A list whose elements have the type that the file names, and their bytes.
    List(u8, Vec<Vec<u8>>),
}

/// A struct of `fields`, each after the one before it by its id.
fn fields(fields: &[(u8, Of)]) -> Vec<u8> {
    let (mut out, mut last) = (Vec::new(), 0);
    for (id, value) in fields {
        let (kind, bytes) = match value {
            Of::True => (1, Vec::new()),
            Of::False => (2, Vec::new()),
            Of::I32(n) => (5, zigzag(*n)),
            Of::I64(n) => (6, zigzag(*n)),
            Of::Text(text) => (8, [size(text.len()), text.as_bytes().to_vec()].concat()),
            Of::Struct(bytes) => (12, bytes.clone()),
            Of::Structs(of) => (9, [vec![0xfc], size(of.len()), of.concat()].concat()),
            Of::List(kind, of) => (9, [vec![0xf0 | kind], size(of.len()), of.concat()].concat()),
        };
        match id.checked_sub(last).filter(|more| (1..16).contains(more)) {
            Some(more) => out.push(more << 4 | kind),
            None => out.extend([vec![kind], zigzag(i64::from(*id))].concat()),
        }
        out.extend(bytes);
        last = *id;
    }
    out.push(0);
    out
}

fn zstd(text: &[u8]) -> Vec<u8> {
    zstd::encode_all(text, 3).unwrap()
}

/// A page of the type `kind` that names `unpacked` bytes, with the bytes `packed`.
fn page(kind: i64, unpacked: i64, packed: &[u8]) -> Vec<u8> {
    let of = i64::try_from(packed.len()).unwrap();
    let header = fields(&[(1, Of::I32(kind)), (2, Of::I32(unpacked)), (3, Of::I32(of))]);
    [&header, packed].concat()
}

/// A data page of format 2 with `levels` and then the values.
fn page_v2(unpacked: i64, levels: &[u8], packed: &[u8], is_packed: Option<Of>) -> Vec<u8> {
    let of = |n: usize| Of::I32(i64::try_from(n).unwrap());
    let mut v2 = vec![(1, Of::I32(1)), (5, of(levels.len())), (6, Of::I32(0))];
    v2.extend(is_packed.map(|is| (7, is)));
    let header = fields(&[
        (1, Of::I32(3)),
        (2, Of::I32(unpacked)),
        (3, of(levels.len() + packed.len())),
        (8, Of::Struct(fields(&v2))),
    ]);
    [&header, levels, packed].concat()
}

/// A chunk of `bytes` bytes of the codec `codec`, with the places of its first data page and of its dictionary.
fn chunk(codec: i64, bytes: usize, data: i64, dictionary: Option<i64>, indexed: bool) -> Vec<u8> {
    let bytes = i64::try_from(bytes).unwrap();
    let mut meta = vec![(4, Of::I32(codec)), (7, Of::I64(bytes)), (9, Of::I64(data))];
    meta.extend(dictionary.map(|at| (11, Of::I64(at))));
    let mut column = vec![(2, Of::I64(0)), (3, Of::Struct(fields(&meta)))];
    column.extend(indexed.then_some((4, Of::I64(4))));
    fields(&column)
}

/// A row group, with its rows.
fn group(chunks: Vec<Vec<u8>>, rows: i64) -> (i64, Vec<u8>) {
    let group = fields(&[
        (1, Of::Structs(chunks)),
        (2, Of::I64(1)),
        (3, Of::I64(rows)),
    ]);
    (rows, group)
}

/// A file with the bytes `body` after its mark, and the rows of its groups.
fn file(body: &[u8], groups: Vec<(i64, Vec<u8>)>, writer: &'static str) -> Vec<u8> {
    let rows = groups.iter().map(|(rows, _)| rows).sum();
    file_of(rows, body, groups, writer)
}

/// A file that names `rows` rows.
fn file_of(rows: i64, body: &[u8], groups: Vec<(i64, Vec<u8>)>, writer: &'static str) -> Vec<u8> {
    let groups = groups.into_iter().map(|(_, group)| group).collect();
    let footer = fields(&[
        (1, Of::I32(2)),
        (3, Of::I64(rows)),
        (4, Of::Structs(groups)),
        (6, Of::Text(writer)),
    ]);
    ended(body, &footer)
}

fn ended(body: &[u8], footer: &[u8]) -> Vec<u8> {
    let size = u32::try_from(footer.len()).unwrap().to_le_bytes();
    [b"PAR1", body, footer, &size[..], b"PAR1"].concat()
}

const ZSTD: i64 = 6;

// Property: the walk takes the pages that the engine would unpack, each from the end of the one before it, and refuses
// what could give the engine another page or another size than the walk saw: places outside the file or used twice, a
// data page that does not follow the dictionary, more than one frame in a page, a number with more bits than its type, a
// field twice. It passes what the engine never unpacks. Source of truth: the bytes written here by the format, and what
// ClickHouse 26.8 does with each (`src/Processors/Formats/Impl/Parquet/Reader.cpp`).
#[test]
fn pages_as_the_engine_goes() {
    let text = b"twelve bytes";
    let dictionary = page(2, 12, &zstd(text));
    let two = [page(0, 12, &zstd(text)), page(0, 12, &zstd(text))].concat();
    let whole = [dictionary.clone(), two.clone()].concat();
    let data = i64::try_from(4 + dictionary.len()).unwrap();
    let of = |body: &[u8], writer| {
        file(
            body,
            vec![group(vec![chunk(ZSTD, body.len(), 4, None, false)], 1)],
            writer,
        )
    };
    let with_dictionary = |at: i64, indexed, writer| {
        let column = chunk(ZSTD, whole.len(), at, Some(4), indexed);
        file(&whole, vec![group(vec![column], 1)], writer)
    };
    let one = |body: &[u8]| of(body, "a writer");
    let places = "the places and sizes of its columns are not those of one file";
    let rows = "the rows of its row groups are not together those of the file";
    let of_rows = |file: i64, groups: &[i64]| {
        let column = chunk(1, two.len(), 4, None, false);
        let groups = groups.iter().map(|rows| group(vec![column.clone()], *rows));
        file_of(file, &two, groups.collect(), "")
    };
    let unpacks = "its page at byte 4 does not unpack to the 12 bytes that its header names";
    let form = "its footer is not as a writer of Parquet writes it";
    let header = "its page at byte 4 has no header of a page";
    let after_both = format!("its page at byte {} has no header of a page", 4 + two.len());
    let levels = b"\x02\x01";
    let twice = [zstd(b"twelve"), zstd(b" bytes")].concat();
    let longer = [zstd(text), vec![0]].concat();
    let short = zstd(text);
    let short = &short[..short.len() - 1];
    let same = chunk(ZSTD, two.len(), 4, None, false);
    let deep = (0..40).fold(vec![0], |of, _| fields(&[(1, Of::Struct(of))]));
    let unsorted = [&[0x15, 0x02][..], &[0x05, 0x02, 0x02], &[0]].concat();
    let wide = {
        let mut bytes = page(0, 12, &zstd(text));
        // The field after the type: 2^32 + 12, which 32 bits hold as 12.
        assert_eq!(bytes[2..4], [0x15, 24]);
        bytes.splice(3..4, varint(((1 << 32) + 12) << 1));
        bytes
    };
    for (name, file, said) in [
        ("two pages", one(&two), Ok(())),
        (
            "a dictionary",
            with_dictionary(data, false, "a writer"),
            Ok(()),
        ),
        (
            "a page of an index",
            one(&[page(1, 99, b"index"), two.clone()].concat()),
            Ok(()),
        ),
        ("no byte named", one(&page(0, 0, b"")), Ok(())),
        (
            "levels",
            one(&page_v2(14, levels, &zstd(text), None)),
            Ok(()),
        ),
        (
            "levels, packed",
            one(&page_v2(14, levels, &zstd(text), Some(Of::True))),
            Ok(()),
        ),
        (
            "not packed",
            one(&page_v2(14, levels, text, Some(Of::False))),
            Ok(()),
        ),
        ("levels alone", one(&page_v2(2, levels, b"", None)), Ok(())),
        ("no page", one(b""), Ok(())),
        (
            "one byte more",
            one(&page(0, 13, &zstd(text))),
            Err("its page at byte 4 does not unpack to the 13 bytes that its header names"),
        ),
        (
            "one byte less",
            one(&page(0, 11, &zstd(text))),
            Err("its page at byte 4 does not unpack to the 11 bytes that its header names"),
        ),
        (
            "levels counted twice",
            one(&page_v2(15, levels, &zstd(text), None)),
            Err("its page at byte 4 does not unpack to the 13 bytes that its header names"),
        ),
        ("no byte", one(&page(0, 12, b"")), Err(unpacks)),
        ("no frame", one(&page(0, 12, text)), Err(unpacks)),
        ("two frames", one(&page(0, 12, &twice)), Err(unpacks)),
        (
            "a byte after the frame",
            one(&page(0, 12, &longer)),
            Err(unpacks),
        ),
        (
            "a frame that ends early",
            one(&page(0, 12, short)),
            Err(unpacks),
        ),
        (
            "more levels than bytes",
            one(&page_v2(1, levels, &zstd(text), None)),
            Err("its page at byte 4 is smaller than its levels"),
        ),
        (
            "an unknown page",
            one(&page(9, 12, &zstd(text))),
            Err("its page at byte 4 is of no kind that the format has"),
        ),
        (
            "a negative size",
            one(&page(0, -1, &zstd(text))),
            Err(header),
        ),
        ("a wide number", one(&wide), Err(header)),
        (
            "a second page of zeros",
            one(&[two.clone(), vec![0]].concat()),
            Err(&after_both),
        ),
        (
            "data inside the dictionary",
            with_dictionary(data - 1, false, "a writer"),
            Err(places),
        ),
        (
            "a dictionary with no byte",
            file(
                &whole,
                vec![group(vec![chunk(ZSTD, 0, data, Some(4), false)], 1)],
                "",
            ),
            Err(places),
        ),
        (
            "an old DuckDB",
            with_dictionary(data - 1, false, "DuckDB"),
            Ok(()),
        ),
        (
            "DuckDB with an index",
            with_dictionary(data - 1, true, "DuckDB"),
            Err(places),
        ),
        (
            "an old parquet-mr",
            of(&two, "parquet-mr"),
            Err(
                "an early version of parquet-mr wrote it, with sizes that are not true: write it again",
            ),
        ),
        (
            "parquet-mr with a dictionary",
            with_dictionary(data, false, "parquet-mr"),
            Ok(()),
        ),
        (
            "one place in many groups",
            file(&two, vec![group(vec![same.clone()], 1); 9], ""),
            Err(places),
        ),
        (
            "a group with no row",
            file(
                &two,
                vec![group(vec![same.clone()], 0), group(vec![same], 1)],
                "",
            ),
            Ok(()),
        ),
        (
            "after the file",
            file(
                &two,
                vec![group(vec![chunk(ZSTD, 5_000, 4, None, false)], 1)],
                "",
            ),
            Err(places),
        ),
        (
            "the largest place",
            file(
                &two,
                vec![group(vec![chunk(ZSTD, 9, i64::MAX, None, false)], 1)],
                "",
            ),
            Err(places),
        ),
        (
            "a chunk that ends in a page",
            file(
                &two,
                vec![group(vec![chunk(ZSTD, 20, 4, None, false)], 1)],
                "",
            ),
            Err("its page at byte 4 ends after the pages of its column"),
        ),
        (
            "another codec",
            file(
                &two,
                vec![group(vec![chunk(1, 5_000, 4, None, false)], 1)],
                "",
            ),
            Ok(()),
        ),
        (
            "brotli",
            file(
                &two,
                vec![group(vec![chunk(4, two.len(), 4, None, false)], 1)],
                "",
            ),
            Err(
                "its pages are packed with brotli, which an import does not read: write it with zstd, snappy, lz4, gzip or \
             no compression",
            ),
        ),
        ("the rows of two groups", of_rows(5, &[2, 0, 3]), Ok(())),
        ("no group", of_rows(0, &[]), Ok(())),
        ("a row more", of_rows(5, &[2, 4]), Err(rows)),
        ("a row less", of_rows(5, &[2, 2]), Err(rows)),
        ("a group with every row", of_rows(5, &[i64::MAX]), Err(rows)),
        (
            "more rows than a number holds",
            of_rows(0, &[i64::MAX, i64::MAX, 2]),
            Err(form),
        ),
        (
            "a group with less than no row",
            of_rows(5, &[6, -1]),
            Err(form),
        ),
        ("deep", ended(b"", &deep), Err(form)),
        ("a field twice", ended(b"", &unsorted), Err(form)),
        ("half a footer", ended(b"", &[0x19]), Err(form)),
        (
            "no mark",
            b"PAR1 no file PAR2".to_vec(),
            Err("it is no Parquet file"),
        ),
        ("empty", Vec::new(), Err("it is no Parquet file")),
    ] {
        assert_eq!(says(&file), said.map_err(str::to_owned), "{name}");
    }

    // The limit is of all pages together, and holds before a page is unpacked.
    let walked = |most| parquet::check(&mut Cursor::new(one(&two)), most);
    assert_eq!(walked(24), Ok(()));
    let why = "is after more bytes than an import takes of one file";
    assert!(walked(23).unwrap_err().ends_with(why));
}

// Property: a list whose elements have another type than the format gives them is refused, wherever it stands. The engine
// reads them as the format says and the file as it names them, so a text in place of a number is more fields for the one
// and nothing for the other: with it a file showed the walk no zstd and the engine an endless page. The lists as writers
// write them pass, also with no element. Source of truth: the lists of `parquet.thrift` of the format.
#[test]
fn lists_as_the_engine_reads_them() {
    const NUMBER: u8 = 5;
    const LONG: u8 = 6;
    const TEXT: u8 = 8;
    const STRUCT: u8 = 12;
    let text = |t: &str| [size(t.len()), t.as_bytes().to_vec()].concat();
    let body = page(0, 12, &zstd(b"twelve bytes"));
    let bytes = i64::try_from(body.len()).unwrap();
    // The lists of the footer, of a row group, and of a column: its encodings, its path, its words, the counts of its
    // pages, and the numbers in the struct of its sizes.
    type Lists = [Option<(u8, Vec<Vec<u8>>)>; 7];
    let of = |lists: Lists, encrypted: bool| {
        let [schema, sorting, encodings, path, words, pages, sizes] =
            lists.map(|list| list.map(|(kind, of)| Of::List(kind, of)));
        let optional = |id: u8, of: Option<Of>| of.map(|of| (id, of));
        let meta: Vec<(u8, Of)> = [
            optional(2, encodings),
            optional(3, path),
            Some((4, Of::I32(ZSTD))),
            Some((7, Of::I64(bytes))),
            optional(8, words),
            Some((9, Of::I64(4))),
            optional(13, pages),
            optional(16, sizes.map(|of| Of::Struct(fields(&[(2, of)])))),
        ]
        .into_iter()
        .flatten()
        .collect();
        let mut column = vec![(2, Of::I64(0)), (3, Of::Struct(fields(&meta)))];
        column.extend(encrypted.then(|| (8, Of::Struct(vec![0]))));
        let mut group = vec![(1, Of::Structs(vec![fields(&column)])), (3, Of::I64(1))];
        group.extend(optional(4, sorting));
        let mut footer = vec![(1, Of::I32(2))];
        footer.extend(optional(2, schema));
        footer.extend([(3, Of::I64(1)), (4, Of::Structs(vec![fields(&group)]))]);
        ended(&body, &fields(&footer))
    };
    let number = || vec![zigzag(3), zigzag(0)];
    let as_written = || -> Lists {
        [
            Some((STRUCT, vec![vec![0]])),
            Some((STRUCT, vec![vec![0]])),
            Some((NUMBER, number())),
            Some((TEXT, vec![text("content")])),
            Some((STRUCT, vec![vec![0]])),
            Some((STRUCT, vec![vec![0]])),
            Some((LONG, number())),
        ]
    };
    assert_eq!(says(&of(as_written(), false)), Ok(()));
    assert_eq!(says(&of([const { None }; 7], false)), Ok(()));
    let empty = as_written().map(|list| list.map(|(kind, _)| (kind, Vec::new())));
    assert_eq!(says(&of(empty, false)), Ok(()));

    let form = Err("its footer is not as a writer of Parquet writes it".to_owned());
    for n in 0..7 {
        for kind in [3, NUMBER, TEXT, STRUCT] {
            let mut lists = as_written();
            let right = lists[n].as_ref().unwrap().0;
            if kind == right || (kind, right) == (NUMBER, LONG) {
                continue;
            }
            let element = match kind {
                TEXT => text("more fields"),
                STRUCT => vec![0],
                _ => vec![2],
            };
            lists[n] = Some((kind, vec![element]));
            assert_eq!(says(&of(lists, false)), form, "list {n} of the type {kind}");
        }
    }
    assert_eq!(says(&of(as_written(), true)), form, "an encrypted column");
}

// Property: a list in a field that the format does not have, or has with another type, is passed over by the types that
// the file names, and what comes after it is walked. Source of truth: `dict-page-offset-zero.parquet` of the project
// apache/parquet-testing, of which ClickHouse reads the 39 rows: its writer (Dremio) keeps the headers of the pages in
// the field 15 of a column, as a list of structs, where the format has a number.
#[test]
fn lists_of_a_writer_of_its_own() {
    let good = page(0, 12, &zstd(b"twelve bytes"));
    let endless = page(0, 13, &zstd(b"twelve bytes"));
    let bytes = |page: &[u8]| i64::try_from(page.len()).unwrap();
    let column = |page: &[u8], at: i64, own: Option<(u8, Of)>| {
        let mut meta = vec![
            (4, Of::I32(ZSTD)),
            (7, Of::I64(bytes(page))),
            (9, Of::I64(at)),
        ];
        meta.extend(own);
        fields(&[(2, Of::I64(0)), (3, Of::Struct(fields(&meta)))])
    };
    let text = |t: &str| [size(t.len()), t.as_bytes().to_vec()].concat();
    let header = || fields(&[(1, Of::Struct(fields(&[(1, Of::I32(0))]))), (2, Of::I64(4))]);
    let own = || {
        [
            (15, Of::List(12, vec![header(), header()])),
            (14, Of::List(8, vec![text("a"), text("")])),
            (18, Of::List(1, vec![vec![1], vec![2]])),
            (30, Of::Struct(fields(&[(1, Of::List(12, vec![header()]))]))),
        ]
    };
    for n in 0..own().len() {
        let of = |second: &[u8]| {
            let [first, more] = [&good[..], second].map(<[u8]>::to_vec);
            let columns = vec![
                column(&first, 4, own().into_iter().nth(n)),
                column(&more, 4 + bytes(&first), None),
            ];
            file(&[first, more].concat(), vec![group(columns, 1)], "")
        };
        assert_eq!(says(&of(&good)), Ok(()), "field {n}");
        let why = says(&of(&endless)).unwrap_err();
        assert!(
            why.ends_with("does not unpack to the 13 bytes that its header names"),
            "field {n}: {why}"
        );
    }
}
