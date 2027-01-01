//! deploy/staging/install and a run on the staging stack (docs/spec/deploy.md#staging: the build of the run holds the
//! stack for the time of the run). Each test runs the real script on a staging folder of its own under CARGO_TARGET_TMPDIR,
//! with the run folders of the 65-minute runs in it, and the commit of a build folder that the test made (never HEAD,
//! which can move while the test runs); a test that starts a stack starts a real Compose project of its own, never
//! bigbrotr-staging.

use std::os::unix::fs::MetadataExt;
use std::path::{Path, PathBuf};
use std::process::{Command, Output};
use std::time::{SystemTime, UNIX_EPOCH};

use bigbrotr_store::testkit::fresh_name;

use super::generated::{BASE, BIN};
use super::stack::{PINNED, VERSION, edge_subnet, release_files, text};
use super::{Removed, read, root};

/// A new, empty staging folder, removed when the first value goes; its name is also a Compose project name of its own
/// (t_UNIXSECONDS_RANDOM). Bind the first value before the guards of the stacks in the folder, so it goes after them.
fn staging(test: &str) -> (Removed, PathBuf, String) {
    let name = fresh_name();
    let dir = PathBuf::from(env!("CARGO_TARGET_TMPDIR"))
        .join("staging")
        .join(test)
        .join(&name);
    std::fs::create_dir_all(&dir).unwrap();
    (Removed(dir.clone()), dir, name)
}

fn now_ms() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap()
        .as_millis()
        .try_into()
        .unwrap()
}

/// deploy/staging/install of the repository `repo`, with the staging folder `staging`, for the commit `sha`. A test
/// passes the SHA of its build folder, never HEAD: install reads HEAD again, and a commit in the worktree between the
/// two reads makes it build the real folder of the new HEAD, whose .env names the project bigbrotr-staging (#1959).
fn install(repo: &Path, staging: &Path, sha: &str) -> Output {
    install_command(repo, staging, &[sha]).output().unwrap()
}

/// deploy/staging/install of the repository `repo` with the words `args` (an option and the SHA of a build folder).
fn install_command(repo: &Path, staging: &Path, args: &[&str]) -> Command {
    let mut c = Command::new(repo.join("deploy/staging/install"));
    c.args(args)
        .env("STAGING", staging)
        .env_remove("RUN_LOG")
        .env_remove("COMPOSE_PROJECT_NAME")
        .env_remove("GIT_DIR")
        .env_remove("GIT_WORK_TREE")
        .env_remove("GIT_INDEX_FILE");
    c
}

fn stderr(out: &Output) -> String {
    String::from_utf8_lossy(&out.stderr).into_owned()
}

/// The commit of HEAD in the repository `repo`. A test reads it once and passes it to install.
fn head(repo: &Path) -> String {
    let out = git(repo, &["rev-parse", "HEAD^{commit}"]);
    assert!(out.status.success(), "{}", stderr(&out));
    String::from_utf8(out.stdout).unwrap().trim().to_owned()
}

/// `git <args>` in `repo`, with no repository from the caller's environment (a hook of git sets GIT_DIR).
fn git(repo: &Path, args: &[&str]) -> Output {
    Command::new("git")
        .args(args)
        .current_dir(repo)
        .env_remove("GIT_DIR")
        .env_remove("GIT_WORK_TREE")
        .env_remove("GIT_INDEX_FILE")
        .output()
        .unwrap()
}

/// A build folder that install takes as done: its compose.yaml runs project `project` with `services`.
fn build(dir: &Path, project: &str, services: &str) {
    std::fs::create_dir_all(dir).unwrap();
    std::fs::write(dir.join(".done"), "").unwrap();
    std::fs::write(
        dir.join("compose.yaml"),
        format!("name: {project}\nservices: {services}\n"),
    )
    .unwrap();
}

