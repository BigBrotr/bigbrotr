//! The values of one line of `JSONCompactEachRowWithNamesAndTypes`, read from the bytes that ClickHouse wrote, and
//! written again as JSON, as text and as a CSV cell (docs/spec/cli.md#sql). ClickHouse writes a String as its bytes,
//! so a value that is not UTF-8 comes as bytes that no JSON parser takes; a number comes with every digit that
//! ClickHouse wrote, which an f64 would not keep (a UInt128, a Decimal(38, 9)). So this parser keeps the bytes of a
//! string and the text of a number.

use std::borrow::Cow;
use std::fmt::Write;

/// What the values need of a ClickHouse type: where a FixedString is, and which columns hold numbers.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum Shape {
    /// Bytes of a fixed length: the binary ids of the raw tables.
    Fixed,
    Number,
    List(Box<Shape>),
    Tuple(Vec<Shape>),
    Map(Box<Shape>, Box<Shape>),
    /// A `Variant`: the answer writes a value of it as a value of its own type and does not name that type, so a value
    /// is read by its JSON form: the shape of the one type of the variant that writes a string, an array or an object.
    /// A form that two of its types write is read as `Other`: a FixedString beside a `Date` or a `UUID` is a string.
    Variant {
        string: Box<Shape>,
        array: Box<Shape>,
        object: Box<Shape>,
    },
    /// Any other type, `Dynamic` too: the answer does not name the type of a `Dynamic` value either, so a FixedString
    /// in one is a string.
    Other,
}

impl Shape {
    /// The shape of a type as ClickHouse names it in the types line: `Nullable(FixedString(32))`,
    /// `Array(Tuple(a UInt64, b String))`, `Map(String, UInt64)`.
    pub(crate) fn of(kind: &str) -> Shape {
        let kind = kind.trim();
        if let Some(inner) = wrapped(kind, "Nullable").or_else(|| wrapped(kind, "LowCardinality")) {
            return Shape::of(inner);
        }
        if kind.starts_with("FixedString(") {
            return Shape::Fixed;
        }
        if let Some(inner) = wrapped(kind, "Array") {
            return Shape::List(Box::new(Shape::of(inner)));
        }
        if let Some(inner) = wrapped(kind, "Tuple") {
            return Shape::Tuple(
                arguments(inner)
                    .into_iter()
                    .map(|a| Shape::of(element_type(a)))
                    .collect(),
            );
        }
        if let Some(inner) = wrapped(kind, "Map") {
            return match arguments(inner)[..] {
                [k, v] => Shape::Map(Box::new(Shape::of(k)), Box::new(Shape::of(v))),
                _ => Shape::Other,
            };
        }
        if let Some(inner) = wrapped(kind, "Variant") {
            return Shape::variant(&arguments(inner));
        }
        if ["UInt", "Int", "Float", "BFloat", "Decimal"]
            .iter()
            .any(|p| kind.starts_with(p))
        {
            return Shape::Number;
        }
        Shape::Other
    }

    /// The shape of `Variant(types)`: for each JSON form, the shape of the one type that writes it, else `Other`. A
    /// string comes from a FixedString or from a type of shape `Other` but `Bool`; an array from an `Array` or an
    /// unnamed `Tuple`; an object from a `Map` or a named `Tuple`.
    fn variant(types: &[&str]) -> Shape {
        let one = |writes: &dyn Fn(&str, &Shape) -> bool| {
            let mut of = types
                .iter()
                .map(|t| (*t, Shape::of(t)))
                .filter(|(t, shape)| writes(t, shape));
            match (of.next(), of.next()) {
                (Some((_, shape)), None) => shape,
                _ => Shape::Other,
            }
        };
        let named = |t: &str| {
            wrapped(t, "Tuple").is_some_and(|inner| {
                arguments(inner)
                    .iter()
                    .any(|a| top_level(a).any(|(_, c)| c == ' '))
            })
        };
        Shape::Variant {
            string: Box::new(one(&|t, shape| match shape {
                Shape::Fixed => true,
                Shape::Other => t != "Bool",
                _ => false,
            })),
            array: Box::new(one(&|t, shape| match shape {
                Shape::List(_) => true,
                Shape::Tuple(_) => !named(t),
                _ => false,
            })),
            object: Box::new(one(&|t, shape| match shape {
                Shape::Map(..) => true,
                Shape::Tuple(_) => named(t),
                _ => false,
            })),
        }
    }
}

