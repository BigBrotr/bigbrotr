//! The reference of the `bb.*` views, made from their comments and from the list `bb.help`: the text of `bigbrotr schema
//! docs` and of the committed file `migrations/clickhouse/SCHEMA.md` (docs/spec/api.md#sql-views,
//! docs/spec/code.md#migrations). The comments and the list are the only schema text.

use super::lock::SchemaLock;
use super::{Mode, Target, migrate};
use crate::ops::doctor::Schemas;
use crate::{Error, Store, ch_error};

/// One `bb.*` view as the engine holds it, with the names in its text as the migration wrote them.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct View {
    /// The name after `bb.`.
    pub name: String,
    pub comment: String,
    /// Its row of `bb.help`; none for a view that the list does not name.
    pub help: Option<Help>,
    /// The columns that the view declares; none when its `CREATE` text has no column list that this reads.
    pub columns: Vec<ViewColumn>,
}

/// A row of `bb.help`, with the names as the migration wrote them.
#[derive(Clone, Debug, PartialEq, Eq, clickhouse::Row, serde::Deserialize)]
pub struct Help {
    /// The view, with `bb.`.
    pub view: String,
    pub family: String,
    /// The parameters of a lookup view with their types; none for a view that takes none.
    pub parameters: Option<String>,
    pub answers: String,
    pub cost: String,
    pub example: String,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ViewColumn {
    pub name: String,
    pub ty: String,
    pub comment: String,
}

/// The text of `SCHEMA.md`, from the database of `store`.
pub async fn docs(store: &Store) -> Result<String, Error> {
    Ok(render(&views(store).await?))
}

/// Every view of `bb`, in name order. It holds the schema lock in shared mode while it reads, so a `migrate` applies
/// before or after the read, never during it; under the lock a schema that is not the one of this binary is refused
/// as in every command: one that a migration left half done is behind (`Error::Behind`). The user of the store needs
/// only the grants of `reader`; a user that cannot see a view of the files gets the refusal of the engine.
pub async fn views(store: &Store) -> Result<Vec<View>, Error> {
    let lock = SchemaLock::read(store, "schema docs").await?;
    let read = async {
        let pending = migrate(store, Mode::Check).await?;
        let details: Vec<String> = Schemas::of(&pending)
            .findings()
            .into_iter()
            .map(|f| f.detail)
            .collect();
        if !details.is_empty() {
            return Err(Error::Behind { details });
        }
        read_views(store).await
    }
    .await;
    let released = lock.release().await;
    let views = read?;
    released?;
    Ok(views)
}

/// A row of `system.tables` for one view.
#[derive(clickhouse::Row, serde::Deserialize)]
struct Listed {
    name: String,
    comment: String,
    create_table_query: String,
}

async fn read_views(store: &Store) -> Result<Vec<View>, Error> {
    let ch = store.clickhouse();
    let target = Target::of(ch).await?;
    let (database, prefix) = target.views();
    // `system.columns` has no row for the columns of a parametric view, so every view takes its columns from its
    // `CREATE` text, which the engine writes in one form.
    let rows: Vec<Listed> = ch
        .query(
            "SELECT name, comment, create_table_query FROM system.tables \
             WHERE database = ? AND engine = 'View' AND startsWith(name, ?)",
        )
        .bind(database)
        .bind(prefix)
        .fetch_all()
        .await
        .map_err(ch_error("read the views of bb"))?;
    let mut views: Vec<View> = rows
        .into_iter()
        .map(|v| View {
            name: v.name[prefix.len()..].to_owned(),
            comment: target.written(&v.comment),
            help: None,
            columns: declared(&v.create_table_query)
                .unwrap_or_default()
                .into_iter()
                .map(|c| ViewColumn {
                    comment: target.written(&c.comment),
                    ..c
                })
                .collect(),
        })
        .collect();
    views.sort_by(|a, b| a.name.cmp(&b.name));
    // A user without the grants of reader on bb sees fewer views or none, and system.tables says nothing of it. The
    // engine says it when asked for a view that the files of this binary made.
    for name in made() {
        if !views.iter().any(|v| v.name == name) {
            ch.query(&format!("SHOW CREATE TABLE `{database}`.`{prefix}{name}`"))
                .fetch_one::<String>()
                .await
                .map_err(ch_error(format!("read the view bb.{name}")))?;
        }
    }
    let help: Vec<Help> = ch
        .query(&target.statement(
            "SELECT view, toString(family) AS family, parameters, answers, cost, example FROM bb.help",
        ))
        .fetch_all()
        .await
        .map_err(ch_error("read the list bb.help"))?;
    for h in help {
        let h = Help {
            view: target.written(&h.view),
            answers: target.written(&h.answers),
            cost: target.written(&h.cost),
            example: target.written(&h.example),
            ..h
        };
        if let Some(v) = views
            .iter_mut()
            .find(|v| h.view == format!("bb.{}", v.name))
        {
            v.help = Some(h);
        }
    }
    Ok(views)
}

/// The views of `bb` that the ClickHouse files of this binary make and do not drop, in name order.
fn made() -> Vec<String> {
    let mut names = std::collections::BTreeSet::new();
    for m in super::list(crate::Engine::ClickHouse) {
        for statement in super::statements(m.sql) {
            for (head, keep) in [
                ("CREATE OR REPLACE VIEW bb.", true),
                ("CREATE VIEW bb.", true),
                ("DROP VIEW IF EXISTS bb.", false),
                ("DROP VIEW bb.", false),
            ] {
                if let Some(at) = statement.find(head) {
                    let name: String = statement[at + head.len()..]
                        .chars()
                        .take_while(|c| c.is_ascii_alphanumeric() || *c == '_')
                        .collect();
                    if keep {
                        names.insert(name);
                    } else {
                        names.remove(&name);
                    }
                }
            }
        }
    }
    names.into_iter().collect()
}

/// The columns of a `CREATE VIEW` text as the engine writes it: `` CREATE VIEW db.name (`c` Type COMMENT 'text', …) ``.
/// An empty list when the text has none (a parametric view that declares no column); `None` when the text is not of
/// that form.
pub fn declared(create: &str) -> Option<Vec<ViewColumn>> {
    let mut c = Cursor {
        text: create,
        at: 0,
    };
    if !c.eat("CREATE VIEW ") {
        return None;
    }
    c.ident()?;
    if c.eat(".") {
        c.ident()?;
    }
    if !c.eat(" (") {
        return Some(Vec::new());
    }
    let mut columns = Vec::new();
    loop {
        let name = c.ident()?;
        if !c.eat(" ") {
            return None;
        }
        let ty = c.ty()?;
        let comment = if c.eat(" COMMENT '") {
            c.quoted('\'')?
        } else {
            String::new()
        };
        columns.push(ViewColumn { name, ty, comment });
        if c.eat(")") {
            return Some(columns);
        }
        if !c.eat(", ") {
            return None;
        }
    }
}

/// A place in a text of the engine.
struct Cursor<'a> {
    text: &'a str,
    at: usize,
}

