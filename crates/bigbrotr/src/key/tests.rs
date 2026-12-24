use std::os::unix::fs::{MetadataExt, PermissionsExt};
use std::path::PathBuf;
use std::time::SystemTime;

use super::*;
use crate::render::screens::{PIPE, Reference};

/// The NIP-19 test vector of a secret key, in both forms of a key file (NIP-19, "Examples").
const NSEC: &str = "nsec1vl029mgpspedva04g90vltkh6fvh240zqtv9k0t9af8935ke9laqsnlfe5";
const HEX: &str = "67dea2ed018072d675f5415ecfaed7d2597555e202d85b3d65ea4e58d2d92ffa";
/// The view of the seed list of the first vector of docs/spec/nip85.md#service-key.
const VIEW: &str = "service key of the current view (algorithm 1, seeds 1093…6d96)";
/// The order n of the secp256k1 group (SEC 2, 2.4.1): no secret key.
const ORDER: &str = "FFFFFFFFFFFFFFFFFFFFFFFFFFFFFFFEBAAEDCE6AF48A03BBFD25E8CD0364141";

// Property: a key typed in the place of the file is in no text of the refusal, in each form and with a wrong character;
// the way forward for a wrong mode is one command, also for a path with a space. Source of truth:
// docs/spec/security.md#secrets, and the words of a POSIX shell.
#[test]
fn a_refusal_prints_no_key_and_a_path_as_one_word() {
    let wrong = format!("{}b", &NSEC[..NSEC.len() - 1]);
    for typed in [NSEC, HEX, &NSEC.to_uppercase(), &wrong] {
        let p = unusable(Path::new(typed), Refused::Missing).problem;
        let text = [&[p.title, p.detail][..], &p.fix].concat().join("\n");
        assert!(!text.contains(&typed[5..]), "{text}");
        assert!(text.contains("a file, or - for standard input"), "{text}");
    }
    let p = unusable(Path::new("/a folder/old key"), Refused::Mode(0o644)).problem;
    assert_eq!(p.fix, ["chmod 600 '/a folder/old key'"]);
}

/// A new empty folder of this test process.
fn folder(name: &str) -> PathBuf {
    let dir = std::env::temp_dir().join(format!(
        "bigbrotr-key-{}-{name}-{}",
        std::process::id(),
        SystemTime::now()
            .duration_since(SystemTime::UNIX_EPOCH)
            .unwrap()
            .as_nanos()
    ));
    std::fs::create_dir_all(&dir).unwrap();
    dir
}

/// `text` as the file `name` of `dir`, with `mode`.
fn file(dir: &Path, name: &str, text: &[u8], mode: u32) -> PathBuf {
    let path = dir.join(name);
    std::fs::write(&path, text).unwrap();
    std::fs::set_permissions(&path, Permissions::from_mode(mode)).unwrap();
    path
}

// Property: the key file format takes `nsec1…` and 64 hex characters in one case, each with at most one final
// newline, and both forms of one key give the same key; it refuses an npub, 63 and 65 hex characters, a space inside,
// two lines, a second newline, a carriage return, mixed case, a number that is no key, an empty file and bytes that
// are not UTF-8, each with its own reason. Source of truth: docs/spec/security.md#secrets ("Key file format"), the
// NIP-19 test vector of a secret key, and the order of secp256k1 of SEC 2.
#[test]
fn key_file_format() {
    let of = |text: &str| parse_key(text.as_bytes()).map(|(k, f)| (k.public_key(), f));
    let want = of(NSEC).unwrap().0;
    for (text, form) in [
        (NSEC.to_owned(), Form::Nsec),
        (format!("{NSEC}\n"), Form::Nsec),
        (NSEC.to_uppercase(), Form::Nsec),
        (HEX.to_owned(), Form::Hex),
        (format!("{HEX}\n"), Form::Hex),
        (HEX.to_uppercase(), Form::Hex),
    ] {
        assert_eq!(of(&text), Ok((want, form)), "{text:?}");
    }
    let npub = nip19::encode(&Input::Author(want));
    let mixed = format!("{}{}", &HEX[..32], HEX[32..].to_uppercase());
    for (text, why) in [
        (npub.as_str(), BadKey::Npub),
        (&HEX[..63], BadKey::HexLength(63)),
        (&format!("{HEX}0"), BadKey::HexLength(65)),
        (&format!("{} {}", &HEX[..32], &HEX[32..]), BadKey::Space),
        (&format!(" {HEX}"), BadKey::Space),
        (&format!("{HEX}\r\n"), BadKey::Space),
        (&format!("{HEX}\n{HEX}\n"), BadKey::Lines),
        (&format!("{HEX}\n\n"), BadKey::Lines),
        (&mixed, BadKey::MixedCase),
        (
            &format!("nsec1{}", NSEC[5..].to_uppercase()),
            BadKey::Nsec(nip19::Bad::MixedCase),
        ),
        (&"0".repeat(64), BadKey::Range),
        (ORDER, BadKey::Range),
        ("", BadKey::Empty),
        ("\n", BadKey::Empty),
        ("password", BadKey::Neither),
    ] {
        assert_eq!(of(text), Err(why), "{text:?}");
    }
    assert_eq!(parse_key(b"\xff\xfe"), Err(BadKey::NotText));
    // The reason never holds the input.
    for why in [BadKey::Npub, BadKey::HexLength(63), BadKey::Neither] {
        assert!(!why.to_string().contains(&HEX[..8]), "{why}");
    }
}

