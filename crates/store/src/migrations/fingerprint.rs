//! The fingerprint of a file of tables (docs/spec/data.md#fingerprint): the SHA-256 of its tokens, with the hidden kinds of
//! this build in it, so another list of them makes another schema, and white space, a comment or the `COMMENT` of a column
//! makes none.

use sha2::{Digest, Sha256};

use super::filled;

/// The fingerprint of `sql`, lower-case hex.
pub(super) fn of(sql: &str) -> String {
    hex::encode(hash(sql))
}

pub(crate) fn hash(sql: &str) -> [u8; 32] {
    Sha256::digest(tokens(filled(sql).as_bytes()).join(&b' ')).into()
}

/// The tokens of `sql`: a quoted text, a word, or any other byte that is no white space. No comment, and no `COMMENT`
/// with the text behind it.
pub(super) fn tokens(sql: &[u8]) -> Vec<&[u8]> {
    let (mut tokens, mut rest) = (Vec::new(), sql);
    while let Some(first) = rest.first() {
        let left_out = comment(rest).max(words_of_a_column(rest));
        if left_out > 0 {
            rest = &rest[left_out..];
            continue;
        }
        let word = rest.iter().take_while(|c| is_word(**c)).count();
        let token = quoted(rest).unwrap_or(word.max(1));
        if !first.is_ascii_whitespace() {
            tokens.push(&rest[..token]);
        }
        rest = &rest[token..];
    }
    tokens
}

fn is_word(c: u8) -> bool {
    c.is_ascii_alphanumeric() || c == b'_'
}

/// The length of the comment that `sql` begins with; 0 for none. The end of a line is not in it.
pub(super) fn comment(sql: &[u8]) -> usize {
    if sql.starts_with(b"--") {
        return sql.iter().position(|c| *c == b'\n').unwrap_or(sql.len());
    }
    let Some(text) = sql.strip_prefix(b"/*") else {
        return 0;
    };
    let end = text.windows(2).position(|w| w == b"*/");
    end.map_or(sql.len(), |end| end + 4)
}

/// The length of the word `COMMENT` with the text behind it that `sql` begins with; 0 for none.
fn words_of_a_column(sql: &[u8]) -> usize {
    let behind = sql.strip_prefix(b"COMMENT").unwrap_or_default();
    let text = behind.trim_ascii_start();
    if text.len() == behind.len() || !text.starts_with(b"'") {
        return 0;
    }
    sql.len() - text.len() + quoted(text).unwrap_or_default()
}

