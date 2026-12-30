//! What this installation is (docs/spec/web.md#about): how a number is read here, who runs it, what a relay operator can
//! do and what it collects, from `/v1/meta`.

use std::sync::Arc;

use askama::Template;
use axum::extract::State;
use bigbrotr_core::doc::{
    AccessMode, CensusSurface, CollectPeriod, CollectionOf, CollectionRole, LevelRule, MetaDoc,
    Nip85Surface, Provenance, RankSurface, SearchSurface,
};

use super::blocks::{Source, Title};
use super::fmt;
use super::head::{Share, Visit};
use super::html::Html;
use super::page::{Page, Place};
use super::relay_cells;
use super::state;
use crate::http::params::Params;
use crate::http::{App, Problem};

pub(super) const PATH: &str = "/about";
const JSON: &str = "/v1/meta";

pub(super) async fn about(
    visit: Visit,
    State(app): State<Arc<App>>,
    p: Params,
) -> Result<Html, Problem> {
    p.done()?;
    let installation = &app.installation;
    let limits = visit.limits();
    let doc = visit
        .query()
        .meta(&installation.about, limits, visit.budget());
    let doc = doc.await?;
    let base = visit.page("About this installation");
    let agent = installation.user_agent();
    Ok(Html::of(&AboutPage::new(base, &doc, agent)))
}

/// The page of the project for the operators of relays, which each connection names (docs/spec/config.md#identity).
pub(super) fn operators(agent: &str) -> Option<&str> {
    let (_, names) = agent.split_once("(+")?;
    names.split([';', ')']).next()
}

/// The target of a link to `contact`: a `nostr:` contact is text, no browser opens it.
pub(super) fn contact_href(contact: &str) -> Option<&str> {
    let mut opens = ["https:", "mailto:"].iter();
    opens.any(|s| contact.starts_with(s)).then_some(contact)
}

/// A period of provenance: the days from the first to the last, `None` while it goes on.
struct Period {
    from: String,
    to: Option<String>,
    provenance: Provenance,
}

/// A surface: its name, whether it is on, its word in the document and what that means here.
struct Surface {
    name: &'static str,
    is_on: bool,
    word: &'static str,
    means: &'static str,
}

#[derive(Template)]
#[template(path = "about.html")]
struct AboutPage<'a> {
    page: Page,
    title: Html,
    doc: &'a MetaDoc,
    agent: &'a str,
    /// The configuration of collect that holds now.
    now: Option<&'a CollectPeriod>,
    periods: Vec<Period>,
    surfaces: Vec<Surface>,
}

impl<'a> AboutPage<'a> {
    fn new(base: Page, doc: &'a MetaDoc, agent: &'a str) -> AboutPage<'a> {
        let collect = doc.collect.as_deref().unwrap_or_default();
        let json = base.context.json(JSON.to_owned());
        AboutPage {
            page: Page {
                as_of_ms: Some(doc.as_of_ms),
                place: Some(Place::About),
                sources: vec![Source {
                    json,
                    ..Source::new(&["bigbrotr.meta/1"], doc.as_of_ms)
                }],
                cli: Some("bigbrotr meta".to_owned()),
                share: Some(Share {
                    path: PATH.to_owned(),
                    description: "How to read a number here, who runs this installation, and \
                                  what a relay operator can do."
                        .to_owned(),
                }),
                ..base
            },
            title: Title {
                kind: "About this installation".to_owned(),
                ..Title::default()
            }
            .into(),
            doc,
            agent,
            now: collect.last(),
            periods: periods(collect),
            surfaces: surfaces(doc),
        }
    }

    fn is_public(&self) -> bool {
        self.doc.access_mode == AccessMode::Public
    }

    fn collects(&self) -> bool {
        self.doc.collection.roles.contains(&CollectionRole::Collect)
    }

    fn checks(&self) -> bool {
        self.doc.collection.roles.contains(&CollectionRole::Census)
    }

    fn of_registry(&self) -> bool {
        self.doc.collection.scope == CollectionOf::Registry
    }

    fn operators(&self) -> Option<&str> {
        operators(self.agent)
    }

    fn measures_from(&self) -> Option<String> {
        self.doc.vantage.as_ref().and_then(relay_cells::vantage)
    }

    fn contact_href(&self) -> Option<&str> {
        contact_href(self.doc.identity.contact.as_deref()?)
    }

    /// What is kept of each kind, in words: the encrypted kinds first, then the others and the limit of a large content,
    /// and last the kinds that no rule names.
    fn levels(&self) -> Vec<(String, String)> {
        let Some(now) = self.now else {
            return Vec::new();
        };
        let mut rules: Vec<_> = now.levels.iter().collect();
        rules.sort_by_key(|(kinds, _)| (*kinds == "default", *kinds != "encrypted"));
        let said = |(kinds, rule): (&String, &LevelRule)| match rule {
            LevelRule::Bytes(_) => (
                format!("a content above {rule}"),
                "all but the content, where people do not read the kind".to_owned(),
            ),
            LevelRule::Level(level) => {
                let of = match kinds.as_str() {
                    "default" if now.levels.len() == 1 => "every kind".to_owned(),
                    "default" => "every other kind".to_owned(),
                    one if one.bytes().all(|b| b.is_ascii_digit()) => format!("kind {one}"),
                    range if range.starts_with(|c: char| c.is_ascii_digit()) => {
                        format!("kinds {}", range.replace('-', " to "))
                    }
                    class => format!("{class} kinds"),
                };
                let kept = match (level.as_str(), kinds.as_str()) {
                    ("full", _) => "the whole event",
                    ("lean", "encrypted") => "all but the content, which is encrypted",
                    ("lean", _) => "all but the content",
                    ("meta", _) => "the id, the author, the kind, the time and a few tags",
                    _ => "nothing: it is not collected",
                };
                (of, kept.to_owned())
            }
        };
        rules.into_iter().map(said).collect()
    }

    fn milliseconds(&self) -> Html {
        fmt::limit(self.doc.limits.budget.max_time_ms)
    }

    /// `None`: the engine does not answer.
    fn version(&self, schema: &Option<u32>) -> Html {
        schema.map_or_else(|| self.unknown("not known now"), fmt::number)
    }

    fn unknown(&self, words: &str) -> Html {
        state::unknown(words)
    }
}

