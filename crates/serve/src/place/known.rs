//! The places for a reader without HTTP: the terminal. What a command takes, its sections and its answer come from the
//! same `Served` as the page and `/v1`, so no command of a place is written by hand.

use std::pin::Pin;

use axum::routing::get;
use bigbrotr_pages::lists;
use bigbrotr_pages::text;

use super::{By, Screen, Served, answer_page, parameters, says};
use crate::http::params::{self, Params};
use crate::http::{App, Pages, Problem, Routes};

/// A section of a page: its id, and the list of the answer that stands in it, empty for none.
pub type Section = (&'static str, &'static str);

/// One place.
pub struct Known {
    /// `/event/{id}/relays`, and behind `/v1` the same.
    pub address: &'static str,
    pub says: &'static str,
    /// Each name in the address, with what it is.
    pub names: &'static [(&'static str, &'static str)],
    /// The parameters that a command takes as words, in this order.
    pub words: &'static [&'static str],
    pub sections: &'static [Section],
    /// `Served::OF_A_FILTER`.
    pub of_a_filter: &'static [&'static str],
    /// Each parameter, with what it does.
    pub parameters: fn() -> Vec<(String, String)>,
    pub(super) page: fn(Pages) -> Pages,
    pub(super) data: fn(Routes) -> Routes,
    ask: for<'a> fn(&'a App, &'a Asked) -> Asking<'a>,
}

type Asking<'a> = Pin<Box<dyn Future<Output = Result<Said, Problem>> + Send + 'a>>;

/// A question to a place.
#[derive(Clone, Debug)]
pub struct Asked {
    pub names: Vec<String>,
    pub parameters: Vec<(String, String)>,
    /// A whole filter of NIP-01, as its JSON.
    pub filter: Option<String>,
    /// This section alone.
    pub section: Option<Section>,
    pub form: Form,
    /// The address of the installation, for what it says of its own relay.
    pub origin: Option<String>,
}

#[derive(Clone, Copy, Debug)]
pub enum Form {
    Screen(Screen),
    /// The rows of the section, to go on under those of the screen before.
    More(Screen),
    /// As `/v1` has it: the whole answer, or the list of the section.
    Json,
    /// Each row of the list of the section as JSON, one a line.
    Lines,
    /// The rows of the list of the section, with this sign between the cells.
    Rows(char),
}

pub struct Said {
    pub text: String,
    /// Whether the list of the section has a row.
    pub has_rows: bool,
    /// What to give as `after` for the rows behind these.
    pub next: Option<String>,
    /// The address of the place that a page opens instead: a search for the one thing that the words name.
    pub goes: Option<String>,
}

impl Known {
    pub(super) fn of<P: Served>() -> Known {
        Known {
            address: P::DATA,
            says: P::SAYS,
            names: P::NAMES,
            words: P::WORDS,
            sections: P::SECTIONS,
            of_a_filter: P::OF_A_FILTER,
            parameters: || {
                let names = parameters::<P>().into_iter();
                let names = names.filter(|name| !["format", "list"].contains(&name.as_str()));
                names.map(|name| (name.clone(), says::<P>(&name))).collect()
            },
            page: |pages| pages.public(P::PATH, get(answer_page::<P>)),
            data: |routes| routes.place::<P>(),
            ask: |app, asked| Box::pin(ask::<P>(app, asked)),
        }
    }

    /// The names of this place in `address`, `/relay/wss/nos.lol`; `None` when that is another place.
    pub fn names_in(&self, address: &str) -> Option<Vec<String>> {
        // in a path a plus is a plus
        let address = address.replace('+', "%2B");
        let (mut words, mut names) = (address.split('/'), Vec::new());
        for part in self.address.split('/') {
            let word = words.next()?;
            if part.starts_with("{*") {
                let rest = words
                    .by_ref()
                    .fold(word.to_owned(), |all, word| all + "/" + word);
                names.push(params::decode(&rest)?);
            } else if part.starts_with('{') {
                names.push(params::decode(word)?);
            } else if part != word {
                return None;
            }
        }
        words.next().is_none().then_some(names)
    }

    /// The answer for the operator, who reads the record with no limit but the one of a request.
    pub async fn ask(&self, app: &App, asked: &Asked) -> Result<Said, Problem> {
        (self.ask)(app, asked).await
    }
}