/// The length of the quoted text that `sql` begins with: up to the next quote of its kind that is not doubled, where a
/// backslash takes the next byte with it.
pub(super) fn quoted(sql: &[u8]) -> Option<usize> {
    let quote = *sql.first().filter(|c| b"'\"`".contains(c))?;
    let mut at = 1;
    while at < sql.len() {
        match sql[at] {
            b'\\' => at += 2,
            c if c == quote && sql.get(at + 1) == Some(&quote) => at += 2,
            c if c == quote => return Some(at + 1),
            _ => at += 1,
        }
    }
    Some(sql.len())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::migrations::access::ACCESS;
    use crate::migrations::limits::Limits;
    use crate::migrations::{CLICKHOUSE, Machine, STATISTICS, Target, VIEWS, statements};
    use crate::testkit::TempDb;

    fn line(sql: &str) -> String {
        String::from_utf8(tokens(sql.as_bytes()).join(&b' ')).unwrap()
    }

    // Property: the example that the specification gives has the tokens and the fingerprint that stand beside it. Source of
    // truth: docs/spec/data.md#fingerprint, from which a check of the exit is written with no look at this code.
    #[test]
    fn the_example_of_the_specification() {
        let spec = concat!(env!("CARGO_MANIFEST_DIR"), "/../../docs/spec/data.md");
        let spec = std::fs::read_to_string(spec).unwrap();
        let after = |text: &str, what: &str| text.split_once(what).unwrap().1.to_owned();
        let spec = after(&spec, "<a id=\"fingerprint\"></a>");
        let spec = after(&spec, "```sql\n");
        let (example, spec) = spec.split_once("```\n").unwrap();
        let spec = after(spec, "Its tokens in one line are ``");
        let (tokens, spec) = spec.split_once("``").unwrap();
        assert_eq!(line(example), tokens);
        let hash = after(spec, "its fingerprint is `");
        assert_eq!(of(example), hash.split_once('`').unwrap().0);
    }

    // Property: what makes no other table changes no fingerprint, and what makes one does. Source of truth: the texts
    // written here, one after the other.
    #[test]
    fn only_what_makes_a_table_counts() {
        let table = "CREATE TABLE a (b String, c UInt8 DEFAULT 1) ENGINE = Log;";
        for same in [
            "CREATE TABLE a (b String,\n  c UInt8 DEFAULT 1)\n\tENGINE = Log ;\n",
            "CREATE TABLE a (b String COMMENT 'it''s \\' b', c UInt8 DEFAULT 1) ENGINE = Log;",
            "CREATE TABLE a (b String, c UInt8 DEFAULT 1) ENGINE = Log COMMENT\n  'a -- b';",
            "-- it's\nCREATE TABLE a (b String, c UInt8 DEFAULT 1) ENGINE = Log; -- \"",
            "CREATE TABLE a (b String, /* it's, c\n UInt16 */ c UInt8 DEFAULT 1) ENGINE = Log;/*",
        ] {
            assert_eq!(of(same), of(table), "{same}");
        }
        for other in [
            "CREATE TABLE a (b String, c UInt16 DEFAULT 1) ENGINE = Log;",
            "CREATE TABLE a (bString, c UInt8 DEFAULT 1) ENGINE = Log;",
            "CREATE TABLE a (b String, c UInt8 DEFAULT 1) ENGINE = Log",
            "CREATE TABLE a (b String, c UInt8 COMMENTS 'x' DEFAULT 1) ENGINE = Log;",
            "CREATE TABLE a (b String, c UInt8 comment 'x' DEFAULT 1) ENGINE = Log;",
        ] {
            assert_ne!(of(other), of(table), "{other}");
        }
        for (one, two) in [
            ("a b", "ab"),
            ("'a b'", "'a  b'"),
            ("'a -- b'", "'a -- c'"),
            ("'a /* b */'", "'a /* c */'"),
            ("'a COMMENT ''b'''", "'a COMMENT ''c'''"),
            ("`a  b`", "`a b`"),
            ("'a''b'", "'a' 'b'"),
        ] {
            assert_ne!(of(one), of(two), "{one}, {two}");
        }
    }

    /// `sql` with one blank in place of all that is no token.
    fn without_the_rest(sql: &str) -> String {
        let (mut text, mut end) = (Vec::new(), sql.as_ptr());
        for token in tokens(sql.as_bytes()) {
            if token.as_ptr() != end {
                text.push(b' ');
            }
            text.extend(token);
            end = token.as_ptr_range().end;
        }
        String::from_utf8(text).unwrap()
    }

    // Property: ClickHouse reads a statement of the files as it reads the statement without its comments, its line ends
    // and the `COMMENT` of its columns: the reader of quotes, comments and words here is the one of the engine. Source of
    // truth: `formatQuery` of the engine.
    #[tokio::test]
    async fn the_engine_reads_the_tokens_as_the_file() {
        let db = TempDb::unmigrated().await;
        let form = async |sql: &str| -> String {
            let form = db.clickhouse().query("SELECT formatQuery(?)").bind(sql);
            let form: Result<String, _> = form.fetch_one().await;
            line(&form.unwrap_or_else(|e| panic!("{e}: {sql}")))
        };
        let target = Target::of(db.store().clickhouse()).await.unwrap();
        let limits = Limits::of(Machine {
            clickhouse_share: 2_388_560_138,
            cores: 4,
        });
        let access = limits.fill(ACCESS);
        let all = [
            CLICKHOUSE[0].sql,
            STATISTICS.as_str(),
            VIEWS.as_str(),
            &access,
        ]
        .map(statements)
        .concat();
        assert!(all.len() > 200, "{}", all.len());
        for statement in all {
            let statement = &target.statement(statement);
            let left = without_the_rest(statement);
            assert_eq!(line(&left), line(statement));
            assert_eq!(form(statement).await, form(&left).await);
        }
    }
}
