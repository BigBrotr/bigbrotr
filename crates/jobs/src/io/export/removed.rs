//! What this installation removed on purpose from the rows of a folder (docs/spec/data.md#export-removed): without it a
//! month that is not there reads as a month in which the relays had nothing.

use std::collections::{BTreeMap, BTreeSet};

use bigbrotr_core::Level;
use bigbrotr_core::time::Partition;
use bigbrotr_store::Store;
use bigbrotr_store::ops::prune::{self, Past, Took, named_kinds};

use super::rows::Select;
use crate::Error;
use crate::io::folder::{BEFORE_2020, By, FROM_2040, Gone, Removed, month_of};

/// The actions that took a row which `select` names, those of one form as one.
pub(super) async fn removed(store: &Store, select: &Select) -> Result<Vec<Removed>, Error> {
    Ok(of(prune::past(store).await?, select))
}

fn of(past: Vec<Past>, select: &Select) -> Vec<Removed> {
    let inside = |month: &Partition| {
        *month.seconds().start() <= select.to && *month.seconds().end() >= select.from
    };
    let asked = |kind: u16, before: Option<Partition>| {
        (select.kinds.is_empty() || select.kinds.contains(&kind))
            && before.is_none_or(|month| *month.seconds().start() > select.from)
    };
    // By time: the partition from 2040 has the value 1.
    type Months = BTreeSet<(u64, String)>;
    let named = |months: Vec<Partition>| -> Months {
        let months = months.into_iter().filter(inside);
        months
            .map(|month| (*month.seconds().start(), month_of(month)))
            .collect()
    };
    let mut found: BTreeMap<_, (Months, BTreeSet<u16>, i64)> = BTreeMap::new();
    for Past { took, at_ms } in past {
        let (none, no_kind) = (Months::new(), None::<u16>);
        let (gone, by, months, kind, before, to) = match took {
            Took::Months(of) => (Gone::Events, By::Month, named(of), no_kind, None, None),
            Took::Provenance(of) => (Gone::Sightings, By::Month, named(of), no_kind, None, None),
            Took::Kind { kind, before } if asked(kind, before) => {
                (Gone::Events, By::Kind, none, Some(kind), before, None)
            }
            Took::Level { kind, to, before } if asked(kind, before) => {
                (Gone::Content, By::Kind, none, Some(kind), before, Some(to))
            }
            Took::Kind { .. } | Took::Level { .. } => continue,
            Took::Author => (Gone::Events, By::Author, none, no_kind, None, None),
            Took::Id => (Gone::Events, By::Id, none, no_kind, None, None),
            Took::Import => (Gone::Events, By::Import, none, no_kind, None, None),
            Took::Marked { to } => (Gone::Content, By::Mark, none, no_kind, None, Some(to)),
        };
        if by == By::Month && months.is_empty() {
            continue;
        }
        let one = found
            .entry((gone, by, before.map(month_of), to.map(Level::as_str)))
            .or_default();
        one.0.extend(months);
        one.1.extend(kind);
        one.2 = one.2.max(at_ms);
    }
    found
        .into_iter()
        .map(
            |((gone, by, before, to), (months, kinds, last_ms))| Removed {
                gone,
                by,
                months: (by == By::Month)
                    .then(|| months.into_iter().map(|(_, name)| name).collect()),
                kinds: (by == By::Kind).then(|| kinds.into_iter().collect()),
                before,
                to: to.map(str::to_owned),
                last_ms,
            },
        )
        .collect()
}

/// `the events of kind 4 before 2025-01, with their sightings`: what went, for a person.
pub(super) fn words(of: &Removed) -> String {
    let kinds = named_kinds(of.kinds.as_deref().unwrap_or_default());
    let before = of
        .before
        .as_ref()
        .map_or_else(String::new, |month| format!(" before {month}"));
    let whose = match of.by {
        By::Month => format!("of {}", spans(of.months.as_deref().unwrap_or_default())),
        By::Kind => format!("of {kinds}{before}"),
        By::Author => "of some authors".to_owned(),
        By::Id => "named one by one".to_owned(),
        By::Import => "that only an undone import had brought".to_owned(),
        By::Mark => "that were deleted, expired or vanished".to_owned(),
    };
    match (of.gone, of.to.as_deref()) {
        (Gone::Events, _) => format!("the events {whose}, with their sightings"),
        (Gone::Sightings, _) => format!("the sightings of the events {whose}"),
        (Gone::Content, Some("meta")) => {
            format!("the content, signature and tags of the events {whose}")
        }
        (Gone::Content, _) => format!("the content of the events {whose}"),
    }
}

