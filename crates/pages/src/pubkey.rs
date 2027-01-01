//! One pubkey: who signs with it says so in its user metadata; what it signed, and on which relays that is.

use bigbrotr_core::num;
use schemars::JsonSchema;
use serde::Serialize;

use crate::events::{self, Latest};
use crate::filter::{Asked, Choice, choice, main};
use crate::list::List;
use crate::page::groups;
use crate::page::{
    AsOf, Cell, Column, Fact, Line, Message, Page, Part, Role, Section, Sign, Table, Text, Where,
    code, no_data, pairs, quiet, text,
};
use crate::say;
use crate::shape::{At, Counts, Hours, OverTime, Signed, State, over_time};
use crate::things::{self, Names, Standing, npub, relay, standing};
use crate::to::{Place, To};

/// The answer of `/v1/pubkey/KEY`. `null` is "no data", an empty list is "none".
#[derive(Clone, Debug, Serialize, JsonSchema)]
pub struct Pubkey {
    pub as_of: u64,
    /// Hex.
    pub pubkey: String,
    /// Its newest user metadata (kind 0); `null` when none was found.
    pub metadata: Option<Metadata>,
    /// The names of the other pubkeys of this answer.
    pub names: Names,
    /// The time written in its first and in its last event.
    pub first_event: Option<u64>,
    pub last_event: Option<u64>,
    pub events: Option<u64>,
    /// How much of its events each relay has, always in the same order.
    #[serde(serialize_with = "crate::shape::numbers")]
    #[schemars(with = "Option<std::collections::BTreeMap<Share, u64>>")]
    pub on_relays: Option<Vec<Share>>,
    pub on_one_relay_only: Option<u64>,
    pub on_no_relay: Option<u64>,
    pub copies_per_event: Option<f64>,
    pub relay_list: Option<RelayList>,
    /// The relays that have its events; those of its relay list first.
    pub relays: Option<List<OnRelay>>,
    pub latest: Option<Latest>,
    pub over_time: Option<OverTime>,
    pub hours: Option<Hours>,
    pub kinds: Option<Counts>,
    pub hashtags: Option<Counts>,
    pub clients: Option<Counts>,
    pub traffic: Option<Traffic>,
    /// Its events by the number of relays that have them.
    pub copies: Option<Counts>,
    pub followers: Option<Followers>,
    pub follows: Option<Follows>,
    /// Its events that have versions: kind, how many, the newest.
    pub versions: Option<Counts>,
    pub deletion_requests: Option<DeletionRequests>,
    /// Its requests to vanish (NIP-62), the newest first.
    pub vanish_requests: Option<Vec<Vanish>>,
    pub rank: Option<Rank>,
    pub signed: Option<Signed>,
}

#[derive(Clone, Debug, Default, Serialize, JsonSchema)]
pub struct Metadata {
    pub name: Option<String>,
    pub about: Option<String>,
    /// As it is stated: this installation does not ask the domain.
    pub nip05: Option<String>,
    pub picture: Option<String>,
    pub website: Option<String>,
    /// Where zaps go (lud16).
    pub lightning_address: Option<String>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Serialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum Share {
    Over90,
    APart,
    NoLongerFound,
    NotFound,
    NotChecked,
}

impl State for Share {
    const ALL: &'static [Share] = &[
        Share::Over90,
        Share::APart,
        Share::NoLongerFound,
        Share::NotFound,
        Share::NotChecked,
    ];
}

/// The newest relay list (kind 10002).
#[derive(Clone, Debug, Serialize, JsonSchema)]
pub struct RelayList {
    /// The event, and when it was written; `null` when none was found.
    pub id: Option<String>,
    pub created_at: Option<u64>,
    pub relays: u64,
    pub no_answer: u64,
    /// The share of its events of 30 days that a relay of the list for writing has.
    pub events_found: Option<f64>,
}

#[derive(Clone, Debug, Serialize, JsonSchema)]
pub struct OnRelay {
    pub relay: String,
    pub now: Standing,
    /// What its relay list names the relay for; both `false` when it does not.
    pub write: bool,
    pub read: bool,
    /// The share of 30 days in which the relay answered.
    pub answered: Option<f64>,
    /// `null` for a relay that was not checked for its events.
    pub events: Option<u64>,
    pub on_no_other_relay: Option<u64>,
    /// When one of its events was last found there.
    pub last_seen: Option<u64>,
}