/// `docker <args>` in `dir`, with no project name from the caller's environment.
fn docker(dir: &Path, args: &[&str]) -> Output {
    Command::new("docker")
        .args(args)
        .env_remove("COMPOSE_PROJECT_NAME")
        .current_dir(dir)
        .output()
        .unwrap()
}

/// Removes the stack of a test, also when the test fails.
struct Cleanup {
    dir: PathBuf,
}

impl Drop for Cleanup {
    fn drop(&mut self) {
        docker(
            &self.dir,
            &["compose", "down", "--volumes", "--remove-orphans"],
        );
    }
}

/// The services of `project` whose container runs.
fn running(dir: &Path, project: &str) -> String {
    let out = docker(
        dir,
        &[
            "ps",
            "--filter",
            &format!("label=com.docker.compose.project={project}"),
            "--filter",
            "status=running",
            "--format",
            "{{.Label \"com.docker.compose.service\"}}",
        ],
    );
    assert!(out.status.success(), "{}", stderr(&out));
    String::from_utf8_lossy(&out.stdout).trim().to_owned()
}

/// A service that waits, and leaves what the test writes in the folder `data` beside the build folders, as the uid of
/// the test: that of the engines of an installation.
fn keep(more: &str) -> String {
    let own = std::fs::metadata(root()).unwrap();
    format!(
        "{{keep: {{image: 'busybox:1.37', entrypoint: [sleep, '86400'], stop_signal: SIGKILL, user: '{}:{}', \
         volumes: ['../data:/data'], {more}}}}}",
        own.uid(),
        own.gid()
    )
}

/// The key that publishes a port that `port` holds, so no container with it starts.
fn taken(port: &std::net::TcpListener) -> String {
    let port = port.local_addr().unwrap().port();
    format!("ports: ['127.0.0.1:{port}:80']")
}

// Property: an install that fails leaves the old stack running on its data and `current` on it. A compose file that
// does not parse and a commit with no image are refused before the old stack stops. After a start that fails (a
// published port that another process holds, a migrate that says that another build made the database) the words of
// migrate are printed, the old build starts again, and the data and the RUN_START of a run stay. Old and new are one
// Compose project, as on staging. Source of truth: docs/spec/deploy.md#staging (the stack runs the build of `current`;
// only `--fresh` drops the data) and #upgrade (the words of migrate).
#[test]
fn install_failure_keeps_the_old_stack() {
    let (_folder, dir, project) = staging("keep");
    let sha = head(&root());
    let (old, new) = (dir.join("old"), dir.join(&sha));
    let _cleanup = Cleanup { dir: old.clone() };
    let port = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let run = dir.join("run-7d");
    std::fs::create_dir_all(&run).unwrap();
    // A migrate that finds the mark of the test in the data, says `why` and ends with exit code 2.
    let migrate = |why: &str| {
        let own = std::fs::metadata(root()).unwrap();
        let say = format!("test ! -e /data/mark || {{ echo \"{why}\" >&2; exit 2; }}");
        let depends = "depends_on: {migrate: {condition: service_completed_successfully}}";
        let service = keep(depends);
        format!(
            "{}, migrate: {{image: 'busybox:1.37', entrypoint: [sh, -c, '{say}'], user: '{}:{}', \
             volumes: ['../data:/data']}}}}",
            service.strip_suffix('}').unwrap(),
            own.uid(),
            own.gid()
        )
    };
    let words = "0001_record.sql: another build made this database: stop the installation, delete the folder \
                 BIGBROTR_DATA (./data by default) and start again";
    let no_image = "f".repeat(12);
    // (case, the services of the new build, the words of the error, the old stack was stopped)
    let cases = [
        (
            "a compose file that does not parse",
            "[",
            "docker compose config",
            false,
        ),
        (
            "a port that another process holds",
            &keep(&taken(&port)),
            "docker compose up",
            true,
        ),
        (
            "a migrate that fails",
            &migrate("a secret file is missing"),
            "a secret file is missing",
            true,
        ),
        ("other tables", &migrate(words), words, true),
    ];
    for (case, services, want, stopped) in cases {
        build(&old, &project, &keep(""));
        std::os::unix::fs::symlink("old", dir.join("current")).unwrap();
        std::fs::create_dir_all(dir.join("data")).unwrap();
        std::fs::write(dir.join("data/mark"), "").unwrap();
        std::fs::write(run.join("RUN_START"), (now_ms() - 4_000_000).to_string()).unwrap();
        let up = docker(&old, &["compose", "up", "-d", "--wait"]);
        assert!(up.status.success(), "{case}: {}", stderr(&up));
        build(&new, &project, services);
        let out = install(&root(), &dir, &sha);
        let err = stderr(&out);
        assert_eq!(out.status.code(), Some(1), "{case}: {err}");
        assert!(err.contains(want), "{case}: {err}");
        assert_eq!(err.ends_with("old runs again\n"), stopped, "{case}: {err}");
        assert_eq!(running(&dir, &project), "keep", "{case}");
        assert!(dir.join("data/mark").exists(), "{case}: the data");
        assert!(run.join("RUN_START").exists(), "{case}: RUN_START");
        assert_eq!(
            std::fs::read_link(dir.join("current")).unwrap(),
            PathBuf::from("old"),
            "{case}"
        );
        std::fs::remove_file(dir.join("current")).unwrap();
    }
    drop(port);

    // A commit that no image is of: refused with the name of the image, the stack runs.
    std::fs::remove_file(new.join(".done")).unwrap();
    let mut refused = install_command(&root(), &dir, &[&sha]);
    let out = refused
        .env("IMAGE", format!("127.0.0.1:1/{no_image}"))
        .output()
        .unwrap();
    let err = stderr(&out);
    assert_eq!(out.status.code(), Some(1), "{err}");
    assert!(
        err.contains(&format!("no image 127.0.0.1:1/{no_image}:dev-{sha}")),
        "{err}"
    );
    assert_eq!(running(&dir, &project), "keep");
}

