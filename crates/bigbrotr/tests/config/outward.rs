//! What a file sends out of the installation (docs/spec/config.md#identity, #auth, #census): the contact, AUTH, Tor,
//! the write probe and publication.

use super::*;
use crate::census::tests::mmdb;
use crate::config::keys::{KEYS, Key};
use crate::config::role::for_role;
use crate::config::{Service, Setting, alone};

const RELAYS: &str = "[collect]\nrelays = [\"wss://relay.example.com\"]\n";
const MEMORY: &str = "[resources]\nmemory = \"11GB\"\n";
/// The secret key of the first test vector of NIP-19, in both forms.
const NSEC: &str = "nsec1vl029mgpspedva04g90vltkh6fvh240zqtv9k0t9af8935ke9laqsnlfe5";
const HEX: &str = "67dea2ed018072d675f5415ecfaed7d2597555e202d85b3d65ea4e58d2d92ffa";
/// The public key of the vector test of NIP-19.
const NPUB: &str = "npub10elfcs4fr0l0r8af98jlmgdh9c8tcxjvz9qkw038js35mp4dma8qzvjptg";
/// Two other secret keys.
const THREE: &str = "0000000000000000000000000000000000000000000000000000000000000003";
const SEVEN: &str = "0000000000000000000000000000000000000000000000000000000000000007";
/// A directory whose query is a credential.
const TOKEN_URL: &str = "https://lists.example.org/online?key=t0ken";
const ONION: &str = "ws://oxtrdevav64z64yb7x6rjg4ntzqjhedm5b5zjqulugknhzr46ny2qbad.onion";

/// A file that `text` completes: `[collect]` is open, then comes `memory`.
fn whole(case: &str, collect: &str, tables: &str) -> PathBuf {
    named(
        &format!("outward-{case}"),
        &format!("{RELAYS}{collect}{MEMORY}{tables}"),
    )
}

/// `text` as the key file `name` beside the file at `path`, mode 0600.
pub(super) fn key_beside(path: &Path, name: &str, text: &str) -> PathBuf {
    use std::os::unix::fs::PermissionsExt;
    let key = path.with_file_name(name);
    std::fs::write(&key, text).unwrap();
    std::fs::set_permissions(&key, std::fs::Permissions::from_mode(0o600)).unwrap();
    key
}

/// The path of a key file of its own for the test `case`, as `key_file` takes it.
fn monitor_key(case: &str) -> String {
    let beside = named(&format!("outward-{case}-key"), "");
    key_beside(&beside, "monitor_key", HEX)
        .display()
        .to_string()
}

pub(super) fn findings<'a>(doc: &'a Value, of: &str) -> Vec<&'a Value> {
    doc[of].as_array().unwrap().iter().collect()
}

/// The value line of `key`.
pub(super) fn value<'a>(doc: &'a Value, key: &str) -> Option<&'a Value> {
    let values = doc["values"].as_array().unwrap();
    values.iter().find(|v| v["key"] == key)
}

/// Property: no message of `config check` shows the path or the query of a URL that stands in a key by mistake, or in the
/// place of its name, whatever the key and the form of the URL, and the message says the host. Source of truth: every key of the table, and the parts of a
/// URL of the WHATWG standard, where the slashes after `https:` may be missing and `\` is one.
#[test]
fn no_message_shows_the_token_of_a_url() {
    let forms = [
        "\"https://files.example.org/t0ken/x.mmdb\"",
        "\"https://files.example.org?license_key=t0ken\"",
        "'https:files.example.org/t0ken.mmdb'",
        "'HTTPS:\\\\files.example.org\\t0ken'",
        "[\"https://files.example.org/x#t0ken\"]",
        "{ a = \"wss://me:t0ken@files.example.org/t0ken\" }",
    ];
    for key in KEYS.iter().map(Key::path) {
        let (table, name) = key.rsplit_once('.').unwrap();
        let mut refused = 0;
        for (i, form) in forms.iter().enumerate() {
            let text = format!("[{table}]\n{name} = {form}\n");
            let path = named(&format!("outward-url-{}-{i}", key.replace('.', "-")), &text);
            let (code, doc) = check(&path, &[]);
            assert_eq!(code, 2, "{key}, {form}: {doc}");
            let of_key = |e: &&&Value| e["key"].as_str().is_some_and(|k| k.starts_with(&key));
            let errors = findings(&doc, "errors");
            let of_key: Vec<_> = errors.iter().filter(of_key).collect();
            // What `contact` takes, relays read too.
            if of_key.is_empty() {
                continue;
            }
            refused += of_key.len();
            let all = format!("{of_key:?}{}", shown(&path, &[]).1);
            assert!(!all.contains("t0ken"), "{key}, {form}: {all}");
        }
        assert!(refused > 0, "{key}");
    }
    for (i, text) in [
        "[collect.kinds]\n\"https://files.example.org/t0ken\" = \"full\"\n",
        "[collect]\n\"https://files.example.org?key=t0ken\" = 1\n",
        "\"wss:files.example.org/t0ken\" = 1\n",
    ]
    .iter()
    .enumerate()
    {
        let path = named(&format!("outward-url-name-{i}"), text);
        let (code, doc) = check(&path, &[]);
        assert_eq!(code, 2, "{text}: {doc}");
        let all = format!("{doc}{}", shown(&path, &[]).1);
        assert!(!all.contains("t0ken"), "{text}: {all}");
        assert!(all.contains("files.example.org/…"), "{text}: {all}");
    }
}

