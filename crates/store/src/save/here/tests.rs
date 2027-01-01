use std::os::unix::fs::PermissionsExt;

use super::*;

/// A folder of the test that goes with it.
struct Folder(PathBuf);

impl Folder {
    fn new(name: &str) -> Folder {
        let root =
            std::env::temp_dir().join(format!("bigbrotr-here-{}-{name}", std::process::id()));
        std::fs::create_dir_all(&root).unwrap();
        Folder(root)
    }
}

impl Drop for Folder {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

// Property: a state has the settings, or there is none: a file that is missing, or that is no regular file, is named, with the
// command that writes it. Source of truth: the file that the test writes.
#[test]
fn a_state_has_the_settings_or_is_none() {
    let folder = Folder::new("settings");
    let missing = files_in(&folder.0).unwrap_err().to_string();
    assert!(missing.contains(COPIED), "{missing}");
    let file = folder.0.join(COPIED);
    std::fs::create_dir(&file).unwrap();
    let wrong = files_in(&folder.0).unwrap_err().to_string();
    assert!(wrong.contains("not a regular file"), "{wrong}");
    std::fs::remove_dir(&file).unwrap();
    std::fs::write(&file, "[keep]\n").unwrap();
    let all = [(COPIED.to_owned(), b"[keep]\n".to_vec())];
    assert_eq!(files_in(&folder.0).unwrap(), all);
}

// Property: keys that another user can read are refused, and no error repeats a byte of them. Source of truth: the text that
// the test writes.
#[test]
fn a_wrong_file_of_keys_is_named_and_never_shown() {
    let folder = Folder::new("keys");
    let file = folder.0.join("backup_credentials");
    std::fs::write(&file, "the-key the-secret\n").unwrap();
    for (mode, is_good) in [(0o644, false), (0o600, true)] {
        std::fs::set_permissions(&file, std::fs::Permissions::from_mode(mode)).unwrap();
        match credentials(&file) {
            Ok(text) => assert!(is_good && text == "the-key the-secret\n"),
            Err(e) => {
                let said = format!("{e} {e:?}");
                assert!(!is_good && said.contains("backup_credentials"), "{said}");
                assert!(
                    !said.contains("the-key") && !said.contains("the-secret"),
                    "{said}"
                );
            }
        }
    }
}

// Property: a folder on the disk of the data is no place for its copies, and one on another disk is. Source of truth: the two
// file systems of Linux itself.
#[test]
fn a_folder_beside_the_data_is_no_target() {
    let folder = Folder::new("beside");
    let target = Target::folder(folder.0.clone());
    assert!(target.is_beside(&std::env::temp_dir()));
    assert!(!target.is_beside(Path::new("/proc")));
}
