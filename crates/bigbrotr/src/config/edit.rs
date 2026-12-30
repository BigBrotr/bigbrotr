//! What a file changes against another one (docs/spec/config.md#config-check): each key with its old and its new value
//! and the roles that read it, and for a level what happens to the rows that are stored (#change-level).

use std::collections::HashMap;

use bigbrotr_core::policy::EPHEMERAL;
use bigbrotr_core::url::canonical;
use bigbrotr_core::{Kind, Level};
use bigbrotr_jobs::stats::richer::counted_again;
use bigbrotr_serve::settings::{Access, Settings, Surface};
use schemars::JsonSchema;
use serde::Serialize;
use serde_json::Value;

use super::keys::{KEYS, Key};
use super::kinds::{Kinds, Left, class_name, level_name, rank, runs};
use super::{Checked, Config, Directory, Split, size};
use crate::render::form::{about, about_bytes, first_items, span, thousands};

/// One key whose value changes.
#[derive(Clone, Debug, PartialEq, Serialize, JsonSchema)]
pub(crate) struct Change {
    /// As in `values`: `collect.since`, `collect.kinds."30023"`.
    pub(crate) key: String,
    /// The value before; of a rule of `[collect.kinds]` the level that its kinds had. `null`: not set, with no default.
    pub(crate) old: Value,
    /// The value after; null: not set, with no default.
    pub(crate) new: Value,
    /// Where the new value comes from: `<file>:<line>`, or `line removed: default`.
    pub(crate) origin: String,
    /// The roles that read the key.
    pub(crate) roles: Vec<String>,
    /// The kinds whose level changes, as `--kinds` takes them; `null` for every other key.
    pub(crate) kinds: Option<String>,
    /// What a `prune` of them would take now; `null` when it was not counted, and when nothing goes down.
    pub(crate) stored: Option<Stored>,
    /// What a level does to new events and to the rows already stored, in order, what a list gains and loses, who reads
    /// after a change of `access` or of the surfaces of a public file, and the engines that get other limits; empty for
    /// every other key.
    pub(crate) effects: Vec<Effect>,
}

/// The stored events above the new level.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, JsonSchema)]
pub(crate) struct Stored {
    /// The kinds that have one, as `--kinds` takes them; empty with none.
    pub(crate) kinds: String,
    pub(crate) events: u64,
    /// The bytes that their `prune` frees, an estimate.
    pub(crate) bytes: u64,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, JsonSchema)]
pub(crate) struct Effect {
    /// What the change does, as a sentence.
    pub(crate) text: String,
    /// The command that the text names.
    pub(crate) run: Option<String>,
}

/// A command to run from another network after `apply`, and the HTTP status that it must print.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, JsonSchema)]
pub(crate) struct Probe {
    pub(crate) run: String,
    /// The HTTP status that the command must print.
    pub(crate) status: u16,
}

/// Kinds that go to a poorer level, for the count of their stored rows.
pub(crate) struct Lowered<'a> {
    pub(crate) kinds: &'a str,
    pub(crate) to: Level,
}

/// The events that the build of the text index takes in a second, of the whole build of 21 M events in 16 min on a machine
/// with 4 cores (docs/spec/config.md#search-cost).
const BUILT_PER_S: u64 = 21_000;

/// What a change of `[search]` does to the text index of an archive with `events`; `None`: they are not read.
pub(crate) fn indexed(enabled: bool, events: Option<u64>) -> Effect {
    let text = match events {
        _ if !enabled => {
            "maintain clears the text index, which frees its disk; a search answers that it is off"
                .to_owned()
        }
        Some(0) => "the archive has no event yet, so its text index is ready at once".to_owned(),
        events => {
            let time = events.map_or_else(
                || "a time that is not known here".to_owned(),
                |n| {
                    let minutes = (n / BUILT_PER_S / 60).max(1);
                    format!(
                        "about {} for {} events (estimate)",
                        span(minutes * 60_000),
                        about(n)
                    )
                },
            );
            format!(
                "maintain builds the text index of the stored events, the newest months first: {time}. Until the end a \
                 search reads the months that are ready, and says from which one"
            )
        }
    };
    Effect { text, run: None }
}

