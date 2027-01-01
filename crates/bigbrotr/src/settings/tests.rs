#![allow(clippy::unwrap_used, clippy::panic)]

use std::path::Path;

use bigbrotr_core::Kind;
use bigbrotr_core::keep::{Events, Since, Stored};
use bigbrotr_core::policy::Selector;
use bigbrotr_core::service::Service;

use super::fit::{Fit, Layout, PARTS, Split, auto_memory};
use super::forecast::Forecast;
use super::seeds::{self, Seeds};
use super::size::GB;
use super::table::TABLES;
use super::*;
use crate::date::Date;

/// Two relays that an installation starts from.
pub(crate) fn seeds() -> Seeds {
    let text = "# date: 2027-01-20\n# network_rate: 3000000\n# relays_per_event: 9.69\n\
                wss://relay.damus.io  # 0.178 1\nwss://nos.lol  # 0.3 1.2\n";
    seeds::parse(text).unwrap()
}

pub(crate) fn read(text: &str) -> File {
    File::parse(Path::new("bigbrotr.toml"), text.to_owned())
}

/// The settings of a file with no error.
pub(crate) fn of(text: &str) -> Settings {
    let errors = |errors: Vec<Finding>| panic!("{errors:?}");
    read(text).sound().unwrap_or_else(errors)
}

/// The same with what they become in `gb` GB.
pub(crate) fn fit(text: &str, gb: u64) -> (Settings, Fit) {
    let settings = of(text);
    let fit = Fit::of(&settings, gb * GB, &seeds());
    (settings, fit)
}

/// An installation that keeps no event: it measures the relays.
pub(crate) const ONLY_MEASURES: &str =
    "[keep]\nkinds = { encrypted = \"not kept\", others = \"not kept\" }\n";

