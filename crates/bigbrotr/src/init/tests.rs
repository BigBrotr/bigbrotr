//! `init` in process, in an empty folder of its own, with the facts of the machine, the clock and the seed list fixed.
//! A test makes its folder the working folder of its process, which nextest gives to each test and `empty` to one at a
//! time.
#![allow(clippy::unwrap_used, clippy::panic)]

use std::collections::{BTreeMap, VecDeque};
use std::fs;
use std::os::unix::fs::PermissionsExt;
use std::path::PathBuf;
use std::sync::{Mutex, MutexGuard, PoisonError};

use clap::Parser;

use super::*;
use crate::cli::{Cli, Command};
use crate::config::check_tests::{block, fixture, large_machine, seed_list, spec};
use crate::config::{Finding, GB, QuietHour, Relays};
use crate::render::form::thousands;
use crate::render::screens::{Reference, TTY};

/// The bytes of a release `compose.yaml` that is no other file.
const COMPOSE_YAML: &[u8] = b"# compose.yaml of the release\nservices: {}\n";

static WORKING_FOLDER: Mutex<()> = Mutex::new(());

thread_local! {
    /// The turn of this test at the working folder, which its process has once: held until the thread of the test ends.
    static TURN: MutexGuard<'static, ()> =
        WORKING_FOLDER.lock().unwrap_or_else(PoisonError::into_inner);
}

/// An empty working folder of the name `name`. Where the tests of a process are threads, the others wait for it.
fn empty(name: &str) -> PathBuf {
    TURN.with(|_| ());
    let dir = std::env::temp_dir().join(format!("bigbrotr-init-{}-{name}", std::process::id()));
    let _ = fs::remove_dir_all(&dir);
    fs::create_dir_all(&dir).unwrap();
    std::env::set_current_dir(&dir).unwrap();
    dir
}

/// The machine of docs/spec/config.md#init-tests, with the user that runs the test: `config env` refuses the files of
/// another one.
fn host(seeds: &Seeds) -> Host<'_> {
    Host {
        version: "0.3.0",
        today: Date::parse_day("2027-05-12").unwrap(),
        quiet_hour: QuietHour::default(),
        cores: 16,
        memory: Memory {
            total: 64 * GB,
            available: 58_200_000_000,
        },
        data: "./data".into(),
        disk: Some(Disk {
            device: "/dev/nvme0n1p2".into(),
            file_system: "ext4".into(),
            kind: Some("NVMe"),
            free: 3_600 * GB,
        }),
        speed: Measured::fast("./data"),
        uid: rustix::process::geteuid().as_raw(),
        gid: rustix::process::getegid().as_raw(),
        instance: "bigbrotr".into(),
        folder: None,
        seeds,
    }
}

/// `init` writes into the working folder, and a test starts in the one of this crate: `empty` comes before any run.
fn in_a_folder_of_its_own() {
    let folder = std::env::current_dir().unwrap();
    assert_ne!(folder, Path::new(env!("CARGO_MANIFEST_DIR")));
}

fn args(args: &[&str]) -> InitArgs {
    let cli = Cli::try_parse_from(["bigbrotr", "init"].iter().chain(args)).unwrap();
    let Command::Init(args) = cli.command else {
        panic!("not init");
    };
    args
}

/// What a session shows: every text of stderr with the answers typed after their prompts, then stdout.
struct Shown {
    text: String,
    doc: Result<InitDoc, Failure>,
}

/// `text` of uid and gid 1000, those of the golden copies, with the ones of `host`.
fn of_user(text: &str, host: &Host<'_>) -> String {
    let (uid, gid) = (host.uid, host.gid);
    text.replace("_UID=1000\n", &format!("_UID={uid}\n"))
        .replace("_GID=1000\n", &format!("_GID={gid}\n"))
}

/// `init FLAGS` on `host` with `answers` typed at its questions, in the working folder.
fn session(flags: &[&str], host: &Host<'_>, answers: &[&str]) -> Shown {
    in_a_folder_of_its_own();
    let args = args(flags);
    let mut answers: VecDeque<&str> = answers.iter().copied().collect();
    let mut text = String::new();
    let mut terminal = |shown: &str, prompt: Option<&str>| {
        text.push_str(shown);
        let prompt = prompt?;
        let answer = answers.pop_front();
        text.push_str(&format!("{prompt}{}\n", answer.unwrap_or("^D")));
        answer.map(str::to_owned)
    };
    let url = args.restore.as_deref().or(args.backup.as_deref());
    let backup = url.map(target).transpose().unwrap();
    let doc = run(&args, host, COMPOSE_YAML, backup.as_ref(), &mut terminal);
    assert!(answers.is_empty(), "not asked for {answers:?}: {text}");
    if let Ok(doc) = &doc {
        text.push_str(&text::installed(
            doc,
            host,
            args.yes || args.restore.is_some(),
            &TTY,
        ));
    }
    Shown { text, doc }
}

/// The output of `command` into a pipe, which these tests do not read.
fn out() -> Out {
    in_a_folder_of_its_own();
    Out::new(&Cli::try_parse_from(["bigbrotr", "init"]).unwrap().global)
}

/// The keys of each table that `init` writes; `[collect.kinds]` has one that is a key of its own.
const TABLES_AND_KINDS: &[(&str, &[&str])] = &[
    files::TABLES[0],
    ("collect.kinds", &["encrypted"]),
    files::TABLES[1],
    files::TABLES[2],
    files::TABLES[3],
    files::TABLES[4],
    files::TABLES[5],
    files::TABLES[6],
    files::TABLES[7],
    files::TABLES[8],
    files::ADVANCED[0],
    files::ADVANCED[1],
    files::ADVANCED[2],
    files::ADVANCED[3],
];

/// `init FLAGS --yes`, which asks nothing.
fn yes(flags: &[&str], host: &Host<'_>) -> Shown {
    session(&[flags, &["--yes"]].concat(), host, &[])
}

/// The four cores and 8 GB of RAM of docs/spec/cli.md#init, with 466 GB free.
fn small(seeds: &Seeds) -> Host<'_> {
    Host {
        cores: 4,
        memory: Memory {
            total: 8 * GB,
            available: 6_900_000_000,
        },
        disk: Some(Disk {
            device: "/dev/sda2".into(),
            file_system: "ext4".into(),
            kind: Some("SSD"),
            free: 466 * GB,
        }),
        ..host(seeds)
    }
}

/// Every file below the working folder with its bytes and its mode; a folder has no bytes.
fn files() -> BTreeMap<String, (Vec<u8>, u32)> {
    fn walk(folder: &Path, into: &mut BTreeMap<String, (Vec<u8>, u32)>) {
        for entry in fs::read_dir(folder).unwrap() {
            let path = entry.unwrap().path();
            let mode = fs::metadata(&path).unwrap().permissions().mode() & 0o777;
            let name = path.strip_prefix(".").unwrap().display().to_string();
            if path.is_dir() {
                into.insert(format!("{name}/"), (Vec::new(), mode));
                walk(&path, into);
            } else {
                into.insert(name, (fs::read(&path).unwrap(), mode));
            }
        }
    }
    let mut files = BTreeMap::new();
    walk(Path::new("."), &mut files);
    files
}

fn text_of(file: &str) -> String {
    fs::read_to_string(file).unwrap()
}

/// The lines of `.env` above the block of `config env`.
fn own_env() -> String {
    let env = text_of(".env");
    env.split("# >>> bigbrotr").next().unwrap().to_owned()
}

fn failure(shown: Shown) -> (u8, String) {
    let Err(failure) = shown.doc else {
        panic!("no failure: {}", shown.text);
    };
    let text = crate::render::problem(&failure.problem, &TTY);
    (crate::exit_code(failure.class), text)
}

/// The golden copy `name` of `tests/init/`.
fn golden(name: &str) -> String {
    let folder = concat!(env!("CARGO_MANIFEST_DIR"), "/tests/init");
    fs::read_to_string(format!("{folder}/{name}")).unwrap()
}

/// `text` against the file `base`, as `combinations.txt` holds it: the numbers of the lines of `base` that are not in
/// it, then each line that is not in `base` after its own number.
fn against(base: &str, text: &str) -> String {
    let missing: Vec<String> = (1..)
        .zip(base.lines())
        .filter(|(_, line)| !text.lines().any(|l| l == *line))
        .map(|(n, _): (usize, _)| format!(" {n}"))
        .collect();
    let mut block = format!("without{}\n", missing.concat());
    for (n, line) in (1..).zip(text.lines()) {
        let _: usize = n;
        if !base.lines().any(|l| l == line) {
            block.push_str(&format!("{n:>3} {line}\n"));
        }
    }
    block
}

/// The file that `block` makes of `base`: the reverse of `against`.
fn applied(base: &str, block: &str) -> String {
    let mut lines = block.lines();
    let without = lines.next().unwrap().strip_prefix("without").unwrap();
    let without: Vec<usize> = without
        .split_whitespace()
        .map(|n| n.parse().unwrap())
        .collect();
    let mut kept = (1..)
        .zip(base.lines())
        .filter(|(n, _)| !without.contains(n));
    let mut new: BTreeMap<usize, &str> = lines
        .map(|l| (l[..3].trim().parse().unwrap(), &l[4..]))
        .collect();
    let mut text = String::new();
    for n in 1.. {
        let line = new.remove(&n).or_else(|| kept.next().map(|(_, line)| line));
        let Some(line) = line else { break };
        text.push_str(line);
        text.push('\n');
    }
    assert!(new.is_empty(), "lines past the end: {new:?}");
    text
}

/// The `bigbrotr.toml` of `init FLAGS --yes`, not written.
fn planned(flags: &[&str], host: &Host<'_>) -> String {
    let answers = Answers::of(&args(flags), host.seeds).unwrap();
    let draft = draft(&answers, host).unwrap();
    files::plan(&answers, &draft, host, None).unwrap().toml
}

/// The checked file of `init FLAGS --yes`, for a test of a role.
pub(crate) fn checked_file(flags: &[&str]) -> crate::config::Checked {
    let seeds = fixture(3_000_000);
    let host = host(&seeds);
    crate::config::check_text(planned(flags, &host), host.today, &seeds)
}