/// What others signed about it, and what it signed. `null` is "no data".
#[derive(Clone, Copy, Debug, Serialize, JsonSchema)]
pub struct Traffic {
    pub reactions_received: Option<u64>,
    pub reactions_sent: Option<u64>,
    pub zaps_received: Option<u64>,
    pub zaps_sent: Option<u64>,
    pub encrypted_direct_messages_received: Option<u64>,
    pub encrypted_direct_messages_sent: Option<u64>,
    pub short_text_notes: Option<u64>,
    /// Those of its short text notes that are replies.
    pub replies: Option<u64>,
    /// The pubkeys that reported it.
    pub reported_by: Option<u64>,
    pub reports_sent: Option<u64>,
    /// The pubkeys whose mute list names it.
    pub muted_by: Option<u64>,
}

#[derive(Clone, Debug, Serialize, JsonSchema)]
pub struct Followers {
    pub new_in_30_days: Option<u64>,
    pub lost_in_30_days: Option<u64>,
    /// By rank.
    pub list: Counts,
}

#[derive(Clone, Debug, Serialize, JsonSchema)]
pub struct Follows {
    pub follow_back: Option<u64>,
    /// In the order of its follow list, and whether each follows back.
    pub list: List<Followed>,
}

#[derive(Clone, Debug, Serialize, JsonSchema)]
pub struct Followed {
    pub pubkey: String,
    pub follows_back: Option<bool>,
}

#[derive(Clone, Debug, Serialize, JsonSchema)]
pub struct DeletionRequests {
    pub requests: u64,
    /// The events that they name, by where these are now.
    pub events: Option<Counts>,
}

#[derive(Clone, Debug, Serialize, JsonSchema)]
pub struct Vanish {
    pub id: String,
    pub created_at: u64,
    pub reason: String,
    /// The relays that it asks; `null` for all.
    pub relays: Option<u64>,
    /// How many of them still have events of before the request.
    pub still_found_on: Option<u64>,
}

#[derive(Clone, Debug, Serialize, JsonSchema)]
pub struct Rank {
    /// `null` when no walk along the follow lists comes to it.
    pub place: Option<u64>,
    pub of: u64,
    pub made_at: u64,
    pub scale_of_100: Option<u64>,
    /// In follows from the start pubkeys.
    pub distance: Option<u64>,
    pub start_pubkeys: u64,
    /// The same walk from one pubkey that the reader chose.
    pub seen_from: Option<SeenFrom>,
}

#[derive(Clone, Debug, Serialize, JsonSchema)]
pub struct SeenFrom {
    pub pubkey: String,
    pub place: Option<u64>,
    pub distance: Option<u64>,
}

const SEEN_FROM: &str = "seen_from";
/// What a reader can ask of it beside its name.
pub const CHOICES: [Choice; 1] = [main(choice("Seen from another pubkey", SEEN_FROM, &[]))];

/// The sections of its page, each with the list of the answer that stands in it.
pub const SECTIONS: &[(&str, &str)] = &[
    ("relays", "relays"),
    ("copies", "copies"),
    ("deletion-requests", "deletion_requests.events"),
    ("latest", "latest"),
    ("over-time", "over_time"),
    ("kinds", "kinds"),
    ("hours", "hours"),
    ("hashtags", "hashtags"),
    ("clients", "clients"),
    ("received-and-sent", ""),
    ("followers", "followers.list"),
    ("follows", "follows.list"),
    ("rank", ""),
    ("versions", "versions"),
    ("signed", ""),
];