// Property: `install` writes the new bytes with mode 0600 and keeps the file there as `<name>.old-<day>` with mode
// 0600 and its bytes; a second install of the same day refuses, keeps both files as they were, and leaves no new file
// in the folder (hostile: a repeated command never loses a key); a folder that the uid may not write changes nothing
// (restricted). Source of truth: docs/spec/security.md#secrets ("keeps the old file as <name>.old-<UTC date> (mode
// 0600)"); the bytes written here.
#[test]
fn install_keeps_the_old_file() {
    let dir = folder("install");
    let day = Date::parse_day("2027-05-18").unwrap();
    let path = file(&dir, "identity_key", b"old\n", 0o400);
    let old = install(&path, b"new\n", day, Owner::default())
        .unwrap()
        .unwrap();
    assert_eq!(old, dir.join("identity_key.old-2027-05-18"));
    assert_eq!(std::fs::read(&path).unwrap(), b"new\n");
    assert_eq!(std::fs::read(&old).unwrap(), b"old\n");
    for p in [&path, &old] {
        assert_eq!(
            std::fs::metadata(p).unwrap().mode() & 0o777,
            0o600,
            "{}",
            p.display()
        );
    }
    let again = install(&path, b"third\n", day, Owner::default());
    assert!(
        matches!(&again, Err(NotWritten::OldExists(p)) if *p == old),
        "{again:?}"
    );
    assert_eq!(std::fs::read(&path).unwrap(), b"new\n");
    assert_eq!(std::fs::read(&old).unwrap(), b"old\n");
    let mut names: Vec<String> = std::fs::read_dir(&dir)
        .unwrap()
        .map(|e| e.unwrap().file_name().into_string().unwrap())
        .collect();
    names.sort();
    assert_eq!(names, ["identity_key", "identity_key.old-2027-05-18"]);

    // A first key: no old file.
    let first = dir.join("first_key");
    assert_eq!(
        install(&first, b"k\n", day, Owner::default()).unwrap(),
        None
    );
    assert_eq!(std::fs::read(&first).unwrap(), b"k\n");

    // An owner that the system refuses: the key stays, with no new file and no old copy.
    let given = install(&first, b"other\n", day, Owner::root());
    assert!(matches!(given, Err(NotWritten::Io(_, _))), "{given:?}");
    assert_eq!(std::fs::read(&first).unwrap(), b"k\n");
    assert_eq!(std::fs::read_dir(&dir).unwrap().count(), 3);

    let shut = folder("shut");
    std::fs::set_permissions(&shut, Permissions::from_mode(0o500)).unwrap();
    let refused = install(&shut.join("identity_key"), b"k\n", day, Owner::default());
    assert!(matches!(refused, Err(NotWritten::Io(_, _))), "{refused:?}");
    assert_eq!(std::fs::read_dir(&shut).unwrap().count(), 0);
    std::fs::set_permissions(&shut, Permissions::from_mode(0o700)).unwrap();
    std::fs::remove_dir_all(&shut).unwrap();
    std::fs::remove_dir_all(&dir).unwrap();
}

