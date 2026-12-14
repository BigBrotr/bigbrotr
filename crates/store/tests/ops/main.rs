//! The operations commands on the engines of compose.yaml (lane store-ops). The faults are planted with SQL written
//! here; the checks are SQL written here from the rules of docs/spec/data.md, never read from the command.
#![allow(clippy::unwrap_used, clippy::panic)]

mod reconcile;