/// The containers, networks and images of the staging project `name` and of its restore drill, removed when it goes.
struct Project(String);

impl Drop for Project {
    fn drop(&mut self) {
        let at = Path::new("/");
        for project in [format!("{}-restore", self.0), self.0.clone()] {
            docker(at, &["compose", "-p", &project, "down", "--volumes"]);
        }
        let of = format!("{}/bigbrotr", self.0);
        let images = docker(
            at,
            &["image", "ls", &of, "--format", "{{.Repository}}:{{.Tag}}"],
        );
        for image in String::from_utf8_lossy(&images.stdout).lines() {
            docker(at, &["image", "rm", image]);
        }
    }
}

/// `text` with each pair replaced; every first part has to be there.
fn changed(mut text: String, pairs: &[(&str, &str)]) -> String {
    for (from, to) in pairs {
        assert!(text.contains(from), "no {from}");
        text = text.replace(from, to);
    }
    text
}

/// A repository with the staging scripts for a project of the test: its name, a free port, the first two cores, health
/// checks each second. Two commits, each with the seed list `seeds`, and the image `dev-<commit>` of each: the binary
/// of this build and the release Compose file, with the images of the test host in place of the pinned ones.
fn staging_repo(at: &Path, project: &str, seeds: &str) -> [String; 2] {
    let of = format!("{project}/bigbrotr");
    let names = [
        ("bigbrotr-staging", project),
        ("ghcr.io/bigbrotr/bigbrotr", of.as_str()),
    ];
    let quick = "healthcheck: {interval: 1s, timeout: 10s, retries: 90}";
    let role = |name: &str| {
        let line = format!("  {name}: *role\n");
        (line, format!("  {name}: {{<<: *role, {quick}}}\n"))
    };
    let [collect, census, maintain, serve] = ["collect", "census", "maintain", "serve"].map(role);
    let staging = at.join("deploy/staging");
    std::fs::create_dir_all(&staging).unwrap();
    // The ports and the networks of the host are for the real staging stack.
    let (edge, edge_of_drill) = (edge_subnet(), edge_subnet());
    let install = [
        ("HTTP_PORT=27070", "HTTP_PORT=0"),
        ("172.31.254.0/28", edge.as_str()),
    ];
    let drill = [("172.31.253.0/28", edge_of_drill.as_str())];
    for (name, own) in [("install", &install[..]), ("restore-drill", &drill)] {
        let file = staging.join(name);
        std::fs::copy(root().join("deploy/staging").join(name), &file).unwrap();
        std::fs::write(
            &file,
            changed(
                read(&format!("deploy/staging/{name}")),
                &[&names[..], own].concat(),
            ),
        )
        .unwrap();
    }
    let engine = format!("clickhouse: {{{quick}, ");
    let added = changed(
        read("deploy/staging/compose.override.yaml"),
        &[
            names[0],
            ("cpuset: \"24-27\"", "cpuset: \"0-1\""),
            ("127.0.0.1:28123:8123", "127.0.0.1::8123"),
            ("clickhouse: {", &engine),
            (&collect.0, &collect.1),
            (&maintain.0, &maintain.1),
            (&serve.0, &serve.1),
            (&census.0, &census.1),
        ],
    );
    std::fs::write(staging.join("compose.override.yaml"), added).unwrap();
    std::fs::create_dir_all(at.join("config")).unwrap();
    std::fs::write(at.join("config/seeds.txt"), seeds).unwrap();

    let image = at.join("image");
    std::fs::create_dir_all(&image).unwrap();
    text(&release_files(&image, PINNED, VERSION), "release-files");
    let compose = std::fs::read_to_string(image.join("compose.yaml")).unwrap();
    let compose: Vec<String> = compose
        .replace(PINNED, &format!("{of}:runtime"))
        .lines()
        .map(|l| match l.trim_start().strip_prefix("image: ") {
            Some(i) if i.starts_with("clickhouse/") => {
                "    image: clickhouse/clickhouse-server:26.8".into()
            }
            Some(i) if i.starts_with("postgres:") => format!("    image: {BASE}"),
            _ => l.to_owned(),
        })
        .collect();
    std::fs::write(image.join("compose.yaml"), compose.join("\n") + "\n").unwrap();
    // No link: the build folder can be on another file system.
    std::fs::copy(env!("CARGO_BIN_EXE_bigbrotr"), image.join("bigbrotr")).unwrap();
    std::fs::write(
        image.join("Dockerfile"),
        format!(
            "FROM {BASE}\nCOPY bigbrotr {BIN}\nCOPY compose.yaml /usr/share/bigbrotr/compose.yaml\n\
             STOPSIGNAL SIGTERM\nENTRYPOINT [\"{BIN}\"]\n"
        ),
    )
    .unwrap();
    text(
        &docker(
            &image,
            &["build", "-q", "-t", &format!("{of}:runtime"), "."],
        ),
        "build",
    );

    text(&git(at, &["init", "-q"]), "git init");
    text(&git(at, &["add", "deploy", "config"]), "git add");
    ["one", "two"].map(|message| {
        let commit = [
            "-c",
            "user.name=t",
            "-c",
            "user.email=t@example.com",
            "commit",
        ];
        let commit = [
            &commit[..],
            &["-q", "--allow-empty", "--no-verify", "-m", message],
        ]
        .concat();
        text(&git(at, &commit), "git commit");
        let sha = head(at);
        let tag = format!("{of}:dev-{sha}");
        text(
            &docker(at, &["tag", &format!("{of}:runtime"), &tag]),
            "docker tag",
        );
        sha
    })
}

