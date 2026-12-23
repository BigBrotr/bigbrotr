//! `bigbrotr completions <shell>` (docs/spec/cli.md#short-commands): the scripts of the three shells.

use std::io::Write;
use std::process::{Command, Output, Stdio};

fn bigbrotr(args: &[&str]) -> Output {
    let mut cmd = Command::new(env!("CARGO_BIN_EXE_bigbrotr"));
    cmd.args(args).stdin(Stdio::null()).output().unwrap()
}

/// The subcommands that the help of `path` lists, but `help`.
fn subcommands(path: &[&str]) -> Vec<String> {
    let help = bigbrotr(&[path, &["--help"]].concat());
    assert_eq!(help.status.code(), Some(0), "{path:?}");
    let help = String::from_utf8(help.stdout).unwrap();
    let Some((_, list)) = help.split_once("\nCommands:\n") else {
        return Vec::new();
    };
    // A longer text goes on in lines with a deeper indent.
    let names = list.lines().take_while(|l| !l.is_empty());
    let names = names.filter(|l| l.starts_with("  ") && !l.starts_with("   "));
    names
        .map(|l| l.split_whitespace().next().unwrap().to_owned())
        .filter(|name| name != "help")
        .collect()
}

// Property: the script of each shell names every subcommand of `bigbrotr --help` and of the help of each group, and
// exits 0; a shell with no script exits 2 and prints no script. Source of truth: the help screens of the binary.
#[test]
fn completions_name_every_subcommand() {
    let mut names = subcommands(&[]);
    assert!(names.len() > 20, "{names:?}");
    for group in names.clone() {
        names.extend(subcommands(&[&group]));
    }
    assert!(names.iter().any(|n| n == "env"), "{names:?}");
    for shell in ["bash", "zsh", "fish"] {
        let out = bigbrotr(&["completions", shell]);
        assert_eq!(out.status.code(), Some(0), "{shell}");
        let script = String::from_utf8(out.stdout).unwrap();
        let word = |c: char| !(c.is_alphanumeric() || c == '-');
        for name in &names {
            assert!(script.split(word).any(|w| w == name), "{shell}: {name}");
        }
    }
    let out = bigbrotr(&["completions", "tcsh"]);
    assert_eq!((out.status.code(), out.stdout.len()), (Some(2), 0));
}

// Property: a reader that closes the pipe early (`| head -1`) ends the command with no error. Source of truth: the exit
// code and stderr of the command.
#[test]
fn completions_into_a_closed_pipe() {
    let script = "\"$0\" completions bash | head -c 1; echo \" ${PIPESTATUS[0]}\"";
    let mut cmd = Command::new("bash");
    let out = cmd
        .args(["-c", script, env!("CARGO_BIN_EXE_bigbrotr")])
        .output()
        .unwrap();
    let text = String::from_utf8(out.stdout).unwrap();
    assert_eq!(text, "_ 0\n", "{}", String::from_utf8_lossy(&out.stderr));
    assert_eq!(out.stderr, b"");
}

// Property: bash loads the script, and then completes a subcommand and the value of an argument. Source of truth: bash.
#[test]
fn completions_work_in_bash() {
    let script = bigbrotr(&["completions", "bash"]).stdout;
    let mut bash = Command::new("bash")
        .args(["--norc", "-s"])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .spawn()
        .unwrap();
    let mut stdin = bash.stdin.take().unwrap();
    stdin.write_all(&script).unwrap();
    for (words, before) in [("config e", "config"), ("completions z", "completions")] {
        writeln!(
            stdin,
            "COMP_WORDS=(bigbrotr {words}) COMP_CWORD=2 COMPREPLY=()\n\
             _bigbrotr bigbrotr \"${{COMP_WORDS[2]}}\" {before}; echo \"${{COMPREPLY[*]}}\""
        )
        .unwrap();
    }
    drop(stdin);
    let out = bash.wait_with_output().unwrap();
    assert_eq!(String::from_utf8(out.stdout).unwrap(), "env\nzsh\n");
}
