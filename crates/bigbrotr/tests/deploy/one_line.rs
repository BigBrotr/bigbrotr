//! `deploy/install.sh`, the script of the short line (docs/spec/deploy.md#one-line), in the shells that `sh` is: dash,
//! bash, and the one of busybox. What it does before and around its one `docker run` is the subject here, so `docker` is a
//! program of the test on the PATH. On the real engine the docs job types the short line and the long one, and compares
//! the two folders (docs/guide/session.py).

use std::fs;
use std::os::unix::fs::{MetadataExt, PermissionsExt, symlink};
use std::path::{Path, PathBuf};
use std::process::{Command, Output, Stdio};

use bigbrotr_store::testkit::fresh_name;

use super::stack::{docker, text};
use super::{Removed, read, root};

const VERSION: &str = env!("CARGO_PKG_VERSION");
const LINE: &str = "curl -fsSL https://bigbrotr.com/install | sh";
const PAGE: &str = "https://docs.docker.com/engine/install/";

/// Docker as the variables of a case say, by default one that fits. It writes the words of each call into `calls`, and
/// those of `docker run`, one a line, into `run`; then `T_INIT` does in the mounted folder what `init` would do. `T_HINT` is
/// all that a `docker` that is no client prints, whatever it is asked; `T_WARNS` is what a client prints before each answer.
const DOCKER: &str = r#"#!/bin/sh
at=${0%/*}/..
echo "$1 $2" >> "$at/calls"
if [ "$T_HINT" ]; then echo "$T_HINT"; exit 1; fi
if [ "$T_WARNS" ]; then echo "$T_WARNS" >&2; fi
case "$1 $2" in
  'context inspect') echo "${T_HOST-unix:///var/run/docker.sock}"; exit "${T_LOST-0}" ;;
  '--version ') echo "${T_IS-Docker version 29.10.1, build 1}" ;;
  'info --format')
    if [ "$T_SAYS" ]; then echo ' []'; echo "$T_SAYS" >&2; exit "${T_CODE-1}"; fi
    echo "${T_SERVER-29.10.1} ${T_SECURITY-[name=seccomp,profile=builtin name=cgroupns]}" ;;
  'compose version') [ "${T_COMPOSE-5.8.1}" ] || exit 1; echo "${T_COMPOSE-5.8.1}" ;;
  'run --rm')
    printf '%s\n' "$@" > "$at/run"
    for word; do case $word in *:/run/bigbrotr) cd "${word%:/run/bigbrotr}" || exit 125 ;; esac; done
    eval "${T_INIT-: > compose.yaml}" ;;
  *) exit 64 ;;
esac
"#;

/// Gives the script to the shell `$0` on its stdin, as the pipe of the line does.
const FED: &str = r#"script=$1; shift; exec "$0" -s -- "$@" < "$script""#;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Shell {
    Dash,
    Bash,
    Busybox,
}

const SHELLS: [Shell; 3] = [Shell::Dash, Shell::Bash, Shell::Busybox];

/// A folder of the test with the script, the `docker` of the test, and a container that has the shell of busybox.
struct Host {
    at: PathBuf,
    container: String,
    _removed: Removed,
}

impl Host {
    fn new() -> Host {
        let at = PathBuf::from(env!("CARGO_TARGET_TMPDIR")).join(fresh_name());
        for name in ["bin", "tools", "mac"] {
            fs::create_dir_all(at.join(name)).unwrap();
        }
        let at = at.canonicalize().unwrap();
        fs::copy(root().join("deploy/install.sh"), at.join("install.sh")).unwrap();
        for (name, says) in [
            ("bin/docker", DOCKER),
            ("mac/uname", "#!/bin/sh\necho Darwin\n"),
        ] {
            fs::write(at.join(name), says).unwrap();
            fs::set_permissions(at.join(name), fs::Permissions::from_mode(0o755)).unwrap();
        }
        // All that the script runs beside docker. The docker of this machine is in the same folder of the system.
        for tool in [
            "date", "find", "head", "id", "mkdir", "rmdir", "sort", "tail", "tr", "uname",
        ] {
            symlink(
                Path::new("/usr/bin").join(tool),
                at.join("tools").join(tool),
            )
            .unwrap();
        }
        let compose = read("compose.yaml");
        let busybox = compose
            .lines()
            .find_map(|l| l.trim().strip_prefix("image: chrislusf/seaweedfs"))
            .expect("compose.yaml has an image with busybox");
        let own = fs::metadata(&at).unwrap();
        let container = fresh_name();
        docker(&[
            "run",
            "-d",
            "--rm",
            "--name",
            &container,
            "--network",
            "none",
            "--user",
            &format!("{}:{}", own.uid(), own.gid()),
            // A disk with no room for one more folder.
            "--tmpfs",
            "/full:mode=1777,nr_inodes=1",
            "-v",
            &format!("{0}:{0}", at.display()),
            "--entrypoint",
            "sleep",
            &format!("chrislusf/seaweedfs{busybox}"),
            "3600",
        ]);
        Host {
            container,
            _removed: Removed(at.clone()),
            at,
        }
    }

    /// A new folder in which the line is typed.
    fn here(&self) -> PathBuf {
        let here = self.at.join(fresh_name());
        fs::create_dir(&here).unwrap();
        here
    }

    /// `COMMAND ARGS` in `here`, with no terminal, in the shell that `$0` of the command names.
    fn shell(
        &self,
        shell: Shell,
        here: &Path,
        env: &[(&str, &str)],
        command: &str,
        args: &[&str],
    ) -> Output {
        for name in ["calls", "run"] {
            let _ = fs::remove_file(self.at.join(name));
        }
        let of = |name: &str| self.at.join(name).display().to_string();
        let tools = if shell == Shell::Busybox {
            "/usr/bin:/bin".to_owned()
        } else {
            of("tools")
        };
        // T_PATH: the folders of the test before the tools.
        let path = env.iter().find(|(k, _)| *k == "T_PATH");
        let own: Vec<String> = path.map_or("bin", |p| p.1).split(' ').map(of).collect();
        let path = format!("{}:{tools}", own.join(":"));
        let mut run;
        if shell == Shell::Busybox {
            run = Command::new("docker");
            run.args(["exec", "-w"]).arg(here);
            for (name, value) in env.iter().chain([&("PATH", &path[..])]) {
                run.args(["-e", &format!("{name}={value}")]);
            }
            run.args([&self.container, "/bin/sh", "-c", command, "/bin/sh"]);
        } else {
            let program = if shell == Shell::Dash {
                "/usr/bin/dash"
            } else {
                "/usr/bin/bash"
            };
            run = Command::new("/usr/bin/setsid");
            run.args(["-w", program, "-c", command, program])
                .current_dir(here)
                .env_clear()
                .envs(env.iter().copied())
                .env("PATH", path);
        }
        run.args(args).stdin(Stdio::null()).output().unwrap()
    }

    /// The short line with `args`.
    fn line(&self, shell: Shell, here: &Path, env: &[(&str, &str)], args: &[&str]) -> Output {
        let script = self.at.join("install.sh");
        let args = [&[script.to_str().unwrap()], args].concat();
        self.shell(shell, here, env, FED, &args)
    }

    /// The words of the `docker run` that was called last, with `here` as `HERE`; none when none was.
    fn ran(&self, here: &Path) -> Option<Vec<String>> {
        let words = fs::read_to_string(self.at.join("run")).ok()?;
        let words = words.replace(here.to_str().unwrap(), "HERE");
        Some(words.lines().map(str::to_owned).collect())
    }
}

impl Drop for Host {
    fn drop(&mut self) {
        let _ = Command::new("docker")
            .args(["rm", "--force", &self.container])
            .output();
    }
}

/// Every path under `dir`.
fn held(dir: &Path) -> Vec<PathBuf> {
    let mut out = Vec::new();
    for entry in fs::read_dir(dir).into_iter().flatten() {
        let entry = entry.unwrap();
        out.push(entry.path());
        if entry.file_type().unwrap().is_dir() {
            out.extend(held(&entry.path()));
        }
    }
    out.sort();
    out
}

fn said(bytes: &[u8]) -> String {
    String::from_utf8_lossy(bytes).into_owned()
}

/// The long line that a page shows, from the folder that it makes to its last word, by what it holds.
fn long_line(page: &str, holds: &str) -> String {
    let text = read(page);
    let block = text
        .split("```")
        .find(|b| b.contains("docker run") && b.contains(holds))
        .unwrap_or_else(|| panic!("{page}: no block with {holds}"));
    let from = block.find("mkdir ").unwrap();
    let after = ["\n\n", "\ndocker compose"];
    let line = after
        .iter()
        .fold(&block[from..], |line, end| line.split(end).next().unwrap());
    line.trim_end().to_owned()
}

/// The words of the long line, typed in `HERE/bigbrotr`, as the script gives them for the folder `name`.
fn with_folder(long: &[String], name: &str) -> Vec<String> {
    let image = |w: &str| w.starts_with("ghcr.io/");
    let mut out = Vec::new();
    for word in long {
        if image(word) {
            out.extend(["-e".to_owned(), format!("BIGBROTR_FOLDER=HERE/{name}")]);
        }
        out.push(word.replace("HERE/bigbrotr:", &format!("HERE/{name}:")));
    }
    out
}

/// Property: for each host and each folder that does not fit the script prints one sentence and the way to repair it on
/// stderr, ends with 1, starts no container and leaves the folder as it was. Sources of truth: the versions of
/// docs/spec/deploy.md#compose; what the real clients said (Docker 29.10.1, and 26 and 28 in the images of Docker: 26
/// ends with 0 when no server answers); the forms of a version that Docker, Debian, Ubuntu and Docker Desktop give.
#[test]
fn each_refusal_names_its_repair() {
    type Case<'a> = (&'a [(&'a str, &'a str)], &'a [&'a str], &'a str, &'a str);
    let host = Host::new();
    let refused_in = |here: &Path, shell: Shell, (env, args, says, way): Case| {
        let before = held(here);
        let out = host.line(shell, here, env, args);
        let says = says.replace("HERE", here.to_str().unwrap());
        let want = format!("error: {says}\nways forward:\n  {way}\nnothing was written\n");
        assert_eq!(said(&out.stderr), want, "{shell:?} {env:?} {args:?}");
        assert_eq!(
            (out.status.code(), said(&out.stdout)),
            (Some(1), String::new())
        );
        assert_eq!(held(here), before, "{shell:?} {env:?} {args:?}");
        assert_eq!(host.ran(here), None, "{shell:?} {env:?} {args:?}");
    };
    let refused = |cases: &[Case], prepare: &dyn Fn(&Path)| {
        for shell in SHELLS {
            for case in cases {
                let here = host.here();
                prepare(&here);
                refused_in(&here, shell, *case);
            }
        }
    };
    let yes: &[&str] = &["--yes"];
    let packages = format!("the packages of Docker in the place of those of the system: {PAGE}");
    let line = |rest: &str| format!("{LINE}{rest}");

    // The host.
    let hand = format!(
        "the same by hand: https://bigbrotr.com/docs/{}/install#by-hand",
        VERSION.rsplit_once('.').unwrap().0
    );
    let local = "unset DOCKER_HOST DOCKER_CONTEXT; docker context use default";
    let away = |host: &str| {
        format!("Docker is on another host here ({host}), and would make the folder there")
    };
    let (ssh, tcp) = (
        away("ssh://me@far.example.com"),
        away("tcp://127.0.0.1:2375"),
    );
    let denied = "permission denied while trying to connect to the docker API at unix:///var/run/docker.sock";
    let denied_26 = "permission denied while trying to connect to the Docker daemon socket at unix:///var/run/docker.sock: Get \"http://%2Fvar%2Frun%2Fdocker.sock/v1.45/info\": dial unix /var/run/docker.sock: connect: permission denied";
    let rights =
        "sudo usermod -aG docker \"$USER\"   # then log in again; it gives you the rights of root";
    let stopped = "Cannot connect to the Docker daemon at unix:///var/run/docker.sock. Is the docker daemon running?";
    let podman = "Error: template: info:1:2: executing \"info\" at <.ServerVersion>: can't evaluate field ServerVersion in type system.infoReport";
    let no_answer = format!("Docker does not answer: {stopped}");
    let gone = "failed to connect to the docker API at unix:///gone.sock; check if the path is correct and if the daemon is running: dial unix /gone.sock: connect: no such file or directory";
    let lost = "Failed to initialize: unable to resolve docker endpoint: context \"nope\": context not found: open .docker/contexts/meta/ca37/meta.json: no such file or directory";
    let (no_socket, no_context) = (
        format!("Docker does not answer: {gone}"),
        format!("Docker does not answer: {lost}"),
    );
    let either = format!("start the Docker of that address, or take the one of this host: {local}");
    let hint = "\nThe command 'docker' could not be found in this WSL 2 distro.\r\nWe recommend to activate the WSL integration.\r";
    let unread = "WARNING: Error loading config file: open .docker/config.json: permission denied";
    let emulates = "Emulate Docker CLI using podman. Create /etc/containers/nodocker to quiet msg.";
    let only_a_hint = "docker is not Docker on this host, and says: The command 'docker' could not be found in this WSL 2 distro. We recommend to activate the WSL integration.";
    let itself = format!("what it says, or Docker itself: {PAGE}");
    let maps = "init cannot write your files in a rootless Docker, or in one with userns-remap";
    let ordinary = format!("an ordinary Docker: {PAGE}");
    refused(
        &[
            (
                &[("T_PATH", "mac bin")],
                yes,
                "this line is for Linux, and on a Mac or on Windows BigBrotr is only to try",
                &hand,
            ),
            (
                &[("T_PATH", "none")],
                yes,
                "this host has no Docker",
                "curl -fsSL https://get.docker.com | sudo sh",
            ),
            (&[("T_HOST", "ssh://me@far.example.com")], yes, &ssh, local),
            (&[("T_HOST", "tcp://127.0.0.1:2375")], yes, &tcp, local),
            (&[("T_SAYS", denied)], yes, "you may not use Docker", rights),
            (
                &[("T_SAYS", denied_26), ("T_CODE", "0")],
                yes,
                "you may not use Docker",
                rights,
            ),
            (
                &[("T_SAYS", stopped)],
                yes,
                &no_answer,
                "sudo systemctl start docker",
            ),
            // The socket of `DOCKER_HOST` or of a context is gone, and the context itself is.
            (
                &[("T_HOST", "unix:///gone.sock"), ("T_SAYS", gone)],
                yes,
                &no_socket,
                &either,
            ),
            (
                &[("T_HOST", ""), ("T_LOST", "1"), ("T_SAYS", lost)],
                yes,
                &no_context,
                local,
            ),
            // A `docker` that is no client: each call prints the same words, as an answer, and fails.
            (&[("T_HINT", hint)], yes, only_a_hint, &itself),
            // A Docker that warns before each answer, here of a file that a `docker` under sudo left, is still Docker.
            (
                &[("T_WARNS", unread), ("T_SAYS", denied)],
                yes,
                "you may not use Docker",
                rights,
            ),
            (
                &[(
                    "T_SECURITY",
                    "[name=seccomp,profile=builtin name=selinux name=cgroupns]",
                )],
                yes,
                "SELinux keeps the containers of this Docker out of your folders",
                &packages,
            ),
            (
                &[(
                    "T_SECURITY",
                    "[name=seccomp,profile=builtin name=rootless name=cgroupns]",
                )],
                yes,
                maps,
                &ordinary,
            ),
            (
                &[("T_SECURITY", "[name=apparmor name=userns name=cgroupns]")],
                yes,
                maps,
                &ordinary,
            ),
            // What podman 6.2.1 says under the name `docker` (the package podman-docker), also with the line that its script
            // prints first until /etc/containers/nodocker is there.
            (
                &[
                    ("T_IS", "podman version 6.2.1"),
                    ("T_HOST", ""),
                    ("T_SAYS", podman),
                ],
                yes,
                "docker is podman on this host, and BigBrotr needs Docker",
                &packages,
            ),
            (
                &[
                    ("T_WARNS", emulates),
                    ("T_IS", "podman version 6.2.1"),
                    ("T_HOST", ""),
                    ("T_SAYS", podman),
                ],
                yes,
                "docker is podman on this host, and BigBrotr needs Docker",
                &packages,
            ),
            (
                &[("T_COMPOSE", "")],
                yes,
                "Docker has no Compose plugin",
                &packages,
            ),
            // The folder is no answer: without a terminal each question still needs its flag.
            (
                &[],
                &[],
                "init has no terminal to ask its questions on, so it needs its flags",
                &line(" -s -- --yes"),
            ),
            (
                &[],
                &["a folder"],
                "init has no terminal to ask its questions on, so it needs its flags",
                &line(" -s -- --yes"),
            ),
        ],
        &|_| {},
    );

    // The versions.
    for old in ["26.1.5+dfsg1", "26.1.5", "9.99.0", "1.13.1", "dev"] {
        let says = format!("Docker is {old}, and BigBrotr needs 27 or newer");
        refused(&[(&[("T_SERVER", old)], yes, &says, &packages)], &|_| {});
    }
    for old in [
        "2.29.3",
        "v2.17.0",
        "2.26.1-4",
        "2.24.6+ds1-0ubuntu1~22.04.1",
        "1.29.2",
        "2.9.10",
    ] {
        let says = format!("the Compose plugin is {old}, and BigBrotr needs 2.29.4 or newer");
        refused(&[(&[("T_COMPOSE", old)], yes, &says, &packages)], &|_| {});
    }
    let form = LINE.replace("| sh", "| BIGBROTR_VERSION=0.1.0 sh");
    for wrong in [
        "latest",
        "v0.1.0",
        "0.1",
        "0.1.0.1",
        "0.1.0-rc.1",
        "0..1.0",
        ".1.0",
        "0.1.",
        "...",
        "0.1.0\n",
        "0.1.0 --privileged",
        "0.1.0;touch made",
        "$(touch made)",
        "../0.1.0",
    ] {
        let case = (
            &[("BIGBROTR_VERSION", wrong)][..],
            yes,
            "BIGBROTR_VERSION is no version of a release",
            &form[..],
        );
        refused(&[case], &|_| {});
    }

    // The folder.
    let other = format!("another folder: {LINE} -s -- FOLDER");
    let go_on = format!("go on with it, in that folder: docker compose up -d; or {other}");
    let folders = |here: &Path| {
        for name in ["full", "hidden", "locked", "there"] {
            fs::create_dir(here.join(name)).unwrap();
        }
        fs::write(here.join("file"), "mine").unwrap();
        fs::write(here.join("full/file"), "mine").unwrap();
        fs::write(here.join("hidden/.file"), "mine").unwrap();
        fs::write(here.join("there/bigbrotr.toml"), "mine").unwrap();
        symlink("full", here.join("to-full")).unwrap();
        symlink("nothing", here.join("to-nothing")).unwrap();
        symlink("file", here.join("to-file")).unwrap();
        let read_only = fs::Permissions::from_mode(0o555);
        fs::set_permissions(here.join("locked"), read_only).unwrap();
    };
    refused(
        &[
            (&[], &["full", "--yes"], "HERE/full is not empty", &other),
            (
                &[],
                &["there", "--yes"],
                "HERE/there has an installation already",
                &go_on,
            ),
            (
                &[],
                &["hidden", "--yes"],
                "HERE/hidden is not empty",
                &other,
            ),
            (
                &[],
                &["to-full", "--yes"],
                "HERE/to-full is not empty",
                &other,
            ),
            (&[], &[".", "--yes"], "HERE/. is not empty", &other),
            (
                &[],
                &["to-nothing", "--yes"],
                "HERE/to-nothing is a link, and there is no folder behind it",
                &other,
            ),
            (
                &[],
                &["to-file", "--yes"],
                "HERE/to-file is a link, and there is no folder behind it",
                &other,
            ),
            (
                &[],
                &["locked", "--yes"],
                "you may not write in HERE/locked",
                &other,
            ),
            (
                &[],
                &["a:b", "--yes"],
                "Docker takes no folder with a colon in its path: HERE/a:b",
                &other,
            ),
        ],
        &folders,
    );

    // The reason is that of `mkdir`, and each build of it has words of its own.
    for shell in SHELLS {
        for name in ["file", "none/below", "locked/new", "/full/new"] {
            // Only the container has the full disk.
            if name.starts_with('/') && shell != Shell::Busybox {
                continue;
            }
            let here = host.here();
            folders(&here);
            let env = [("LC_ALL", "C")];
            let own = host.shell(shell, &here, &env, "mkdir \"$1\"", &[name]);
            let own = said(&own.stderr);
            let reason = own.trim_end().rsplit(": ").next().unwrap();
            assert!(!reason.is_empty(), "{shell:?} {name}");
            let folder = here.join(name);
            let says = format!("{} cannot be made: {reason}", folder.display());
            refused_in(&here, shell, (&[], &[name, "--yes"], &says, &other));
        }
    }
}

/// Property: on a host that fits, the script gives Docker the words of the long line of the guide, for each name of a
/// folder, and the whole path of that folder for the first command of `next:`; it has the terminal as input when there is
/// one. Source of truth: the long lines of docs/guide, typed in the same shell with the same `docker`.
#[test]
fn it_runs_the_long_line() {
    let host = Host::new();
    let typed = |shell: Shell, line: &str| {
        let here = host.here();
        text(&host.shell(shell, &here, &[], line, &[]), "the long line");
        host.ran(&here).unwrap()
    };
    let flags = ["--yes", "--relays", "seeds:20", "--since", "7d"];
    let trial = long_line("docs/guide/try.md", &flags.join(" "));
    for shell in SHELLS {
        let want = typed(shell, &trial);
        assert!(want.contains(&"HERE/bigbrotr:/run/bigbrotr".to_owned()));
        for (given, name) in [
            (None, "bigbrotr"),
            (Some("with two spaces"), "with two spaces"),
            (Some("./-x"), "./-x"),
            (Some("it's $HOME"), "it's $HOME"),
            (Some("empty"), "empty"),
            (Some("to-empty"), "to-empty"),
            (Some("HERE/whole"), "whole"),
            // Above the folder behind the link, where `mkdir` makes it.
            (Some("to-below/../new"), "above/new"),
        ] {
            let here = host.here();
            fs::create_dir(here.join("empty")).unwrap();
            symlink("empty", here.join("to-empty")).unwrap();
            fs::create_dir_all(here.join("above/below")).unwrap();
            symlink("above/below", here.join("to-below")).unwrap();
            let given = given.map(|g| g.replace("HERE", here.to_str().unwrap()));
            let args: Vec<&str> = given.as_deref().into_iter().chain(flags).collect();
            let out = host.line(shell, &here, &[], &args);
            assert_eq!((out.status.code(), &out.stdout[..]), (Some(0), &[][..]));
            assert_eq!(said(&out.stderr), "");
            let want = with_folder(&want, name);
            assert_eq!(host.ran(&here).unwrap(), want, "{shell:?} {name}");
            assert!(here.join(name).join("compose.yaml").is_file());
        }
        // Versions that fit, and another release.
        for env in [
            ("T_SERVER", "27.0.0"),
            ("T_SERVER", "28.0.0-rc.1"),
            ("T_COMPOSE", "2.29.4"),
            ("T_COMPOSE", "2.29.7-desktop.1"),
            ("T_COMPOSE", "v2.40.3"),
            ("BIGBROTR_VERSION", ""),
            ("BIGBROTR_VERSION", "10.20.30"),
        ] {
            let here = host.here();
            text(&host.line(shell, &here, &[env], &["--yes"]), env.1);
            let image = match env {
                ("BIGBROTR_VERSION", version) if !version.is_empty() => version,
                _ => VERSION,
            };
            let image = format!("ghcr.io/bigbrotr/bigbrotr:{image}");
            assert!(host.ran(&here).unwrap().contains(&image), "{env:?}");
        }
    }

    // Where the folder is there already, the long line of each page makes no installation in the folder above it.
    for page in [
        "README.md",
        "docs/guide/landing.md",
        "docs/guide/try.md",
        "docs/guide/install.md",
    ] {
        let here = host.here();
        fs::create_dir(here.join("bigbrotr")).unwrap();
        let out = host.shell(Shell::Dash, &here, &[], &long_line(page, "docker run"), &[]);
        assert_ne!(out.status.code(), Some(0), "{page}");
        assert_eq!(host.ran(&here), None, "{page}");
    }

    // A terminal: what a person types reaches `init`, and not the rest of the script.
    let want = typed(Shell::Dash, &long_line("docs/guide/install.md", "-it"));
    let here = host.here();
    let script = host.at.join("install.sh");
    let init =
        "[ -t 0 ] && [ -t 1 ] && read -r answer && echo \"$answer\" > answer && : > compose.yaml";
    let mut terminal = Command::new("/usr/bin/script")
        .args(["-qec", &format!("dash < {}", script.display()), "/dev/null"])
        .current_dir(&here)
        .env_clear()
        .env("SHELL", "/bin/sh")
        .env("T_INIT", init)
        .env(
            "PATH",
            format!("{0}/bin:{0}/tools:/usr/bin", host.at.display()),
        )
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .spawn()
        .unwrap();
    let mut keys = terminal.stdin.take().unwrap();
    std::io::Write::write_all(&mut keys, b"what was typed\n").unwrap();
    drop(keys);
    text(&terminal.wait_with_output().unwrap(), "on a terminal");
    assert_eq!(host.ran(&here).unwrap(), with_folder(&want, "bigbrotr"));
    let answer = fs::read_to_string(here.join("bigbrotr/answer")).unwrap();
    assert_eq!(answer, "what was typed\n");
}

/// Property: the script ends as `init` ends, with its exit code, and a folder that it made and that `init` left empty is
/// gone: after an error, after `--help` and after Ctrl-C. A folder of the person stays, and so does one with a file in
/// it. Source of truth: the folder on the disk.
#[test]
fn it_leaves_no_empty_folder() {
    let host = Host::new();
    for shell in SHELLS {
        for (init, code, stays) in [
            ("exit 2", 2, false),
            ("exit 125", 125, false),
            ("echo help", 0, false),
            ("kill -INT $PPID; exit 130", 130, false),
            ("echo part > bigbrotr.toml; exit 1", 1, true),
        ] {
            for own in [false, true] {
                let here = host.here();
                let folder = here.join("bigbrotr");
                if own {
                    fs::create_dir(&folder).unwrap();
                }
                let out = host.line(shell, &here, &[("T_INIT", init)], &["--yes"]);
                let what = format!("{shell:?} {init} {own}: {}", said(&out.stderr));
                assert_eq!(out.status.code(), Some(code), "{what}");
                assert_eq!(folder.is_dir(), stays || own, "{what}");
            }
        }
    }
}

/// Property: a script that was cut at any byte runs nothing: no program is called and no folder is made. The whole
/// script, also without its last line end, does. Dash reads a cut at each byte; the other two, which read the same
/// language, one at each place where the reading itself can differ: around each line end and after each quote. Source of
/// truth: the calls that the `docker` of the test got.
#[test]
fn a_script_that_was_cut_runs_nothing() {
    // One start of the shell for each cut, four at a time: there are thousands of them.
    const CUTS: &str = r#"cuts=$1; shift; n=0
for cut; do
  "$0" -s -- --yes < "$cuts/$cut" > /dev/null 2>&1 &
  n=$((n + 1)); [ $((n % 4)) -gt 0 ] || wait
done; wait; echo $n"#;
    let host = Host::new();
    let whole = fs::read(host.at.join("install.sh")).unwrap();
    assert!(whole.ends_with(b"\n"));
    let last = whole.len() - 1;
    let cuts = host.at.join("cuts");
    fs::create_dir(&cuts).unwrap();
    for n in 0..=last {
        fs::write(cuts.join(n.to_string()), &whole[..n]).unwrap();
    }
    let differs = |n: &usize| {
        let is_end = |at: usize| whole.get(at) == Some(&b'\n');
        let after = n.checked_sub(1).map(|at| whole[at]);
        let is_after_an_end = n.checked_sub(2).is_some_and(is_end);
        is_end(*n) || is_after_an_end || matches!(after, Some(b'\n' | b'\'' | b'"'))
    };
    for shell in SHELLS {
        let here = host.here();
        let read = |places: &[usize]| {
            let places: Vec<String> = places.iter().map(usize::to_string).collect();
            let args = [cuts.to_str().unwrap()].into_iter();
            let args: Vec<&str> = args.chain(places.iter().map(String::as_str)).collect();
            let count = text(&host.shell(shell, &here, &[], CUTS, &args), "the cuts");
            assert_eq!(count.trim_end(), places.len().to_string(), "{shell:?}");
        };
        let places = (0..last).filter(|n| shell == Shell::Dash || differs(n));
        read(&places.collect::<Vec<_>>());
        assert!(!host.at.join("calls").exists(), "{shell:?}");
        assert_eq!(held(&here), Vec::<PathBuf>::new(), "{shell:?}");

        read(&[last]);
        assert!(here.join("bigbrotr/compose.yaml").is_file(), "{shell:?}");
    }
}

/// Property: the script names the release of this workspace, and the oldest Docker and Compose that the program, the
/// specification and the guide name; the page that it names has that part; and shellcheck finds nothing in it. Sources of
/// truth: `Cargo.toml`, `COMPOSE` of crates/store/src/ops/doctor.rs, and docs/spec/deploy.md#compose.
#[test]
fn it_says_what_the_repository_says() {
    let script = read("deploy/install.sh");
    let of = |from: &str, to: &str| {
        let rest = script
            .split_once(from)
            .unwrap_or_else(|| panic!("no {from}"))
            .1;
        rest.split_once(to).unwrap().0.to_owned()
    };
    assert_eq!(of("${BIGBROTR_VERSION:-", "}"), VERSION);
    let (oldest, compose) = (of("oldest_docker=", " "), of("oldest_compose=", "\n"));
    let program = read("crates/store/src/ops/doctor.rs");
    assert!(program.contains(&format!("const COMPOSE: &str = \"{compose}\";")));
    for (page, says) in [
        (
            "docs/spec/deploy.md",
            format!("Docker Engine {oldest} or newer and the Compose plugin {compose} or newer"),
        ),
        (
            "docs/guide/requirements.md",
            format!("Docker Engine {oldest} or newer, with the Compose plugin {compose} or newer"),
        ),
        (
            "docs/guide/install.md",
            format!("Docker {oldest} or newer, the Compose plugin {compose} or newer"),
        ),
        (
            "docs/guide/install.md",
            format!("has to say {oldest} or more"),
        ),
        ("docs/guide/try.md", format!("to be {oldest} or newer")),
        ("README.md", format!("Docker {oldest} or newer")),
    ] {
        let text = read(page).split_whitespace().collect::<Vec<_>>().join(" ");
        assert!(text.contains(&says), "{page} does not say: {says}");
    }
    let page = read("docs/guide/install.md");
    assert!(page.contains("{ #by-hand }") && page.contains(LINE));

    let out = Command::new("shellcheck")
        .arg(root().join("deploy/install.sh"))
        .output()
        .expect("shellcheck is on the PATH: the package shellcheck of Debian and Ubuntu");
    assert_eq!(text(&out, "shellcheck"), "");
}
