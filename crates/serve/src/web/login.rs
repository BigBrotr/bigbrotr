//! `/login` and `/logout` (docs/spec/web.md#access): a token becomes a session cookie, so it leaves the address bar.

use std::sync::Arc;
use std::time::SystemTime;

use askama::Template;
use axum::Extension;
use axum::body::Bytes;
use axum::extract::{RawQuery, State};
use axum::http::{HeaderValue, StatusCode, header};
use axum::response::{IntoResponse, Response};
use bigbrotr_core::unix_ms;

use super::blocks::Title;
use super::fmt;
use super::head::Context;
use super::html::Html;
use super::page::{Page, Reader};
use crate::access::{SESSION_S, end_session};
use crate::http::{App, Client, Problem, params};

pub(super) const PATH: &str = "/login";

#[derive(Template)]
#[template(path = "login.html")]
struct LoginPage {
    page: Page,
    title: Html,
    /// The token of the request opens nothing.
    refused: bool,
    /// The life of a session.
    hours: String,
}

/// `GET /login`: the form, or with `token=` (the link of `bigbrotr open`) the session.
pub(super) async fn form(
    State(app): State<Arc<App>>,
    context: Context,
    Extension(client): Extension<Client>,
    RawQuery(query): RawQuery,
) -> Result<Response, Problem> {
    let secret = token(query.as_deref().unwrap_or_default())?;
    match secret {
        Some(secret) => open(&app, context, client, &secret),
        None => {
            let kept = HeaderValue::from_static("no-store");
            Ok(([(header::CACHE_CONTROL, kept)], page(context, false)).into_response())
        }
    }
}

/// `POST /login`: the form with its token.
pub(super) async fn log_in(
    State(app): State<Arc<App>>,
    context: Context,
    Extension(client): Extension<Client>,
    body: Bytes,
) -> Result<Response, Problem> {
    // Bytes that are no text are no token.
    let form = std::str::from_utf8(&body).unwrap_or_default();
    let secret = token(form)?.unwrap_or_default();
    open(&app, context, client, &secret)
}

/// `POST /logout`. Without a session it ends none: a form on another site sends no cookie, so it logs nobody out.
pub(super) async fn log_out(
    Extension(context): Extension<Context>,
    Extension(client): Extension<Client>,
) -> Response {
    let mut response = home();
    if matches!(context.reader, Reader::Token { .. }) {
        response
            .headers_mut()
            .insert(header::SET_COOKIE, end_session(client.is_https));
    }
    response
}

/// The value of `token` in the pairs of a form; a paste brings the spaces around it.
fn token(form: &str) -> Result<Option<String>, Problem> {
    let mut pairs = params::pairs(form)?.into_iter();
    let secret = pairs.find(|(name, _)| name == "token");
    Ok(secret.map(|(_, value)| value.trim().to_owned()))
}

/// The session of the token `secret`, or the form again. The way on is always the home: a target from the request
/// would send the reader wherever a link says. An address has a few tries a minute, right ones too.
fn open(app: &App, context: Context, client: Client, secret: &str) -> Result<Response, Problem> {
    app.try_login(client.address)?;
    let Some(token) = app.access.token(secret.as_bytes()) else {
        let mut response = super::answer(StatusCode::UNAUTHORIZED, page(context, true));
        response
            .headers_mut()
            .insert(header::WWW_AUTHENTICATE, HeaderValue::from_static("Bearer"));
        return Ok(response);
    };
    let now_s = u64::try_from(unix_ms(SystemTime::now()) / 1000).unwrap_or_default();
    let mut response = home();
    let session = app.access.open_session(&token, now_s, client.is_https);
    response.headers_mut().insert(header::SET_COOKIE, session);
    Ok(response)
}

fn home() -> Response {
    let to = HeaderValue::from_static("/");
    (StatusCode::SEE_OTHER, [(header::LOCATION, to)]).into_response()
}

fn page(context: Context, refused: bool) -> Html {
    Html::of(&LoginPage {
        page: Page {
            title: "Operator login".to_owned(),
            context,
            ..Page::default()
        },
        title: Title {
            kind: "Operator login".to_owned(),
            ..Title::default()
        }
        .into(),
        refused,
        hours: (SESSION_S / 3600).to_string(),
    })
}
