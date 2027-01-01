//! What a reader looks for by words: the one thing that they name, or the relays, kinds and hashtags that have them in their
//! name, and the events that have them in their text.

use bigbrotr_core::doc::Sought;
use bigbrotr_core::filter::Filter;
use bigbrotr_core::nip19::{self, Input};
use bigbrotr_core::{PubKey, clock};
use bigbrotr_pages::filter::Asked;
use bigbrotr_pages::list::List;
use bigbrotr_pages::search::Search;
use bigbrotr_pages::shape::{Count, Counts, EVENTS, PUBKEYS, Thing, Value};
use bigbrotr_pages::things::{KindInfo, Names};
use bigbrotr_pages::to::{Place, To};

use crate::lists::{Found, Page};
use crate::reader::{Reader, whole};
use crate::relay::standing::seconds;
use crate::stored::{Kept, Mark};
use crate::words::{Named, kinds_with};
use crate::{Budget, Query, ReadError, RowCount};

/// So many rows stand of each.
const FIRST: usize = 10;

impl Query {
    pub async fn search(&self, text: &str, budget: Budget) -> Result<Search, ReadError> {
        let read = Box::pin(self.search_in(text, budget));
        RowCount::measured(budget.max_rows_to_read, read).await.0
    }

    async fn search_in(&self, text: &str, budget: Budget) -> Result<Search, ReadError> {
        let mut answer = Search {
            as_of: seconds(clock::now_ms()),
            asked: text.trim().to_owned(),
            was_secret_key: false,
            opens: None,
            form: None,
            not_kept_before: None,
            names: Names::new(),
            pubkeys: None,
            relays: None,
            kinds: None,
            hashtags: None,
            events: None,
        };
        let none = || Some(Counts::first(vec![], vec![], 0));
        let nothing = |answer: &mut Search| {
            (answer.pubkeys, answer.relays, answer.kinds) = (none(), none(), none());
            answer.hashtags = none();
            answer.events = Some(List {
                approximate: false,
                total: Some(0),
                first: 1,
                rows: Vec::new(),
                next: None,
            });
        };
        let form = match Named::of(text) {
            Named::Nothing => {
                nothing(&mut answer);
                return Ok(answer);
            }
            Named::Secret => {
                nothing(&mut answer);
                answer.was_secret_key = true;
                answer.asked = String::new();
                return Ok(answer);
            }
            Named::Kind(kind) => {
                answer.opens = Some(Place::Kind(kind.0).into());
                return Ok(answer);
            }
            Named::Hashtag(tag) => {
                answer.opens = Some(Place::TagValue("t".to_owned(), tag).into());
                return Ok(answer);
            }
            Named::Event(input) => {
                answer.opens = self.place_of(&input, budget).await?;
                "event"
            }
            Named::Pubkey(key) => {
                answer.opens = self.place_of(&Input::Author(key), budget).await?;
                "pubkey"
            }
            Named::Id(id) => {
                let event = self.place_of(&Input::Event(id), budget).await?;
                answer.opens = match event {
                    Some(event) => Some(event),
                    None => self.place_of(&Input::Author(PubKey(id.0)), budget).await?,
                };
                "event"
            }
            Named::Relay(urls) => {
                let db = Reader::new(self, Sought::Relay, budget);
                // who may not see a secret path does not learn either that it is known here
                let urls = urls.iter();
                for url in urls.filter(|url| !(self.hides_paths && url.secret_path())) {
                    let found = self.main_of(url.as_str(), clock::now_ms(), db).await?;
                    if found.is_some() {
                        answer.opens = Some(Place::Relay(url.as_str().to_owned()).into());
                        break;
                    }
                }
                "relay"
            }
            Named::Words => {
                self.by_name(&mut answer, budget).await?;
                return Ok(answer);
            }
        };
        if answer.opens.is_none() {
            nothing(&mut answer);
            answer.form = Some(form);
            if form == "relay" {
                // a part of the address can be that of another relay
                answer.relays = self.relays_named(&answer.asked, budget).await;
            } else {
                answer.not_kept_before = self.not_kept(&Filter::default()).await?.before;
            }
        }
        Ok(answer)
    }