pub fn page(p: &Pubkey) -> Page {
    let at = At {
        names: &p.names,
        now: p.as_of,
    };
    let here = || To::from(Place::Pubkey(p.pubkey.clone()));
    let of_this = |place: Place| To::from(place).with("author", p.pubkey.clone());
    let metadata = p.metadata.as_ref();
    let about = metadata
        .and_then(|m| m.about.clone())
        .filter(|about| !about.trim().is_empty());

    let mut first: Vec<Part> = about
        .map(|t| Part::Text(Text::Prose(t)))
        .into_iter()
        .collect();
    first.extend(
        p.vanish_requests
            .iter()
            .flatten()
            .map(|request| vanish(p, request)),
    );
    first.push(match &p.on_relays {
        Some(relays) => Part::Where(field(relays)),
        None => Part::Line(vec![text("Relays: "), no_data()]),
    });
    let rows = vec![vec![
        Section::first(first),
        Section::first(vec![Part::Facts(facts(p))]),
    ]];

    let relays = Section::of("relays", "Relays", "relays", p.relays.as_ref(), |list| {
        relays(p, list)
    });
    let relays = match &p.relays {
        Some(list) if list.total == Some(0) => relays.none("None."),
        Some(list) => relays.count(list.total),
        None => relays,
    };
    let mut places = vec![vec![relays.open()]];
    let copies = at.counts("copies", "Copies", "Relays", &p.copies);
    let copies = copies.note("Its events by the relays that have them.");
    places.extend(pairs([copies].into_iter().chain(deletions(p, at))));

    let all = of_this(Place::Events);
    let latest = events::latest(at, p.latest.as_ref(), false, Some(all));
    let some =
        |counts: &Option<Counts>| counts.as_ref().is_none_or(|counts| counts.total != Some(0));
    let hours = Section::of("hours", "Hours", "hours", p.hours.as_ref(), |hours| {
        vec![hours.grid()]
    });
    let mut halves = vec![
        at.counts("kinds", "Kinds", "Kind", &p.kinds),
        hours.note("UTC. Stronger is more."),
    ];
    if some(&p.hashtags) {
        halves.push(at.counts("hashtags", "Hashtags", "Hashtag", &p.hashtags));
    }
    if some(&p.clients) {
        halves.push(at.counts("clients", "Clients", "Client", &p.clients));
    }
    let mut writes = vec![vec![latest], vec![over_time(&p.over_time)]];
    writes.extend(pairs(halves));

    let traffic = Section::of(
        "received-and-sent",
        "Received and sent",
        "",
        p.traffic.as_ref(),
        received_and_sent,
    );
    let with_others = [followers(p, at), follows(p), Some(traffic), rank(p)];
    let mut history = Vec::new();
    history
        .extend(some(&p.versions).then(|| at.counts("versions", "Versions", "List", &p.versions)));
    history.extend(p.signed.as_ref().map(|signed| signed.section(at)));
    let groups = groups([
        ("where", "Where its events are", places),
        ("writes", "What it writes", writes),
        (
            "others",
            "With others",
            pairs(with_others.into_iter().flatten()),
        ),
        ("history", "History", pairs(history)),
    ]);

    let name = metadata
        .and_then(|m| m.name.clone())
        .filter(|name| !name.trim().is_empty());
    let mut about = Vec::new();
    if name.is_some() {
        about.extend([code(npub(&p.pubkey)), text(" · ")]);
    }
    if metadata.is_none() {
        about.push(text("no user metadata found · "));
    }
    let since = p
        .first_event
        .and_then(say::date)
        .map_or("no event".to_owned(), say::day);
    about.push(text(format!("since {since}")));
    Page {
        to: here(),
        title: text(name.unwrap_or_else(|| npub(&p.pubkey))).into(),
        about,
        as_of: AsOf::Now,
        rows,
        groups,
    }
}

fn field(relays: &[Share]) -> Where {
    let sign = |part: &Share| match part {
        Share::Over90 => Sign::Yes,
        Share::APart => Sign::Part,
        Share::NoLongerFound => Sign::Was,
        Share::NotFound => Sign::No,
        Share::NotChecked => Sign::Unknown,
    };
    Where {
        relays: relays.iter().map(sign).collect(),
        key: vec![
            (Sign::Yes, "over 90 % of its events", None),
            (Sign::Part, "a part", None),
            (Sign::Was, "no longer found", None),
            (Sign::No, "not found", None),
            (Sign::Unknown, "not checked", None),
        ],
        small: false,
    }
}