impl Cursor<'_> {
    fn rest(&self) -> &str {
        &self.text[self.at..]
    }

    fn eat(&mut self, s: &str) -> bool {
        let found = self.rest().starts_with(s);
        if found {
            self.at += s.len();
        }
        found
    }

    /// A name in back quotes, or a bare word.
    fn ident(&mut self) -> Option<String> {
        if self.eat("`") {
            return self.quoted('`');
        }
        let n = self
            .rest()
            .find(|c: char| !(c.is_ascii_alphanumeric() || c == '_'))
            .unwrap_or(self.rest().len());
        let word = self.rest()[..n].to_owned();
        self.at += n;
        (n > 0).then_some(word)
    }

    /// The text after an opening `quote` up to the closing one, which it passes: the escapes of the engine (`\n`,
    /// `\'`, `\\`, `\xHH` and the other C escapes) and a doubled quote read back to what they stand for.
    fn quoted(&mut self, quote: char) -> Option<String> {
        let mut out: Vec<u8> = Vec::new();
        let mut chars = self.rest().char_indices().peekable();
        while let Some((i, c)) = chars.next() {
            if c == '\\' {
                let (_, e) = chars.next()?;
                let byte = match e {
                    'n' => b'\n',
                    't' => b'\t',
                    'r' => b'\r',
                    '0' => 0,
                    'a' => 0x07,
                    'b' => 0x08,
                    'e' => 0x1b,
                    'f' => 0x0c,
                    'v' => 0x0b,
                    'x' => {
                        let hex: String = [chars.next()?.1, chars.next()?.1].iter().collect();
                        u8::from_str_radix(&hex, 16).ok()?
                    }
                    other => {
                        out.extend_from_slice(other.encode_utf8(&mut [0; 4]).as_bytes());
                        continue;
                    }
                };
                out.push(byte);
            } else if c == quote {
                if chars.peek().is_some_and(|(_, n)| *n == quote) {
                    chars.next();
                    out.extend_from_slice(c.encode_utf8(&mut [0; 4]).as_bytes());
                } else {
                    self.at += i + 1;
                    return Some(String::from_utf8_lossy(&out).into_owned());
                }
            } else {
                out.extend_from_slice(c.encode_utf8(&mut [0; 4]).as_bytes());
            }
        }
        None
    }

    /// A column type, as the engine writes it, up to the ` COMMENT`, `,` or `)` that ends the column. Text in
    /// quotes (the names of an `Enum8`) and inside brackets is part of the type.
    fn ty(&mut self) -> Option<String> {
        let start = self.at;
        let mut depth = 0usize;
        loop {
            let rest = self.rest();
            if depth == 0 && (rest.starts_with(" COMMENT '") || rest.starts_with(", ")) {
                break;
            }
            match rest.chars().next()? {
                '\'' => {
                    self.at += 1;
                    self.quoted('\'')?;
                    continue;
                }
                '(' => depth += 1,
                ')' if depth == 0 => break,
                ')' => depth -= 1,
                _ => {}
            }
            self.at += rest.chars().next()?.len_utf8();
        }
        Some(self.text[start..self.at].to_owned())
    }
}

