//! The services of an installation that a repair names, and the one text of each repair of a service
//! (docs/spec/cli.md#repairs). A repair names a service of this list alone, never a word of a row.

/// A service of `compose.yaml` that a person can have to start, restart or look at.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Service {
    Clickhouse,
    Postgres,
    Migrate,
    Collect,
    Census,
    Maintain,
    Serve,
}

impl Service {
    pub const ALL: [Service; 7] = [
        Service::Clickhouse,
        Service::Postgres,
        Service::Migrate,
        Service::Collect,
        Service::Census,
        Service::Maintain,
        Service::Serve,
    ];

    pub fn name(self) -> &'static str {
        match self {
            Service::Clickhouse => "clickhouse",
            Service::Postgres => "postgres",
            Service::Migrate => "migrate",
            Service::Collect => "collect",
            Service::Census => "census",
            Service::Maintain => "maintain",
            Service::Serve => "serve",
        }
    }

    /// Starts it when it does not run, with the services that it needs.
    pub fn start(self) -> String {
        start(&[self])
    }

    /// Ends its process, which hangs, and starts it again.
    pub fn restart(self) -> String {
        format!("docker compose restart {}", self.name())
    }

    /// Whether its container runs, a stopped one too.
    pub fn look(self) -> String {
        format!("docker compose ps -a {}", self.name())
    }

    /// What it wrote last.
    pub fn log(self) -> String {
        format!("docker compose logs {} --tail 50", self.name())
    }

    /// The way forward for one that does not answer.
    pub fn back(self) -> Vec<String> {
        vec![self.start(), self.look(), self.log()]
    }
}

/// `command` changes nothing: a screen says it after `more:`, and after `fix:` only one that mends something
/// (docs/spec/cli.md#first-screen). A step that is no command is one of a person, who changes something.
// Not a parser: the command is one that this program wrote.
pub fn only_reads(command: &str) -> bool {
    command.split("&&").all(|one| {
        let words: Vec<&str> = one.split_whitespace().collect();
        matches!(
            words.as_slice(),
            ["docker", "compose", "logs" | "ps", ..]
                | ["bigbrotr", "status" | "doctor" | "health", ..]
                | ["bigbrotr", "config", "check", ..]
                | ["bigbrotr", "relay" | "backup" | "key", "list" | "show", ..]
        )
    })
}

/// The word before a way forward: `fix` for a command that changes something, `more` for one that only reads.
// Not a parser: the command is one that this program wrote.
pub fn way(command: &str) -> &'static str {
    if only_reads(command) { "more" } else { "fix" }
}

/// Starts those of `services` that do not run. `up -d` alone makes each container again whose definition changed after
/// its start, the engines under a role too; `--no-recreate` leaves the ones that are there, and still makes one that
/// was removed.
pub fn start(services: &[Service]) -> String {
    let names: Vec<&str> = services.iter().map(|s| s.name()).collect();
    format!("docker compose up -d --no-recreate {}", names.join(" "))
}
