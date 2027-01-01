//! The text of the documents of the store commands.

use bigbrotr_store::ops::OpsReport;

use super::doctor::doctor;
use crate::cli::Style;

pub(crate) fn ops(report: &OpsReport, style: &Style) -> String {
    match report {
        OpsReport::Doctor(doc) => doctor(doc, style),
    }
}
