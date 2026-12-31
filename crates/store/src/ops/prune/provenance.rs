//! `prune --provenance --before M` (docs/spec/data.md#prune, "Provenance of a period"): step 2 drops the whole
//! `created_at` months before M of `presence_changes`; the events stay, so collect is not paused and no
//! locator changes. The months of the row are the `removed` marker of the two, and doctor counts no event of them as
//! one without a copy (docs/spec/data.md#write-chain).

use super::{BEFORE_2020, COPIES, FROM_2040, Form, Month, Plan, parts};
use crate::{Error, Store};

/// The partitions of `COPIES` before `month`, from the active parts of `system.parts`. Only the months that hold a
/// row: a month with none keeps its answers (a reading of it still proves absence).
pub(super) async fn plan(store: &Store, month: Month) -> Result<Plan, Error> {
    let gone: Vec<_> = parts(store, &[COPIES.0.as_str()])
        .await?
        .into_iter()
        .filter(|p| p.value == BEFORE_2020 || (p.value != FROM_2040 && p.value < month.value()))
        .collect();
    let mut months: Vec<u32> = gone.iter().map(|p| p.value).collect();
    months.sort_unstable();
    months.dedup();
    Ok(Plan {
        form: (!months.is_empty()).then(|| Form::Provenance(months.clone())),
        months,
        rows: gone.iter().map(|p| p.rows).sum(),
        bytes: gone.iter().map(|p| p.bytes).sum(),
        ..Plan::default()
    })
}
