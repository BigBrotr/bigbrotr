//! The operations commands on the engines of compose.yaml (lane store-ops): compaction, `doctor`, `prune`,
//! `maintain rebuild`, `reconcile`, the repair after an unclean stop and `scrub`; the test binary `backup` holds the
//! backup and what works on it. The faults are planted with SQL
//! written here. The checks read the documents of the commands, and for `reconcile`, the repair and the rebuilds also
//! SQL written here from the rules of docs/spec/data.md.
#![allow(clippy::unwrap_used, clippy::panic)]

mod compact;
mod doctor;
mod governor;
#[path = "../ops_common/mod.rs"]
mod ops_common;
mod prune;
mod rebuild;
mod reconcile;
mod repair;
mod scrub;
mod unmigrated;

use ops_common::*;
