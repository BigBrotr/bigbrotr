//! An error on its way to the reader (docs/spec/api.md#errors). A handler or an extractor gives a `Problem`; the front
//! layer (`front`) writes it, because only it knows the id of the request.

use std::collections::BTreeMap;
use std::sync::Arc;

use axum::http::{HeaderValue, StatusCode, header};
use axum::response::{IntoResponse, Response};
use bigbrotr_core::doc::{ProblemDoc, ProblemType, Sought};
use bigbrotr_query::ReadError;
use utoipa::IntoResponses;
use utoipa::openapi::RefOr;
use utoipa::openapi::response::{Response as Described, ResponseBuilder};

/// How long a client waits before it asks again for what an index of a marked day misses (start value): maintain
/// starts the rebuild of a marked day at its next tick.
const INDEX_RETRY_S: u32 = 60;

/// One error of docs/spec/api.md#errors. `?` in a handler makes it from a `ReadError` of the query core.
#[derive(Debug)]
pub struct Problem {
    doc: Box<ProblemDoc>,
    /// `retry-after`, in seconds: every type whose advice is to wait.
    retry_after_s: Option<u32>,
}

impl Problem {
    fn new(kind: ProblemType, title: &str, detail: &str, fix: &[&str]) -> Problem {
        Problem {
            doc: Box::new(ProblemDoc::new(
                kind,
                title.to_owned(),
                detail.to_owned(),
                fix.iter().map(|f| (*f).to_owned()).collect(),
            )),
            retry_after_s: None,
        }
    }

    /// `404 not-found`: `detail` says what is absent, never the bytes that were asked for.
    pub fn not_found(what: Sought, detail: &str) -> Problem {
        Problem {
            doc: Box::new(ProblemDoc::not_found(
                what,
                "Not found".to_owned(),
                detail.to_owned(),
                Vec::new(),
            )),
            retry_after_s: None,
        }
    }

    /// A path that names nothing: no route has it, or a part of it is not in the form that its route takes.
    pub(crate) fn no_route(detail: &str) -> Problem {
        Problem::not_found(Sought::Route, detail)
    }

    /// `401 token-required`: one text for no token and for one that opens nothing.
    pub fn token_required() -> Problem {
        Problem::new(
            ProblemType::TokenRequired,
            "A token is required",
            "this request has no valid token, and this resource needs one",
            &["send Authorization: Bearer <token>", "log in at /login"],
        )
    }

    /// `403 token-scope`: a token with the scope `read` on an operator resource.
    pub(super) fn token_scope() -> Problem {
        let mut problem = Problem::new(
            ProblemType::TokenScope,
            "The token does not open this resource",
            "an operator resource needs a token with the scope ops, and this one has the scope read",
            &["use a token with the scope ops"],
        );
        problem.doc.needs = Some("ops".to_owned());
        problem
    }

    /// `413 body-too-large`: a body over `params::MAX_BODY`.
    pub(super) fn body_too_large() -> Problem {
        Problem::new(
            ProblemType::BodyTooLarge,
            "The body is too large",
            "the body of a request is at most 64 KiB",
            &["split the filter"],
        )
    }

    /// `429 rate-limited`: the quota of the caller is free again in `retry_after_s`.
    pub fn rate_limited(retry_after_s: u32) -> Problem {
        Problem {
            retry_after_s: Some(retry_after_s),
            ..Problem::new(
                ProblemType::RateLimited,
                "The quota is used",
                "the quota of rows or of requests of this caller is used",
                &["wait for Retry-After"],
            )
        }
    }

    /// `503 busy`: the query queue of the class of the caller is full.
    pub fn busy(retry_after_s: u32) -> Problem {
        Problem {
            retry_after_s: Some(retry_after_s),
            ..Problem::new(
                ProblemType::Busy,
                "Too many requests at once",
                "the query queue of this class of caller is full",
                &["wait for Retry-After"],
            )
        }
    }

    /// `500 internal`: a fault of this process.
    pub(super) fn internal() -> Problem {
        Problem::new(
            ProblemType::Internal,
            "An internal fault",
            "this process could not write its answer",
            &["read the logs of serve for this request id"],
        )
    }

    /// An error of HTTP itself, which no type of docs/spec/api.md#errors names: RFC 9457 gives it `about:blank`, a type
    /// that says no more than the status.
    pub(super) fn http(status: StatusCode, detail: &str) -> Problem {
        let mut problem = Problem::new(
            ProblemType::Internal,
            status.canonical_reason().unwrap_or_default(),
            detail,
            &[],
        );
        "about:blank".clone_into(&mut problem.doc.kind);
        problem.doc.status = status.as_u16();
        problem
    }

    /// The problem of an error with `status` that a library wrote and no code of this crate. Its text can repeat bytes
    /// of the request, so it stays here. The parameters and the body of a request are read by `params`, which gives
    /// problems of its own: a `400` is a part of the path that does not decode, and such a path names nothing.
    pub(super) fn of_status(status: StatusCode) -> Problem {
        match status {
            StatusCode::BAD_REQUEST => {
                Problem::no_route("a part of the path is not in the form that this route takes")
            }
            status if status.is_server_error() => Problem::internal(),
            status => Problem::http(status, "the request was refused"),
        }
    }

    pub(super) fn status(&self) -> StatusCode {
        StatusCode::from_u16(self.doc.status).unwrap_or(StatusCode::INTERNAL_SERVER_ERROR)
    }

    pub(super) fn retry_after_s(&self) -> Option<u32> {
        self.retry_after_s
    }

    /// The document of this problem as the answer to the request `request_id`.
    pub(super) fn doc(&self, request_id: &str) -> ProblemDoc {
        ProblemDoc {
            request_id: Some(request_id.to_owned()),
            ..(*self.doc).clone()
        }
    }
}

impl From<ReadError> for Problem {
    fn from(e: ReadError) -> Problem {
        // The text of an engine can hold bytes of the filter or of the record: the log gets the step only.
        match &e {
            ReadError::Store(_) => tracing::warn!("an engine did not answer a read"),
            ReadError::Row { view, .. } => {
                tracing::warn!(view = *view, "a view gave a row outside its words");
            }
            _ => {}
        }
        Problem {
            retry_after_s: matches!(e, ReadError::IndexIncomplete { .. }).then_some(INDEX_RETRY_S),
            doc: Box::new(e.problem()),
        }
    }
}

/// Every operation can end in a problem.
impl IntoResponses for Problem {
    fn responses() -> BTreeMap<String, RefOr<Described>> {
        let problem = ResponseBuilder::new().description("bigbrotr.problem/1");
        BTreeMap::from([("default".to_owned(), problem.build().into())])
    }
}

impl IntoResponse for Problem {
    /// The status and the headers of the type; the front layer writes the body from the extension.
    fn into_response(self) -> Response {
        let mut response = self.status().into_response();
        let headers = response.headers_mut();
        if let Some(s) = self.retry_after_s {
            headers.insert(header::RETRY_AFTER, HeaderValue::from(s));
        }
        if self.doc.status == StatusCode::UNAUTHORIZED.as_u16() {
            headers.insert(header::WWW_AUTHENTICATE, HeaderValue::from_static("Bearer"));
        }
        response.extensions_mut().insert(Arc::new(self));
        response
    }
}
