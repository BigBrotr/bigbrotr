//! The scripts of the builds that hosted CI makes (docs/spec/code.md#artefacts, #ci): the source of the `-next` build,
//! the two files of a candidate as the acceptance scripts read them, and what holds before a release is built.

use std::fs;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::process::{Command, Output};

use bigbrotr_store::testkit::fresh_name;
use serde_json::Value;

use super::stack::{PINNED, VERSION, release_files, text};
use super::{Removed, read, root};

/// A new folder of the test, removed at its end.
fn folder() -> (PathBuf, Removed) {
    let dir = PathBuf::from(env!("CARGO_TARGET_TMPDIR")).join(fresh_name());
    fs::create_dir_all(&dir).unwrap();
    (dir.clone(), Removed(dir))
}

/// The names of the ClickHouse migration files under `root`, in order.
fn migrations(root: &Path) -> Vec<String> {
    let mut names: Vec<String> = fs::read_dir(root.join("migrations/clickhouse"))
        .unwrap()
        .map(|e| e.unwrap().file_name().into_string().unwrap())
        .filter(|name| name.starts_with(|c: char| c.is_ascii_digit()))
        .collect();
    names.sort();
    names
}

/// Property: `tests/upgrade/next DIR` ends `migrations/clickhouse/` and the list `CLICKHOUSE` with the probe, one number
/// above the last file, and gives every package of the workspace the version of the next stage, in the manifests and in
/// the lock; a folder that is there stays as it is. Sources of truth: the files of this checkout, and Cargo, which
/// refuses with `--locked` a lock that does not fit the manifests.
#[test]
fn next_context() {
    let (at, _removed) = folder();
    let dir = at.join("next");
    let next = |dir: &Path| {
        Command::new(root().join("tests/upgrade/next"))
            .arg(dir)
            .output()
            .unwrap()
    };
    let printed = text(&next(&dir), "next");
    let version = printed.trim_end();

    let mut want = migrations(&root());
    let last: u32 = want.last().unwrap()[..4].parse().unwrap();
    let probe = format!("{:04}_probe.sql", last + 1);
    want.push(probe.clone());
    assert_eq!(migrations(&dir), want);
    assert_eq!(
        fs::read_to_string(dir.join("migrations/clickhouse").join(&probe)).unwrap(),
        read("tests/upgrade/probe.sql")
    );
    let source = fs::read_to_string(dir.join("crates/store/src/migrations/mod.rs")).unwrap();
    let list = source.split("pub const CLICKHOUSE: ").nth(1).unwrap();
    let list = &list[..list.find("];").unwrap()];
    let entry = list.rsplit("Migration {").next().unwrap();
    for part in [
        format!("version: {},", last + 1),
        "name: \"probe\"".to_owned(),
        format!("migrations/clickhouse/{probe}\""),
    ] {
        assert!(entry.contains(&part), "{part}: {entry}");
    }

    let metadata = Command::new(env!("CARGO"))
        .args(["metadata", "--locked", "--offline", "--no-deps"])
        .args(["--format-version", "1"])
        .current_dir(&dir)
        .output()
        .unwrap();
    let metadata: Value = serde_json::from_str(&text(&metadata, "cargo metadata")).unwrap();
    let packages = metadata["packages"].as_array().unwrap();
    assert!(packages.len() > 1);
    for package in packages {
        assert_eq!(package["version"], version, "{}", package["name"]);
    }
    let own: toml::Table = read("Cargo.toml").parse().unwrap();
    let own = own["workspace"]["package"]["version"].as_str().unwrap();
    let parts: Vec<u32> = own.split('.').map(|n| n.parse().unwrap()).collect();
    assert_eq!(version, format!("{}.{}.0-next", parts[0], parts[1] + 1));

    fs::write(dir.join("Cargo.toml"), "mine").unwrap();
    assert_eq!(next(&dir).status.code(), Some(1));
    assert_eq!(fs::read_to_string(dir.join("Cargo.toml")).unwrap(), "mine");
}

