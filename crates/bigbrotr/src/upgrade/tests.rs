use std::collections::BTreeMap;
use std::path::PathBuf;
use std::sync::{Arc, Mutex};

use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpListener;

use super::*;
use crate::cli::Style;
use crate::render::screens::{PIPE, Reference, TTY};

/// The document of an upgrade from 1.4.0 to 1.5.0 with a backup.
fn upgraded() -> UpgradeDoc {
    let image = |name: &str, version: &str, was: Option<&str>| Image {
        name: name.into(),
        version: version.into(),
        was: was.map(Into::into),
        pinned: true,
    };
    UpgradeDoc {
        format: UpgradeFormat::V1,
        ok: true,
        from: "1.4.0".into(),
        to: Some("1.5.0".into()),
        released: None,
        newest: None,
        candidate: false,
        source: Some("github.com/BigBrotr/bigbrotr/releases/tag/v1.5.0".into()),
        images: vec![
            image("bigbrotr", "1.5.0", Some("1.4.0")),
            image("clickhouse", "26.8.62.4", Some("26.8.59.11")),
            image("postgres", "18.1", None),
        ],
        backup: Some(PreBackup {
            tag: "pre-1.5.0".into(),
            target: "s3://bucket/attic".into(),
            id: Some("2027-05-18T0911Z".into()),
            bytes_written: Some(700_000_000),
            elapsed_s: Some(31),
        }),
        dry_run: false,
        kept: Some("compose.yaml.1.4.0".into()),
        wrote: Some(COMPOSE.into()),
        next: STEPS.map(Into::into).to_vec(),
    }
}

/// The text that `upgrade` prints in two parts, before and after it writes.
fn text(doc: &UpgradeDoc, style: &Style) -> String {
    render::upgrade::checked(doc, style) + &render::upgrade::done(doc, style)
}

/// The reference screens of `upgrade`.
pub(crate) fn references() -> Vec<Reference> {
    let next = |newest: Option<&str>, to: Option<&str>| UpgradeDoc {
        to: to.map(Into::into),
        released: to.map(|_| "2027-04-28".into()),
        newest: newest.map(Into::into),
        source: None,
        images: Vec::new(),
        backup: None,
        dry_run: true,
        kept: None,
        wrote: None,
        next: to
            .map(|to| format!("bigbrotr upgrade {to}"))
            .into_iter()
            .collect(),
        ..upgraded()
    };
    let mut dry = upgraded();
    dry.dry_run = true;
    dry.next = vec!["bigbrotr upgrade 1.5.0".into()];
    let backup = dry.backup.as_mut().unwrap();
    (backup.id, backup.bytes_written, backup.elapsed_s) = (None, None, None);
    let build = "0.4.0-next.20270518.dev-0123456789abcdef0123456789abcdef01234567";
    let mut candidate = upgraded();
    (candidate.from, candidate.to) = ("0.3.0".into(), Some(build.into()));
    (candidate.candidate, candidate.backup) = (true, None);
    candidate.source = Some(format!("/run/bigbrotr/{}", "a".repeat(80)));
    candidate.kept = Some("compose.yaml.0.3.0".into());
    for image in &mut candidate.images {
        image.pinned = false;
    }
    let screen = |name, typed: &str, doc: &UpgradeDoc| Reference::new(name, typed, doc, text);
    let line = |name, doc: &UpgradeDoc| {
        Reference::new(name, "bigbrotr upgrade", doc, render::upgrade::next)
    };
    vec![
        screen("upgrade/upgrade", "bigbrotr upgrade 1.5.0", &upgraded()),
        screen("upgrade/dry-run", "bigbrotr upgrade 1.5.0 --dry-run", &dry),
        screen(
            "upgrade/candidate",
            "bigbrotr upgrade --from ./next --confirm=0.4.0-next",
            &candidate,
        ),
        line("upgrade/next", &next(Some("1.6.0"), Some("1.5.0"))),
        line("upgrade/newest", &next(Some("1.4.0"), None)),
    ]
}