/// Property: a contact and a NIP-05 identifier of each allowed form pass and the contact is in the `User-Agent` of the
/// output; every other text exits 2, and a secret key in any of them is never shown. A role takes the same text.
/// Source of truth: the table and the example of docs/spec/config.md#identity, and the secret key of NIP-19.
#[test]
fn identity_and_user_agent() {
    let of = |case: &str, line: &str| whole(case, "", &format!("[identity]\n{line}\n"));
    let agent = |more: &str| {
        format!(
            "bigbrotr/{} (+https://bigbrotr.com/operators{more}",
            env!("CARGO_PKG_VERSION")
        )
    };
    let plain = agent("), no operator contact");
    let path = whole("no-identity", "", "");
    assert_eq!(check(&path, &[]).1["relays_see"], plain.as_str());
    assert!(
        shown(&path, &[])
            .1
            .contains(&format!("relays see\t{plain}\n"))
    );

    let long = format!("https://example.org/{}", "a".repeat(180));
    for contact in [
        "mailto:ops@example.org",
        "https://example.org",
        "https://example.org/about?who=ops#top",
        &format!("nostr:{NPUB}"),
        &long,
    ] {
        let path = of("contact", &format!("contact = \"{contact}\""));
        let (code, doc) = check(&path, &["--strict"]);
        assert_eq!(code, 0, "{contact}: {doc}");
        let see = agent(&format!("; {contact})"));
        assert_eq!(doc["relays_see"], see.as_str());
        let (_, text) = shown(&path, &[]);
        assert!(text.contains(&format!("relays see\t{see}\n")), "{text}");
        on_terminal_of_contact(&path);
        assert_eq!(
            alone(&path).unwrap().identity.contact.as_deref(),
            Some(contact)
        );
        for service in [Service::Collect, Service::Census, Service::Maintain] {
            let start = for_role(&path, service, today(), Some(Ok(fixture(3_000_000)))).unwrap();
            assert_eq!(start.config.identity.contact.as_deref(), Some(contact));
        }
    }

    let name = "n".repeat(65);
    let too_long = format!("https://example.org/{}", "a".repeat(181));
    for (line, rule) in [
        (format!("name = \"{name}\""), "identity-name"),
        ("contact = \"ftp:example.org\"".into(), "contact"),
        ("contact = \"http://example.org\"".into(), "contact"),
        ("contact = \"ops@example.org\"".into(), "contact"),
        ("contact = \"mailto:ops\"".into(), "contact"),
        ("contact = \"https://\"".into(), "contact"),
        (
            "contact = \"https://ops:pass@example.org\"".into(),
            "contact",
        ),
        ("contact = \"https://example.org/a b\"".into(), "contact"),
        ("contact = \"https://example.org/(a)\"".into(), "contact"),
        (
            "contact = \"https://example.org/\\r\\nx: y\"".into(),
            "contact",
        ),
        ("contact = \"https://exämple.org\"".into(), "contact"),
        (format!("contact = \"{too_long}\""), "contact"),
        ("contact = \"nostr:npub1abc\"".into(), "contact"),
        (format!("contact = \"nostr:{HEX}\""), "contact"),
        ("contact = 5".into(), "type"),
        (format!("contact = \"nostr:{NSEC}\""), "secret-key"),
        (format!("name = \"{}\"", NSEC.to_uppercase()), "secret-key"),
        (format!("nip05 = \"{NSEC}@example.org\""), "secret-key"),
        ("nip05 = \"example.org\"".into(), "nip05"),
        ("nip05 = \"Ops@example.org\"".into(), "nip05"),
        ("nip05 = \"ops@example\"".into(), "nip05"),
        ("nip05 = \"ops@a@example.org\"".into(), "nip05"),
        ("nip05 = [\"ops@example.org\"]".into(), "type"),
    ] {
        let path = of("refused", &line);
        let (code, doc) = check(&path, &[]);
        assert_eq!(code, 2, "{line}: {doc}");
        let [error] = findings(&doc, "errors")[..] else {
            panic!("{line}: {doc}");
        };
        assert_eq!(
            (&error["rule"], &error["line"]),
            (&rule.into(), &6.into()),
            "{line}"
        );
        let text = format!("{doc}{}", shown(&path, &[]).1).to_lowercase();
        assert!(
            !text.contains(&NSEC[6..]) && !text.contains("pass@"),
            "{line}: {text}"
        );
        assert!(alone(&path).is_err(), "{line}");
    }

    for nip05 in ["_@example.org", "ops.team-1@relay.example.org", ""] {
        let path = of("nip05", &format!("nip05 = \"{nip05}\""));
        assert_eq!(check(&path, &[]).0, 0, "{nip05}");
    }
    let none = named("outward-gone", "").with_file_name("none.toml");
    assert!(alone(&none).unwrap().identity.contact.is_none());
}