/// The staging folder of one test: `staging_repo`, and the calls that its tests make on the installed build.
struct Staging {
    dir: PathBuf,
    repo: PathBuf,
    /// On another file system than the folder of the test, one that every Linux host lets a user write to.
    backup: PathBuf,
    /// The commits of the repository.
    commits: [String; 2],
    _project: Project,
    _removed: [Removed; 3],
}

impl Staging {
    fn new(test: &str) -> Staging {
        let (folder, dir, name) = staging(test);
        let repo = dir.with_file_name(format!("{name}_repo"));
        let backup = Path::new("/dev/shm").join(&name);
        let removed = [folder, Removed(repo.clone()), Removed(backup.clone())];
        let _project = Project(name.clone());
        let seeds = "# date: 2026-12-14\n# network_rate: 3000000\n# relays_per_event: 9.69\n\
                     wss://seed1.example.net  # 0.178 1\n";
        Staging {
            commits: staging_repo(&repo, &name, seeds),
            dir,
            repo,
            backup,
            _project,
            _removed: removed,
        }
    }

    /// `deploy/staging/install SHA`, which has to end well with every service up and healthy.
    fn install(&self, sha: &str) {
        let mut run = install_command(&self.repo, &self.dir, &[sha]);
        let out = run.env("BACKUP", &self.backup).output().unwrap();
        assert!(out.status.success(), "{}", stderr(&out));
        self.healthy();
        assert_eq!(
            std::fs::read_link(self.current()).unwrap(),
            PathBuf::from(sha)
        );
    }