fn vanish(p: &Pubkey, request: &Vanish) -> Part {
    let to = match request.relays {
        Some(relays) => format!(", to {}", say::many(relays, "relay", "relays")),
        None => ", to all relays".to_owned(),
    };
    let mut line = vec![text(say::minute(request.created_at, p.as_of) + &to)];
    if !request.reason.trim().is_empty() {
        line.extend([text(": “"), text(request.reason.clone()), text("”")]);
    }
    line.push(text(". Its events are still found on "));
    line.push(match request.still_found_on {
        Some(0) => text("none"),
        Some(relays) => text(say::many(relays, "relay", "relays")),
        None => no_data(),
    });
    line.extend([text(". The request: "), things::event(&request.id)]);
    Part::Message(Message {
        title: "Asked to vanish".to_owned(),
        text: line,
        ways: Vec::new(),
        failed: false,
    })
}

fn part(n: u64, of: Option<u64>) -> Line {
    let share = |of: u64| quiet(say::share(num::float(n) / num::float(of.max(1))));
    of.map(share).into_iter().collect()
}

fn facts(p: &Pubkey) -> Vec<Fact> {
    let n = say::count;
    let mut facts = Vec::new();
    let metadata = p.metadata.as_ref();
    let stated = |name, value: fn(&Metadata) -> &Option<String>| {
        let value = metadata
            .and_then(|m| value(m).clone())
            .filter(|value| !value.is_empty());
        value.map(|value| Fact::new(name, value))
    };
    facts.push(Fact::of("Events", p.events, |events| {
        let last = p
            .last_event
            .map(|at| quiet(format!("the last one {}", say::near(at, p.as_of))));
        Fact::number("Events", events, "", "").more(last.into_iter().collect::<Line>())
    }));
    facts.extend(stated("NIP-05", |m| &m.nip05).map(|fact| fact.more(quiet("stated"))));
    facts.push(Fact::of("Relay list", p.relay_list.as_ref(), |list| {
        if list.id.is_none() {
            return Fact::new("Relay list", "none found");
        }
        let gone = match list.no_answer {
            0 => vec![],
            gone => quiet(format!("no answer from {}", n(gone))).into(),
        };
        Fact::new("Relay list", say::many(list.relays, "relay", "relays")).more(gone)
    }));
    facts.extend(
        p.relay_list
            .as_ref()
            .and_then(|list| list.events_found)
            .map(|share| {
                Fact::new("On the relays of the list", say::share(share))
                    .more(quiet("of its events, 30 days"))
            }),
    );
    facts.push(Fact::of(
        "On one relay only",
        p.on_one_relay_only,
        |alone| {
            Fact::new("On one relay only", say::many(alone, "event", "events"))
                .more(part(alone, p.events))
        },
    ));
    facts.push(Fact::of("On no relay now", p.on_no_relay, |gone| {
        Fact::new("On no relay now", say::many(gone, "event", "events"))
    }));
    facts.push(Fact::of("Copies per event", p.copies_per_event, |copies| {
        Fact::new("Copies per event", format!("{copies:.1}")).more(quiet("on average"))
    }));
    facts.push(Fact::of("Followers", p.followers.as_ref(), |followers| {
        let moved = followers.new_in_30_days.zip(followers.lost_in_30_days);
        let moved = moved.map(|(new, lost)| {
            quiet(format!(
                "30 days: {} new, {} no longer follow",
                n(new),
                n(lost)
            ))
        });
        Fact::of("Followers", followers.list.total, |all| {
            Fact::new("Followers", n(all)).more(moved.into_iter().collect::<Line>())
        })
    }));
    facts.push(Fact::of("Follows", p.follows.as_ref(), |follows| {
        let back = follows
            .follow_back
            .map(|back| quiet(format!("{} follow back", n(back))));
        Fact::of("Follows", follows.list.total, |all| {
            Fact::new("Follows", n(all)).more(back.into_iter().collect::<Line>())
        })
    }));
    facts.push(Fact::of("Rank", p.rank.as_ref(), |rank| match rank.place {
        Some(place) => Fact::new("Rank", n(place)).more(quiet(format!("of {}", n(rank.of)))),
        None => Fact::new("Rank", "none"),
    }));
    facts.extend(stated("Lightning address", |m| &m.lightning_address));
    facts.extend(stated("Website", |m| &m.website));
    facts.extend(stated("Picture", |m| &m.picture));
    facts.push(Fact::new("Pubkey", code(things::npub_whole(&p.pubkey))));
    facts.push(Fact::new("Pubkey, hex", code(p.pubkey.clone())));
    facts
}

