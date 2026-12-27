//! The URL rules for a step whose events name relays (docs/spec/statistics.md#relay-urls). The rules are code
//! (`core::url`), so the URLs pass through the process: each different one once, a page at a time, and nothing else of
//! the rows that name them. The engine joins the forms to these rows.

use bigbrotr_core::url::canonical;
use serde::Serialize;

use super::step::insert;
use crate::Error;
use crate::stats::run::place::{self, Target};
use crate::stats::run::{self, Job, Session};
use crate::stats::sql;

/// `relay_urls_part`: each URL as an event names it, with `canonical` empty, and beside it a row with its canonical form
/// when the rules take it. The key gives the pages, and a join the URLs in order.
const TABLE: &str = "relay_urls";
const FORM: &str = "(url String, canonical String) ENGINE = MergeTree ORDER BY url";
/// The target of the statement of a step that finds its URLs.
pub(super) const URLS: Target = Target::Part(TABLE);

#[derive(Serialize)]
struct Form {
    url: String,
    canonical: String,
}

/// Makes the table new, with no URL.
pub(super) async fn renew(job: Job<'_>, session: &Session) -> Result<(), Error> {
    // Else a run that lost its lock empties the table that the run with the lock joins now.
    session.prove().await?;
    place::part(job.store, TABLE, FORM).await
}

/// Writes the canonical form of each URL that the statements of the step found.
pub(super) async fn forms(job: Job<'_>, session: &Session) -> Result<(), Error> {
    const PAGE: &str = "relay_urls_page";
    let mut after = String::new();
    loop {
        let params = [("after", hex::encode(&after).into())];
        let page: Vec<String> = run::rows(job, sql::load(PAGE)?, &params, PAGE).await?;
        let Some(last) = page.last() else {
            return Ok(());
        };
        after.clone_from(last);
        let forms: Vec<Form> = (page.into_iter())
            .filter_map(|url| {
                let canonical = canonical(&url).ok()?.as_str().to_owned();
                Some(Form { url, canonical })
            })
            .collect();
        insert(job, session, "relay_urls_rows", &forms).await?;
    }
}

/// Drops the table after the last statement of the step.
pub(super) async fn drop_urls(job: Job<'_>) -> Result<(), Error> {
    place::drop_part(job.store, TABLE).await
}
