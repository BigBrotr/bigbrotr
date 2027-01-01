//! An error on its way to the reader (docs/spec/api.md#errors). A handler or an extractor gives a `Problem`; the front
//! layer (`front`) writes it, because only it knows the id of the request.

use std::collections::BTreeMap;
use std::sync::Arc;

use axum::http::{HeaderValue, StatusCode, header};
use axum::response::{IntoResponse, Response};
use bigbrotr_core::doc::{ProblemDoc, ProblemType, Quota, Sought};
use bigbrotr_query::ReadError;
use utoipa::IntoResponses;
use utoipa::openapi::RefOr;
use utoipa::openapi::response::Response as Described;

use super::client::SITE;
use super::share::Standing;

/// The way on from `token-required` that only a serve with the pages has.
pub(super) const LOG_IN: &str = "log in at /login";

/// One error of docs/spec/api.md#errors. `?` in a handler makes it from a `ReadError` of the query core.
#[derive(Debug)]
pub struct Problem {
    doc: Box<ProblemDoc>,
    /// The quota of a `429`, for its headers.
    standing: Option<Standing>,
}

impl Problem {
    /// What went wrong, in words of serve alone.
    pub(crate) fn title(&self) -> &str {
        &self.doc.title
    }

    fn new(kind: ProblemType, title: &str, detail: &str, fix: &[&str]) -> Problem {
        let fix = fix.iter().map(|f| (*f).to_owned()).collect();
        ProblemDoc::new(kind, title.to_owned(), detail.to_owned(), fix).into()
    }

    /// `404 not-found`: `detail` says what is absent, never the bytes that were asked for.
    pub fn not_found(what: Sought, detail: &str) -> Problem {
        ProblemDoc::not_found(what, "Not found".to_owned(), detail.to_owned(), Vec::new()).into()
    }

    /// A path that names nothing: no route has it, or a part of it is not in the form that its route takes.
    pub(crate) fn no_route(detail: &str) -> Problem {
        Problem::not_found(Sought::Route, detail)
    }

    /// `503 list-unknown`: a file has no place for the `null` of its list.
    pub(crate) fn list_unknown() -> Problem {
        const WAIT_S: u32 = 60;
        let problem = Problem::new(
            ProblemType::ListUnknown,
            "This list is not known now",
            "it was not read in time, or this installation has not counted it yet, or cannot read it",
            &["ask again in a minute"],
        );
        problem.again_in(WAIT_S)
    }

