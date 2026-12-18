//! The report of a run (docs/spec/code.md#load-report): `report.json` (`loadtest/1`) with the measured values,
//! `report.md` rendered from it with the verdict of each row, and `metrics.parquet` with the samples.

use serde_json::{Value, json};

/// One measured value: `row`, `name`, `value`, and the `step` (× live) where the row takes one per step, or the row
/// it ran `during` (row 0 in rows 3 to 7).
#[derive(Clone, Debug, PartialEq)]
pub struct Measure {
    pub row: String,
    pub step: Option<u32>,
    pub during: Option<u8>,
    pub name: String,
    pub value: Value,
}

impl Measure {
    pub fn new(row: u8, step: Option<u32>, name: &str, value: Value) -> Measure {
        Measure {
            row: row.to_string(),
            step,
            during: None,
            name: name.to_owned(),
            value,
        }
    }

    /// The measure taken during load test row `row`.
    pub fn during(mut self, row: u8) -> Measure {
        self.during = Some(row);
        self
    }

    pub fn number(&self) -> Option<f64> {
        self.value.as_f64()
    }

    pub fn text(&self) -> Option<&str> {
        self.value.as_str().filter(|t| !t.is_empty())
    }

    pub fn to_json(&self) -> Value {
        let mut m = json!({ "row": self.row, "name": self.name, "value": self.value });
        if let Some(map) = m.as_object_mut() {
            if let Some(step) = self.step {
                map.insert("step".into(), json!(step));
            }
            if let Some(row) = self.during {
                map.insert("during".into(), json!(row));
            }
        }
        m
    }
}

/// A number with thousands separators: `135,000`.
pub fn thousands(n: u64) -> String {
    let digits = n.to_string();
    let mut out = String::new();
    for (i, c) in digits.chars().enumerate() {
        if i > 0 && (digits.len() - i).is_multiple_of(3) {
            out.push(',');
        }
        out.push(c);
    }
    out
}
