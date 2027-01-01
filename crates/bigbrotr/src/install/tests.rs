#![allow(clippy::unwrap_used)]

use std::collections::BTreeMap;

use super::made::{Inputs, Made, is_made, made};
use super::{COMPOSE, RUNNING, WRAPPER, secrets};
use crate::settings::File;
use crate::settings::tests::{ONLY_MEASURES, fit, read};

const PASSWORD: &str = "the-password-of-an-engine";

/// What `apply` makes of a file with `text` in a folder with new secrets.
fn of(text: &str) -> Made {
    with(text, "")
}

/// The same, once the secret file `changed` has other bytes.
fn with(text: &str, changed: &str) -> Made {
    let file: File = read(text);
    assert_eq!(file.errors, [], "{text}");
    let users = ["admin", "collect", "census", "reader", "reader_public"];
    let secrets = secrets::Read {
        new: vec![("ch_admin".to_owned(), PASSWORD.as_bytes().to_vec())],
        passwords: users
            .map(|user| (user, super::sha256(user.as_bytes())))
            .into(),
        npub: Some("npub1example".to_owned()),
    };
    let (_, fit) = fit(text, 32);
    let inputs = Inputs {
        file: &file,
        fit: &fit,
        cores: 8,
        user: (1000, 1000),
        image: "ghcr.io/bigbrotr/bigbrotr:0.0.0",
        secrets: &secrets,
        secret: &|name| format!("{name}{}", name == changed).into_bytes(),
        has: &|name| name == "notify_url",
    };
    made(&inputs).map_err(|refusal| refusal.what).unwrap()
}

fn text<'a>(made: &'a Made, path: &str) -> &'a str {
    &made
        .files
        .iter()
        .find(|file| file.path == path)
        .unwrap()
        .text
}