/// Each key whose value in `new` is another than in `old`; none when one of the two has an error. The levels come first:
/// what goes up, what goes down, what is no longer collected and what is collected again; then the other keys in the
/// order of the table. `count` gives the stored rows of kinds that go down, `None` when it cannot.
pub(crate) fn changes(
    new: &Checked,
    old: &Checked,
    count: impl FnMut(&Lowered<'_>) -> Option<Stored>,
) -> Vec<Change> {
    let (Some((now, derived)), Some((was, before))) = (&new.valid, &old.valid) else {
        return Vec::new();
    };
    // A key that the new file does not set has no line.
    let origins: HashMap<&str, &str> = new
        .values
        .iter()
        .filter(|v| v.set)
        .map(|v| (v.key.as_str(), v.origin.as_str()))
        .collect();
    let origin = |key: &str| match origins.get(key) {
        Some(origin) => (*origin).to_owned(),
        None => "line removed: default".to_owned(),
    };
    let machine = crate::machine::cores();
    let limits = resized(&before.split, &derived.split);
    let mut changes = levels(&now.kinds, &was.kinds, origin, count);
    // Every kind at `skip`, or no longer: collect stops or starts, and its part moves.
    let [keeps, kept] = [now, was].map(|config| config.kinds.policy().kept().next().is_some());
    if let Some(first) = changes.first_mut()
        && keeps != kept
        && derived.collects != before.collects
    {
        first.effects.extend(limits.map(made_again));
    }
    for key in KEYS.iter().filter(|key| !of_levels(key)) {
        let [old, new] = [was, now].map(|config| value(key, config));
        if old == new {
            continue;
        }
        let path = key.path();
        let engines = match path.as_str() {
            "resources.cores" if now.cores.of(machine) != was.cores.of(machine) => {
                Some("ClickHouse")
            }
            "resources.memory" => limits,
            "collect.networks" if derived.layout.tor != before.layout.tor => limits,
            "rank.seeds" if derived.layout.rank != before.layout.rank => limits,
            "collect.relays" if derived.collects != before.collects => limits,
            "serve.surfaces" if derived.layout.relay != before.layout.relay => limits,
            "census.geo_database" | "census.asn_database"
                if derived.layout.places != before.layout.places =>
            {
                limits
            }
            _ if key.table == "resources.memory_parts" => limits,
            _ => None,
        };
        let [before, after] = [(&old, was), (&new, now)].map(|(v, config)| items(v, config));
        let shown = |value, items: &Option<Items>| match items {
            Some(items) => items.iter().map(|(_, shown)| shown.as_str()).collect(),
            None => value,
        };
        let mut effects = match (&before, &after) {
            (Some(before), Some(after)) => moved(before, after),
            _ if path == ACCESS => vec![reads(&now.serve)],
            _ if path == CONTENT_MAX => limited(was.kinds.content_max, now.kinds.content_max),
            _ => Vec::new(),
        };
        // A change of `access` says it on its own line.
        if path == SURFACES && [was, now].iter().all(|c| c.serve.access == Access::Public) {
            effects.push(reads(&now.serve));
        }
        effects.extend(engines.map(made_again));
        changes.push(Change {
            origin: origin(&path),
            effects,
            key: path,
            old: shown(old, &before),
            new: shown(new, &after),
            roles: roles(key),
            kinds: None,
            stored: None,
        });
    }
    changes
}

const ACCESS: &str = "serve.access";
const CONTENT_MAX: &str = "collect.content_max";
const SURFACES: &str = "serve.surfaces";
/// The words for `engines`, whose limits change.
fn made_again(engines: &str) -> Effect {
    let text =
        format!("Compose makes {engines} again, with other limits; every role waits for that");
    effect(text, None)
}

/// The engines that get another part of `memory` (docs/spec/config.md#shares).
fn resized(was: &Split, now: &Split) -> Option<&'static str> {
    match (
        was.clickhouse != now.clickhouse,
        was.postgres != now.postgres,
    ) {
        (true, true) => Some("ClickHouse and PostgreSQL"),
        (true, false) => Some("ClickHouse"),
        (false, true) => Some("PostgreSQL"),
        (false, false) => None,
    }
}

