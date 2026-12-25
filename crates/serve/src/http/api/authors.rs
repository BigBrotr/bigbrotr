//! One author (docs/spec/api.md#res-author).

use axum::extract::Path;
use bigbrotr_core::PubKey;
use bigbrotr_core::doc::AuthorDoc;
use bigbrotr_core::nip19::{AUTHOR_FORMS, Input, decode};

use super::Answer;
use super::given::Author;
use crate::http::params::{self, Params};
use crate::http::{Caller, Document, Routes};

pub(super) fn routes(routes: Routes) -> Routes {
    routes.public(__path_author, author)
}

/// One author: the profile, the counts per kind, the relays and the events per month
#[utoipa::path(get, path = "/v1/authors/{pubkey}", params(Author))]
async fn author(caller: Caller, Path(pubkey): Path<String>, p: Params) -> Answer<AuthorDoc> {
    p.done()?;
    let pubkey = params::part("pubkey", &pubkey, key)?;
    let doc = caller.query().author(&pubkey, caller.budget()).await?;
    Ok(Document(doc))
}

/// A key in any form of docs/spec/api.md#conventions.
pub(crate) fn key(text: &str) -> Result<PubKey, String> {
    match decode(text) {
        Ok(Input::Author(key)) => Ok(key),
        // 64 hex characters are an event or an author: the route says which.
        Ok(Input::Hex(id)) => Ok(PubKey(id.0)),
        Ok(Input::Event(_) | Input::Address(_)) => Err("an event, not an author".to_owned()),
        Err(bad) => Err(bad.words(text, AUTHOR_FORMS)),
    }
}