/// The periods with one provenance: another configuration of collect that keeps it starts none.
fn periods(collect: &[CollectPeriod]) -> Vec<Period> {
    let mut periods: Vec<Period> = Vec::new();
    for period in collect {
        let to = period.to_ms.map(fmt::day_of);
        match periods.last_mut() {
            Some(last) if last.provenance == period.provenance => last.to = to,
            _ => periods.push(Period {
                from: fmt::day_of(period.from_ms),
                to,
                provenance: period.provenance,
            }),
        }
    }
    periods
}

/// The word of the state of the ranking, and what it means, for each page that says it.
pub(super) fn rank_said(state: RankSurface) -> (&'static str, &'static str) {
    match state {
        RankSurface::NoSeeds => ("no_seeds", "no ranking: no seeds"),
        RankSurface::Unknown => (
            "unknown",
            "not known yet: maintain has not read the runs of the ranking",
        ),
        RankSurface::NoConvergedRun => ("no_converged_run", "no ranking yet: no run has converged"),
        RankSurface::Failed => (
            "failed",
            "no ranking: the count of it failed, and it is tried again",
        ),
        RankSurface::OverTheMemoryBound => (
            "over_memory_bound",
            "no ranking: the graph needs more memory than this machine gives it",
        ),
        RankSurface::ComputedAnew => (
            "computed_anew",
            "computed anew, back some minutes after the statistics are complete",
        ),
        RankSurface::Ready => ("ready", "a ranking can be read"),
    }
}

fn surfaces(doc: &MetaDoc) -> Vec<Surface> {
    let s = &doc.surfaces;
    let surface = |name, is_on, word, means| Surface {
        name,
        is_on,
        word,
        means,
    };
    let flag = |name, is_on: bool, on, off| {
        let word = if is_on { "true" } else { "false" };
        surface(name, is_on, word, if is_on { on } else { off })
    };
    vec![
        flag("api", s.api, "the HTTP API at /v1", "no HTTP API"),
        flag("web", s.web, "these pages", "no pages"),
        match s.census {
            CensusSurface::Full => surface(
                "census",
                true,
                "full",
                "health, checks and documents of the relays are measured",
            ),
            CensusSurface::Off => surface(
                "census",
                false,
                "off",
                "no relay is checked, so this installation measures no health",
            ),
        },
        flag(
            "geo",
            s.geo,
            "the country of each address and the name of its network, from the database of the operator",
            "no database, so no country of an address and no name of its network",
        ),
        flag(
            "relay",
            s.relay,
            "a Nostr client can read the record",
            "no Nostr client can read the record",
        ),
        match s.search {
            SearchSurface::Disabled => surface("search", false, "disabled", "no text index"),
            SearchSurface::Building => surface(
                "search",
                false,
                "building",
                "the text index is not complete yet",
            ),
            SearchSurface::Ready => surface("search", true, "ready", "the content can be searched"),
        },
        flag(
            "nip66",
            s.nip66,
            "the census signs its measures as events",
            "NIP-66 publication off",
        ),
        match s.nip85 {
            Nip85Surface::Off => surface("nip85", false, "off", "NIP-85 publication off"),
            Nip85Surface::Served => surface(
                "nip85",
                true,
                "served",
                "the relay interface has the assertions",
            ),
            Nip85Surface::Pushed => {
                surface("nip85", true, "pushed", "the assertions go to other relays")
            }
            Nip85Surface::ServedAndPushed => surface(
                "nip85",
                true,
                "served_and_pushed",
                "the relay interface has the assertions, and they go to other relays",
            ),
        },
        {
            let (word, means) = rank_said(s.rank);
            surface("rank", s.rank == RankSurface::Ready, word, means)
        },
    ]
}

