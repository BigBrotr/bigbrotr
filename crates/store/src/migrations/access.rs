//! Who reads and writes what in ClickHouse: the file `access.sql` (docs/spec/data.md#access-file). `config env` writes it
//! into the configuration of the server (`xml`), which runs it at each start, before it answers anybody; no command runs
//! it on a server that runs. So a program finds the rights that the server started with, and refuses those of another
//! build (`is_of_this_build`).

use super::fingerprint::{comment, quoted};
use super::limits::Limits;
use super::views::sha256;
use super::{Machine, filled};
use crate::client::Client;
use crate::{Error, ch_error};

/// The file.
pub const ACCESS: &str = include_str!("../../../../migrations/clickhouse/access.sql");

/// The SQL users of the file, each with its secret file `ch_<user>` (docs/spec/deploy.md#secrets).
pub const USERS: [&str; 4] = ["collect", "census", "reader", "reader_public"];

/// The macro of the server that holds the fingerprint of the file that it started with.
const MACRO: &str = "bigbrotr_access";

/// What makes a statement one of the CPU shares, which ClickHouse takes from a section of its own.
const SHARES: [&str; 2] = ["CREATE RESOURCE ", "CREATE WORKLOAD "];

/// Each statement of the file on one line, with `limits` and the SHA-256 of the password of each user, `hash`.
pub(crate) fn statements(limits: &Limits, hash: impl Fn(&str) -> String) -> Vec<String> {
    let mut text = limits.fill(&filled(ACCESS));
    for user in USERS {
        text = text.replace(&format!("{{ch_{user}}}"), &hash(user));
    }
    super::statements(&text).into_iter().map(plain).collect()
}

pub(crate) fn is_share(statement: &str) -> bool {
    SHARES.iter().any(|share| statement.starts_with(share))
}

/// The configuration of a ClickHouse on `machine` that has the users, rights and limits of the file, where `hash` gives
/// the SHA-256 of the password of each user. It holds no password, but its owner alone may read it.
pub fn xml(machine: Machine, hash: impl Fn(&str) -> String) -> String {
    let statements = statements(&Limits::of(machine), hash);
    let (mut shares, mut scripts) = (String::new(), String::new());
    // The database of the engine URL, without which no program can log in.
    let database = "CREATE DATABASE IF NOT EXISTS bigbrotr".to_owned();
    for sql in [database].into_iter().chain(statements) {
        let text = sql.replace('&', "&amp;").replace('<', "&lt;");
        if is_share(&sql) {
            shares.push_str(&format!("    {text};\n"));
        } else {
            // Each in an element of its own: ClickHouse runs the first query of one alone.
            scripts.push_str(&format!("    <scripts><query>{text}</query></scripts>\n"));
        }
    }
    include_str!("access.xml")
        .replace("{macro}", MACRO)
        .replace("{sha256}", &sha256(ACCESS))
        .replace("{workloads}", &shares)
        .replace("{scripts}", &scripts)
}

/// Whether the server started with the file of this build. `None`: with no such file, so it has no user of it either, and
/// each of its logins is of the operator.
pub(super) async fn is_of_this_build(ch: &Client) -> Result<Option<bool>, Error> {
    let started: Option<String> = ch
        .query("SELECT substitution FROM system.macros WHERE macro = ?")
        .bind(MACRO)
        .fetch_optional()
        .await
        .map_err(ch_error("read which rights ClickHouse started with"))?;
    Ok(started.map(|started| started == sha256(ACCESS)))
}

/// `sql` on one line, without its comments.
fn plain(sql: &str) -> String {
    let (mut out, mut rest) = (String::with_capacity(sql.len()), sql);
    while let Some(c) = rest.chars().next() {
        let left_out = comment(rest.as_bytes());
        let kept = quoted(rest.as_bytes()).unwrap_or(c.len_utf8());
        if left_out > 0 {
            rest = &rest[left_out..];
            continue;
        }
        if !c.is_whitespace() {
            out.push_str(&rest[..kept]);
        } else if !out.ends_with(' ') {
            out.push(' ');
        }
        rest = &rest[kept..];
    }
    out.trim().to_owned()
}

#[cfg(test)]
mod tests {
    use super::*;

    const MACHINE: Machine = Machine {
        clickhouse_share: 2_388_560_138,
        cores: 4,
    };

    // Property: the configuration has every statement of the file once, each in the section that ClickHouse reads it from,
    // on one line, with no place left open and no comment; and the numbers are those of the machine. Source of truth: the
    // count of the statements of the file, and lines written here by the rules of docs/spec/flow.md#reader-limits.
    #[test]
    fn the_configuration_has_every_statement() {
        let xml = xml(MACHINE, |user| format!("hash-of-{user}"));
        let scripts = xml.matches("<scripts><query>").count();
        let shares = xml.lines().filter(|l| l.ends_with(';')).count();
        assert_eq!(shares, 6);
        assert_eq!(scripts - 1 + shares, super::super::statements(ACCESS).len());
        assert!(!xml.contains('{'), "{xml}");
        for line in [
            "    <scripts><query>CREATE DATABASE IF NOT EXISTS bigbrotr</query></scripts>",
            "    CREATE WORKLOAD reads IN all SETTINGS priority = 1, max_concurrent_threads = 2;",
            "    <scripts><query>CREATE USER census IDENTIFIED WITH sha256_hash BY 'hash-of-census' SETTINGS \
             use_statistics = 0</query></scripts>",
            "    <scripts><query>CREATE SETTINGS PROFILE bb_jobs SETTINGS max_memory_usage = 796186712, \
             max_bytes_before_external_group_by = 398093356, max_bytes_before_external_sort = 398093356, workload = \
             'jobs'</query></scripts>",
        ] {
            assert!(xml.lines().any(|l| l == line), "{line}\n{xml}");
        }
    }

    // Property: each user of the file is one of `USERS`, whose password `config env` has. Source of truth: the text of
    // the file.
    #[test]
    fn every_user_has_a_secret_file() {
        let of = |s: String| {
            Some(
                s.strip_prefix("CREATE USER ")?
                    .split(' ')
                    .next()?
                    .to_owned(),
            )
        };
        let made = statements(&Limits::of(MACHINE), str::to_owned);
        let made: Vec<String> = made.into_iter().filter_map(of).collect();
        assert_eq!(made, USERS);
    }

    #[test]
    fn plain_keeps_what_is_in_quotes() {
        assert_eq!(
            plain("-- why\nSELECT  'a  -- b',\n  1 -- end\n  /* x */ , `c  d`"),
            "SELECT 'a  -- b', 1 , `c  d`"
        );
    }
}
