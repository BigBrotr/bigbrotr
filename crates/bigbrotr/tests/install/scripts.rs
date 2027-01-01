//! The scripts around an installation: `deploy/install.sh`, which the one line of the guide runs, the staging install, and
//! the check of the files of a release. `docker` is a program of the test: its `run` starts the real `init` in the folder.

use std::fs::{self, Permissions};
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

use super::{Folder, Said};

/// Docker as the variables of a case say. It writes the words of each call into `calls`.
const DOCKER: &str = r#"#!/bin/sh
echo "$*" >> "$T_AT/calls"
case "$1 $2" in
  'context inspect') echo "${T_HOST-unix:///var/run/docker.sock}" ;;
  '--version ') echo "${T_IS-Docker version 29.10.1, build 1}" ;;
  'info --format')
    if [ "$T_SAYS" ]; then echo "$T_SAYS" >&2; exit 1; fi
    echo "${T_SERVER-29.10.1} ${T_SECURITY-[name=seccomp]}" ;;
  'compose version') echo "${T_COMPOSE-5.8.1}" ;;
  'compose up') [ -z "$T_TAKEN" ] || { echo 'port is already allocated' >&2; exit 1; } ;;
  'run --rm')
    for word; do case $word in *:/run/bigbrotr) cd "${word%:/run/bigbrotr}" || exit 125 ;; esac; done
    while [ "$1" != init ]; do shift; done
    "$T_BIN" "$@" ;;
  *) ;;
esac
"#;

fn root() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../..")
        .canonicalize()
        .unwrap()
}

/// A folder with the programs of the test in `bin`.
fn host(name: &str, programs: &[(&str, &str)]) -> Folder {
    let folder = Folder::new(name);
    fs::create_dir(folder.0.join("bin")).unwrap();
    for (name, text) in programs {
        let path = folder.0.join("bin").join(name);
        fs::write(&path, text).unwrap();
        fs::set_permissions(path, Permissions::from_mode(0o755)).unwrap();
    }
    folder
}

/// A script of this repository with no terminal, in a new folder `here`, with the programs of the host before those of the system.
fn script(host: &Folder, script: &Path, env: &[(&str, &str)], args: &[&str]) -> Said {
    let here = host.0.join("here");
    let _ = fs::remove_file(host.0.join("calls"));
    let _ = fs::remove_dir_all(&here);
    fs::create_dir(&here).unwrap();
    let path = format!("{}:/usr/bin:/bin", host.0.join("bin").display());
    let out = Command::new("setsid")
        .args(["-w", "sh"])
        .arg(script)
        .args(args)
        .current_dir(&here)
        .env("PATH", path)
        .env("T_AT", &host.0)
        .env("T_BIN", env!("CARGO_BIN_EXE_bigbrotr"))
        .env_remove("BIGBROTR_IMAGE")
        .envs(env.iter().copied())
        .stdin(Stdio::null())
        .output()
        .unwrap();
    let text = [out.stdout, out.stderr]
        .map(|bytes| String::from_utf8(bytes).unwrap())
        .concat();
    Said {
        code: out.status.code(),
        text,
    }
}

/// The calls of `docker` that do more than ask.
fn done(host: &Folder) -> Vec<String> {
    let calls = fs::read_to_string(host.0.join("calls")).unwrap_or_default();
    let acts = |call: &&str| {
        call.starts_with("run ")
            || call.starts_with("compose up")
            || call.starts_with("compose exec")
    };
    calls.lines().filter(acts).map(str::to_owned).collect()
}

/// The line of the guide makes the installation in a new folder, as a user that is not root, and starts it after a yes.
#[test]
fn one_line_installs_and_starts() {
    let host = host("line", &[("docker", DOCKER)]);
    let install = root().join("deploy/install.sh");
    let here = host.0.join("here");

    let said = script(&host, &install, &[], &["--yes", "--relays", "none"]);
    assert_eq!(said.code, Some(0), "{}", said.text);
    let folder = here.join("bigbrotr");
    assert!(folder.join("compose.yaml").is_file() && folder.join("secrets").is_dir());
    let calls = done(&host);
    let uid = rustix::process::geteuid().as_raw();
    assert!(calls[0].contains(&format!("--user {uid}:")), "{calls:?}");
    let image = format!(
        " ghcr.io/bigbrotr/bigbrotr:{} init ",
        env!("CARGO_PKG_VERSION")
    );
    assert!(calls[0].contains(&image), "{calls:?}");
    assert_eq!(calls[1], "compose up -d --remove-orphans");

    // Nothing starts without a yes; the folder can have any name.
    let said = script(&host, &install, &[], &["it's $HOME", "--yes", "--no-start"]);
    assert_eq!(said.code, Some(0), "{}", said.text);
    assert!(here.join("it's $HOME/compose.yaml").is_file());
    assert_eq!(done(&host).len(), 1);

    // An `init` that refuses leaves no folder.
    let said = script(&host, &install, &[], &["--yes", "--keep", "never"]);
    assert_ne!(said.code, Some(0), "{}", said.text);
    assert!(!folder.exists(), "{}", said.text);
}