#[cfg(test)]
mod tests {
    use bigbrotr_core::doc::{CollectionScope, IdentityWords, ImportRun};
    use serde_json::Value;

    use super::*;

    const DOC: &str = include_str!("../../../core/tests/golden/meta-1.json");
    const AGENT: &str = "bigbrotr/0.6.0 (+https://bigbrotr.com/operators; mailto:ops@example.org)";

    fn golden() -> MetaDoc {
        serde_json::from_str(DOC).unwrap()
    }

    /// The text of the part `id` of the page of `doc`, with one space for each run of white space.
    fn part(doc: &MetaDoc, id: &str) -> String {
        let html = Html::of(&AboutPage::new(Page::default(), doc, AGENT)).to_string();
        let mark = format!("id=\"{id}\"");
        let start = html.find(&mark).unwrap_or_else(|| panic!("no part {id}"));
        let section = &html[start..];
        let end = section.find("</section>").unwrap();
        let mut text = String::new();
        let mut is_tag = true;
        for c in section[..end].chars() {
            match c {
                '<' => is_tag = true,
                '>' => is_tag = false,
                c if !is_tag => text.push(c),
                _ => {}
            }
        }
        let words: Vec<&str> = text.split_whitespace().collect();
        words
            .join(" ")
            .replace("&nbsp;", " ")
            .replace("&#34;", "\"")
    }

    #[track_caller]
    fn says(doc: &MetaDoc, id: &str, all: &[&str]) {
        let text = part(doc, id);
        for words in all {
            assert!(text.contains(words), "{id}: {words}: {text}");
        }
    }

    // Property: the page begins with how to read a number, with one line for each word that every page uses, and what is
    // closed is under one summary. Source of truth: docs/spec/web.md#about.
    #[test]
    fn a_reader_who_has_just_come_reads_the_words_first() {
        let doc = golden();
        let html = Html::of(&AboutPage::new(Page::default(), &doc, AGENT)).to_string();
        let ids = [
            "numbers",
            "who",
            "operators",
            "collects",
            "reuse",
            "surfaces",
        ];
        let at = ids.map(|id| html.find(&format!("id=\"{id}\"")).unwrap());
        assert!(at.is_sorted(), "{at:?}");
        let words = [
            "collected",
            "seen",
            "covered",
            "low coverage",
            "audit",
            "absent",
            "unknown",
            "kind",
            "family",
            "key",
        ];
        let part = part(&doc, "numbers");
        let at = words.map(|word| {
            part.find(&format!(" {word}: "))
                .unwrap_or_else(|| panic!("{word}: {part}"))
        });
        assert!(at.is_sorted(), "{at:?}");
        let fold = html.find("<summary><h2>Surfaces and limits</h2></summary>");
        assert!(fold.is_some_and(|fold| html[..fold].ends_with("<details>")));
    }

