//! Property: the binary names the version of its package, and wrong usage exits 2.
//! Source of truth: the version in the workspace manifest, read by Cargo at build time.

use std::process::Command;

#[test]
fn version_names_the_package_version() {
    let out = Command::new(env!("CARGO_BIN_EXE_bigbrotr"))
        .arg("--version")
        .output()
        .unwrap();
    assert!(out.status.success());
    assert_eq!(
        String::from_utf8(out.stdout).unwrap(),
        format!("bigbrotr {}\n", env!("CARGO_PKG_VERSION"))
    );
}

#[test]
fn wrong_usage_exits_2() {
    let out = Command::new(env!("CARGO_BIN_EXE_bigbrotr"))
        .arg("--no-such-flag")
        .output()
        .unwrap();
    assert_eq!(out.status.code(), Some(2));
}
