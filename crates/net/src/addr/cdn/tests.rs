use super::*;

const GOOD: &str = "104.16.0.0/13 cloudflare https://www.cloudflare.com/ips-v4\n";

/// Property: only a missing file ships as no range; a file that cannot be read, is not UTF-8 or has a bad line
/// fails the build, and a good file ships as it is. Source of truth: the files written here.
#[test]
fn bad_shipped_file_fails() {
    assert_eq!(
        shipped_text(Err(io::ErrorKind::NotFound.into())),
        Ok(String::new())
    );
    assert!(shipped_text(Err(io::ErrorKind::PermissionDenied.into())).is_err());
    let mut not_utf8 = b"# date: 2026-12-\xff\n".to_vec();
    not_utf8.extend_from_slice(GOOD.as_bytes());
    assert!(shipped_text(Ok(not_utf8)).is_err());
    let bad_line = format!("{GOOD}104.16.0.0/13 cloudflare\n");
    assert_eq!(
        shipped_text(Ok(bad_line.into_bytes())),
        Err("line 2: no source".to_owned())
    );
    assert_eq!(shipped_text(Ok(GOOD.into())), Ok(GOOD.to_owned()));
}
