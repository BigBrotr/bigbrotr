//! The publications of a restored `bigbrotr.toml` (docs/spec/deploy.md#restore): off until the operator turns them on
//! again, so that no event is signed with a `created_at` older than one already published.

use toml::de::{DeTable, DeValue};

/// Each table whose key `enabled` starts a publication, and the name of it for a person.
const PUBLICATIONS: [([&str; 2], &str); 2] = [
    (["census", "publish"], "NIP-66"),
    (["rank", "publish"], "NIP-85"),
];

/// The configuration `text` of the backup `id` with `enabled = false` for each publication that it has on, below a line
/// that says so, and the tables of these publications with their names. Every other byte stays. A text that is no TOML
/// stays whole: no role starts with it.
pub(super) fn off(text: &str, id: &str) -> (String, Vec<(String, &'static str)>) {
    let Ok(root) = DeTable::parse(text) else {
        return (text.to_owned(), Vec::new());
    };
    let mut on = Vec::new();
    for ([outer, inner], name) in PUBLICATIONS {
        let table = root
            .get_ref()
            .get(outer)
            .and_then(|v| v.get_ref().as_table());
        let table = table.and_then(|t| t.get(inner)?.get_ref().as_table());
        if let Some(enabled) = table.and_then(|t| t.get("enabled"))
            && let DeValue::Boolean(true) = enabled.get_ref()
        {
            on.push((enabled.span(), format!("[{outer}.{inner}]"), name));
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
    let on = on.into_iter().map(|(_, table, name)| (table, name));
    (out, on.collect())
}

#[cfg(test)]
mod tests {
    use super::*;

    const ID: &str = "20270516T091101Z";
    const SAID: &str = "# turned off by restore 20270516T091101Z: set to true to publish again\n";

    // Property (the pure part of `restore::rank_publication_off`): a file with a publication on comes back with
    // `enabled = false`, the line that says so above it, and every other byte as it was, however TOML writes the table;
    // a file with it off, with no table, with the word in a comment or a text, or that is no TOML is unchanged. Source of
    // truth: the text written by hand here, and the rule of docs/spec/deploy.md#restore.
    #[test]
    fn publications_are_off() {
        let nip66 = ("[census.publish]".to_owned(), "NIP-66");
        let nip85 = ("[rank.publish]".to_owned(), "NIP-85");
        for (before, after, on) in [
            (
                "[rank]\nseeds = [\"npub1a\"]\n[rank.publish]\nenabled = true  # signs\nrelays = [\"wss://a\"]\n",
                format!(
                    "[rank]\nseeds = [\"npub1a\"]\n[rank.publish]\n{SAID}enabled = false  # signs\nrelays = [\"wss://a\"]\n"
                ),
                vec![nip85.clone()],
            ),
            (
                "[census.publish]\nenabled=true\n[rank.publish]\nenabled = true",
                format!(
                    "[census.publish]\n{SAID}enabled=false\n[rank.publish]\n{SAID}enabled = false"
                ),
                vec![nip66.clone(), nip85.clone()],
            ),
            (
                "[rank]\npublish = { relays = [], enabled = true }\n[census]\npublish.enabled = true\n",
                format!(
                    "[rank]\n{SAID}publish = {{ relays = [], enabled = false }}\n[census]\n{SAID}publish.enabled = false\n"
                ),
                vec![nip85, nip66],
            ),
        ] {
            assert_eq!(off(before, ID), (after, on), "{before}");
        }
        for same in [
            "",
            "[rank.publish]\nenabled = false\n",
            "[rank.publish]\n# enabled = true\n",
            "[rank]\npublish = \"enabled = true\"\n",
            "[census]\nwrite_probe = true\n",
            "rank = 1\n",
            "[rank.publish\nenabled = true\n",
        ] {
            assert_eq!(off(same, ID), (same.to_owned(), Vec::new()), "{same}");
        }
    }
}