/// What another `content_max` does with new events and with those that are stored (docs/spec/config.md#content-max).
fn limited(was: Option<u32>, now: Option<u32>) -> Vec<Effect> {
    let mut said = match now {
        Some(most) => vec![effect(
            format!(
                "a new event of a kind that people do not read, with more than {} of content, is stored without it",
                size::text(most.into())
            ),
            None,
        )],
        None => vec![effect(
            "new events are stored with any content".to_owned(),
            None,
        )],
    };
    said.push(match was {
        Some(was) if now.is_none_or(|now| now > was) => effect(
            "events already stored without it stay so. To ask the relays for it:".to_owned(),
            Some("bigbrotr refetch --kinds 0-65535".to_owned()),
        ),
        _ => effect("the content that is stored stays".to_owned(), None),
    });
    said
}

/// Who reads with the new `access` and the new `surfaces` (docs/spec/config.md#serve).
fn reads(serve: &Settings) -> Effect {
    if serve.access == Access::Private {
        return effect("every request needs a token".to_owned(), None);
    }
    let surfaces = serve.surfaces.iter().map(|surface| match surface {
        Surface::Web => "the pages",
        Surface::Api => "/v1",
        Surface::Relay => "the archive relay",
    });
    let surfaces = surfaces.collect::<Vec<_>>();
    let surfaces = match surfaces.as_slice() {
        [first, second, last] => format!("{first}, {second} and {last}"),
        few => few.join(" and "),
    };
    effect(
        format!("anyone who reaches the port reads {surfaces} with no token"),
        None,
    )
}

/// The checks of docs/spec/deploy.md#public for a file that makes the installation public: a reader with no token gets
/// the pages and not the operator view. None without a public `name`, which `exposed` marks.
pub(crate) fn probes(changes: &[Change], serve: &Settings, name: Option<&str>) -> Vec<Probe> {
    let public = serve.access == Access::Public && changes.iter().any(|c| c.key == ACCESS);
    let Some(name) = name.filter(|_| public) else {
        return Vec::new();
    };
    let probe = |surface: &Surface| match surface {
        Surface::Web => Probe {
            run: format!("curl -sI https://{name}/"),
            status: 200,
        },
        Surface::Api => Probe {
            run: format!("curl -s  https://{name}/v1/status"),
            status: 401,
        },
        Surface::Relay => Probe {
            // no upgrade: what the path says to a browser
            run: format!("curl -s  https://{name}/relay"),
            status: 426,
        },
    };
    serve.surfaces.iter().map(probe).collect()
}

/// `default` and `[collect.kinds]`, which `levels` compares kind by kind.
fn of_levels(key: &Key) -> bool {
    key.table == "collect" && ["default", "kinds"].contains(&key.name)
}

fn roles(key: &Key) -> Vec<String> {
    key.readers.iter().map(|s| s.name().to_owned()).collect()
}

fn value(key: &Key, config: &Config) -> Value {
    let text = (key.write)(config);
    let table = text
        .and_then(|text| toml::from_str::<HashMap<String, Value>>(&format!("value = {text}")).ok());
    table
        .and_then(|mut table| table.remove("value"))
        .unwrap_or_default()
}

/// Each item of a list as the file has it and as it is shown: the path of a relay or of a directory can be a secret.
type Items = Vec<(String, String)>;

fn items(value: &Value, config: &Config) -> Option<Items> {
    let directories = &config.census.directories;
    let item = |(n, item): (usize, &Value)| match item {
        Value::String(text) => {
            let relay = canonical(text).ok().map(|url| url.shown());
            (text.clone(), relay.unwrap_or_else(|| text.clone()))
        }
        other => (
            other.to_string(),
            directories.get(n).map(Directory::shown).unwrap_or_default(),
        ),
    };
    Some(value.as_array()?.iter().enumerate().map(item).collect())
}