/// `inner` of `Name(inner)`.
fn wrapped<'a>(kind: &'a str, name: &str) -> Option<&'a str> {
    kind.strip_prefix(name)?
        .strip_prefix('(')?
        .strip_suffix(')')
}

/// The places of `text` outside quotes and parentheses: an `Enum8('a, b(' = 1)` or a
/// `DateTime64(3, 'UTC')` has commas and spaces that separate nothing.
fn top_level(text: &str) -> impl Iterator<Item = (usize, char)> + '_ {
    let (mut depth, mut quote, mut escaped) = (0usize, None, false);
    text.char_indices().filter(move |&(_, c)| {
        if let Some(q) = quote {
            if escaped {
                escaped = false;
            } else if c == '\\' {
                escaped = true;
            } else if c == q {
                quote = None;
            }
            return false;
        }
        match c {
            '\'' | '`' | '"' => quote = Some(c),
            '(' => depth += 1,
            ')' => depth = depth.saturating_sub(1),
            _ => return depth == 0,
        }
        false
    })
}

/// The arguments of a type, split at its top-level commas.
fn arguments(text: &str) -> Vec<&str> {
    let mut out = Vec::new();
    let mut start = 0;
    for (i, _) in top_level(text).filter(|&(_, c)| c == ',') {
        out.push(text[start..i].trim());
        start = i + 1;
    }
    out.push(text[start..].trim());
    out
}

/// The type of a tuple element, `name Type` or `Type`: a top-level space follows the name of a named element; a type
/// has none.
fn element_type(arg: &str) -> &str {
    top_level(arg)
        .find(|&(_, c)| c == ' ')
        .map_or(arg, |(i, _)| arg[i..].trim())
}

/// One value, as ClickHouse wrote it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Cell {
    Null,
    Bool(bool),
    /// The text of the number, every digit as ClickHouse wrote it.
    Number(String),
    /// A string: UTF-8 as it is; a FixedString as the hex of its bytes; any other string that is not UTF-8, or that
    /// starts with `\x`, as `\x` and the hex of its bytes.
    Text(String),
    List(Vec<Cell>),
    /// A named tuple or a map: the keys in their order.
    Object(Vec<(String, Cell)>),
}

impl Cell {
    /// The value as JSON, every character outside printable ASCII as a JSON escape: the same value for a JSON reader,
    /// and bytes that neither a terminal nor the ASCII form of a text for people changes.
    pub(crate) fn json(&self, out: &mut String) {
        match self {
            Cell::Null => out.push_str("null"),
            Cell::Bool(b) => out.push_str(if *b { "true" } else { "false" }),
            Cell::Number(n) => out.push_str(n),
            Cell::Text(s) => json_string(s, out),
            Cell::List(cells) => {
                out.push('[');
                for (i, c) in cells.iter().enumerate() {
                    if i > 0 {
                        out.push(',');
                    }
                    c.json(out);
                }
                out.push(']');
            }
            Cell::Object(pairs) => {
                out.push('{');
                for (i, (k, c)) in pairs.iter().enumerate() {
                    if i > 0 {
                        out.push(',');
                    }
                    json_string(k, out);
                    out.push(':');
                    c.json(out);
                }
                out.push('}');
            }
        }
    }