/// Property: the folder that `release-files` writes is a candidate for the acceptance scripts, with a version of a stage
/// and with one that ends in `-next`: they find the image with its digest and the version. One changed byte fails it.
/// Source of truth: `candidate` of tests/acceptance/lib.sh, which this test runs as those scripts do.
#[test]
fn candidate_files() {
    let candidate = |dir: &Path| {
        let read = ". \"$1\"; candidate \"$2\"; printf '%s\\n' \"$IMAGE\" \"$VERSION\"";
        Command::new("sh")
            .args(["-euc", read, "sh"])
            .arg(root().join("tests/acceptance/lib.sh"))
            .arg(dir)
            .env("ACC_NAME", "candidate_files")
            .output()
            .unwrap()
    };
    for version in [VERSION, "0.4.0-next"] {
        let (dir, _removed) = folder();
        text(&release_files(&dir, PINNED, version), "release-files");
        let said = text(&candidate(&dir), "candidate");
        assert_eq!(said, format!("{PINNED}\n{version}\n"));

        let file = dir.join("compose.yaml");
        let changed = fs::read_to_string(&file).unwrap().replacen("bb", "bc", 1);
        fs::write(&file, changed).unwrap();
        let out = candidate(&dir);
        assert_eq!(out.status.code(), Some(1), "{version}");
        let error = String::from_utf8_lossy(&out.stderr);
        assert!(error.contains("SHA256SUMS"), "{error}");
    }
}

/// The date `days` days before today (UTC), as the header of a list has it.
fn days_ago(days: u32) -> String {
    let out = Command::new("date")
        .args(["-u", "-d", &format!("-{days} days"), "+%F"])
        .output()
        .unwrap();
    text(&out, "date").trim_end().to_owned()
}

/// Runs `script` with programs of the test before those of the computer: `docker` answers its call N as `answers` says at
/// N, and `sleep` waits for nothing. Gives what the script did, and each call: "docker compose pull", "sleep 5".
fn with_docker(script: &str, args: &[&str], answers: &[&str]) -> (Output, Vec<String>) {
    let (at, _removed) = folder();
    let (log, rows) = (at.join("log"), answers.iter().enumerate());
    let rows: String = rows
        .map(|(n, says)| format!("{}) {says} ;;\n", n + 1))
        .collect();
    let docker = "n=$(grep -c ^docker \"$LOG\")\ncase $n in\n".to_owned()
        + &rows
        + "*) echo no answer is left >&2; exit 1 ;;\nesac\n";
    for (name, then) in [("docker", &docker[..]), ("sleep", "")] {
        let program = at.join(name);
        let text = format!("#!/bin/sh\necho {name} \"$@\" >> \"$LOG\"\n{then}");
        fs::write(&program, text).unwrap();
        fs::set_permissions(&program, fs::Permissions::from_mode(0o755)).unwrap();
    }
    let path = format!("{}:{}", at.display(), std::env::var("PATH").unwrap());
    let mut run = Command::new(root().join("crates/bigbrotr").join(script));
    let out = run.args(args).env("PATH", path).env("LOG", &log).output();
    let calls = fs::read_to_string(&log).unwrap();
    (out.unwrap(), calls.lines().map(str::to_owned).collect())
}

/// Property: `release-publish` asks the registry again while it does not have the tag that it just took, for a minute at
/// most; another digest ends it at once, and so does a copy that failed. Source of truth: the answers of `docker`, a
/// program of the test, and its calls.
#[test]
fn release_publish_waits_for_a_late_registry() {
    const NO: &str = "echo 'ERROR: not found' >&2; exit 1";
    let publish = |answers: &[&str]| {
        let args = ["127.0.0.1:5000/b", "ghcr.io/b", "dev-1"];
        let (out, calls) = with_docker("src/deploy/release-publish", &args, answers);
        let slept = calls.iter().filter(|call| *call == "sleep 5").count();
        let error = String::from_utf8(out.stderr).unwrap();
        (
            out.status.code().unwrap(),
            slept,
            calls.len() - slept,
            error,
        )
    };
    // of each of the two names: its digest here, the copy, its digest there
    let late = [
        "echo A", "true", NO, NO, "echo A", "echo B", "true", "echo B",
    ];
    let (code, slept, asked, error) = publish(&late);
    assert_eq!((code, slept, asked), (0, 2, 8), "{error}");
    let (code, slept, asked, error) = publish(&["echo A", "true", NO, "echo C"]);
    assert_eq!((code, slept, asked), (1, 1, 4), "{error}");
    assert!(
        error.contains("ghcr.io/b:dev-1-runtime has the digest C, not A"),
        "{error}"
    );
    let (code, slept, asked, _) = publish(&["echo A", NO]);
    assert_eq!((code, slept, asked), (1, 0, 2));
    let never: Vec<&str> = ["echo A", "true"].into_iter().chain([NO; 60]).collect();
    let (code, slept, asked, error) = publish(&never);
    assert_eq!((code, slept, asked), (1, 11, 14), "{error}");
}