/// The answers of question 1 with the golden copy of their file at the defaults of the others.
const RELAYS: [(&[&str], &str); 3] = [
    (&[], "discovered.toml"),
    (&["--relays", "seeds:20"], "seeds.toml"),
    (&["--relay", "wss://relay.example.org"], "own.toml"),
];

/// Property: each of the 288 combinations of the flags (relays 3 × store 4 × kinds 2 × encrypted 2 × provenance with
/// search 6) writes the same bytes as its golden copy, `config check --strict` finds nothing in it but the provenance of
/// `--provenance off` and a list of the search whose kinds have no stored content, which exit 3, and the command of its
/// header writes the same file again. Source of truth: the golden copies of `tests/init/`, read line by line against
/// docs/spec/config.md#questions and #init-files when they change.
#[test]
fn golden_files() {
    let seeds = fixture(3_000_000);
    let host = host(&seeds);
    empty("golden");
    let combinations = golden("combinations.txt");
    let blocks: BTreeMap<&str, &str> = combinations
        .split("## ")
        .skip(1)
        .map(|block| block.split_once('\n').unwrap())
        .collect();
    let mut made = String::new();
    let mut wrong = Vec::new();
    for (relays, base) in RELAYS {
        let base = golden(base);
        for store in ["full", "lean", "meta", "nothing"] {
            for kinds in [&[][..], &["--kinds", "0,3,10002,30000-30099"]] {
                for encrypted in [&[][..], &["--encrypted", "full"]] {
                    for (provenance, search) in [
                        (&[][..], &[][..]),
                        (&["--provenance", "off"], &[]),
                        (&[], &["--search", "off"]),
                        (&["--provenance", "off"], &["--search", "off"]),
                        (&[], &["--search", "all"]),
                        (&[], &["--search", "0,30000-30009"]),
                    ] {
                        let store: &[&str] = if store == "full" {
                            &[]
                        } else {
                            &["--store", store]
                        };
                        let flags = [relays, store, kinds, encrypted, provenance, search].concat();
                        let name = if flags.is_empty() {
                            "none".into()
                        } else {
                            flags.join(" ")
                        };
                        let text = planned(&flags, &host);
                        made.push_str(&format!("## {name}\n{}", against(&base, &text)));
                        if blocks.get(name.as_str()).map(|b| applied(&base, b))
                            != Some(text.clone())
                        {
                            wrong.push(name.clone());
                        }
                        fs::write("bigbrotr.toml", &text).unwrap();
                        let toml = Path::new("bigbrotr.toml");
                        let check = crate::config_check(
                            toml,
                            Some(Ok(seeds.clone())),
                            |_| None,
                            &large_machine(),
                            true,
                            &[],
                        );
                        let is_list = search.iter().any(|s| s.starts_with('0'));
                        let collects = *store != ["--store", "nothing"] || !encrypted.is_empty();
                        let is_bare = is_list && !store.is_empty() && collects;
                        let warns = !provenance.is_empty() || is_bare;
                        let exit = if warns { 3 } else { 0 };
                        assert_eq!(check.exit(), exit, "{name}: {check:?}");

                        let same = text
                            .lines()
                            .find_map(|l| l.strip_prefix("# same file: bigbrotr init --yes"));
                        let same: Vec<&str> = same.unwrap().split_whitespace().collect();
                        assert_eq!(planned(&same, &host), text, "{name}");
                    }
                }
            }
        }
    }
    assert_eq!(made.matches("## ").count(), 288);
    let path = std::env::temp_dir().join("bigbrotr-init-combinations.txt");
    if !wrong.is_empty() {
        fs::write(&path, &made).unwrap();
    }
    assert!(
        wrong.is_empty(),
        "{wrong:?} are not their golden copies; the files of this build: {}",
        path.display()
    );
}

/// Property: the file of each answer to question 2 stores the deletion and the vanish requests whole, also with a list
/// that does not name them and with the encrypted kinds alone; only a file that stores no event stores none of them.
/// Source of truth: docs/spec/config.md#questions.
#[test]
fn every_answer_keeps_the_requests_whole() {
    for (flags, both) in [
        ("--store full", Level::Full),
        ("--store lean", Level::Full),
        ("--store meta", Level::Full),
        ("--store nothing", Level::Skip),
        ("--store nothing --encrypted lean", Level::Full),
        ("--store full --kinds 1", Level::Full),
        ("--store lean --kinds 1,5", Level::Full),
        ("--store meta --kinds 0-100", Level::Full),
    ] {
        let flags: Vec<&str> = flags.split(' ').collect();
        let checked = checked_file(&flags);
        assert!(
            checked.warnings.is_empty(),
            "{flags:?}: {:?}",
            checked.warnings
        );
        let (config, _) = checked.valid.unwrap();
        let levels = [5, 62].map(|kind| config.kinds.level(kind));
        assert_eq!(levels, [both; 2], "{flags:?}");
    }
}

/// Property (#2774): `init` proposes for 1, 100, 1,000 and 2,000 relays the smallest memory that holds a live socket and
/// a history socket for each. `config check` finds nothing in that file and says one GB below it what is missing: an
/// error below what the services need together, else a warning with the relays out of live or the sockets that history
/// lacks; each names the memory that `init` wrote. Source of truth: the table of docs/spec/config.md#shares, and the
/// sockets by hand from its constants.
#[test]
fn smallest_memory_of_the_answers() {
    // The fixture and, after its last line, relays that add nothing but themselves.
    let mut list = seed_list::text(3_000_000);
    let last = list.trim_end().lines().last().unwrap();
    let numbers = last.split_once("  #").unwrap().1.to_owned();
    for i in 0..2_000 {
        list.push_str(&format!("wss://r{i}.example.net  #{numbers}\n"));
    }
    let seeds = crate::config::seeds::parse(&list).unwrap();
    let host = host(&seeds);
    for (relays, gb, says) in [
        (1, 3, "below the 2.87 GB that the services need together"),
        // 127 sockets at 3 GB.
        (100, 4, "history 27 of the 100 sockets"),
        // 779 sockets at 4 GB, 20 of them for history.
        (1_000, 5, "241 of 1,000 listed relays get no live socket"),
        // 2,084 sockets at 6 GB.
        (2_000, 7, "history 84 of the 400 sockets"),
    ] {
        let toml = planned(&["--relays", &format!("seeds:{relays}")], &host);
        let written = format!("memory = \"{gb}GB\"");
        assert_eq!(toml.matches(&written).count(), 1, "{relays}: {toml}");
        let check = |toml: String| {
            let checked = crate::config::check_text(toml, host.today, &seeds);
            let of = |found: &[Finding]| -> Vec<String> {
                found.iter().map(|f| f.message.clone()).collect()
            };
            (of(&checked.errors), of(&checked.warnings))
        };
        let none = Vec::<String>::new();
        assert_eq!(
            check(toml.clone()),
            (none.clone(), none.clone()),
            "{relays}"
        );
        let below = check(toml.replace(&written, &format!("memory = \"{}GB\"", gb - 1)));
        let [found] = &[&below.0[..], &below.1[..]].concat()[..] else {
            panic!("{relays}: {below:?}");
        };
        assert_eq!(below.0.len(), usize::from(relays == 1), "{found}");
        assert!(found.contains(says), "{relays}: {found}");
        assert!(
            found.contains(&format!("write {written}")),
            "{relays}: {found}"
        );
    }
}

/// Property: the file of `seeds:N` has the best N relays of the seed list that its `networks` reach, in the order of the
/// list, and all of them where there are fewer, with the numbers and the key in a warning. No role finds a fault in it, and
/// its estimate and its memory are those of a list that never held the others; `discovered` counts the same relays. The
/// guide names the same memory. Source of truth: the URLs of the list by their names, a list without the others, and
/// docs/guide/requirements.md. The list that the program ships is one of the two, whatever it holds.
#[test]
fn seeds_on_the_networks_of_the_file() {
    let overlay = |url: &str| {
        [".onion", ".i2p", ".loki"]
            .iter()
            .any(|end| url.contains(end))
    };
    let mut made = String::new();
    let mut lines = 0;
    for line in seed_list::text(3_000_000).lines() {
        made.push_str(&format!("{line}\n"));
        let Some((_, numbers)) = line.split_once("  #").filter(|_| !line.starts_with('#')) else {
            continue;
        };
        lines += 1;
        if [1, 150, 900].contains(&lines) {
            let name = format!("{:a>56}", ["b", "c", "d"][lines / 400]);
            made.push_str(&format!("ws://{name}.onion  #{numbers}\n"));
        }
        if lines == 500 {
            made.push_str(&format!("ws://{:a>52}.b32.i2p  #{numbers}\n", "b"));
        }
    }
    let made = crate::config::seeds::parse(&made).unwrap();
    assert_eq!(made.lines.len(), 1_816);
    let shipped = Seeds::load_from(None).map(Result::unwrap);
    let guide = spec("../guide/requirements.md");
    for (full, is_made) in [(Some(made), true), (shipped, false)] {
        let Some(full) = full else { continue };
        let there: Vec<&str> = full
            .lines
            .iter()
            .map(|l| l.url.as_str())
            .filter(|url| !overlay(url))
            .collect();
        let seeds = full.on(&crate::config::defaults().networks);
        let host = host(&seeds);
        let read = |flags: &[&str]| {
            let checked = crate::config::check_text(planned(flags, &host), host.today, &full);
            assert!(checked.errors.is_empty(), "{flags:?}: {:?}", checked.errors);
            checked.valid.unwrap()
        };
        assert_eq!(read(&[]).1.load.relays, u64::try_from(there.len()).unwrap());
        for n in [20, 200, 1_000, there.len(), 5_000] {
            let text = format!("seeds:{n}");
            let flags = ["--relays", text.as_str()];
            let (config, derived) = read(&flags);
            let Relays::Listed(relays) = &config.relays else {
                panic!("{n}: no list");
            };
            let relays: Vec<&str> = relays.iter().map(RelayUrl::as_str).collect();
            let want = &there[..n.min(there.len())];
            assert_eq!(relays, want, "{n}");
            let of = u64::try_from(want.len()).unwrap();
            assert_eq!((derived.load.relays, derived.load.known), (of, true), "{n}");
            let own: Vec<&str> = want.iter().flat_map(|url| ["--relay", url]).collect();
            let answers = Answers::of(&args(&own), &seeds).unwrap();
            let need = draft(&answers, &host).unwrap().derived.need;
            assert_eq!(derived.need, need, "{n}: the memory of as many relays");

            let answers = Answers::of(&args(&flags), &seeds).unwrap();
            let short = answers.short(&seeds);
            assert_eq!(short.is_some(), n > there.len(), "{n}: {short:?}");
            if let (Some(short), true) = (short, is_made) {
                let text = "The file has 1,812 relays, not 5,000: the seed list has no more on clearnet. On tor it \
                            has 3: to read them, add \"tor\" to networks in [collect] and their URLs to relays. On \
                            i2p it has 1: this release does not read that network.";
                assert_eq!(short, text);
            }
            let row = format!("| {} | {} GB |", thousands(of), config.memory.unwrap() / GB);
            if is_made && [20, 1_000].contains(&n) {
                assert!(
                    guide.contains(&row),
                    "docs/guide/requirements.md has no {row}"
                );
            }
        }
    }
}

