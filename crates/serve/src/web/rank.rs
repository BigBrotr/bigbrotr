//! The ranking (docs/spec/web.md#rank): the newest converged run and its keys by position, or the ranking from one other key.
//! A rank is the opinion of the seeds, so no position stands here without the run over it: whose seeds, of when, and over how
//! many keys.

use std::sync::Arc;

use askama::Template;
use axum::extract::{RawQuery, State};
use axum::http::StatusCode;
use axum::response::{IntoResponse, Redirect, Response};
use bigbrotr_core::doc::{
    Missing, ProblemDoc, ProblemField, ProblemType, RankDoc, RankEstimateDoc, RankOver, RankRun,
    Sought,
};
use bigbrotr_query::{MOST_ESTIMATED, RankAsk, ReadError};

use super::address::Address;
use super::blocks::{Choice, Choices, Field, Notice, Source, Title, Tone};
use super::chart::Tables;
use super::fmt::{self, To};
use super::head::{Share, Visit};
use super::html::Html;
use super::page::{Page, Place};
use super::person::Person;
use super::question;
use super::state;
use crate::http::api::authors::key;
use crate::http::api::rank::least;
use crate::http::params::{self, Params};
use crate::http::{App, Problem};

pub(super) const PATH: &str = "/rank";
const JSON: &str = "/v1/rank";
/// The keys of a page: a name can take 500 bytes of it (docs/spec/web.md#speed).
const KEYS: u16 = 50;
/// The seeds that the page names; the document has them all.
const SEEDS: usize = 20;
/// The parameters of another page of the keys.
const PAGED: [&str; 3] = ["cursor", "limit", "from"];

const FOLLOWS: u16 = 3;
/// What stands before and after the kind of the follows.
const OPINION: [&str; 2] = [
    "Personalized PageRank over the kind ",
    " follows that this installation stored, from the point of view of these seeds. It is an opinion of the seeds.",
];
const HOW: [&str; 5] = [
    "Each key gives its weight in equal parts to the keys that it follows, and a part of every weight goes back to the seeds. \
     So a key stands high when keys that are close to the seeds follow it.",
    "The rank is on a scale from 0 to 100: 100 is the largest score, and 0 a score at or under that of a key picked at random.",
    "The follow list of a key is its newest kind 3 event at the end of the insert day of the run. Mutes and reports are in no \
     rank.",
    "The ranking runs once a day, after the statistics of the day. A run that does not converge gives no rank, and the one \
     before it stays.",
    "A name is what the holder of the key wrote in its profile. Nobody checks it, and two keys can have one name.",
];

pub(super) async fn rank(
    visit: Visit,
    State(app): State<Arc<App>>,
    RawQuery(query): RawQuery,
    tables: Tables,
    mut p: Params,
) -> Result<Response, Problem> {
    let given = params::pairs(query.as_deref().unwrap_or_default())?;
    let address = Address::of(&given);
    if address.0 != given {
        // a form sends its empty field too
        return Ok(Redirect::to(&address.to(PATH, &[], &[])).into_response());
    }
    p.one("tables", params::word::<String>);
    p.apart("from", &["pubkey", "min_rank", "cursor"]);
    let from = p.one("from", key);
    let ask = RankAsk {
        pubkey: p.one("pubkey", key),
        min_rank: p.one("min_rank", least),
        as_of: None,
    };
    let page = p.page_of(1, MOST_ESTIMATED);
    let limit = if address.has("limit") {
        page.limit.min(KEYS)
    } else {
        KEYS
    };
    let base = Page {
        tables,
        ..visit.page("Ranking")
    };
    let mut shown = RankPage::new(base, &address, &app);
    if let Err(e) = p.read() {
        let ReadError::InvalidFilter { errors } = e else {
            return Err(e.into());
        };
        shown.wrong(&errors);
        return Ok(super::answer(StatusCode::BAD_REQUEST, Html::of(&shown)));
    }
    let (q, budget) = (visit.query(), visit.budget());
    let read = match from {
        Some(from) => {
            let doc = app.rank_from.estimate(q, from, limit, budget).await;
            doc.map(|doc| shown.estimate(&doc, limit))
        }
        None => {
            let doc = q.rank(&ask, limit, page.after(), budget).await;
            let doc = doc.map_err(Problem::from);
            doc.map(|doc| shown.run(&doc, limit))
        }
    };
    if let Err(problem) = read {
        let doc = problem.doc("");
        if !shown.has_none(&doc) {
            return Err(problem);
        }
        if doc.what == Some(Sought::Author) {
            // the key is not in the graph, and the run that says so stands there all the same
            let every = RankAsk::default();
            let doc = q.rank(&every, limit, None, budget).await?;
            shown.address = Address::default();
            shown.run(&doc, limit);
        }
    }
    Ok(Html::of(&shown).into_response())
}

/// A key of a list, with the name that its holder gives it.
struct Key {
    position: u32,
    rank: u8,
    person: Option<Person>,
    name: Option<String>,
    /// `3.10e-6`.
    score: String,
    /// `–` where they are not known; not in an estimate.
    followers: Option<Html>,
}

