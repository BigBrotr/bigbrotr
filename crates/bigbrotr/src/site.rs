//! The pages of the documentation site that a text of the terminal names (`bigbrotr_net::site`).

use bigbrotr_net::site;

pub(crate) use bigbrotr_net::site::{HOME, here};

use crate::render::inert::inert_line;

/// The address of `page` in the documentation of the release `version`, which can come from outside.
pub(crate) fn docs(version: &str, page: &str) -> String {
    site::docs(&inert_line(version), page)
}
