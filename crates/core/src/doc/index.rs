//! `bigbrotr.index/1` (docs/spec/api.md#res-index): the first answer for a program that knows nothing of an installation.

use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

use super::{AccessMode, Software};

format_word!(IndexFormat, "bigbrotr.index/1");

/// What this installation serves over HTTP, for a program that knows only its address.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct IndexDoc {
    pub format: IndexFormat,
    pub software: Software,
    pub access_mode: AccessMode,
    /// Every route of `/v1` that this build serves, by path.
    pub routes: Vec<IndexRoute>,
    /// The commands for a read that passes the budget: the API has pages, not a download.
    pub bulk: Vec<String>,
    pub links: IndexLinks,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct IndexRoute {
    /// The HTTP method, `GET` or `POST`.
    pub method: String,
    /// The path, with its parameters in braces.
    pub path: String,
    /// The `format` of the document that it returns.
    pub document: String,
    pub access: RouteAccess,
}

/// Who may ask a route. A closed list.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "lowercase")]
pub enum RouteAccess {
    /// Every caller; in `private` mode a caller has a token.
    Public,
    /// A token with the scope `ops`.
    Ops,
}

/// Where to go on.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct IndexLinks {
    /// The path of this document.
    #[schemars(title = "This document")]
    #[serde(rename = "self")]
    pub self_: String,
    /// The path of the document that says what this installation has.
    pub meta: String,
    /// The path of the schema of the API.
    #[schemars(title = "OpenAPI")]
    pub openapi: String,
}
