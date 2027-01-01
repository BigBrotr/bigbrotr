//! Reads a page as a browser does: its tags and its text.
#![allow(dead_code)] // each file of tests takes what it needs

/// Each tag opens and closes in order, and no attribute stands there twice.
pub(crate) fn check(markup: &str) {
    let mut open: Vec<&str> = Vec::new();
    for part in markup.split('<').skip(1) {
        let (tag, _) = part.split_once('>').unwrap_or_else(|| panic!("<{part}"));
        let name = tag.split([' ', '/']).next().unwrap();
        if let Some(name) = tag.strip_prefix('/') {
            assert_eq!(
                open.pop(),
                Some(name),
                "…{}",
                &markup[markup.len().saturating_sub(part.len())..]
            );
        } else if !tag.ends_with('/')
            && !["!doctype", "meta", "link", "input", "br"].contains(&name)
        {
            open.push(name);
        }
        // between two quotes stands a value, before them a name
        let names: Vec<&str> = tag
            .split('"')
            .step_by(2)
            .filter_map(|name| name.trim().strip_suffix('='))
            .collect();
        for (i, name) in names.iter().enumerate() {
            assert!(!names[..i].contains(name), "{name} twice in <{tag}>");
        }
    }
    assert_eq!(open, Vec::<&str>::new());
}

/// What a person reads, each element apart.
pub(crate) fn text(markup: &str) -> String {
    let parts = markup.split('<').filter_map(|part| part.split_once('>'));
    let text: Vec<&str> = parts.map(|(_, text)| text).collect();
    text.join(" ")
}
