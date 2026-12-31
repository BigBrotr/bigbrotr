//! The release image and the static binary that the Dockerfile builds (docs/spec/deploy.md#static-binary,
//! #platforms, docs/spec/security.md#containers). The tests that need them are release tests
//! (docs/spec/code.md#release-build-tests): they build nothing and read the image of `RELEASE_IMAGE` and the binary
//! of the target `binary` at `RELEASE_BINARY`, which the `release-build` job of ci.yml builds.

use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};
use std::process::{Command, Output, Stdio};

use bigbrotr_core::url::canonical;
use bigbrotr_store::testkit::fresh_name;

use super::release::{BINARY, IMAGE, var};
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

/// The version that the binary of `image` prints: of the workspace, and after `+` the first 7 digits of the commit in
/// the label of the image, as no build of the `release-build` job is a release (docs/spec/collect.md#user-agent).
fn built_version(image: &str) -> String {
    let label = r#"{{index .Config.Labels "org.opencontainers.image.revision"}}"#;
    let out = docker(&["image", "inspect", "--format", label, image]);
    let commit = String::from_utf8(out.stdout).unwrap();
    let commit = commit.trim_end();
    assert!(
        commit.len() == 40 && commit.bytes().all(|b| b.is_ascii_hexdigit()),
        "the label of {image} is no commit: {commit:?}"
    );
    format!("{}+{}", workspace_version(), &commit[..7])
}

/// The line of `bigbrotr --version` of `image` with no address of an engine: version and target (docs/spec/cli.md#cli).
fn version_line(image: &str) -> String {
    format!("bigbrotr {} · x86_64-linux-musl\n", built_version(image))
}

// Property: a build that is not a release names its commit: `bigbrotr --version` starts with the version of the
// workspace, `+` and the first 7 digits of the commit, and the line `relays see` of `config check` has the same token in the
// header that relays read. Sources of truth: the commit in the label of the image, which the build does not read, the
// version of the workspace Cargo.toml, and the lines of docs/spec/config.md#config-check and
// docs/spec/collect.md#user-agent.
#[test]
#[ignore = "release build: ci.yml release-build"]
fn image_names_its_commit() {
    let image = var(IMAGE);
    let version = built_version(&image);
    let said = |args: &[&str]| String::from_utf8(docker(args).stdout).unwrap();
    let line = said(&["run", "--rm", &image, "--version"]);
    assert!(
        line.starts_with(&format!("bigbrotr {version} · ")) && line.ends_with("-linux-musl\n"),
        "{line}"
    );
    let config = format!("{}:/config:ro", root().join("config").display());
    let shown = said(&[
        "run",
        "--rm",
        "--network",
        "none",
        "--volume",
        &config,
        "--env",
        "BIGBROTR_SEEDS=/config/tracer-seeds.txt",
        &image,
        "config",
        "check",
        "/config/example.toml",
    ]);
    let line = format!(
        "relays see\tbigbrotr/{version} (+https://bigbrotr.com/operators), no operator contact"
    );
    assert!(
        shown.lines().any(|l| l == line),
        "no line {line:?}: {shown}"
    );
}

// Property: the image prints its version and target, names its binary as the entrypoint and runs as a numeric user
// that is not root; it also runs as any other uid with a read-only root, no capability and no-new-privileges, as the
// release Compose starts it (docs/spec/deploy.md#hardening). Source of truth: the version of the workspace Cargo.toml
// with the commit of the image, and docker image inspect.
#[test]
#[ignore = "release build: ci.yml release-build"]
fn image_runs_as_non_root() {
    let image = var(IMAGE);
    let out = docker(&["run", "--rm", &image, "--version"]);
    assert_eq!(String::from_utf8(out.stdout).unwrap(), version_line(&image));
    let inspect = docker(&[
        "image",
        "inspect",
        "--format",
        "{{.Config.User}} {{json .Config.Entrypoint}}",
        &image,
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
        &image,
        "--version",
    ]);
    assert_eq!(String::from_utf8(out.stdout).unwrap(), version_line(&image));
}

