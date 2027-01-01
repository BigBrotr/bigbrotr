//! The words for what `relay check` saw of a relay: of its document, its certificate, its addresses and its network.

use crate::cli::Style;
use crate::render::form::count;
use crate::render::inert::inert_field;

/// More NIPs than this are a number.
const NAMED: usize = 16;

/// The address is that of a CDN: what it says of the relay is what its edge says.
pub(crate) fn behind(style: &Style, cdn: &str) -> String {
    format!("behind CDN {}", inert_field(style, cdn))
}

/// `declares NIPs 1 11 42`.
pub(crate) fn nips(style: &Style, nips: Option<&[u16]>) -> String {
    match nips {
        None | Some([]) => "declares no NIP".to_owned(),
        Some(nips) if nips.len() > NAMED => {
            let n = nips.len().try_into().unwrap_or(u64::MAX);
            format!("declares {} NIPs", count(style, n))
        }
        Some(nips) => {
            let nips: Vec<String> = nips.iter().map(u16::to_string).collect();
            format!("declares NIPs {}", nips.join(" "))
        }
    }
}

/// `strfry 1.0.4`: the last part of a software that is a URL, without its `.git`.
pub(crate) fn software(style: &Style, (software, version): (Option<&str>, Option<&str>)) -> String {
    let Some(software) = software.filter(|s| !s.is_empty()) else {
        return "software not stated".to_owned();
    };
    let last = software.trim_end_matches('/').rsplit('/').next();
    let name = last.unwrap_or(software).trim_end_matches(".git");
    let version = version.map_or_else(String::new, |version| format!(" {version}"));
    inert_field(style, &format!("{name}{version}"))
}