/// The contact stands on a line of its own, whole when it fits.
fn on_terminal_of_contact(path: &Path) {
    let (doc, text) = on_terminal(path, &[]);
    let contact = doc.relays_see.split_once("; ").unwrap().1;
    if contact.len() < 68 {
        assert!(text.contains(&format!("            {contact}\n")), "{text}");
    }
}

/// Property: each error row that comes with v0.5 exits 2 with the file, the line, the key and one fix; every one of a
/// phase comes at once; with what the row asks for the same file passes. A key file counts by the variable of a role
/// and by the folder where `bigbrotr key new` writes it, and only as a file. No line shows a credential: a directory
/// is its name and its host. Source of truth: the rows of
/// docs/spec/config.md#errors and the types of #census, #auth and #collect.
#[test]
fn errors_v05() {
    let publish = &format!(
        "[census.publish]\nenabled = true\nkey_file = \"{}\"\n",
        monitor_key("errors")
    );
    let own = "[census.publish]\nenabled = true\n";
    let to = "relays = [\"wss://out.example.com\"]\n";
    let no_relay = "[serve]\nsurfaces = [\"web\", \"api\"]\n";
    let cases = [
        ("auth", "auth = \"yes\"\n", String::new(), "type", 3, "collect.auth"),
        ("i2p", "networks = [\"i2p\"]\n", String::new(), "later-release", 3, "collect.networks[0]"),
        ("loki", "networks = [\"clearnet\", \"loki\"]\n", String::new(), "later-release", 3, "collect.networks[1]"),
        ("publish-relays", "", format!("{publish}{no_relay}"), "publish-relays", 6, "census.publish.enabled"),
        ("publish-empty", "", format!("{publish}relays = []\n{no_relay}"), "publish-relays", 6, "census.publish.enabled"),
        ("no-key", "", format!("{own}{to}vantage = \"\"\n"), "key-file", 6, "census.publish.enabled"),
        ("auth-no-key", "auth = \"on\"\n", String::new(), "key-file", 3, "collect.auth"),
        ("probe-no-key", "", "[census]\nwrite_probe = true\n".into(), "key-file", 6, "census.write_probe"),
        ("vantage", "", "[census.publish]\nvantage = \"u\"\n".into(), "geohash", 6, "census.publish.vantage"),
        ("vantage-letter", "", "[census.publish]\nvantage = \"ua\"\n".into(), "geohash", 6, "census.publish.vantage"),
        ("vantage-upper", "", "[census.publish]\nvantage = \"U0\"\n".into(), "geohash", 6, "census.publish.vantage"),
        ("vantage-type", "", "[census.publish]\nvantage = 0\n".into(), "type", 6, "census.publish.vantage"),
        ("flag", "", "[census]\nwrite_probe = \"true\"\n".into(), "type", 6, "census.write_probe"),
        ("database", "", "[census]\ngeo_database = \"GeoLite2.tar.gz\"\n".into(), "type", 6, "census.geo_database"),
        ("publish-relay", "", format!("{publish}relays = [\"wss://10.0.0.1\"]\n"), "url-rules", 8, "census.publish.relays[0]"),
        ("publish-key", "", "[census.publish]\nenable = true\n".into(), "unknown-key", 6, "enable"),
        ("publish-table", "", "[census]\npublish = true\n".into(), "type", 6, "census.publish"),
        ("quoted-table", "", "[\"census.publish\"]\nenabled = true\n".into(), "unknown-key", 5, "census.publish"),
        ("canary", "", format!("[census]\ncanary = [\"{ONION}\"]\n"), "network", 6, "census.canary"),
        ("canary-tor", "networks = [\"clearnet\", \"tor\"]\n", format!("[census]\ncanary = [\"{ONION}\"]\n"), "network", 7, "census.canary"),
        ("onion", "networks = [\"clearnet\"]\n", format!("[census.publish]\nrelays = [\"{ONION}\"]\n"), "network", 7, "census.publish.relays"),
        ("clearnet", "networks = [\"tor\"]\n", String::new(), "network", 2, "collect.relays"),
        ("key-in-file", "", format!("[census.publish]\nkey_file = \"{HEX}\"\n"), "secret-key", 6, "census.publish.key_file"),
        ("nsec-in-file", "", format!("[census.publish]\nkey_file = \"{NSEC}\"\n"), "secret-key", 6, "census.publish.key_file"),
        ("directory-key", "", "[census]\ndirectories = [{ name = \"a\", url = \"https://a.org\", at = \"x\" }]\n".into(), "unknown-key", 6, "at"),
        ("directory-part", "", "[census]\ndirectories = [{ name = \"a\", url = \"https://a.org\" }]\n".into(), "directory", 6, "census.directories[0]"),
        ("directory-url", "", "[census]\ndirectories = [{ name = \"a\", url = \"https://u:pass@a.org\", path = \"$.x\" }]\n".into(), "directory", 6, "census.directories[0].url"),
        ("directory-name", "", "[census]\ndirectories = [{ name = \"a b\", url = \"https://a.org\", path = \"$.x\" }]\n".into(), "directory", 6, "census.directories[0].name"),
        ("directory-twice", "", "[census]\ndirectories = [{ name = \"a\", url = \"https://a.org\", path = \"$.x\" }, { name = \"a\", url = \"https://b.org\", path = \"$.x\" }]\n".into(), "directory", 6, "census.directories[1].name"),
        ("directory-path", "", "[census]\ndirectories = [{ name = \"a\", url = \"https://a.org\", path = \"relays[0]\" }]\n".into(), "directory", 6, "census.directories[0].path"),
        ("directory-local", "", "[census]\ndirectories = [{ name = \"a\", url = \"http://127.0.0.1/list\", path = \"$\" }]\n".into(), "directory", 6, "census.directories[0].url"),
        ("directory-type", "", format!("[census]\ndirectories = \"{TOKEN_URL}\"\n"), "type", 6, "census.directories"),
        ("directory-text", "", format!("[census]\ndirectories = [\"{TOKEN_URL}\"]\n"), "type", 6, "census.directories[0]"),
        ("directory-token", "", format!("[census]\ndirectories = [{{ name = \"a\", url = \"{TOKEN_URL}\", path = 1 }}]\n"), "directory", 6, "census.directories[0].path"),
    ];
    for (case, collect, tables, rule, line, key) in cases {
        let path = whole(case, collect, &tables);
        let (code, doc) = check(&path, &[]);
        assert_eq!(code, 2, "{case}: {doc}");
        let [error] = findings(&doc, "errors")[..] else {
            panic!("{case}: {doc}");
        };
        assert_eq!(
            (&error["rule"], &error["line"], &error["key"]),
            (&rule.into(), &line.into(), &key.into()),
            "{case}"
        );
        let message = error["message"].as_str().unwrap();
        assert!(
            [
                "write",
                "make one",
                "remove",
                "did you mean",
                "must be a table"
            ]
            .iter()
            .any(|fix| message.contains(fix)),
            "{case}: {message}"
        );
        let (_, text) = shown(&path, &[]);
        assert!(
            text.contains(&format!("bigbrotr.toml:{line}:")),
            "{case}: {text}"
        );
        let all = format!("{doc}{text}");
        assert!(
            ![&NSEC[6..], HEX, "pass@", "t0ken"]
                .iter()
                .any(|secret| all.contains(secret)),
            "{case}: {all}"
        );
    }

    let list = format!(
        "[census]\ndirectories = [{{ name = \"a\", url = \"{TOKEN_URL}\", path = \"$.relays\" }}]\n"
    );
    let path = whole("directory", "", &list);
    let (code, doc) = check(&path, &[]);
    assert_eq!(code, 0, "{doc}");
    let shown = format!("{doc}{}", shown(&path, &[]).1);
    assert!(
        shown.contains("https://lists.example.org") && !shown.contains("t0ken"),
        "{shown}"
    );

    // What the rows ask for: the key files, in each of the two places.
    let on = whole(
        "on",
        "auth = \"on\"\n",
        &format!("[census]\nwrite_probe = true\n{own}{to}vantage = \"u0\"\n"),
    );
    let (code, doc) = check(&on, &[]);
    assert_eq!(
        (code, findings(&doc, "errors").len()),
        (2, 3),
        "all errors of a phase come out together: {doc}"
    );
    let folder = on.with_file_name("secrets");
    std::fs::create_dir_all(folder.join("identity_key")).unwrap();
    key_beside(&folder.join("x"), "probe_key", HEX);
    let with = |env: &[(&str, &Path)]| {
        let (code, text) = run(&on, &[], true, &Host { env, ..PLAIN });
        let doc: Value = serde_json::from_str(&text).unwrap();
        (code, findings(&doc, "errors").len())
    };
    let secrets = ("BIGBROTR_SECRETS_DIR", folder.as_path());
    assert_eq!(with(&[secrets]), (2, 2), "a folder is no key file");
    std::fs::remove_dir(folder.join("identity_key")).unwrap();
    key_beside(&folder.join("x"), "identity_key", SEVEN);
    assert_eq!(with(&[secrets]), (0, 0));
    let probe = folder.join("probe_key");
    let gone = folder.join("gone");
    let identity = folder.join("identity_key");
    let identity = ("BIGBROTR_IDENTITY_KEY_FILE", identity.as_path());
    assert_eq!(
        with(&[identity, ("BIGBROTR_PROBE_KEY_FILE", &probe)]),
        (0, 0)
    );
    assert_eq!(with(&[secrets, ("BIGBROTR_PROBE_KEY_FILE", &gone)]), (2, 1));

    // Another key to publish with needs no identity key.
    let other = whole(
        "other-key",
        "",
        &format!(
            "{own}{to}key_file = \"{}\"\nvantage = \"\"\n",
            monitor_key("other")
        ),
    );
    assert_eq!(check(&other, &["--strict"]).0, 0);
    // One that is not there signs nothing. `/run/secrets` is the folder of the secrets in this command too.
    let mounted = whole(
        "mounted-key",
        "",
        &format!("{own}{to}key_file = \"/run/secrets/monitor_key\"\nvantage = \"\"\n"),
    );
    let of_mounted = |env: &[(&str, &Path)]| {
        let (code, text) = run(&mounted, &[], true, &Host { env, ..PLAIN });
        let doc: Value = serde_json::from_str(&text).unwrap();
        (code, doc["errors"].to_string())
    };
    let (code, errors) = of_mounted(&[secrets]);
    assert_eq!(code, 2);
    assert!(errors.contains("there is no file"), "{errors}");
    key_beside(&folder.join("x"), "monitor_key", NSEC);
    std::fs::remove_file(folder.join("probe_key")).unwrap();
    assert_eq!(of_mounted(&[secrets]).0, 0);

    // The census does not start on a publication with no relay; collect does not read those keys.
    let bad = whole(
        "role",
        "",
        &format!("{publish}[serve]\nsurfaces = [\"api\"]\n"),
    );
    let of = |service| for_role(&bad, service, today(), Some(Ok(fixture(3_000_000))));
    let errors = of(Service::Census).unwrap_err();
    assert_eq!(errors[0].rule, "publish-relays");
    assert!(of(Service::Collect).is_ok());
}