/// Property: the answer 4, and the word `nothing`, at question 2 write the bytes of `init --yes --store nothing`, and
/// `init` then says that collect does not run and gives no size of a record, no history, no live traffic and no need of
/// a machine for them; with the encrypted kinds stored collect runs. Source of truth: docs/spec/config.md#questions (the
/// answer `nothing`), and docs/spec/config.md#shares for the need: the parts of census and maintain alone.
#[test]
fn store_nothing_interactive() {
    let seeds = fixture(3_000_000);
    // 6.9 GB available and 466 GB free, where neither the memory nor the history of the default fits.
    let host = small(&seeds);
    empty("nothing");
    let quiet = yes(&["--store", "nothing"], &host);
    let file = text_of("bigbrotr.toml");
    for (folder, answer) in [("nothing-4", "4"), ("nothing-word", "nothing")] {
        empty(folder);
        let asked = session(&[], &host, &["", answer, "", ""]);
        assert_eq!(text_of("bigbrotr.toml"), file, "{}", asked.text);
        for said in [
            "    4 nothing: measure relays only                           —        — [1]",
            "  → nothing · collect does not run; the census measures the relays\n\n",
            "[all] \n  → collect does not run\n\n",
            "(need: 3GB)",
            "[3GB] \n  → collect does not run\n\n",
        ] {
            assert!(asked.text.contains(said), "{said}: {}", asked.text);
        }
        let of_nothing = asked.text.split("2/4").nth(1).unwrap();
        assert!(!of_nothing.contains("fit"), "{}", asked.text);
    }
    let text = quiet.text;
    for said in [
        "store     nothing · collect does not run\n",
        "history   none\n",
        "disk      the checks of the relays only\n",
        "traffic   the checks of the relays only\n",
        "memory    3GB, the computed need · 6.9 GB available\n",
    ] {
        assert!(text.contains(&format!("  {said}")), "{said}: {text}");
    }
    let doc = quiet.doc.unwrap();
    let e = &doc.estimate;
    assert_eq!((doc.answers.store.as_str(), e.collects), ("nothing", false));
    assert_eq!(
        (e.relays, e.events_per_day, e.month_bytes),
        (1812, 0, Some(0))
    );
    assert_eq!(e.months_to_history_guard, None);
    assert_eq!(doc.warnings, Vec::<String>::new());

    // Some of the encrypted kinds are replaceable, so their deletion and vanish requests are kept, as with a list.
    for (folder, flags) in [
        ("nothing-encrypted", ["--store", "nothing"]),
        ("list-encrypted", ["--kinds", "1"]),
    ] {
        empty(folder);
        let kept = yes(&[&flags[..], &["--encrypted", "full"]].concat(), &host);
        let doc = kept.doc.unwrap();
        assert!(doc.estimate.collects, "{folder}");
        assert!(
            doc.active.ends_with(&["\"62\"".into(), "memory".into()]),
            "{:?}",
            doc.active
        );
    }
}

/// Property: Enter at every question writes the files of `init --yes`, byte for byte but the random secrets; the default
/// files equal their golden copies, only `relays` and `memory` are active, and `config env` finds nothing to write.
/// Source of truth: docs/spec/cli.md#init ("What init writes"), docs/spec/deploy.md#secrets for the modes, and the
/// example of docs/spec/config.md#example-default for the lines of the keys of this release.
#[test]
fn enter_at_every_question() {
    let seeds = fixture(3_000_000);
    let host = host(&seeds);
    let known = |(name, (bytes, mode)): (String, (Vec<u8>, u32))| {
        let bytes = if name.starts_with("secrets/") && !name.ends_with('/') {
            // A password is 32 random bytes in hex, a key its bech32 form, a token a line of the tokens file; each with
            // its line feed.
            let long = match name.as_str() {
                "secrets/identity_key" => 64,
                "secrets/serve_tokens" => 71,
                _ => 65,
            };
            assert_eq!((bytes.len(), mode), (long, 0o600), "{name}");
            Vec::new()
        } else {
            let mut text = String::from_utf8(bytes).unwrap();
            // It holds hashes of the random secrets.
            if name == "deploy/made" {
                text = text.lines().map(|l| format!("{}\n", &l[64..])).collect();
            }
            // What the random secrets decide: the hashes of the passwords, the npub, and the hash of all the secrets at
            // the end of the block of `config env`.
            let hash = |l: &&str| {
                // The last two hold the hash of the configuration of ClickHouse, in its container and for `status`.
                let of_password = [
                    "password_sha256_hex",
                    "WITH sha256_hash BY",
                    "BIGBROTR_APPLIED",
                    "BIGBROTR_ROLES",
                ];
                !of_password.iter().any(|word| l.contains(word))
                    && !l.starts_with("BIGBROTR_IDENTITY_NPUB=npub1")
            };
            let lines = text
                .lines()
                .filter(hash)
                .map(|l| l.split(" secrets:").next().unwrap());
            lines.collect::<Vec<_>>().join("\n").into_bytes()
        };
        (name, (bytes, mode))
    };
    let mut both = Vec::new();
    for answers in [None, Some(["", "", "", ""])] {
        empty("enter");
        let shown = match &answers {
            None => yes(&[], &host),
            Some(answers) => session(&[], &host, answers),
        };
        let doc = shown.doc.unwrap();
        assert_eq!(doc.active, ["relays", "memory"]);
        let files = files();
        for file in &doc.files {
            assert!(files.contains_key(file), "{file} is not there");
        }
        let there = files.keys().filter(|f| !f.ends_with('/')).count();
        // The mount point of local/observe is a file with no content, which no one names.
        assert_eq!(there, doc.files.len(), "{:?} {:?}", files.keys(), doc.files);
        both.push(files.into_iter().map(known).collect::<BTreeMap<_, _>>());
    }
    let [asked, entered] = &both[..] else {
        panic!("two runs")
    };
    assert!(asked.keys().eq(entered.keys()));
    for (name, (bytes, mode)) in asked {
        let text = |bytes: &[u8]| String::from_utf8(bytes.to_vec()).unwrap();
        assert_eq!(
            (text(bytes), mode),
            (text(&entered[name].0), &entered[name].1),
            "{name}"
        );
    }
    let mode = |file: &str| asked[file].1;
    assert_eq!(mode("bigbrotr"), 0o755);
    assert_eq!(
        [
            mode("secrets/"),
            mode("data/clickhouse/"),
            mode("data/postgres/")
        ],
        [0o700; 3]
    );
    assert_eq!(
        [mode("compose.yaml"), mode("bigbrotr.toml"), mode(".env")],
        [0o644; 3]
    );

    assert_eq!(text_of("bigbrotr.toml"), golden("discovered.toml"));
    assert_eq!(own_env(), of_user(&golden("env"), &host));
    assert_eq!(text_of("README"), golden("README"));
    // No mark of its template is left, and a shell reads it.
    let wrapper = text_of("bigbrotr");
    assert!(
        wrapper.contains("\nproject=${project:-bigbrotr}\n"),
        "{wrapper}"
    );
    assert!(
        !wrapper.contains("@p") && !wrapper.contains("@m"),
        "{wrapper}"
    );
    let read = std::process::Command::new("sh")
        .args(["-n", "bigbrotr"])
        .output()
        .unwrap();
    assert!(read.status.success(), "{read:?}");

    let checked = crate::config::check_text(text_of("bigbrotr.toml"), host.today, host.seeds);
    let again = crate::deploy::env::write(crate::deploy::env::Run::Again, || {
        Ok(Toml::of(&checked).unwrap())
    });
    assert_eq!(again.unwrap().files, Vec::<String>::new());
}

/// Property: the default file has the lines of the example of the specification, without its version, its date and the
/// keys of later releases, each key of this release has its line, and the keys that are rarely set stand last. Source of truth: the example of
/// docs/spec/config.md#example-default, and the table of the keys that the parser reads.
#[test]
fn every_key_has_its_line() {
    let key = |line: &str| {
        let line = line.trim_start_matches("# ");
        let (name, _) = line.split_once(" = ")?;
        name.chars()
            .all(|c| c.is_ascii_alphanumeric() || c == '_')
            .then(|| name.to_owned())
    };
    // `[census]`, or `# [census]` in the last part of the file.
    let table_of = |line: &str| {
        let name = line.trim_start_matches("# ").strip_prefix('[')?;
        name.strip_suffix(']').map(str::to_owned)
    };
    let known: Vec<(&str, &str)> = TABLES_AND_KINDS
        .iter()
        .flat_map(|(table, names)| names.iter().map(move |name| (*table, *name)))
        .collect();
    let example = block(&spec("config.md"), "example-default", "```toml");
    let mut table = String::new();
    let mut tables: BTreeMap<String, Vec<String>> = BTreeMap::new();
    let mut head = Vec::new();
    let mut advanced = false;
    for line in example.lines().skip(1).filter(|l| !l.is_empty()) {
        advanced |= line.starts_with("# advanced: ");
        if let Some(name) = table_of(line) {
            table = name;
        } else if table.is_empty() || line.starts_with("# advanced: ") {
            head.push(line.to_owned());
        } else if key(line).is_none_or(|key| known.contains(&(&table, &key))) {
            tables
                .entry(table.clone())
                .or_default()
                .push(line.to_owned());
        }
    }
    assert!(advanced);
    let file = golden("discovered.toml");
    let mut table = String::new();
    for line in file.lines().skip(1).filter(|l| !l.is_empty()) {
        if let Some(name) = table_of(line) {
            table = name;
        } else if table.is_empty() || line.starts_with("# advanced: ") {
            assert_eq!(line, head.remove(0));
        } else {
            assert_eq!(line, tables.get_mut(&table).unwrap().remove(0));
        }
    }
    assert!(head.is_empty());
    assert!(tables.values().all(Vec::is_empty), "{tables:?}");

    // The parser has the table of the kinds as one key.
    let path = |(t, n): &(&str, &str)| match *t {
        "collect.kinds" => t.to_string(),
        _ => format!("{t}.{n}"),
    };
    let mut paths: Vec<String> = known.iter().map(path).collect();
    let mut of_the_parser = crate::config::key_paths();
    paths.sort();
    of_the_parser.sort();
    assert_eq!(paths, of_the_parser);
}

