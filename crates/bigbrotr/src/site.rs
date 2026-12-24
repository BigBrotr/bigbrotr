//! The pages of the documentation site that a text names (docs/spec/cli.md#rules): a person has an install folder and a
//! browser, never the repository.

use crate::render::inert::inert_line;

/// The home page, for a text that is read for longer than one release: it names no version.
pub(crate) const HOME: &str = bigbrotr_net::site!();

/// The page that lists them all, then each page, and its section, that a text can name.
const PAGES: [&str; 13] = [
    "",
    "alerts",
    "backup",
    "coverage",
    "disk#move",
    "presence",
    "problems",
    "reference/configuration#rank-seeds",
    "requirements",
    "restore",
    "restore#rollback",
    "setup",
    "setup#passwords",
];

/// The address of `page` in the documentation of the release `version`: `https://bigbrotr.com/docs/0.5/setup`.
pub(crate) fn docs(version: &str, page: &str) -> String {
    debug_assert!(PAGES.contains(&page), "no page {page}");
    let release = version
        .match_indices('.')
        .nth(1)
        .map_or(version, |(end, _)| &version[..end]);
    format!("{HOME}/docs/{}/{page}", inert_line(release))
}

/// `docs` of this release.
pub(crate) fn here(page: &str) -> String {
    docs(env!("CARGO_PKG_VERSION"), page)
}

#[cfg(test)]
mod texts {
    use super::{PAGES, docs, here};

    // Property: each address of the documentation has the version of this binary and a page of the closed list, and a
    // page that is not in it stops a test. Source of truth: docs/spec/cli.md#rules (`https://bigbrotr.com/docs/0.3/backup`).
    #[test]
    fn docs_urls_of_the_closed_list() {
        let version = env!("CARGO_PKG_VERSION").rsplit_once('.').unwrap().0;
        for page in PAGES {
            let url = format!("https://bigbrotr.com/docs/{version}/{page}");
            assert_eq!(here(page), url);
        }
        assert_eq!(
            docs("1.12.3", "setup"),
            "https://bigbrotr.com/docs/1.12/setup"
        );
        assert!(std::panic::catch_unwind(|| here("no-page")).is_err());
    }

    // Property: each address that the binary prints opens a page of the documentation, and its part after `#` a place
    // on that page. Source of truth: the pages in docs/guide, where a heading names its place as `{ #move }`; the page of
    // the alerts is made from the rules, whose places its own test holds (docs/guide/test).
    #[test]
    fn docs_urls_exist() {
        let guide = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../../docs/guide");
        let listed = std::fs::read_to_string(guide.join("SUMMARY.md")).unwrap();
        for page in PAGES {
            let (file, place) = page.split_once('#').unwrap_or((page, ""));
            let file = format!("{}.md", if file.is_empty() { "index" } else { file });
            assert!(listed.contains(&format!("]({file})")), "{page}");
            if file == "alerts.md" {
                continue;
            }
            let text = std::fs::read_to_string(guide.join(&file)).unwrap();
            let heading = |l: &str| l.starts_with('#') && l.ends_with(&format!("{{ #{place} }}"));
            assert!(place.is_empty() || text.lines().any(heading), "{page}");
        }
    }
}