/// Property (`key_file_rules` and `key_file_format` for the `probe_key`): with `write_probe = true` a key file that breaks
/// a file rule or the key format is one error at the line of the value, with the file and the rule and no byte of the
/// key; the two forms of a key pass; a file that no value needs is no error. Source of truth: "Key file format" and
/// "File rules" of docs/spec/security.md#secrets, and the vector test of NIP-19.
#[test]
fn probe_key_files() {
    use std::os::unix::fs::PermissionsExt;
    let on = whole("probe-files", "", "[census]\nwrite_probe = true\n");
    let off = whole("probe-unused", "", "");
    let of = |path: &Path, key: &Path| {
        let env = [("BIGBROTR_PROBE_KEY_FILE", key)];
        let (code, text) = run(path, &[], true, &Host { env: &env, ..PLAIN });
        let doc: Value = serde_json::from_str(&text).unwrap();
        (code, doc)
    };
    for (name, text) in [("nsec", NSEC), ("hex", HEX), ("upper", &HEX.to_uppercase())] {
        let (code, doc) = of(&on, &key_beside(&on, name, &format!("{text}\n")));
        assert_eq!(code, 0, "{name}: {doc}");
    }
    let readable = key_beside(&on, "readable", HEX);
    std::fs::set_permissions(&readable, std::fs::Permissions::from_mode(0o640)).unwrap();
    let fifo = on.with_file_name("fifo");
    let made = std::process::Command::new("mkfifo").arg(&fifo).status();
    assert!(made.unwrap().success());
    std::fs::set_permissions(&fifo, std::fs::Permissions::from_mode(0o600)).unwrap();
    for (key, why) in [
        (readable, "mode 0640"),
        (fifo, "a FIFO, not a regular file"),
        (
            key_beside(&on, "large", &"0".repeat(5000)),
            "more than 4096 bytes",
        ),
        (on.with_file_name("gone"), "bigbrotr key new probe"),
        (key_beside(&on, "npub", NPUB), "an npub, a public key"),
        (
            key_beside(&on, "short", &HEX[1..]),
            "63 hex characters, not 64",
        ),
        (
            key_beside(&on, "space", &format!("{} {}", &HEX[..32], &HEX[32..])),
            "a space",
        ),
        (
            key_beside(&on, "lines", &format!("{NSEC}\n{HEX}\n")),
            "more than one line",
        ),
    ] {
        let (code, doc) = of(&on, &key);
        let errors = findings(&doc, "errors");
        assert_eq!((code, errors.len()), (2, 1), "{why}: {doc}");
        assert_eq!(errors[0]["rule"], "key-file");
        assert_eq!(errors[0]["key"], "census.write_probe");
        assert_eq!(errors[0]["line"], 6);
        let message = errors[0]["message"].as_str().unwrap();
        assert!(
            message.starts_with("write_probe = true needs the probe key") && message.contains(why),
            "{message}"
        );
        let all = doc.to_string();
        assert!(
            !all.contains(&HEX[33..]) && !all.contains(&NSEC[20..]),
            "{all}"
        );
        assert_eq!(of(&off, &key).0, 0, "{why}: nothing needs it");
    }
}

