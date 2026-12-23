//! What a file sends out of the installation (docs/spec/config.md#identity, #auth, #census): the contact, AUTH, Tor,
//! the write probe and publication.

use super::*;
use crate::config::role::for_role;
use crate::config::{Service, identity};

const RELAYS: &str = "[collect]\nrelays = [\"wss://relay.example.com\"]\n";
const MEMORY: &str = "[resources]\nmemory = \"11GB\"\n";
/// The secret key of the first test vector of NIP-19, in both forms.
const NSEC: &str = "nsec1vl029mgpspedva04g90vltkh6fvh240zqtv9k0t9af8935ke9laqsnlfe5";
const HEX: &str = "67dea2ed018072d675f5415ecfaed7d2597555e202d85b3d65ea4e58d2d92ffa";
/// The public key of the vector test of NIP-19.
const NPUB: &str = "npub10elfcs4fr0l0r8af98jlmgdh9c8tcxjvz9qkw038js35mp4dma8qzvjptg";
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

fn findings<'a>(doc: &'a Value, of: &str) -> Vec<&'a Value> {
    doc[of].as_array().unwrap().iter().collect()
}

/// The value line of `key`.
fn value<'a>(doc: &'a Value, key: &str) -> Option<&'a Value> {
    let values = doc["values"].as_array().unwrap();
    values.iter().find(|v| v["key"] == key)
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
        assert_eq!(identity(&path).unwrap().contact.as_deref(), Some(contact));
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
        assert!(identity(&path).is_err(), "{line}");
    }

    for nip05 in ["_@example.org", "ops.team-1@relay.example.org", ""] {
        let path = of("nip05", &format!("nip05 = \"{nip05}\""));
        assert_eq!(check(&path, &[]).0, 0, "{nip05}");
    }
    let none = named("outward-gone", "").with_file_name("none.toml");
    assert!(identity(&none).unwrap().contact.is_none());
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
    let publish = "[census.publish]\nenabled = true\nkey_file = \"k\"\n";
    let own = "[census.publish]\nenabled = true\n";
    let to = "relays = [\"wss://out.example.com\"]\n";
    let cases = [
        ("auth", "auth = \"yes\"\n", String::new(), "type", 3, "collect.auth"),
        ("i2p", "networks = [\"i2p\"]\n", String::new(), "later-release", 3, "collect.networks[0]"),
        ("loki", "networks = [\"clearnet\", \"loki\"]\n", String::new(), "later-release", 3, "collect.networks[1]"),
        ("publish-relays", "", publish.into(), "publish-relays", 6, "census.publish.enabled"),
        ("publish-empty", "", format!("{publish}relays = []\n"), "publish-relays", 6, "census.publish.enabled"),
        ("no-key", "", format!("{own}{to}vantage = \"\"\n"), "key-file", 6, "census.publish.enabled"),
        ("auth-no-key", "auth = \"on\"\n", String::new(), "key-file", 3, "collect.auth"),
        ("probe-no-key", "", "[census]\nwrite_probe = true\n".into(), "key-file", 6, "census.write_probe"),
        ("vantage", "", "[census.publish]\nvantage = \"u\"\n".into(), "geohash", 6, "census.publish.vantage"),
        ("vantage-letter", "", "[census.publish]\nvantage = \"ua\"\n".into(), "geohash", 6, "census.publish.vantage"),
        ("vantage-upper", "", "[census.publish]\nvantage = \"U0\"\n".into(), "geohash", 6, "census.publish.vantage"),
        ("vantage-type", "", "[census.publish]\nvantage = 0\n".into(), "type", 6, "census.publish.vantage"),
        ("flag", "", "[census]\nwrite_probe = \"true\"\n".into(), "type", 6, "census.write_probe"),
        ("digits", "", "[census]\ngeohash_precision = 10\n".into(), "type", 6, "census.geohash_precision"),
        ("digits-minus", "", "[census]\ngeohash_precision = -1\n".into(), "type", 6, "census.geohash_precision"),
        ("database", "", "[census]\ngeo_database = \"GeoLite2.tar.gz\"\n".into(), "type", 6, "census.geo_database"),
        ("publish-relay", "", format!("{publish}relays = [\"wss://10.0.0.1\"]\n"), "url-rules", 8, "census.publish.relays[0]"),
        ("publish-key", "", "[census.publish]\nenable = true\n".into(), "unknown-key", 6, "enable"),
        ("publish-table", "", "[census]\npublish = true\n".into(), "type", 6, "census.publish"),
        ("quoted-table", "", "[\"census.publish\"]\nenabled = true\n".into(), "unknown-key", 5, "census.publish"),
        ("onion", "networks = [\"clearnet\"]\n", format!("[census]\ncanary = [\"{ONION}\"]\n"), "network", 7, "census.canary"),
        ("clearnet", "networks = [\"tor\"]\n", String::new(), "network", 2, "collect.relays"),
        ("key-in-file", "", format!("[census.publish]\nkey_file = \"{HEX}\"\n"), "secret-key", 6, "census.publish.key_file"),
        ("nsec-in-file", "", format!("[census.publish]\nkey_file = \"{NSEC}\"\n"), "secret-key", 6, "census.publish.key_file"),
        ("directory-key", "", "[census]\ndirectories = [{ name = \"a\", url = \"https://a.org\", at = \"x\" }]\n".into(), "unknown-key", 6, "at"),
        ("directory-part", "", "[census]\ndirectories = [{ name = \"a\", url = \"https://a.org\" }]\n".into(), "directory", 6, "census.directories[0]"),
        ("directory-url", "", "[census]\ndirectories = [{ name = \"a\", url = \"https://u:pass@a.org\", path = \"x\" }]\n".into(), "directory", 6, "census.directories[0].url"),
        ("directory-name", "", "[census]\ndirectories = [{ name = \"a b\", url = \"https://a.org\", path = \"x\" }]\n".into(), "directory", 6, "census.directories[0].name"),
        ("directory-twice", "", "[census]\ndirectories = [{ name = \"a\", url = \"https://a.org\", path = \"x\" }, { name = \"a\", url = \"https://b.org\", path = \"x\" }]\n".into(), "directory", 6, "census.directories[1].name"),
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
    std::fs::write(folder.join("probe_key"), "").unwrap();
    let with = |env: &[(&str, &Path)]| {
        let (code, text) = run(&on, &[], true, &Host { env, ..PLAIN });
        let doc: Value = serde_json::from_str(&text).unwrap();
        (code, findings(&doc, "errors").len())
    };
    let secrets = ("BIGBROTR_SECRETS_DIR", folder.as_path());
    assert_eq!(with(&[secrets]), (2, 2), "a folder is no key file");
    std::fs::remove_dir(folder.join("identity_key")).unwrap();
    std::fs::write(folder.join("identity_key"), "").unwrap();
    assert_eq!(with(&[secrets]), (0, 0));
    let probe = folder.join("probe_key");
    let gone = folder.join("gone");
    let identity = ("BIGBROTR_IDENTITY_KEY_FILE", probe.as_path());
    assert_eq!(
        with(&[identity, ("BIGBROTR_PROBE_KEY_FILE", &probe)]),
        (0, 0)
    );
    assert_eq!(with(&[secrets, ("BIGBROTR_PROBE_KEY_FILE", &gone)]), (2, 1));

    // Another key to publish with needs no identity key.
    let other = whole(
        "other-key",
        "",
        &format!("{own}{to}key_file = \"secrets/monitor_key\"\nvantage = \"\"\n"),
    );
    assert_eq!(check(&other, &["--strict"]).0, 0);

    // The census does not start on a publication with no relay; collect does not read those keys.
    let bad = whole("role", "", publish);
    let of = |service| for_role(&bad, service, today(), Some(Ok(fixture(3_000_000))));
    let errors = of(Service::Census).unwrap_err();
    assert_eq!(errors[0].rule, "publish-relays");
    assert!(of(Service::Collect).is_ok());
}

