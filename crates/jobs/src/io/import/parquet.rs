//! The pages of a Parquet file of another party, before ClickHouse gets the file (docs/spec/data.md#parquet-pages).
//! ClickHouse 26.8 unpacks a page of zstd or brotli in a loop that ends when it has the bytes that the header of the
//! page names. When the page has fewer, the loop never ends: it holds a core until the server starts again, and neither
//! `KILL QUERY` nor a limit of time ends it. So a file goes to the engine only when each of its zstd pages unpacks to the
//! size that its header names, and never with a page of brotli. Each other codec of the engine gives an error at once.
//!
//! The walk must see the pages that the engine sees, so it takes the bytes of the format as strictly as their writers
//! write them: what the engine could read in another way is refused.

use std::io::{self, BufRead, Read, Seek, SeekFrom};

/// The most bytes of a footer: one of a file of an export has about 2 KB, and one of 1,000 row groups about 3 MB.
pub(super) const FOOTER_MAX: u64 = 4 << 20;
/// The most columns that a footer names, with the lists and the groups that hold some (start value): a file of events of an
/// export has 20. The engine holds the name of each with every name above it: a footer of 4 MB with 520,651 columns, 400
/// inside each other, took 16 s and 416 MB of it, and one of 1,000 columns, 499 inside each other, 0.2 s and 4 MB (measured).
const COLUMNS_MAX: u64 = 1_000;
const MAGIC: &[u8] = b"PAR1";

/// Codecs of a column chunk (`CompressionCodec` of the format).
const BROTLI: u64 = 4;
const ZSTD: u64 = 6;

/// Types of a page (`PageType` of the format).
const DATA: u64 = 0;
const INDEX: u64 = 1;
const DICTIONARY: u64 = 2;
const DATA_V2: u64 = 3;

/// The footer of a Parquet file, and its bytes as a file with no row for the engine: the mark, the footer, its length and
/// the mark. `Err` says why the engine must not get it.
pub(super) fn footer(file: &mut (impl Read + Seek)) -> Result<(Footer, Vec<u8>), String> {
    let bytes = bytes_of_footer(file).map_err(|e| of_disk(&e))?;
    let bytes = bytes.ok_or("it is no Parquet file")?;
    let body = bytes.get(MAGIC.len()..bytes.len() - 8).unwrap_or_default();
    let footer =
        Footer::read(body).map_err(|_| "its footer is not as a writer of Parquet writes it")?;
    if footer.columns > COLUMNS_MAX {
        return Err(format!(
            "it has {} columns, and an import reads a file of at most {COLUMNS_MAX}",
            footer.columns
        ));
    }
    Ok((footer, bytes))
}

fn of_disk(e: &io::Error) -> String {
    format!("cannot be read: {e}")
}

/// `None`: the file is no Parquet file.
fn bytes_of_footer(file: &mut (impl Read + Seek)) -> io::Result<Option<Vec<u8>>> {
    let length = file.seek(SeekFrom::End(0))?;
    let mut end = [0; 8];
    if length < 12 {
        return Ok(None);
    }
    file.seek(SeekFrom::End(-8))?;
    file.read_exact(&mut end)?;
    let (size, mark) = end.split_at(4);
    let size = size.try_into().map_or(0, u32::from_le_bytes);
    let of = u64::from(size) + 8;
    if mark != MAGIC || of > FOOTER_MAX || of + 4 > length {
        return Ok(None);
    }
    file.seek(SeekFrom::End(-of.cast_signed()))?;
    let mut bytes = MAGIC.to_vec();
    file.take(of).read_to_end(&mut bytes)?;
    Ok(Some(bytes))
}

/// Unpacks every page of zstd of the file and holds none; `Err` says why ClickHouse must not get the file. The pages may
/// have `most` bytes together before compression.
pub fn check(file: &mut (impl BufRead + Seek), most: u64) -> Result<(), String> {
    let (chunks, _) = footer(file)?;
    let length = file.seek(SeekFrom::End(0)).map_err(|e| of_disk(&e))?;
    // The engine takes memory by the rows that a group names, before it reads a page and past the limit of its statement.
    if chunks.rows != chunks.of_groups {
        return Err("the rows of its row groups are not together those of the file".to_owned());
    }
    let mut walk = Walk {
        file,
        length,
        free: length,
        most,
        unpacked: 0,
        part: vec![0; 1 << 17],
    };
    for chunk in chunks.chunks {
        let of_early = !chunk.indexed && chunk.dictionary.is_none();
        if chunk.codec == BROTLI {
            return Err("its pages are packed with brotli, which an import does not read: write it with zstd, \
                        snappy, lz4, gzip or no compression"
                .to_owned());
        }
        if chunks.writer == b"parquet-mr" && of_early {
            // The engine reads up to 100 bytes after the pages of such a file.
            return Err("an early version of parquet-mr wrote it, with sizes that are not true: write it again".to_owned());
        }
        // Such a file can name a wrong place of its first data page, and the engine does not use it.
        let starts = chunks.writer != b"DuckDB" || chunk.indexed;
        walk.chunk(&chunk, starts).map_err(|e| match e {
            Wrong::Disk(e) => of_disk(&e),
            Wrong::Said(why) => why,
        })?;
    }
    Ok(())
}