/// Property: each example file of the specification is what `init` writes from the flags of its header, but its machine
/// and the line that its user wrote. Source of truth: docs/spec/config.md#examples.
#[test]
fn example_files() {
    let seeds = fixture(3_000_000);
    let host = host(&seeds);
    let config = spec("config.md");
    for anchor in [
        "example-small-disk",
        "example-kinds",
        "example-shared",
        "example-relay",
    ] {
        let example = block(&config, anchor, "```toml");
        let mut lines = example.lines().skip(2).peekable();
        let same = lines
            .clone()
            .find_map(|l| l.strip_prefix("# same file: bigbrotr init "));
        let flags: Vec<&str> = same.unwrap().split(' ').collect();
        let file = planned(&flags, &host);
        // The lines of the example in the order of the file; an example leaves out the lines of the default file.
        for line in file.lines().skip(2) {
            let written =
                |l: &&str| l.starts_with("keep = ") || l.starts_with("  ") || l.is_empty();
            while lines.next_if(written).is_some() {}
            lines.next_if_eq(&line);
        }
        assert_eq!(
            lines.collect::<Vec<_>>(),
            Vec::<&str>::new(),
            "{anchor}: {file}"
        );
    }
}

/// Property: with 3.4 GB available `init` writes nothing and exits 2, with and without questions, and `--force` writes
/// the default file. Source of truth: docs/spec/config.md#detection.
#[test]
fn refuses_below_smallest_memory() {
    let seeds = fixture(3_000_000);
    let little = Host {
        memory: Memory {
            total: 2 * GB,
            available: 1_700_000_000,
        },
        ..host(&seeds)
    };
    empty("little");
    for flags in [
        &[][..],
        &["--yes"],
        &["--yes", "--relay", "wss://relay.example.org"],
    ] {
        let (code, text) = failure(session(flags, &little, &[]));
        assert_eq!(code, 2);
        assert!(
            text.contains("does not run on this machine\n1.7 GB of memory available"),
            "{text}"
        );
        assert!(files().is_empty(), "{:?}", files());
    }
    yes(&["--force"], &little).doc.unwrap();
    let default = golden("discovered.toml");
    let same = |text: &str| -> Vec<String> {
        let machine = |l: &&str| !l.starts_with("# this machine");
        text.lines().filter(machine).map(str::to_owned).collect()
    };
    assert_eq!(same(&text_of("bigbrotr.toml")), same(&default));

    let exact = Host {
        memory: Memory {
            total: 8 * GB,
            available: 3 * GB,
        },
        ..host(&seeds)
    };
    empty("exact");
    yes(&[], &exact).doc.unwrap();
}

/// Property: on a disk as slow as an HDD, and on one that other programs load, `init` says so before its first question
/// and under the summary, holds the numbers in its document, and writes the files that it writes on a fast one; only the
/// slow one carries no relays. A machine carries the longest list whose need fits in its memory. Source of truth:
/// docs/spec/deploy.md#host-probe, and the files of the run on the fast disk.
#[test]
fn names_a_slow_disk() {
    let seeds = fixture(3_000_000);
    let on = |speed: fn(&str) -> Measured| Host {
        speed: speed("./data"),
        ..host(&seeds)
    };
    let run = |host: &Host<'_>| {
        empty("bigbrotr");
        let doc = serde_json::to_value(yes(&[], host).doc.unwrap()).unwrap();
        let mut files = files();
        // New passwords and keys at each run.
        for own in [
            ".env",
            "deploy/compose.yaml",
            "deploy/clickhouse/users.d/users.xml",
            "deploy/clickhouse/config.d/access.xml",
            "deploy/made",
        ] {
            assert!(files.remove(own).is_some(), "{own}");
        }
        files.retain(|name, _| !name.starts_with("secrets/"));
        (doc, files)
    };
    let (fast, written) = run(&on(Measured::fast));
    assert_eq!(fast["warnings"], serde_json::json!([]));
    let whole = serde_json::json!({ "relays": 1812, "memory_bytes": 7 * GB });
    assert_eq!(fast["machine"]["carries"], whole);
    assert_eq!(fast["machine"]["probe"]["processor"]["needed_per_s"], 2035);
    let cases = [
        (
            on(Measured::hdd),
            "too_slow",
            serde_json::Value::Null,
            "an HDD is not supported, and a disk this slow is the usual cause of slowness",
        ),
        (
            on(Measured::busy),
            "busy",
            whole,
            "Other programs use it now",
        ),
    ];
    for (host, state, carries, says) in cases {
        let (doc, files) = run(&host);
        assert_eq!(doc["machine"]["probe"]["disk"]["state"], state);
        assert_eq!(doc["machine"]["carries"], carries);
        let warnings = doc["warnings"].as_array().unwrap();
        assert_eq!(warnings.len(), 1, "{warnings:?}");
        assert!(warnings[0].as_str().unwrap().contains(says), "{warnings:?}");
        assert_eq!(files, written);
        empty("bigbrotr");
        let shown = session(&[], &host, &[""; 4]).text;
        let (before, _) = shown.split_once("? 1/4").unwrap();
        assert!(before.contains("the disk of ./data is"), "{before}");
    }
}

/// Property: a folder with any one file of `init`, also a link to nothing and the data of an engine, exits 2, names it
/// and keeps its bytes; so does a file that another `init` makes after the check, and then no file of this run stays.
/// Source of truth: docs/spec/cli.md#init ("It never overwrites a file").
#[test]
fn never_overwrites() {
    let one = |name: &str| {
        empty("one");
        let path = Path::new(name);
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(path, "mine").unwrap();
    };
    let mut names = vec!["data/clickhouse/uuid", "data/postgres/PG_VERSION"];
    names.extend([
        "compose.yaml",
        "bigbrotr.toml",
        ".env",
        "bigbrotr",
        "README",
    ]);
    names.extend(["secrets/identity_key", "deploy/compose.yaml"]);
    let refused = |flags: &[&str]| {
        let failure = command(&args(flags), &out()).unwrap_err();
        assert_eq!(crate::exit_code(failure.class), 2);
        failure.problem.title
    };
    for name in names {
        one(name);
        let before = files();
        let title = refused(&["--yes"]);
        let top = match name.split('/').collect::<Vec<_>>()[..] {
            ["data", engine, _] => format!("./data/{engine}/"),
            [folder, _] => format!("{folder}/"),
            _ => name.to_owned(),
        };
        assert_eq!(title, format!("found {top}"));
        assert_eq!(files(), before, "{name}");
    }
    empty("link");
    std::os::unix::fs::symlink("nowhere", ".env").unwrap();
    assert_eq!(refused(&["--yes", "--force"]), "found .env");

    let seeds = fixture(3_000_000);
    for late in [
        "compose.yaml",
        "bigbrotr.toml",
        ".env",
        "secrets/pg_bigbrotr",
    ] {
        one(late);
        let before = files();
        let (code, text) = failure(yes(&[], &host(&seeds)));
        let name = if late.starts_with("secrets") {
            "secrets/"
        } else {
            late
        };
        assert_eq!(
            (code, text.contains(&format!("found {name}\n"))),
            (2, true),
            "{text}"
        );
        assert_eq!(files(), before, "{late}");
    }
}

/// Property: the refusal names every file it found, in one line, and the command that starts again. Source of truth: the
/// sentence of docs/spec/cli.md#init.
#[test]
fn existing_files_named() {
    empty("named");
    fs::write("bigbrotr.toml", "").unwrap();
    fs::write(".env", "").unwrap();
    fs::create_dir("secrets").unwrap();
    fs::create_dir_all("data/clickhouse").unwrap();
    let problem = command(&args(&["--yes"]), &out()).unwrap_err().problem;
    let said = format!(
        "{}. {} {}",
        problem.title,
        problem.detail,
        problem.fix.join(" ")
    );
    assert!(spec("cli.md").contains(&format!("(`{said}`)")), "{said}");
}

/// Property: `init --secrets` writes the secret files that are missing and touches no other, says what a new password
/// and a new key need, and refuses a folder that is no installation. Source of truth: docs/spec/deploy.md#secrets.
#[test]
fn only_missing_secrets() {
    empty("no-installation");
    let refused = command(&args(&["--secrets"]), &out()).unwrap_err();
    assert_eq!(crate::exit_code(refused.class), 2);
    assert!(files().is_empty());

    let seeds = fixture(3_000_000);
    empty("secrets");
    yes(&[], &host(&seeds)).doc.unwrap();
    let before = files();
    assert_eq!(files::missing_secrets().unwrap(), Vec::<String>::new());
    assert_eq!(files(), before);
    fs::remove_file("secrets/pg_bigbrotr").unwrap();
    fs::remove_file("secrets/ch_reader").unwrap();
    fs::remove_file("secrets/identity_key").unwrap();
    // A link of the operator to a volume that is not there now.
    std::os::unix::fs::symlink("/nowhere/identity", "secrets/identity_key").unwrap();
    assert_eq!(
        files::missing_secrets().unwrap(),
        ["ch_reader", "pg_bigbrotr"]
    );
    fs::remove_file("secrets/identity_key").unwrap();
    assert_eq!(files::missing_secrets().unwrap(), ["identity_key"]);
    let after = files();
    assert_eq!(
        after.keys().collect::<Vec<_>>(),
        before.keys().collect::<Vec<_>>()
    );
    for (name, file) in &after {
        let new = [
            "secrets/ch_reader",
            "secrets/pg_bigbrotr",
            "secrets/identity_key",
        ]
        .contains(&name.as_str());
        assert_eq!(file != &before[name], new, "{name}");
        assert_eq!(file.1, before[name].1, "{name}");
    }
}

