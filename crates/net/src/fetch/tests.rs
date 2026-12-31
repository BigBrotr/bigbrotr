use bigbrotr_core::url::Special;

use super::*;

fn at(s: &str) -> HttpUrl {
    HttpUrl::parse(s).unwrap()
}

/// Property: a reference resolves as RFC 3986, 5.2 says, the target keeps its query and loses its fragment, and
/// the relay of the target is the URL with the WebSocket scheme in canonical form. Source of truth: the examples
/// of RFC 3986, 5.4.1, written here by hand.
#[test]
fn references_resolve() {
    let base = at("https://a.example/b/c/d;p?q");
    for (reference, want) in [
        ("g", "https://a.example/b/c/g"),
        ("./g", "https://a.example/b/c/g"),
        ("g/", "https://a.example/b/c/g/"),
        ("/g", "https://a.example/g"),
        ("//g", "https://g/"),
        ("?y", "https://a.example/b/c/d;p?y"),
        ("g?y#s", "https://a.example/b/c/g?y"),
        ("", "https://a.example/b/c/d;p?q"),
        ("../../g", "https://a.example/g"),
        ("http://B.Example:80/x", "http://b.example/x"),
        ("https://b.example:8443/", "https://b.example:8443/"),
    ] {
        let next = base.join(reference).unwrap();
        assert_eq!(next.to_string(), want, "{reference}");
    }
    let next = base.join("https://b.example:8443/nostr/?k=v").unwrap();
    assert_eq!(next.relay().as_str(), "wss://b.example:8443/nostr");
    assert_eq!(next.target(), "/nostr/?k=v");
    assert_eq!(next.authority(), "b.example:8443");
}

/// Property: the NIP-11 URL of a relay is the relay with `https` for `wss` and `http` for `ws`, the path kept and
/// `/` for the root (docs/spec/census.md#checks, row `nip11`).
#[test]
fn nip11_url_of_a_relay() {
    for (relay, want) in [
        ("wss://relay.example.com", "https://relay.example.com/"),
        (
            "ws://relay.example.com:7777/nostr/v1",
            "http://relay.example.com:7777/nostr/v1",
        ),
        ("wss://[2a01:4f8::1]:444/", "https://[2a01:4f8::1]:444/"),
    ] {
        let url = HttpUrl::nip11(&canonical(relay).unwrap());
        assert_eq!(url.to_string(), want);
        assert_eq!(url.relay(), &canonical(relay).unwrap());
    }
}

/// Property: a target that a URL rule rejects is not followed, with that rule; a target at a literal blocked
/// address or `localhost` is `blocked-address`, every other one `http` with the status. Source of truth: the
/// URL rules R1 to R10 of docs/spec/census.md#url-rules with `http` and `https`.
#[test]
fn hostile_locations_refused() {
    let base = at("http://a.example/");
    let long = format!("/{}", "a".repeat(MAX_CHARS));
    for (location, rule) in [
        ("javascript:alert(1)", UrlError::Scheme),
        ("ftp://a.example/", UrlError::Scheme),
        ("wss://a.example/", UrlError::Scheme),
        ("https://user:pw@a.example/", UrlError::Userinfo),
        ("http://a.example:0/", UrlError::Port),
        ("http://a.example:65536/", UrlError::Port),
        ("http://[fe80::1%25eth0]/", UrlError::Host(HostError::Ipv6)),
        ("http://a b/", UrlError::Host(HostError::Name)),
        (
            "http://abc.onion/",
            UrlError::Overlay(bigbrotr_core::url::Network::Tor),
        ),
        (long.as_str(), UrlError::TooLong),
        (
            "http://localhost:7777/",
            UrlError::Special(Special::Localhost),
        ),
    ] {
        let got = base.redirect(302, Some(location.as_bytes()), 0);
        assert_eq!(
            got,
            Err(Fail::Redirect {
                status: 302,
                why: NotFollowed::Url(rule)
            }),
            "{location}"
        );
    }
    // Each numeric form of a blocked address is that address, as the guard reads it.
    for location in [
        "http://10.0.0.5/",
        "//10.0.0.5/",
        "http://0x7f.1/",
        "http://2130706433/",
        "http://%31%30.0.0.5/",
        "http://[::ffff:192.168.1.1]/",
    ] {
        let got = base
            .redirect(302, Some(location.as_bytes()), 0)
            .unwrap_err();
        assert_eq!(got.reason(), CheckReason::BlockedAddress, "{location}");
        assert_eq!(got.http_status(), None, "{location}");
    }
    // Bytes that are not UTF-8 never become a host.
    let got = base.redirect(302, Some(b"http://\xff\xfe.example/"), 0);
    assert!(
        matches!(
            got,
            Err(Fail::Redirect {
                why: NotFollowed::Url(UrlError::Host(_)),
                ..
            })
        ),
        "{got:?}"
    );
    // A path or a query that is not UTF-8 is percent-encoded and followed.
    let next = base.redirect(302, Some(b"/a\xff?b=\xfe"), 0).unwrap();
    assert_eq!(next.target(), "/a%EF%BF%BD?b=%EF%BF%BD");
}

/// Property: a 3xx with no `Location` is the answer, `http` with its status; `https` to `http` and the fourth
/// redirect are refused with `http` and the status; `http` to `https` is followed.
#[test]
fn redirect_rules() {
    let secure = at("https://a.example/");
    assert_eq!(secure.redirect(301, None, 0), Err(Fail::Http(301)));
    let down = secure
        .redirect(302, Some(b"http://a.example/"), 0)
        .unwrap_err();
    assert_eq!(down.reason(), CheckReason::Http);
    assert_eq!(down.http_status(), Some(302));
    assert_eq!(
        down.to_string(),
        "http 302: redirect not followed: https to http"
    );
    let up = at("http://a.example/")
        .redirect(308, Some(b"https://a.example/"), 0)
        .unwrap();
    assert!(up.relay().tls());
    assert!(secure.redirect(307, Some(b"/x"), MAX_REDIRECTS - 1).is_ok());
    assert_eq!(
        secure.redirect(307, Some(b"/x"), MAX_REDIRECTS),
        Err(Fail::Redirect {
            status: 307,
            why: NotFollowed::TooMany
        })
    );
}