/// The part of a column in a row group that is packed with zstd or brotli.
struct Chunk {
    codec: u64,
    /// The place of the first data page.
    data: u64,
    /// The place of the page of its dictionary, which is before the data pages.
    dictionary: Option<u64>,
    /// The bytes of its pages and of their headers.
    bytes: u64,
    /// Whether the file has an index of its pages.
    indexed: bool,
}

pub(super) struct Footer {
    /// The elements of the schema.
    columns: u64,
    chunks: Vec<Chunk>,
    /// `created_by`: the name of the program that wrote the file.
    writer: Vec<u8>,
    /// The rows of the file.
    rows: u64,
    /// The rows of its row groups together.
    of_groups: u64,
}

impl Footer {
    fn read(bytes: &[u8]) -> io::Result<Footer> {
        let (mut chunks, mut writer) = (Vec::new(), Vec::new());
        let (mut of_file, mut of_groups, mut columns) = (None, 0_u64, 0);
        Thrift::new(bytes, u64::MAX).fields(|file, id, kind| match id {
            3 => {
                of_file = Some(file.number(kind, I64)?);
                Ok(())
            }
            4 => file.list(kind, |group| {
                let (before, mut rows) = (chunks.len(), None);
                group.fields(|group, id, kind| match id {
                    1 => group.list(kind, |column| {
                        chunks.extend(Footer::chunk(column)?);
                        Ok(())
                    }),
                    3 => {
                        rows = Some(group.number(kind, I64)?);
                        Ok(())
                    }
                    4 => group.skip_list(kind, STRUCT),
                    _ => group.skip(kind),
                })?;
                let rows = rows.ok_or_else(malformed)?;
                of_groups = of_groups.checked_add(rows).ok_or_else(malformed)?;
                // The engine passes over a group with no row, whose places can be those of no page.
                if rows == 0 {
                    chunks.truncate(before);
                }
                Ok(())
            }),
            6 => {
                writer = file.text(kind)?;
                Ok(())
            }
            2 => file.list(kind, |column| {
                columns += 1;
                column.fields(|column, _, kind| column.skip(kind))
            }),
            5 | 7 => file.skip_list(kind, STRUCT),
            _ => file.skip(kind),
        })?;
        Ok(Footer {
            columns,
            chunks,
            writer,
            rows: of_file.ok_or_else(malformed)?,
            of_groups,
        })
    }

    /// `None`: a chunk of another codec.
    fn chunk<R: BufRead>(column: &mut Thrift<R>) -> io::Result<Option<Chunk>> {
        let (mut codec, mut data, mut dictionary, mut bytes) = (None, None, None, None);
        let mut indexed = false;
        column.fields(|column, id, kind| match id {
            3 => column.nested(kind, |of, id, kind| {
                let into = match id {
                    4 => &mut codec,
                    7 => &mut bytes,
                    9 => &mut data,
                    11 => &mut dictionary,
                    2 => return of.skip_list(kind, I32),
                    3 => return of.skip_list(kind, BINARY),
                    8 | 13 => return of.skip_list(kind, STRUCT),
                    // The counts of its sizes and the kinds of its shapes.
                    16 | 17 => {
                        return of.nested(kind, |of, _, kind| match kind {
                            LIST => of.skip_list(kind, I64),
                            _ => of.skip(kind),
                        });
                    }
                    _ => return of.skip(kind),
                };
                *into = Some(of.number(kind, if id == 4 { I32 } else { I64 })?);
                Ok(())
            }),
            4 => {
                indexed = true;
                column.skip(kind)
            }
            // The keys of an encrypted column, with a list of texts in them.
            8 => Err(malformed()),
            _ => column.skip(kind),
        })?;
        let codec = codec.unwrap_or_default();
        if ![BROTLI, ZSTD].contains(&codec) {
            return Ok(None);
        }
        Ok(Some(Chunk {
            codec,
            data: data.ok_or_else(malformed)?,
            // Some writers name the place 0, where the mark of the file is, for a chunk with no dictionary.
            dictionary: dictionary.filter(|at| *at != 0),
            bytes: bytes.ok_or_else(malformed)?,
            indexed,
        }))
    }
}