/// Another value than the default, for every setting.
const OTHER: &str = "\
[collect]
relays = [\"wss://nos.lol\", \"wss://relay.damus.io\"]
networks = [\"clearnet\", \"tor\"]
log_in = true
[keep]
events = \"18mo\"
text_max = \"16KiB\"
kinds = { \"7\" = \"without text\", \"30000-30099\" = \"not kept\" }
[search]
kinds = [1, 30023]
[identity]
name = \"Example \\\"one\\\"\"
contact = \"mailto:me@example.org\"
nip05 = \"_@example.org\"
licence = \"CC0-1.0\"
[machine]
memory = \"32GB\"
cores = 4
disk_free = \"200GB\"
data = \"/srv/bigbrotr\"
bandwidth = \"20MB/s\"
transfer_per_month = \"2TB\"
new_connections_per_second = 2
own_hosts = [\"relay.example.org\"]
quiet_hour = \"03:30+02:00\"
connections = 900
questions_at_once = 3
read_again_percent = 10
memory_parts = { clickhouse = \"8GB\" }
sql_port = 18123
project = \"second\"
edge_subnet = \"10.9.8.0/28\"
ipv6 = false
mtu = 1400
[serve]
access = \"public\"
doors = [\"web\", \"api\"]
url = \"https://observatory.example.org\"
https = true
port = 8080
trusted_proxies = [\"10.0.0.5\"]
arrivals = \"60 days\"
allowed_origins = [\"https://app.example.org\"]
[backup]
to = \"file:///mnt/usb/bigbrotr\"
days = \"90 days\"
[alerts]
notify = \"all\"
prometheus = true
[rank]
seeds = [\"3bf0c63fcb93463407af97a5e5ee64fa883d107ef9e558472c4eb9aaaefa459d\"]
publish = true
publish_to = [\"wss://nos.lol\"]
[census]
canary = [\"wss://nos.lol\"]
write_probe = true
geo_database = \"places.mmdb\"
asn_database = \"networks.mmdb\"
[monitor]
publish = true
publish_to = [\"wss://nos.lol\"]
place = \"u0\"
key_file = \"secrets/census_key\"
";

/// Every setting reads what it writes: its default, and another value, in the file of the services and in the one of a
/// person.
#[test]
fn every_setting_comes_back() {
    for table in TABLES {
        for row in table.rows {
            let file = read(&format!(
                "[{}]\n{} = {}\n",
                table.name,
                row.name,
                row.default()
            ));
            assert_eq!(file.errors, [], "{}", row.path());
            assert_eq!(file.settings.text(), "", "{}", row.path());
        }
    }
    let settings = of(OTHER);
    // The text of every age is stored yet.
    for row in rows().filter(|row| row.path() != "keep.text") {
        assert_ne!(
            (row.write)(&settings),
            row.default(),
            "{} is not in the test",
            row.path()
        );
    }
    let text = settings.text();
    assert_eq!(of(&text).text(), text);
    assert_eq!(of(&write::file(&settings, &[])).text(), text);
}

/// The file that `init` writes says every setting that people need, and sets none but those that it was asked for.
#[test]
fn the_new_file() {
    let text = write::file(defaults(), &["collect.relays"]);
    assert!(text.contains("\nrelays = \"discovered\"\n"), "{text}");
    assert!(text.contains("\n# events = \"all\"\n"), "{text}");
    assert!(
        text.lines().all(|line| line.chars().count() <= 110),
        "{text}"
    );
    let rare: Vec<&str> = rows()
        .filter(|row| row.is_rare)
        .map(|row| row.name)
        .collect();
    for row in rows().filter(|row| !rare.contains(&row.name)) {
        let line = |mark: &str| text.contains(&format!("\n{mark}{} = ", row.name));
        assert!(line("") || line("# "), "{}", row.path());
    }
    assert_eq!(of(&text).text(), "");
}

/// What is wrong is said with its line, its setting and what it takes.
#[test]
fn wrong_values() {
    let cases = [
        (
            "[keep]\nevents = \"3 weaks\"",
            "line 2, events in [keep]: \"3 weaks\"",
        ),
        (
            "[collect]\nrelays = [\n  \"wss://nos.lol\",\n  \"http://nos.lol\",\n]",
            "line 4, relays in [collect]: ",
        ),
        ("[collect]\nrelay = []", "did you mean relays?"),
        ("[collects]\nrelays = []", "did you mean [collect]?"),
        (
            "[collect]\nmemory = \"8GB\"",
            "memory is a setting of [machine]",
        ),
        (
            "[backup]\nbackup_credentials = \"a b\"",
            "the file secrets/backup_credentials",
        ),
        ("[machine]\nmemory = 8", "line 2, memory in [machine]: "),
        ("[machine]\nmemory = \"1GB\"", "need at least 3GB"),
        (
            "[machine]\nmemory_parts = { clickhouse = \"1MB\" }",
            "clickhouse does not work with less",
        ),
        (
            "[serve]\nhttps = true",
            "https in [serve]: it needs the address",
        ),
        ("[rank]\npublish = true", "there is no ranking to publish"),
        (
            "[serve]\nurl = \"https://a.example\"\n[collect]\nrelays = [\"wss://a.example/relay\"]",
            "the relay of this installation",
        ),
        (
            "[collect]\nrelays = [\"ws://[::1]:7777\"]",
            "line 2, relays in [collect]: ",
        ),
        (
            "[keep]\nevents = \"all\"\nevents = \"new\"",
            "line 3, events stands twice in its table",
        ),
        (
            "[serve]\nport = 7171\n[keep]\n[serve]\nurl = \"\"",
            "line 4, [serve] stands twice",
        ),
        ("[serve]\nport = = 7171", "line 2, it is not TOML"),
        ("keep = 3", "[keep] is a table"),
    ];
    for (text, want) in cases {
        let said: Vec<String> = read(text).errors.iter().map(Finding::to_string).collect();
        assert!(
            said.iter().any(|line| line.contains(want)),
            "{text}: {said:?}"
        );
    }
}

/// No message shows a secret that a person put into the file: a path of a relay, a token of an address, a key.
#[test]
fn a_secret_in_the_file_is_not_shown() {
    let hex = "5ec2e7".repeat(10) + "abcd";
    let nsec = format!("nsec1{}", "q".repeat(58));
    let cases = [
        format!("[collect]\nrelays = [\"wss://nos.lol/{hex}\", 5]"),
        format!("[collect]\nrelays = [\"https://nos.lol/{hex}\"]"),
        format!("[collect]\nrelays = [\"wss://nos.lol/?token={hex}\"]"),
        format!("[collect]\nrelays = [\"wss://me:{hex}@nos.lol\"]"),
        format!(
            "[collect]\nrelays = [\"ws://{}d.onion/{hex}\"]",
            "a".repeat(55)
        ),
        format!("[collect]\nrelays = \"wss://nos.lol/{hex}\" \""),
        format!(
            "[census]\ncanary = [\"ws://{}d.onion/{hex}\"]",
            "a".repeat(55)
        ),
        format!(
            "[serve]\nurl = \"https://a.example/{hex}\"\n[collect]\nrelays = [\"wss://a.example/{hex}/relay\"]"
        ),
        format!("[alerts]\nnotify_url = \"https://ntfy.sh/{hex}\""),
        format!("[alerts]\nnotify = \"https://ntfy.sh/{hex}\""),
        format!("[backup]\nto = \"s3://key:{hex}@bucket/folder\""),
        format!("[identity]\ncontact = \"{nsec}\""),
        format!("[rank]\nseeds = [\"{nsec}\"]"),
    ];
    for text in cases {
        let file = read(&text);
        let said = format!("{:?} {:?}", file.errors, file.warnings);
        assert!(
            !said.contains(&hex[..12]) && !said.contains(&nsec[..12]),
            "{text}: {said}"
        );
        let problem = refused(&file.path, &file.errors).problem;
        let problem = serde_json::to_string(&problem).unwrap();
        assert!(
            !problem.contains(&hex[..12]) && !problem.contains(&nsec[..12]),
            "{problem}"
        );
        let is_right = text.contains("?token");
        assert_eq!(
            file.errors.is_empty(),
            is_right,
            "{text}: {:?}",
            file.errors
        );
    }
}

/// The same for the address of a file or of a service that stands in a setting by mistake, whatever the setting.
#[test]
fn a_token_in_the_wrong_place_is_not_shown() {
    let forms = [
        "\"https://files.example.org/t0ken/x.mmdb\"",
        "\"https://files.example.org?license_key=t0ken\"",
        "'https:files.example.org/t0ken.mmdb'",
        "'HTTPS:\\\\files.example.org\\t0ken'",
        "\"https://me:t0ken@files.example.org\"",
        "{ \"https://files.example.org/t0ken\" = 1 }",
    ];
    for row in rows() {
        for form in forms {
            for value in [form.to_owned(), format!("[{form}]")] {
                let file = read(&format!("[{}]\n{} = {value}\n", row.table, row.name));
                let said = format!("{:?}", file.errors);
                assert!(!said.contains("t0ken"), "{} = {value}: {said}", row.path());
            }
        }
    }
    for form in forms {
        let name = form.trim_matches(['"', '\'']);
        let said = format!("{:?}", read(&format!("[serve]\n'{name}' = 1\n")).errors);
        assert!(form.starts_with('{') || !said.contains("t0ken"), "{said}");
    }
}

/// Each kind is stored as the narrowest line says that holds it, whatever the order of the lines.
#[test]
fn the_narrowest_line_counts() {
    let lines = [
        "others = \"without text\"",
        "regular = \"not kept\"",
        "\"30000-30099\" = \"without text\"",
        "\"30023\" = \"whole\"",
        "\"1\" = \"whole\"",
        "\"20001\" = \"whole\"",
    ];
    let of = |lines: Vec<&str>| {
        let settings = of(&format!("[keep]\nkinds = {{ {} }}", lines.join(", ")));
        settings.keep.kinds
    };
    let kinds = of(lines.to_vec());
    for (kind, stored, line) in [
        (1, "whole", "1"),
        (7, "not kept", "regular"),
        (1059, "without text", "encrypted"),
        (10002, "without text", "others"),
        (20001, "whole", "20001"),
        (20002, "not kept", "ephemeral"),
        (30000, "without text", "30000-30099"),
        (30023, "whole", "30023"),
    ] {
        let (is, by) = kinds.stored(Kind(kind));
        assert_eq!((is, &*by), (stored, line), "{kind}");
    }
    assert_eq!(of(lines.into_iter().rev().collect()), kinds);
}

/// What runs and is likely not what a person wants has one warning, at the setting that changes it.
#[test]
fn what_runs_with_a_warning() {
    for (text, key) in [
        ("", None),
        (ONLY_MEASURES, None),
        (
            "[keep]\nkinds = { \"5\" = \"without text\" }",
            Some("keep.kinds"),
        ),
        (
            "[keep]\nkinds = { \"1\" = \"whole\", others = \"not kept\" }",
            Some("keep.kinds"),
        ),
        (
            "[search]\nkinds = [1, 30023]\n[keep]\nkinds = { \"1\" = \"without text\" }",
            Some("search.kinds"),
        ),
        ("[serve]\naccess = \"public\"", Some("serve.access")),
        (
            "[monitor]\npublish_to = [\"wss://nos.lol\"]",
            Some("monitor.publish_to"),
        ),
        (
            "[rank]\npublish_to = [\"wss://nos.lol\"]",
            Some("rank.publish_to"),
        ),
    ] {
        let file = read(text);
        assert!(file.errors.is_empty(), "{text}: {:?}", file.errors);
        let keys: std::collections::BTreeSet<&str> =
            file.warnings.iter().map(|warning| &*warning.key).collect();
        assert_eq!(
            keys.into_iter().collect::<Vec<_>>(),
            key.into_iter().collect::<Vec<_>>(),
            "{text}"
        );
    }
}

/// The rule of the file is the rule of the store, in the type that both read.
#[test]
fn the_rule_of_the_record() {
    let keep = |text: &str| of(&format!("[keep]\n{text}")).keep.rule();
    let default = keep("");
    assert_eq!(
        (default.events, default.text, default.text_max),
        (Events::Since(Since::All), Since::All, None)
    );
    assert_eq!(
        (default.kinds, default.others),
        (
            vec![(Selector::Encrypted, Stored::WithoutText)],
            Stored::Whole
        )
    );
    let day = Date::parse_day("2024-01-01").unwrap();
    for (word, events) in [
        ("18mo", Events::Since(Since::Months(18))),
        ("2y", Events::Since(Since::Months(24))),
        ("2024-01-01", Events::Since(Since::Day(day))),
        ("2024-01", Events::Since(Since::Day(day))),
        ("new", Events::New),
        ("500GB", Events::Size(500_000_000_000)),
    ] {
        assert_eq!(
            keep(&format!("events = \"{word}\"")).events,
            events,
            "{word}"
        );
    }
    let rule =
        keep("text_max = \"16KiB\"\nkinds = { \"7\" = \"not kept\", others = \"without text\" }");
    assert_eq!(
        (rule.text_max, rule.others),
        (Some(16_384), Stored::WithoutText)
    );
    assert!(
        rule.kinds
            .contains(&(Selector::Kind(Kind(7)), Stored::Nothing))
    );
}

/// The parts are never more than the memory, no service gets less than it needs, and more memory takes from none.
#[test]
fn the_parts_fit_the_memory() {
    let set = "[machine]\nmemory_parts = { collect = \"2GB\", serve = \"1GB\" }\n";
    let tor = "[collect]\nnetworks = [\"clearnet\", \"tor\"]\n";
    for text in ["", ONLY_MEASURES, "[collect]\nrelays = []", set, tor, OTHER] {
        let layout = Layout::of(&read(text).settings);
        let of = |gb: u64| Split::of(gb * GB, &layout);
        let least = layout.least() / GB;
        for gb in least..least + 300 {
            let (split, more) = (of(gb), of(gb + 1));
            let parts = PARTS.map(|service| split.part(service));
            assert!(
                parts.iter().sum::<u64>() + split.tor <= gb * GB,
                "{text} {gb}: {split:?}"
            );
            for service in PARTS {
                let (part, of_more) = (split.part(service), more.part(service));
                assert!(part <= of_more, "{text} {gb}: {service:?}");
                assert!(
                    part > 0 || service == Service::Collect,
                    "{text} {gb}: {service:?}"
                );
            }
        }
    }
}

/// `"auto"`: half of the machine, more when the relays need it, and never above three quarters.
#[test]
fn the_memory_of_a_machine() {
    let settings = of("");
    let auto = |gb: u64| auto_memory(&settings, gb * GB, &seeds());
    assert_eq!(auto(64), Ok(32 * GB));
    assert!(auto(2).is_err());
    for gb in 4..128 {
        let memory = auto(gb).unwrap();
        assert!(
            memory >= (gb * GB / 2).min(3 * GB) && memory <= gb * GB / 4 * 3,
            "{gb}: {memory}"
        );
    }
}

// Property: a file whose history starts today announces a past to read only for the newest profiles, contact lists and
// relay lists, which are read whatever their age; with none of the three stored there is none, though requests to vanish
// are read below the first day too. Source of truth: the kinds written by hand here.
#[test]
fn what_is_read_of_the_past() {
    let day = "2026-12-01";
    let today = Date::parse_day(day).unwrap();
    let seeds = Seeds::load().unwrap();
    for (without, reads) in [
        (&[][..], true),
        (&[0, 3][..], true),
        (&[0, 3, 10_002][..], false),
        (&[0, 3, 62, 10_002][..], false),
    ] {
        let kinds = without.iter().map(|k| format!("\"{k}\" = \"not kept\""));
        let kinds = kinds.collect::<Vec<_>>().join(", ");
        let file = |events: &str| {
            of(&format!(
                "[keep]\nevents = \"{events}\"\nkinds = {{ {kinds} }}\n"
            ))
        };
        let forecast = |events: &str| {
            let settings = file(events);
            let fit = Fit::of(&settings, 32 * GB, &seeds);
            Forecast::of(&settings, &fit.load, &seeds, today).unwrap()
        };
        let past = forecast(day);
        assert_eq!(past.download.is_some(), reads, "{without:?}");
        assert_eq!(past.history > 0, reads, "{without:?}");
        // a month of the past is read in every case
        assert!(forecast("2026-11-01").download.is_some(), "{without:?}");
    }
}

/// A setting goes into the text of a file where the file has it, in each form in which TOML writes a table, or where a
/// person would write it; every other byte stays.
#[test]
fn a_setting_goes_into_a_text() {
    for (path, value, before, after) in [
        (
            "machine.data",
            "\"./data\"",
            "[machine] # here\ndata = \"/mnt/a\"  # big\ncores = 2\n",
            "[machine] # here\ndata = \"./data\"  # big\ncores = 2\n",
        ),
        (
            "machine.data",
            "\"/b\"",
            "[machine]\n# Where.\n# data = \"./data\"\ncores = 2\n[serve]\n",
            "[machine]\n# Where.\ndata = \"/b\"\ncores = 2\n[serve]\n",
        ),
        (
            "machine.data",
            "\"/b\"",
            "[machine]\ncores = 2\n[serve]\n# data = 1\n",
            "[machine]\ndata = \"/b\"\ncores = 2\n[serve]\n# data = 1\n",
        ),
        (
            "machine.data",
            "\"/b\"",
            "machine = { cores = 2 }\n",
            "machine = { data = \"/b\", cores = 2 }\n",
        ),
        (
            "machine.data",
            "\"/b\"",
            "machine.cores = 2\n",
            "machine.data = \"/b\"\nmachine.cores = 2\n",
        ),
        (
            "backup.to",
            "\"file:///b\"",
            "[serve]\nport = 1\n",
            "[serve]\nport = 1\n\n[backup]\nto = \"file:///b\"\n",
        ),
        (
            "collect.relays",
            "[]",
            "[collect]\nrelays = [ # mine\n  \"wss://a.example\",\n]\n",
            "[collect]\nrelays = []\n",
        ),
        ("machine.data", "\"/b\"", "[machine\n", "[machine\n"),
    ] {
        let row = row(path).unwrap();
        let put = write::put(before, row, value);
        assert_eq!(put, after, "{before}");
        if before != after {
            assert_eq!((row.write)(&of(&put)), value, "{put}");
        }
    }
}