    /// The text of the value for a table or a CSV file: a string as it is, a number or a boolean as written, a list or
    /// an object as its JSON; `None` is NULL.
    pub fn text(&self) -> Option<Cow<'_, str>> {
        match self {
            Cell::Null => None,
            Cell::Bool(b) => Some(Cow::Borrowed(if *b { "true" } else { "false" })),
            Cell::Number(s) | Cell::Text(s) => Some(Cow::Borrowed(s)),
            Cell::List(_) | Cell::Object(_) => {
                let mut s = String::new();
                self.json(&mut s);
                Some(Cow::Owned(s))
            }
        }
    }

    /// The cell of the value in a CSV file, as ClickHouse writes CSV: NULL is `\N`, a number or a boolean is as
    /// written, all three bare; any other value is the quoted text cell of `csv_text`. So a reader tells NULL from
    /// every text, and a number from the text of its digits.
    pub(crate) fn csv(&self) -> Cow<'_, str> {
        match self {
            Cell::Null => Cow::Borrowed("\\N"),
            Cell::Bool(_) | Cell::Number(_) => self.text().unwrap_or_default(),
            Cell::Text(_) | Cell::List(_) | Cell::Object(_) => {
                Cow::Owned(csv_text(&self.text().unwrap_or_default()))
            }
        }
    }
}

/// A text cell of a CSV file: always in double quotes, its quotes doubled (RFC 4180), as ClickHouse writes a String
/// in CSV. A bare cell is not its text to every reader: ClickHouse and PostgreSQL read an empty bare cell as NULL,
/// and ClickHouse drops the spaces at the ends of a bare cell; a quoted cell is read as written. A text that starts
/// with `=`, `+`, `-`, `@`, a tab or a carriage return gets a leading `'` inside the quotes, so a spreadsheet never
/// reads it as a formula (docs/spec/security.md#output).
pub(crate) fn csv_text(text: &str) -> String {
    let guard = if text.starts_with(['=', '+', '-', '@', '\t', '\r']) {
        "'"
    } else {
        ""
    };
    format!("\"{guard}{}\"", text.replace('"', "\"\""))
}

/// `s` as a JSON string, ASCII only.
pub(crate) fn json_string(s: &str, out: &mut String) {
    out.push('"');
    for c in s.chars() {
        match c {
            '"' => out.push_str("\\\""),
            '\\' => out.push_str("\\\\"),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\t' => out.push_str("\\t"),
            ' '..='~' => out.push(c),
            _ => {
                for unit in c.encode_utf16(&mut [0; 2]) {
                    let _ = write!(out, "\\u{unit:04x}");
                }
            }
        }
    }
    out.push('"');
}

/// One line of rows: a JSON array of one value per shape. `None` when the bytes are not such an array.
pub(crate) fn row(line: &[u8], shapes: &[Shape]) -> Option<Vec<Cell>> {
    let mut p = Parser { b: line, i: 0 };
    let Cell::List(cells) = p.value(&Shape::Tuple(shapes.to_vec()))? else {
        return None;
    };
    p.ws();
    (p.i == line.len() && cells.len() == shapes.len()).then_some(cells)
}

/// A line of strings: the names line and the types line.
pub(crate) fn texts(line: &[u8]) -> Option<Vec<String>> {
    let mut p = Parser { b: line, i: 0 };
    let Cell::List(cells) = p.value(&Shape::List(Box::new(Shape::Other)))? else {
        return None;
    };
    p.ws();
    if p.i != line.len() {
        return None;
    }
    cells
        .into_iter()
        .map(|c| match c {
            Cell::Text(s) => Some(s),
            _ => None,
        })
        .collect()
}

struct Parser<'a> {
    b: &'a [u8],
    i: usize,
}