/// What a list gains and loses.
fn moved(before: &Items, after: &Items) -> Vec<Effect> {
    let only = |of: &Items, other: &Items| -> Vec<String> {
        let new = of
            .iter()
            .filter(|(raw, _)| !other.iter().any(|(old, _)| old == raw));
        new.map(|(_, shown)| shown.clone()).collect()
    };
    let said: Vec<Effect> = [
        ("added", only(after, before)),
        ("removed", only(before, after)),
    ]
    .into_iter()
    .filter(|(_, items)| !items.is_empty())
    .map(|(did, items)| {
        let items: Vec<&str> = items.iter().map(String::as_str).collect();
        effect(format!("{did} {}", first_items("item", &items)), None)
    })
    .collect();
    if said.is_empty() {
        return vec![effect("the same items in another order".to_owned(), None)];
    }
    said
}

/// The kinds that go from one level to another by one rule.
struct Group {
    /// The rule of the new file that is new or has another level; else the rule that the old file alone has.
    left: Left,
    /// The rule that decides them in the new file; `None`: the ephemeral rule.
    decides: Option<Left>,
    from: Level,
    to: Level,
    kinds: Vec<u16>,
}

fn levels(
    now: &Kinds,
    was: &Kinds,
    origin: impl Fn(&str) -> String,
    mut count: impl FnMut(&Lowered<'_>) -> Option<Stored>,
) -> Vec<Change> {
    let mut groups: Vec<Group> = Vec::new();
    for kind in 0..=u16::MAX {
        let (from, to) = (was.level(kind), now.level(kind));
        if from == to {
            continue;
        }
        let (old, decides) = (was.decide(kind).left, now.decide(kind).left);
        let changed = decides.filter(|left| now.level_of(*left) != was.level_of(*left));
        // Two rules that say the same in both files decide a kind differently only when a narrower one went.
        let left = changed.or(old).unwrap_or(Left::Default);
        let same = |g: &&mut Group| (g.left, g.decides, g.from, g.to) == (left, decides, from, to);
        match groups.iter_mut().find(same) {
            Some(group) => group.kinds.push(kind),
            None => groups.push(Group {
                left,
                decides,
                from,
                to,
                kinds: vec![kind],
            }),
        }
    }
    let roles: Vec<String> = KEYS
        .iter()
        .find(|key| of_levels(key))
        .map(roles)
        .unwrap_or_default();
    let order = |g: &Group| match (g.from, g.to) {
        (Level::Skip, _) => 3,
        (_, Level::Skip) => 2,
        (from, to) if rank(to) > rank(from) => 0,
        _ => 1,
    };
    groups.sort_by_key(order);
    let change = |group: Group| {
        let kinds = runs(group.kinds.iter().copied()).replace(", ", ",");
        let down = rank(group.to) < rank(group.from);
        let stored = down
            .then(|| {
                count(&Lowered {
                    kinds: &kinds,
                    to: group.to,
                })
            })
            .flatten();
        Change {
            key: path(group.left),
            old: level_name(group.from).into(),
            new: level_name(group.to).into(),
            origin: origin(&group.decides.map(path).unwrap_or_default()),
            roles: roles.clone(),
            effects: group.effects(&kinds, stored.as_ref()),
            stored,
            kinds: Some(kinds),
        }
    };
    groups.into_iter().map(change).collect()
}

fn path(left: Left) -> String {
    match left {
        Left::Default => "collect.default".to_owned(),
        left => format!("collect.kinds.{}", left.key()),
    }
}

/// Text, and the command that it names.
fn effect(text: String, run: Option<String>) -> Effect {
    Effect { text, run }
}

impl Group {
    /// The words of docs/spec/config.md#change-level for these kinds; `list`: the kinds as `--kinds` takes them.
    fn effects(&self, list: &str, stored: Option<&Stored>) -> Vec<Effect> {
        let one = self.kinds.len() == 1;
        let named = match self.left {
            Left::Default => "the kinds that no rule names".to_owned(),
            Left::Class(class) => format!("the {} kinds", class_name(Some(class))),
            _ if one => format!("kind {list}"),
            _ => format!("kinds {}", list.replace(',', ", ")),
        };
        let [is, it, its] = if one {
            ["is", "it", "its"]
        } else {
            ["are", "them", "their"]
        };
        let [from, to] = [self.from, self.to].map(level_name);
        let kept = match self.to {
            Level::Full => "full",
            Level::Lean => "without content",
            Level::Meta => "without content, signature and tags",
            Level::Skip => "",
        };
        let say = |text: String| effect(text, None);
        let live_only = || self.kinds.iter().all(|kind| EPHEMERAL.contains(kind));
        match (self.from, self.to) {
            (Level::Skip, _) if live_only() => vec![
                say(format!("new events of {named} are stored {kept}")),
                say(format!(
                    "only live asks for {it}: {its} absence stays unknown, past and new"
                )),
            ],
            (Level::Skip, _) => vec![
                say(format!("new events of {named} are stored {kept}")),
                say(format!(
                    "past absence of {named} stays unknown until the audit covers it again"
                )),
            ],
            (_, Level::Skip) => {
                let mut said = vec![
                    say(format!(
                        "{named} {is} counted and dropped; sessions name {it} in their filter"
                    )),
                    say(format!("past absence of {named} stays unknown, never zero")),
                ];
                said.extend(self.freed(it, list, stored, "", |stored| match stored {
                    Some(n) => format!("{n} events of {it} are stored and stay"),
                    None => "rows already stored stay".to_owned(),
                }));
                said
            }
            (old, new) if rank(new) > rank(old) => {
                let with = if new == Level::Lean {
                    "with tags and signature"
                } else {
                    "full"
                };
                vec![
                    say(format!(
                        "new and imported events of {named} are stored {with}"
                    )),
                    effect(
                        format!("rows already stored stay {from}. To make them {to}:"),
                        Some(format!("bigbrotr refetch --kinds {list}")),
                    ),
                    say(format!(
                        "it asks the relays that served each id; an id that no relay serves any more stays {from}"
                    )),
                    say(format!(
                        "then maintain rebuilds {}",
                        counted_again(&self.kinds).join(", ")
                    )),
                ]
            }
            _ => {
                let mut said = vec![say(format!("new events of {named} are stored {kept}"))];
                said.extend(
                    self.freed(
                        it,
                        list,
                        stored,
                        &format!(" --to {to}"),
                        |stored| match stored {
                            Some(n) => {
                                format!("{n} events are stored above {to} and stay as they are")
                            }
                            None => format!("rows already stored stay {from}"),
                        },
                    ),
                );
                said
            }
        }
    }

    /// What is stored above the new level, in the words of `stay`, and the `prune` that frees its space.
    fn freed(
        &self,
        it: &str,
        list: &str,
        stored: Option<&Stored>,
        to: &str,
        stay: impl Fn(Option<String>) -> String,
    ) -> Vec<Effect> {
        let prune = |kinds: &str| Some(format!("bigbrotr prune --kinds {kinds}{to}"));
        let frees = "; the file never deletes. Once it is applied, this frees";
        vec![match stored {
            Some(stored) if stored.events == 0 => {
                let above = match self.to {
                    Level::Skip => String::new(),
                    to => format!(" above {}", level_name(to)),
                };
                effect(format!("no event of {it} is stored{above}"), None)
            }
            Some(stored) => effect(
                format!(
                    "{}{frees} {} (estimate):",
                    stay(Some(thousands(stored.events))),
                    about_bytes(stored.bytes)
                ),
                prune(&stored.kinds),
            ),
            None => effect(format!("{}{frees} their space:", stay(None)), prune(list)),
        }]
    }
}
