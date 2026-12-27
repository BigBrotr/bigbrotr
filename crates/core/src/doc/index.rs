//! `bigbrotr.index/1` and `bigbrotr.resolve/1` (docs/spec/api.md#res-index): the first answers for a program that knows
//! nothing of an installation, and nothing of an identifier.

use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

use super::{AccessMode, SelfLink, Software};

format_word!(IndexFormat, "bigbrotr.index/1");
format_word!(ResolveFormat, "bigbrotr.resolve/1");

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
    /// The statistics questions.
    pub stats: String,
    /// The path of the schema of the API.
    #[schemars(title = "OpenAPI")]
    pub openapi: String,
    /// The path of the reference of the API for people.
    pub docs: String,
    /// The meaning of each problem type.
    pub problems: String,
    /// How each number of the statistics is counted.
    pub methods: String,
}

/// What an input names, of what is stored here.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct ResolveDoc {
    pub format: ResolveFormat,
    /// The input, without the spaces around it.
    pub input: String,
    #[serde(rename = "type")]
    pub kind: ResolvedType,
    /// Its one form: 64 hex characters, `kind:pubkey:d`, or the relay URL.
    pub id: String,
    /// What else the input names: 64 hex characters can be the id of an event and the key of an author.
    pub also: Vec<Resolved>,
    pub links: SelfLink,
}

/// One more thing that the input names.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct Resolved {
    #[serde(rename = "type")]
    pub kind: ResolvedType,
    /// The identifier in the form of its type: an id or a public key in lower-case hex, a coordinate, a relay URL.
    pub id: String,
    pub links: SelfLink,
}

/// What the identifier names. An open list.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "lowercase")]
pub enum ResolvedType {
    Event,
    /// The current version of a replaceable or addressable event.
    Coordinate,
    Author,
    Relay,
}
