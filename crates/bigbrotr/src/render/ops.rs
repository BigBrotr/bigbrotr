//! The text of the documents of the store commands.

use bigbrotr_store::ops::OpsReport;

use super::doctor::doctor;
use super::prune::prune;
use crate::cli::Style;

pub(crate) fn ops(report: &OpsReport, style: &Style) -> String {
    match report {
        OpsReport::Doctor(doc) => doctor(doc, style),
        OpsReport::Prune(doc) => prune(doc, style),
    }
}