    fn current(&self) -> PathBuf {
        self.dir.join("current")
    }

    fn compose(&self, args: &[&str]) -> String {
        text(
            &docker(&self.current(), &[&["compose"], args].concat()),
            "compose",
        )
    }

    fn healthy(&self) {
        let ps = self.compose(&["ps", "--format", "{{.Service}} {{.Health}}"]);
        let mut ps: Vec<&str> = ps.lines().collect();
        ps.sort_unstable();
        let services = [
            "census",
            "clickhouse",
            "collect",
            "maintain",
            "postgres",
            "serve",
        ];
        let mut want = services.map(|s| format!("{s} healthy")).to_vec();
        want.push("reader ".to_owned()); // it runs, with no check of its own
        want.sort_unstable();
        assert_eq!(ps, want);
    }

    fn sql(&self, sql: &str) -> String {
        let psql = [
            "exec",
            "-T",
            "--interactive=false",
            "postgres",
            "psql",
            "-U",
            "bigbrotr",
            "-Atc",
        ];
        self.compose(&[&psql[..], &[sql]].concat())
            .trim()
            .to_owned()
    }
}

// Property: the next build runs on the data and with the passwords of the one before, whose folder goes. Sources of
// truth: a mark that the test makes in the database, docs/spec/deploy.md#staging and #upgrade.
#[test]
fn install_keeps_the_data() {
    let at = Staging::new("schema");
    let [one, two] = &at.commits;
    let secret = || std::fs::read_to_string(at.current().join("secrets/pg_bigbrotr")).unwrap();
    let mark = "SELECT obj_description('schema_migrations'::regclass)";
    at.install(one);
    let password = secret();
    at.sql("COMMENT ON TABLE schema_migrations IS 'mark'");
    at.install(two);
    assert!(!at.dir.join(one).exists());
    assert_eq!(at.sql(mark), "mark");
    assert_eq!(secret(), password);
}

/// Property: an installation takes the next release by the commands of docs/spec/deploy.md#upgrade, with its record, a
/// backup from before it and the old `compose.yaml`.
#[test]
fn upgrade() {
    super::moves::upgrade();
}

/// Property: with the backups and the kept identity key of a host that is gone, the commands of
/// docs/spec/deploy.md#restore make the installation again: the same events, key and `bigbrotr.toml`. It makes no backup
/// before a person says that the old host is gone: the first daily backup comes with the first ticks of maintain, is
/// refused, and `status` says that the backup is off and how to go on; `backup run --take-over` ends that.
#[test]
fn restore_on_another_host() {
    super::moves::restore_on_another_host();
}
