//! The login of a command in the engines (docs/spec/deploy.md#secrets). The URLs of the release Compose file hold no
//! password: each password is a file of `BIGBROTR_SECRETS_DIR`. A URL that holds its login, as those of the development
//! stack do, is used as it is.

use std::fmt::{self, Write as _};
use std::path::{Path, PathBuf};

use bigbrotr_store::migrations::reader::POSTGRES_READER;
use bigbrotr_store::migrations::secret::read_secret;

use crate::cli::Failure;

/// The ClickHouse user that a command logs in as (docs/spec/deploy.md#services).
#[derive(Clone, Copy)]
pub(crate) enum User {
    Admin,
    Collect,
    Census,
    Reader,
}

impl User {
    const fn name(self) -> &'static str {
        match self {
            User::Admin => "admin",
            User::Collect => "collect",
            User::Census => "census",
            User::Reader => "reader",
        }
    }
}

/// The PostgreSQL users of an installation: the one of every role, and the one of the commands that only read.
const POSTGRES: [&str; 2] = ["bigbrotr", POSTGRES_READER];

/// A password file that is missing or breaks the file rules. The text has the path and the rule, never a byte of it.
#[derive(Debug)]
pub(crate) struct Refused {
    file: PathBuf,
    why: String,
}

impl fmt::Display for Refused {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "secret file {}: {}", self.file.display(), self.why)
    }
}

impl From<Refused> for Failure {
    fn from(refused: Refused) -> Failure {
        Failure::config(
            "the password of an engine cannot be read".into(),
            refused.to_string(),
            vec![format!(
                "write the password into {} as one line, mode 0600, owned by the user that runs bigbrotr",
                refused.file.display()
            )],
        )
    }
}

/// `BIGBROTR_CLICKHOUSE_URL` of `env`, with the login of `user` when it names no user; `None` when it is not set.
pub(crate) fn clickhouse(
    user: User,
    env: &impl Fn(&str) -> Option<String>,
) -> Result<Option<String>, Refused> {
    let user = user.name();
    with_login(env, "BIGBROTR_CLICKHOUSE_URL", "ch", |login| {
        login.is_none().then_some(user)
    })
}

/// The users that may count the record, the one with the fewest rights first.
const COUNTS: [User; 4] = [User::Reader, User::Census, User::Collect, User::Admin];
/// Those of the containers whose file has the keys of the census: that of each other role has none, and a default is no
/// answer of `status census`.
const OF_CENSUS: [User; 2] = [User::Reader, User::Census];

/// `clickhouse` for a command that counts the record in the container of any role (docs/spec/cli.md#status), each of
/// which has the password of its own user: the first of `COUNTS` that has one here. `None`: there is no login.
pub(crate) fn clickhouse_that_counts(env: &impl Fn(&str) -> Option<String>) -> Option<String> {
    first_of(&COUNTS, env)
}

/// The same for `status census`.
pub(crate) fn clickhouse_of_census(env: &impl Fn(&str) -> Option<String>) -> Option<String> {
    first_of(&OF_CENSUS, env)
}

fn first_of(users: &[User], env: &impl Fn(&str) -> Option<String>) -> Option<String> {
    let mut logins = users.iter().map(|user| clickhouse(*user, env));
    logins.find_map(|login| login.ok().flatten())
}

/// `BIGBROTR_POSTGRES_URL` of `env`, with its password when it names a user of the installation and no password.
pub(crate) fn postgres(env: &impl Fn(&str) -> Option<String>) -> Result<Option<String>, Refused> {
    let user = |login: Option<&str>| POSTGRES.into_iter().find(|user| login == Some(*user));
    with_login(env, "BIGBROTR_POSTGRES_URL", "pg", user)
}

