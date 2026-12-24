//! What this installation is and has (docs/spec/api.md#res-meta), its state and its configuration (#res-status), which
//! are operator resources.

use std::sync::Arc;

use axum::extract::State;
use bigbrotr_core::doc::{MetaDoc, StatusDoc};
use bigbrotr_query::config::ConfigDoc;

use super::Answer;
use crate::http::params::Params;
use crate::http::{App, Caller, Document, Routes};

pub(super) fn routes(routes: Routes) -> Routes {
    routes
        .public(__path_meta, meta)
        .ops(__path_status, status)
        .ops(__path_config, config)
}

/// What this installation is, collects, measures and holds, with the limits of the caller
#[utoipa::path(get, path = "/v1/meta")]
async fn meta(caller: Caller, State(app): State<Arc<App>>, p: Params) -> Answer<MetaDoc> {
    p.done()?;
    let core = caller.query();
    let doc = core.meta(&app.installation.about, caller.limits(), caller.budget());
    Ok(Document(doc.await?))
}

// The two operator resources take no `Caller`: they ask ClickHouse nothing, so they answer also while the queue of its
// reads is full.

/// The state of the roles, the verdict, the lag, the limits and the alerts; also with ClickHouse down
#[utoipa::path(get, path = "/v1/status")]
async fn status(State(app): State<Arc<App>>, p: Params) -> Answer<StatusDoc> {
    p.done()?;
    Ok(Document(app.installation.status().await?))
}

/// The configuration that serve loaded, with no secret, and the values derived from it
#[utoipa::path(get, path = "/v1/config")]
async fn config(State(app): State<Arc<App>>, p: Params) -> Answer<ConfigDoc> {
    p.done()?;
    Ok(Document(app.installation.config().await?))
}
