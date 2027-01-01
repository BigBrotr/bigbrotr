//! All names of tags, and the values that are asked for most: hashtags, clients, other protocols, hosts of files.

use schemars::JsonSchema;
use serde::Serialize;

use crate::filter::{AS_OF, Asked, Choice, KIND, choice, main};
use crate::page::{AsOf, CountedTo, Page, pairs, text};
use crate::say;
use crate::shape::{At, Counts, Listed};
use crate::things::Names;
use crate::to::{Place, To};

/// The answer of `/v1/tags`.
#[derive(Clone, Debug, Serialize, JsonSchema)]
pub struct Tags {
    pub as_of: u64,
    /// Up to when it is counted; `null` before the first count.
    pub counted_to: Option<CountedTo>,
    pub asked: Asked,
    /// Of the whole record, whatever was asked.
    pub known: Option<u64>,
    /// Events, by month, pubkeys, kinds, NIP.
    pub tags: Option<Counts>,
    /// Values of 30 days, by pubkeys: of `t`, `client` and `proxy`, and the hosts in `imeta` and `url`.
    pub hashtags: Option<Counts>,
    pub clients: Option<Counts>,
    pub other_protocols: Option<Counts>,
    pub hosts_of_files: Option<Counts>,
}

pub const CHOICES: [Choice; 6] = [
    main(choice("Name", "name", &[])),
    KIND,
    choice(
        "NIP",
        "nip",
        &[("", "All"), ("any", "In a NIP"), ("none", "In none")],
    ),
    choice(
        "Events of",
        "period",
        &[("", "All time"), ("30d", "30 days"), ("7d", "7 days")],
    ),
    AS_OF,
    choice(
        "Order",
        "order",
        &[("", "Events"), ("pubkeys", "Pubkeys"), ("name", "Name")],
    ),
];

/// The sections of its page, each with the list of the answer that stands in it.
pub const SECTIONS: &[(&str, &str)] = &[
    ("tags", "tags"),
    ("hashtags", "hashtags"),
    ("clients", "clients"),
    ("other-protocols", "other_protocols"),
    ("hosts-of-files", "hosts_of_files"),
];

pub fn page(t: &Tags) -> Page {
    let names = Names::new();
    let at = At {
        names: &names,
        now: t.as_of,
    };
    let list = Listed {
        place: Place::Tags,
        asked: &t.asked,
        choices: &CHOICES,
        id: "tags",
        name: "Names",
        first: "Tag",
    };
    let values = |id, name, first, counts, tag: &str| {
        at.first_of(
            id,
            name,
            first,
            counts,
            To::from(Place::Tag(tag.to_owned())),
        )
        .note("30 days.")
    };
    let mut rows = vec![vec![list.section(at, &t.tags)]];
    rows.extend(pairs([
        values("hashtags", "Hashtags", "Hashtag", &t.hashtags, "t"),
        values("clients", "Clients", "Client", &t.clients, "client"),
        values(
            "other-protocols",
            "Other protocols",
            "Protocol",
            &t.other_protocols,
            "proxy",
        ),
        values(
            "hosts-of-files",
            "Hosts of files",
            "Host",
            &t.hosts_of_files,
            "imeta",
        ),
    ]));
    Page {
        to: t.asked.to(Place::Tags),
        title: text("Tags").into(),
        about: match t.known {
            Some(known) => text(format!("{} of tags.", say::many(known, "name", "names"))).into(),
            None => vec![],
        },
        as_of: AsOf::Now,
        rows,
        groups: vec![],
    }
    .counted(t.counted_to)
}
