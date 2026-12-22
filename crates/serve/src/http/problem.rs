//! An error on its way to the reader (docs/spec/api.md#errors). A handler or an extractor gives a `Problem`; the front
//! layer (`front`) writes it, because only it knows the id of the request.

use std::sync::Arc;

use axum::http::{HeaderValue, StatusCode, header};
use axum::response::{IntoResponse, Response};
use bigbrotr_core::doc::ProblemDoc;
use bigbrotr_query::ReadError;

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
    fn new(
        name: &'static str,
        title: &str,
        status: StatusCode,
        detail: &str,
        fix: &[&str],
    ) -> Problem {
        Problem {
            doc: Box::new(ProblemDoc::new(
                name,
                title.to_owned(),
                status.as_u16(),
                detail.to_owned(),
                fix.iter().map(|f| (*f).to_owned()).collect(),
            )),
            retry_after_s: None,
        }
    }

    /// `404 not-found`: `detail` says what is absent, never the bytes that were asked for.
    pub fn not_found(detail: &str) -> Problem {
        Problem::new("not-found", "Not found", StatusCode::NOT_FOUND, detail, &[])
    }

    /// `401 token-required`.
    pub fn token_required() -> Problem {
        Problem::new(
            "token-required",
            "A token is required",
            StatusCode::UNAUTHORIZED,
            "this request has no valid token, and this resource needs one",
            &["send Authorization: Bearer <token>", "log in at /login"],
        )
    }

    /// `413 body-too-large`: a body over `params::MAX_BODY`.
    pub(super) fn body_too_large() -> Problem {
        Problem::new(
            "body-too-large",
            "The body is too large",
            StatusCode::PAYLOAD_TOO_LARGE,
            "the body of a request is at most 64 KiB",
            &["split the filter"],
        )
    }

    /// `429 rate-limited`: the quota of the caller is free again in `retry_after_s`.
    pub fn rate_limited(retry_after_s: u32) -> Problem {
        Problem {
            retry_after_s: Some(retry_after_s),
            ..Problem::new(
                "rate-limited",
                "The quota is used",
                StatusCode::TOO_MANY_REQUESTS,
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
                "busy",
                "Too many requests at once",
                StatusCode::SERVICE_UNAVAILABLE,
                "the query queue of this class of caller is full",
                &["wait for Retry-After"],
            )
        }
    }

    /// `500 internal`: a fault of this process.
    pub(super) fn internal() -> Problem {
        Problem::new(
            "internal",
            "An internal fault",
            StatusCode::INTERNAL_SERVER_ERROR,
            "this process could not write its answer",
            &["read the logs of serve for this request id"],
        )
    }

    /// An error of HTTP itself, which no type of docs/spec/api.md#errors names: RFC 9457 gives it `about:blank`, a type
    /// that says no more than the status.
    pub(super) fn http(status: StatusCode, detail: &str) -> Problem {
        let mut problem = Problem::new(
            "",
            status.canonical_reason().unwrap_or_default(),
            status,
            detail,
            &[],
        );
        "about:blank".clone_into(&mut problem.doc.kind);
        problem
    }

    /// The problem of an error with `status` that a library wrote and no code of this crate. Its text can repeat bytes
    /// of the request, so it stays here. The parameters and the body of a request are read by `params`, which gives
    /// problems of its own: a `400` is a part of the path that does not decode, and such a path names nothing.
    pub(super) fn of_status(status: StatusCode) -> Problem {
        match status {
            StatusCode::BAD_REQUEST => {
                Problem::not_found("a part of the path is not in the form that this route takes")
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