/// Property: `init --yes` writes the token `ops`, the cookie key and the password of the public reader, each a file of
/// its owner alone, and a second `init --secrets` keeps their bytes; two installations have other ones. Source of truth:
/// the row of each file in docs/spec/deploy.md#secrets and its form in docs/spec/security.md#secrets.
#[test]
fn serve_secrets() {
    let hex = |text: &str, digits: usize| {
        let lower = |b: u8| b.is_ascii_digit() || (b'a'..=b'f').contains(&b);
        assert!(text.len() == digits && text.bytes().all(lower), "{digits}");
    };
    let seeds = fixture(3_000_000);
    let three = || {
        ["serve_tokens", "serve_cookie_key", "ch_reader_public"]
            .map(|f| text_of(&format!("secrets/{f}")))
    };
    let mut seen = Vec::new();
    for folder in ["serve-secrets", "serve-secrets-2"] {
        empty(folder);
        yes(&[], &host(&seeds)).doc.unwrap();
        let [tokens, cookie, reader] = three();
        let secret = tokens.strip_prefix("ops bbt_").unwrap();
        hex(secret.strip_suffix(" unlimited ops\n").unwrap(), 48);
        hex(cookie.strip_suffix('\n').unwrap(), 64);
        hex(reader.strip_suffix('\n').unwrap(), 64);
        let there = files();
        for name in ["serve_tokens", "serve_cookie_key", "ch_reader_public"] {
            assert_eq!(there[&format!("secrets/{name}")].1, 0o600, "{name}");
        }
        command(&args(&["--secrets"]), &out()).unwrap();
        assert_eq!(three(), [tokens.clone(), cookie.clone(), reader.clone()]);
        seen.extend([tokens, cookie, reader]);
    }
    seen.sort();
    seen.dedup();
    assert_eq!(seen.len(), 6, "each installation has its own");
}

/// Property: the `compose.yaml` that `init` writes has the bytes of the file of the release; where that file is not
/// there, `init` exits 2, names the attachment of the release and writes nothing. Source of truth: the row of the file
/// in docs/spec/cli.md#init; the bytes are written here.
#[test]
fn compose_yaml_is_the_release_file() {
    let folder = empty("compose");
    let release = folder.with_extension("release");
    fs::write(&release, COMPOSE_YAML).unwrap();
    let bytes = files::release_compose(&release).unwrap();
    let seeds = fixture(3_000_000);
    let backup = None;
    run(
        &args(&["--yes"]),
        &host(&seeds),
        &bytes,
        backup,
        &mut |_, _| None,
    )
    .unwrap();
    assert_eq!(fs::read("compose.yaml").unwrap(), COMPOSE_YAML);

    let missing = files::release_compose(&folder.with_extension("none"));
    let failure = missing.err().unwrap();
    assert_eq!(crate::exit_code(failure.class), 2);
    assert!(
        failure
            .problem
            .detail
            .contains("the attachment compose.yaml of the release")
    );
}

/// Property: `--backup` writes its target into `.env` as it is, and the summary names its kind; for `s3://` it says that
/// the credentials have to come, and the files are written without them. A URL that is no target exits 2 and is not
/// repeated. Source of truth: docs/spec/cli.md#init.
#[test]
fn backup_flag_writes_env() {
    let seeds = fixture(3_000_000);
    let folder = empty("file").with_extension("b");
    let file = format!("file://{}", folder.display());
    for (url, kind) in [(file.as_str(), "file"), ("s3://bucket/prefix", "s3")] {
        empty(kind);
        let shown = yes(&["--backup", url], &host(&seeds));
        let env = text_of(".env");
        assert_eq!(
            env.matches(&format!("\nBIGBROTR_BACKUP_URL={url}\n"))
                .count(),
            1,
            "{env}"
        );
        assert!(
            shown
                .text
                .contains(&format!("  setup     backup {kind} · ")),
            "{}",
            shown.text
        );
        let credentials = "write secrets/backup_credentials before the first start";
        assert_eq!(shown.text.contains(credentials), kind == "s3");
        let doc = shown.doc.unwrap();
        assert_eq!(
            doc.same.unwrap(),
            format!("bigbrotr init --yes --backup {url}")
        );
    }
    empty("no-target");
    for url in ["https://user:hunter2@host/b", "/mnt/b", "s3://", ""] {
        let failure = command(&args(&["--yes", "--backup", url]), &out()).unwrap_err();
        assert_eq!(crate::exit_code(failure.class), 2, "{url}");
        assert!(!format!("{:?}", failure.problem).contains("hunter2"));
        assert!(files().is_empty());
    }
}

/// Property: `init --yes --json` holds the download of history that question 3 and the summary print, and with no history
/// neither the document nor the text has one. Source of truth: the reference screen of the questions.
#[test]
fn history_download_lines() {
    let folder = env!("CARGO_MANIFEST_DIR");
    let screen = std::fs::read_to_string(format!("{folder}/screens/init/init.txt")).unwrap();
    let (_, session) = screen.split_once("? 3/4 How far back").unwrap();
    let seeds = fixture(3_000_000);
    empty("download");
    let shown = yes(&[], &host(&seeds));
    let doc = serde_json::to_value(shown.doc.unwrap()).unwrap();
    let download = &doc["estimate"]["history_download"];
    let tb = |key: &str| (download[key].as_u64().unwrap() + 500 * GB) / (1000 * GB);
    let bytes = format!("{} to {} TB once", tb("bytes_low"), tb("bytes_high"));
    let days = format!(
        "about {} to {} days",
        download["days_low"], download["days_high"]
    );
    for line in [
        format!("    download: at most {bytes}, {days}\n"),
        format!(" · history {bytes} (estimate)\n"),
    ] {
        assert!(session.contains(&line), "{line}");
    }
    assert_eq!(download["cause"], "largest-hosts");
    assert!(
        shown.text.contains(&format!("history {bytes} (estimate)")),
        "{}",
        shown.text
    );

    empty("download-none");
    let none = yes(&["--since", "none"], &host(&seeds));
    let doc = serde_json::to_value(none.doc.unwrap()).unwrap();
    assert!(doc["estimate"]["history_download"].is_null());
    assert!(
        none.text.contains("live about 2.2 TB a month (estimate)"),
        "{}",
        none.text
    );
}

/// The identity key of the old host in `secrets/` of the working folder, as the operator puts it there.
fn keep_key() -> Vec<u8> {
    let key = crate::key::new_file().unwrap();
    fs::create_dir("secrets").unwrap();
    let path = Path::new("secrets/identity_key");
    fs::write(path, &key).unwrap();
    fs::set_permissions(path, fs::Permissions::from_mode(0o600)).unwrap();
    key
}

/// The reference screens of `init`: a session with the answers taken, one on a small machine with answers of its own, a
/// machine that is too small, no questions at all with a backup target, and a folder that is not empty. It moves to a
/// folder of its own, as every test of `init`.
pub(crate) fn references() -> Vec<Reference> {
    let seeds = fixture(3_000_000);
    let little = Host {
        cores: 2,
        memory: Memory {
            total: 2 * GB,
            available: 1_700_000_000,
        },
        ..small(&seeds)
    };
    let on_an_hdd = Host {
        speed: Measured::hdd("./data"),
        disk: Some(Disk {
            device: "/dev/sda2".into(),
            file_system: "ext4".into(),
            kind: None,
            free: 3_600 * GB,
        }),
        ..host(&seeds)
    };
    let again = ["", "", "", "", "", "2", "", "", "180d", ""];
    let s3 = ["--yes", "--backup", "s3://bucket/bigbrotr"];
    let restore = ["--restore", "s3://bucket/bigbrotr"];
    let cases = [
        ("init/init", host(&seeds), &[][..], &[""; 4][..]),
        ("init/changed", small(&seeds), &[], &again),
        ("init/too-small", little, &[], &[]),
        ("init/yes-backup", small(&seeds), &s3, &[]),
        ("init/restore", small(&seeds), &restore, &[]),
        ("init/slow-disk", on_an_hdd, &[], &[""; 4]),
    ];
    let screen = |(name, host, flags, answers): (&'static str, Host<'_>, &[&str], &[&str])| {
        empty("bigbrotr");
        if flags == restore {
            keep_key();
        }
        let shown = session(flags, &host, answers);
        let mut text = shown.text;
        if let Err(failure) = shown.doc {
            text.push_str(&crate::render::problem(&failure.problem, &TTY));
        }
        // An answer that is taken leaves the space of its prompt at the end of the line.
        let lines = text.lines().map(|l| format!("{}\n", l.trim_end()));
        let of_host = format!("uid {} · gid {}", host.uid, host.gid);
        let text = lines
            .collect::<String>()
            .replace(&of_host, "uid 1000 · gid 1000");
        let typed = [&["bigbrotr", "init"][..], flags].concat().join(" ");
        Reference::dialog(name, typed, text)
    };
    let mut screens: Vec<_> = cases.into_iter().map(screen).collect();
    let found = ["bigbrotr.toml", ".env", "secrets/"].map(str::to_owned);
    let refused = files::never_overwrites(&found).problem;
    screens.push(Reference::fixed(
        "init/not-empty",
        "bigbrotr init",
        move |style| crate::render::problem(&refused, style),
    ));
    screens
}