/// The reference: one section per view in name order: its family and parameters, its comment, its row of `bb.help` and a
/// table of its columns. A scan view that is slow says so in its comment, with the columns to filter by
/// (docs/spec/data.md#views). Every text of the engine goes through `inline` or `fenced`, so none can end its cell, its
/// line, its block or the document.
pub fn render(views: &[View]) -> String {
    let mut out = String::from(
        "# The bb.* views\n\n\
         The read-only SQL views of the database bb, generated by `bigbrotr schema docs` from the comments of the \
         views and their columns and from the list `bb.help` (docs/spec/api.md#sql-views). Do not edit this file: change the text in \
         `migrations/clickhouse/`, then write the file again with `bigbrotr schema docs > \
         migrations/clickhouse/SCHEMA.md` on a migrated database. The test `schema_md_is_fresh` fails while the file \
         differs.\n",
    );
    for v in views {
        out.push_str(&format!("\n## bb.{}\n\n", inline(&v.name)));
        let comment = text_or_none(&v.comment);
        match &v.help {
            Some(h) => {
                let family = match h.family.as_str() {
                    "lookup" => "Lookup view",
                    "statistics" => "Statistics view",
                    _ => "Scan view",
                };
                let parameters = h
                    .parameters
                    .as_ref()
                    .map_or(String::new(), |p| format!(" Parameters: {}.", inline(p)));
                out.push_str(&format!(
                    "{family}.{parameters}\n\n{comment}\n\nAnswers: {}\n\nCost: {}.\n\n{}\n",
                    inline(&h.answers),
                    inline(&h.cost),
                    fenced(&h.example)
                ));
            }
            None => out.push_str(&format!("Not in bb.help.\n\n{comment}\n\n")),
        }
        if v.columns.is_empty() {
            out.push_str("No column list: the view declares none, or the engine wrote it in a form that this does not read.\n");
            continue;
        }
        out.push_str("| Column | Type | Comment |\n|---|---|---|\n");
        for c in &v.columns {
            out.push_str(&format!(
                "| {} | {} | {} |\n",
                inline(&c.name),
                inline(&c.ty),
                text_or_none(&c.comment)
            ));
        }
    }
    out
}

/// A comment, or the words that say it is missing: every view and column has one (docs/spec/data.md#views), and the
/// test `views_declare_their_columns` fails on a view or column without one.
fn text_or_none(comment: &str) -> String {
    if comment.trim().is_empty() {
        "No comment.".to_owned()
    } else {
        inline(comment)
    }
}

/// `sql` as a code block whose fence is longer than every run of back quotes in it.
fn fenced(sql: &str) -> String {
    let mut fence = "```".to_owned();
    while sql.contains(&fence) {
        fence.push('`');
    }
    format!("{fence}sql\n{sql}\n{fence}\n")
}