impl Key {
    fn of(pubkey: &str, name: Option<&String>) -> (Option<Person>, Option<String>) {
        (
            Person::of(pubkey, None),
            name.map(|name| fmt::visible(name)),
        )
    }
}

/// `3.10e-6`: three figures.
fn score(score: f64) -> String {
    format!("{score:.2e}")
}

/// The run that the page is of.
struct Run {
    doc: RankDoc,
    seeds: Vec<Seed>,
    /// Those that the page does not name.
    more: usize,
}

struct Seed {
    npub: String,
    name: Option<String>,
}

/// The ranking from one key.
struct Estimate {
    doc: RankEstimateDoc,
    from: Option<Person>,
}

#[derive(Template)]
#[template(path = "rank.html")]
struct RankPage {
    page: Page,
    /// The catalogue of the statistics, where this serve has it.
    index: Option<String>,
    title: Html,
    address: Address,
    notices: Vec<Html>,
    run: Option<Run>,
    estimate: Option<Estimate>,
    /// The last run and the graph over the bound, while there is no ranking.
    last: Option<RankRun>,
    over: Option<RankOver>,
    choices: Html,
    find: Html,
    from: Html,
    keys: Vec<Key>,
    /// Why the names or the followers are not there.
    unknown: Vec<Html>,
    next: Option<String>,
    /// There is a ranking to ask, or a value to correct.
    has_forms: bool,
    /// Where the assertions of the ranking go.
    nip85: Option<&'static str>,
}

