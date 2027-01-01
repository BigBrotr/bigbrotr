//! The publications of a restored `bigbrotr.toml`: off until the operator turns them on
//! again: the host that made the backup can still publish with the same key.

use toml::de::{DeTable, DeValue};

/// Each setting that starts a publication, and the name of it for a person.
const PUBLICATIONS: [(&[&str], &str); 2] = [
    (&["census", "publish", "enabled"], "NIP-66"),
    (&["rank", "publish"], "NIP-85"),
];

/// The configuration `text` of the backup `id` with `false` for each publication that it has on, below a line that says
/// so, and these settings with the names of the publications. Every other byte stays. A text that is no TOML stays
/// whole: no role starts with it.
pub(super) fn off(text: &str, id: &str) -> (String, Vec<(String, &'static str)>) {
    let Ok(root) = DeTable::parse(text) else {
        return (text.to_owned(), Vec::new());
    };
    let mut on = Vec::new();
    for (path, name) in PUBLICATIONS {
        let [tables @ .., key] = path else { continue };
        let table = tables.iter().try_fold(root.get_ref(), |table, name| {
            table.get(*name)?.get_ref().as_table()
        });
        if let Some(value) = table.and_then(|t| t.get(*key))
            && let DeValue::Boolean(true) = value.get_ref()
        {
            on.push((value.span(), path.join("."), name));
        }
    }
    let mut out = text.to_owned();
    // From the end, so each place is still that of `text`.
    on.sort_by_key(|(span, ..)| std::cmp::Reverse(span.start));
    for (span, ..) in &on {
        out.replace_range(span.clone(), "false");
        let line = text[..span.start].rfind('\n').map_or(0, |at| at + 1);
        out.insert_str(
            line,
            &format!("# turned off by restore {id}: set to true to publish again\n"),
        );
    }
    on.reverse();
    let on = on.into_iter().map(|(_, setting, name)| (setting, name));
    (out, on.collect())
}

#[cfg(test)]
mod tests {
    use super::*;

    const ID: &str = "20270516T091101Z";
    const SAID: &str = "# turned off by restore 20270516T091101Z: set to true to publish again\n";

    // Property: a file with a publication on comes back with `false` for it, the line that says so above it, and every
    // other byte as it was, however TOML writes the table; a file with it off, with no table, with the word in a comment
    // or a text, or that is no TOML is unchanged. Source of truth: the text written by hand here.
    #[test]
    fn publications_are_off() {
        let nip66 = ("census.publish.enabled".to_owned(), "NIP-66");
        let nip85 = ("rank.publish".to_owned(), "NIP-85");
        for (before, after, on) in [
            (
                "[rank]\nseeds = [\"npub1a\"]\npublish = true  # signs\npublish_to = [\"wss://a\"]\n",
                format!(
                    "[rank]\nseeds = [\"npub1a\"]\n{SAID}publish = false  # signs\npublish_to = [\"wss://a\"]\n"
                ),
                vec![nip85.clone()],
            ),
            (
                "[census.publish]\nenabled=true\n[rank]\npublish = true",
                format!("[census.publish]\n{SAID}enabled=false\n[rank]\n{SAID}publish = false"),
                vec![nip66.clone(), nip85.clone()],
            ),
            (
                "rank = { publish_to = [], publish = true }\n[census]\npublish.enabled = true\n",
                format!(
                    "{SAID}rank = {{ publish_to = [], publish = false }}\n[census]\n{SAID}publish.enabled = false\n"
                ),
                vec![nip85, nip66],
            ),
        ] {
            assert_eq!(off(before, ID), (after, on), "{before}");
        }
        for same in [
            "",
            "[rank]\npublish = false\n",
            "[rank]\n# publish = true\n",
            "[rank]\nseeds = [\"publish = true\"]\n",
            "[census]\nwrite_probe = true\n",
            "rank = 1\n",
            "[rank\npublish = true\n",
        ] {
            assert_eq!(off(same, ID), (same.to_owned(), Vec::new()), "{same}");
        }
    }
}
