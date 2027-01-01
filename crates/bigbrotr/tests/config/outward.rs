//! What a file sends out of the installation (docs/spec/config.md#identity, #auth, #census): the contact, AUTH, Tor,
//! the write probe and publication.

use super::*;

use crate::config::keys::{KEYS, Key};

/// `text` as the key file `name` beside the file at `path`, mode 0600.
pub(super) fn key_beside(path: &Path, name: &str, text: &str) -> PathBuf {
    use std::os::unix::fs::PermissionsExt;
    let key = path.with_file_name(name);
    std::fs::write(&key, text).unwrap();
    std::fs::set_permissions(&key, std::fs::Permissions::from_mode(0o600)).unwrap();
    key
}

pub(super) fn findings<'a>(doc: &'a Value, of: &str) -> Vec<&'a Value> {
    doc[of].as_array().unwrap().iter().collect()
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