/// The header of a page.
struct Page {
    kind: u64,
    unpacked: u64,
    packed: u64,
    /// Of a data page of format 2: the bytes of its levels, which are first and not packed, and whether the values are.
    levels: u64,
    is_packed: bool,
}

impl Page {
    fn read<R: BufRead>(from: &mut Thrift<R>) -> io::Result<Page> {
        let (mut kind, mut unpacked, mut packed) = (None, None, None);
        let (mut definitions, mut repetitions, mut is_packed) = (None, None, true);
        from.fields(|header, id, of| {
            let into = match id {
                1 => &mut kind,
                2 => &mut unpacked,
                3 => &mut packed,
                8 => {
                    return header.nested(of, |v2, id, of| {
                        let into = match id {
                            5 => &mut definitions,
                            6 => &mut repetitions,
                            7 => {
                                is_packed = of == TRUE;
                                return if [TRUE, FALSE].contains(&of) {
                                    Ok(())
                                } else {
                                    Err(malformed())
                                };
                            }
                            _ => return v2.skip(of),
                        };
                        *into = Some(v2.number(of, I32)?);
                        Ok(())
                    });
                }
                _ => return header.skip(of),
            };
            *into = Some(header.number(of, I32)?);
            Ok(())
        })?;
        let kind = kind.ok_or_else(malformed)?;
        let levels = match kind {
            DATA_V2 => definitions.ok_or_else(malformed)? + repetitions.ok_or_else(malformed)?,
            _ => 0,
        };
        Ok(Page {
            kind,
            unpacked: unpacked.ok_or_else(malformed)?,
            packed: packed.ok_or_else(malformed)?,
            levels,
            is_packed: is_packed || kind != DATA_V2,
        })
    }
}

enum Wrong {
    Disk(io::Error),
    Said(String),
}

impl From<io::Error> for Wrong {
    fn from(e: io::Error) -> Wrong {
        Wrong::Disk(e)
    }
}

struct Walk<'a, F> {
    file: &'a mut F,
    length: u64,
    /// The bytes of the file less those of the chunks so far: with chunks that share bytes, the walk still reads no more
    /// than the file has.
    free: u64,
    most: u64,
    unpacked: u64,
    part: Vec<u8>,
}

impl<F: BufRead + Seek> Walk<'_, F> {
    /// The pages of `chunk`, each from the end of the one before it. `starts`: the first data page is where the footer
    /// says, right after the dictionary.
    fn chunk(&mut self, chunk: &Chunk, starts: bool) -> Result<(), Wrong> {
        let wrong = |why: &str| Err(Wrong::Said(why.to_owned()));
        let mut at = chunk.dictionary.unwrap_or(chunk.data);
        let end = at
            .checked_add(chunk.bytes)
            .filter(|end| *end <= self.length);
        let (Some(end), Some(free)) = (end, self.free.checked_sub(chunk.bytes)) else {
            return wrong(PLACES);
        };
        self.free = free;
        self.file.seek(SeekFrom::Start(at))?;
        let mut data = (chunk.dictionary.is_some() && starts).then_some(chunk.data);
        while at < end {
            let start = at;
            let mut header = Thrift::new(&mut *self.file, end - at);
            let page = match Page::read(&mut header) {
                Ok(page) => page,
                Err(e) if e.raw_os_error().is_some() => return Err(e.into()),
                Err(_) => return Err(at_byte(start, "has no header of a page")),
            };
            at = end - header.left;
            if page.packed > end - at {
                return Err(at_byte(start, "ends after the pages of its column"));
            }
            at += page.packed;
            self.page(&page, start)?;
            // After the first page: the dictionary ends where the data pages start.
            if data.take().is_some_and(|data| data != at) {
                return wrong(PLACES);
            }
        }
        // A dictionary with no byte of its own: the engine would take its length from the two places.
        if data.is_some() {
            return wrong(PLACES);
        }
        Ok(())
    }

    /// Reads the bytes of the page at `start`, after its header.
    fn page(&mut self, page: &Page, start: u64) -> Result<(), Wrong> {
        if ![DATA, INDEX, DICTIONARY, DATA_V2].contains(&page.kind) {
            return Err(at_byte(start, "is of no kind that the format has"));
        }
        let (Some(packed), Some(unpacked)) = (
            page.packed.checked_sub(page.levels),
            page.unpacked.checked_sub(page.levels),
        ) else {
            return Err(at_byte(start, "is smaller than its levels"));
        };
        skip(self.file, page.levels)?;
        // The engine passes over a page of an index, and it unpacks nothing where the header names no byte.
        if page.kind == INDEX || !page.is_packed || unpacked == 0 {
            skip(self.file, packed)?;
            return Ok(());
        }
        self.unpacked += unpacked;
        if self.unpacked > self.most {
            return Err(at_byte(
                start,
                "is after more bytes than an import takes of one file",
            ));
        }
        let mut frame = Read::by_ref(self.file).take(packed);
        match unpacks(&mut frame, unpacked, &mut self.part) {
            Ok(true) => Ok(()),
            Err(e) if e.raw_os_error().is_some() => Err(e.into()),
            Ok(false) | Err(_) => Err(at_byte(
                start,
                &format!("does not unpack to the {unpacked} bytes that its header names"),
            )),
        }
    }
}

