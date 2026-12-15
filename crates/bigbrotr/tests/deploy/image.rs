//! The release image and the static binary that the Dockerfile builds (docs/spec/deploy.md#static-binary,
//! #platforms, docs/spec/security.md#containers). Each test builds both targets of the Dockerfile of this checkout
//! with a tag and a folder of its own; BuildKit's layer cache, keyed on the content of the inputs, makes every build
//! after the first a cache hit.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::process::{Command, Output, Stdio};
use std::time::{SystemTime, UNIX_EPOCH};

use super::{read, root};

fn run(cmd: &mut Command) -> Output {
    let out = cmd.output().unwrap();
    assert!(
        out.status.success(),
        "{cmd:?}: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    out
}

fn docker(args: &[&str]) -> Output {
    run(Command::new("docker").args(args))
}

/// The image (a tag of its own) and the folder with the binary of the target `binary`; both go when the test ends.
struct Built {
    tag: String,
    dir: PathBuf,
}

impl Built {
    fn new() -> Self {
        let now = SystemTime::now().duration_since(UNIX_EPOCH).unwrap();
        let name = format!(
            "t_{}_{}{}",
            now.as_secs(),
            std::process::id(),
            now.subsec_nanos()
        );
        let dir = PathBuf::from(env!("CARGO_TARGET_TMPDIR"))
            .join("image")
            .join(&name);
        std::fs::create_dir_all(&dir).unwrap();
        let built = Built {
            tag: format!("bigbrotr-test:{name}"),
            dir,
        };
        run(Command::new("docker")
            .args(["build", "-q", "-t", &built.tag, "."])
            .current_dir(root()));
        let out = format!("type=local,dest={}", built.dir.join("out").display());
        run(Command::new("docker")
            .args(["build", "-q", "--target", "binary", "--output", &out, "."])
            .current_dir(root()));
        built
    }

    /// The binary of the target `binary`.
    fn binary(&self) -> PathBuf {
        self.dir.join("out/bigbrotr")
    }
}

impl Drop for Built {
    fn drop(&mut self) {
        let _ = Command::new("docker")
            .args(["image", "rm", &self.tag])
            .output();
        let _ = std::fs::remove_dir_all(&self.dir);
    }
}

/// A created (never started) container of `image`, removed when it goes.
struct Created(String);

impl Created {
    fn new(image: &str) -> Self {
        let out = docker(&["create", image]);
        Created(String::from_utf8(out.stdout).unwrap().trim().to_owned())
    }

    /// `docker export`: each path with its `tar` line (type, mode, numeric owner, size), as tar lists them.
    fn export(&self) -> BTreeMap<String, String> {
        let mut export = Command::new("docker")
            .args(["export", &self.0])
            .stdout(Stdio::piped())
            .spawn()
            .unwrap();
        let list = run(Command::new("tar")
            .args(["--numeric-owner", "-tvf", "-"])
            .stdin(export.stdout.take().unwrap()));
        assert!(export.wait().unwrap().success());
        String::from_utf8(list.stdout)
            .unwrap()
            .lines()
            .map(|l| {
                // drwxr-xr-x 0/0 0 2026-12-15 15:19 usr/local/  (a link adds " -> target")
                let fields: Vec<&str> = l.split_whitespace().collect();
                let path = fields[5].trim_end_matches('/').to_owned();
                (path, format!("{} {} {}", fields[0], fields[1], fields[2]))
            })
            .collect()
    }
}

impl Drop for Created {
    fn drop(&mut self) {
        let _ = Command::new("docker").args(["rm", &self.0]).output();
    }
}

/// The version of the workspace, from Cargo.toml.
fn workspace_version() -> String {
    let cargo: toml::Table = read("Cargo.toml").parse().unwrap();
    cargo["workspace"]["package"]["version"]
        .as_str()
        .unwrap()
        .to_owned()
}

// Property: the image prints the workspace version, names its binary as the entrypoint and runs as a numeric user
// that is not root; it also runs as any other uid with a read-only root, no capability and no-new-privileges, as the
// release Compose starts it (docs/spec/deploy.md#hardening). Source of truth: the version of the workspace Cargo.toml
// and docker image inspect.
#[test]
fn image_runs_as_non_root() {
    let built = Built::new();
    let out = docker(&["run", "--rm", &built.tag, "--version"]);
    assert_eq!(
        String::from_utf8(out.stdout).unwrap(),
        format!("bigbrotr {}\n", workspace_version())
    );
    let inspect = docker(&[
        "image",
        "inspect",
        "--format",
        "{{.Config.User}} {{json .Config.Entrypoint}}",
        &built.tag,
    ]);
    let inspect = String::from_utf8(inspect.stdout).unwrap();
    let (user, entrypoint) = inspect.trim().split_once(' ').unwrap();
    assert_eq!(entrypoint, r#"["/usr/local/bin/bigbrotr"]"#);
    let (uid, gid) = user.split_once(':').expect("user uid:gid");
    for id in [uid, gid] {
        let id: u32 = id
            .parse()
            .expect("a number: the image has no user database");
        assert_ne!(id, 0, "root: {user}");
    }
    let out = docker(&[
        "run",
        "--rm",
        "--user",
        "4242:4242",
        "--read-only",
        "--cap-drop",
        "ALL",
        "--security-opt",
        "no-new-privileges:true",
        &built.tag,
        "--version",
    ]);
    assert_eq!(
        String::from_utf8(out.stdout).unwrap(),
        format!("bigbrotr {}\n", workspace_version())
    );
}

// Property: a container of the image holds the binary and folders, and nothing else of its own: every path that a
// container of an empty image (FROM scratch) does not also hold is a folder or /usr/local/bin/bigbrotr. No shell,
// so `--entrypoint sh` finds no executable. The user of the image writes nowhere: every folder belongs to root and
// is writable only by its owner, so a role writes only to the volumes that Compose mounts. Source of truth: the
// export of a container of an empty image, which holds only what Docker adds to every container (/.dockerenv, the
// mount points of /etc/hosts, /etc/resolv.conf and /dev).
#[test]
fn image_holds_only_the_binary() {
    let built = Built::new();
    let empty_tag = format!("{}-empty", built.tag);
    let mut build = Command::new("docker")
        .args(["build", "-q", "-t", &empty_tag, "-"])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    std::io::Write::write_all(
        &mut build.stdin.take().unwrap(),
        b"FROM scratch\nCMD [\"none\"]\n",
    )
    .unwrap();
    let out = build.wait_with_output().unwrap();
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    let docker_adds = Created::new(&empty_tag).export();
    let _ = Command::new("docker")
        .args(["image", "rm", &empty_tag])
        .output();
    let export = Created::new(&built.tag).export();

    let mut own: Vec<(&String, &String)> = export
        .iter()
        .filter(|(path, _)| !docker_adds.contains_key(*path))
        .collect();
    own.sort();
    let files: Vec<&String> = own
        .iter()
        .filter(|(_, line)| !line.starts_with('d'))
        .map(|(path, _)| *path)
        .collect();
    assert_eq!(files, ["usr/local/bin/bigbrotr"], "{own:?}");
    for (path, line) in &own {
        let (mode, owner) = (&line[..10], line.split(' ').nth(1).unwrap());
        assert_eq!(owner, "0/0", "{path}: {line}");
        assert!(
            mode.as_bytes()[5] != b'w' && mode.as_bytes()[8] != b'w',
            "{path} is writable by others: {line}"
        );
    }
    for path in docker_adds.keys() {
        assert!(export.contains_key(path), "{path} missing");
    }

    let sh = Command::new("docker")
        .args(["run", "--rm", "--entrypoint", "sh", &built.tag])
        .output()
        .unwrap();
    assert!(!sh.status.success());
    let stderr = String::from_utf8_lossy(&sh.stderr);
    assert!(
        stderr.contains("executable file not found"),
        "sh failed for another reason: {stderr}"
    );
}

/// The ELF program headers of type PT_INTERP: a dynamically linked program names its loader in one.
fn interpreters(elf: &[u8]) -> usize {
    assert_eq!(&elf[..5], b"\x7fELF\x02", "an ELF of 64 bits");
    let u16_at = |o: usize| usize::from(u16::from_le_bytes(elf[o..o + 2].try_into().unwrap()));
    let phoff = usize::try_from(u64::from_le_bytes(elf[0x20..0x28].try_into().unwrap())).unwrap();
    let (size, count) = (u16_at(0x36), u16_at(0x38));
    (0..count)
        .filter(|i| {
            let o = phoff + i * size;
            u32::from_le_bytes(elf[o..o + 4].try_into().unwrap()) == 3
        })
        .count()
}

/// The answer of `file -b` on a path.
fn file(path: &Path) -> String {
    String::from_utf8(run(Command::new("file").arg("-b").arg(path)).stdout).unwrap()
}

// Property: the target `binary` gives a static x86-64 program with the same bytes as the binary in the image, and it
// runs on this host with no loader and no library. `file` says "static-pie linked": a static program that loads at a
// random address; a dynamic one names its loader ("interpreter") and has a PT_INTERP header. Source of truth: file(1)
// and the ELF program headers, checked here on /bin/sh of this host as the dynamic case.
#[test]
fn static_binary() {
    let built = Built::new();
    let binary = std::fs::read(built.binary()).unwrap();
    let said = file(&built.binary());
    assert!(said.contains("x86-64"), "{said}");
    assert!(
        said.contains("static-pie linked") || said.contains("statically linked"),
        "{said}"
    );
    assert_eq!(interpreters(&binary), 0);
    let sh = std::fs::canonicalize("/bin/sh").unwrap();
    assert!(file(&sh).contains("interpreter"));
    assert_eq!(interpreters(&std::fs::read(&sh).unwrap()), 1);

    let created = Created::new(&built.tag);
    let copy = built.dir.join("from-image");
    docker(&[
        "cp",
        &format!("{}:/usr/local/bin/bigbrotr", created.0),
        copy.to_str().unwrap(),
    ]);
    assert!(
        std::fs::read(&copy).unwrap() == binary,
        "the binary of the target binary is not the binary of the image"
    );

    let out = run(Command::new(built.binary()).arg("--version").env_clear());
    assert_eq!(
        String::from_utf8(out.stdout).unwrap(),
        format!("bigbrotr {}\n", workspace_version())
    );
}

/// An image reference that this repository pins: an earlier stage (by name or index), or a digest of 64 hex digits.
fn pinned(image: &str, stages: &[String]) -> bool {
    let digest = image.split_once("@sha256:").map(|(_, d)| d);
    stages.iter().any(|s| s == image)
        || (!image.is_empty() && image.bytes().all(|b| b.is_ascii_digit()))
        || digest.is_some_and(|d| d.len() == 64 && d.bytes().all(|b| b.is_ascii_hexdigit()))
}

/// What in a Dockerfile can change the build without a change of this repository: a base, a `COPY --from` or a
/// `RUN --mount` source that is not a stage or pinned by digest, a cache mount with no private id (the default id
/// is its target, which every build on the host shares), a download outside cargo --locked, a cargo build without
/// --locked, the feature test-dial.
fn unpinned(dockerfile: &str) -> Vec<String> {
    let joined = dockerfile.replace("\\\n", " ");
    let mut stages = vec!["scratch".to_owned()];
    let mut found = Vec::new();
    for line in joined.lines().map(str::trim) {
        let words: Vec<&str> = line.split_whitespace().collect();
        match words.first().map(|w| w.to_ascii_uppercase()).as_deref() {
            Some("FROM") => {
                let base = words.iter().skip(1).find(|w| !w.starts_with("--")).unwrap();
                if !pinned(base, &stages) {
                    found.push(line.to_owned());
                }
                if let Some(i) = words.iter().position(|w| w.eq_ignore_ascii_case("AS")) {
                    stages.push(words[i + 1].to_owned());
                }
            }
            Some("ADD") => found.push(line.to_owned()),
            Some("COPY") => {
                let source = words.iter().find_map(|w| w.strip_prefix("--from="));
                if source.is_some_and(|image| !pinned(image, &stages)) {
                    found.push(line.to_owned());
                }
            }
            Some("RUN") => {
                let mounts = words.iter().filter_map(|w| w.strip_prefix("--mount="));
                let foreign = mounts.into_iter().any(|mount| {
                    let keys: Vec<(&str, &str)> = mount
                        .split(',')
                        .filter_map(|kv| kv.split_once('='))
                        .collect();
                    let value = |key: &str| keys.iter().find(|(k, _)| *k == key).map(|(_, v)| *v);
                    value("from").is_some_and(|image| !pinned(image, &stages))
                        || (value("type") == Some("cache") && value("id").is_none())
                });
                let fetch = [
                    "apk", "apt", "apt-get", "curl", "wget", "git", "pip", "rustup",
                ]
                .iter()
                .any(|tool| words.contains(tool))
                    || line.contains("cargo install");
                let build = line.contains("cargo build");
                if foreign
                    || fetch
                    || (build && !words.contains(&"--locked"))
                    || line.contains("test-dial")
                {
                    found.push(line.to_owned());
                }
            }
            _ => {}
        }
    }
    found
}

// Property: every input of the image is pinned by this repository: the base by digest, the crates by Cargo.lock;
// no package manager or download runs in the build, and no test feature. The hostile Dockerfiles below each add one
// unpinned input, and each is found. Source of truth: docs/spec/security.md#supply-chain (exact versions, images
// pinned by digest) and docs/spec/collect.md#dial-guard (no test-dial in a release build).
#[test]
fn image_inputs_are_pinned() {
    let dockerfile = read("Dockerfile");
    assert_eq!(unpinned(&dockerfile), Vec::<String>::new());
    let digest = "@sha256:2f8c15e04967a212aa08ed42123f793030e0db65b3d5da840b54cc48ef4bd51b";
    for (hostile, from, to) in [
        ("a base by tag", digest, ""),
        ("a short digest", digest, "@sha256:2f8c"),
        (
            "a base of the network",
            "FROM scratch\n",
            "FROM alpine:3.20\n",
        ),
        (
            "a package",
            "WORKDIR /src\n",
            "WORKDIR /src\nRUN apk add --no-cache musl-dev\n",
        ),
        (
            "a download",
            "WORKDIR /src\n",
            "WORKDIR /src\nADD https://x.test/f /f\n",
        ),
        (
            "a copy from an image by tag",
            "COPY crates crates\n",
            "COPY crates crates\nCOPY --from=alpine:3.20 /bin/busybox /x\n",
        ),
        (
            "a mount from an image by tag",
            "--mount=type=cache,id=bigbrotr-cargo,target=/cargo",
            "--mount=type=cache,id=bigbrotr-cargo,target=/cargo --mount=type=bind,from=alpine:3.20,target=/a",
        ),
        (
            "a shared cache",
            "--mount=type=cache,id=bigbrotr-cargo,target=/cargo",
            "--mount=type=cache,target=/cargo",
        ),
        ("no lock", " --locked", ""),
        (
            "the test feature",
            "-p bigbrotr",
            "-p bigbrotr --features test-dial",
        ),
    ] {
        assert!(dockerfile.contains(from), "{hostile}: {from}");
        let changed = dockerfile.replacen(from, to, 1);
        assert_eq!(
            unpinned(&changed).len(),
            1,
            "{hostile}: {:?}",
            unpinned(&changed)
        );
    }
}