/// `before 2020, 2024-11 → 2025-02, 2025-06`: months of `month_of` in their order.
fn spans(months: &[String]) -> String {
    let next = |month: &str| {
        let (year, m) = month.split_once('-')?;
        let (year, m) = (year.parse::<u32>().ok()?, m.parse::<u32>().ok()?);
        Some(format!("{:04}-{:02}", year + m / 12, m % 12 + 1))
    };
    let runs = months.chunk_by(|a, b| next(a).as_ref() == Some(b));
    let shown = |month: &String| match month.as_str() {
        BEFORE_2020 => "before 2020".to_owned(),
        FROM_2040 => "from 2040".to_owned(),
        month => month.to_owned(),
    };
    let texts = runs.filter_map(|run| match run {
        [] => None,
        [one] => Some(shown(one)),
        [first, .., last] => Some(format!("{} → {}", shown(first), shown(last))),
    });
    texts.collect::<Vec<_>>().join(", ")
}

#[cfg(test)]
mod tests {
    use bigbrotr_core::Level;
    use bigbrotr_core::time::Partition;

    use super::{Past, Select, Took, of, words};

    // Property: the actions of one form are one removal, with the time of the newest; one that names no row of the filter
    // is none; an author and an id have no name. Source of truth: docs/spec/data.md#export-removed, by hand.
    #[test]
    fn removals_of_a_filter() {
        let month = |value| Partition::new(value).unwrap();
        let level = |kind, to| Took::Level {
            kind,
            to,
            before: None,
        };
        let took = [
            Took::Months(vec![month(202_412), month(0), month(202_411)]),
            Took::Months(vec![month(202_501), month(202_503)]),
            Took::Provenance(vec![month(202_505)]),
            Took::Kind {
                kind: 4,
                before: Some(month(202_501)),
            },
            level(1059, Level::Lean),
            level(4, Level::Lean),
            level(7, Level::Meta),
            Took::Author,
            Took::Id,
            Took::Id,
            Took::Import,
            Took::Marked { to: Level::Meta },
        ];
        let past = || {
            let past = (1..).zip(took.clone());
            past.map(|(at_ms, took)| Past { took, at_ms }).collect()
        };
        let all = Select::everything();
        let texts: Vec<(String, i64)> = of(past(), &all)
            .iter()
            .map(|one| (words(one), one.last_ms))
            .collect();
        let expected = [
            (
                "the events of before 2020, 2024-11 → 2025-01, 2025-03, with their sightings",
                2,
            ),
            (
                "the events of kind 4 before 2025-01, with their sightings",
                4,
            ),
            ("the events of some authors, with their sightings", 8),
            ("the events named one by one, with their sightings", 10),
            (
                "the events that only an undone import had brought, with their sightings",
                11,
            ),
            ("the sightings of the events of 2025-05", 3),
            ("the content of the events of kinds 4, 1059", 6),
            ("the content, signature and tags of the events of kind 7", 7),
            (
                "the content, signature and tags of the events that were deleted, expired or vanished",
                12,
            ),
        ]
        .map(|(text, at)| (text.to_owned(), at));
        assert_eq!(texts, expected);

        let (from, to) = month(202_501).seconds().into_inner();
        let january = Select {
            kinds: vec![1, 7],
            from,
            to,
            ..Select::everything()
        };
        let of_january: Vec<String> = of(past(), &january).iter().map(words).collect();
        assert_eq!(
            of_january[..2],
            [
                "the events of 2025-01, with their sightings",
                "the events of some authors, with their sightings",
            ]
        );
        assert!(of_january.iter().all(|text| !text.contains("kind 4")));
    }
}
