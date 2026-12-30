//! `bigbrotr-replay`: the tools of the replay server: `loadtest` (docs/spec/code.md#load-test), `crash-drill`
//! (docs/spec/code.md#crash-drill), `generate` (docs/spec/flow.md#event-generator) and `serve`
//! (docs/spec/code.md#replay-serve). Never in the product image.

use std::process::ExitCode;

use bigbrotr_replay::loadtest::{self, Cli};
use bigbrotr_replay::serve;
use clap::Parser;

#[tokio::main]
async fn main() -> ExitCode {
    match Cli::parse() {
        Cli::Loadtest(args) => match loadtest::run(args).await {
            Ok(_) => ExitCode::SUCCESS,
            Err(e) => {
                eprintln!("bigbrotr-replay loadtest: {e}");
                ExitCode::FAILURE
            }
        },
        // A cycle that does not pass is exit 1 after the report: the tools/longrun job `crash` opens its issue.
        Cli::CrashDrill(args) => match loadtest::crash::run(args).await {
            Ok(true) => ExitCode::SUCCESS,
            Ok(false) => ExitCode::FAILURE,
            Err(e) => {
                eprintln!("bigbrotr-replay crash-drill: {e}");
                ExitCode::FAILURE
            }
        },
        Cli::Generate(args) => match bigbrotr_replay::generate::run(&args) {
            Ok(bytes) => {
                eprintln!(
                    "bigbrotr-replay generate: {} events, {bytes} bytes, {}",
                    args.events,
                    args.out.display()
                );
                ExitCode::SUCCESS
            }
            Err(e) => {
                eprintln!("bigbrotr-replay generate: {e}");
                ExitCode::FAILURE
            }
        },
        Cli::Serve(args) => match serve::start(&args).await {
            Ok(relays) => {
                for url in relays.urls() {
                    eprintln!("bigbrotr-replay serve: {url}");
                }
                std::future::pending().await
            }
            Err(e) => {
                eprintln!("bigbrotr-replay serve: {e}");
                ExitCode::from(2)
            }
        },
    }
}