fn relays(p: &Pubkey, list: &List<OnRelay>) -> Vec<Part> {
    let share = |events: u64| num::float(events) / num::float(p.events.unwrap_or(0).max(1));
    let row = |one: &OnRelay| -> Vec<Cell> {
        let for_ = match (one.write, one.read) {
            (true, true) => "write, read",
            (true, false) => "write",
            (false, true) => "read",
            (false, false) => "",
        };
        vec![
            relay(&one.relay).into(),
            standing(&one.now, p.as_of).into(),
            one.answered.map_or(String::new(), say::share).into(),
            for_.into(),
            one.events
                .map_or("not checked".to_owned(), say::count)
                .into(),
            one.events
                .map_or(String::new(), |events| say::share(share(events)))
                .into(),
            one.events
                .map_or(vec![].into(), |events| Cell::Bar(share(events))),
            one.on_no_other_relay
                .map_or(String::new(), say::count)
                .into(),
            one.last_seen
                .map_or(String::new(), |at| say::near(at, p.as_of))
                .into(),
        ]
    };
    let pages = |table: Table| table.pages(list.first, list.total, behind(p, &list.next));
    let table = |rows: Vec<&OnRelay>| {
        let columns = vec![
            Column::new("Relay", Role::Name),
            Column::new("Now", Role::Side),
            Column::number("Online, 30 days", Role::Less),
            Column::new("For", Role::Side),
            Column::number("Events", Role::Side),
            Column::number("Share", Role::Main),
            Column::new("", Role::Bar),
            Column::number("On no other relay", Role::Less),
            Column::number("Last seen", Role::Side),
        ];
        Table::new(columns, rows.into_iter().map(row).collect())
    };
    let (named, others): (Vec<_>, Vec<_>) = list.rows.iter().partition(|one| one.write || one.read);
    if named.is_empty() {
        return vec![Part::Table(pages(table(others)))];
    }
    let written = p
        .relay_list
        .as_ref()
        .and_then(|list| list.created_at)
        .and_then(say::date);
    // the pages are of both tables, and stand under the last one
    let (named, others) = match others.is_empty() {
        true => (pages(table(named)), None),
        false => (table(named), Some(pages(table(others)))),
    };
    let mut parts = vec![Part::Title("In the relay list".into()), Part::Table(named)];
    parts.extend(
        written.map(|day| Part::Line(quiet(format!("The list is of {}.", say::day(day))).into())),
    );
    if let Some(others) = others {
        parts.extend([Part::Title("Others".into()), Part::Table(others)]);
    }
    parts
}

fn received_and_sent(t: &Traffic) -> Vec<Part> {
    let pubkeys = |words: &str, n: u64| format!("{words} {}", say::many(n, "pubkey", "pubkeys"));
    let n = |n: Option<u64>| n.map_or(Cell::from(no_data()), |n| say::count(n).into());
    let of =
        |words: &str, n: Option<u64>| n.map_or(Cell::from(no_data()), |n| pubkeys(words, n).into());
    let row = |name: &str, received: Cell, sent: Cell| vec![name.into(), received, sent];
    let rows = vec![
        row("Reactions", n(t.reactions_received), n(t.reactions_sent)),
        row("Zaps", n(t.zaps_received), n(t.zaps_sent)),
        row(
            "Encrypted direct messages",
            n(t.encrypted_direct_messages_received),
            n(t.encrypted_direct_messages_sent),
        ),
        row("Short text notes", "".into(), n(t.short_text_notes)),
        row("Of them replies", "".into(), n(t.replies)),
        row("Reports", of("from", t.reported_by), n(t.reports_sent)),
        row("Mute lists", of("of", t.muted_by), "".into()),
    ];
    let columns = vec![
        Column::new("What", Role::Name),
        Column::number("Received", Role::Side),
        Column::number("Sent", Role::Side),
    ];
    vec![Part::Table(Table::new(columns, rows))]
}

/// The rows of a list behind the ones of this answer.
fn behind(p: &Pubkey, next: &Option<String>) -> Option<To> {
    let here = To::from(Place::Pubkey(p.pubkey.clone()));
    Some(here.with("after", next.clone()?))
}