// Property: a container of the image holds the binary, the compose.yaml of its release and folders, and nothing else
// of its own: every path that a container of an empty image (no file) does not also hold is a folder or one of the
// two. No shell, so `--entrypoint sh` finds no executable. The user of the image writes nowhere: every folder belongs
// to root and is writable only by its owner, so a role writes only to the volumes that Compose mounts. Source of
// truth: the export of a container of an empty image, which holds only what Docker adds to every container
// (/.dockerenv, the mount points of /etc/hosts, /etc/resolv.conf and /dev).
#[test]
#[ignore = "release build: ci.yml release-build"]
fn image_holds_only_the_binary() {
    let image = var(IMAGE);
    // An empty image from an empty file system, imported, not built.
    let empty_tag = format!("bigbrotr-test:{}-empty", fresh_name());
    let mut import = Command::new("docker")
        .args(["import", "-c", r#"CMD ["none"]"#, "-", &empty_tag])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    // An empty tar archive: two blocks of 512 zero bytes.
    std::io::Write::write_all(&mut import.stdin.take().unwrap(), &[0; 1024]).unwrap();
    let out = import.wait_with_output().unwrap();
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    let docker_adds = Created::new(&empty_tag).export();
    let _ = Command::new("docker")
        .args(["image", "rm", &empty_tag])
        .output();
    let export = Created::new(&image).export();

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
    // The second is the file that init writes, in the image of the tag (docs/spec/deploy.md#compose).
    let ours = ["usr/local/bin/bigbrotr", "usr/share/bigbrotr/compose.yaml"];
    assert_eq!(files, ours, "{own:?}");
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
        .args(["run", "--rm", "--entrypoint", "sh", &image])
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
#[ignore = "release build: ci.yml release-build"]
fn static_binary() {
    let (image, path) = (var(IMAGE), PathBuf::from(var(BINARY)));
    let binary = std::fs::read(&path).unwrap_or_else(|e| panic!("{}: {e}", path.display()));
    let said = file(&path);
    assert!(said.contains("x86-64"), "{said}");
    assert!(
        said.contains("static-pie linked") || said.contains("statically linked"),
        "{said}"
    );
    assert_eq!(interpreters(&binary), 0);
    let sh = std::fs::canonicalize("/bin/sh").unwrap();
    assert!(file(&sh).contains("interpreter"));
    assert_eq!(interpreters(&std::fs::read(&sh).unwrap()), 1);

    let created = Created::new(&image);
    let dir = PathBuf::from(env!("CARGO_TARGET_TMPDIR")).join(format!("image-{}", fresh_name()));
    std::fs::create_dir_all(&dir).unwrap();
    let copy = dir.join("from-image");
    docker(&[
        "cp",
        &format!("{}:/usr/local/bin/bigbrotr", created.0),
        copy.to_str().unwrap(),
    ]);
    let same = std::fs::read(&copy).unwrap() == binary;
    std::fs::remove_dir_all(&dir).unwrap();
    assert!(
        same,
        "the binary of the target binary is not the binary of the image"
    );

    let out = run(Command::new(&path).arg("--version").env_clear());
    assert_eq!(String::from_utf8(out.stdout).unwrap(), version_line(&image));
}

/// The part of collect of docs/spec/config.md#shares for `memory = "<N>GB"` (GB = 10^9 bytes, the parser of config
/// check), in bytes: its need and 31% of what the needs of all services leave, by the table of a file with no seeds, no
/// Tor and the relay on.
fn collect_part(memory: &str) -> u64 {
    let gb: u64 = memory.strip_suffix("GB").unwrap().parse().unwrap();
    786_114_304 + (gb * 1_000_000_000 - 2_866_489_088) * 31 / 100
}

// Property: the static binary is the CLI outside Compose, with no engine and an empty environment: `relay normalize`
// prints the canonical form of a URL, `schema json doctor` prints the committed schema, and `config check` passes the
// first file, whose estimates read the seed list that the binary holds, with the collect share of its memory. Sources of truth: the URL rules as bigbrotr_core::url::canonical applies them
// (docs/spec/census.md#url-rules), the committed crates/store/schemas/doctor-1.json, and the formula of
// docs/spec/config.md#shares computed here (shares).
#[test]
#[ignore = "release build: ci.yml release-build"]
fn static_binary_is_the_cli() {
    let path = PathBuf::from(var(BINARY));
    let cli = |args: &[&str]| {
        let out = run(Command::new(&path)
            .args(args)
            .env_clear()
            .current_dir(root()));
        String::from_utf8(out.stdout).unwrap()
    };

    let url = "WSS://Relay.Example.COM/";
    let line = cli(&["relay", "normalize", url]);
    assert_eq!(
        line.split('\t').next(),
        Some(canonical(url).unwrap().as_str()),
        "{line}"
    );

    assert_eq!(
        cli(&["schema", "json", "doctor"]),
        read("crates/store/schemas/doctor-1.json")
    );

    let doc = cli(&["config", "check", "--json", "config/example.toml"]);
    let doc: serde_json::Value = serde_json::from_str(&doc).unwrap();
    assert_eq!(doc["ok"], true, "{doc}");
    let example: toml::Table = read("config/example.toml").parse().unwrap();
    let collect = collect_part(example["resources"]["memory"].as_str().unwrap());
    let parts = doc["memory"]["parts"].as_array().unwrap();
    let part = parts.iter().find(|p| p["service"] == "collect").unwrap();
    assert_eq!(part["bytes"], collect, "{doc}");
}

/// What the build step of the Dockerfile gives cargo as `BIGBROTR_BUILD_COMMIT` with the build arguments `given`, or
/// `unset`: its RUN line in `sh`, with the defaults of its ARG lines, and with `cargo` and `cp` as functions.
fn commit_of_the_build(given: &[(&str, &str)]) -> String {
    let joined = read("Dockerfile").replace("\\\n", " ");
    let args = joined
        .lines()
        .filter_map(|l| l.strip_prefix("ARG ")?.split_once('='));
    let run = joined.lines().find_map(|l| l.strip_prefix("RUN ")).unwrap();
    let words: Vec<&str> = run
        .split_whitespace()
        .filter(|w| !w.starts_with("--mount="))
        .collect();
    let script = format!(
        "cargo() {{ echo \"${{BIGBROTR_BUILD_COMMIT-unset}}\"; }}; cp() {{ :; }}; {}",
        words.join(" ")
    );
    let out = Command::new("sh")
        .args(["-ec", &script])
        .env_remove("BIGBROTR_BUILD_COMMIT")
        .envs(args)
        .envs(given.iter().copied())
        .output()
        .unwrap();
    assert!(out.status.success(), "{script}: {out:?}");
    String::from_utf8(out.stdout).unwrap().trim_end().to_owned()
}

// Property: an image passes for a release only when its build asks for that with BIGBROTR_RELEASE=yes. With no argument,
// or with another word there, the build gets the null id of git, so its version is marked `+0000000`; a commit that is
// given reaches cargo as it is, an empty one too, which build.rs refuses (net::user_agent_names_the_build). Source of
// truth: docs/spec/collect.md#user-agent, and the null id as git defines it, 40 zeros.
#[test]
fn image_with_no_commit_is_marked() {
    let null = "0".repeat(40);
    let commit = "8ecf9941e561488f8b8ace105184317f44249643";
    for (given, want) in [
        (&[][..], null.as_str()),
        (&[("BIGBROTR_RELEASE", "")], &null),
        (&[("BIGBROTR_RELEASE", "true")], &null),
        (&[("BIGBROTR_BUILD_COMMIT", commit)], commit),
        (&[("BIGBROTR_BUILD_COMMIT", "")], ""),
        (&[("BIGBROTR_RELEASE", "yes")], "unset"),
        (
            &[
                ("BIGBROTR_BUILD_COMMIT", commit),
                ("BIGBROTR_RELEASE", "yes"),
            ],
            "unset",
        ),
    ] {
        assert_eq!(commit_of_the_build(given), want, "{given:?}");
    }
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
/// --locked, a feature of the test builds.
fn unpinned(dockerfile: &str) -> Vec<String> {
    let joined = dockerfile.replace("\\\n", " ");
    let mut stages = vec!["scratch".to_owned()];
    let mut found = Vec::new();
    for line in joined.lines().map(str::trim) {
        let words: Vec<&str> = line.split_whitespace().collect();
        if !line.starts_with('#') && ["test-dial", "test-clock"].iter().any(|f| line.contains(f)) {
            found.push(line.to_owned());
            continue;
        }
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
                if foreign || fetch || (build && !words.contains(&"--locked")) {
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
// pinned by digest), docs/spec/collect.md#dial-guard and docs/spec/code.md#one-clock (no feature of a test build in a
// release).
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
            "--features \"$FEATURES\"",
            "--features test-dial",
        ),
        (
            "the test feature as the default of the argument",
            "ARG FEATURES=\n",
            "ARG FEATURES=bigbrotr-core/test-clock\n",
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

/// The paths that the build stage of `dockerfile` has at the place that they have in the repository.
fn copied(dockerfile: &str) -> Vec<&str> {
    let copies = dockerfile.lines().filter_map(|l| l.strip_prefix("COPY "));
    let mut found = Vec::new();
    for copy in copies.filter(|copy| !copy.starts_with("--from=")) {
        let (sources, to) = copy.rsplit_once(' ').unwrap();
        let sources = sources.split(' ');
        found.extend(sources.filter(|path| to == *path || (to == "./" && !path.contains('/'))));
    }
    found
}

/// The files of Rust under `dir`.
fn rust_files(dir: &Path, found: &mut Vec<PathBuf>) {
    for entry in std::fs::read_dir(dir).unwrap() {
        let path = entry.unwrap().path();
        if path.is_dir() {
            rust_files(&path, found);
        } else if path.extension().is_some_and(|e| e == "rs") {
            found.push(path);
        }
    }
}

/// `text` as rustfmt writes it, without its comments and the items under `#[cfg(test)]`, and the names of the modules of
/// other files among them.
fn without_tests(text: &str) -> (String, Vec<&str>) {
    let (mut kept, mut modules) = (String::new(), Vec::new());
    let mut lines = text.lines().filter(|l| !l.trim_start().starts_with("//"));
    while let Some(line) = lines.next() {
        if line.trim_start() != "#[cfg(test)]" {
            kept.push_str(line);
            kept.push('\n');
            continue;
        }
        let indent = &line[..line.len() - line.trim_start().len()];
        let item = lines.find(|l| !l.trim_start().starts_with("#[")).unwrap();
        if item.ends_with(';') {
            let name = item.trim_end_matches(';').rsplit_once("mod ");
            modules.extend(name.map(|(_, name)| name));
        } else if !item.ends_with('}') {
            let ends = |l: &&str| {
                l.strip_prefix(indent)
                    .is_some_and(|l| matches!(l, "}" | "};"))
            };
            lines.find(ends).unwrap();
        }
    }
    (kept, modules)
}

/// The path of the literals of `args`, the arguments of a macro that reads a file, from the root of the repository: of
/// a file in `folder` of the crate `krate`. `None`: it is in the folder of the build script, which is scanned itself.
/// What a macro puts behind the literals is not in it.
fn literals(args: &str, folder: &Path, krate: &Path) -> Option<PathBuf> {
    let mut quoted = args.split('"').skip(1).step_by(2);
    let mut path = quoted.next()?.to_owned();
    let from = match path.as_str() {
        "OUT_DIR" => return None,
        "CARGO_MANIFEST_DIR" => {
            path = quoted.next()?.trim_start_matches('/').to_owned();
            krate
        }
        _ => folder,
    };
    path.extend(quoted);
    let mut place = PathBuf::new();
    for part in from.join(path).components() {
        if part.as_os_str() == ".." {
            place.pop();
        } else {
            place.push(part);
        }
    }
    Some(place)
}

/// Every path outside `crates/` that the code of a crate, or its build script, puts into a binary.
fn embedded() -> BTreeSet<PathBuf> {
    let (mut files, mut of_tests, mut found) = (Vec::new(), Vec::new(), BTreeSet::new());
    let root = root().canonicalize().unwrap();
    for krate in std::fs::read_dir(root.join("crates")).unwrap() {
        let krate = krate.unwrap().path();
        let mut sources = Vec::new();
        rust_files(&krate.join("src"), &mut sources);
        sources.extend(Some(krate.join("build.rs")).filter(|script| script.exists()));
        files.extend(sources.into_iter().map(|file| (krate.clone(), file)));
    }
    let texts: Vec<String> = files
        .iter()
        .map(|(_, file)| std::fs::read_to_string(file).unwrap())
        .collect();
    let code: Vec<(String, Vec<&str>)> = texts.iter().map(|text| without_tests(text)).collect();
    for ((_, file), (_, modules)) in files.iter().zip(&code) {
        let folder = match file.file_stem().and_then(|s| s.to_str()) {
            Some("mod" | "lib" | "main") => file.parent().unwrap().to_owned(),
            _ => file.with_extension(""),
        };
        of_tests.extend(modules.iter().map(|module| folder.join(module)));
    }
    for ((krate, file), (text, _)) in files.iter().zip(&code) {
        let is_of_tests = |module: &PathBuf| file.with_extension("").starts_with(module);
        if of_tests.iter().any(is_of_tests) {
            continue;
        }
        let folder = file.parent().unwrap();
        let mut paths = Vec::new();
        for (at, call) in text.match_indices("include") {
            let after = &text[at + call.len()..];
            let args = ["!(", "_str!(", "_bytes!("];
            if let Some(args) = args.iter().find_map(|name| after.strip_prefix(name)) {
                let args = args.split([';', '\n']).next().unwrap();
                paths.extend(literals(args, folder, krate));
            }
        }
        if file.ends_with("build.rs") {
            let outside = text.split('"').filter(|text| text.starts_with("../"));
            paths.extend(outside.filter_map(|path| literals(&format!("\"{path}\""), krate, krate)));
        }
        let outside = paths.iter().map(|path| path.strip_prefix(&root).unwrap());
        found.extend(
            outside
                .filter(|path| !path.starts_with("crates"))
                .map(Path::to_owned),
        );
    }
    found
}

// Property: the build of each image has every file outside `crates/` that a crate embeds, at the place that the crate
// names, and each path that it copies holds one of them. Source of truth: the `include_str!`, `include_bytes!` and
// `include!` of the code that is not of the tests, and the paths of the build scripts.
#[test]
fn image_holds_what_the_crates_embed() {
    let embedded = embedded();
    for known in [
        "config",
        "design/brand/png/social-card.png",
        "design/study/system/signs.svg",
        "migrations/postgres/0001_record.sql",
    ] {
        assert!(embedded.contains(Path::new(known)), "{known}: {embedded:?}");
    }
    for file in ["Dockerfile", "tests/load/Dockerfile"] {
        let dockerfile = read(file);
        let copied = copied(&dockerfile);
        let missing: Vec<&PathBuf> = embedded
            .iter()
            .filter(|path| !copied.iter().any(|copy| path.starts_with(copy)))
            .collect();
        assert!(missing.is_empty(), "{file} does not copy {missing:?}");
        let mut unused = copied;
        unused.retain(|copy| !embedded.iter().any(|path| path.starts_with(copy)));
        assert_eq!(unused, ["Cargo.toml", "Cargo.lock", "crates"], "{file}");
    }
}
