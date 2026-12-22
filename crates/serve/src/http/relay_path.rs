//! Relay URLs inside the path of a route (docs/spec/api.md#relay-path). The path of a relay comes from strangers, so
//! a sub-resource follows the reserved segment `-`. `path` writes the relay part, `split` reads it back from the raw
//! path, before any percent-decoding.

use bigbrotr_core::url::{RelayUrl, canonical};

/// The segment between a relay and its sub-resource.
const SEPARATOR: &str = "-";
/// A segment of the relay itself that equals the separator.
const ESCAPED_SEPARATOR: &str = "%2D";

/// The relay part of a path: `wss/example.com/%2D/x` for `wss://example.com/-/x`.
fn path(relay: &RelayUrl) -> String {
    let (scheme, rest) = relay
        .as_str()
        .split_once("://")
        .unwrap_or(("", relay.as_str()));
    let rest = rest.replace('%', "%25");
    let segments: Vec<String> = rest
        .split('/')
        .enumerate()
        .map(|(i, segment)| match segment {
            SEPARATOR => ESCAPED_SEPARATOR.to_owned(),
            // The host: the only brackets that a substitution names are those of an IPv6 address.
            host if i == 0 => host.replace('[', "%5B").replace(']', "%5D"),
            other => other.to_owned(),
        })
        .collect();
    format!("{scheme}/{}", segments.join("/"))
}

/// The link to a relay below `prefix` (`/v1/relays`, `/v1/stats/relays`, `/relays`), or to its sub-resource `sub`
/// (`checks`). Every link to a relay is written here.
pub fn link(prefix: &str, relay: &RelayUrl, sub: Option<&str>) -> String {
    let relay = path(relay);
    match sub {
        Some(sub) => format!("{prefix}/{relay}/{SEPARATOR}/{sub}"),
        None => format!("{prefix}/{relay}"),
    }
}

/// The relay and the raw sub-resource of `tail`, the part of a raw path that begins with `ws/` or `wss/`. `None` when
/// the relay part is not the path of a canonical URL, so it names no relay of the registry.
pub(super) fn split(tail: &str) -> Option<(RelayUrl, Option<&str>)> {
    let (scheme, rest) = tail.split_once('/')?;
    let (relay, sub) = cut(rest);
    let relay: Vec<String> = relay
        .split('/')
        .map(|segment| match segment {
            ESCAPED_SEPARATOR => SEPARATOR.to_owned(),
            other => other
                .replace("%5B", "[")
                .replace("%5D", "]")
                .replace("%25", "%"),
        })
        .collect();
    let url = format!("{scheme}://{}", relay.join("/"));
    let relay = canonical(&url).ok().filter(|r| r.as_str() == url)?;
    Some((relay, sub))
}

/// `rest` before and after its first segment that is exactly the separator.
fn cut(rest: &str) -> (&str, Option<&str>) {
    let mut start = 0;
    for segment in rest.split('/') {
        let end = start + segment.len();
        if segment == SEPARATOR {
            return (
                rest.get(..start.saturating_sub(1)).unwrap_or_default(),
                Some(rest.get(end + 1..).unwrap_or_default()),
            );
        }
        start = end + 1;
    }
    (rest, None)
}

#[cfg(test)]
mod tests {
    use super::*;

    // Property: the relay part of a path is the written form of the specification, and it reads back as the same
    // relay with the same sub-resource. Source of truth: the block of paths of docs/spec/api.md#relay-path.
    #[test]
    fn written_forms() {
        for (url, sub, written) in [
            (
                "wss://relay.primal.net",
                None,
                "/v1/relays/wss/relay.primal.net",
            ),
            (
                "wss://relay.primal.net",
                Some("checks"),
                "/v1/relays/wss/relay.primal.net/-/checks",
            ),
            (
                "wss://example.com/checks",
                None,
                "/v1/relays/wss/example.com/checks",
            ),
            (
                "wss://example.com/checks",
                Some("sessions"),
                "/v1/relays/wss/example.com/checks/-/sessions",
            ),
            (
                "wss://example.com:4443/nostr",
                Some("docs/1f0c"),
                "/v1/relays/wss/example.com:4443/nostr/-/docs/1f0c",
            ),
            (
                "ws://[2606:4700:4700::1111]:7777",
                Some("sessions"),
                "/v1/relays/ws/%5B2606:4700:4700::1111%5D:7777/-/sessions",
            ),
            (
                "wss://example.com/-/x",
                None,
                "/v1/relays/wss/example.com/%2D/x",
            ),
            (
                "wss://example.com/%2D",
                None,
                "/v1/relays/wss/example.com/%252D",
            ),
            (
                "wss://example.com/%25",
                None,
                "/v1/relays/wss/example.com/%2525",
            ),
            (
                "wss://example.com/a[b]",
                None,
                "/v1/relays/wss/example.com/a[b]",
            ),
        ] {
            let relay = canonical(url).unwrap();
            assert_eq!(relay.as_str(), url, "a canonical URL");
            assert_eq!(link("/v1/relays", &relay, sub), written);
            let tail = written.strip_prefix("/v1/relays/").unwrap();
            assert_eq!(split(tail), Some((relay, sub)), "{written}");
        }
    }

    // Property: a path that no canonical URL writes names no relay: it is never read as another relay.
    // Source of truth: the URL rules of docs/spec/census.md#url-rules (R2, R5, R6, R7, R10).
    #[test]
    fn no_other_spelling() {
        for tail in [
            "wss/",
            "wss/-/checks",
            "wss/EXAMPLE.com",
            "wss/example.com/",
            "wss/example.com//checks",
            "wss/example.com:443",
            "wss/example.com/..",
            "wss/example.com/../other.com",
            "wss/example.com%2Fchecks",
            "wss/user@example.com",
            "wss/127.0.0.1",
            "wss/example.com?x",
            "https/example.com",
        ] {
            assert_eq!(split(tail), None, "{tail}");
        }
    }

    // Property: every separator after the first belongs to the sub-resource. Source of truth: "splits at the first
    // segment that is exactly `-`" (docs/spec/api.md#relay-path).
    #[test]
    fn first_separator() {
        let relay = canonical("wss://example.com").unwrap();
        for (tail, sub) in [
            ("wss/example.com/-/docs/-/x", "docs/-/x"),
            ("wss/example.com/-/", ""),
            ("wss/example.com/-", ""),
        ] {
            assert_eq!(split(tail), Some((relay.clone(), Some(sub))), "{tail}");
        }
    }
}