const PLACES: &str = "the places and sizes of its columns are not those of one file";

fn at_byte(at: u64, why: &str) -> Wrong {
    Wrong::Said(format!("its page at byte {at} {why}"))
}

fn skip(file: &mut impl Read, bytes: u64) -> Result<(), Wrong> {
    match io::copy(&mut file.take(bytes), &mut io::sink())? {
        n if n == bytes => Ok(()),
        _ => Err(io::Error::from(io::ErrorKind::UnexpectedEof).into()),
    }
}

/// Whether `packed` is one zstd frame and nothing more, of `size` bytes before compression.
fn unpacks(packed: &mut impl BufRead, size: u64, part: &mut [u8]) -> io::Result<bool> {
    let mut frame = zstd::Decoder::with_buffer(packed)?.single_frame();
    let mut left = size;
    loop {
        let n = u64::try_from(frame.read(part)?).unwrap_or(u64::MAX);
        if n == 0 {
            break;
        }
        match left.checked_sub(n) {
            Some(rest) => left = rest,
            None => return Ok(false),
        }
    }
    Ok(left == 0 && frame.finish().fill_buf()?.is_empty())
}

/// The types of a field in the compact protocol of Thrift.
const TRUE: u8 = 1;
const FALSE: u8 = 2;
const I8: u8 = 3;
const I16: u8 = 4;
const I32: u8 = 5;
const I64: u8 = 6;
const DOUBLE: u8 = 7;
const BINARY: u8 = 8;
const LIST: u8 = 9;
const SET: u8 = 10;
const STRUCT: u8 = 12;

/// The most structs and lists inside each other that a field that nobody reads here can have.
const DEPTH: u8 = 16;
/// The longest text that is read and not passed over.
const TEXT: u64 = 64;

fn malformed() -> io::Error {
    io::ErrorKind::InvalidData.into()
}

/// The compact protocol of Thrift, in which the footer and the headers of the pages are. The fields of a struct are in
/// the order of their ids, as every writer has them, so none is there twice.
struct Thrift<R> {
    from: R,
    /// The bytes that it may still take.
    left: u64,
}

impl<R: BufRead> Thrift<R> {
    fn new(from: R, left: u64) -> Thrift<R> {
        Thrift { from, left }
    }

    fn pass(&mut self, bytes: u64) -> io::Result<()> {
        self.left = self.left.checked_sub(bytes).ok_or_else(malformed)?;
        let passed = io::copy(
            &mut Read::by_ref(&mut self.from).take(bytes),
            &mut io::sink(),
        )?;
        if passed == bytes {
            Ok(())
        } else {
            Err(malformed())
        }
    }

    fn byte(&mut self) -> io::Result<u8> {
        self.left = self.left.checked_sub(1).ok_or_else(malformed)?;
        let mut byte = [0];
        self.from.read_exact(&mut byte)?;
        let [byte] = byte;
        Ok(byte)
    }

    fn varint(&mut self) -> io::Result<u64> {
        let mut value = 0;
        for shift in (0..64).step_by(7) {
            let byte = self.byte()?;
            let bits = u64::from(byte & 0x7f);
            if bits << shift >> shift != bits {
                return Err(malformed());
            }
            value |= bits << shift;
            if byte & 0x80 == 0 {
                return Ok(value);
            }
        }
        Err(malformed())
    }

    /// The bytes of a text, or the elements of a list. A reader with 32 bits for it would take a larger one as another.
    fn size(&mut self) -> io::Result<u64> {
        let size = self.varint()?;
        let fits = i32::try_from(size).is_ok();
        fits.then_some(size).ok_or_else(malformed)
    }