/// Property: the row of a boolean shows its value, the one of the file as the default, on a terminal and in a pipe; this
/// build does what each says, so none has a "not applied in this build". Source of truth: the values written here and
/// docs/spec/config.md#config-check.
#[test]
fn boolean_rows() {
    let tables =
        "[census]\nwrite_probe = false\n[census.publish]\nenabled = false\nextended = true\n";
    let path = whole("booleans", "", tables);
    let rows = [
        ("census.write_probe", "false", "bigbrotr.toml:6"),
        ("census.publish.enabled", "false", "bigbrotr.toml:8"),
        ("census.publish.extended", "true", "bigbrotr.toml:9"),
        ("rank.publish.enabled", "false", "default"),
    ];
    let (_, text) = run(&path, &[], false, &PLAIN);
    let (doc, terminal) = on_terminal(&path, &[]);
    for (key, shown, origin) in rows {
        let of = |v: &&Setting| v.key == key;
        let row = doc.values.iter().find(of).unwrap();
        assert_eq!(row.value.to_string(), shown, "{key}");
        assert_eq!(row.not_applied, None, "{key}");
        let line = format!("{key}\t{shown}\t{origin}");
        assert!(text.lines().any(|l| l.starts_with(&line)), "{line}: {text}");
        let (_, name) = key.rsplit_once('.').unwrap();
        let words = [name, shown, origin];
        let same = |l: &str| l.split_whitespace().eq(words);
        assert!(terminal.lines().any(same), "{words:?}: {terminal}");
    }
}

