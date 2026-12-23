use std::os::unix::fs::{MetadataExt, PermissionsExt};
use std::path::PathBuf;
use std::time::SystemTime;

use super::*;

/// The NIP-19 test vector of a secret key, in both forms of a key file (NIP-19, "Examples").
const NSEC: &str = "nsec1vl029mgpspedva04g90vltkh6fvh240zqtv9k0t9af8935ke9laqsnlfe5";
const HEX: &str = "67dea2ed018072d675f5415ecfaed7d2597555e202d85b3d65ea4e58d2d92ffa";
/// The view of docs/spec/cli.md#key: the seed list of the first vector of docs/spec/nip85.md#service-key.
const VIEW: &str = "service key of the current view (algorithm 1, seeds 1093…6d96)";
/// The order n of the secp256k1 group (SEC 2, 2.4.1): no secret key.
const ORDER: &str = "FFFFFFFFFFFFFFFFFFFFFFFFFFFFFFFEBAAEDCE6AF48A03BBFD25E8CD0364141";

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

/// The output that follows the line `command` in docs/spec/cli.md#key: up to the next command line or the end of
/// the code block.
fn example(command: &str) -> String {
    let spec = std::fs::read_to_string(concat!(
        env!("CARGO_MANIFEST_DIR"),
        "/../../docs/spec/cli.md"
    ))
    .unwrap();
    let section = &spec[spec.find("<a id=\"key\"></a>").unwrap()..];
    let start = section.find(&format!("{command}\n")).unwrap() + command.len() + 1;
    section[start..]
        .lines()
        .take_while(|l| !l.starts_with("```") && !l.starts_with("$ "))
        .map(|l| format!("{l}\n"))
        .collect()
}

/// The npub that an example of docs/spec/cli.md#key shows on the first line of `text`, shortened.
fn shown_npub(text: &str) -> &str {
    let start = text.find("npub1").unwrap();
    let end = text[start..]
        .find(|c: char| !c.is_ascii_alphanumeric() && c != '…')
        .map_or(text.len(), |n| start + n);
    &text[start..end]
}

// Property: on a terminal `key show`, `key new` and `key import identity` print the lines of their examples in at most
// 80 columns, the npub in full where the example shortens it; in a pipe one tab-separated row for each key. Source of
// truth: the examples of docs/spec/cli.md#key, read at test time.
#[test]
fn texts_follow_the_spec_examples() {
    let tty = Style {
        tty: true,
        color: false,
        quiet: false,
        width: 80,
    };
    let key = parse_key(NSEC.as_bytes()).unwrap().0;
    let npub = npub(&key);
    let follows = |text: String, want: &str| {
        assert!(text.lines().all(|l| width(l) <= WIDTH), "{text}");
        assert_eq!(text.replace(&npub, shown_npub(want)), want);
    };
    let words = |words: &[&str]| words.iter().map(|w| (*w).to_owned()).collect::<Vec<_>>();
    let none = |name: &str| KeyLine {
        name: name.into(),
        npub: None,
        view: None,
        file: None,
        mode: None,
        written_ms: None,
        used_by: Vec::new(),
        used_for: Vec::new(),
    };
    let mut show = ShowDoc {
        format: ShowFormat::V1,
        ok: true,
        keys: vec![
            KeyLine {
                name: "identity".into(),
                npub: Some(npub.clone()),
                view: None,
                file: Some("secrets/identity_key".into()),
                mode: Some("0600".into()),
                written_ms: Some(1_810_631_460_000),
                used_by: words(&["collect", "census"]),
                used_for: words(&["AUTH", "NIP-66"]),
            },
            none("probe"),
            none("nip85"),
        ],
        notes: vec![OFF_HOST.into()],
    };
    let want = example(
        "$ ./bigbrotr key show                     # auth = \"on\", [census.publish] enabled = true",
    );
    follows(show_text(&show, &tty), &want);
    let pipe = Style { tty: false, ..tty };
    assert_eq!(
        show_text(&show, &pipe),
        format!(
            "identity\t{npub}\tsecrets/identity_key\tmode 0600\tused by: collect (AUTH), census (NIP-66)\n\
             probe\tnone\tmade by: bigbrotr key new probe, when [census] write_probe = true\n\
             nip85\tnone\tmade by: bigbrotr key new nip85\n"
        )
    );
    // With nothing turned on each key says which values are off.
    show.keys[0].used_by.clear();
    show.keys[1] = KeyLine {
        name: "probe".into(),
        npub: Some(npub.clone()),
        file: Some("secrets/probe_key".into()),
        mode: Some("0400".into()),
        written_ms: Some(0),
        ..none("probe")
    };
    show.keys[2] = KeyLine {
        npub: Some(npub.clone()),
        view: Some(VIEW.into()),
        file: Some("secrets/nip85_key".into()),
        mode: Some("0600".into()),
        written_ms: Some(0),
        ..none("nip85")
    };
    let text = show_text(&show, &tty);
    assert!(text.lines().all(|l| width(l) <= WIDTH), "{text}");
    for name in ["identity", "probe", "nip85"] {
        assert!(text.contains(unused(name)), "{text}");
    }
    let of_nip85 = format!(
        "nip85     {npub}\n          secrets/nip85_key · mode 0600 · it never signs\n          {VIEW}\n"
    );
    assert!(text.contains(&of_nip85), "{text}");
    // With no view the field of the key says so in a pipe.
    (show.keys[2].npub, show.keys[2].view) = (None, Some("no service key".into()));
    let text = show_text(&show, &pipe);
    let row = "\nnip85\tnone\tsecrets/nip85_key\tmode 0600\tit never signs\tno service key\t";
    assert!(text.contains(row), "{text}");

    let import = WrittenDoc {
        format: ImportFormat::V1,
        ok: true,
        name: "identity".into(),
        npub: Some(npub.clone()),
        view: None,
        file: "secrets/identity_key".into(),
        mode: "0600".into(),
        form: "nsec".into(),
        source_mode: Some("0600".into()),
        old_file: Some("secrets/identity_key.old-2027-05-18".into()),
        generated: vec![".env".into()],
        notes: vec![RESTART.into()],
    };
    follows(
        written_text(&import, &tty),
        &example("$ ./bigbrotr key import identity ./registered.nsec"),
    );

    let new = WrittenDoc {
        format: NewFormat::V1,
        ok: true,
        name: import.name,
        npub: import.npub,
        view: None,
        file: import.file,
        mode: import.mode,
        form: "nsec".into(),
        source_mode: None,
        old_file: import.old_file,
        generated: import.generated,
        notes: words(&[COPY, RESTART]),
    };
    let asked = example("$ ./bigbrotr key new identity");
    let want: String = asked
        .lines()
        .skip_while(|l| !l.starts_with('✓'))
        .map(|l| format!("{l}\n"))
        .collect();
    follows(written_text(&new, &tty), &want);
    let probe = WrittenDoc {
        name: "probe".into(),
        file: "secrets/probe_key".into(),
        old_file: None,
        generated: Vec::new(),
        notes: words(&[COPY, PROBE_ON]),
        ..new
    };
    let want = example("$ ./bigbrotr key new probe                # write_probe = true");
    follows(written_text(&probe, &tty), &want);
    let nip85 = WrittenDoc {
        name: "nip85".into(),
        view: Some(VIEW.into()),
        file: "secrets/nip85_key".into(),
        notes: words(&[COPY, NIP85_OFF]),
        ..probe
    };
    let want = example("$ ./bigbrotr key new nip85                # v0.10");
    follows(written_text(&nip85, &tty), &want);
}