    fn signed(&mut self) -> io::Result<i64> {
        let value = self.varint()?;
        Ok((value >> 1).cast_signed() ^ -(value & 1).cast_signed())
    }

    /// A number of the type `want` that is not negative: a size, a place or a value of a closed list.
    fn number(&mut self, kind: u8, want: u8) -> io::Result<u64> {
        let most = if want == I32 {
            i64::from(i32::MAX)
        } else {
            i64::MAX
        };
        match self.signed()? {
            n if kind == want && n <= most => u64::try_from(n).map_err(|_| malformed()),
            _ => Err(malformed()),
        }
    }

    /// A text; empty where it is longer than any that is asked for.
    fn text(&mut self, kind: u8) -> io::Result<Vec<u8>> {
        if kind != BINARY {
            return Err(malformed());
        }
        let bytes = self.size()?;
        let mut text = Vec::new();
        if bytes > TEXT {
            self.pass(bytes)?;
            return Ok(text);
        }
        for _ in 0..bytes {
            text.push(self.byte()?);
        }
        Ok(text)
    }

    /// Reads a struct: `take` reads the value of each field or passes over it.
    fn fields(
        &mut self,
        mut take: impl FnMut(&mut Self, i64, u8) -> io::Result<()>,
    ) -> io::Result<()> {
        let mut last = 0;
        loop {
            let byte = self.byte()?;
            if byte == 0 {
                return Ok(());
            }
            let id = match byte >> 4 {
                0 => self.signed()?,
                more => last + i64::from(more),
            };
            if id <= last || id > i64::from(i16::MAX) {
                return Err(malformed());
            }
            take(self, id, byte & 0x0f)?;
            last = id;
        }
    }

    /// Reads the struct that a field of the type `kind` has.
    fn nested(
        &mut self,
        kind: u8,
        take: impl FnMut(&mut Self, i64, u8) -> io::Result<()>,
    ) -> io::Result<()> {
        if kind != STRUCT {
            return Err(malformed());
        }
        self.fields(take)
    }

    /// The type and the number of the elements of a list.
    fn elements(&mut self) -> io::Result<(u8, u64)> {
        let byte = self.byte()?;
        let n = match byte >> 4 {
            15 => self.size()?,
            n => u64::from(n),
        };
        Ok((byte & 0x0f, n))
    }

    /// Reads a list of structs.
    fn list(
        &mut self,
        kind: u8,
        mut take: impl FnMut(&mut Self) -> io::Result<()>,
    ) -> io::Result<()> {
        if kind != LIST {
            return Err(malformed());
        }
        let (of, n) = self.elements()?;
        if of != STRUCT && n > 0 {
            return Err(malformed());
        }
        (0..n).try_for_each(|_| take(self))
    }

    /// Passes over a list whose elements have the type `want` in the format. The engine reads them as `want` whatever
    /// type the file names, so with another one it would go on at another byte than the walk.
    fn skip_list(&mut self, kind: u8, want: u8) -> io::Result<()> {
        if kind != LIST {
            return Err(malformed());
        }
        let (of, n) = self.elements()?;
        // The numbers of each size have one form.
        let numbers = [of, want].iter().all(|of| [I16, I32, I64].contains(of));
        if of != want && !numbers && n > 0 {
            return Err(malformed());
        }
        (0..n).try_for_each(|_| self.skip_value(want, DEPTH))
    }

    /// Passes over the value of a field that nobody reads here, by the types that the file names. The engine does the same
    /// with a field that the format does not have, or has with another type: some writers keep words of their own there.
    /// Each list that the format has goes to `skip_list`.
    fn skip(&mut self, kind: u8) -> io::Result<()> {
        // The value of a bool is its type.
        if [TRUE, FALSE].contains(&kind) {
            Ok(())
        } else {
            self.skip_value(kind, DEPTH)
        }
    }

    fn skip_value(&mut self, kind: u8, depth: u8) -> io::Result<()> {
        let depth = depth.checked_sub(1).ok_or_else(malformed)?;
        match kind {
            // In a list a bool is a byte.
            TRUE | FALSE | I8 => self.pass(1),
            I16 | I32 | I64 => self.varint().map(drop),
            DOUBLE => self.pass(8),
            BINARY => {
                let bytes = self.size()?;
                self.pass(bytes)
            }
            LIST | SET => {
                let (of, n) = self.elements()?;
                (0..n).try_for_each(|_| self.skip_value(of, depth))
            }
            STRUCT => self.fields(|of, _, kind| match kind {
                TRUE | FALSE => Ok(()),
                _ => of.skip_value(kind, depth),
            }),
            _ => Err(malformed()),
        }
    }
}
