//! The questions of `core::questions` as resources: one handler for all of them, at the path of each.

use axum::body::{Body, Bytes};
use axum::extract::RawQuery;
use axum::http::{HeaderValue, header};
use axum::response::{IntoResponse, Response};
use axum::routing::get;
use bigbrotr_core::doc::{self, Named, RouteAccess};
use bigbrotr_core::questions::{Parameter, QUESTIONS, Question};
use bigbrotr_query::question::{self, File};
use futures_util::stream;
use utoipa::openapi::path::{
    HttpMethod, Operation, OperationBuilder, ParameterBuilder, ParameterIn,
};
use utoipa::openapi::schema::Type;
use utoipa::openapi::{ContentBuilder, ObjectBuilder, Required, Schema};

use crate::http::front::{Flows, OfACut};
use crate::http::share::Pass;
use crate::http::{Caller, Document, Problem, Routes, openapi, params};

/// The bytes of a file that go out together, at least.
const PART: usize = 64 * 1024;

pub(super) fn routes(routes: Routes) -> Routes {
    QUESTIONS.iter().fold(routes, |routes, &question| {
        let handler =
            move |caller: Caller, RawQuery(query): RawQuery| answer(question, caller, query);
        routes.resource(question.path(), described(question), get(handler))
    })
}

async fn answer(
    question: &'static Question,
    caller: Caller,
    query: Option<String>,
) -> Result<Response, Problem> {
    let given = params::pairs(query.as_deref().unwrap_or_default())?;
    let asked = question::read(question, &given)?;
    let (q, budget) = (caller.query(), caller.budget());
    if asked.is_file {
        let file = question::file(q, question, &asked, budget).await?;
        return Ok(sent(file, caller.take_pass()));
    }
    let answer = question::ask(q, question, &asked, budget).await?;
    let mut response = Document(answer).into_response();
    response.extensions_mut().insert(OfACut);
    Ok(response)
}

/// `file` as it is read, with the place of its request until the last line or until the reader goes away. A read that stops
/// ends the connection, so no reader takes a part for the whole.
fn sent(file: File, pass: Option<Pass>) -> Response {
    let name = format!("attachment; filename=\"{}\"", file.name);
    let start = file.header.clone();
    let parts = stream::try_unfold(
        (file, pass, start),
        |(mut file, pass, mut part)| async move {
            while part.len() < PART
                && let Some(line) = file.next().await.map_err(|e| {
                    tracing::warn!(cause = %e, "a file stopped before its end");
                    std::io::Error::other("the read stopped")
                })?
            {
                part += &line;
            }
            let rest = (file, pass, String::new());
            Ok::<_, std::io::Error>((!part.is_empty()).then(|| (Bytes::from(part), rest)))
        },
    );
    let mut response = Response::new(Body::from_stream(parts));
    let headers = response.headers_mut();
    headers.insert(header::CONTENT_TYPE, HeaderValue::from_static(openapi::CSV));
    let name = HeaderValue::try_from(name).ok();
    headers.extend(name.map(|name| (header::CONTENT_DISPOSITION, name)));
    let marks = response.extensions_mut();
    marks.insert(Flows);
    marks.insert(OfACut);
    response
}

/// What `/openapi.json` says of the resource of `question`.
fn described(question: &Question) -> Operation {
    let mut answer = openapi::answer(&doc::Answer::format());
    let file = "With `format=csv`: every row of the answer, a line for each under the names of their fields.";
    let file = ObjectBuilder::new()
        .schema_type(Type::String)
        .description(Some(file));
    let file = ContentBuilder::new()
        .schema(Some(Schema::from(file)))
        .build();
    answer.content.insert(openapi::CSV.to_owned(), file.into());
    let operation = question
        .parameters()
        .fold(OperationBuilder::new(), |operation, of| {
            operation.parameter(parameter(question, of))
        });
    let operation = operation
        .summary(Some(question.asks))
        .description(Some(question.how.join("\n\n")))
        .response("200", answer)
        .build();
    let words = question.name.split('-').map(|word| {
        let (first, rest) = word.split_at(word.len().min(1));
        format!("{}{rest}", first.to_uppercase())
    });
    Operation {
        operation_id: Some(format!("get{}", words.collect::<String>())),
        ..openapi::placed(
            operation,
            &HttpMethod::Get,
            &question.path(),
            RouteAccess::Public,
        )
    }
}

fn parameter(question: &Question, of: &Parameter) -> utoipa::openapi::path::Parameter {
    let value = ObjectBuilder::new()
        .schema_type(Type::String)
        .title(Some(of.name));
    let value = value.enum_values(question.words(of.name));
    ParameterBuilder::new()
        .name(of.name)
        .parameter_in(ParameterIn::Query)
        .required(Required::False)
        .description(Some(of.says))
        .schema(Some(Schema::from(value)))
        .build()
}