    /// Where `input` stands, when the record has it.
    async fn place_of(&self, input: &Input, budget: Budget) -> Result<Option<To>, ReadError> {
        let db = Reader::new(self, Sought::Event, budget);
        let found = match input {
            Input::Author(key) => {
                let by_it = Filter {
                    authors: vec![*key],
                    ..Filter::default()
                };
                let one = Page {
                    after: None,
                    limit: 1,
                    bytes: u64::MAX,
                };
                let found: Found<Mark> = Box::pin(db.list(&by_it, Kept::Any, one)).await?;
                let has_one = !found.events.is_empty();
                return Ok(has_one.then(|| Place::Pubkey(hex::encode(key.0)).into()));
            }
            Input::Event(id) | Input::Hex(id) => {
                let found = db.by_id(id).await;
                found.map(|event| Place::Event(hex::encode(event.id.0)))
            }
            Input::Address(_) => {
                let newest = db.named(input).await;
                newest.map(|_| Place::Event(nip19::encode(input)))
            }
        };
        match found {
            Ok(place) => Ok(Some(place.into())),
            Err(ReadError::NotFound { .. } | ReadError::NotKept { .. }) => Ok(None),
            Err(e) => Err(e),
        }
    }

    async fn by_name(&self, answer: &mut Search, budget: Budget) -> Result<(), ReadError> {
        let db = Reader::new(self, Sought::Event, budget);
        answer.relays = self.relays_named(&answer.asked, budget).await;
        answer.pubkeys = self.pubkeys_called(answer, budget).await;
        let of = Filter {
            words: Some(answer.asked.clone()),
            ..Filter::default()
        };
        let found = self.newest_events(&of, FIRST, &mut answer.names, db).await;
        answer.not_kept_before = found.as_ref().and_then(|found| found.not_kept_before);
        answer.events = found.map(|found| found.list);
        let kinds = kinds_with(&answer.asked);
        let row = |kind: &u16| {
            let info = KindInfo::of(*kind);
            let nip = Value::Thing(Thing::Nip(info.nip.into()));
            (Thing::Kind(*kind), vec![nip])
        };
        let rows = kinds.iter().take(FIRST).map(row).collect();
        let nip = Count::new("nip", "NIP");
        answer.kinds = Some(Counts::first(vec![nip], rows, whole(kinds.len())));
        if let Some(night) = db.part(Reader::night).await.flatten() {
            let text = answer.asked.as_str();
            let found = db.part(|db| night.values_with("t", text, FIRST, db)).await;
            answer.hashtags = found.map(|(rows, total)| {
                let row = |(value, n): (String, u64)| {
                    (Thing::Value("t".to_owned(), value), vec![n.into()])
                };
                let count = PUBKEYS.note("30 days");
                Counts::first(vec![count], rows.into_iter().map(row).collect(), total)
            });
        }
        Ok(())
    }

    /// The pubkeys with the words in their name, the most followers first; their names stand in `answer` then.
    async fn pubkeys_called(&self, answer: &mut Search, budget: Budget) -> Option<Counts> {
        let asked = Asked(vec![("name", answer.asked.clone())]);
        let limit = u16::try_from(FIRST).unwrap_or(u16::MAX);
        let found = Box::pin(self.pubkeys(asked, limit, budget)).await.ok()?;
        answer.names.extend(found.names);
        let list = found.pubkeys?;
        let rows = list.rows.into_iter().map(|one| {
            let values = [one.followers, one.events].map(|n| n.map_or(Value::NoData, Value::from));
            (Thing::Pubkey(one.pubkey), values.to_vec())
        });
        let columns = vec![Count::new("followers", "Followers"), EVENTS];
        Some(Counts::first(columns, rows.collect(), list.total))
    }

    /// The relays with `text` in their name or URL; `None` when they could not be read.
    async fn relays_named(&self, text: &str, budget: Budget) -> Option<Counts> {
        let asked = Asked(vec![("name", text.to_owned())]);
        let limit = u16::try_from(FIRST).unwrap_or(u16::MAX);
        let found = Box::pin(self.all_relays(asked, limit, budget)).await;
        let found = found.ok()?.relays;
        let rows = found.rows.into_iter().map(|one| {
            let values = vec![
                one.events.map_or(Value::NoData, Value::from),
                Value::Standing(one.now),
            ];
            (Thing::Relay(one.relay), values)
        });
        let columns = vec![EVENTS, Count::new("state", "Now")];
        Some(Counts::first(columns, rows.collect(), found.total))
    }
}