/// Property: one key as the probe key and the identity key, or as the probe key and the key of `key_file`, also once in
/// the `nsec` and once in the hex form, is an error with its npub, whether a value uses the keys or not; three keys
/// pass. Source of truth: "One separation rule" of docs/spec/security.md#secrets and the vector test of NIP-19.
#[test]
fn probe_key_is_not_identity_key() {
    let publish = "[census.publish]\nenabled = true\nrelays = [\"wss://out.example.com\"]\nvantage = \"\"\n\
                   key_file = \"/run/secrets/monitor_key\"\n";
    let probe = "[census]\nwrite_probe = true\n";
    for (case, auth, tables, identity, monitor, own, apart) in [
        (
            "identity",
            "auth = \"on\"\n",
            probe.to_owned(),
            NSEC,
            SEVEN,
            HEX,
            false,
        ),
        (
            "identity-alone",
            "",
            probe.to_owned(),
            HEX,
            SEVEN,
            HEX,
            false,
        ),
        ("unused", "", String::new(), HEX, SEVEN, NSEC, false),
        (
            "key-file",
            "",
            format!("{probe}{publish}"),
            SEVEN,
            NSEC,
            HEX,
            false,
        ),
        (
            "apart",
            "auth = \"on\"\n",
            format!("{probe}{publish}"),
            SEVEN,
            THREE,
            HEX,
            true,
        ),
    ] {
        let path = whole(&format!("one-key-{case}"), auth, &tables);
        let folder = path.with_file_name("secrets");
        std::fs::create_dir_all(&folder).unwrap();
        for (name, key) in [
            ("identity_key", identity),
            ("monitor_key", monitor),
            ("probe_key", own),
        ] {
            key_beside(&folder.join("x"), name, key);
        }
        let env = [("BIGBROTR_SECRETS_DIR", folder.as_path())];
        let (code, text) = run(&path, &[], true, &Host { env: &env, ..PLAIN });
        let doc: Value = serde_json::from_str(&text).unwrap();
        let errors = findings(&doc, "errors");
        if apart {
            assert_eq!((code, errors.len()), (0, 0), "{case}: {doc}");
            continue;
        }
        assert_eq!((code, errors.len()), (2, 1), "{case}: {doc}");
        assert_eq!(errors[0]["rule"], "key-separation", "{case}");
        let message = errors[0]["message"].as_str().unwrap();
        assert!(message.contains("bigbrotr key new probe"), "{message}");
        assert!(message.contains(NPUB), "{message}");
        assert!(
            !text.contains(&HEX[8..]) && !text.contains(&NSEC[8..]),
            "{text}"
        );
    }
}

/// Property: a geo database that holds countries alone is one warning at its line; one with places, and a file that
/// cannot be read here, give none. Source of truth: docs/spec/census.md#geo; the files are written by the test.
#[test]
fn geo_file_with_no_place() {
    use mmdb::Value;
    let country = ("country", Value::Map(vec![("iso_code", Value::Text("IT"))]));
    let location = Value::Map(vec![
        ("latitude", Value::Double(41.5)),
        ("longitude", Value::Double(12.5)),
    ]);
    let at = |third| std::net::Ipv4Addr::new(192, 0, 2, third);
    for (case, bytes, warned) in [
        (
            "country",
            Some(vec![(at(0), 24, Value::Map(vec![country.clone()]))]),
            true,
        ),
        (
            "city",
            Some(vec![
                (at(0), 25, Value::Map(vec![country.clone()])),
                (
                    at(128),
                    25,
                    Value::Map(vec![country, ("location", location)]),
                ),
            ]),
            false,
        ),
        ("missing", None, false),
    ] {
        let path = whole(&format!("geo-{case}"), "", "");
        let database = path.with_file_name(format!("{case}.mmdb"));
        if let Some(prefixes) = bytes {
            std::fs::write(&database, mmdb::file("Test", 1_750_000_000, &prefixes)).unwrap();
        }
        let table = format!("[census]\ngeo_database = \"{}\"\n", database.display());
        let path = whole(&format!("geo-{case}"), "", &table);
        let (code, doc) = check(&path, &["--strict"]);
        assert_eq!(code, if warned { 3 } else { 0 }, "{case}: {doc}");
        let warnings = findings(&doc, "warnings");
        assert_eq!(warnings.len(), usize::from(warned), "{case}: {doc}");
        if let Some(warning) = warnings.first() {
            assert_eq!(warning["rule"], "geo-places");
            assert_eq!(warning["line"], 6);
        }
    }
}