/// Property: publication with no place for `vantage = "auto"` is the one warning, exit 3 with `--strict`; a geohash,
/// `""` and a database give none, nor does a file that publishes nothing; the vantage in force prints with publication
/// on. Source of truth: the warning column of docs/spec/config.md#errors and the row `vantage` of #census.
#[test]
fn vantage_unknown() {
    let key = "[census.publish]\nenabled = true\nrelays = [\"wss://out.example.com\"]\nkey_file = \"k\"\n";
    for (case, tables, warned, vantage) in [
        ("auto", key.to_owned(), true, Some("auto")),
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

/// Property: with `"tor"` in `networks` 256 MiB come off `memory` before the shares, in the document, on the memory
/// line, in the computed need and in the share of a role; a Tor relay is then read. Without it the parts are those of
/// the table. Source of truth: step 1 of docs/spec/config.md#shares, by hand: 62/28/7/3% of 11 GB - 2 GiB - 256 MiB.
#[test]
fn tor_fixed_part() {
    let onion = format!("networks = [\"clearnet\", \"tor\"]\n[census]\ncanary = [\"{ONION}\"]\n");
    let path = whole("tor", &onion, "");
    let (code, doc) = check(&path, &["--strict"]);
    assert_eq!(code, 0, "{doc}");
    let m = &doc["memory"];
    assert_eq!(m["tor_bytes"], 268_435_456);
    assert_eq!(m["fixed_bytes"], 2_415_919_104_u64);
    assert_eq!(m["clickhouse_bytes"], 5_322_130_155_u64);
    assert_eq!(m["collect_bytes"], 2_403_542_650_u64);
    let (_, text) = on_terminal(&path, &[]);
    assert!(
        text.contains("fixed first: census 1.07 · maintain 1.07 · tor 0.27\n"),
        "{text}"
    );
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
    assert_eq!(plain["memory"]["tor_bytes"], 0);
    assert_eq!(plain["memory"]["fixed_bytes"], 2_147_483_648_u64);
    assert!(plain["collect"]["need_bytes"].as_u64() < doc["collect"]["need_bytes"].as_u64());
}

/// Property: a file in which every kind is `skip` passes, also with `--strict`, and says that collect does not run, and
/// no number of it speaks of an event, a live socket or a need of collect. Keys of collect that an edit left there
/// change nothing of that; `provenance = "off"` still warns, and one rule that keeps a kind starts collect again. Source
/// of truth: docs/spec/config.md#questions (the answer `nothing`) and #shares (the fixed part, 2 GiB).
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
            ("collect", "need_bytes", 2 * 1_073_741_824_u64),
            ("collect", "sockets", 0),
            ("estimate", "events_per_day", 0),
            ("estimate", "history_bytes", 0),
            ("traffic", "live_month_bytes", 0),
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
        assert_eq!(filters, ["no kind: collect does not run"], "{text}");
    }
    let off = whole("measure-off", &format!("provenance = \"off\"\n{skip}"), "");
    assert_eq!(check(&off, &["--strict"]).0, 3);

    let one = whole("measure-one", &format!("{skip}\"1\" = \"meta\"\n"), "");
    let (code, doc) = check(&one, &["--strict"]);
    assert_eq!(
        (code, &doc["estimate"]["collects"]),
        (0, &Value::Bool(true))
    );
    assert!(!doc["notes"].to_string().contains("collect does not run"));
    let (_, text) = on_terminal(&one, &[]);
    assert!(text.contains("\ncollect "), "{text}");
}
