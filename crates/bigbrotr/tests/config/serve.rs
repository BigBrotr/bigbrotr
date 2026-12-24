//! `[serve]` in `config check` (docs/spec/config.md#serve): the defaults, the values in force and the refusals.

use bigbrotr_serve::settings::{Access, Settings, Surface};

use super::*;
use crate::config::Service;
use crate::config::role::for_role;

/// A file with the two active keys, then `serve` as the table `[serve]`.
fn with(case: &str, serve: &str) -> PathBuf {
    named(
        &format!("serve-{case}"),
        &format!(
            "[collect]\nrelays = [\"wss://relay.example.com\"]\n[resources]\nmemory = \"11GB\"\n[serve]\n{serve}\n"
        ),
    )
}

/// What the role serve starts with from `path`.
fn settings(path: &Path) -> Settings {
    let start = for_role(path, Service::Serve, today(), Some(Ok(fixture(3_000_000))));
    start.unwrap_or_else(|e| panic!("{e:?}")).config.serve
}

/// The values of `[serve]` as `config check` shows them: key and value.
fn rows(doc: &Value) -> Vec<(String, Value)> {
    let values = doc["values"].as_array().unwrap();
    let of_serve = values
        .iter()
        .filter(|v| v["key"].as_str().unwrap().starts_with("serve."));
    of_serve
        .map(|v| (v["key"].as_str().unwrap().to_owned(), v["value"].clone()))
        .collect()
}

/// Property: with no `[serve]`, or an empty one, serve is private, takes no other origin, trusts no proxy and opens the
/// pages, the API and the archive relay, and `config check` shows no row of it; each key that the file sets has one row with its value in
/// one form. Source of truth: the column "Default" of docs/spec/config.md#serve and the browser form of an origin
/// (scheme, host in lower case, no default port).
#[test]
fn serve_defaults() {
    let plain =
        "[collect]\nrelays = [\"wss://relay.example.com\"]\n[resources]\nmemory = \"11GB\"\n";
    for path in [named("serve-none", plain), with("empty", "")] {
        let serve = settings(&path);
        assert_eq!(serve.access, Access::Private);
        assert_eq!(serve.allowed_origins, []);
        assert_eq!(serve.trusted_proxies, []);
        assert_eq!(serve.surfaces, Surface::ALL);
        assert_eq!(serve.url, None);
        let (code, doc) = check(&path, &["--strict"]);
        assert_eq!((code, rows(&doc)), (0, vec![]), "{doc}");
    }

    let set = with(
        "set",
        "access = \"public\"\nallowed_origins = [\"https://App.example.org:443\", \"https://app.example.org\"]\n\
         trusted_proxies = [\"10.0.0.5\", \"2001:db8::/32\"]\nsurfaces = [\"api\", \"web\"]",
    );
    let (code, doc) = check(&set, &[]);
    assert_eq!(code, 0, "{doc}");
    let row = |key: &str, value: Value| (format!("serve.{key}"), value);
    assert_eq!(
        rows(&doc),
        [
            row("access", "public".into()),
            row("allowed_origins", vec!["https://app.example.org"].into()),
            row("trusted_proxies", vec!["10.0.0.5", "2001:db8::/32"].into()),
            row("surfaces", vec!["web", "api"].into()),
        ]
    );
    assert_eq!(settings(&set).access, Access::Public);
}