impl Parser<'_> {
    fn ws(&mut self) {
        while matches!(self.b.get(self.i), Some(b' ' | b'\t' | b'\r' | b'\n')) {
            self.i += 1;
        }
    }

    fn eat(&mut self, c: u8) -> bool {
        self.ws();
        let found = self.b.get(self.i) == Some(&c);
        if found {
            self.i += 1;
        }
        found
    }

    fn word(&mut self, w: &[u8]) -> Option<()> {
        let found = self.b.get(self.i..)?.starts_with(w);
        found.then(|| self.i += w.len())
    }

    /// The value at the cursor, read under `shape`. A value whose JSON does not have the shape of its type is read
    /// as `Other`; a value of a `Variant` under the shape of the type that writes its JSON form.
    fn value(&mut self, shape: &Shape) -> Option<Cell> {
        self.ws();
        let first = *self.b.get(self.i)?;
        let shape = match shape {
            Shape::Variant {
                string,
                array,
                object,
            } => match first {
                b'"' => string,
                b'[' => array,
                b'{' => object,
                _ => &Shape::Other,
            },
            _ => shape,
        };
        match first {
            b'n' => self.word(b"null").map(|()| Cell::Null),
            b't' => self.word(b"true").map(|()| Cell::Bool(true)),
            b'f' => self.word(b"false").map(|()| Cell::Bool(false)),
            b'"' => Some(Cell::Text(text(self.string()?, shape))),
            b'[' => {
                self.i += 1;
                let mut cells = Vec::new();
                if !self.eat(b']') {
                    loop {
                        let inner = match shape {
                            Shape::List(s) => s,
                            Shape::Tuple(t) => t.get(cells.len()).unwrap_or(&Shape::Other),
                            _ => &Shape::Other,
                        };
                        cells.push(self.value(inner)?);
                        if self.eat(b']') {
                            break;
                        }
                        if !self.eat(b',') {
                            return None;
                        }
                    }
                }
                Some(Cell::List(cells))
            }
            b'{' => {
                self.i += 1;
                let mut pairs = Vec::new();
                if !self.eat(b'}') {
                    loop {
                        // A map: its key and value types; a named tuple: the type of each element, in order.
                        let (key, value) = match shape {
                            Shape::Map(k, v) => (&**k, &**v),
                            Shape::Tuple(t) => {
                                (&Shape::Other, t.get(pairs.len()).unwrap_or(&Shape::Other))
                            }
                            _ => (&Shape::Other, &Shape::Other),
                        };
                        self.ws();
                        if self.b.get(self.i) != Some(&b'"') {
                            return None;
                        }
                        let k = text(self.string()?, key);
                        if !self.eat(b':') {
                            return None;
                        }
                        pairs.push((k, self.value(value)?));
                        if self.eat(b'}') {
                            break;
                        }
                        if !self.eat(b',') {
                            return None;
                        }
                    }
                }
                Some(Cell::Object(pairs))
            }
            _ => {
                let start = self.i;
                while matches!(
                    self.b.get(self.i),
                    Some(b'-' | b'+' | b'.' | b'0'..=b'9' | b'e' | b'E')
                ) {
                    self.i += 1;
                }
                let number = std::str::from_utf8(&self.b[start..self.i]).ok()?;
                (!number.is_empty()).then(|| Cell::Number(number.to_owned()))
            }
        }
    }

    /// The bytes of the string at the cursor (its opening quote), its escapes decoded. ClickHouse writes the bytes of
    /// a String as they are and escapes only quotes, backslashes, slashes, controls and the line separators, so the
    /// bytes need not be UTF-8.
    fn string(&mut self) -> Option<Vec<u8>> {
        self.i += 1;
        let mut out = Vec::new();
        loop {
            let c = *self.b.get(self.i)?;
            self.i += 1;
            match c {
                b'"' => return Some(out),
                b'\\' => {
                    let e = *self.b.get(self.i)?;
                    self.i += 1;
                    match e {
                        b'"' | b'\\' | b'/' => out.push(e),
                        b'b' => out.push(0x08),
                        b'f' => out.push(0x0c),
                        b'n' => out.push(b'\n'),
                        b'r' => out.push(b'\r'),
                        b't' => out.push(b'\t'),
                        b'u' => {
                            let high = self.hex4()?;
                            let code = if (0xd800..0xdc00).contains(&high) {
                                self.word(b"\\u")?;
                                let low = self.hex4()?;
                                if !(0xdc00..0xe000).contains(&low) {
                                    return None;
                                }
                                0x10000 + ((high - 0xd800) << 10) + (low - 0xdc00)
                            } else {
                                high
                            };
                            // A lone low surrogate is no character.
                            let c = char::from_u32(code)?;
                            out.extend_from_slice(c.encode_utf8(&mut [0; 4]).as_bytes());
                        }
                        _ => return None,
                    }
                }
                _ => out.push(c),
            }
        }
    }

    fn hex4(&mut self) -> Option<u32> {
        let digits = std::str::from_utf8(self.b.get(self.i..self.i + 4)?).ok()?;
        let unit = u32::from_str_radix(digits, 16).ok()?;
        self.i += 4;
        Some(unit)
    }
}

