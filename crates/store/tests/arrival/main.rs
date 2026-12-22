//! The order of arrival on the engines of compose.yaml: the epoch numbers of every writer of bodies
//! (docs/spec/flow.md#epoch-number), and the writer of an import (docs/spec/data.md#import). The checks
//! are SQL written here from the rules of docs/spec, never read from the writer.
#![allow(clippy::unwrap_used, clippy::panic)]

#[path = "../chain_common/mod.rs"]
mod chain_common;
mod epoch;
mod import_writer;