/// `text` as Markdown that shows it as it is, on one line, in a paragraph or a table cell: a line end is `<br>`; a
/// back slash, a pipe, a back quote, a star, a tilde, the bracket of `](` and an underscore at the edge of a word are
/// escaped; `<` and `&` are entities; a first character that could start a block (`#`, `>`, `-`, `1.`) is escaped.
/// Spaces at both ends are dropped.
pub fn inline(text: &str) -> String {
    let chars: Vec<char> = text.trim().chars().collect();
    let word = |i: Option<usize>| {
        i.and_then(|i| chars.get(i))
            .is_some_and(|c| c.is_alphanumeric())
    };
    let mut out = String::with_capacity(text.len());
    let mut i = 0;
    while i < chars.len() {
        let c = chars[i];
        match c {
            '\\' | '|' | '`' | '*' | '~' => {
                out.push('\\');
                out.push(c);
            }
            // `[text](url)` is a link and `![text](url)` an image; a bracket alone links nothing, because no
            // definition of a reference can start a line here.
            ']' if chars.get(i + 1) == Some(&'(') => out.push_str("]\\"),
            '_' if !(word(i.checked_sub(1)) && word(Some(i + 1))) => out.push_str("\\_"),
            '<' => out.push_str("&lt;"),
            '&' => out.push_str("&amp;"),
            '\r' if chars.get(i + 1) == Some(&'\n') => {}
            '\r' | '\n' => out.push_str("<br>"),
            _ => out.push(c),
        }
        i += 1;
    }
    let digits = out.find(|c: char| !c.is_ascii_digit()).unwrap_or(out.len());
    let starts_block = match out[digits..].chars().next() {
        Some('.' | ')') => true,
        Some(c) => digits == 0 && c.is_ascii_punctuation() && c != '\\' && c != '&',
        None => false,
    };
    if starts_block {
        out.insert(digits, '\\');
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    // Property: a hostile comment stays inside its cell and its line: a pipe, a line end, a heading, a list, an HTML
    // comment, a code fence and a link come out as text. Source of truth: the CommonMark escapes, written by hand.
    #[test]
    fn inline_keeps_markdown_as_text() {
        let cases = [
            ("a | b", "a \\| b"),
            ("one\ntwo\r\nthree", "one<br>two<br>three"),
            ("# heading", "\\# heading"),
            ("- item", "\\- item"),
            ("12. item", "12\\. item"),
            ("2026 is a year", "2026 is a year"),
            ("<!-- the rest", "&lt;!-- the rest"),
            ("```sql", "\\`\\`\\`sql"),
            (
                "x [x](javascript:y) ![i](u) [] [a]",
                "x [x]\\(javascript:y) ![i]\\(u) [] [a]",
            ),
            (
                "**b** _i_ ~~s~~ relay_id",
                "\\*\\*b\\*\\* \\_i\\_ \\~\\~s\\~\\~ relay_id",
            ),
            ("a \\| b &lt;", "a \\\\\\| b &amp;lt;"),
            ("  spaced  ", "spaced"),
            ("{id} = ''", "\\{id} = ''"),
        ];
        for (text, want) in cases {
            assert_eq!(inline(text), want, "{text}");
        }
    }

    // Property: the views that the files make are the base and lookup views of v0.3, bb.relay_health_day of v0.5 and the
    // statistics views of v0.8 and v0.10.
    // Source of truth: the list of docs/spec/data.md#views, written by hand.
    #[test]
    fn made_names_the_views_of_the_files() {
        assert_eq!(
            made(),
            [
                "arrival_spread",
                "author_counts",
                "coverage",
                "deletion_compliance",
                "derived_state",
                "event",
                "event_by_id",
                "events_of",
                "feed",
                "follow_span",
                "help",
                "id_checks",
                "mutes",
                "no_holder_left",
                "presence",
                "presence_of",
                "rank",
                "rank_runs",
                "relay",
                "relay_check_latest",
                "relay_health_day",
                "selective_absence",
                "selective_absence_author",
                "session",
                "sighting",
                "sightings_of",
                "spot_check",
                "tagged",
                "zap_month",
                "zap_signer_month",
            ]
        );
    }

    // Property: the column list of a CREATE text reads back each name, type and comment, with quotes, brackets, commas
    // and escapes inside them; a parametric view with no list has no columns; a text of another form is None. Source
    // of truth: the texts that ClickHouse 26.8.59 wrote for these views, copied here, and their columns by hand.
    #[test]
    fn declared_reads_the_engine_text() {
        let create = "CREATE VIEW scratch.`v 3|x` (`c|1` String COMMENT 'a | b\\n# head \\\\ \\' <!-- x', `d` \
                      Enum8('a|b' = 1, 'c\\'d' = 2), `m` Map(String, UInt32) COMMENT 'by, reason') \
                      COMMENT 'it\\'s | ok' AS SELECT 'x' AS `c|1`";
        let column = |name: &str, ty: &str, comment: &str| ViewColumn {
            name: name.to_owned(),
            ty: ty.to_owned(),
            comment: comment.to_owned(),
        };
        assert_eq!(
            declared(create),
            Some(vec![
                column("c|1", "String", "a | b\n# head \\ ' <!-- x"),
                column("d", "Enum8('a|b' = 1, 'c\\'d' = 2)", ""),
                column("m", "Map(String, UInt32)", "by, reason"),
            ])
        );
        assert_eq!(
            declared("CREATE VIEW scratch.v2 AS SELECT {p:UInt8} AS a"),
            Some(Vec::new())
        );
        assert_eq!(
            declared("CREATE VIEW d.v (`a` String COMMENT '\\xC3\\xA9t\\xC3\\xA9')"),
            Some(vec![column("a", "String", "été")])
        );
        assert_eq!(declared("CREATE TABLE d.t (`a` String)"), None);
        assert_eq!(declared("CREATE VIEW d.v (`a` String COMMENT 'open"), None);
    }
}
