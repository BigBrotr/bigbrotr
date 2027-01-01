//! What this installation is and has (docs/spec/api.md#res-meta), its state and its configuration
//! (#res-status), which are operator resources.

use std::sync::Arc;

use axum::extract::State;
use bigbrotr_core::doc::{Last, MetaDoc, StatusDoc, StatusHoursDoc, words};
use bigbrotr_query::config::ConfigDoc;
use utoipa::IntoParams;
use utoipa::openapi::path::{Parameter, ParameterBuilder, ParameterIn};
use utoipa::openapi::schema::{ObjectBuilder, Type};

use super::Answer;
use crate::http::params::{self, Params};
use crate::http::{App, Caller, Document, Routes};

pub(super) fn routes(routes: Routes) -> Routes {
    routes
        .public(__path_meta, meta)
        .ops(__path_status, status)
        .ops(__path_status_hours, status_hours)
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

// The operator resources take no `Caller`, so they answer also while the queue of the reads of ClickHouse is full:
// the status asks it for one number, for a second at most, and gives the rest without it.

/// The state of the roles, the verdict, the lag, the limits and the alerts; also with ClickHouse down
#[utoipa::path(get, path = "/v1/status")]
async fn status(State(app): State<Arc<App>>, p: Params) -> Answer<StatusDoc> {
    p.done()?;
    Ok(Document(app.status().await?))
}

/// The parameter `last` of the hours, as `/openapi.json` tells it.
struct HowFar;

impl IntoParams for HowFar {
    fn into_params(_: impl Fn() -> Option<ParameterIn>) -> Vec<Parameter> {
        let word = ObjectBuilder::new()
            .schema_type(Type::String)
            .title(Some("How far back"))
            .enum_values(Some(words::<Last>()));
        let meaning = "The last 24 hours by hour, the last 30 days by day, or the last 392 days by two weeks. Without \
                       it: `day`.";
        let last = ParameterBuilder::new()
            .name("last")
            .parameter_in(ParameterIn::Query)
            .description(Some(meaning))
            .schema(Some(word));
        vec![last.build()]
    }
}

/// What the installation received and used over time, from the hourly rows of maintain; also with ClickHouse down
#[utoipa::path(get, path = "/v1/status/hours", params(HowFar))]
async fn status_hours(State(app): State<Arc<App>>, mut p: Params) -> Answer<StatusHoursDoc> {
    let last = p.one("last", params::word).unwrap_or_default();
    p.done()?;
    Ok(Document(app.installation.hours(last).await?))
}

/// The configuration as the last `bigbrotr apply` read it, with no secret, and the values derived from it
#[utoipa::path(get, path = "/v1/config")]
async fn config(State(app): State<Arc<App>>, p: Params) -> Answer<ConfigDoc> {
    p.done()?;
    Ok(Document(app.installation.config().await?))
}
