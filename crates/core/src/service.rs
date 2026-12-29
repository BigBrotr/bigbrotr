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
        let is_plan = words.first() == Some(&"bigbrotr") && words.contains(&"--dry-run");
        is_plan
            || matches!(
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
/// was removed. With all the roles in `services` (collect is in none where no relay is to be read) an `up` was cut short
/// (docs/spec/deploy.md#cut-short): `up -d` alone ends it. It starts what no row of a role names too, as the service
/// `reader`, and where `--no-recreate` starts the containers of the release before, it makes them again.
pub fn start(services: &[Service]) -> String {
    const UP: &str = "docker compose up -d";
    let each = [Service::Census, Service::Maintain, Service::Serve];
    if each.iter().all(|role| services.contains(role)) {
        return UP.to_owned();
    }
    let names: Vec<&str> = services.iter().map(|s| s.name()).collect();
    format!("{UP} --no-recreate {}", names.join(" "))
}

#[cfg(test)]
mod tests {
    use super::*;

    // Property: a start names the services that do not run and makes no container again; with every role in the list, with
    // collect and without it, it is the `up` that was cut short. Source of truth: docs/spec/cli.md#repairs, the texts by
    // hand.
    #[test]
    fn a_start_of_every_role_names_none() {
        use Service::{Census, Collect, Maintain, Postgres, Serve};
        for (services, names) in [
            (&[Collect, Census, Maintain, Serve][..], ""),
            (&[Census, Maintain, Serve], ""),
            (&Service::ALL, ""),
            (
                &[Collect, Census, Serve],
                " --no-recreate collect census serve",
            ),
            (&[Collect, Maintain], " --no-recreate collect maintain"),
            (&[Postgres], " --no-recreate postgres"),
        ] {
            let want = format!("docker compose up -d{names}");
            assert_eq!(start(services), want);
        }
    }
}