// Property: the new file of a run killed before its rename blocks no later run and is never deleted: with files of
// the names that the pid gave (in the `cli` container each run is pid 1) in the folder, the next run writes its key
// and keeps the old one, and the files stay as they were, as the new file of a run going on now must (hostile: a
// kill mid-write; race: two runs at once); the second run of the day still refuses and leaves no file. Source of
// truth: docs/spec/security.md#secrets ("keeps the old file as <name>.old-<UTC date>"), docs/spec/cli.md#key ("a
// second `key new` or `key import` on the same UTC day exits 2"), the files planted here.
#[test]
fn killed_runs_do_not_block() {
    let dir = folder("killed");
    let day = Date::parse_day("2027-05-18").unwrap();
    let path = file(&dir, "identity_key", b"old\n", 0o600);
    let stale = [
        format!(".identity_key.new-{}", std::process::id()),
        ".identity_key.new-1".to_owned(),
    ];
    for name in &stale {
        file(&dir, name, b"stale\n", 0o600);
    }
    let old = dir.join("identity_key.old-2027-05-18");
    assert_eq!(
        install(&path, b"new\n", day, Owner::default()).unwrap(),
        Some(old.clone())
    );
    assert_eq!(std::fs::read(&path).unwrap(), b"new\n");
    assert_eq!(std::fs::read(&old).unwrap(), b"old\n");
    let names = || {
        let mut n: Vec<String> = std::fs::read_dir(&dir)
            .unwrap()
            .map(|e| e.unwrap().file_name().into_string().unwrap())
            .collect();
        n.sort();
        n
    };
    let mut want: Vec<String> = stale.to_vec();
    want.extend(["identity_key".into(), "identity_key.old-2027-05-18".into()]);
    want.sort();
    assert_eq!(names(), want);
    for name in &stale {
        assert_eq!(std::fs::read(dir.join(name)).unwrap(), b"stale\n", "{name}");
    }
    let again = install(&path, b"third\n", day, Owner::default());
    assert!(matches!(again, Err(NotWritten::OldExists(_))), "{again:?}");
    assert_eq!(std::fs::read(&path).unwrap(), b"new\n");
    assert_eq!(names(), want);
    std::fs::remove_dir_all(&dir).unwrap();
}

// Property: a key file that is a symbolic link is not replaced: `install` refuses, and the link, the file it names
// (its bytes and mode 0400) and the folder stay as they were (hostile: a link to a file outside the folder, whose
// mode a copy through the link would change). Source of truth: docs/spec/cli.md#key ("a key file that is a symbolic
// link is not replaced"), the files made here.
#[test]
fn a_linked_key_file_is_not_replaced() {
    let dir = folder("link");
    let outside = folder("outside");
    let target = file(&outside, "key", b"old\n", 0o400);
    let path = dir.join("identity_key");
    std::os::unix::fs::symlink(&target, &path).unwrap();
    let refused = install(
        &path,
        b"new\n",
        Date::parse_day("2027-05-18").unwrap(),
        Owner::default(),
    );
    assert!(matches!(refused, Err(NotWritten::Link)), "{refused:?}");
    assert_eq!(std::fs::read(&target).unwrap(), b"old\n");
    assert_eq!(std::fs::metadata(&target).unwrap().mode() & 0o777, 0o400);
    assert!(
        std::fs::symlink_metadata(&path)
            .unwrap()
            .file_type()
            .is_symlink()
    );
    assert_eq!(std::fs::read_dir(&dir).unwrap().count(), 1);
    std::fs::remove_dir_all(&dir).unwrap();
    std::fs::remove_dir_all(&outside).unwrap();
}

// Property: a new key is a valid key of its own each time: two draws differ, and the nsec form of each reads back to
// it through the key file format. Source of truth: docs/spec/census.md#keys ("`init` and `key new` write the `nsec`
// form").
#[test]
fn random_keys_read_back() {
    let (a, b) = (random_key().unwrap(), random_key().unwrap());
    assert_ne!(a.public_key(), b.public_key());
    for key in [a, b] {
        let text = format!("{}\n", nsec::encode(&key));
        assert_eq!(
            parse_key(text.as_bytes()).map(|(k, f)| (k.public_key(), f)),
            Ok((key.public_key(), Form::Nsec))
        );
    }
}