/// Property: a wrong answer says what is right and asks again, a flag answers its question for the first round, a relay
/// that the seed list does not have gives no number for the disk and the traffic, the need of the memory follows the
/// answers, and the end of the input writes nothing. Source of truth: docs/spec/cli.md#init and
/// docs/spec/config.md#questions.
#[test]
fn asks_until_the_answer_is_right() {
    let seeds = fixture(3_000_000);
    empty("wrong");
    let which = ["3", "", "http://x", "3", "wss://relay.example.org"];
    let more = [
        "wss://user:hunter2@b.example",
        "wss://b.example",
        "wss://B.example/",
        "",
    ];
    let rest = ["2020-13", "2025-01", "2GB", "7GB"];
    let answers = [&which[..], &more, &rest].concat();
    let shown = session(&["--store", "lean"], &host(&seeds), &answers);
    assert!(!shown.text.contains("2/4"), "{}", shown.text);
    assert_eq!(shown.text.matches("\n  ! ").count(), 5, "{}", shown.text);
    // The answer is on the line that the user typed, and nowhere else.
    assert_eq!(shown.text.matches("hunter2").count(), 1, "{}", shown.text);
    for said in [
        "\n  → 2 relays · memory need ",
        "\n    traffic: unknown until 24 h of collection\n",
        "\n  → disk: unknown until 24 h of collection\n",
    ] {
        assert!(shown.text.contains(said), "{said}: {}", shown.text);
    }
    let doc = shown.doc.unwrap();
    assert_eq!(
        doc.answers.relays,
        "wss://relay.example.org wss://b.example"
    );
    assert_eq!(
        (doc.answers.since.as_str(), doc.answers.memory_bytes),
        ("2025-01-01", 7 * GB)
    );
    assert_eq!(doc.estimate.month_bytes, None);
    assert_eq!(
        doc.same.unwrap(),
        "bigbrotr init --yes --relay wss://relay.example.org --relay wss://b.example --store lean --since 2025-01-01 \
         --memory 7GB"
    );

    empty("ended");
    let (code, text) = failure(session(&[], &host(&seeds), &["2", "20", "1"]));
    assert_eq!(
        (code, text.contains("the input ended")),
        (2, true),
        "{text}"
    );
    assert!(files().is_empty());
}

/// Property: `--relays` with a URL exits 2 and names the flag for it, with the URL only when it can hold no secret.
/// Source of truth: the sentence of docs/spec/cli.md#init.
#[test]
fn relays_flag_names_relay() {
    let seeds = fixture(3_000_000);
    empty("flag");
    let said = |value: &str| failure(yes(&["--relays", value], &host(&seeds)));
    let (code, text) = said("wss://x.example");
    assert_eq!(code, 2);
    let sentence = "--relays takes discovered or seeds:N; for a URL write --relay wss://x";
    assert!(spec("cli.md").contains(&format!("`{sentence}`")));
    assert!(text.contains(&format!("\n{sentence}.example\n")), "{text}");
    for hostile in [
        "wss://user:hunter2@x.example",
        "wss://x.example/hunter2hunter2hunter2hunter2hunter2h",
        "seeds",
    ] {
        let (code, text) = said(hostile);
        assert_eq!((code, text.contains("hunter2")), (2, false), "{text}");
        assert!(text.contains(&format!("\n{sentence}\n")), "{text}");
    }
    for n in ["0", "-1", "99999999999999999999", ""] {
        let (code, text) = said(&format!("seeds:{n}"));
        assert_eq!(
            (
                code,
                text.contains("the seed list has 1812 relays: write how many of them, from 1 on")
            ),
            (2, true),
            "{text}"
        );
    }
    assert!(files().is_empty());
    let both = Cli::try_parse_from([
        "bigbrotr",
        "init",
        "--relays",
        "discovered",
        "--relay",
        "wss://x",
    ]);
    assert!(both.is_err());
}

/// Property: the secret path of a relay is in the list of `bigbrotr.toml`, in the files that `config env` takes from it
/// (the copy for a backup, and the services that read the list), which only their owner can read, and in no other line,
/// file, document or command. Source of truth: docs/spec/cli.md#init, docs/spec/deploy.md#compose, and the public
/// form of such a URL in docs/spec/data.md#export; the path is written here.
#[test]
fn secret_path_is_only_in_the_list() {
    let seeds = fixture(3_000_000);
    let path = "0123456789abcdef0123456789abcdef0123456789abcdef";
    let url = format!("wss://relay.example.org/{path}");
    for (flags, answers) in [
        (&["--yes", "--relay", &url][..], &[][..]),
        (&[], &["3", "wss://a.example", &url, "", "", "", ""]),
    ] {
        empty("secret-path");
        let shown = session(flags, &host(&seeds), answers);
        // What the user types is on the terminal; nothing prints it again.
        assert_eq!(
            shown.text.matches(path).count(),
            answers.len().min(1),
            "{}",
            shown.text
        );
        // the summary of `--yes` has the relays, the one after the questions has not
        assert_eq!(
            shown.text.contains("wss://relay.example.org/…"),
            answers.is_empty(),
            "{}",
            shown.text
        );
        let doc = shown.doc.unwrap();
        assert!(!serde_json::to_string(&doc).unwrap().contains(path));
        assert_eq!(doc.same, None);
        for (name, (bytes, mode)) in files() {
            let holds = String::from_utf8_lossy(&bytes).matches(path).count();
            let of = |service: &str| name.starts_with(&format!("deploy/roles/{service}."));
            let list = name.ends_with("bigbrotr.toml")
                || ["collect", "census", "serve", "maintain", "migrate"]
                    .into_iter()
                    .any(of);
            assert_eq!(holds, usize::from(list), "{name}");
            assert!(!list || mode == 0o600, "{mode:o}");
        }
    }
}

/// Property: when a step fails, `init` takes away what it made and leaves the folder empty, so the next run can start;
/// a data folder below a file cannot be made. Source of truth: docs/spec/cli.md#init ("in an empty folder").
#[test]
fn a_failed_run_leaves_nothing() {
    let seeds = fixture(3_000_000);
    let folder = empty("failed");
    let file = folder.with_extension("file");
    fs::write(&file, "").unwrap();
    let broken = Host {
        data: format!("{}/data", file.display()),
        disk: None,
        ..host(&seeds)
    };
    let (code, text) = failure(yes(&[], &broken));
    assert_eq!(code, 1, "{text}");
    assert!(
        text.contains("what this run made is taken away again"),
        "{text}"
    );
    assert!(!text.contains("running roles"), "{text}");
    assert!(files().is_empty(), "{:?}", files());
    yes(&[], &host(&seeds)).doc.unwrap();
}

/// Property: the kinds of a list are sorted, each once; an answer that is none is refused with the rule; the requests to
/// delete and to vanish are at `full` in each file that stores an event, also when the list has them for less. Source of
/// truth: docs/spec/config.md#questions, by hand.
#[test]
fn kinds_and_since_at_the_edges() {
    let list = |text: &str| answers::kinds(text).map(|kinds| kind_list(&kinds));
    assert_eq!(
        list("10002, 3,0,3,30000-30099"),
        Ok("0,3,10002,30000-30099".into())
    );
    assert_eq!(list("65535"), Ok("65535".into()));
    for wrong in ["", "65536", "3,", "9-1", "-1", "all", "1;2"] {
        assert!(list(wrong).is_err(), "{wrong}");
    }
    let since = |text: &str| answers::since(text).map(|since| since.to_string());
    for (text, written) in [
        ("all", "all"),
        ("none", "none"),
        ("180d", "180 days"),
        ("1mo", "1 month"),
        ("2y", "2 years"),
        ("2025-01", "2025-01-01"),
        ("2024-02-29", "2024-02-29"),
    ] {
        assert_eq!(since(text), Ok(written.into()), "{text}");
    }
    for wrong in ["", "2025-13", "2025-02-29", "d", "-5d", "tomorrow"] {
        assert!(since(wrong).is_err(), "{wrong}");
    }

    let rules = |store: Level, kinds: &str| {
        let answers = Answers {
            store,
            kinds: answers::kinds(kinds).unwrap(),
            ..Answers::default()
        };
        let rules = answers.rules().into_iter();
        rules
            .map(|(left, level)| format!("{}={}", left.key().trim_matches('"'), level_name(level)))
            .collect::<Vec<_>>()
            .join(" ")
    };
    assert_eq!(rules(Level::Full, "1"), "1=full 5=full 62=full");
    assert_eq!(rules(Level::Full, "0,5"), "0=full 5=full 62=full");
    assert_eq!(rules(Level::Meta, "0,5"), "0=meta 5=full 62=full");
    assert_eq!(rules(Level::Lean, "30000"), "5=full 62=full 30000=lean");
    assert_eq!(rules(Level::Meta, "0-100"), "0-100=meta 5=full 62=full");
    assert_eq!(rules(Level::Skip, "0,5"), "0=skip 5=skip");
    assert_eq!(rules(Level::Full, "0-100"), "0-100=full");
}

/// Property: the data folder is an absolute path or one of the install folder in the form that Docker Compose reads as
/// a folder, `.env` holds a name with spaces as `config env` reads it back, and a name that no service can mount is
/// refused. Source of truth: docs/spec/deploy.md#data-folder; the bytes are read back by the parser of `.env`.
#[test]
fn data_folder_in_env() {
    for (given, kept) in [
        ("./data", "./data"),
        ("data/", "./data"),
        ("/mnt/big/", "/mnt/big"),
        (".", "."),
    ] {
        assert_eq!(data_folder(given).unwrap(), kept, "{given}");
    }
    for wrong in ["", "/", "../data", "/mnt/../x", "a:b"] {
        assert!(data_folder(wrong).is_err(), "{wrong}");
    }
    let seeds = fixture(3_000_000);
    let folder = empty("spaces");
    let named = Host {
        data: "./big data $HOME #1".into(),
        instance: "Víncenzo's".into(),
        disk: None,
        ..host(&seeds)
    };
    let shown = yes(&["--data", "./big data $HOME #1"], &named);
    let doc = shown.doc.unwrap();
    let folders = ["clickhouse", "postgres", "disk"];
    assert_eq!(
        doc.folders,
        folders.map(|name| format!("./big data $HOME #1/{name}"))
    );
    assert!(folder.join("big data $HOME #1/clickhouse").is_dir());
    let env = own_env();
    assert!(
        env.contains("\nBIGBROTR_DATA='./big data $HOME #1'\n"),
        "{env}"
    );
    // A quote has no form in a single-quoted value, so the name of the folder gives way to the default.
    assert!(env.contains("\nBIGBROTR_INSTANCE=bigbrotr "), "{env}");
    assert_eq!(
        doc.same.unwrap(),
        "bigbrotr init --yes --data './big data $HOME #1'"
    );
    assert!(
        shown
            .text
            .contains("not mounted here, so its disk is not known"),
        "{}",
        shown.text
    );
    let quote = Host {
        data: "./it's".into(),
        ..host(&seeds)
    };
    empty("quote");
    assert_eq!(failure(yes(&[], &quote)).0, 2);
    assert!(files().is_empty());
}