/// The text of the bytes of a string under `shape`: a FixedString as the hex of its bytes; any other string as it is
/// when it is UTF-8 and does not start with `\x`, else as `\x` and the hex of its bytes. So the text gives the bytes
/// back: the 4-character text `\xff` is `\x5c786666`, the byte 0xff is `\xff`.
fn text(bytes: Vec<u8>, shape: &Shape) -> String {
    if *shape == Shape::Fixed {
        return hex::encode(bytes);
    }
    match String::from_utf8(bytes) {
        Ok(s) if !s.starts_with("\\x") => s,
        Ok(s) => format!("\\x{}", hex::encode(s.into_bytes())),
        Err(e) => format!("\\x{}", hex::encode(e.into_bytes())),
    }
}

#[cfg(test)]
mod tests {
    use super::{Cell, Shape, csv_text, row, texts};

    fn shapes(kinds: &[&str]) -> Vec<Shape> {
        kinds.iter().map(|k| Shape::of(k)).collect()
    }

    fn json(cells: &[Cell]) -> String {
        let mut s = String::new();
        Cell::List(cells.to_vec()).json(&mut s);
        s
    }

    // Property: the shape of a type follows its wrappers and its elements, and a comma or a space inside quotes or
    // parentheses separates nothing. Source of truth: the type names of ClickHouse 26.8 in a types line (`toTypeName`).
    #[test]
    fn shapes_of_types() {
        use Shape::{Fixed, List, Map, Number, Other, Tuple};
        let b = Box::new;
        assert_eq!(Shape::of("Nullable(FixedString(32))"), Fixed);
        assert_eq!(Shape::of("LowCardinality(Nullable(String))"), Other);
        assert_eq!(Shape::of("Array(FixedString(32))"), List(b(Fixed)));
        assert_eq!(
            Shape::of("Tuple(a UInt64, `b c` FixedString(2), DateTime64(3, 'UTC'))"),
            Tuple(vec![Number, Fixed, Other])
        );
        assert_eq!(
            Shape::of("Map(FixedString(1), Array(Decimal(38, 9)))"),
            Map(b(Fixed), b(List(b(Number))))
        );
        assert_eq!(
            Shape::of("Tuple(e Enum8('a, b(' = 1, 'x\\' y' = 2), n Int256)"),
            Tuple(vec![Other, Number])
        );
        assert_eq!(Shape::of("Float64"), Number);
        assert_eq!(Shape::of("String"), Other);
    }

    // Property: a row keeps every digit of a number, decodes each escape, gives a FixedString as the hex of its bytes
    // at any depth, and a string that is not UTF-8 as `\x` and its hex; its JSON is ASCII and reads back as the same
    // values. Source of truth: the bytes that ClickHouse 26.8 writes for these values (checked on the engine of
    // compose.yaml: raw bytes for a String, `\u001B` for a control byte, `\u2028`, `\/`), and RFC 8259.
    #[test]
    fn rows_keep_bytes_and_digits() {
        let kinds = [
            "UInt128",
            "Decimal(38, 9)",
            "String",
            "FixedString(4)",
            "Array(FixedString(2))",
            "Map(FixedString(1), UInt64)",
            "Tuple(a UInt8, b String)",
            "Nullable(String)",
            "String",
            "Array(UInt64)",
        ];
        let mut line =
            br#"[340282366920938463463374607431768211455, 12345678901234567890.123456789, ""#
                .to_vec();
        line.extend_from_slice(
            b"\\u0000\xff\\u001BA\", \"ab\\u0000\\u0000\", [\"x\\u0000\"], {\"k\":2}, ",
        );
        line.extend_from_slice(
            "{\"a\":1,\"b\":\"\\u2028\\/\\\"é😀\"}, null, \"\\ud83d\\ude00\", [1,-2]".as_bytes(),
        );
        line.push(b']');
        let cells = row(&line, &shapes(&kinds)).unwrap();
        assert_eq!(
            cells,
            vec![
                Cell::Number("340282366920938463463374607431768211455".into()),
                Cell::Number("12345678901234567890.123456789".into()),
                Cell::Text("\\x00ff1b41".into()),
                Cell::Text("61620000".into()),
                Cell::List(vec![Cell::Text("7800".into())]),
                Cell::Object(vec![("6b".into(), Cell::Number("2".into()))]),
                Cell::Object(vec![
                    ("a".into(), Cell::Number("1".into())),
                    ("b".into(), Cell::Text("\u{2028}/\"é😀".into())),
                ]),
                Cell::Null,
                Cell::Text("😀".into()),
                Cell::List(vec![Cell::Number("1".into()), Cell::Number("-2".into())]),
            ]
        );
        let text = json(&cells);
        assert!(text.is_ascii(), "{text}");
        assert_eq!(
            text,
            r#"[340282366920938463463374607431768211455,12345678901234567890.123456789,"\\x00ff1b41","61620000",["7800"],{"6b":2},{"a":1,"b":"\u2028/\"\u00e9\ud83d\ude00"},null,"\ud83d\ude00",[1,-2]]"#
        );
        let back: serde_json::Value = serde_json::from_str(&text).unwrap();
        assert_eq!(back[6]["b"], "\u{2028}/\"é😀");
    }