/// The line of the key `name` of `key show`: `file` in the folder of the secrets, or no file.
fn line(name: &str, file: Option<&str>, used: &[(&str, &str)]) -> KeyLine {
    let there = |text: &str| file.map(|_| text.to_owned());
    let of = |part: fn(&(&str, &str)) -> String| used.iter().map(part).collect();
    KeyLine {
        name: name.into(),
        npub: file.map(|_| npub(&parse_key(NSEC.as_bytes()).unwrap().0)),
        view: None,
        file: file.map(|file| format!("secrets/{file}")),
        mode: there("0600"),
        written_ms: file.map(|_| 1_810_631_460_000),
        used_by: of(|(role, _)| (*role).to_owned()),
        used_for: of(|(_, purpose)| (*purpose).to_owned()),
    }
}

/// The document of `key show` on a new installation.
fn shown_key() -> ShowDoc {
    ShowDoc {
        format: ShowFormat::V1,
        ok: true,
        keys: vec![
            line("identity", Some("identity_key"), &[EXPORT]),
            line("probe", None, &[]),
            line("nip85", None, &[]),
        ],
        notes: vec![OFF_HOST.into()],
    }
}

/// The same with every key made and used, a `key_file` that is not there, and `folder` in place of `secrets`.
fn shown_keys(folder: &str) -> ShowDoc {
    let mut nip85 = line("nip85", Some("nip85_key"), &[("maintain", "NIP-85")]);
    nip85.view = Some(VIEW.into());
    let mut doc = ShowDoc {
        keys: vec![
            line(
                "identity",
                Some("identity_key"),
                &[EXPORT, ("collect", "AUTH"), ("census", "NIP-66")],
            ),
            line("key_file", None, &[]),
            line("probe", Some("probe_key"), &[("census", "write probe")]),
            nip85,
        ],
        ..shown_key()
    };
    for key in &mut doc.keys {
        key.file = key.file.take().map(|f| f.replace("secrets", folder));
    }
    doc
}

fn written<F>(format: F, source_mode: Option<&str>, notes: &[&str]) -> WrittenDoc<F> {
    WrittenDoc {
        format,
        ok: true,
        name: "identity".into(),
        npub: Some(npub(&parse_key(NSEC.as_bytes()).unwrap().0)),
        view: None,
        file: "secrets/identity_key".into(),
        mode: "0600".into(),
        form: "nsec".into(),
        source_mode: source_mode.map(str::to_owned),
        old_file: Some("secrets/identity_key.old-2027-05-18".into()),
        generated: vec![".env".into()],
        notes: notes.iter().map(|n| (*n).to_owned()).collect(),
    }
}

pub(crate) fn references() -> Vec<Reference> {
    let show = "bigbrotr key show";
    let folder = format!("/{}", "f".repeat(120));
    let new = |doc: &WrittenDoc<NewFormat>, style: &Style| written_text(doc, "new", style);
    let imported =
        |doc: &WrittenDoc<ImportFormat>, style: &Style| written_text(doc, "imported", style);
    let mut largest = written(NewFormat::V1, None, &[ALLOW_LISTED, OFF_HOST, RESTART]);
    largest.file = format!("{folder}/identity_key");
    largest.old_file = Some(format!("{}.old-2027-05-18", largest.file));
    largest.generated = vec![
        "deploy/compose.yaml".into(),
        "deploy/clickhouse/users.d/bigbrotr.xml".into(),
        ".env".into(),
    ];
    let first = |name: &str, notes: &[&str]| WrittenDoc {
        name: name.into(),
        file: format!("secrets/{name}_key"),
        old_file: None,
        generated: Vec::new(),
        ..written(NewFormat::V1, None, notes)
    };
    let nip85 = WrittenDoc {
        view: Some(VIEW.into()),
        ..first("nip85", &[OFF_HOST, NIP85_ON])
    };
    let identity = "bigbrotr key new identity --confirm=identity";
    vec![
        Reference::new("key/show", show, &shown_key(), show_text),
        Reference::new("key/show-used", show, &shown_keys("secrets"), show_text),
        Reference::new("key/show-largest", show, &shown_keys(&folder), show_text),
        Reference::new(
            "key/new",
            identity,
            &written(NewFormat::V1, None, &[ALLOW_LISTED, OFF_HOST, RESTART]),
            new,
        ),
        Reference::new("key/new-largest", identity, &largest, new),
        Reference::new(
            "key/new-probe",
            "bigbrotr key new probe",
            &first("probe", &[OFF_HOST, PROBE_ON]),
            new,
        ),
        Reference::new("key/new-nip85", "bigbrotr key new nip85", &nip85, new),
        Reference::new(
            "key/import",
            "bigbrotr key import identity ./registered.nsec",
            &written(ImportFormat::V1, Some("0600"), &[RESTART]),
            imported,
        ),
        Reference::new(
            "key/import-stdin",
            "bigbrotr key import identity -",
            &written(ImportFormat::V1, None, &[RESTART]),
            imported,
        ),
    ]
}