/// Property: `pull-engines` pulls once more when a pull broke, and never a third time. Source of truth: the answers of
/// `docker`, a program of the test, and its calls.
#[test]
fn pull_engines_tries_twice() {
    for (answers, code, asked) in [
        (&["true"][..], 0, 1),
        (&["exit 1", "true"], 0, 2),
        (&["exit 1", "exit 1", "true"], 1, 2),
    ] {
        let (out, calls) = with_docker("tests/deploy/pull-engines", &[], answers);
        let pulls = calls
            .iter()
            .filter(|call| *call == "docker compose pull --quiet clickhouse postgres");
        assert_eq!(
            (out.status.code().unwrap(), pulls.count()),
            (code, asked),
            "{calls:?}"
        );
    }
}

/// Property: `release-check` passes for a commit with a green push run and two lists of at most 60 days with one URL per
/// host, and names each rule that does not hold: a commit that is not green, no answer of GitHub, a list that is missing,
/// has no date, a date after today or is 61 days old, a second URL on one host in each form that is the same host, and a
/// URL of a host that asked to leave the list, by its name or by a URL, or no file of these relays. Sources of truth:
/// docs/spec/config.md#init-tests (60 days), docs/spec/census.md#seeds (one URL per host) and #seeds-exclude. GitHub is a
/// program of the test, `gh` on the PATH of the script, which answers with the commit that has a green run.
#[test]
fn release_check_names_each_rule() {
    const GREEN: &str = "8ecf9941e561488f8b8ace105184317f44249643";
    let (at, _removed) = folder();
    let bin = at.join("bin");
    fs::create_dir(&bin).unwrap();
    let gh = bin.join("gh");
    let path = format!("{}:{}", bin.display(), std::env::var("PATH").unwrap());
    let check = |answer: &str,
                 sha: &str,
                 seeds: Option<&str>,
                 ranges: Option<&str>,
                 excluded: Option<&str>|
     -> Output {
        fs::write(&gh, format!("#!/bin/sh\n{answer}\n")).unwrap();
        fs::set_permissions(&gh, fs::Permissions::from_mode(0o755)).unwrap();
        let config = at.join(fresh_name());
        fs::create_dir(&config).unwrap();
        for (name, content) in [
            ("seeds.txt", seeds),
            ("cdn-ranges.txt", ranges),
            ("seeds-exclude.txt", excluded),
        ] {
            if let Some(content) = content {
                fs::write(config.join(name), content).unwrap();
            }
        }
        Command::new(root().join("crates/bigbrotr/src/deploy/release-check"))
            .arg(sha)
            .arg(&config)
            .env("PATH", &path)
            .output()
            .unwrap()
    };
    let green = format!("case \"$*\" in *'--commit {GREEN} '*) echo {GREEN} ;; esac");
    let list = |days: u32, rows: &str| format!("# date: {}\n{rows}", days_ago(days));
    let two = "wss://a.example.com  # 0.1 1\nwss://b.example.com/path  # 0.1 1\n";
    let (seeds, ranges) = (list(0, two), list(60, "192.0.2.0/24\n"));
    // Relays of other hosts: a name below one of the list is another host.
    let others =
        "# A comment.\nc.example.com  # 2027-01-02 #12\nwss://x.b.example.com  # 2027-01-03 #13\n";
    let left = Some(others);
    let passes = check(&green, GREEN, Some(&seeds), Some(&ranges), left);
    text(&passes, "a green commit with two lists of now");

    let other = GREEN.replace('8', "9");
    let old = list(61, two);
    let after = format!("# date: 2999-01-01\n{two}");
    let loose = format!("# date: yesterday\n{two}");
    let host = "more than one URL on a host";
    let twice = |second: &str| list(0, &format!("wss://a.example.com\n{second}\n"));
    let same = [
        twice("wss://a.example.com/inbox"),
        twice("ws://a.example.com"),
        twice("wss://A.Example.com:444"),
        twice("wss://a.example.com.?x=1"),
    ];
    let mut cases = vec![
        (
            &green[..],
            &other[..],
            Some(&seeds[..]),
            "no green push run",
        ),
        ("exit 1", GREEN, Some(&seeds), "no green push run"),
        (&green, GREEN, None, "seeds.txt is missing"),
        (&green, GREEN, Some(""), "seeds.txt is missing"),
        (&green, GREEN, Some(two), "has no line"),
        (&green, GREEN, Some(&loose), "has no line"),
        (&green, GREEN, Some(&after), "a date after today"),
        (&green, GREEN, Some(&old), "is 61 days old"),
    ];
    cases.extend(same.iter().map(|s| (&green[..], GREEN, Some(&s[..]), host)));
    for (answer, sha, seeds, says) in cases {
        let out = check(answer, sha, seeds, Some(&ranges), left);
        let error = String::from_utf8_lossy(&out.stderr);
        assert_eq!(out.status.code(), Some(1), "{says}: {error}");
        assert_eq!(error.lines().count(), 1, "one rule: {error}");
        assert!(error.contains(says), "{says}: {error}");
    }
    let out = check(&green, GREEN, Some(&seeds), Some(&old), left);
    let error = String::from_utf8_lossy(&out.stderr);
    assert!(error.contains("cdn-ranges.txt is 61 days old"), "{error}");

    let of = |excluded| check(&green, GREEN, Some(&seeds), Some(&ranges), excluded);
    text(&of(Some("# None asked yet.\n")), "no relay asked to leave");
    for (excluded, says) in [
        (None, "seeds-exclude.txt is missing"),
        (
            Some("b.example.com  # 2027-01-02 #12\n"),
            "wss://b.example.com/path",
        ),
        (
            Some("wss://a.example.com  # 2027-01-02 #12\n"),
            "wss://a.example.com",
        ),
        (
            Some("ws://b.example.com:81/chat  # 2027-01-02 #12\n"),
            "wss://b.example.com/path",
        ),
    ] {
        let out = of(excluded);
        let error = String::from_utf8_lossy(&out.stderr);
        assert_eq!(out.status.code(), Some(1), "{says}: {error}");
        assert_eq!(error.lines().count(), 1, "one rule: {error}");
        assert!(error.contains(says), "{says}: {error}");
    }
}