    // Property (`web::about_page`): each field of `bigbrotr.meta/1` is on the page in its part, and each surface that is
    // off is named with its state. Source of truth: the document of the core, its values written by hand.
    #[test]
    fn each_field_is_in_its_part() {
        let mut doc = golden();
        says(
            &doc,
            "who",
            &[
                "Example Observatory",
                "ops@example.org",
                "npub12tezvedxpsfd9zgctk2sa6ypxcy3vmmtzy730rtvplfeq8lj8xssnchqsj",
                "AS 24940, area u0, IPv4 and IPv6",
                "public",
            ],
        );
        says(
            &doc,
            "scope",
            &[
                "every active relay that it knows of",
                "clearnet",
                "it collects events and it checks relays",
                "every event that a relay gives",
                "2026-01-02 to 2026-12-09",
                "2026-01 to 2026-11",
            ],
        );
        says(
            &doc,
            "levels",
            &[
                "encrypted kinds all but the content, which is encrypted",
                "kinds 20000 to 29999 nothing: it is not collected",
                "every other kind the whole event",
            ],
        );
        says(&doc, "provenance", &["2026-01-02 now yes"]);
        says(&doc, "imports", &["1 export:staging 2027-01-12"]);
        says(&doc, "operators", &[AGENT, "CLOSED rate-limited:"]);
        says(
            &doc,
            "surface-list",
            &[
                "api on",
                "web on",
                "census on",
                "geo off",
                "(false)",
                "relay off",
                "search off",
                "(disabled)",
                "nip66 off",
                "nip85 off",
                "rank off",
                "(no_seeds)",
            ],
        );
        says(
            &doc,
            "state",
            &[
                "version 0.6.0 · commit 3f9c2ab",
                "ClickHouse 9, PostgreSQL 6",
                "complete to 2026-12-09",
                "disabled",
                "20 M rows read · 5 s",
                "200 M rows read a minute · 4 requests at once",
                "100 items, at most 500",
                "1,000 values",
                "65,536 B",
            ],
        );
        doc.surfaces.search = SearchSurface::Building;
        doc.search_progress = Some(41);
        says(&doc, "state", &["building: 41 %"]);
    }

    // Property: an installation that only checks relays says that it collects no event, one that holds imported data
    // that it asks no relay, and with no `[identity]` there is no line of a name or a contact. Source of truth: the
    // values set here.
    #[test]
    fn a_monitor_collects_no_event() {
        let mut doc = golden();
        doc.identity = IdentityWords {
            name: None,
            contact: None,
        };
        doc.source.name = None;
        doc.collection = CollectionScope {
            roles: vec![CollectionRole::Census],
            scope: CollectionOf::List,
            relays: Some(1482),
        };
        says(
            &doc,
            "scope",
            &[
                "1,482 relays of a list",
                "it checks relays and collects no event",
            ],
        );
        let who = part(&doc, "who");
        for words in ["contact", "the operator gives"] {
            assert!(!who.contains(words), "{who}");
        }
        let operators = part(&doc, "operators");
        assert!(!operators.contains("contact"), "{operators}");
        assert!(!operators.contains("live subscription"), "{operators}");

        doc.collection.roles = Vec::new();
        says(&doc, "scope", &["it asks no relay"]);
        assert!(!part(&doc, "operators").contains("it checks"));
    }

    // Property: a period of provenance is one row whatever else of the configuration changed in it, and a time that is
    // not recorded says so; what ClickHouse holds is unknown while it does not answer, never none. Source of truth: by
    // hand.
    #[test]
    fn provenance_and_a_record_that_does_not_answer() {
        let mut doc = golden();
        let one = doc.collect.clone().unwrap().remove(0);
        let day = 86_400_000;
        let period = |from: i64, to: Option<i64>, provenance| CollectPeriod {
            from_ms: one.from_ms + from * day,
            to_ms: to.map(|to| one.from_ms + to * day),
            provenance,
            ..one.clone()
        };
        doc.collect = Some(vec![
            period(0, Some(3), Provenance::All),
            period(3, Some(9), Provenance::All),
            period(9, Some(20), Provenance::Off),
            period(20, None, Provenance::All),
        ]);
        says(
            &doc,
            "provenance",
            &[
                "2026-01-02 2026-01-11 yes",
                "2026-01-11 to 2026-01-22: not recorded",
                "2026-01-22 now yes",
            ],
        );
        doc.imports = Some(Vec::<ImportRun>::new());
        says(&doc, "imports", &["No import"]);

        let now = doc.collect.as_mut().unwrap().last_mut().unwrap();
        now.levels
            .insert("content_max".to_owned(), LevelRule::Bytes(16_384));
        let row =
            "a content above 16,384 bytes all but the content, where people do not read the kind";
        says(&doc, "levels", &[row]);

        let mut down: Value = serde_json::from_str(DOC).unwrap();
        for field in ["collect", "record", "imports", "statistics"] {
            down[field] = Value::Null;
        }
        let down: MetaDoc = serde_json::from_value(down).unwrap();
        for id in ["scope", "levels", "provenance", "imports", "state"] {
            says(&down, id, &["not known now"]);
        }
    }
}
