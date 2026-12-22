//! A command of the binary on a terminal.

use std::process::{Command, Stdio};

/// `bigbrotr args` on the pseudo-terminal of util-linux `script`, which writes `input` to it, with the variables that
/// `set` gives the process: what the terminal shows, the questions and the answers in one text, with the exit code of
/// the binary (`-e`).
pub(crate) fn run(
    args: &[&str],
    input: &str,
    set: impl FnOnce(&mut Command),
) -> (Option<i32>, String) {
    // `script` runs the line with `sh -c`: each argument in single quotes, none of which holds one.
    let line = std::iter::once(env!("CARGO_BIN_EXE_bigbrotr"))
        .chain(args.iter().copied())
        .inspect(|a| assert!(!a.contains('\''), "{a}"))
        .map(|a| format!("'{a}'"))
        .collect::<Vec<_>>()
        .join(" ");
    let mut script = Command::new("script");
    script.args(["-qec", &line, "/dev/null"]);
    set(&mut script);
    let mut child = script
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::inherit())
        .spawn()
        .unwrap();
    // The end of the pipe is the end of the input of the terminal.
    std::io::Write::write_all(&mut child.stdin.take().unwrap(), input.as_bytes()).unwrap();
    let out = child.wait_with_output().unwrap();
    (
        out.status.code(),
        String::from_utf8_lossy(&out.stdout).into_owned(),
    )
}