async fn ask<P: Served>(app: &App, asked: &Asked) -> Result<Said, Problem> {
    let word = P::DATA
        .split('/')
        .rfind(|word| !word.starts_with('{'))
        .unwrap_or_default();
    let own = P::SECTIONS.iter().find(|(id, _)| *id == word);
    // the section with the list that goes on: with none asked, the one that has the word of the place
    let (id, list) = asked.section.or(own.copied()).unwrap_or_default();
    let list = lists::find::<P::Answer>(list);
    let filter = asked.filter.clone().map(String::into_bytes);
    let mut p = Params::given(asked.parameters.clone()).with_filter(filter);
    let question = P::asked(
        &asked.names,
        list.as_ref()
            .filter(|_| asked.section.is_some())
            .map(|(name, _)| name.clone()),
        &mut p,
    );
    p.done()?;
    let question = question?;
    let caller = app.operator();
    let by = By {
        app,
        caller: &caller,
        origin: asked.origin.as_deref(),
    };
    let answer = P::answer(by, &question).await?;
    let page = P::page(&answer, &question);
    // the page says what stands in the section now: the events, or how many they are
    let now = page.sections().find(|section| section.id == id);
    let now = now.and_then(|section| lists::find::<P::Answer>(&section.list));
    let list = now.or(list);
    let failed = |_| Problem::internal();
    let alone = match &list {
        Some((name, _)) => Some((lists::json(&answer, name).map_err(failed)?, name)),
        None => None,
    };
    let next = alone
        .as_ref()
        .and_then(|(json, name)| json[name.as_str()]["next"].as_str());
    let next = next.map(str::to_owned);
    let rows = alone
        .as_ref()
        .map(|(json, name)| lists::rows(&json[name.as_str()]));
    let rows = || rows.clone().into_iter().flatten();
    let text = match (asked.form, &list) {
        // one line for the next program: a client, or a check of the signature
        (Form::Screen(_) | Form::Json, _) if id == "signed" => {
            let reason = "this installation has no whole signed event here";
            let signed = P::signed(&answer).ok_or_else(|| params::refused("signed", reason))?;
            signed.to_string() + "\n"
        }
        (Form::Screen(screen), _) => {
            // rows that go on stand last
            let goes_on = screen.all && next.is_some();
            let only = (asked.section.is_some() || goes_on).then_some(id);
            let nothing = || Problem::no_route("its page does not have this section");
            text::page(&page, &screen, only).ok_or_else(nothing)?
        }
        (Form::More(screen), _) => text::rows(&page, &screen, id),
        (Form::Lines, _) => rows().map(|row| row.to_string() + "\n").collect(),
        (Form::Json, _) => {
            let json = match &alone {
                Some((list, _)) if asked.section.is_some() => serde_json::to_string(list),
                _ => serde_json::to_string(&answer),
            };
            json.map_err(failed)? + "\n"
        }
        (Form::Rows(separator), Some(list)) => {
            lists::file(&answer, list, separator).map_err(failed)?
        }
        (Form::Rows(_), None) => {
            let lists: Vec<&str> = P::SECTIONS
                .iter()
                .filter(|(_, list)| !list.is_empty())
                .map(|(id, _)| *id)
                .collect();
            let reason = format!("a file has one list: add --{}", lists.join(" or --"));
            Err(params::refused("csv", &reason))?
        }
    };
    Ok(Said {
        text,
        has_rows: rows().next().is_some(),
        next,
        goes: P::goes(&answer),
    })
}

#[cfg(test)]
mod tests {
    use crate::place::all;

    /// The place of an address that a page links to, with its names as a person types them.
    #[test]
    fn an_address_names_one_place() {
        let of = |address: &str| {
            let found = all();
            let mut found = found
                .iter()
                .filter_map(|known| Some((known.address, known.names_in(address)?)));
            (found.next(), found.next())
        };
        for (address, place, names) in [
            ("/kind/1", "/kind/{kind}", vec!["1"]),
            (
                "/relay/wss/nos.lol/a+b",
                "/relay/{*url}",
                vec!["wss/nos.lol/a+b"],
            ),
            (
                "/tag/t/last%20ferry",
                "/tag/{name}/{value}",
                vec!["t", "last ferry"],
            ),
            ("/tags", "/tags", vec![]),
        ] {
            let names = names.into_iter().map(str::to_owned).collect();
            assert_eq!(of(address), (Some((place, names)), None), "{address}");
        }
        assert_eq!(of("/nowhere"), (None, None));
    }
}