/// Docker alone sees that a port or a network of the host is taken, and names no setting: the line and `apply` say which.
#[test]
fn a_taken_port_names_its_setting() {
    let host = host("taken", &[("docker", DOCKER)]);
    let folder = host.0.join("taken");
    let (install, at) = (root().join("deploy/install.sh"), folder.to_str().unwrap());
    let taken = [("T_TAKEN", "1")];
    let line = script(&host, &install, &taken, &[at, "--yes", "--relays", "none"]);
    let apply = script(&host, &folder.join("bigbrotr"), &taken, &["apply"]);
    for said in [line, apply] {
        assert_eq!(said.code, Some(1), "{}", said.text);
        for word in [
            "already allocated",
            "sql_port",
            "edge_subnet",
            "bigbrotr apply",
        ] {
            assert!(said.text.contains(word), "{word}: {}", said.text);
        }
    }
}

/// On a host that does not fit, the line says one way forward and writes nothing. So does a script that was cut.
#[test]
fn one_line_refuses_before_it_writes() {
    let host = host("refuses", &[("docker", DOCKER)]);
    let install = root().join("deploy/install.sh");
    let here = host.0.join("here");
    let denied = "permission denied while trying to connect to the docker API at unix:///var/run/docker.sock";
    for (env, args, word) in [
        (
            ("T_HOST", "ssh://me@far.example.com"),
            &["--yes"][..],
            "Docker is on another host",
        ),
        (("T_SAYS", denied), &["--yes"], "you may not use Docker"),
        (
            ("T_SAYS", "no daemon"),
            &["--yes"],
            "sudo systemctl start docker",
        ),
        (
            ("T_SERVER", "26.1.5"),
            &["--yes"],
            "BigBrotr needs 27 or newer",
        ),
        (
            ("T_COMPOSE", "2.9.0"),
            &["--yes"],
            "the Compose plugin is 2.9.0",
        ),
        (("T_SECURITY", "[name=rootless]"), &["--yes"], "rootless"),
        (
            ("BIGBROTR_VERSION", "latest"),
            &["--yes"],
            "no version of a release",
        ),
        (("T", ""), &[], "no terminal"),
        (("T", ""), &["a:b", "--yes"], "no folder with a colon"),
    ] {
        let said = script(&host, &install, &[env], args);
        assert_eq!(said.code, Some(1), "{env:?}: {}", said.text);
        assert!(
            said.text.contains(word) && said.text.contains("ways forward:"),
            "{env:?}: {}",
            said.text
        );
        assert!(
            done(&host).is_empty() && fs::read_dir(&here).unwrap().next().is_none(),
            "{env:?}"
        );
    }

    let whole = fs::read_to_string(&install).unwrap();
    let cut = host.0.join("cut.sh");
    let ends = whole
        .match_indices('\n')
        .map(|(at, _)| at)
        .filter(|at| at % 7 == 0);
    for at in ends.chain([whole.len() - 3]) {
        fs::write(&cut, &whole[..at]).unwrap();
        script(&host, &cut, &[], &["--yes"]);
        assert!(
            !host.0.join("calls").exists(),
            "a cut at byte {at} ran something"
        );
    }
}

/// The staging install runs for one person at a time, and never as root.
#[test]
fn staging_refuses_root_and_a_second_run() {
    let install = root().join("deploy/staging/install");
    let staging = Folder::new("staging");
    let at = staging.0.to_str().unwrap();

    let as_root = host("root", &[("id", "#!/bin/sh\necho 0\n")]);
    let said = script(&as_root, &install, &[("STAGING", at)], &["HEAD"]);
    assert!(
        said.code == Some(1) && said.text.contains("runs as root"),
        "{}",
        said.text
    );
    assert!(staging.files().is_empty());

    let lock = fs::File::create(staging.0.join(".install.lock")).unwrap();
    rustix::fs::flock(&lock, rustix::fs::FlockOperation::LockExclusive).unwrap();
    let second = host("second", &[]);
    let said = script(&second, &install, &[("STAGING", at)], &["HEAD"]);
    assert!(
        said.code == Some(1) && said.text.contains("another install"),
        "{}",
        said.text
    );
    assert_eq!(staging.files().len(), 1);
}

/// The check of a release sees a file that is not the one of its checksum.
#[test]
fn a_release_with_a_wrong_checksum_is_refused() {
    let tools = host("release", &[]);
    let files = tools.0.join("files");
    fs::create_dir(&files).unwrap();
    for target in ["x86_64-linux-musl", "aarch64-linux-musl"] {
        for end in ["tar.gz", "spdx.json"] {
            fs::write(files.join(format!("bigbrotr-0.1.0-{target}.{end}")), "{}").unwrap();
        }
    }
    for name in [
        "image-digest.txt",
        "install.sh",
        "bigbrotr-0.1.0-image.spdx.json",
    ] {
        fs::write(files.join(name), "{}").unwrap();
    }
    let at = files.to_str().unwrap();
    let release = root().join("deploy/release");
    assert_eq!(
        script(&tools, &release.join("sums"), &[], &[at]).code,
        Some(0)
    );
    let wrong = "a file does not fit SHA256SUMS";
    let said = script(&tools, &release.join("verify"), &[], &[at, "0.1.0"]);
    assert!(!said.text.contains(wrong), "{}", said.text);
    fs::write(files.join("install.sh"), "{ }").unwrap();
    let said = script(&tools, &release.join("verify"), &[], &[at, "0.1.0"]);
    assert!(
        said.code == Some(1) && said.text.contains(wrong),
        "{}",
        said.text
    );
}