/// The URL of `variable`. `user`: whose password a URL with this login, as the release Compose file writes it, gets from
/// the file `<engine>_<user>`; `None`: the URL holds its login. A text that is no URL stays as it is: the engine client
/// says what is wrong with it.
fn with_login<'a>(
    env: &impl Fn(&str) -> Option<String>,
    variable: &str,
    engine: &str,
    user: impl FnOnce(Option<&str>) -> Option<&'a str>,
) -> Result<Option<String>, Refused> {
    let Some(url) = env(variable) else {
        return Ok(None);
    };
    let Some((scheme, rest)) = url.split_once("://") else {
        return Ok(Some(url));
    };
    let end = rest.find(['/', '?', '#']).unwrap_or(rest.len());
    let (authority, after) = rest.split_at(end);
    let (login, host) = match authority.rsplit_once('@') {
        Some((login, host)) => (Some(login), host),
        None => (None, authority),
    };
    let Some(user) = user(login) else {
        return Ok(Some(url));
    };
    let secrets = env("BIGBROTR_SECRETS_DIR").unwrap_or_else(|| "/run/secrets".to_owned());
    let password = password(&Path::new(&secrets).join(format!("{engine}_{user}")))?;
    Ok(Some(format!("{scheme}://{user}:{password}@{host}{after}")))
}

/// The one line of `file`, percent-encoded for the login part of a URL.
fn password(file: &Path) -> Result<String, Refused> {
    let refused = |why: String| Refused {
        file: file.to_owned(),
        why,
    };
    let secret = read_secret(file).map_err(|r| refused(r.to_string()))?;
    let line = secret.line().map_err(|rule| refused(rule.to_owned()))?;
    let mut encoded = String::with_capacity(line.len());
    for byte in line.bytes() {
        if byte.is_ascii_alphanumeric() {
            encoded.push(char::from(byte));
        } else {
            let _ = write!(encoded, "%{byte:02X}");
        }
    }
    Ok(encoded)
}

#[cfg(test)]
mod tests {
    use std::fs::Permissions;
    use std::os::unix::fs::PermissionsExt;

    use super::*;

    /// The new folder of `test` with `files` (name, content, mode), and an environment that names it and the two URLs.
    fn env(
        test: &str,
        files: &[(&str, &str, u32)],
        ch: &str,
        pg: &str,
    ) -> (PathBuf, impl Fn(&str) -> Option<String> + use<>) {
        let dir =
            std::env::temp_dir().join(format!("bigbrotr-login-{test}-{}", std::process::id()));
        std::fs::create_dir(&dir).unwrap();
        for (name, content, mode) in files {
            let file = dir.join(name);
            std::fs::write(&file, content).unwrap();
            std::fs::set_permissions(&file, Permissions::from_mode(*mode)).unwrap();
        }
        let (secrets, ch, pg) = (dir.display().to_string(), ch.to_owned(), pg.to_owned());
        let env = move |name: &str| match name {
            "BIGBROTR_SECRETS_DIR" => Some(secrets.clone()),
            "BIGBROTR_CLICKHOUSE_URL" => Some(ch.clone()),
            "BIGBROTR_POSTGRES_URL" => Some(pg.clone()),
            _ => None,
        };
        (dir, env)
    }

    const RELEASE: (&str, &str) = (
        "http://clickhouse:8123/bigbrotr",
        "postgres://bigbrotr@postgres:5432/bigbrotr",
    );

    /// docs/spec/deploy.md#secrets: a role reads `ch_<its ClickHouse user>` and `pg_bigbrotr`. The passwords hold each
    /// character that ends or splits a part of a URL, and one that is not ASCII.
    #[test]
    fn login_comes_from_the_secret_files() {
        let files = [
            ("ch_collect", "a/b@c:d%\n", 0o600),
            ("pg_bigbrotr", "p?q#r é", 0o400),
        ];
        let (dir, env) = env("files", &files, RELEASE.0, RELEASE.1);
        assert_eq!(
            clickhouse(User::Collect, &env).unwrap().unwrap(),
            "http://collect:a%2Fb%40c%3Ad%25@clickhouse:8123/bigbrotr"
        );
        assert_eq!(
            postgres(&env).unwrap().unwrap(),
            "postgres://bigbrotr:p%3Fq%23r%20%C3%A9@postgres:5432/bigbrotr"
        );
        std::fs::remove_dir_all(dir).unwrap();
    }