const OLD: &str = "# compose.yaml · BigBrotr 1.4.0 · attached to the release\n\
    x-bigbrotr: &bb\n  image: ghcr.io/bigbrotr/bigbrotr:1.4.0@sha256:01\n\
    services:\n  clickhouse:\n    image: clickhouse/clickhouse-server:26.8.59.11@sha256:02\n";
const NEW: &str = "# compose.yaml · BigBrotr 1.5.0 · attached to the release\n\
    x-bigbrotr: &bb\n  image: ghcr.io/bigbrotr/bigbrotr:1.5.0@sha256:03\n\
    services:\n  clickhouse:\n    image: \"clickhouse/clickhouse-server:26.8.62.4@sha256:04\" # record\n  \
    postgres:\n    image: postgres:18.1@sha256:05\n";

/// An install folder with `compose.yaml` alone.
struct Folder(PathBuf);

impl Folder {
    fn new(name: &str) -> Folder {
        let dir = std::env::var("CARGO_TARGET_TMPDIR").map_or_else(
            |_| PathBuf::from(concat!(env!("CARGO_MANIFEST_DIR"), "/../../target/tmp")),
            PathBuf::from,
        );
        let dir = dir.join(format!("upgrade-{name}-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join(COMPOSE), OLD).unwrap();
        Folder(dir)
    }

    fn here(&self) -> Here<'_> {
        Here {
            version: "1.4.0",
            folder: &self.0,
            in_service: false,
            owner: Owner::default(),
        }
    }

    /// Every file, by its name.
    fn files(&self) -> BTreeMap<String, String> {
        let entries = std::fs::read_dir(&self.0).unwrap();
        entries
            .map(|e| e.unwrap().path())
            .map(|p| {
                let name = p.file_name().unwrap().to_str().unwrap().to_owned();
                (name, std::fs::read_to_string(p).unwrap())
            })
            .collect()
    }
}

impl Drop for Folder {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

fn files(named: &[(&str, &str)]) -> BTreeMap<String, String> {
    let owned = named.iter().map(|(n, t)| ((*n).into(), (*t).into()));
    owned.collect()
}

fn sums(compose: &str) -> String {
    let sum = crate::deploy::env::sha256(compose.as_bytes());
    format!(
        "{}  bigbrotr-linux-amd64\n{sum}  compose.yaml\n",
        "0".repeat(64)
    )
}

/// A server that answers each path as given, else 404, and the paths that it was asked for. An answer that begins
/// with `/` is a redirect to that path.
async fn github(answers: &[(&str, String)]) -> (GitHub, Arc<Mutex<Vec<String>>>) {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let base = format!("http://{}", listener.local_addr().unwrap());
    let answers: BTreeMap<String, String> = answers
        .iter()
        .map(|(path, body)| ((*path).to_owned(), body.clone()))
        .collect();
    let asked = Arc::new(Mutex::new(Vec::new()));
    let seen = Arc::clone(&asked);
    tokio::spawn(async move {
        loop {
            let (mut socket, _) = listener.accept().await.unwrap();
            let mut head = Vec::new();
            while !head.ends_with(b"\r\n\r\n") {
                head.push(socket.read_u8().await.unwrap());
            }
            let head = String::from_utf8(head).unwrap();
            assert!(head.contains(bigbrotr_net::USER_AGENT), "{head}");
            let path = head.split(' ').nth(1).unwrap().to_owned();
            let answer = match answers.get(&path) {
                Some(to) if to.starts_with('/') => {
                    format!("HTTP/1.1 302 Found\r\nlocation: {to}\r\ncontent-length: 0\r\n")
                }
                Some(body) => format!("HTTP/1.1 200 OK\r\ncontent-length: {}\r\n", body.len()),
                None => "HTTP/1.1 404 Not Found\r\ncontent-length: 0\r\n".to_owned(),
            };
            let body = answers.get(&path).filter(|b| !b.starts_with('/'));
            seen.lock().unwrap().push(path);
            let text = format!(
                "{answer}connection: close\r\n\r\n{}",
                body.map_or("", String::as_str)
            );
            // A client that has read enough closes its end first.
            let _ = socket.write_all(text.as_bytes()).await;
        }
    });
    let github = GitHub::at(format!("{base}/list"), format!("{base}/download")).unwrap();
    (github, asked)
}

fn version(text: &str) -> Version {
    text.parse().unwrap()
}

/// The exit code, the title and the ways forward of a refusal.
fn refusal(failure: &Failure) -> (u8, &str, &[String]) {
    let p = &failure.problem;
    (crate::exit_code(failure.class), &p.title, &p.fix)
}

// Property: a release version has three decimal numbers in one form, and a build has a release and maybe a suffix of
// plain characters, which its first line names. Hostile: a suffix with a path or an escape, a number past u64. Source
// of truth: docs/spec/cli.md#upgrade, "A candidate build".
#[test]
fn versions() {
    assert_eq!(version("0.5.0").to_string(), "0.5.0");
    assert!(version("0.10.0") > version("0.9.9"));
    for bad in [
        "v0.5.0",
        "0.5",
        "0.05.0",
        "0.5.0-rc1",
        "0..0",
        "0.5.99999999999999999999",
        "",
    ] {
        assert!(bad.parse::<Version>().is_err(), "{bad}");
    }
    let build = build_of("# compose.yaml · BigBrotr 0.4.0-next · a candidate\n").unwrap();
    assert_eq!(
        (build.release, build.name.as_str()),
        (version("0.4.0"), "0.4.0-next")
    );
    for bad in ["0.4.0-", "0.4.0-../../x", "0.4.0-\u{1b}[2J", "next", ""] {
        let line = format!("# compose.yaml · BigBrotr {bad} · x\n");
        assert_eq!(build_of(&line), None, "{bad}");
    }
    assert_eq!(build_of("services: {}\n# BigBrotr 0.4.0\n"), None);
}

// Property: before 1.0.0 an installation takes any newer release up to 1.0.0 and its patches; from 1.0.0 a newer patch
// of its release and the next minor release with any patch; a refused jump names the release that comes first. Source
// of truth: docs/spec/deploy.md#which-release and the cases of docs/spec/cli.md#upgrade.
#[test]
fn which_release() {
    let take = |from: &str, to: &str| can_take(version(from), version(to));
    for (from, to) in [
        ("0.1.0", "0.1.1"),
        ("0.1.0", "0.3.0"),
        ("0.1.0", "1.0.0"),
        ("0.9.0", "1.0.7"),
        ("1.4.0", "1.4.1"),
        ("1.4.3", "1.5.0"),
        ("1.4.0", "1.5.9"),
    ] {
        assert_eq!(take(from, to), Ok(()), "{from} to {to}");
    }
    for (from, to) in [
        ("0.3.0", "0.3.0"),
        ("0.3.0", "0.2.0"),
        ("1.4.1", "1.4.0"),
        ("1.0.0", "0.9.0"),
    ] {
        assert_eq!(take(from, to), Err(NotTaken::NotNewer), "{from} to {to}");
    }
    for (from, to, first) in [
        ("0.3.0", "1.1.0", "1.0.0"),
        ("0.3.0", "2.0.0", "1.0.0"),
        ("1.4.0", "1.6.0", "1.5.0"),
        ("1.4.0", "2.0.0", "1.5.0"),
    ] {
        assert_eq!(
            take(from, to),
            Err(NotTaken::First(version(first))),
            "{from} to {to}"
        );
    }
}

// Property: only the one line of `compose.yaml` with the SHA-256 of its bytes passes. Hostile: a changed byte, no
// line, two lines, the line of another file, a file with a path. Source of truth: `sha256sum` of coreutils
// (`printf abc | sha256sum`).
#[test]
fn checksum_of_the_file() {
    const ABC: &str = "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad";
    let passes = |sums: &str, bytes: &[u8]| verify(sums, bytes).is_ok();
    assert!(passes(&format!("{ABC}  compose.yaml\n"), b"abc"));
    assert!(passes(&format!("{ABC} *compose.yaml"), b"abc"));
    assert!(!passes(&format!("{ABC}  compose.yaml\n"), b"abd"));
    let short = &ABC[..8];
    for bad in [
        String::new(),
        format!("{ABC}  other.yaml\n"),
        format!("{ABC}  old/compose.yaml\n"),
        format!("{short}  compose.yaml\n"),
        format!("{ABC}  compose.yaml\n{ABC}  compose.yaml\n"),
    ] {
        assert!(!passes(&bad, b"abc"), "{bad}");
    }
}

// Property: a jump is refused with exit 2, the release to take first and no request, and an older release likewise;
// no file changes. Source of truth: docs/spec/deploy.md#which-release, docs/spec/cli.md#upgrade.
#[tokio::test]
async fn refuses_skipped_release() {
    let folder = Folder::new("skipped");
    let (github, asked) = github(&[]).await;
    for (to, fix) in [
        ("1.6.0", "bigbrotr upgrade 1.5.0"),
        ("1.4.0", "bigbrotr upgrade"),
        ("1.3.9", "bigbrotr upgrade"),
    ] {
        let to = To::Release(version(to));
        let failure = plan(&folder.here(), &to, &github).await.unwrap_err();
        let (exit, _, fixes) = refusal(&failure);
        assert_eq!((exit, fixes), (2, &[fix.to_owned()][..]));
    }
    assert_eq!(*asked.lock().unwrap(), Vec::<String>::new());
    assert_eq!(folder.files(), files(&[(COMPOSE, OLD)]));
}

// Property: with no argument the release named is the newest that the installation can take, with its day, and the
// newest of all; a draft, a pre-release and a tag that is no version count for nothing. Source of truth: the line of
// docs/spec/cli.md#upgrade and the list written here in the form of the GitHub REST API ("List releases").
#[tokio::test]
async fn no_argument_names_the_next() {
    let list = r#"[
        {"tag_name": "v1.6.0", "draft": false, "prerelease": false, "published_at": "2027-05-30T10:00:00Z"},
        {"tag_name": "v1.5.1", "draft": true, "prerelease": false, "published_at": null},
        {"tag_name": "v1.5.2", "draft": false, "prerelease": true, "published_at": "2027-05-01T10:00:00Z"},
        {"tag_name": "nightly\u001b[2J", "draft": false, "prerelease": false, "published_at": "x"},
        {"tag_name": "v1.5.0", "draft": false, "prerelease": false, "published_at": "2027-04-28T09:00:00Z"},
        {"tag_name": "v1.4.0", "draft": false, "prerelease": false, "published_at": "2027-04-01T09:00:00Z"}
    ]"#;
    let folder = Folder::new("next");
    let text = async |version: &str, list: &str| {
        let (github, _) = github(&[("/list", list.to_owned())]).await;
        let here = Here {
            version,
            folder: &folder.0,
            in_service: false,
            owner: Owner::default(),
        };
        let doc = next(&here, &github).await.unwrap();
        render::upgrade::next(&doc, &TTY)
    };
    assert_eq!(
        text("1.4.0", list).await,
        "this installation runs 1.4.0 · the next release is 1.5.0 (2027-04-28)\n          newest 1.6.0\n\
         to upgrade: bigbrotr upgrade 1.5.0\n"
    );
    assert_eq!(
        text("1.6.0", list).await,
        "this installation runs 1.6.0 · no release to upgrade to · newest 1.6.0\n"
    );
    assert_eq!(
        text("0.1.0", "[]").await,
        "this installation runs 0.1.0 · no release to upgrade to\n"
    );
    // Before 1.0.0 nobody passes through each corrective release.
    let early = r#"[{"tag_name": "v0.1.1"}, {"tag_name": "v0.2.0"}]"#;
    assert!(
        text("0.1.0", early)
            .await
            .contains("the next release is 0.2.0")
    );
    assert_eq!(folder.files(), files(&[(COMPOSE, OLD)]));

