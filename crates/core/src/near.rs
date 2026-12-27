//! The name that a person meant who wrote another word: the terminal and the API offer it beside their refusal.

/// The one of `names` that is nearest to `word`: at most a third of its characters are added, left out, another one or in
/// the place of its neighbour, and always one may be. Of two characters it is only the start of a name. `None` for a word
/// that is near to none, or of one character.
pub fn near<'a>(word: &str, names: impl IntoIterator<Item = &'a str>) -> Option<&'a str> {
    let length = word.chars().count();
    // a longer word is no name with a slip, and each step costs its length
    if !(2..=64).contains(&length) {
        return None;
    }
    let names = names.into_iter();
    let names = names.filter(|name| length > 2 || name.starts_with(word));
    let most = (length / 3).max(1);
    let names = names.map(|name| (steps(word, name), name));
    let near = names.filter(|(steps, _)| *steps <= most);
    near.min_by_key(|(steps, _)| *steps).map(|(_, name)| name)
}

/// The characters to add, to leave out or to change, and the neighbours to swap, that make `b` of `a`: the distance of
/// Damerau and Levenshtein, where no character moves twice.
fn steps(a: &str, b: &str) -> usize {
    let (a, b): (Vec<char>, Vec<char>) = (a.chars().collect(), b.chars().collect());
    let mut row: Vec<usize> = (0..=b.len()).collect();
    let mut above = row.clone();
    for (i, x) in a.iter().enumerate() {
        let mut next = vec![i + 1; b.len() + 1];
        for (j, y) in b.iter().enumerate() {
            let changed = row[j] + usize::from(x != y);
            let mut least = changed.min(row[j + 1] + 1).min(next[j] + 1);
            if i > 0 && j > 0 && *x == b[j - 1] && a[i - 1] == *y {
                least = least.min(above[j - 1] + 1);
            }
            next[j + 1] = least;
        }
        above = std::mem::replace(&mut row, next);
    }
    row[b.len()]
}

#[cfg(test)]
mod tests {
    use super::*;

    // Property: a word with one slip gives the name, the nearest one first, and a word that is no slip of a name gives
    // none, whatever its length. Source of truth: the pairs, by hand.
    #[test]
    fn a_slip_has_its_name() {
        let names = [
            "ids", "authors", "kinds", "since", "until", "limit", "relay",
        ];
        for (word, name) in [
            ("kind", Some("kinds")),
            ("knids", Some("kinds")),
            ("author", Some("authors")),
            ("autors", Some("authors")),
            ("limits", Some("limit")),
            ("relays", Some("relay")),
            ("id", Some("ids")),
            ("ds", None),
            ("un", None),
            ("i", None),
            ("", None),
            ("tags", None),
            ("color", None),
            ("é", None),
        ] {
            assert_eq!(near(word, names), name, "{word}");
        }
        assert_eq!(near(&"kinds".repeat(10_000), names), None);
        assert_eq!(near("kinds", []), None);
        assert_eq!((steps("kitten", "sitting"), steps("", "abc")), (3, 3));
        assert_eq!((steps("ab", "ba"), steps("abcd", "badc")), (1, 2));
    }
}