/// The scripts of a build, in the folder of the release Compose file.
fn script(name: &str) -> Command {
    Command::new(root().join("crates/bigbrotr/src/deploy").join(name))
}

/// The first bytes of a program for `target` and then `rest`: e_machine of its ELF header is at byte 18, 62 for x86-64
/// and 183 for aarch64 (elf(5)).
fn program(target: &str, rest: &str) -> Vec<u8> {
    let machine: u16 = if target.starts_with("x86_64") {
        62
    } else {
        183
    };
    let mut bytes = b"\x7fELF\x02\x01\x01".to_vec();
    bytes.resize(18, 0);
    bytes.extend(machine.to_le_bytes());
    bytes.extend(rest.bytes());
    bytes
}

/// Property: `release-verify` passes for the files that the scripts of a release write, and names what does not hold in
/// each wrong release: a file that is missing or that SHA256SUMS does not name, one byte of a binary changed, also when
/// SHA256SUMS was written again after it, a program of the other machine, a crate that an SBOM lacks or has at another
/// version, an SBOM without the toolchain, another install.sh, another image; and, with a commit, a file and an image that release.yml did
/// not sign for it. Sources of truth: docs/spec/deploy.md#signed-releases and the Cargo.lock and the Dockerfile of this
/// checkout, which release-verify reads by itself. GitHub is a program of the test, `gh` on the PATH of the script.
#[test]
fn release_verify_names_each_fault() {
    const COMMIT: &str = "8ecf9941e561488f8b8ace105184317f44249643";
    const TARGETS: [&str; 2] = ["x86_64-linux-musl", "aarch64-linux-musl"];
    // The image of the tag: another digest than the runtime image.
    let tag = PINNED.replace("-runtime", "").replace("0101", "0202");
    let digest = tag.split_once('@').unwrap().1;
    let archive = |dir: &Path, target: &str, bytes: &[u8]| {
        fs::write(dir.join("bigbrotr"), bytes).unwrap();
        let file = format!("bigbrotr-{VERSION}-{target}.tar.gz");
        let out = Command::new("tar")
            .args(["-czf", &file, "bigbrotr"])
            .current_dir(dir)
            .output();
        text(&out.unwrap(), "tar");
        fs::remove_file(dir.join("bigbrotr")).unwrap();
    };
    let sums = |dir: &Path| {
        text(
            &script("release-sums").arg(dir).output().unwrap(),
            "release-sums",
        );
    };
    let (at, _removed) = folder();
    let whole = at.join("whole");
    fs::create_dir(&whole).unwrap();
    let mut binaries = Vec::new();
    for target in TARGETS {
        let own = program(target, "its code");
        archive(&whole, target, &own);
        fs::write(at.join(target), &own).unwrap();
        binaries.push(format!("{target}={}", at.join(target).display()));
        let sbom = whole.join(format!("bigbrotr-{VERSION}-{target}.spdx.json"));
        let out = script("release-sbom")
            .arg(sbom)
            .arg(VERSION)
            .arg(binaries.last().unwrap())
            .output();
        text(&out.unwrap(), "release-sbom");
    }
    let of_image = format!("bigbrotr-{VERSION}-image.spdx.json");
    let out = script("release-sbom")
        .arg(whole.join(&of_image))
        .args([VERSION, "--image", &tag, "--image", PINNED])
        .args(&binaries)
        .output();
    text(&out.unwrap(), "release-sbom");
    fs::write(
        whole.join("image-digest.txt"),
        format!("ghcr.io/bigbrotr/bigbrotr@{digest}\n"),
    )
    .unwrap();
    fs::copy(root().join("deploy/install.sh"), whole.join("install.sh")).unwrap();
    text(&release_files(&whole, PINNED, VERSION), "release-files");

    let bin = at.join("bin");
    fs::create_dir(&bin).unwrap();
    let path = format!("{}:{}", bin.display(), std::env::var("PATH").unwrap());
    let verify = |dir: &Path, unsigned: &str, commit: &[&str]| -> Output {
        // It signed for COMMIT, by release.yml, every subject but `unsigned`.
        let gh = format!(
            "#!/bin/sh\n[ \"$1 $2 $3\" != \"attestation verify {unsigned}\" ] || exit 1\n\
             case \"$*\" in *\"--source-digest {COMMIT} \"*/.github/workflows/release.yml) ;; *) exit 1 ;; esac\n"
        );
        fs::write(bin.join("gh"), gh).unwrap();
        fs::set_permissions(bin.join("gh"), fs::Permissions::from_mode(0o755)).unwrap();
        let mut run = script("release-verify");
        run.arg(dir).arg(VERSION).args(commit).env("PATH", &path);
        run.output().unwrap()
    };
    text(&verify(&whole, "", &[]), "the files of a release");
    text(&verify(&whole, "", &[COMMIT]), "a signed release");

    let first = format!("bigbrotr-{VERSION}-{}.tar.gz", TARGETS[0]);
    let of_first = format!("bigbrotr-{VERSION}-{}.spdx.json", TARGETS[0]);
    let change = |file: &str, from: &str, to: &str| {
        let (file, from, to) = (file.to_owned(), from.to_owned(), to.to_owned());
        move |dir: &Path| {
            let held = fs::read_to_string(dir.join(&file)).unwrap();
            assert!(held.contains(&from), "{file} holds no {from}");
            fs::write(dir.join(&file), held.replacen(&from, &to, 1)).unwrap();
        }
    };
    let lock = fs::read_to_string(root().join("Cargo.lock")).unwrap();
    let serde = lock.split("name = \"serde\"\nversion = \"").nth(1).unwrap();
    let serde = serde.split('"').next().unwrap();
    let crate_line =
        |version: &str| format!("\"name\": \"serde\",\n   \"versionInfo\": \"{version}\"");
    let without = format!("does not list: serde {serde}");
    let dockerfile = read("Dockerfile");
    let toolchain = &dockerfile.split("@sha256:").nth(1).unwrap()[..64];
    type Fault<'a> = Box<dyn Fn(&Path) + 'a>;
    let cases: Vec<(&str, bool, Fault, String)> = vec![
        (
            "a changed binary",
            false,
            Box::new(|dir| archive(dir, TARGETS[0], &program(TARGETS[0], "its c0de"))),
            "a file does not fit SHA256SUMS".to_owned(),
        ),
        (
            "a changed binary with new sums",
            true,
            Box::new(|dir| archive(dir, TARGETS[0], &program(TARGETS[0], "its c0de"))),
            format!("{of_first} does not name the binary of {}", TARGETS[0]),
        ),
        (
            "a program of the other machine",
            true,
            Box::new(|dir| archive(dir, TARGETS[1], &program(TARGETS[0], "its code"))),
            format!("the binary of {} is no program of that machine", TARGETS[1]),
        ),
        (
            "no crate in the SBOM of a binary",
            true,
            Box::new(change(
                &of_first,
                &crate_line(serde),
                &crate_line(serde).replace("serde", "other"),
            )),
            format!("{of_first} {without}"),
        ),
        (
            "another version of a crate in the SBOM of the images",
            true,
            Box::new(change(&of_image, &crate_line(serde), &crate_line("0.0.0"))),
            format!("{of_image} {without}"),
        ),
        (
            "no toolchain in the SBOM of a binary",
            true,
            Box::new(change(&of_first, toolchain, &"0".repeat(64))),
            format!("{of_first} does not name the toolchain of the Dockerfile"),
        ),
        (
            "an SBOM that is no document",
            true,
            Box::new(|dir| fs::write(dir.join(&of_first), "{").unwrap()),
            format!("{of_first} is no SPDX document"),
        ),
        (
            "a file that is not there",
            true,
            Box::new(|dir| fs::remove_file(dir.join(&first)).unwrap()),
            format!("{first} is missing"),
        ),
        (
            "a file beside the sums",
            false,
            Box::new(|dir| fs::write(dir.join("notes.txt"), "x").unwrap()),
            "SHA256SUMS does not name notes.txt".to_owned(),
        ),
        (
            "another script of the short line",
            true,
            Box::new(change("install.sh", "main \"$@\"", "main")),
            "install.sh is not that of this checkout".to_owned(),
        ),
        (
            "another image",
            true,
            Box::new(change("image-digest.txt", "0202", "0303")),
            format!("{of_image} does not name"),
        ),
    ];
    for (hostile, again, fault, says) in &cases {
        let dir = at.join(fresh_name());
        let out = Command::new("cp").arg("-r").args([&whole, &dir]).output();
        text(&out.unwrap(), "cp");
        fault(&dir);
        if *again {
            sums(&dir);
        }
        let out = verify(&dir, "", &[]);
        let error = String::from_utf8_lossy(&out.stderr);
        assert_eq!(out.status.code(), Some(1), "{hostile}: {error}");
        assert!(
            error.contains(says.as_str()),
            "{hostile}, not {says:?}: {error}"
        );
    }
    let image = format!("oci://ghcr.io/bigbrotr/bigbrotr@{digest}");
    let other = COMMIT.replace('8', "9");
    for (unsigned, commit, says) in [
        (
            "compose.yaml",
            COMMIT,
            "no signed origin of compose.yaml".to_owned(),
        ),
        (&image[..], COMMIT, format!("no signed origin of {image}")),
        ("", &other, "no signed origin of SHA256SUMS".to_owned()),
    ] {
        let out = verify(&whole, unsigned, &[commit]);
        let error = String::from_utf8_lossy(&out.stderr);
        assert_eq!(out.status.code(), Some(1), "{says}: {error}");
        assert!(error.contains(&says), "{says}: {error}");
        assert_eq!(error.lines().count() == 1, commit == COMMIT, "{error}");
    }
}
