//! The file that `init` writes, for the tests of a role, with the facts of the machine and the seed list fixed.
#![allow(clippy::unwrap_used, clippy::panic)]

use clap::Parser;

use super::*;
use crate::cli::{Cli, Command};
use crate::config::check_tests::fixture;
use crate::config::{GB, QuietHour};

/// The machine of docs/spec/config.md#init-tests, with the user that runs the test: `config env` refuses the files of
/// another one.
fn host(seeds: &Seeds) -> Host<'_> {
    Host {
        version: "0.3.0",
        today: Date::parse_day("2027-05-12").unwrap(),
        quiet_hour: QuietHour::default(),
        cores: 16,
        memory: Memory {
            total: 64 * GB,
            available: 58_200_000_000,
        },
        data: "./data".into(),
        disk: Some(Disk {
            device: "/dev/nvme0n1p2".into(),
            file_system: "ext4".into(),
            kind: Some("NVMe"),
            free: 3_600 * GB,
        }),
        speed: Measured::fast("./data"),
        uid: rustix::process::geteuid().as_raw(),
        gid: rustix::process::getegid().as_raw(),
        instance: "bigbrotr".into(),
        folder: None,
        seeds,
    }
}

fn args(args: &[&str]) -> InitArgs {
    let cli = Cli::try_parse_from(["bigbrotr", "init"].iter().chain(args)).unwrap();
    let Command::Init(args) = cli.command else {
        panic!("not init");
    };
    args
}

/// The `bigbrotr.toml` of `init FLAGS --yes`, not written.
fn planned(flags: &[&str], host: &Host<'_>) -> String {
    let answers = Answers::of(&args(flags), host.seeds).unwrap();
    let draft = draft(&answers, host).unwrap();
    files::plan(&answers, &draft, host, None).unwrap().toml
}

/// The checked file of `init FLAGS --yes`, for a test of a role.
pub(crate) fn checked_file(flags: &[&str]) -> crate::config::Checked {
    let seeds = fixture(3_000_000);
    let host = host(&seeds);
    crate::config::check_text(planned(flags, &host), host.today, &seeds)
}