/// Property: with search on the need of question 4 is that of the text index where the relays need less; with `--search
/// off` it is the need of the relays alone. On a machine or a disk that holds the answers but not their index `init` names
/// that flag first, then a narrower answer that fits with the index; where neither alone is enough it names the narrower
/// answer, and the wider one that goes with the flag; a `memory` above what is there, with room for the need, is no
/// reason to turn search off. Source of truth: the table of docs/spec/config.md#search-cost: 5.3 M events a day are 50.1
/// GB of text of every kind a month, above its first row, whose last row takes `memory = "8GB"`. The first 332 lines are
/// under it with 0.957 + 32 × 0.043 / 1512 = 95.791 % of them (the curve of the fixture from line 300 to 1,812): × 5.3 M
/// events × 30.4 days × 311 B = 47.999 GB, and one line more has 48.0007 GB; and the arithmetic of docs/spec/config.md#init-files at 3 M events a day and the default
/// kinds: 673 GB of history and 120 GB for the search, 1.1 G events in 365 days.
#[test]
fn need_of_the_text_index() {
    let (many, seeds) = (fixture(5_300_000), fixture(3_000_000));
    let at = |seeds: &Seeds, flags: &[&str], available: u64, free: u64| {
        empty("search-need");
        let mut host = host(seeds);
        host.memory.available = available;
        host.disk.as_mut().unwrap().free = free;
        let shown = yes(flags, &host);
        let words = shown.text.split_whitespace().collect::<Vec<_>>().join(" ");
        (shown.doc.unwrap().answers.memory_bytes, words)
    };
    let of = |flags: &[&str], available: u64, free: u64| {
        let all = [flags, &["--search", "all"]].concat();
        let is_off = flags.contains(&"off");
        at(&many, if is_off { flags } else { &all }, available, free)
    };
    let (large, wide) = (58 * GB, 3_600 * GB);
    let list = ["--relays", "seeds:400"];

    let (with, text) = of(&list, large, wide);
    assert_eq!(with, 8 * GB);
    let row = "memory 8GB, the computed need, that of the text index";
    assert!(text.contains(row), "{text}");
    let (without, text) = of(&[&list[..], &["--search", "off"]].concat(), large, wide);
    assert!(without < 8 * GB, "{without}");
    assert!(!text.contains("text index"), "{text}");

    let (_, text) = of(&list, 7 * GB, wide);
    let says =
        "the text index can stop by itself; collection goes on. Narrower: --search off needs";
    assert!(text.contains(says), "{text}");
    assert!(text.contains(", or --relays seeds:332 needs"), "{text}");
    let (_, text) = of(&[], 6 * GB, wide);
    let (_, narrower) = text
        .split_once("Narrower: --relays seeds:332 needs")
        .unwrap();
    let (_, wider) = narrower.split_once(", or --relays seeds:").unwrap();
    let (lines, rest) = wider.split_once(' ').unwrap();
    assert!(lines.parse::<u32>().unwrap() > 332, "{text}");
    assert!(rest.starts_with("--search off needs"), "{text}");
    let (_, text) = of(&[&list[..], &["--memory", "100GB"]].concat(), large, wide);
    assert!(text.contains("100 GB of memory does not fit"), "{text}");
    assert!(!text.contains("Narrower"), "{text}");

    let (_, text) = at(&seeds, &[], large, 800 * GB);
    let says = "Narrower: --search off (about 673 GB), or --since 365d (about 692 GB).";
    assert!(text.contains(says), "{text}");
    let (_, text) = at(&seeds, &["--search", "off"], large, 500 * GB);
    assert!(
        text.contains("Narrower: --since 180d (about 320 GB)."),
        "{text}"
    );
}

/// Property: a disk that history fills in less than 3 months gets the commented `keep` line with the proposed size, and
/// the summary names it; the line is a comment, so `keep` is not active, and with its `#` taken away the file passes. A
/// larger disk gets the line of the default and nothing in the summary. Source of truth: the example of
/// docs/spec/config.md#keep: 500 GB at 3 M events a day with search on gives "360GB".
#[test]
fn keep_line() {
    let seeds = fixture(3_000_000);
    let of = |free: u64| {
        empty("keep");
        let mut host = host(&seeds);
        host.disk.as_mut().unwrap().free = free;
        let shown = yes(&[], &host);
        let toml = fs::read_to_string("bigbrotr.toml").unwrap();
        let lines: Vec<&str> = toml.lines().filter(|l| l.contains("keep = ")).collect();
        assert_eq!(lines.len(), 1, "{toml}");
        (shown.text, toml.clone(), lines[0].to_owned())
    };
    let (summary, toml, line) = of(500 * GB);
    assert!(line.starts_with("# keep = \"360GB\"  "), "{line}");
    assert!(summary.contains("proposed: keep = \"360GB\""), "{summary}");
    let used = toml.replace("# keep = \"360GB\"", "keep = \"360GB\"");
    let checked = crate::config::check_text(used, host(&seeds).today, &seeds);
    assert!(checked.errors.is_empty(), "{:?}", checked.errors);

    let (summary, _, line) = of(3_600 * GB);
    assert!(line.starts_with("# keep = \"off\"  "), "{line}");
    assert!(!summary.contains("keep = "), "{summary}");
}

/// Property: `--content-max` writes the key, which passes the check, and its file says how it was made; every size is
/// then one number, the low end of the range that the default gives, and nothing offers the key again. A size that the
/// file refuses is refused here. Source of truth: docs/spec/config.md#content-max, and the header of the fixture: 45 of
/// its 481 B are large contents.
#[test]
fn content_max_flag() {
    let seeds = fixture(3_000_000);
    let host = host(&seeds);
    let toml = planned(&["--content-max", "16KiB"], &host);
    assert!(toml.contains("\ncontent_max = \"16KiB\" "), "{toml}");
    assert!(
        toml.contains("# same file: bigbrotr init --yes --content-max 16KiB\n"),
        "{toml}"
    );
    let checked = crate::config::check_text(toml, host.today, &seeds);
    assert!(checked.errors.is_empty(), "{:?}", checked.errors);
    assert!(planned(&[], &host).contains("saves about 45 B per event"));

    let of = |flags: &[&str]| {
        empty("content-max");
        yes(flags, &host).text
    };
    let (all, limited) = (of(&[]), of(&["--content-max", "16KiB"]));
    assert!(all.contains("about 610 to 673 GB once"), "{all}");
    assert!(limited.contains("about 610 GB once"), "{limited}");
    let words = limited.split_whitespace().collect::<Vec<_>>().join(" ");
    assert!(
        words.contains("no content above 16KiB of a kind that people do not read"),
        "{limited}"
    );
    for wrong in ["16", "1MiB", "8GB"] {
        let answers = Answers::of(&args(&["--content-max", wrong]), host.seeds);
        assert!(
            answers.is_err() || draft(&answers.unwrap(), &host).is_err(),
            "{wrong}"
        );
    }
}

/// Property: `.env` names the Compose project after the install folder, as Compose names a folder: lower-case letters,
/// digits, `-` and `_`, none of the last two at the start, and `bigbrotr` for a folder that has none of them; it has the
/// SQL port, and `config env` takes both. The offset of the host from UTC, in the form of `date +%z`, stands in
/// `quiet_hour`, which `config check` reads back; a zone name gives the default. Sources of truth: the rule of the
/// Compose specification for a project name, docs/spec/deploy.md#two-installations, docs/spec/config.md#quiet-hour.
#[test]
fn env_names_the_project() {
    let seeds = fixture(3_000_000);
    for (n, (folder, project)) in [
        ("bigbrotr", "bigbrotr"),
        ("bigbrotr-new", "bigbrotr-new"),
        ("My Relays.2", "myrelays2"),
        ("_-_archive_7", "archive_7"),
        ("Ärchiv", "rchiv"),
        ("数据", "bigbrotr"),
    ]
    .into_iter()
    .enumerate()
    {
        empty(&format!("project-{n}"));
        let named = Host {
            instance: folder.into(),
            ..host(&seeds)
        };
        yes(&[], &named).doc.unwrap();
        let env = own_env();
        assert!(
            env.contains(&format!("\nCOMPOSE_PROJECT_NAME={project} ")),
            "{env}"
        );
        assert!(env.contains("\nBIGBROTR_SQL_PORT=8123 "), "{env}");
    }
    for (n, (zone, line)) in [
        ("+0900", "\nquiet_hour = \"03:00+09:00\" "),
        ("-0330", "\nquiet_hour = \"03:00-03:30\" "),
        ("+0000", "\n# quiet_hour = \"03:00\" "),
        ("Europe/Rome", "\n# quiet_hour = \"03:00\" "),
        ("", "\n# quiet_hour = \"03:00\" "),
    ]
    .into_iter()
    .enumerate()
    {
        empty(&format!("zone-{n}"));
        let quiet_hour = QuietHour::at_offset(zone).unwrap_or_default();
        let there = Host {
            quiet_hour,
            ..host(&seeds)
        };
        yes(&[], &there).doc.unwrap();
        let toml = text_of("bigbrotr.toml");
        assert!(toml.contains(line), "{zone}: {toml}");
        let checked = crate::config::check_text(toml, there.today, &seeds);
        assert_eq!(checked.valid.unwrap().0.quiet_hour, quiet_hour, "{zone}");
    }
}