    // Property: a command that counts takes the login that its container has, that of the reads before each other one,
    // and none where no file is there or where the file breaks a rule; `status census` has none beside collect and
    // maintain, whose file does not say what the census publishes. Source of truth: the services of
    // docs/spec/deploy.md#services, each with the secret of its own user, and the readers of docs/spec/config.md#reload.
    #[test]
    fn a_count_takes_the_login_that_is_there() {
        for (test, there, user) in [
            ("reads", &["ch_reader", "ch_admin"][..], Some("reader")),
            ("collect", &["ch_collect"][..], Some("collect")),
            ("census", &["ch_census"][..], Some("census")),
            ("maintain", &["ch_admin"][..], Some("admin")),
            ("none", &["pg_bigbrotr"][..], None),
        ] {
            let files: Vec<_> = there.iter().map(|name| (*name, "p", 0o600)).collect();
            let (dir, env) = env(&format!("counts-{test}"), &files, RELEASE.0, RELEASE.1);
            let want = user.map(|user| format!("http://{user}:p@clickhouse:8123/bigbrotr"));
            assert_eq!(clickhouse_that_counts(&env), want, "{test}");
            let of_census = want.filter(|_| !matches!(test, "collect" | "maintain"));
            assert_eq!(clickhouse_of_census(&env), of_census, "{test}");
            std::fs::remove_dir_all(dir).unwrap();
        }
        let open = [("ch_reader", "p", 0o644), ("ch_admin", "p", 0o644)];
        let (dir, env) = env("counts-open", &open, RELEASE.0, RELEASE.1);
        assert_eq!(clickhouse_that_counts(&env), None);
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn a_url_with_its_login_reads_no_file() {
        let (dir, _) = env("own", &[], "", "");
        std::fs::remove_dir(&dir).unwrap();
        for (ch, pg) in [
            (
                "http://admin:secret@127.0.0.1:8123/x",
                "postgres://bigbrotr:p@127.0.0.1/x",
            ),
            ("http://default@h/x", "postgres://other@h/x"),
            ("no url", "host=h user=bigbrotr"),
        ] {
            let env = |name: &str| match name {
                "BIGBROTR_SECRETS_DIR" => Some(dir.display().to_string()),
                "BIGBROTR_CLICKHOUSE_URL" => Some(ch.to_owned()),
                _ => Some(pg.to_owned()),
            };
            assert_eq!(clickhouse(User::Reader, &env).unwrap().unwrap(), ch);
            assert_eq!(postgres(&env).unwrap().unwrap(), pg);
        }
        assert!(clickhouse(User::Admin, &|_: &str| None).unwrap().is_none());
    }

    /// docs/spec/security.md#secrets, the key file rules: the refusal names the file and the rule, never a byte.
    #[test]
    fn a_refused_file_is_named_and_never_quoted() {
        let files = [
            ("ch_admin", "first-line\nsecond-line\n", 0o600),
            ("ch_census", "open-to-all", 0o644),
            ("ch_reader", "", 0o600),
        ];
        let (dir, env) = env("refused", &files, RELEASE.0, RELEASE.1);
        for user in [User::Admin, User::Census, User::Reader, User::Collect] {
            let text = clickhouse(user, &env).unwrap_err().to_string();
            let file = dir.join(format!("ch_{}", user.name()));
            let named = format!("secret file {}: ", file.display());
            assert!(
                text.starts_with(&named) && text.len() > named.len(),
                "{text}"
            );
            assert!(
                !text.contains("-line") && !text.contains("open-to"),
                "{text}"
            );
        }
        let text = postgres(&env).unwrap_err().to_string();
        assert!(text.contains("pg_bigbrotr: missing"), "{text}");
        let of_reader = |name: &str| match name {
            "BIGBROTR_POSTGRES_URL" => Some("postgres://reader@postgres:5432/bigbrotr".to_owned()),
            name => env(name),
        };
        let text = postgres(&of_reader).unwrap_err().to_string();
        assert!(text.contains("pg_reader: missing"), "{text}");
        std::fs::remove_dir_all(dir).unwrap();
    }
}
