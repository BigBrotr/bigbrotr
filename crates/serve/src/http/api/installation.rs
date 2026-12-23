//! The state and the configuration of the installation (docs/spec/api.md#res-status), operator resources.

use std::sync::Arc;

use axum::extract::State;
use bigbrotr_core::doc::StatusDoc;
use bigbrotr_query::config::ConfigDoc;

use super::Answer;
use crate::http::params::Params;
use crate::http::{App, Caller, Document, Routes};

pub(super) fn routes(routes: Routes) -> Routes {
    routes.ops(__path_status, status).ops(__path_config, config)
}

/// The state of the roles, the verdict, the lag, the limits and the alerts; also with ClickHouse down
#[utoipa::path(get, path = "/v1/status")]
async fn status(_: Caller, State(app): State<Arc<App>>, p: Params) -> Answer<StatusDoc> {
    p.done()?;
    Ok(Document(app.installation.status().await?))
}

/// The configuration that serve loaded, with no secret, and the values derived from it
#[utoipa::path(get, path = "/v1/config")]
async fn config(_: Caller, State(app): State<Arc<App>>, p: Params) -> Answer<ConfigDoc> {
    p.done()?;
    Ok(Document(app.installation.config()))
}
