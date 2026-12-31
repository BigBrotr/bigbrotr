//! A ClickHouse server of a test's own (docs/spec/code.md#own-engine).

use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::Duration;

use super::fresh_name;
use crate::migrations::access;

/// A ClickHouse server of its own: a container of the image of compose.yaml, with the storage policies of its
/// `clickhouse-storage` config and the health check of its service, on a free port of 127.0.0.1, for a property that the
/// shared server cannot have without a change for every other client (docs/spec/code.md#own-engine). The container and
/// its data volume go when the test ends.
pub struct OwnClickHouse {
    name: String,
    image: String,
    /// The shell command of the health check of the service, which Compose runs as `sh -c` in the container.
    probe: String,
    storage: PathBuf,
}

impl OwnClickHouse {
    /// Starts the server and waits until it answers. `dir` takes a file that the container reads.
    pub fn start(dir: &Path) -> OwnClickHouse {
        Self::run(dir, &[], false)
    }

    /// `start`, with the policy `derived` on a disk of its own, which `mount`, arguments of `docker run`, mounts at
    /// `/derived`.
    pub fn start_with(dir: &Path, mount: &[&str]) -> OwnClickHouse {
        Self::run(dir, mount, true)
    }

    /// `start`, and the server reads the files `*.xml` of `configuration` too, at each of its starts. As in an installation
    /// nothing else makes the database `bigbrotr`: the entrypoint has no server of its own before this one. Its environment
    /// names the rights of this build, as the one that `config env` gives the container does.
    pub fn start_configured(dir: &Path, configuration: &Path) -> OwnClickHouse {
        let mount = format!(
            "{}:/etc/clickhouse-server/conf.d:ro",
            configuration.display()
        );
        let rights = format!("{}={}", access::VARIABLE, access::fingerprint());
        let env = ["-e", "CLICKHOUSE_DB=", "-e", &rights];
        Self::run(dir, &[&["-v", &mount], &env[..]].concat(), false)
    }

