use super::version;

/// A build that is no release names its commit, and nothing that git does not print is a commit: a cut value gave a build
/// that calls itself a release, and a line end would start another header.
#[test]
fn a_build_names_its_commit() {
    let commit = "8ecf9941e561488f8b8ace105184317f44249643";
    assert_eq!(version("0.9.0", None).as_deref(), Some("0.9.0"));
    let named = version("0.9.0", Some(commit));
    assert_eq!(named.as_deref(), Some("0.9.0+8ecf994"));
    for bad in [
        &commit[..39],
        &format!("{commit}0"),
        &commit.to_uppercase(),
        "",
        "0.9.0",
        &format!("{}\r\nX-Installation: 7", &commit[..21]),
    ] {
        assert_eq!(version("0.9.0", Some(bad)), None, "{bad:?}");
    }
}