    // no list, and an answer that is none: exit 1
    for answers in [&[][..], &[("/list", "<html>".to_owned())][..]] {
        let (github, _) = github(answers).await;
        let failure = next(&folder.here(), &github).await.unwrap_err();
        assert_eq!(refusal(&failure).0, 1);
    }
}

// Property: the two files of a release come through the redirect of GitHub, are checked, and take the place of the old
// file, which `compose.yaml.1.4.0` keeps byte for byte; the document names the images with their old versions. Source of
// truth: the files written here and the document written by hand.
#[tokio::test]
async fn release_takes_the_place() {
    let folder = Folder::new("place");
    let (github, asked) = github(&[
        ("/download/v1.5.0/SHA256SUMS", sums(NEW)),
        ("/download/v1.5.0/compose.yaml", "/asset/7".into()),
        ("/asset/7", NEW.into()),
    ])
    .await;
    let to = To::Release(version("1.5.0"));
    let mut planned = plan(&folder.here(), &to, &github).await.unwrap();
    assert_eq!(
        *asked.lock().unwrap(),
        [
            "/download/v1.5.0/SHA256SUMS",
            "/download/v1.5.0/compose.yaml",
            "/asset/7"
        ]
    );
    assert_eq!(
        folder.files(),
        files(&[(COMPOSE, OLD)]),
        "a plan writes nothing"
    );

    place(&folder.here(), &planned.old, &planned.new, "again").unwrap();
    assert_eq!(
        folder.files(),
        files(&[(COMPOSE, NEW), ("compose.yaml.1.4.0", OLD)])
    );

    // Race: the other of two upgrades that both passed their checks finds the file of the first.
    let late = place(&folder.here(), &planned.old, &planned.new, "again").unwrap_err();
    assert_eq!(
        refusal(&late),
        (
            2,
            "compose.yaml changed while upgrade ran",
            &["again".to_owned()][..]
        )
    );
    assert_eq!(
        folder.files(),
        files(&[(COMPOSE, NEW), ("compose.yaml.1.4.0", OLD)])
    );

    planned.doc.backup = Some(PreBackup {
        tag: "pre-1.5.0".into(),
        target: "s3://bucket/attic".into(),
        id: Some("2027-05-18T0911Z".into()),
        bytes_written: Some(700_000_000),
        elapsed_s: Some(31),
    });
    assert_eq!(planned.doc, upgraded());

    // In a pipe each line is one tab-separated record, with a word for each mark.
    planned.doc.images[0].pinned = false;
    let shown = |style: &Style| text(&planned.doc, style);
    assert_eq!(
        shown(&PIPE),
        "release\t1.4.0 -> 1.5.0\tthe next release ok\n\
         fetch\tcompose.yaml, SHA256SUMS\tchecksum ok\tfrom github.com/BigBrotr/bigbrotr/releases/tag/v1.5.0\n\
         images\tbigbrotr 1.5.0\tclickhouse 26.8.62.4 (was 26.8.59.11)\tpostgres 18.1\n\
         images\twarning: no digest: bigbrotr\n\
         backup\tpre-1.5.0 -> s3\t2027-05-18T0911Z\t700 MB written\t31 s ok\n\
         compose\tkept compose.yaml.1.4.0\twrote compose.yaml (1.5.0)\n\
         next\tbigbrotr config env\t(now runs 1.5.0: deploy/, the .env block, missing secrets, the key check)\n\
         next\tbigbrotr migrate --dry-run\t(optional: what the migrations do)\n\
         next\tdocker compose up -d\n\
         next\tbigbrotr doctor\n\
         roll back:\tcompose.yaml.1.4.0 and the backup pre-1.5.0\n\
         docs\thttps://bigbrotr.com/docs/1.5/restore#rollback\n"
    );
    // On a terminal the mark of an image with no digest is the first of its own line.
    let terminal = shown(&TTY);
    assert!(
        terminal.contains(" · postgres 18.1\n          ! no digest: bigbrotr\nbackup "),
        "{terminal}"
    );
    let quiet = Style { quiet: true, ..TTY };
    assert_eq!(
        render::upgrade::done(&planned.doc, &quiet),
        "compose   kept compose.yaml.1.4.0 · wrote compose.yaml (1.5.0)\n"
    );
}

// Property: a folder of `--from` that the `cli` service does not see gets the line that says why, under the path; a
// folder that is there without its files does not, and neither does a run outside the service, which sees every folder.
// Source of truth: docs/spec/cli.md#rules.
#[tokio::test]
async fn candidate_out_of_sight() {
    let folder = Folder::new("sight");
    let (github, _) = github(&[]).await;
    let line = "\nthis command runs in a container that sees only the install folder: copy the folder into it";
    let empty = folder.0.join("next");
    std::fs::create_dir(&empty).unwrap();
    for (in_service, from, says) in [
        (true, Path::new("/not/mounted"), true),
        (true, &empty, false),
        (false, Path::new("/not/mounted"), false),
    ] {
        let here = Here {
            in_service,
            ..folder.here()
        };
        let failure = plan(&here, &To::Folder(from), &github).await.unwrap_err();
        assert_eq!(failure.class, Class::Usage);
        let problem = &failure.problem;
        assert!(
            problem.title.contains("SHA256SUMS cannot be read"),
            "{problem:?}"
        );
        assert_eq!(problem.detail.ends_with(line), says, "{problem:?}");
    }
    std::fs::remove_dir(&empty).unwrap();
}

// Property: an install folder that takes no new file refuses the plan with exit 2 and the type `config`, before any
// request, so before the backup too; when it shuts later, the exchange is refused the same way, the old file stays, and
// the text names the backup that was made. Any other fault of the write is exit 1. Source of truth:
// docs/spec/api.md#errors (`config`, `internal`) and docs/spec/cli.md#upgrade.
#[tokio::test]
async fn folder_that_cannot_be_written() {
    let folder = Folder::new("shut");
    let (github, asked) = github(&[
        ("/download/v1.5.0/SHA256SUMS", sums(NEW)),
        ("/download/v1.5.0/compose.yaml", NEW.into()),
    ])
    .await;
    let mode = |mode| {
        let mode = std::os::unix::fs::PermissionsExt::from_mode(mode);
        std::fs::set_permissions(&folder.0, mode).unwrap();
    };
    let to = To::Release(version("1.5.0"));
    let says = |failure: &Failure| {
        assert_eq!(failure.class, Class::Usage, "{failure:?}");
        assert_eq!(failure.problem.kind, "/docs/problems#config");
        assert_eq!(
            failure.problem.title,
            "the install folder cannot be written"
        );
    };
    mode(0o500);
    let early = plan(&folder.here(), &to, &github).await;
    let asked = asked.lock().unwrap().clone();
    mode(0o700);
    says(&early.unwrap_err());
    assert!(asked.is_empty(), "{asked:?}");

    let planned = plan(&folder.here(), &to, &github).await.unwrap();
    mode(0o500);
    let late = place(&folder.here(), &planned.old, &planned.new, "again");
    mode(0o700);
    let late = late.unwrap_err();
    says(&late);
    assert_eq!(folder.files(), files(&[(COMPOSE, OLD)]));
    let mut taken = PreBackup {
        tag: "pre-1.5.0".into(),
        target: "s3://bucket/attic".into(),
        id: Some("2027-05-18T0911Z".into()),
        bytes_written: None,
        elapsed_s: None,
    };
    let named = after_backup(late, Some(&taken)).problem.detail;
    assert!(
        named.ends_with(
            "; the backup 2027-05-18T0911Z (pre-1.5.0) is complete and stays at s3://bucket/attic"
        ),
        "{named}"
    );
    taken.id = None;
    let refusal = || refused("t".into(), "d", Vec::new());
    for none in [None, Some(&taken)] {
        let detail = after_backup(refusal(), none).problem.detail;
        assert_eq!(detail, refusal().problem.detail);
    }

    // a folder in the place of the new file: no permission is missing
    std::fs::create_dir(folder.0.join(".compose.yaml.1.4.0.new")).unwrap();
    let fault = place(&folder.here(), &planned.old, &planned.new, "again").unwrap_err();
    std::fs::remove_dir(folder.0.join(".compose.yaml.1.4.0.new")).unwrap();
    assert_eq!(fault.class, Class::Runtime, "{fault:?}");
    assert_eq!(fault.problem.kind, "/docs/problems#internal");
    assert_eq!(folder.files(), files(&[(COMPOSE, OLD)]));
}

// Property: a file kept by an earlier upgrade is never written over, before any request and under the lock; the same
// bytes are no hindrance. Source of truth: docs/spec/deploy.md#upgrade, step 1: the rollback needs that file.
#[tokio::test]
async fn keeps_an_earlier_way_back() {
    let folder = Folder::new("kept");
    let kept = folder.0.join("compose.yaml.1.4.0");
    std::fs::write(&kept, "the file of an earlier upgrade").unwrap();
    let before = folder.files();
    let (github, asked) = github(&[]).await;
    let to = To::Release(version("1.5.0"));
    let failure = plan(&folder.here(), &to, &github).await.unwrap_err();
    assert_eq!(refusal(&failure).0, 2);
    assert!(asked.lock().unwrap().is_empty());
    let failure = place(&folder.here(), OLD.as_bytes(), NEW.as_bytes(), "again").unwrap_err();
    assert_eq!(refusal(&failure).0, 2);
    assert_eq!(folder.files(), before);

    std::fs::write(&kept, OLD).unwrap();
    place(&folder.here(), OLD.as_bytes(), NEW.as_bytes(), "again").unwrap();
    assert_eq!(
        folder.files(),
        files(&[(COMPOSE, NEW), ("compose.yaml.1.4.0", OLD)])
    );
}

// Property: a release that is not there exits 4, a server that sends back in a circle or too much exits 1, and a file
// of another version exits 2, each with nothing written. Source of truth: docs/spec/cli.md#exit-codes.
#[tokio::test]
async fn hostile_answers_change_nothing() {
    let folder = Folder::new("hostile");
    let sums_at = "/download/v1.5.0/SHA256SUMS";
    let compose_at = "/download/v1.5.0/compose.yaml";
    let other = NEW.replace("BigBrotr 1.5.0", "BigBrotr 1.5.1");
    for (answers, exit) in [
        (vec![], 4),
        (vec![(sums_at, sums(NEW))], 4),
        (vec![(sums_at, sums_at.to_owned())], 1),
        (vec![(sums_at, "0".repeat((1 << 20) + 1))], 1),
        (
            vec![
                (sums_at, sums(NEW)),
                (compose_at, NEW.replace("26.8.62.4", "26.8.62.5")),
            ],
            3,
        ),
        (
            vec![(sums_at, sums(&other)), (compose_at, other.clone())],
            2,
        ),
    ] {
        let (github, _) = github(&answers).await;
        let to = To::Release(version("1.5.0"));
        let failure = plan(&folder.here(), &to, &github).await.unwrap_err();
        assert_eq!(refusal(&failure).0, exit, "{:?}", failure.problem);
        assert_eq!(folder.files(), files(&[(COMPOSE, OLD)]));
    }
}

// Property: a redirect keeps HTTPS and names a host. Source of truth: docs/spec/security.md#outbound.
#[test]
fn redirects_stay_on_https() {
    let at: hyper::Uri = "https://github.com/a/b".parse().unwrap();
    let to = |location: &str| github::redirected(&at, location).map(|u| u.to_string());
    assert_eq!(
        to("https://files.example/x?y=1").as_deref(),
        Ok("https://files.example/x?y=1")
    );
    assert_eq!(to("/c").as_deref(), Ok("https://github.com/c"));
    for bad in [
        "http://github.com/a/b",
        "",
        "file:///etc/passwd",
        "//files.example/x",
        "c",
    ] {
        assert!(to(bad).is_err(), "{bad}");
    }
}