const EVERYTHING: &str = "\
[collect]
networks = [\"clearnet\", \"tor\"]
log_in = true
[machine]
data = \"/srv/big \\\"brotr\\\" $HOME\"
[serve]
url = \"https://observatory.example.org\"
https = true
[backup]
to = \"file:///mnt/usb/bigbrotr\"
[alerts]
prometheus = true
[census]
write_probe = true
geo_database = \"places/country.mmdb\"
";

/// The services that run are those that the settings need, and nothing of the template is left in a file.
#[test]
fn the_services_of_some_settings() {
    let least = [
        "clickhouse",
        "maintain",
        "migrate",
        "postgres",
        "reader",
        "serve",
    ];
    let with = |more: &[&'static str]| {
        let mut all = [&least[..], more].concat();
        all.sort_unstable();
        all
    };
    for (settings, services) in [
        ("", with(&["census", "collect"])),
        (ONLY_MEASURES, with(&["census"])),
        ("[collect]\nrelays = []", with(&[])),
        (
            EVERYTHING,
            with(&["census", "collect", "prometheus", "proxy", "tor"]),
        ),
    ] {
        let made = of(settings);
        let mut names: Vec<&str> = made.hashes.iter().map(|(name, _)| *name).collect();
        names.sort_unstable();
        assert_eq!(names, services, "{settings}");
        for file in &made.files {
            let left = file.text.split('@').skip(1).step_by(2);
            let is_name = |word: &str| {
                !word.is_empty() && word.bytes().all(|b| b.is_ascii_lowercase() || b == b'_')
            };
            let left: Vec<&str> = left.filter(|word| is_name(word)).collect();
            assert!(left.is_empty(), "{}: {left:?}", file.path);
            assert!(
                !file.text.contains("#if ") && !file.text.contains("#list "),
                "{}",
                file.path
            );
        }
    }
}

/// A service starts again when something that it reads has changed, and only then.
#[test]
fn a_change_starts_its_readers_again() {
    let hashes =
        |settings: &str| -> BTreeMap<&str, String> { of(settings).hashes.into_iter().collect() };
    let old = hashes("");
    for (settings, readers) in [
        ("# a comment\n[serve]\nport = 7070", &[][..]),
        ("[machine]\nbandwidth = \"20MB/s\"", &["collect"]),
        ("[machine]\nsql_port = 18123", &["clickhouse"]),
        ("[alerts]\nnotify = \"all\"", &["maintain"]),
        ("[census]\ncanary = [\"wss://nos.lol\"]", &["census"]),
        ("[serve]\narrivals = \"60 days\"", &["maintain"]),
        (
            "[serve]\naccess = \"public\"\ntrusted_proxies = [\"10.0.0.5\"]",
            &["census", "serve"],
        ),
    ] {
        let new = hashes(settings);
        let other: Vec<&str> = new
            .keys()
            .copied()
            .filter(|name| new[name] != old[name])
            .collect();
        assert_eq!(other, readers, "{settings}");
    }
    for (secret, readers) in [
        ("notify_url", &["maintain"][..]),
        ("ch_collect", &["collect"]),
        ("serve_cookie_key", &["serve"]),
        ("serve_tokens", &[]),
        ("pg_reader", &["migrate", "reader"]),
    ] {
        let new: BTreeMap<&str, String> = with("", secret).hashes.into_iter().collect();
        let other: Vec<&str> = new
            .keys()
            .copied()
            .filter(|name| new[name] != old[name])
            .collect();
        assert_eq!(other, readers, "{secret}");
    }
}

/// What others must not see stands in files for their owner alone: a password, a relay with a secret path. The services
/// get no comment of the person.
#[test]
fn a_secret_is_in_private_files_alone() {
    let path = "5ec2e7".repeat(10) + "abcd";
    let settings = format!("# my note\n[collect]\nrelays = [\"wss://nos.lol/{path}\"]");
    let made = of(&settings);
    for file in &made.files {
        let is_secret = file.text.contains(PASSWORD) || file.text.contains(&path);
        assert!(!is_secret || file.mode == super::PRIVATE, "{}", file.path);
        assert_eq!(
            file.text.contains(PASSWORD),
            file.path == "secrets/ch_admin",
            "{}",
            file.path
        );
    }
    assert!(text(&made, RUNNING).contains(&path) && !text(&made, RUNNING).contains("my note"));
}

/// A person's edit of `compose.yaml` is seen, wherever it is.
#[test]
fn an_edit_is_seen() {
    let made = of("");
    let compose = text(&made, COMPOSE);
    assert!(is_made(compose));
    assert!(
        compose
            .lines()
            .next()
            .unwrap()
            .contains("compose.override.yaml")
    );
    let changed = compose.replace("mem_limit: 256m", "mem_limit: 512m");
    assert_ne!(changed, compose);
    for edited in [
        changed,
        format!("{compose}# mine\n"),
        "services: {}\n".to_owned(),
        String::new(),
    ] {
        assert!(!is_made(&edited));
    }
    assert!(text(&made, WRAPPER).starts_with("#!/bin/sh\n"));
}

/// The image is the program alone, for no root, of a toolchain that is named by its digest.
#[test]
fn the_image_is_the_program_alone() {
    let recipe = include_str!("../../../../Dockerfile");
    let toolchain = include_str!("../../../../rust-toolchain.toml");
    let toolchain: toml::Table = toml::from_str(toolchain).unwrap();
    let version = toolchain["toolchain"]["channel"].as_str().unwrap();
    let lines: Vec<&str> = recipe
        .lines()
        .filter(|line| !line.starts_with('#'))
        .collect();
    let bases: Vec<&str> = lines
        .iter()
        .filter_map(|line| line.strip_prefix("FROM "))
        .collect();
    let [build, "scratch AS binary", "scratch"] = bases[..] else {
        panic!("{bases:?}");
    };
    assert!(
        build.starts_with(&format!("rust:{version}-alpine@sha256:")),
        "{build}"
    );
    let last = lines
        .iter()
        .rposition(|line| *line == "FROM scratch")
        .unwrap();
    let copies: Vec<&&str> = lines[last..]
        .iter()
        .filter(|line| line.starts_with("COPY"))
        .collect();
    assert_eq!(
        copies,
        [&"COPY --from=build /bigbrotr /usr/local/bin/bigbrotr"]
    );
    assert!(lines[last..].contains(&"USER 65532:65532"));
}
