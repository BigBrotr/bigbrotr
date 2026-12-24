//! A command of the binary on a terminal.

use std::io::{Read, Write};
use std::process::{Child, Command, Stdio};

/// `bigbrotr args` on the pseudo-terminal of util-linux `script`, which writes `input` to it, with the variables that
/// `set` gives the process: what the terminal shows, the questions and the answers in one text, with the exit code of
/// the binary (`-e`).
pub(crate) fn run(
    args: &[&str],
    input: &str,
    set: impl FnOnce(&mut Command),
) -> (Option<i32>, String) {
    let mut child = spawn(args, set);
    // The end of the pipe is the end of the input of the terminal.
    let mut stdin = child.stdin.take().unwrap();
    stdin.write_all(input.as_bytes()).unwrap();
    drop(stdin);
    ended(child, Vec::new())
}

/// `run` with `input` typed after `act`, which runs while the command waits at `question`.
#[allow(dead_code)]
pub(crate) async fn answer(
    args: &[&str],
    question: &str,
    act: impl AsyncFnOnce(),
    input: &str,
    set: impl FnOnce(&mut Command),
) -> (Option<i32>, String) {
    let mut open = Open::new(args, set);
    open.until(question);
    act().await;
    open.typed(input)
}

/// A command that runs on a pseudo-terminal, and what the terminal has shown.
#[allow(dead_code)]
pub(crate) struct Open {
    child: Child,
    shown: Vec<u8>,
}

#[allow(dead_code)]
impl Open {
    pub(crate) fn new(args: &[&str], set: impl FnOnce(&mut Command)) -> Open {
        Open {
            child: spawn(args, set),
            shown: Vec::new(),
        }
    }

    /// Reads on until the terminal shows `text`, and gives what it showed since the last read.
    pub(crate) fn until(&mut self, text: &str) -> String {
        let from = self.shown.len();
        let mut byte = [0];
        while !self.shown[from..].ends_with(text.as_bytes()) {
            let read = self.child.stdout.as_mut().unwrap().read(&mut byte).unwrap();
            assert_eq!(read, 1, "{}", String::from_utf8_lossy(&self.shown));
            self.shown.push(byte[0]);
        }
        String::from_utf8_lossy(&self.shown[from..]).into_owned()
    }

    /// Types `input` and waits for the end: `run`.
    pub(crate) fn typed(mut self, input: &str) -> (Option<i32>, String) {
        let mut stdin = self.child.stdin.take().unwrap();
        stdin.write_all(input.as_bytes()).unwrap();
        drop(stdin);
        ended(self.child, self.shown)
    }
}

fn spawn(args: &[&str], set: impl FnOnce(&mut Command)) -> Child {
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
    script
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::inherit())
        .spawn()
        .unwrap()
}

/// The exit code, and `shown` with the rest of what the terminal shows. Each part goes to the output of the test when
/// it comes, so a command that never ends leaves the last line that it showed in the log of the runner.
fn ended(mut child: Child, mut shown: Vec<u8>) -> (Option<i32>, String) {
    eprint!("{}", String::from_utf8_lossy(&shown));
    let mut terminal = child.stdout.take().unwrap();
    let mut part = [0; 4_096];
    loop {
        let read = terminal.read(&mut part).unwrap();
        if read == 0 {
            break;
        }
        eprint!("{}", String::from_utf8_lossy(&part[..read]));
        shown.extend(&part[..read]);
    }
    (
        child.wait().unwrap().code(),
        String::from_utf8_lossy(&shown).into_owned(),
    )
}