// Property: the question of `key new identity` on a terminal names the key it replaces by its npub, never its bytes,
// and the old file it keeps; with no key file it asks to make one; a key file that breaks a rule is named with the
// rule. Source of truth: the `key new identity` example of docs/spec/cli.md#key, read at test time.
#[test]
fn question_names_the_old_key() {
    let dir = folder("question");
    let day = Date::parse_day("2027-05-18").unwrap();
    let path = dir.join("identity_key");
    let file = path.display();
    assert_eq!(
        question(&IDENTITY, &path, day, Owner::default(), None),
        format!("Make the identity key of this installation as {file}?\n")
    );
    std::fs::write(&path, format!("{HEX}\n")).unwrap();
    std::fs::set_permissions(&path, Permissions::from_mode(0o644)).unwrap();
    let asked = question(&IDENTITY, &path, day, Owner::default(), None);
    assert!(
        asked.replace('\n', " ").contains(
            "(mode 0644: a secret file has mode 0400 or 0600, readable by its owner only)?"
        ),
        "{asked}"
    );
    std::fs::set_permissions(&path, Permissions::from_mode(0o600)).unwrap();
    let npub = npub(&parse_key(HEX.as_bytes()).unwrap().0);
    let probe = question(&PROBE, &path, day, Owner::default(), None);
    assert!(
        probe.starts_with(&format!("Replace the probe key?\n  {npub}\n")),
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
        nip85.starts_with("Replace the NIP-85 secret?\n  no service key: [rank] seeds is empty\n"),
        "{nip85}"
    );
    assert!(!nip85.contains(&npub), "the secret has no name: {nip85}");
    let asked = question(&IDENTITY, &path, day, Owner::default(), None);
    let want: String = example("$ ./bigbrotr key new identity")
        .lines()
        .take_while(|l| !l.starts_with("Type"))
        .map(|l| format!("{l}\n"))
        .collect();
    assert_eq!(
        asked
            .replace(&npub, shown_npub(&want))
            .replace(&file.to_string(), "secrets/identity_key"),
        want
    );
    assert!(!asked.contains(HEX) && !asked.contains(NSEC));
    std::fs::remove_dir_all(&dir).unwrap();
}
