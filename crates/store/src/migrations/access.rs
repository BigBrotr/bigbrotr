//! Who reads and writes what in ClickHouse: the file `access.sql` (docs/spec/data.md#access-file). `config env` writes it
//! into the configuration of the server (`xml`), which runs it at each start, before it answers anybody; no command runs
//! it on a server that runs. So a program finds the rights that the server started with, and refuses those of another
//! build (`is_of_this_build`).

use super::fingerprint::{comment, quoted};
use super::limits::Limits;
use super::views::sha256;
use super::{Machine, filled};
use crate::client::Client;
use crate::problem::grant_missing;
use crate::{Error, ch_error};

/// The file.
pub const ACCESS: &str = include_str!("../../../../migrations/clickhouse/access.sql");

/// The SQL users of the file, each with its secret file `ch_<user>` (docs/spec/deploy.md#secrets).
pub const USERS: [&str; 4] = ["collect", "census", "reader", "reader_public"];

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
    for (n, sql) in statements.iter().enumerate() {
        let text = sql.replace('&', "&amp;").replace('<', "&lt;");
        if is_share(sql) {
            shares.push_str(&format!("    {text};\n"));
        } else {
            // A name of its own: ClickHouse joins elements of one name from two files into one, and a statement is lost.
            scripts.push_str(&format!(
                "    <access{n}><query>{text}</query></access{n}>\n"
            ));
        }
    }
    include_str!("access.xml")
        .replace("{fingerprint}", &fingerprint())
        .replace("{workloads}", &shares)
        .replace("{scripts}", &scripts)
}

/// The fingerprint of the file.
pub fn fingerprint() -> String {
    sha256(ACCESS)
}

/// Whether the server started with the file of this build, by the name of its storage of users in memory. One of an
/// installation that started without it has the users that an earlier build made in its data folder, and a user that may
/// not read the name is one of those. `None`: no `config env` made the configuration of this server, as in development, and
/// each of its users is of a person.
pub(super) async fn is_of_this_build(ch: &Client) -> Result<Option<bool>, Error> {
    let read = ch
        .query(
            "SELECT anyIf(name, type = 'memory'), toBool('bigbrotr' IN (SELECT macro FROM system.macros)) \
             FROM system.user_directories",
        )
        .fetch_one::<(String, bool)>()
        .await;
    // The file gives this read to each user that asks. An error here would hide the other refusals of `refused` too.
    if read.as_ref().is_err_and(|e| grant_missing(&e.to_string())) {
        return Ok(Some(false));
    }
    let (started, is_configured) =
        read.map_err(ch_error("read which rights ClickHouse started with"))?;
    Ok((is_configured || !started.is_empty()).then(|| started == fingerprint()))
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
    use std::collections::BTreeSet;

    use super::*;

    const MACHINE: Machine = Machine {
        clickhouse_share: 2_388_560_138,
        cores: 4,
    };

    // Property: the configuration has every statement of the file once, each in the section that ClickHouse reads it from,
    // the start statements each in an element of its own name, on one line, with no place left open and no comment; and the
    // numbers are those of the machine. Source of truth: the count of the statements of the file, and lines written here by
    // the rules of docs/spec/flow.md#reader-limits.
    #[test]
    fn the_configuration_has_every_statement() {
        let xml = xml(MACHINE, |user| format!("hash-of-{user}"));
        let name = |l: &str| {
            Some(
                l.trim()
                    .strip_prefix('<')?
                    .split_once("><query>")?
                    .0
                    .to_owned(),
            )
        };
        let names: Vec<String> = xml.lines().filter_map(name).collect();
        let shares = xml.lines().filter(|l| l.ends_with(';')).count();
        assert_eq!(shares, 6);
        assert_eq!(names.len() + shares, super::super::statements(ACCESS).len());
        assert_eq!(names.iter().collect::<BTreeSet<_>>().len(), names.len());
        assert!(!xml.contains('{'), "{xml}");
        for line in [
            "    CREATE WORKLOAD reads IN all SETTINGS priority = 1, max_concurrent_threads = 2;",
            "<query>CREATE USER census IDENTIFIED WITH sha256_hash BY 'hash-of-census' SETTINGS use_statistics = 0</query>",
            "<query>CREATE SETTINGS PROFILE bb_jobs SETTINGS max_memory_usage = 796186712, \
             max_bytes_before_external_group_by = 398093356, max_bytes_before_external_sort = 398093356, workload = \
             'jobs'</query>",
        ] {
            assert!(xml.contains(line), "{line}\n{xml}");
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