/// Property: the publication of the monitor with `relays = []` is a warning at its line, for it has nothing to say;
/// with a relay to measure it is none. Source of truth: the warning column of docs/spec/config.md#errors and
/// docs/spec/census.md#scope.
#[test]
fn a_monitor_with_no_relay() {
    let publish = format!(
        "[census.publish]\nenabled = true\nvantage = \"\"\nrelays = [\"wss://out.example.com\"]\nkey_file = \"{}\"\n",
        monitor_key("no-relay")
    );
    for (case, collect, warned) in [
        ("none", "[collect]\nrelays = []\n", true),
        ("one", RELAYS, false),
    ] {
        let path = named(
            &format!("outward-monitor-{case}"),
            &format!("{collect}{MEMORY}{publish}"),
        );
        let (code, doc) = check(&path, &["--strict"]);
        assert_eq!(code, if warned { 3 } else { 0 }, "{case}: {doc}");
        let warnings = findings(&doc, "warnings");
        assert_eq!(warnings.len(), usize::from(warned), "{case}: {doc}");
        if let Some(warning) = warnings.first() {
            assert_eq!(warning["rule"], "publish-relays");
            assert_eq!(warning["line"], 6);
            let message = warning["message"].as_str().unwrap();
            assert!(message.contains("has nothing to say"), "{message}");
        }
    }
}

/// Property: publication with no place for `vantage = "auto"` is the one warning, exit 3 with `--strict`; a geohash,
/// `""` and a database give none, nor does a file that publishes nothing; the vantage in force prints with publication
/// on. Source of truth: the warning column of docs/spec/config.md#errors and the row `vantage` of #census.
#[test]
fn vantage_unknown() {
    let key = format!(
        "[census.publish]\nenabled = true\nrelays = [\"wss://out.example.com\"]\nkey_file = \"{}\"\n",
        monitor_key("vantage")
    );
    for (case, tables, warned, vantage) in [
        ("auto", key.clone(), true, Some("auto")),
        (
            "cell",
            format!("{key}vantage = \"u0\"\n"),
            false,
            Some("u0"),
        ),
        ("none", format!("{key}vantage = \"\"\n"), false, Some("")),
        (
            "found",
            format!("[census]\ngeo_database = \"Country.mmdb\"\n{key}"),
            false,
            Some("auto"),
        ),
        (
            "off",
            "[census.publish]\nenabled = false\n".to_owned(),
            false,
            None,
        ),
    ] {
        let path = whole(&format!("vantage-{case}"), "", &tables);
        let (code, doc) = check(&path, &["--strict"]);
        assert_eq!(code, if warned { 3 } else { 0 }, "{case}: {doc}");
        let warnings = findings(&doc, "warnings");
        assert_eq!(warnings.len(), usize::from(warned), "{case}: {doc}");
        if let Some(warning) = warnings.first() {
            let message = warning["message"].as_str().unwrap();
            assert!(
                message.starts_with("vantage unknown: set [census.publish] vantage"),
                "{message}"
            );
        }
        let shown = value(&doc, "census.publish.vantage").map(|v| v["value"].as_str().unwrap());
        assert_eq!(shown, vantage, "{case}");
        on_terminal(&path, &[]);
    }
}

/// Property: with `"tor"` in `networks` 256 MiB of `memory` go to the proxy before the rest is given away, in the
/// document, on its line, in the computed need and in the share of a role; a Tor relay is then read. Without it no part
/// is that of the proxy. Source of truth: docs/spec/config.md#collect-most, by hand: the needs of 11 GB, the most of collect for
/// one relay, and the rest to ClickHouse.
#[test]
fn tor_fixed_part() {
    let onion =
        format!("networks = [\"clearnet\", \"tor\"]\n[census.publish]\nrelays = [\"{ONION}\"]\n");
    let path = whole("tor", &onion, "");
    let (code, doc) = check(&path, &["--strict"]);
    assert_eq!(code, 0, "{doc}");
    let part = |doc: &Value, service: &str| -> Option<u64> {
        let parts = doc["memory"]["parts"].as_array().unwrap();
        let part = parts.iter().find(|p| p["service"] == service)?;
        part["bytes"].as_u64()
    };
    assert_eq!(part(&doc, "tor"), Some(268_435_456));
    assert_eq!(part(&doc, "clickhouse"), Some(8_925_307_904));
    assert_eq!(part(&doc, "collect"), Some(1_068_059_136));
    let (_, text) = on_terminal(&path, &[]);
    assert!(text.contains("0.27 GB  the Tor proxy\n"), "{text}");
    assert_eq!(
        value(&doc, "collect.networks").unwrap()["value"],
        serde_json::json!(["clearnet", "tor"])
    );
    for service in [
        Service::Migrate,
        Service::Maintain,
        Service::Collect,
        Service::Census,
    ] {
        let start = for_role(&path, service, today(), Some(Ok(fixture(3_000_000)))).unwrap();
        assert!(start.config.tor(), "{service:?}");
    }

    let plain = whole("no-tor", "networks = [\"clearnet\", \"clearnet\"]\n", "");
    let (_, plain) = check(&plain, &[]);
    assert_eq!(part(&plain, "tor"), None);
    assert!(plain["collect"]["need_bytes"].as_u64() < doc["collect"]["need_bytes"].as_u64());
}

