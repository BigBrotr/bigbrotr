//! What this build serves (docs/spec/api.md#res-index).

use std::sync::Arc;

use axum::Extension;
use axum::extract::State;
use bigbrotr_core::doc::{IndexDoc, IndexFormat, IndexLinks};

use super::Answer;
use crate::http::params::Params;
use crate::http::routes::Listed;
use crate::http::{App, Document, Routes};

pub(super) fn routes(routes: Routes) -> Routes {
    routes.public(__path_index, index)
}

/// Every route of this API with the document that it returns
#[utoipa::path(get, path = "/v1")]
async fn index(
    // it asks no engine, so it takes no place among the reads of the caller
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
        bulk: ["export", "sql"]
            .map(|command| format!("bigbrotr {command}"))
            .into(),
        links: IndexLinks {
            self_: "/v1".to_owned(),
            meta: "/v1/meta".to_owned(),
            openapi: "/openapi.json".to_owned(),
        },
    }))
}
