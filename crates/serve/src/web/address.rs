//! The address of a page whose parameters are those of its document: every link that changes one of them is written here.

use bigbrotr_core::url::escape;

/// The parameters of a page, decoded, in the order of the reader.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(super) struct Address(pub(super) Vec<(String, String)>);

impl Address {
    /// What a form sends holds each of its fields, also the empty ones, and a person writes `1, 30023`: an address has
    /// neither. A tag can have an empty value (`#d=`), so it goes only with another field that is empty; so does the
    /// order that a list has without one.
    pub(super) fn of(given: &[(String, String)]) -> Address {
        let is_tag = |name: &str| name.starts_with('#');
        let is_form = given.iter().any(|(n, v)| !is_tag(n) && v.trim().is_empty());
        let clean = |(name, value): &(String, String)| {
            let value = match name.as_str() {
                "ids" | "authors" | "kinds" | "name" => {
                    let values = value.split(',').map(str::trim).filter(|v| !v.is_empty());
                    values.collect::<Vec<_>>().join(",")
                }
                tag if is_tag(tag) => value.clone(),
                _ => value.trim().to_owned(),
            };
            let is_default = name == "sort" && value == "created_at";
            let is_left_out = value.is_empty() || is_default;
            (!is_form || !is_left_out).then(|| (name.clone(), value))
        };
        Address(given.iter().filter_map(clean).collect())
    }

    /// The bytes of the parameters. The cursor is none of them: the next page of a list has the form of the first one.
    pub(super) fn bytes(&self) -> usize {
        let own = self.0.iter().filter(|(name, _)| name != "cursor");
        own.map(|(name, value)| name.len() + value.len() + 2).sum()
    }

    pub(super) fn has(&self, name: &str) -> bool {
        self.0.iter().any(|(n, _)| n == name)
    }

    /// The values of `name` as the reader gave them.
    pub(super) fn values<'a>(&'a self, name: &'a str) -> impl Iterator<Item = &'a str> {
        let named = self.0.iter().filter(move |(n, _)| n == name);
        named.map(|(_, value)| value.as_str())
    }

    /// `path` with these parameters, but `without` some and `with` others in place of their own. An empty value of
    /// `with` leaves its parameter out.
    pub(super) fn to(&self, path: &str, without: &[&str], with: &[(&str, &str)]) -> String {
        let own = self.0.iter().map(|(n, v)| (n.as_str(), v.as_str()));
        let kept = own.filter(|(n, _)| !without.contains(n) && with.iter().all(|(w, _)| w != n));
        let new = with.iter().copied().filter(|(_, value)| !value.is_empty());
        let query: Vec<String> = kept
            .chain(new)
            .map(|(name, value)| format!("{}={}", escape(name), escape(value)))
            .collect();
        if query.is_empty() {
            path.to_owned()
        } else {
            format!("{path}?{}", query.join("&"))
        }
    }
}

#[cfg(test)]
mod tests {
    use bigbrotr_query::Filter;

    use super::*;
    use crate::http::params;

    // Property: what a form sends for a filter is the address of that filter, a value of a tag keeps each of its bytes,
    // and the parameters of the API come back from the address. Source of truth: the queries, by hand, and
    // `Filter::of_parameters`, the parser of `/v1/events`.
    #[test]
    fn a_form_gives_the_address_of_its_filter() {
        for (sent, wanted) in [
            (
                "ids=&authors=&kinds=1%2C+30023&%23t=&since=&sort=created_at",
                "/events?kinds=1,30023",
            ),
            (
                "ids=&kinds=&%23t=+a%2Cb&limit=10&sort=arrived_ms",
                "/events?%23t=%20a,b&limit=10&sort=arrived_ms",
            ),
            ("ids=&authors=&kinds=", "/events"),
            ("%23d=", "/events?%23d="),
            ("kinds=1&sort=created_at", "/events?kinds=1&sort=created_at"),
        ] {
            let address = Address::of(&params::pairs(sent).unwrap());
            assert_eq!(address.to("/events", &[], &[]), wanted, "{sent}");
            let again = params::pairs(wanted.split_once('?').map_or("", |(_, q)| q)).unwrap();
            assert_eq!(again, address.0, "{sent}");
            assert_eq!(Address::of(&again), address, "{sent}");
            Filter::of_parameters(&again, 0).unwrap();
        }
    }

    // Property: a link keeps the other parameters, and leaves out the one that gets no value. Source of truth: by hand.
    #[test]
    fn a_link_changes_one_parameter() {
        let address = Address::of(&params::pairs("network=tor&state=active&cursor=x").unwrap());
        let to = |with: &[(&str, &str)]| address.to("/coverage", &["cursor"], with);
        assert_eq!(to(&[]), "/coverage?network=tor&state=active");
        assert_eq!(
            to(&[("network", "tor,i2p")]),
            "/coverage?state=active&network=tor,i2p"
        );
        assert_eq!(to(&[("network", "")]), "/coverage?state=active");
    }
}
