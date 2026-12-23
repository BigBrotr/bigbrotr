//! The serve role (docs/spec/api.md, docs/spec/web.md): the read surfaces over HTTP, all of them on the query core.
//!
//! The binary joins `ServeCmd` into its command tree with one flatten line (docs/spec/code.md#workspace). `http` is the
//! router, its shared rules and the listener; `web` holds the pages; `settings` are the values of `[serve]`
//! and `tokens` the file of the tokens.

pub mod http;
pub mod settings;
pub mod tokens;
pub mod web;

/// `bigbrotr serve`, the role. It takes no argument besides the global options (docs/spec/cli.md#short-commands).
#[derive(clap::Subcommand, Debug)]
pub enum ServeCmd {
    /// Serve the HTTP API and the web interface (docs/spec/api.md, docs/spec/web.md)
    Serve,
}