impl RankPage {
    fn new(base: Page, address: &Address, app: &App) -> RankPage {
        let field = |name: &'static str, label| Field {
            id: format!("f-{name}"),
            name: name.to_owned(),
            label,
            value: address.values(name).next().unwrap_or_default().to_owned(),
            hint: "npub1…",
            is_wide: true,
            note: None,
        };
        let about = &app.installation.about;
        let nip85 = about
            .nip85
            .then_some((about.nip85_served, about.nip85_relays));
        let title = Title {
            kind: "Ranking".to_owned(),
            ..Title::default()
        };
        RankPage {
            index: base.context.to("/stats", ""),
            title: title.into(),
            find: field("pubkey", "Find a key").into(),
            from: field("from", "From another key").into(),
            address: address.clone(),
            notices: Vec::new(),
            run: None,
            estimate: None,
            last: None,
            over: None,
            choices: Html::default(),
            keys: Vec::new(),
            unknown: Vec::new(),
            next: None,
            has_forms: true,
            nip85: match nip85 {
                Some((true, true)) => Some("served, and pushed to other relays"),
                Some((true, false)) => Some("served"),
                Some((false, true)) => Some("pushed to other relays"),
                Some((false, false)) | None => None,
            },
            page: Page {
                place: Some(Place::Rank),
                method: HOW.map(fmt::said).into(),
                share: Some(Share {
                    path: PATH.to_owned(),
                    description: OPINION.join(&FOLLOWS.to_string()),
                }),
                ..base
            },
        }
    }

    /// The values that cannot be read, a sentence each.
    fn wrong(&mut self, errors: &[ProblemField]) {
        let line = |error: &ProblemField| Html::text(&fmt::visible(&error.reason));
        self.notices.push(
            Notice {
                tone: Tone::Error,
                lead: "The request has a value that cannot be read".to_owned(),
                lines: errors.iter().map(line).collect(),
                ..Notice::default()
            }
            .into(),
        );
    }

    /// Whether `problem` says that there is no rank, which is an answer of the page.
    fn has_none(&mut self, problem: &ProblemDoc) -> bool {
        let is_of = |kind: ProblemType| problem.kind == kind.uri();
        let is_none = match problem.what {
            Some(Sought::Ranking | Sought::Author) => is_of(ProblemType::NotFound),
            _ => is_of(ProblemType::RankUnavailable),
        };
        if !is_none {
            return false;
        }
        self.has_forms = problem.what == Some(Sought::Author);
        self.last = problem.last.clone().flatten();
        self.over.clone_from(&problem.over);
        // the graph over the bound has its numbers under the notice, and with no seeds the way forward says it all
        let is_said = self.over.is_some() || problem.what == Some(Sought::Ranking);
        let line = (!is_said).then(|| fmt::said(&problem.detail));
        self.notices.push(
            Notice {
                lead: match &self.over {
                    Some(_) => "The follow graph is over the memory bound".to_owned(),
                    None => problem.title.clone(),
                },
                lines: line.into_iter().collect(),
                ways: problem.fix.clone(),
                ..Notice::default()
            }
            .into(),
        );
        true
    }

    fn run(&mut self, doc: &RankDoc, limit: u16) {
        let context = &self.page.context;
        let keys = doc.items.iter().map(|item| {
            let (person, name) = Key::of(&item.pubkey, item.name.as_ref());
            Key {
                position: item.position,
                rank: item.rank,
                person,
                name,
                score: score(item.score),
                followers: Some(item.followers.map_or_else(|| Html::text("–"), fmt::number)),
            }
        });
        self.keys = keys.collect();
        let failed = doc.failed.as_deref();
        let failed = failed.map(|of| question::failure(&self.page.context, of, &doc.as_of));
        self.notices.extend(failed);
        self.notices
            .extend(question::in_doubt(&doc.missing, &doc.as_of));
        self.unknown = unknown(&doc.missing);
        self.choices = self.least().into();
        let next = doc.page.next.as_deref();
        self.next = next.map(|next| self.address.to(PATH, &[], &[("cursor", next)]));
        let json = self
            .address
            .to(JSON, &["tables"], &[("limit", &limit.to_string())]);
        let sql = format!(
            "SELECT position, rank, pubkey, score, followers\nFROM bb.rank\nWHERE run = {}\nORDER BY position\nLIMIT {limit}",
            doc.run
        );
        let is_list = self
            .address
            .0
            .iter()
            .all(|(name, _)| name == "limit" || name == "tables");
        self.page.sources = vec![Source {
            json: context.json(json),
            sql: is_list.then_some(sql),
            ..Source::new(&["bb.rank", "bb.rank_runs"], doc.page.as_of_ms)
        }];
        self.page.as_of_ms = Some(doc.page.as_of_ms);
        let key = self.address.values("pubkey").next();
        self.page.cli = Some(match (key, self.address.values("min_rank").next()) {
            (Some(key), _) => format!("bigbrotr rank {key}"),
            (None, Some(least)) => format!("bigbrotr rank --min-rank {least}"),
            (None, None) => "bigbrotr rank".to_owned(),
        });
        let seeds = doc.seeds.iter().enumerate().take(SEEDS);
        let seeds = seeds.map(|(at, npub)| Seed {
            npub: npub.clone(),
            name: doc
                .seed_names
                .get(at)
                .cloned()
                .flatten()
                .map(|name| fmt::visible(&name)),
        });
        self.run = Some(Run {
            seeds: seeds.collect(),
            more: doc.seeds.len().saturating_sub(SEEDS),
            doc: doc.clone(),
        });
    }

    fn estimate(&mut self, doc: &RankEstimateDoc, limit: u16) {
        let keys = doc.items.iter().map(|item| {
            let (person, name) = Key::of(&item.pubkey, item.name.as_ref());
            Key {
                position: item.position,
                rank: item.rank,
                person,
                name,
                score: score(item.score),
                followers: None,
            }
        });
        self.keys = keys.collect();
        self.unknown = unknown(&doc.missing);
        let json = self
            .address
            .to(JSON, &["tables"], &[("limit", &limit.to_string())]);
        let from = Person::of(&doc.from, None);
        self.page.sources = vec![Source {
            json: self.page.context.json(json),
            ..Source::new(&["bb.rank_edges"], 0)
        }];
        self.page.cli = from
            .as_ref()
            .map(|from| format!("bigbrotr rank --from {} --limit {limit}", from.npub));
        // the text of the document says how large the error is
        let meaning = serde_json::to_value(doc.meaning).ok();
        let meaning = meaning
            .as_ref()
            .and_then(|text| text.as_str())
            .map(fmt::said);
        self.page.method.splice(..0, meaning);
        self.estimate = Some(Estimate {
            from,
            doc: doc.clone(),
        });
    }

    /// The keys from a rank on.
    fn least(&self) -> Choices {
        let here = self.address.values("min_rank").next().unwrap_or_default();
        let of = [
            ("every key", ""),
            ("rank 1 or more", "1"),
            ("50 or more", "50"),
            ("90 or more", "90"),
        ];
        let of = of.map(|(text, least)| Choice {
            text: text.to_owned(),
            href: self
                .address
                .to(PATH, &["pubkey", "cursor"], &[("min_rank", least)]),
            is_here: least == here && !self.address.has("pubkey"),
        });
        Choices {
            groups: vec![("Rank", of.into())],
        }
    }

    /// `94.0 %` of the stored lists.
    fn part(&self, n: u32, whole: u32) -> Html {
        fmt::share(fmt::ratio(n.into(), whole.into()))
    }

    /// `8.7e-9`.
    fn small(&self, v: &f64) -> String {
        format!("{v:.1e}")
    }

    fn score(&self, v: &f64) -> String {
        score(*v)
    }

    fn at(&self, ms: &i64) -> Html {
        fmt::instant(*ms, To::Second)
    }

    /// The page of the keys after this one, or the first one again.
    fn first(&self) -> Option<String> {
        self.address
            .has("cursor")
            .then(|| self.address.to(PATH, &PAGED, &[]))
    }
}

/// Why the names of the keys and of the seeds and the followers are not there, a sentence each.
fn unknown(missing: &Missing) -> Vec<Html> {
    let of = [
        ("items.name", "A key with no name can have one"),
        ("seed_names", "A seed with no name can have one"),
        ("items.followers", "The followers are not known"),
    ];
    of.into_iter()
        .filter_map(|(field, what)| {
            let word = state::word(field, missing)?;
            Some(Html::text(&format!("{what}: {}.", word.label())))
        })
        .collect()
}