    /// `401 token-required`: one text for no token and for one that opens nothing.
    pub fn token_required() -> Problem {
        Problem::new(
            ProblemType::TokenRequired,
            "A token is required",
            "this request has no valid token, and this resource needs one",
            &["send Authorization: Bearer <token>", LOG_IN],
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

    /// `429 rate-limited`: `quota` is used, and the request can pass in `retry_after_s`.
    /// `standing`: the count of a quota that has one.
    pub(super) fn rate_limited(
        quota: Quota,
        retry_after_s: u32,
        standing: Option<Standing>,
    ) -> Problem {
        let of_site = match standing {
            Some(s) if s.unit == "logins" => "has tried to log in too often in this minute",
            Some(s) if s.left.is_none() => "has as many requests open as one may have at once",
            _ => "has used its rows of this minute",
        };
        let detail = match quota {
            Quota::Token => "the token of this request has used its rows of this minute",
            Quota::Site => &format!("{SITE} {of_site}"),
            Quota::Busy => {
                "as many estimates run as one installation makes at once, for all callers together"
            }
        };
        let fix: &[&str] = match quota {
            Quota::Token | Quota::Busy => &["wait for Retry-After"],
            Quota::Site => &["wait for Retry-After", "ask with a token"],
        };
        let mut problem = Problem::new(ProblemType::RateLimited, "The quota is used", detail, fix)
            .again_in(retry_after_s);
        problem.doc.quota = Some(quota);
        problem.standing = standing;
        problem
    }

    /// `429` for one more connection to the archive relay than the `most` of a site.
    pub(crate) fn connections_of_site(most: usize, retry_after_s: u32) -> Problem {
        let detail = format!("{SITE} has {most} connections to the relay, the most of one");
        let fix = &["close a connection", "wait for Retry-After"];
        let mut problem = Problem::new(
            ProblemType::RateLimited,
            "Too many connections",
            &detail,
            fix,
        )
        .again_in(retry_after_s);
        problem.doc.quota = Some(Quota::Site);
        problem
    }

    /// `429 rate-limited`, `busy`: as many estimates from one key run as one serve makes at once.
    pub(crate) fn too_many_estimates(retry_after_s: u32) -> Problem {
        Problem::rate_limited(Quota::Busy, retry_after_s, None)
    }

    /// `503 busy`: the queue of the class of the caller, or the line of its site, is full.
    pub fn busy() -> Problem {
        Problem::waits(
            "Too many requests at once",
            "too many reads run or wait before this one",
        )
    }

    /// `503 busy`: the graph of the ranking is on its way into memory, and the time of the request is over.
    pub(crate) fn reading_graph() -> Problem {
        Problem::waits(
            "The graph is being read",
            "the follow graph of the ranking is being read into memory, for every estimate until the next run",
        )
    }

    fn again_in(mut self, s: u32) -> Problem {
        self.doc.retry_after_s = Some(s);
        self
    }

    fn waits(title: &str, detail: &str) -> Problem {
        let fix = vec!["wait for Retry-After".to_owned()];
        ProblemDoc::busy(title.to_owned(), detail.to_owned(), fix).into()
    }

    /// `500 internal`: a fault of this process.
    pub(crate) fn internal() -> Problem {
        Problem::new(
            ProblemType::Internal,
            "An internal fault",
            "this process could not write its answer",
            &["read the logs of serve for this request id"],
        )
    }

    /// An error of HTTP itself, which no type of docs/spec/api.md#errors names: RFC 9457 gives it `about:blank`, a type
    /// that says no more than the status.
    pub(crate) fn http(status: StatusCode, detail: &str) -> Problem {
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

    /// The document, for a reader that made no request.
    pub fn into_doc(self) -> ProblemDoc {
        *self.doc
    }

    pub(super) fn status(&self) -> StatusCode {
        StatusCode::from_u16(self.doc.status).unwrap_or(StatusCode::INTERNAL_SERVER_ERROR)
    }

    /// The document of this problem as the answer to the request `request_id`.
    pub(crate) fn doc(&self, request_id: &str) -> ProblemDoc {
        ProblemDoc {
            request_id: Some(request_id.to_owned()),
            ..(*self.doc).clone()
        }
    }
}

impl From<ProblemDoc> for Problem {
    fn from(doc: ProblemDoc) -> Problem {
        Problem {
            doc: Box::new(doc),
            standing: None,
        }
    }
}

impl From<ReadError> for Problem {
    fn from(e: ReadError) -> Problem {
        Problem::of(&e)
    }
}

impl Problem {
    pub(crate) fn of(e: &ReadError) -> Problem {
        // The text of an engine can hold bytes of the filter or of the record: the log gets the step only.
        match e {
            ReadError::Store(e) if e.is_busy() => {}
            ReadError::Store(_) => tracing::warn!("an engine did not answer a read"),
            ReadError::Row { view, .. } => {
                tracing::warn!(view = *view, "a view gave a row outside its words");
            }
            _ => {}
        }
        e.problem().into()
    }
}

/// The problems of an operation come from its place (`openapi::placed`).
impl IntoResponses for Problem {
    fn responses() -> BTreeMap<String, RefOr<Described>> {
        BTreeMap::new()
    }
}

impl IntoResponse for Problem {
    /// The status and the headers of the type; the front layer writes the body from the extension.
    fn into_response(self) -> Response {
        let mut response = self.status().into_response();
        let headers = response.headers_mut();
        if let Some(s) = self.doc.retry_after_s {
            headers.insert(header::RETRY_AFTER, HeaderValue::from(s));
        }
        if let Some(standing) = &self.standing {
            standing.tell(headers);
        }
        if self.doc.status == StatusCode::UNAUTHORIZED.as_u16() {
            headers.insert(header::WWW_AUTHENTICATE, HeaderValue::from_static("Bearer"));
        }
        response.extensions_mut().insert(Arc::new(self));
        response
    }
}