    // Property: a value of a `Variant` is read under the shape of the one type of the variant that writes its JSON
    // form: a FixedString is hex when no other type of it writes a string (a number, a `Bool`, an array, a map do
    // not), an array of FixedStrings and a map of FixedString keys keep their hex, an unnamed tuple is an array and a
    // named one an object. A string that a FixedString and a `Date` can both write, and a value of `Dynamic`, whose
    // type the answer does not name either, are strings. Source of truth: the line that ClickHouse 26.8.59 wrote for
    // these values (checked on the engine of compose.yaml, which sorts the types of a variant), and
    // docs/spec/cli.md#sql.
    #[test]
    fn variant_values_by_their_form() {
        use Shape::{Fixed, List, Map, Number, Other, Tuple};
        let b = Box::new;
        let variant = |string, array, object| Shape::Variant {
            string: b(string),
            array: b(array),
            object: b(object),
        };
        assert_eq!(
            Shape::of("Variant(FixedString(2), UInt64)"),
            variant(Fixed, Other, Other)
        );
        assert_eq!(
            Shape::of("Variant(Bool, FixedString(1))"),
            variant(Fixed, Other, Other)
        );
        assert_eq!(
            Shape::of("Variant(Date, FixedString(10))"),
            variant(Other, Other, Other)
        );
        assert_eq!(
            Shape::of("Variant(Array(FixedString(1)), String)"),
            variant(Other, List(b(Fixed)), Other)
        );
        assert_eq!(
            Shape::of("Variant(Bool, Map(FixedString(1), UInt8))"),
            variant(Other, Other, Map(b(Fixed), b(Number)))
        );
        assert_eq!(
            Shape::of("Variant(Tuple(FixedString(1), UInt8), Tuple(x FixedString(1)))"),
            variant(Other, Tuple(vec![Fixed, Number]), Tuple(vec![Fixed]))
        );
        assert_eq!(Shape::of("Dynamic"), Other);
        let kinds = [
            "Variant(FixedString(2), UInt64)",
            "Variant(FixedString(2), UInt64)",
            "Variant(Date, FixedString(10))",
            "Variant(Array(FixedString(1)), String)",
            "Variant(Bool, Map(FixedString(1), UInt8))",
            "Variant(Bool, FixedString(1))",
            "Dynamic",
            "Variant(Tuple(FixedString(1), UInt8), Tuple(x FixedString(1)))",
        ];
        let line =
            b"[\"\\u0000\xff\", 5, \"2026-01-01\", [\"a\"], {\"k\":1}, \"\xff\", \"ab\", [\"a\",1]]";
        assert_eq!(
            row(line, &shapes(&kinds)),
            Some(vec![
                Cell::Text("00ff".into()),
                Cell::Number("5".into()),
                Cell::Text("2026-01-01".into()),
                Cell::List(vec![Cell::Text("61".into())]),
                Cell::Object(vec![("6b".into(), Cell::Number("1".into()))]),
                Cell::Text("ff".into()),
                Cell::Text("ab".into()),
                Cell::List(vec![Cell::Text("61".into()), Cell::Number("1".into())]),
            ])
        );
    }

