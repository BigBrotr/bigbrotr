//! `backup`, `backup list`, `backup verify`, `restore` and the bulk statements of the operations on the engines of
//! compose.yaml (lane store-ops). The checks read the documents of the commands and the files of the target.
#![allow(clippy::unwrap_used, clippy::panic)]

mod backup;
mod bulk;
mod list;
#[path = "../ops_common/mod.rs"]
mod ops_common;
mod restore;
mod verify;

use ops_common::*;