/// Property: in a build with no seed list `init` takes the relays that the person names, with a flag or at the
/// question, and writes a file that `config check` accepts there; each number that comes from the list is not known, and
/// no answer offers the list. With no relay it is refused with the command that works, and writes nothing. Source of
/// truth: docs/spec/config.md#shares ("Without a seed list"): 2 sockets for one relay, so 3GB.
#[test]
fn own_relays_need_no_list() {
    let none = Seeds::none();
    let host = host(&none);
    let relay = "wss://relay.example.com";
    empty("no-list");
    let (code, text) = failure(yes(&[], &host));
    assert_eq!(code, 2, "{text}");
    assert!(text.contains("bigbrotr init --relay wss://"), "{text}");
    assert!(files().is_empty());

    for (folder, flags, answers) in [
        ("flag", &["--relay", relay, "--yes"][..], &[][..]),
        ("enter", &[], &["", relay, "", "", "", ""]),
        (
            "typed",
            &[],
            &["2", "discovered", "seeds:20", relay, "", "", ""],
        ),
    ] {
        empty(folder);
        let shown = session(flags, &host, answers);
        let doc = shown.doc.unwrap();
        assert_eq!(doc.answers.relays, relay, "{}", shown.text);
        assert_eq!(doc.answers.memory_bytes, 3 * GB);
        assert_eq!(
            (doc.estimate.month_bytes, doc.estimate.live_month_bytes),
            (None, None)
        );
        assert_eq!(doc.estimate.seeds_date, None);
        assert!(
            shown
                .text
                .contains("not known: this build has no seed list")
        );
        for of_a_list in ["seed relays", "answer 2 with"] {
            assert!(!shown.text.contains(of_a_list), "{}", shown.text);
        }
        let path = Path::new("bigbrotr.toml");
        let checked = crate::config::check(path, host.today, None);
        assert!(checked.valid.is_some(), "{:?}", checked.errors);
        assert!(
            checked.notes.iter().any(|n| n.contains("[census] canary")),
            "{:?}",
            checked.notes
        );
    }
    fs::write(
        "bigbrotr.toml",
        "[collect]\nrelays = \"discovered\"\n[resources]\nmemory = \"16GB\"\n",
    )
    .unwrap();
    let checked = crate::config::check(Path::new("bigbrotr.toml"), host.today, None);
    assert_eq!(checked.errors[0].rule, "seeds");
}

/// Property: question 4 accepts the need that it prints, for one relay, for many and for the whole registry, and the
/// smallest size too, with fewer live sockets where the relays need more. Source of truth: the questions themselves:
/// each size is typed; docs/spec/config.md#shares (107 live sockets at 3GB).
#[test]
fn the_printed_need_is_accepted() {
    let seeds = fixture(3_000_000);
    let host = host(&seeds);
    let urls: Vec<String> = (0..4)
        .map(|n| format!("wss://own{n}.example.com"))
        .collect();
    let own: Vec<&str> = std::iter::once("3")
        .chain(urls.iter().map(String::as_str))
        .chain([""])
        .collect();
    let one = ["wss://relay.example.com"];
    for (name, which) in [("four", &own[..]), ("one", &one), ("all", &["1"])] {
        empty(name);
        let to_four = [which, &["", ""]].concat();
        let shown = session(&[], &host, &[&to_four[..], &[""]].concat());
        let printed = |text: &str| {
            let (_, rest) = text.split_once("(need: ").unwrap();
            rest.split_once(')').unwrap().0.to_owned()
        };
        let need = printed(&shown.text);
        let whole: u64 = need.strip_suffix("GB").unwrap().parse().unwrap();
        empty(name);
        let shown = session(&[], &host, &[&to_four[..], &[need.as_str()]].concat());
        assert_eq!(shown.doc.unwrap().answers.memory_bytes, whole * GB);
        empty(name);
        let shown = session(&[], &host, &[&to_four[..], &["3GB"]].concat());
        assert_eq!(
            shown.text.contains("live first: 107 of 1,812 live sockets"),
            whole > 3,
            "{name}"
        );
        assert_eq!(shown.doc.unwrap().answers.memory_bytes, 3 * GB);
    }
}

/// Property: a list at a relay question is told to be one, in both places where a URL is asked for, and the relays then
/// come one by one. Source of truth: docs/spec/cli.md#init.
#[test]
fn one_relay_for_each_answer() {
    let seeds = fixture(3_000_000);
    empty("list");
    let both = "wss://a.example.com, wss://b.example.com";
    let answers = [
        both,
        "3",
        both,
        "wss://a.example.com",
        "wss://b.example.com",
        "",
        "",
        "",
        "",
    ];
    let shown = session(&[], &host(&seeds), &answers);
    assert_eq!(
        shown.text.matches("one relay for each answer").count(),
        2,
        "{}",
        shown.text
    );
    assert!(!shown.text.contains("host name"), "{}", shown.text);
    assert_eq!(
        shown.doc.unwrap().answers.relays,
        "wss://a.example.com wss://b.example.com"
    );
}

/// Property: when the person is in another folder than the installation, `next:` begins with the way into it; else no
/// command is a `cd`. On the screen a long path stays one word. Source of truth: docs/spec/deploy.md#one-line. What root
/// types: `init::root_types_the_printed_lines` of the deploy tests.
#[test]
fn next_begins_in_the_folder() {
    let seeds = fixture(3_000_000);
    for (folder, cd) in [
        (None, None),
        (Some("/root/bigbrotr"), Some("cd /root/bigbrotr")),
        (Some("/srv/it's $HOME"), Some(r"cd '/srv/it'\''s $HOME'")),
    ] {
        empty("next");
        let host = Host {
            folder: folder.map(str::to_owned),
            ..host(&seeds)
        };
        let next = yes(&[], &host).doc.unwrap().next;
        let first = next.iter().find(|c| c.starts_with("cd "));
        assert_eq!(first.map(String::as_str), cd);
        assert_eq!(next[0].starts_with("cd "), cd.is_some(), "{next:?}");
    }
    let of = |text: &str| {
        text.replace(
            "LONG",
            "/srv/a-long-name-of-a-folder/with-one-more-name-below-it",
        )
    };
    for (folder, word) in [
        (
            "LONG/and-one-more-below/bigbrotr",
            "LONG/and-one-more-below/bigbrotr",
        ),
        (
            "LONG/and one more below/bigbrotr",
            "'LONG/and one more below/bigbrotr'",
        ),
        (
            "LONG/it's one more below/bigbrotr",
            r"'LONG/it'\''s one more below/bigbrotr'",
        ),
    ] {
        empty("next");
        let host = Host {
            folder: Some(of(folder)),
            ..host(&seeds)
        };
        let line = format!("\n  cd {}\n", of(word));
        let shown = yes(&[], &host).text;
        assert!(shown.contains(&line), "{shown}");
    }
}

/// Property: `init --restore` makes an install folder whose `bigbrotr.toml` is a placeholder with the memory of this
/// machine: a valid file of a relay that does not exist, so no start puts a row into the engines before the restore.
/// It asks nothing, keeps the files that came from the old host, writes the target into `.env`, and gives the commands
/// of the restore. A `secrets/` with an engine password is an installation, which it refuses. It measures the host, and
/// warns of a slow disk, with no need: the relays are in the backup. Source of truth: docs/spec/cli.md#init-restore.
#[test]
fn a_folder_for_a_restore() {
    let seeds = fixture(3_000_000);
    let url = "s3://bucket/backups";
    let host = host(&seeds);
    empty("restore");
    let key = keep_key();
    assert_eq!(files::kept(), Some(vec!["identity_key".to_owned()]));
    let shown = session(&["--restore", url], &host, &[]);
    let doc = shown.doc.unwrap();
    assert_eq!(fs::read("secrets/identity_key").unwrap(), key);
    assert_eq!(doc.kept, Some(vec!["identity_key".to_owned()]));
    assert!(!doc.files.contains(&"secrets/identity_key".to_owned()));
    assert!(doc.files.contains(&"secrets/pg_reader".to_owned()));
    assert_eq!((doc.same, doc.backup.as_deref()), (None, Some("s3")));
    assert!(text_of(".env").contains(&format!("BIGBROTR_BACKUP_URL={url}\n")));
    let commands: Vec<&str> = doc.next.iter().map(String::as_str).collect();
    let said = shown.text.split_whitespace().collect::<Vec<_>>().join(" ");
    assert!(said.contains("no backup of this host yet"), "{said}");
    let last = [
        "./bigbrotr backup list",
        "./bigbrotr restore <id>",
        "docker compose up -d",
        "./bigbrotr doctor --full",
    ];
    assert!(commands.ends_with(&last), "{commands:?}");
    let file = text_of("bigbrotr.toml");
    assert!(file.starts_with(&format!("{}\n", files::PLACEHOLDER)));
    let checked = crate::config::check(Path::new("bigbrotr.toml"), host.today, None);
    let (config, derived) = checked.valid.unwrap();
    assert_eq!(derived.memory, 58 * GB);
    let crate::config::Relays::Listed(relays) = config.relays else {
        panic!("not a list");
    };
    let relays: Vec<&str> = relays.iter().map(RelayUrl::as_str).collect();
    assert_eq!(relays, ["wss://relay.example.com"]);

    let shown = session_in("restore-7", &["--restore", url, "--memory", "7GB"], &host);
    assert_eq!(shown.doc.unwrap().answers.memory_bytes, 7 * GB);
    assert!(shown.text.contains("a new identity"), "{}", shown.text);
    let slow = Host {
        speed: Measured::hdd("./data"),
        ..host
    };
    let shown = session_in("restore-slow", &["--restore", url], &slow);
    let doc = serde_json::to_value(shown.doc.unwrap()).unwrap();
    assert_eq!(doc["machine"]["probe"]["disk"]["state"], "too_slow");
    assert_eq!(
        doc["machine"]["probe"]["memory"]["needed_bytes"],
        serde_json::Value::Null
    );
    let [warning] = doc["warnings"].as_array().unwrap().as_slice() else {
        panic!("{}", doc["warnings"]);
    };
    let said = shown.text.split_whitespace().collect::<Vec<_>>().join(" ");
    assert!(said.contains(warning.as_str().unwrap()), "{said}");
    // The folder that it made is an installation now.
    assert_eq!(files::kept(), None);
    for flag in ["--backup=file:///b", "--relays=seeds:20", "--since=7d"] {
        let words = ["bigbrotr", "init", "--restore", url, flag];
        assert!(Cli::try_parse_from(words).is_err(), "{flag}");
    }
}

/// `session` with no answers, in a new folder `name`.
fn session_in(name: &str, flags: &[&str], host: &Host<'_>) -> Shown {
    empty(name);
    session(flags, host, &[])
}
