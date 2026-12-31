//! `bigbrotr-replay`: events and relays for a trial of the product. Never in the product image.

use std::process::ExitCode;

use bigbrotr_replay::{generate, serve};
use clap::Parser;

#[derive(Parser)]
#[command(name = "bigbrotr-replay", version)]
enum Cli {
    /// N valid signed events with the shape of the test corpus, as zstd JSON lines.
    Generate(generate::Args),
    /// The signed events of a file as relays, until it is stopped.
    Serve(serve::Args),
}

#[tokio::main]
async fn main() -> ExitCode {
    match Cli::parse() {
        Cli::Generate(args) => match generate::run(&args) {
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