// Property: in a pipe `key show` is one tab-separated row for each key, with its npub or `none` first after its name, and
// so is a key that is written, with the old file last; neither has a note. Source of truth: docs/spec/cli.md#output
// ("Pipe or file") and #key.
#[test]
fn rows_in_a_pipe() {
    let npub = npub(&parse_key(NSEC.as_bytes()).unwrap().0);
    let off = "used by export (signs each folder); used by no role: [collect] auth and [census.publish] enabled are off";
    assert_eq!(
        show_text(&shown_key(), &PIPE),
        format!(
            "identity\t{npub}\tsecrets/identity_key\t0600\t{off}\n\
             probe\tnone\tmade by: bigbrotr key new probe, when [census] write_probe = true\n\
             nip85\tnone\tmade by: bigbrotr key new nip85\n"
        )
    );
    let used = show_text(&shown_keys("secrets"), &PIPE);
    let of_nip85 =
        format!("nip85\t{npub}\tsecrets/nip85_key\t0600\t{VIEW}\tused by maintain (NIP-85)\n");
    assert!(used.ends_with(&of_nip85), "{used}");
    assert_eq!(
        written_text(&written(NewFormat::V1, None, &[RESTART]), "new", &PIPE),
        format!(
            "identity\t{npub}\tsecrets/identity_key\t0600\tsecrets/identity_key.old-2027-05-18\n"
        )
    );
}

// Property: the question of `key new identity` on a terminal names the key it replaces by its npub, never its bytes,
// and the old file it keeps; with no key file it asks to make one; a key file that breaks a rule is named with the
// rule; no line is wider than 80 columns. Source of truth: docs/spec/cli.md#key and #first-screen.
#[test]
fn question_names_the_old_key() {
    let dir = folder("question");
    let day = Date::parse_day("2027-05-18").unwrap();
    let path = dir.join("identity_key");
    let file = path.display();
    assert_eq!(
        question(&IDENTITY, &path, day, Owner::default(), None),
        format!("Make the identity key of this installation?\n  {file}\n")
    );
    std::fs::write(&path, format!("{HEX}\n")).unwrap();
    std::fs::set_permissions(&path, Permissions::from_mode(0o644)).unwrap();
    let asked = question(&IDENTITY, &path, day, Owner::default(), None).replace("\n  ", " ");
    let rule = "mode 0644: a secret file has mode 0400 or 0600, readable by its owner only";
    assert!(
        asked.contains(&format!("installation? {file}: {rule}\n")),
        "{asked}"
    );
    std::fs::set_permissions(&path, Permissions::from_mode(0o600)).unwrap();
    let npub = npub(&parse_key(HEX.as_bytes()).unwrap().0);
    let probe = question(&PROBE, &path, day, Owner::default(), None);
    assert!(
        probe.starts_with(&format!(
            "Replace the probe key of this installation?\n  {npub}\n"
        )),
        "{probe}"
    );
    let nip85 = question(
        &NIP85,
        &path,
        day,
        Owner::default(),
        Some(&Needs::default()),
    );
    assert!(
        nip85.starts_with(
            "Replace the NIP-85 secret of this installation?\n  no service key: [rank] seeds is empty\n"
        ),
        "{nip85}"
    );
    assert!(!nip85.contains(&npub), "the secret has no name: {nip85}");
    let asked = question(&IDENTITY, &path, day, Owner::default(), None);
    // The path is of this test, and never cut.
    let of_its_own = |l: &&str| !l.contains(&file.to_string());
    assert!(
        asked
            .lines()
            .filter(of_its_own)
            .all(|l| l.chars().count() <= 80),
        "{asked}"
    );
    assert_eq!(
        asked,
        format!(
            "Replace the identity key of this installation?\n  {npub}\n\
             Relays that allow-listed it (paid or member relays) must be told the new npub.\n\
             NIP-66 events then come from a new author. The old file stays as\n  {file}.old-2027-05-18\n"
        )
    );
    assert!(!asked.contains(HEX) && !asked.contains(NSEC));
    std::fs::remove_dir_all(&dir).unwrap();
}
