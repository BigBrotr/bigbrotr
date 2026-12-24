//! The project tool of the seed list (docs/spec/census.md#seeds): three commands, and one that does them in one pass, each
//! with an offline or scratch self-test. The scripts of the same names in gates/seeds run them.

mod build;
mod candidates;
mod cdn;
mod file;
mod fixture;
mod greedy;
mod installation;
mod list;
mod pass;
mod scratch;

use std::process::ExitCode;

use clap::Parser;

#[derive(Parser)]
#[command(
    name = "seeds",
    about = "Writes config/seeds.txt and config/cdn-ranges.txt (docs/spec/census.md#seeds)"
)]
enum Cmd {
    /// The whole pass on an installation: the candidates, `relay add`, the wait, and both files (census.md#seeds-first)
    Pass(pass::Args),
    /// The candidate URLs of the first list, for `bigbrotr relay add --file` (census.md#seeds-first)
    Candidates(candidates::Args),
    /// The seed list from the record of a window of the staging instance
    Build(build::Args),
    /// The CDN ranges from the lists that the providers publish
    Cdn(cdn::Args),
}

#[tokio::main]
async fn main() -> ExitCode {
    // The TLS of the feed relays: one process-wide provider, ring, as the product uses.
    #[allow(deprecated)]
    let _ = rustls::crypto::ring::default_provider().install_default();
    let result = match Cmd::parse() {
        Cmd::Pass(a) => pass::run(a).await,
        Cmd::Candidates(a) => candidates::run(a).await,
        Cmd::Build(a) => build::run(a).await,
        Cmd::Cdn(a) => cdn::run(a),
    };
    match result {
        Ok(line) => {
            println!("{line}");
            ExitCode::SUCCESS
        }
        Err(e) => {
            eprintln!("seeds: {e}");
            ExitCode::FAILURE
        }
    }
}