    // Property: the text of a string gives its bytes back: a string that is not UTF-8, and a UTF-8 string that starts
    // with `\x`, are `\x` and the hex of all their bytes, so the 4-character text `\xff` and the byte 0xff differ;
    // any other UTF-8 string is itself, a `\x` inside it too. Hostile: a text that looks like the hex form of another.
    // Source of truth: the bytes of each value, and the rule of docs/spec/cli.md#sql.
    #[test]
    fn hex_form_is_one_to_one() {
        let one = shapes(&["String"]);
        let cell = |line: &[u8]| row(line, &one).unwrap().remove(0);
        assert_eq!(cell(b"[\"\xff\"]"), Cell::Text("\\xff".into()));
        assert_eq!(cell(b"[\"\\\\xff\"]"), Cell::Text("\\x5c786666".into()));
        assert_eq!(cell(b"[\"\\\\x\"]"), Cell::Text("\\x5c78".into()));
        assert_eq!(cell(b"[\"a\\\\xff\"]"), Cell::Text("a\\xff".into()));
        assert_eq!(cell(b"[\"\\\\\"]"), Cell::Text("\\".into()));
        assert_eq!(cell(b"[\"x\"]"), Cell::Text("x".into()));
    }

    // Property: bytes that are not one JSON array of one value per column give `None`, never a row. Hostile: a cut
    // line, a cut escape, a lone surrogate, a value too many, a FORMAT CSV line, an object at the top. Source of
    // truth: RFC 8259 and the column count of the types line.
    #[test]
    fn broken_rows_are_none() {
        let two = shapes(&["String", "UInt8"]);
        for line in [
            &b"[\"a\", 1"[..],
            b"[\"a\\u00\", 1]",
            b"[\"\\udc00\", 1]",
            b"[\"\\ud800x\", 1]",
            b"[\"a\", 1, 2]",
            b"[\"a\"]",
            b"a,1",
            b"{\"a\":1}",
            b"[\"a\", 1] x",
            b"[\"a\" 1]",
            b"",
        ] {
            assert_eq!(row(line, &two), None, "{}", String::from_utf8_lossy(line));
        }
        assert_eq!(texts(b"[\"a\", 1]"), None);
        assert_eq!(
            texts("[\"a\",\"b\\u00e9\"]".as_bytes()),
            Some(vec!["a".into(), "bé".into()])
        );
    }

    // Property: a CSV cell never reads as a formula, as NULL or as another text: every text is quoted, the empty one,
    // one with spaces at its ends and `\N` too; NULL is `\N` bare; a number and a boolean are bare and a number keeps
    // its sign; a text that starts with a formula character gets `'` inside its quotes. Source of truth:
    // docs/spec/security.md#output, RFC 4180, and the CSV that ClickHouse 26.8 writes (`SELECT '' FORMAT CSV` is
    // `""`); `csv_reads_back_as_written` reads such a file back on the engine.
    #[test]
    fn csv_cells() {
        assert_eq!(Cell::Null.csv(), "\\N");
        assert_eq!(Cell::Text("\\N".into()).csv(), "\"\\N\"");
        assert_eq!(Cell::Text(String::new()).csv(), "\"\"");
        assert_eq!(Cell::Text("  x  ".into()).csv(), "\"  x  \"");
        assert_eq!(Cell::Text("plain".into()).csv(), "\"plain\"");
        assert_eq!(Cell::Number("-5".into()).csv(), "-5");
        assert_eq!(Cell::Bool(true).csv(), "true");
        assert_eq!(Cell::Text("true".into()).csv(), "\"true\"");
        assert_eq!(Cell::Text("-5".into()).csv(), "\"'-5\"");
        assert_eq!(csv_text("=HYPERLINK(\"x\")"), "\"'=HYPERLINK(\"\"x\"\")\"");
        assert_eq!(
            Cell::List(vec![Cell::Text("a,b".into())]).csv(),
            "\"[\"\"a,b\"\"]\""
        );
        assert_eq!(
            Cell::List(vec![Cell::Text(String::new())]).csv(),
            "\"[\"\"\"\"]\""
        );
    }
}
