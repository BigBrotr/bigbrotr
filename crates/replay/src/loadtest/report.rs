//! The report of a run (docs/spec/code.md#load-report): `report.json` (`loadtest/1`) with the measured values,
//! `report.md` rendered from it with the verdict of each row, and `metrics.parquet` with the samples.

use serde_json::{Value, json};

/// One measured value: `row`, `name`, `value`, and the `step` (× live) where the row takes one per step.
#[derive(Clone, Debug, PartialEq)]
pub struct Measure {
    pub row: String,
    pub step: Option<u32>,
    pub name: String,
    pub value: Value,
}

impl Measure {
    pub fn new(row: u8, step: Option<u32>, name: &str, value: Value) -> Measure {
        Measure {
            row: row.to_string(),
            step,
            name: name.to_owned(),
            value,
        }
    }

    pub fn number(&self) -> Option<f64> {
        self.value.as_f64()
    }

    pub fn text(&self) -> Option<&str> {
        self.value.as_str().filter(|t| !t.is_empty())
    }

    pub fn to_json(&self) -> Value {
        let mut m = json!({ "row": self.row, "name": self.name, "value": self.value });
        if let (Some(step), Some(map)) = (self.step, m.as_object_mut()) {
            map.insert("step".into(), json!(step));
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