/// Property: `relays = []` passes, also with `--strict`: collect and census do not run, one note says why, and no
/// number speaks of a relay, an event of a day or a live socket. Source of truth: docs/spec/config.md#which-relays.
#[test]
fn only_imports_check() {
    let path = named("only-imports", &format!("[collect]\nrelays = []\n{MEMORY}"));
    let (code, doc) = check(&path, &["--strict"]);
    assert_eq!(code, 0, "{doc}");
    let line = "collect and census do not run: relays = [] names no relay; the record holds what you import";
    assert_eq!(doc["notes"], serde_json::json!([line]));
    assert_eq!(doc["estimate"]["collects"], false);
    for (part, key) in [
        ("collect", "relays"),
        ("collect", "sockets"),
        ("estimate", "events_per_day"),
        ("collect", "live_month_bytes"),
    ] {
        assert_eq!(doc[part][key], 0, "{part}.{key}");
    }
    let (_, text) = on_terminal(&path, &[]);
    assert!(
        text.contains("none: collect does not run\n") && !text.contains("\ncollect "),
        "{text}"
    );
}

/// Property: a file in which every kind is `skip` passes, also with `--strict`, and says that collect does not run, and
/// no number of it speaks of an event, a live socket or a need of collect. Keys of collect that an edit left there
/// change nothing of that; `provenance = "off"` still warns, and one rule that keeps a kind starts collect again. Source
/// of truth: docs/spec/config.md#questions (the answer `nothing`) and #shares (the needs without collect, 2.08 GB).
#[test]
fn monitor_only_check() {
    let skip = "default = \"skip\"\n[collect.kinds]\nencrypted = \"skip\"\n";
    let line =
        "collect does not run: every kind is skip; census measures the relays of [collect] relays";
    let left = "since = \"2 years\"\nkeep = \"6 months\"\nmax_event_size = \"200KB\"\n";
    let connections = "connections = 40\ntransfer_per_month = \"1GB\"\n";
    for (name, collect, tables) in [
        ("measure", skip.to_owned(), ""),
        (
            "measure-left",
            format!("{left}{skip}\"0\" = \"skip\"\n"),
            connections,
        ),
    ] {
        let path = whole(name, &collect, tables);
        let (code, doc) = check(&path, &["--strict"]);
        assert_eq!(code, 0, "{doc}");
        assert_eq!(doc["notes"], serde_json::json!([line]));
        assert_eq!(doc["estimate"]["collects"], false);
        for (part, key, number) in [
            ("collect", "need_bytes", 2_080_374_784_u64),
            ("collect", "sockets", 0),
            ("estimate", "events_per_day", 0),
            ("estimate", "history_bytes", 0),
            ("collect", "live_month_bytes", 0),
        ] {
            assert_eq!(doc[part][key], number, "{name}: {part}.{key}");
        }
        assert_eq!(doc["estimate"]["months_to_history_guard"], Value::Null);
        let (_, text) = shown(&path, &[]);
        assert!(text.contains(&format!("note\t{line}\n")), "{text}");
        let (_, text) = on_terminal(&path, &[]);
        for part in ["\ncollect ", "\ntraffic ", "\nestimate "] {
            assert!(!text.contains(part), "{part}: {text}");
        }
        let filters = text.lines().filter(|l| l.starts_with("filters "));
        let filters: Vec<&str> = filters.map(|l| l["filters ".len()..].trim()).collect();
        assert_eq!(filters, ["none: collect does not run"], "{text}");
    }
    let off = whole("measure-off", &format!("provenance = \"off\"\n{skip}"), "");
    assert_eq!(check(&off, &["--strict"]).0, 3);

    let one = whole("measure-one", &format!("{skip}\"1\" = \"meta\"\n"), "");
    let (code, doc) = check(&one, &[]);
    assert_eq!(
        (code, &doc["estimate"]["collects"]),
        (0, &Value::Bool(true))
    );
    assert!(!doc["notes"].to_string().contains("collect does not run"));
    let (_, text) = on_terminal(&one, &[]);
    assert!(text.contains("\ncollect "), "{text}");
}
