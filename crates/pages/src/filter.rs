//! What a reader chose for a list, in the words of its address, and the form in which they choose it.

use std::collections::BTreeMap;

use schemars::JsonSchema;
use serde::{Serialize, Serializer};

use crate::page::{Field, Input, Order, Part};
use crate::things;
use crate::to::{Place, To};

/// The choices that are not the usual ones: `kind`, `30023`. Only `tag` can stand twice.
#[derive(Clone, Debug, Default, JsonSchema)]
#[schemars(with = "BTreeMap<String, OneOrMany>")]
pub struct Asked(pub Vec<(&'static str, String)>);

#[derive(Serialize, JsonSchema)]
#[serde(untagged)]
enum OneOrMany<'a> {
    One(&'a str),
    Many(Vec<&'a str>),
}

impl Serialize for Asked {
    fn serialize<S: Serializer>(&self, out: S) -> Result<S::Ok, S::Error> {
        let mut choices: BTreeMap<&str, OneOrMany> = BTreeMap::new();
        for (name, value) in &self.0 {
            let choice = match choices.remove(name) {
                None => OneOrMany::One(value),
                Some(OneOrMany::One(first)) => OneOrMany::Many(vec![first, value]),
                Some(OneOrMany::Many(mut many)) => {
                    many.push(value);
                    OneOrMany::Many(many)
                }
            };
            choices.insert(name, choice);
        }
        choices.serialize(out)
    }
}

/// One choice of a form: its label, its name in the address, and the values with their words. Without values it is a
/// field for words.
pub struct Choice {
    pub(crate) label: &'static str,
    pub name: &'static str,
    pub(crate) less: bool,
    pub(crate) values: &'static [(&'static str, &'static str)],
}

impl Choice {
    /// What it chooses, for a reader of `/openapi.json`: `Writes, as open, restricted.`
    pub fn says(&self) -> String {
        let values = self.values.iter().map(|(value, _)| *value);
        let values: Vec<&str> = values.filter(|value| !value.is_empty()).collect();
        match values.is_empty() {
            true => format!("{}.", self.label),
            false => format!("{}, as {}.", self.label, values.join(", ")),
        }
    }
}

pub(crate) const fn choice(
    label: &'static str,
    name: &'static str,
    values: &'static [(&'static str, &'static str)],
) -> Choice {
    Choice {
        label,
        name,
        less: true,
        values,
    }
}

/// It stands on a phone too, and not behind "All filters".
pub(crate) const fn main(choice: Choice) -> Choice {
    Choice {
        less: false,
        ..choice
    }
}

/// Numbers as they were at the end of a past day.
pub(crate) const AS_OF: Choice = main(choice("As of a day, as 2026-11-30", "as_of", &[]));

/// The kinds that a form offers; the address takes any.
pub(crate) const KIND: Choice = main(choice(
    "Kind",
    "kind",
    &[
        ("", "All"),
        ("1", "1: Short text note"),
        ("7", "7: Reaction"),
        ("6", "6: Repost"),
        ("4", "4: Encrypted direct message"),
        ("9735", "9735: Zap"),
        ("30023", "30023: Long-form content"),
    ],
));

impl Asked {
    pub fn get(&self, name: &str) -> Option<&str> {
        let found = self.0.iter().find(|(asked, _)| *asked == name);
        found.map(|(_, value)| value.as_str())
    }

    /// The same list, from its first row.
    pub(crate) fn to(&self, place: Place) -> To {
        let choices = self.0.iter().filter(|(name, _)| *name != "after");
        choices.fold(To::from(place), |to, (name, value)| {
            to.with(name, value.clone())
        })
    }

    /// The rows behind these.
    pub(crate) fn next(&self, place: Place, next: &Option<String>) -> Option<To> {
        Some(self.to(place).with("after", next.clone()?))
    }

    pub(crate) fn form(&self, choices: &[Choice]) -> Part {
        Part::Filter(choices.iter().map(|one| self.field(one)).collect())
    }

    pub(crate) fn field(&self, choice: &Choice) -> Field {
        let asked = self.get(choice.name).unwrap_or("");
        let input = if choice.values.is_empty() {
            Input::Words(asked.to_owned())
        } else {
            let values = choice.values.iter();
            let mut values: Vec<(String, String)> = values
                .map(|(value, words)| ((*value).to_owned(), (*words).to_owned()))
                .collect();
            let chosen = values.iter().position(|(value, _)| value == asked);
            // a value that the form does not offer, and that the address can have
            let chosen = chosen.unwrap_or_else(|| {
                let kind = asked.parse().ok().filter(|_| choice.name == "kind");
                let words = kind.map(|kind| crate::page::words(&things::kind(kind).into()));
                values.push((asked.to_owned(), words.unwrap_or_else(|| asked.to_owned())));
                values.len() - 1
            });
            Input::Choice(values, chosen)
        };
        Field {
            label: choice.label,
            name: choice.name,
            less: choice.less,
            input,
        }
    }

    /// Whether the list is ordered by `name`; the first name of a list is its order when nobody chose one.
    pub(crate) fn order(&self, name: &str, usual: &str) -> Option<Order> {
        (self.get("order").unwrap_or(usual) == name).then_some(Order::Down)
    }
}
