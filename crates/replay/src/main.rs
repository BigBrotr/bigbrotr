//! `bigbrotr-replay`: the tools of the replay server; today `loadtest` (docs/spec/code.md#load-test). Never in the
//! product image.

use std::process::ExitCode;

use bigbrotr_replay::loadtest::{self, Cli};
use clap::Parser;

#[tokio::main]
async fn main() -> ExitCode {
    let Cli::Loadtest(args) = Cli::parse();
    match loadtest::run(args).await {
        Ok(_) => ExitCode::SUCCESS,
        Err(e) => {
            eprintln!("bigbrotr-replay loadtest: {e}");
            ExitCode::FAILURE
        }
    }
}
