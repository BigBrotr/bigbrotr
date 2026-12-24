//! The first answers (docs/spec/api.md#res-index): what this build serves, and what an identifier is.

use std::sync::Arc;

use axum::Extension;
use axum::extract::State;
use bigbrotr_core::doc::{IndexDoc, IndexFormat, IndexLinks, ResolveDoc};

use super::Answer;
use super::given::Identifier;
use crate::http::params::{self, Params};
use crate::http::routes::Listed;
use crate::http::{App, Caller, Document, Routes};

pub(super) fn routes(routes: Routes) -> Routes {
    routes
        .public(__path_index, index)
        .public(__path_resolve, resolve)
}

/// Every route of this API with the document that it returns, and the limits of the caller
#[utoipa::path(get, path = "/v1")]
async fn index(
    // it asks no engine, so it takes no place among the reads of the caller
    Extension(caller): Extension<Caller>,
    Extension(Listed(routes)): Extension<Listed>,
    State(app): State<Arc<App>>,
    p: Params,
) -> Answer<IndexDoc> {
    p.done()?;
    let about = &app.installation.about;
    Ok(Document(IndexDoc {
        format: IndexFormat::V1,
        software: about.software.clone(),
        access_mode: about.access_mode,
        routes: routes.to_vec(),
        limits: caller.limits(),
        bulk: ["export", "sql"]
            .map(|command| format!("bigbrotr {command}"))
            .into(),
        links: IndexLinks {
            self_: "/v1".to_owned(),
            meta: "/v1/meta".to_owned(),
            stats: "/v1/stats".to_owned(),
            openapi: "/openapi.json".to_owned(),
            docs: "/docs".to_owned(),
            problems: "/docs/problems".to_owned(),
        },
    }))
}

/// What an identifier names: an event, a coordinate, an author or a relay, with the path of its document
#[utoipa::path(get, path = "/v1/resolve", params(Identifier))]
async fn resolve(caller: Caller, mut p: Params) -> Answer<ResolveDoc> {
    let input = p.one("q", |text| Ok(text.to_owned()));
    p.done()?;
    let input = input.ok_or_else(|| params::refused("q", "the identifier is missing"))?;
    let doc = caller.query().identify(&input, caller.budget()).await?;
    Ok(Document(doc))
}