/// Property: each value that `[serve]` cannot have exits 2 with one error that names its key and its line, says what to
/// write, and shows no part of a token, of a password or of the path of a URL. Source of truth: the column "Values" of docs/spec/config.md#serve and the rules of #errors.
#[test]
fn serve_errors() {
    #[rustfmt::skip]
    let cases = [
        ("open", "access = \"open\"", "access", "access", "\"private\""),
        ("bool", "access = true", "access", "access", "\"private\""),
        ("case", "access = \"Public\"", "access", "access", "\"public\""),
        ("token", "access = \"bbt_5ec4e75ec4e7\"", "access", "access", "not shown"),
        ("star", "allowed_origins = [\"*\"]", "origin", "allowed_origins[0]", "one origin"),
        ("path", "allowed_origins = [\"https://a.example.org\", \"https://b.example.org/5ec4e7\"]", "origin", "allowed_origins[1]", "no path"),
        ("user", "allowed_origins = [\"https://u:5ec4e7@b.example.org\"]", "origin", "allowed_origins[0]", "write"),
        ("list", "allowed_origins = \"https://a.example.org\"", "type", "allowed_origins", "write a list"),
        ("number", "trusted_proxies = [10]", "type", "trusted_proxies[0]", "write"),
        ("name", "trusted_proxies = [\"proxy.example.org\"]", "proxy-address", "trusted_proxies[0]", "IP address"),
        ("everyone", "trusted_proxies = [\"0.0.0.0/0\"]", "proxy-address", "trusted_proxies[0]", "every address"),
        ("everyone6", "trusted_proxies = [\"::/0\"]", "proxy-address", "trusted_proxies[0]", "every address"),
        ("host-bits", "trusted_proxies = [\"10.0.0.5/8\"]", "proxy-address", "trusted_proxies[0]", "\"10.0.0.0/8\""),
        ("prefix", "trusted_proxies = [\"10.0.0.0/33\"]", "proxy-address", "trusted_proxies[0]", "CIDR"),
        ("surface", "surfaces = [\"web\", \"admin\"]", "surface", "surfaces[1]", "\"api\" and \"relay\""),
        ("none", "surfaces = []", "surface", "surfaces", "remove the line"),
        ("scheme", "url = \"https://observatory.example.org/5ec4e7\"", "url-rules", "url", "wss://observatory.example.org/relay"),
        ("local", "url = \"ws://127.0.0.1:7070/relay\"", "url-rules", "url", "at which clients reach"),
        ("password", "url = \"wss://u:5ec4e7@observatory.example.org/relay\"", "credentials", "url", "at which clients reach"),
        ("url-list", "url = [\"wss://observatory.example.org/relay\"]", "type", "url", "at which clients reach"),
        ("unknown", "acces = \"public\"", "unknown-key", "acces", "access"),
    ];
    for (case, line, rule, key, says) in cases {
        let path = with(case, line);
        let (code, doc) = check(&path, &[]);
        let errors = doc["errors"].as_array().unwrap();
        let [error] = &errors[..] else {
            panic!("{case}: {doc}");
        };
        assert_eq!((code, &error["rule"]), (2, &rule.into()), "{case}: {error}");
        assert_eq!(error["line"], 6, "{case}");
        assert!(
            error["key"].as_str().unwrap().ends_with(key),
            "{case}: {error}"
        );
        assert!(
            error["message"].as_str().unwrap().contains(says),
            "{case}: {error}"
        );
        let all = format!("{doc}{}", shown(&path, &[]).1);
        assert!(!all.contains("5ec4e7"), "{case}: {all}");
    }
    let whole = named(
        "serve-text",
        "serve = \"bbt_5ec4e75ec4e7\"\n[collect]\nrelays = [\"wss://relay.example.com\"]\n[resources]\nmemory = \"11GB\"\n",
    );
    let (code, doc) = check(&whole, &[]);
    assert_eq!(
        (code, &doc["errors"][0]["rule"]),
        (2, &"type".into()),
        "{doc}"
    );
    assert!(!doc.to_string().contains("5ec4e7"), "{doc}");
}

/// Property: the `url` stands in the settings of serve, of the census and of collect in its canonical form; a list of
/// relays that holds it is refused, at its line; a public archive relay without it is a warning, and none when the file
/// is private or turns the surface off. Source of truth: docs/spec/config.md#serve (the row `url`) and #errors.
#[test]
fn serve_url() {
    let own = "url = \"WSS://Observatory.example.org:443/relay\"";
    let path = with("url", own);
    let (code, doc) = check(&path, &["--strict"]);
    let url = "wss://observatory.example.org/relay";
    assert_eq!(code, 0, "{doc}");
    assert_eq!(rows(&doc), [("serve.url".to_owned(), url.into())]);
    for service in [Service::Serve, Service::Census, Service::Collect] {
        let start = for_role(&path, service, today(), Some(Ok(fixture(3_000_000))));
        let config = start.unwrap_or_else(|e| panic!("{e:?}")).config;
        assert_eq!(config.serve.url.unwrap().as_str(), url);
    }

    let listed = named(
        "serve-listed",
        &format!(
            "[collect]\nrelays = [\"wss://relay.example.com\", \"{url}\"]\n[resources]\nmemory = \"11GB\"\n[serve]\n{own}\n"
        ),
    );
    let (code, doc) = check(&listed, &[]);
    let error = &doc["errors"][0];
    assert_eq!((code, &error["rule"]), (2, &"relay-url".into()), "{doc}");
    assert_eq!(
        (&error["key"], &error["line"]),
        (&"collect.relays".into(), &2.into())
    );

    let public = "access = \"public\"";
    for (case, lines, warnings) in [
        ("public", public.to_owned(), 1),
        ("public-empty", format!("{public}\nurl = \"\""), 1),
        ("public-url", format!("{public}\n{own}"), 0),
        ("public-off", format!("{public}\nsurfaces = [\"web\"]"), 0),
        ("private", "surfaces = [\"relay\"]".to_owned(), 0),
    ] {
        let (_, doc) = check(&with(&format!("url-{case}"), &lines), &[]);
        let of_url = doc["warnings"].as_array().unwrap().iter();
        let of_url = of_url.filter(|w| w["rule"] == "relay-url").count();
        assert_eq!(of_url, warnings, "{case}: {doc}");
    }
}
