//! Lane deploy inside the binary: `config env` and `completions` (docs/spec/cli.md#short-commands,
//! docs/spec/deploy.md#compose). The work of both is #559; this file is their entry point.

use crate::cli::{Failure, Shell};

/// `bigbrotr config env`: write `deploy/` and the marked block of `.env` from `bigbrotr.toml`.
pub(crate) fn config_env() -> Result<u8, Failure> {
    Err(Failure::unbuilt("config env"))
}

/// `bigbrotr completions <shell>`: the completion script on stdout.
pub(crate) fn completions(shell: Shell) -> Result<u8, Failure> {
    let name = match shell {
        Shell::Bash => "bash",
        Shell::Zsh => "zsh",
        Shell::Fish => "fish",
    };
    Err(Failure::unbuilt(&format!("completions {name}")))
}