    fn run(dir: &Path, more: &[&str], has_derived: bool) -> OwnClickHouse {
        let compose = std::fs::read_to_string(
            Path::new(env!("CARGO_MANIFEST_DIR")).join("../../compose.yaml"),
        )
        .expect("the service clickhouse of compose.yaml");
        // The lines of the service, up to the next service.
        let service: Vec<&str> = compose
            .split("\n  clickhouse:\n")
            .nth(1)
            .expect("the service clickhouse of compose.yaml")
            .lines()
            .take_while(|l| l.is_empty() || l.starts_with("    "))
            .collect();
        let image = service
            .iter()
            .find_map(|l| l.trim().strip_prefix("image:"))
            .expect("the service clickhouse of compose.yaml")
            .trim()
            .to_owned();
        // `CMD-SHELL` runs the string with `sh -c`; YAML reads `\"` as `"`, and Compose reads `$$` as `$`.
        let probe = service
            .iter()
            .find_map(|l| l.trim().strip_prefix(r#"test: ["CMD-SHELL", ""#))
            .and_then(|l| l.strip_suffix(r#""]"#))
            .expect("the service clickhouse of compose.yaml")
            .replace(r#"\""#, "\"")
            .replace("$$", "$");
        let policies: Vec<&str> = compose
            .split("\n  clickhouse-storage:\n    content: |\n")
            .nth(1)
            .expect("the service clickhouse of compose.yaml")
            .lines()
            .take_while(|l| l.starts_with("      "))
            .collect();
        // `t_<unix>_` first, as a test database (docs/spec/code.md#own-engine).
        let name = format!("{}_clickhouse", fresh_name());
        let storage = dir.join(format!("{name}_storage.xml"));
        let mut policies = policies.join("\n");
        if has_derived {
            for (one, two) in [
                (
                    "<policies>",
                    "<disks><second><type>local</type><path>/derived/</path></second></disks><policies>",
                ),
                (
                    "<derived><volumes><main><disk>default",
                    "<derived><volumes><main><disk>second",
                ),
            ] {
                assert_eq!(policies.matches(one).count(), 1, "{one}");
                policies = policies.replace(one, two);
            }
        }
        std::fs::write(&storage, policies).expect("the folder of the test");
        let own = OwnClickHouse {
            name,
            image,
            probe,
            storage,
        };
        let mount = format!(
            "{}:/etc/clickhouse-server/config.d/storage.xml:ro",
            own.storage.display()
        );
        let env = |kv: &str| ["-e".to_owned(), kv.to_owned()];
        let mut args: Vec<String> = [
            "run",
            "-d",
            "--name",
            &own.name,
            "-p",
            "127.0.0.1::8123",
            "--memory",
            "2g",
            // A test that the runner kills leaves its container: one core of it can then stay busy, and this is its bound.
            "--cpus",
            "2",
        ]
        .map(str::to_owned)
        .to_vec();
        for kv in [
            "CLICKHOUSE_USER=bigbrotr",
            "CLICKHOUSE_PASSWORD=bigbrotr",
            "CLICKHOUSE_DEFAULT_ACCESS_MANAGEMENT=1",
            "CLICKHOUSE_DB=bigbrotr",
        ] {
            args.extend(env(kv));
        }
        args.extend(more.iter().map(|&arg| arg.to_owned()));
        args.extend(["-v".to_owned(), mount, own.image.clone()]);
        own.docker(&args.iter().map(String::as_str).collect::<Vec<_>>());
        own.ready();
        own
    }

    pub fn name(&self) -> &str {
        &self.name
    }

    pub fn image(&self) -> &str {
        &self.image
    }

    /// What `docker` prints with `args`.
    pub fn docker(&self, args: &[&str]) -> String {
        let out = Command::new("docker").args(args).output().expect("docker");
        assert!(
            out.status.success(),
            "docker {args:?}: {}",
            String::from_utf8_lossy(&out.stderr)
        );
        String::from_utf8_lossy(&out.stdout).trim().to_owned()
    }

    /// The address of the server, `http://127.0.0.1:<port>`: the published port changes when the container starts
    /// again.
    pub fn url(&self) -> String {
        format!("http://{}", self.docker(&["port", &self.name, "8123/tcp"]))
    }

    /// Waits until the server answers on the address of the container, by the health check of the service. At each
    /// start (`CLICKHOUSE_DB`) the entrypoint first runs a server on 127.0.0.1 only, which a probe at `$HOSTNAME` does
    /// not reach. Each probe is a docker command that blocks, so the loop needs no pause; the deadline only ends a
    /// hang. A container that stopped fails at once, with its log.
    pub fn ready(&self) {
        let deadline = std::time::Instant::now() + Duration::from_secs(300);
        loop {
            let probe = Command::new("docker")
                .args(["exec", &self.name, "sh", "-c", &self.probe])
                .output()
                .expect("docker");
            if probe.status.success() {
                return;
            }
            let state = self.docker(&[
                "inspect",
                "-f",
                "{{.State.Running}} {{.State.ExitCode}}",
                &self.name,
            ]);
            if !state.starts_with("true ") {
                let log = Command::new("docker")
                    .args(["logs", &self.name])
                    .output()
                    .expect("docker");
                panic!(
                    "{} stopped (running, exit code: {state}): {}\nlog:\n{}{}",
                    self.name,
                    String::from_utf8_lossy(&probe.stderr).trim(),
                    String::from_utf8_lossy(&log.stdout),
                    String::from_utf8_lossy(&log.stderr)
                );
            }
            assert!(
                std::time::Instant::now() < deadline,
                "{} not ready: {}",
                self.name,
                String::from_utf8_lossy(&probe.stderr).trim()
            );
        }
    }
}

impl Drop for OwnClickHouse {
    fn drop(&mut self) {
        let _ = Command::new("docker")
            .args(["rm", "-f", "-v", &self.name])
            .output();
        let _ = std::fs::remove_file(&self.storage);
    }
}