/// `None` when there is none.
fn followers(p: &Pubkey, at: At) -> Option<Section> {
    if p.followers
        .as_ref()
        .is_some_and(|followers| followers.list.total == Some(0))
    {
        return None;
    }
    let list = p.followers.as_ref().map(|followers| &followers.list);
    let section = Section::of("followers", "Followers", "followers.list", list, |list| {
        let table = list.table("By rank", at.names, at.now);
        vec![Part::Table(table.pages(
            list.first,
            list.total,
            behind(p, &list.next),
        ))]
    });
    Some(match list {
        Some(list) => section.count(list.total),
        None => section,
    })
}

fn follows(p: &Pubkey) -> Option<Section> {
    if p.follows
        .as_ref()
        .is_some_and(|follows| follows.list.total == Some(0))
    {
        return None;
    }
    let row = |one: &Followed| -> Vec<Cell> {
        let back = match one.follows_back {
            Some(true) => text("yes"),
            Some(false) => quiet("no"),
            None => no_data(),
        };
        vec![things::pubkey(&p.names, &one.pubkey).into(), back.into()]
    };
    let section = Section::of(
        "follows",
        "Follows",
        "follows.list",
        p.follows.as_ref(),
        |follows| {
            let columns = vec![
                Column::new("In the order of the list", Role::Name),
                Column::number("Follows back", Role::Main),
            ];
            let list = &follows.list;
            let table = Table::new(columns, list.rows.iter().map(row).collect());
            vec![Part::Table(table.pages(
                list.first,
                list.total,
                behind(p, &list.next),
            ))]
        },
    );
    Some(match &p.follows {
        Some(follows) => section.count(follows.list.total),
        None => section,
    })
}

fn deletions(p: &Pubkey, at: At) -> Option<Section> {
    if p.deletion_requests
        .as_ref()
        .is_some_and(|d| d.requests == 0)
    {
        return None;
    }
    let events = p.deletion_requests.as_ref().and_then(|d| d.events.as_ref());
    let section = Section::of(
        "deletion-requests",
        "Deletion requests",
        "deletion_requests.events",
        events,
        |events| {
            vec![Part::Table(events.table(
                "Where the events are now",
                at.names,
                at.now,
            ))]
        },
    );
    Some(match &p.deletion_requests {
        Some(d) => section.count(d.requests),
        None => section,
    })
}

fn rank(p: &Pubkey) -> Option<Section> {
    if p.rank
        .as_ref()
        .is_some_and(|rank| rank.place.is_none() && rank.seen_from.is_none())
    {
        return None;
    }
    let follows =
        |n: Option<u64>| n.map_or("none".to_owned(), |n| say::many(n, "follow", "follows"));
    let section = Section::of("rank", "Rank", "", p.rank.as_ref(), |rank| {
        let from = quiet(format!(
            "from the {}",
            say::many(rank.start_pubkeys, "start pubkey", "start pubkeys")
        ));
        let mut facts = vec![
            Fact::new("Place", rank.place.map_or("none".to_owned(), say::count))
                .more(quiet(format!("of {}", say::count(rank.of)))),
            match (rank.place, rank.distance) {
                (None, None) => Fact::new("Distance", "none"),
                (_, distance) => Fact::of("Distance", distance, |n| {
                    Fact::new("Distance", follows(Some(n))).more(from)
                }),
            },
        ];
        facts.extend(
            rank.scale_of_100
                .map(|n| Fact::new("On a scale of 100", say::count(n))),
        );
        facts.push(Fact::new("Made", say::minute(rank.made_at, p.as_of)));
        if let Some(seen) = &rank.seen_from {
            let place = seen.place.map_or("none".to_owned(), say::count);
            let distance = vec![
                quiet("from "),
                things::pubkey(&p.names, &seen.pubkey),
                quiet(format!(", distance {}", follows(seen.distance))),
            ];
            facts.push(Fact::new("Seen from another", place).more(distance));
        }
        let guide = To {
            section: "rank",
            ..To::from(Place::Guide)
        };
        let from = rank
            .seen_from
            .iter()
            .map(|seen| (SEEN_FROM, things::npub_whole(&seen.pubkey)));
        vec![
            Part::Facts(facts),
            Asked(from.collect()).form(&CHOICES),
            Part::Ways(text("How it is made").to(guide).into()),
        ]
    });
    Some(section)
}
