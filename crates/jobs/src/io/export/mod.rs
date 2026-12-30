//! `bigbrotr export` (docs/spec/cli.md#export, docs/spec/data.md#export): the rows of a filter up to a cut, as a
//! folder that is complete when its manifest is there.

mod cut;
mod graph;
mod readme;
mod removed;
mod requests;
mod rows;
mod stats;

use std::collections::{BTreeMap, BTreeSet};
use std::fmt;
use std::fs;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use bigbrotr_core::doc::{Source as Named, thousands};
use bigbrotr_core::nip19::{self, Input};
use bigbrotr_core::shell_word;
use bigbrotr_core::sign::Signer;
use bigbrotr_core::time::Partition;
use bigbrotr_core::url::{self, HIDDEN_PATH, hide_path};
use bigbrotr_store::governor::{self, Bulk};
use bigbrotr_store::ops::stop::Stop as MayStop;
use schemars::JsonSchema;
use serde::Serialize;
use serde_json::Value;
use sha2::{Digest, Sha256};

use self::graph::Graph;
pub use self::graph::NoFollows;
use self::requests::Session;
use self::rows::{REQUESTS, Rows, SOURCES, Select, Source};
use super::folder::{
    self, Brought, Coverage, Cut, Evidence, FORMAT, Filter, Folder, Form, GRAPH, LeftOut, MANIFEST,
    Manifest, Period, Removed, Seen, Sessions, Software, TableFiles, extension, month_of,
};
use super::text::{TEXT, counted, labelled, size, stop};
use super::time;
use super::{Error, Stop};
use crate::stats::run::{self, Job};

#[derive(clap::Args, Clone, Debug)]
pub struct ExportCmd {
    /// The folder to write: a new one, or an empty one
    #[arg(long, value_name = "DIR")]
    pub out: PathBuf,
    /// Only these event kinds
    #[arg(long, value_name = "KINDS", value_delimiter = ',')]
    pub kinds: Vec<u16>,
    /// Only events from this created_at: Unix seconds, 2026-11-28, 2026-11, 2026-11-28T14:03:11Z, 30d back, or now
    #[arg(long, value_name = "TIME")]
    pub since: Option<String>,
    /// Only events up to this created_at, its end included
    #[arg(long, value_name = "TIME")]
    pub until: Option<String>,
    /// Only events of this month of created_at (UTC), such as 2027-05
    #[arg(long, value_name = "YYYY-MM", conflicts_with_all = ["since", "until"])]
    pub month: Option<String>,
    /// Only the events and the sightings of one relay
    #[arg(long, value_name = "URL")]
    pub relay: Option<String>,
    /// parquet holds every row; jsonl only the events that verify, and the sightings
    #[arg(long, value_enum, default_value_t)]
    pub format: Form,
    /// Only the rows that entered after the cut of this manifest
    #[arg(long, value_name = "MANIFEST")]
    pub after: Option<PathBuf>,
    /// With a filter, also the follow graph and the ranking of the whole installation
    #[arg(long)]
    pub graph: bool,
    /// Write a folder that may leave this machine: the secret path of a relay URL becomes /…
    #[arg(long)]
    pub public: bool,
    /// Print the plan, write nothing
    #[arg(long)]
    pub dry_run: bool,
}

/// What the caller of `ExportCmd::run` knows and the command does not.
#[derive(Clone, Copy)]
pub struct Run<'s> {
    pub job: Job<'s>,
    /// The version and the commit of the binary, as `bigbrotr --version` prints them.
    pub version: &'s str,
    pub commit: &'s str,
    /// The home page of the software, for `README.md`.
    pub site: &'s str,
    /// `[identity] name`.
    pub name: Option<&'s str>,
    /// The identity key: it signs the manifest, and its public part names the installation there. `None`: no key file.
    pub signer: Option<&'s Signer>,
    /// `[identity] licence`.
    pub licence: Option<&'s str>,
    /// The networks that collect reads.
    pub networks: &'s [String],
    /// `[rank] seeds` holds a key.
    pub ranks: bool,
    pub now_ms: i64,
}

/// What the command says while it runs, each as the lines of a terminal.
#[derive(Debug)]
pub enum Said<'a> {
    /// The governor gives no go-ahead now: the command starts when it does.
    Waits,
    Plan(&'a Plan),
    /// Every file of a table is written.
    Table {
        name: &'static str,
        rows: u64,
        files: u64,
    },
    /// The events that a JSONL folder leaves out, by level.
    LeftOut(&'a [(String, u64)]),
    /// The folder is complete.
    Done {
        out: &'a Path,
        form: Form,
        manifest: &'a Manifest,
    },
}

/// What `export` gives: the folder that it wrote, or the plan of `--dry-run`.
#[derive(Debug)]
pub enum Done {
    Folder(Box<FolderDoc>),
    Plan(Box<PlanDoc>),
}

/// The document of an export that ended, `bigbrotr.export/1`: the manifest of the folder, and `stop`.
#[derive(Clone, Debug, PartialEq, Serialize)]
pub struct FolderDoc {
    #[serde(flatten)]
    pub manifest: Manifest,
    pub stop: MayStop,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, JsonSchema)]
pub enum PlanFormat {
    #[serde(rename = "bigbrotr.export.plan/1")]
    V1,
}

/// `bigbrotr.export.plan/1`: what `export --dry-run` would write.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, JsonSchema)]
pub struct PlanDoc {
    pub format: PlanFormat,
    pub ok: bool,
    /// Whether a person may stop the export, and what a stop leaves.
    pub stop: MayStop,
    /// As the manifest will hold it: the kinds, both ends of `created_at` in seconds, and the relay.
    pub filter: Filter,
    /// The form of the files: `parquet` or `jsonl`.
    pub files: &'static str,
    /// `public`, or `private` for the complete copy.
    pub access_mode: &'static str,
    /// The relay URLs with a secret path that the files name: `--public` replaces the paths.
    pub secret_paths: u64,
    /// The last insert day of the files, `YYYY-MM-DD`.
    pub as_of: String,
    /// The `as_of` of the manifest of `--after`.
    pub after: Option<String>,
    /// The rows of the filter that entered after `as_of`, which are in no folder yet.
    pub entered_after: u64,
    /// The most rows of each table that the files will hold.
    pub at_most: Vec<AtMost>,
    /// The size of the files, an estimate from the indexes.
    pub bytes: u64,
    /// The size of the follow graph and the ranking of the whole installation, an estimate, when a folder with this
    /// filter has them only with `--graph`; null when it has them, or when there are none.
    pub without_graph_bytes: Option<u64>,
    /// What this installation removed on purpose from the rows of the filter.
    pub removed: Vec<Removed>,
}

/// The most rows of a table that the files will hold.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, JsonSchema)]
pub struct AtMost {
    pub table: &'static str,
    pub rows: u64,
}

/// What an export will hold, from the indexes and the cut: nothing is written yet.
#[derive(Clone, Debug)]
pub struct Plan {
    pub stop: MayStop,
    pub filter: Filter,
    pub form: Form,
    pub public: bool,
    /// The relay URLs with a secret path that the files name.
    pub secret_paths: u64,
    pub as_of: String,
    /// The insert day after the cut.
    pub next: String,
    pub after: Option<String>,
    /// The filter of the manifest of `--after`, when it is not the one of this export.
    pub other_filter: Option<Filter>,
    /// The `access_mode` of the manifest of `--after`, when it is not the one of this export.
    pub other_access: Option<String>,
    /// The rows that the filter selects and that entered after the cut.
    pub entered_after: u64,
    /// Per table the most rows that a read meets, and the bytes of the record that hold as many.
    pub at_most: Vec<(&'static str, u64, u64)>,
    /// The filter can leave out a request that names one of its events, so the folder has the table of these requests.
    pub requests: bool,
    pub removed: Vec<Removed>,
    /// Why the folder has no follows where the installation has follow lists.
    pub no_follows: Option<NoFollows>,
    /// The bytes of the graph that only `--graph` adds.
    pub without_graph: Option<u64>,
}

/// The manifest of `--after`, and the SHA-256 of its file.
struct Base {
    day: u16,
    filter: Filter,
    access: String,
    as_of: String,
    sha256: String,
}

impl ExportCmd {
    /// Writes the folder, or with `--dry-run` nothing.
    pub async fn run(self, run: Run<'_>, said: &mut dyn FnMut(Said<'_>)) -> Result<Done, Error> {
        let job = run.job;
        free(&self.out)?;
        let base = self.after.as_deref().map(base).transpose()?;
        if governor::go_ahead(job.store, job.disk_free_min).await != Bulk::MayStart {
            said(Said::Waits);
        }
        let (filter, mut select) = self.select(run).await?;
        select.as_of = cut::last_day(job, base.as_ref().map(|b| b.day)).await?;
        select.first_ins = base.as_ref().map_or(0, |b| b.day.saturating_add(1));
        let canon = cut::map(job).await?;
        // Before the first read of a table of the folder: an action that is `done` here has changed all that it changes.
        let (last_prune, not_ended) = cut::prunes(job, u64::MAX).await?;
        if let Some(prune) = not_ended {
            return Err(Error::Failed {
                reason: format!(
                    "{prune} has not ended, so a folder could hold a part of what it removes"
                ),
                fix: format!(
                    "wait until it has ended. One that stopped goes on with: docker compose restart maintain. One that \
                     waits for room or for id_index goes on only when that is there: the same prune, run again, says \
                     what it waits for and what to do. Then run: {}",
                    self.again(&filter)
                ),
            });
        }
        let epochs = stats::epochs(job).await?;
        let in_folder = self.graph || filter == Filter::default();
        let graph = Graph::at(job, select.as_of, self.public, run.ranks, in_folder).await?;
        let months = months(job).await?;
        let access = access_mode(self.public);
        let other_access = base
            .as_ref()
            .map(|b| b.access.clone())
            .filter(|of_base| of_base != access);
        // One relay has two names over a public folder and a complete one.
        let of = |filter: &Filter| match &other_access {
            Some(_) => on_screen(filter),
            None => filter.clone(),
        };
        let plan = Plan {
            stop: may_stop(),
            form: self.format,
            public: self.public,
            secret_paths: secret_paths(job, &select).await?,
            as_of: time::date(select.as_of.into()),
            next: time::date(u64::from(select.as_of) + 1),
            after: base.as_ref().map(|b| b.as_of.clone()),
            other_filter: base
                .as_ref()
                .map(|b| b.filter.clone())
                .filter(|f| of(f) != of(&filter)),
            other_access,
            entered_after: entered_after(job, &select, self.format).await?,
            at_most: at_most(job, &select, &graph, self.format, &months).await?,
            requests: requests::can_lack(&select),
            removed: removed::removed(job.store, &select).await?,
            no_follows: graph.no_follows(),
            without_graph: without_graph(job, &graph, self.format, &months).await?,
            filter,
        };
        said(Said::Plan(&plan));
        if self.dry_run {
            return Ok(Done::Plan(Box::new(plan.document())));
        }
        let folder = Folder::create(&self.out)
            .map_err(|e| Error::Refused {
                reason: format!("cannot make the folder {}: {e}", self.out.display()),
                fix: "give --out a folder that this user can write".to_owned(),
            })?
            .ok_or_else(|| not_empty(&self.out))?;
        let mut work = Work {
            job,
            last_prune,
            folder,
            asked: plan.requests.then(|| Arc::new(Session::new())),
            select,
            form: self.format,
            tables: BTreeMap::new(),
            imports: BTreeSet::new(),
        };
        let asked = work.asked.clone();
        let done = async {
            // First, because a rebuild of a table that begins before its last file stops the export.
            let (rows, files) = work.stats(&epochs).await?;
            said(Said::Table {
                name: STATS,
                rows,
                files,
            });
            // Next, for the same reason: the statistics job of the next day changes the follow lists.
            for (source, select) in graph.sources() {
                let whole = vec![(source.table.name.to_owned(), select.clone())];
                let (rows, files) = work.table(source, whole).await?;
                said(Said::Table {
                    name: source.table.name,
                    rows,
                    files,
                });
            }
            graph.is_unchanged(job).await?;
            // Before the files, because the last look at the prunes is after the last table: a prune that begins after it
            // takes nothing from the folder.
            let [.., events, asking, sightings] = &SOURCES;
            let mut left_out = BTreeMap::new();
            if self.format == Form::Jsonl {
                let selects = work.selects(events, &months);
                work.left_out(events, &selects, &mut left_out).await?;
            }
            let coverage = coverage(job, &work.select).await?;
            if let Some(asked) = &work.asked {
                asked.begin(job).await?;
            }
            let (mut evidence, mut removed) = (None, Vec::new());
            for source in &SOURCES {
                let selects = work.selects(source, &months);
                if source.table.name == asking.table.name
                    && let Some(asked) = &work.asked
                {
                    asked.end(job).await?;
                    if self.format == Form::Jsonl {
                        work.left_out(source, &selects, &mut left_out).await?;
                    }
                }
                let (rows, files) = work.table(source, selects).await?;
                if source.table.name == sightings.table.name {
                    // What the manifest says of these files, before the last look too. A mark of an event can go down
                    // while they are written, so `removed` is not the one of the plan.
                    evidence = work.evidence(&months).await?;
                    removed = removed::removed(job.store, &work.select).await?;
                }
                work.no_prune().await?;
                said(Said::Table {
                    name: source.table.name,
                    rows,
                    files,
                });
            }
            if self.format == Form::Jsonl {
                said(Said::LeftOut(&left_out.into_iter().collect::<Vec<_>>()));
            }
            if cut::map(job).await? != canon {
                return Err(Stop::Text(
                    "the relay map changed while export ran".to_owned(),
                ));
            }
            let collect = periods(job, work.select.as_of).await?;
            let schema: Vec<u32> = run::rows(
                job,
                "SELECT max(version) FROM schema_migrations",
                &[],
                "export.schema",
            )
            .await?;
            let clickhouse: Vec<String> =
                run::rows(job, "SELECT version()", &[], "export.clickhouse").await?;
            let source = folder::Source {
                named: Named {
                    name: run.name.map(str::to_owned),
                    npub: run
                        .signer
                        .map(|signer| nip19::encode(&Input::Author(signer.public_key()))),
                },
                vantage: vantage(job, work.select.as_of).await?,
                networks: run.networks.to_vec(),
            };
            let Work {
                folder,
                tables,
                imports,
                ..
            } = work;
            let mut manifest = Manifest {
                format: FORMAT.to_owned(),
                created_ms: run.now_ms,
                software: Software {
                    version: run.version.to_owned(),
                    commit: run.commit.to_owned(),
                    clickhouse: clickhouse.into_iter().next().unwrap_or_default(),
                },
                source: Some(source),
                coverage: Some(coverage),
                schema: schema.first().copied().unwrap_or(0),
                access_mode: access.to_owned(),
                licence: run.licence.map(str::to_owned),
                cite: None,
                cut: Cut {
                    as_of: plan.as_of.clone(),
                    canon,
                    imports: imports.into_iter().collect(),
                    after: plan.after.clone(),
                    base_sha256: base.map(|b| b.sha256),
                },
                filter: plan.filter.clone(),
                collect,
                left_out: LeftOut {
                    secret_paths: if plan.public { plan.secret_paths } else { 0 },
                },
                removed,
                evidence,
                tables,
                files: Vec::new(),
            };
            manifest.cite = Some(readme::cite(&manifest));
            let readme = |of: &Manifest| readme::readme(of, self.format, run.site);
            Ok(folder.finish(self.format, manifest, readme, run.signer)?)
        };
        let done = async {
            let Some(asked) = &asked else {
                return done.await;
            };
            tokio::select! {
                done = done => done,
                never = asked.keep(job) => match never {},
            }
        };
        let manifest = done.await.map_err(|stop: Stop| Error::Failed {
            reason: format!("export stopped: {stop}"),
            fix: format!(
                "{} has no {MANIFEST}, so it is not complete: delete it, and run again: {}",
                self.out.display(),
                self.again(&plan.filter)
            ),
        })?;
        said(Said::Done {
            out: &self.out,
            form: self.format,
            manifest: &manifest,
        });
        Ok(Done::Folder(Box::new(FolderDoc {
            manifest,
            stop: plan.stop,
        })))
    }

    /// The command of this run, with the times of its filter as they were read.
    fn again(&self, filter: &Filter) -> String {
        let path =
            |flag: &str, path: &Path| format!(" {flag} {}", shell_word(&path.to_string_lossy()));
        format!(
            "bigbrotr export{}{}{}{}{}",
            self.after
                .as_deref()
                .map_or_else(String::new, |after| path("--after", after)),
            path("--out", &self.out),
            flags(&on_screen(filter), self.format),
            match (self.graph, self.public) {
                (false, false) => "",
                (true, false) => " --graph",
                (false, true) => " --public",
                (true, true) => " --graph --public",
            },
            if self.dry_run { " --dry-run" } else { "" }
        )
    }

    /// The filter as the manifest names it, and as the reads take it, with no insert day yet.
    async fn select(&self, run: Run<'_>) -> Result<(Filter, Select), Error> {
        let now = u64::try_from(run.now_ms.div_euclid(1000)).unwrap_or(0);
        let time = |flag: &str, text: &Option<String>| -> Result<Option<(u64, u64)>, Error> {
            let Some(text) = text else { return Ok(None) };
            time::seconds(text, now)
                .map(Some)
                .ok_or_else(|| Error::Refused {
                    reason: format!("{flag}: {text:?} is not a time"),
                    fix: time::FORMS.to_owned(),
                })
        };
        let (since, until) = match &self.month {
            Some(month) => {
                let (first, last) = time::month_ends(month).ok_or_else(|| Error::Refused {
                    reason: format!("--month: {month:?} is not a month"),
                    fix: "write a month of created_at, such as 2027-05".to_owned(),
                })?;
                (Some(first), Some(last))
            }
            None => (
                time("--since", &self.since)?.map(|t| t.0),
                time("--until", &self.until)?.map(|t| t.1),
            ),
        };
        let (from, to) = (since.unwrap_or(0), until.unwrap_or(u64::MAX));
        if from > to {
            return Err(Error::Refused {
                reason: format!(
                    "--since is after --until ({from} > {to}), so no event is in the window"
                ),
                fix: "give --since the earlier time".to_owned(),
            });
        }
        let relay = match &self.relay {
            Some(url) => Some(relay(run.job, url, self.public).await?),
            None => None,
        };
        let kinds: Vec<u16> = self
            .kinds
            .iter()
            .copied()
            .collect::<BTreeSet<_>>()
            .into_iter()
            .collect();
        let filter = Filter {
            kinds: (!kinds.is_empty()).then(|| kinds.clone()),
            since,
            until,
            relay: relay.as_ref().map(|(_, url)| url.clone()),
        };
        let select = Select {
            kinds,
            from,
            to,
            relay: relay.map_or(0, |(id, _)| id),
            first_ins: 0,
            as_of: 0,
            public: self.public,
            own: Vec::new(),
            session: None,
        };
        Ok((filter, select))
    }
}

/// What a person may do with an export that runs.
fn may_stop() -> MayStop {
    MayStop::safe(
        "the manifest is written last, so a folder with no manifest is not complete; run the command again",
    )
}

impl Plan {
    fn document(&self) -> PlanDoc {
        PlanDoc {
            format: PlanFormat::V1,
            ok: true,
            stop: self.stop.clone(),
            filter: self.filter.clone(),
            files: self.form.as_str(),
            access_mode: access_mode(self.public),
            secret_paths: self.secret_paths,
            as_of: self.as_of.clone(),
            after: self.after.clone(),
            entered_after: self.entered_after,
            at_most: self
                .at_most
                .iter()
                .map(|(table, rows, _)| AtMost { table, rows: *rows })
                .collect(),
            bytes: self.bytes(),
            without_graph_bytes: self.without_graph,
            removed: self.removed.clone(),
        }
    }

    /// The bytes of the record that hold as many rows.
    fn bytes(&self) -> u64 {
        self.at_most.iter().map(|(.., bytes)| bytes).sum()
    }
}

/// The parts of the record tables by month: table, partition, rows, bytes on the disk.
type Months = Vec<(String, String, u64, u64)>;

async fn months(job: Job<'_>) -> Result<Months, Error> {
    Ok(run::rows(
        job,
        "SELECT table, partition_id, rows, bytes_on_disk FROM system.parts \
         WHERE active AND database = currentDatabase()",
        &[],
        "export.months",
    )
    .await?)
}

/// The partitions of a table of months that hold a second of the window of `select`, each with its part of `select`.
fn in_months<'m>(source: &Source, select: &Select, months: &'m Months) -> Vec<(&'m str, Select)> {
    let ids: BTreeSet<&str> = months
        .iter()
        .filter(|(table, ..)| table == source.table.name)
        .map(|(_, id, ..)| id.as_str())
        .collect();
    ids.into_iter()
        .filter_map(|id| {
            let (_, first, last) = month(id)?;
            let (from, to) = (select.from.max(first), select.to.min(last));
            let part = Select {
                from,
                to,
                ..select.clone()
            };
            (from <= to).then_some((id, part))
        })
        .collect()
}

/// An export after its plan.
struct Work<'s> {
    job: Job<'s>,
    /// The newest id of `prune_log` before the first read.
    last_prune: u64,
    folder: Folder,
    select: Select,
    /// Holds the requests that name an event of the files so far, when the filter can leave one out.
    asked: Option<Arc<Session>>,
    form: Form,
    tables: BTreeMap<String, TableFiles>,
    imports: BTreeSet<u16>,
}

impl Work<'_> {
    /// Writes the statistics files, and gives their rows and files. `epochs`: the rebuilds of their tables at the plan.
    async fn stats(&mut self, epochs: &[(String, u32)]) -> Result<(u64, u64), Stop> {
        let as_of = self.select.as_of;
        let select = stats::select(
            as_of,
            self.select.public,
            &stats::shares(self.job, as_of).await?,
        );
        let mut total = (0, 0);
        for source in &stats::SOURCES {
            let whole = vec![(source.table.name.to_owned(), select.clone())];
            let (rows, files) = self.table(source, whole).await?;
            self.no_prune().await?;
            total = (total.0 + rows, total.1 + files);
        }
        let now = stats::epochs(self.job).await?;
        match now.iter().find(|table| !epochs.contains(table)) {
            None => Ok(total),
            Some((table, _)) => Err(Stop::Text(format!(
                "the statistics table {table} was built again while export ran, so its files could hold a part of two \
                 versions"
            ))),
        }
    }

    /// Writes the files of a table, the rows of each of `selects` into its folder, and gives its rows and files. A table
    /// with no row has one file with no row, so its columns are in the folder and each view reads. The caller looks at the
    /// prunes after it, also when a month that went gave no file.
    async fn table(
        &mut self,
        source: &Source,
        selects: Vec<(String, Select)>,
    ) -> Result<(u64, u64), Stop> {
        let name = source.table.name;
        let columns = source.table.columns(self.form).1;
        let first = selects.first().map_or(&self.select, |(_, select)| select);
        let first = first.clone();
        let mut total = TableFiles {
            columns: Some(columns.iter().map(Into::into).collect()),
            ..TableFiles::default()
        };
        for (folder, select) in selects {
            let mut n = 0;
            for span in source.spans(self.job, &select).await? {
                for file in source.files(self.job, &span, self.form).await? {
                    total.rows += self.file(source, &folder, n, &span, Some(&file)).await?;
                    if name == "events"
                        && let Some(asked) = &self.asked
                    {
                        asked.add(self.job, source, &span, self.form, &file).await?;
                    }
                    self.imports
                        .extend(file.srcs.iter().filter(|src| **src != 0));
                    n += 1;
                }
            }
            total.files += n;
        }
        if total.files == 0 {
            self.file(source, name, 0, &first, None).await?;
            total.files = 1;
        }
        let counts = (total.rows, total.files);
        self.tables.insert(name.to_owned(), total);
        Ok(counts)
    }

    /// The folders of a table, each with the rows it takes: one, or one for each month that holds a row of the window.
    fn selects(&self, source: &Source, months: &Months) -> Vec<(String, Select)> {
        let name = source.table.name;
        if !source.table.monthly {
            let mut select = self.select.clone();
            if name == REQUESTS {
                select.session = self.asked.clone();
            }
            return vec![(name.to_owned(), select)];
        }
        in_months(source, &self.select, months)
            .into_iter()
            .filter_map(|(id, select)| Some((format!("{name}/month={}", month(id)?.0), select)))
            .collect()
    }

    /// Writes one file: the rows of `file`, or with `None` the columns alone. Gives its rows.
    async fn file(
        &mut self,
        source: &Source,
        folder: &str,
        n: u64,
        select: &Select,
        file: Option<&Rows>,
    ) -> Result<u64, Stop> {
        let (form, _) = source.table.columns(self.form);
        let (sql, params) = source.file(select, self.form, file);
        let mut part = self
            .folder
            .file(format!("{folder}/part-{n:04}.{}", extension(form)))?;
        let kind = format!("export.{}", source.label());
        let written = match form {
            Form::Parquet => {
                write(self.job, select, &sql, &params, &kind, "Parquet", &mut part).await?
            }
            Form::Jsonl => {
                let mut packed = zstd::Encoder::new(&mut part, zstd::DEFAULT_COMPRESSION_LEVEL)?;
                let written = write(
                    self.job,
                    select,
                    &sql,
                    &params,
                    &kind,
                    "JSONEachRow",
                    &mut packed,
                )
                .await?;
                packed.finish()?;
                written
            }
        };
        self.no_prune().await?;
        let rows = file.map_or(0, |f| f.rows);
        // The level of an event can change at any time, by `prune --marked` or a refetch: a file of the full ones holds
        // those of the time of its write.
        if written != rows && !source.is_full_only(self.form) {
            // A prune of `samples` months alone writes no row of `prune_log`.
            return Err(Stop::Text(format!(
                "{folder} had {rows} rows when its files were planned and {written} when they were written: the \
                 record lost rows meanwhile (prune)"
            )));
        }
        let created_at = file
            .filter(|_| source.table.monthly && written > 0)
            .map(|f| [f.created_from, f.created_to]);
        self.folder.end(part, Some(written), created_at)?;
        Ok(written)
    }

    /// Stops the export once an action of `prune_log` began after its plan, whatever the action takes: `sightings` are
    /// read long after the `events` of the same month, a mark follows a request of any month, and `samples` go by the
    /// month of `asked_at`.
    async fn no_prune(&self) -> Result<(), Stop> {
        match cut::prunes(self.job, self.last_prune).await?.1 {
            None => Ok(()),
            Some(prune) => Err(Stop::Text(format!(
                "{prune} began while export ran, so the folder could hold a part of what it removes"
            ))),
        }
    }

    /// The sightings of the folder by who saw them; `None` when no import brought one.
    async fn evidence(&self, months: &Months) -> Result<Option<Evidence>, Stop> {
        if self.imports.is_empty() {
            return Ok(None);
        }
        let [.., sightings] = &SOURCES;
        let (mut own, mut imported) = (Seen::default(), Seen::default());
        // An event is in one month.
        for (_, select) in self.selects(sightings, months) {
            for (here, events, of_own, of_imports) in sightings.seen(self.job, &select).await? {
                let of = if here { &mut own } else { &mut imported };
                of.events += events;
                own.sightings += of_own;
                imported.sightings += of_imports;
            }
        }
        let numbers: Vec<u16> = self.imports.iter().copied().collect();
        let sources: Vec<(u16, String)> = run::rows(
            self.job,
            "SELECT id, source FROM imports FINAL WHERE id IN {numbers:Array(UInt16)} ORDER BY id",
            &[("numbers", numbers.into())],
            "export.imports",
        )
        .await?;
        Ok(Some(Evidence {
            own,
            imported,
            sources: sources
                .into_iter()
                .map(|(import_id, source)| Brought { import_id, source })
                .collect(),
        }))
    }

    /// Adds the rows of `selects` that are no signed event, by level.
    async fn left_out(
        &self,
        source: &Source,
        selects: &[(String, Select)],
        levels: &mut BTreeMap<String, u64>,
    ) -> Result<(), Stop> {
        for (_, select) in selects {
            for (level, rows) in source.levels(self.job, select).await? {
                *levels.entry(level).or_default() += rows;
            }
        }
        Ok(())
    }
}

/// Runs the statement of a file and writes its bytes to `out` as they come; gives its rows. The engine answers when
/// the statement has ended (`wait_end_of_query`), so the count is there and a statement that fails writes nothing.
async fn write(
    job: Job<'_>,
    select: &Select,
    sql: &str,
    params: run::Params<'_>,
    kind: &str,
    format: &str,
    out: &mut impl Write,
) -> Result<u64, Stop> {
    let failed = |source| {
        crate::Error::Store(bigbrotr_store::Error::ClickHouse {
            at: format!("run the job statement {kind}"),
            source,
        })
    };
    let query = run::open(job.store, sql, params, kind)?.with_setting("wait_end_of_query", "1");
    let _turn = run::may_start(job).await?;
    let (query, _alone) = match &select.session {
        Some(session) => (session.of(query), Some(session.alone().await)),
        None => (query, None),
    };
    let mut answer = query.fetch_bytes(format).await.map_err(failed)?;
    while let Some(bytes) = answer.next().await.map_err(failed)? {
        out.write_all(&bytes)?;
    }
    Ok(answer.summary().and_then(|s| s.result_rows()).unwrap_or(0))
}

/// `month=` of a partition of `created_at`, with its first and its last second.
fn month(partition: &str) -> Option<(String, u64, u64)> {
    let partition = Partition::new(partition.parse().ok()?)?;
    let (first, last) = partition.seconds().into_inner();
    Some((month_of(partition), first, last))
}

/// Refuses a target that holds a file: old part files would be read with the new ones.
fn free(out: &Path) -> Result<(), Error> {
    match Folder::is_free(out) {
        Ok(true) => Ok(()),
        Ok(false) => Err(not_empty(out)),
        Err(e) => Err(Error::Refused {
            reason: format!("cannot read {}: {e}", out.display()),
            fix: "give --out a folder that this user can read and write".to_owned(),
        }),
    }
}

/// The text never tells to delete the folder: another export can be writing it.
fn not_empty(out: &Path) -> Error {
    Error::Refused {
        reason: format!("the folder {} is not empty", out.display()),
        fix: format!(
            "give --out a new folder; one with no {MANIFEST} is an export that still runs, or one that stopped"
        ),
    }
}

/// Reads the manifest of `--after`.
fn base(path: &Path) -> Result<Base, Error> {
    let refused = |why: String| Error::Refused {
        reason: format!("--after {}: {why}", path.display()),
        fix: "give the MANIFEST.json of a complete export folder".to_owned(),
    };
    let bytes = fs::read(path).map_err(|e| refused(e.to_string()))?;
    let manifest: Manifest =
        serde_json::from_slice(&bytes).map_err(|e| refused(format!("not a manifest: {e}")))?;
    if manifest.format != FORMAT {
        return Err(refused(format!(
            "its format is {:?}, not {FORMAT}",
            manifest.format
        )));
    }
    let day = time::day(&manifest.cut.as_of)
        .and_then(|day| u16::try_from(day).ok())
        .ok_or_else(|| refused(format!("its cut {:?} is not a day", manifest.cut.as_of)))?;
    Ok(Base {
        day,
        filter: manifest.filter,
        access: manifest.access_mode,
        as_of: manifest.cut.as_of,
        sha256: hex::encode(Sha256::digest(&bytes)),
    })
}

/// The canonical relay of a URL, by its id and its URL as the manifest names it.
async fn relay(job: Job<'_>, text: &str, public: bool) -> Result<(u32, String), Error> {
    if text.ends_with(HIDDEN_PATH) {
        return Err(Error::Refused {
            reason: format!("--relay: {HIDDEN_PATH} stands for a secret path"),
            fix: "write the relay URL with its path".to_owned(),
        });
    }
    let url = url::canonical(text).map_err(|e| Error::Refused {
        reason: format!("--relay: {e}"),
        fix: "write a relay URL, such as wss://relay.example".to_owned(),
    })?;
    let found: Vec<(u32, String, bool)> = run::rows(
        job,
        include_str!("sql/relay.sql"),
        &[("url", url.as_str().into())],
        "export.relay",
    )
    .await?;
    let found = found.into_iter().next();
    let found = found.map(|(id, url, secret)| match public && secret {
        true => (id, hide_path(&url)),
        false => (id, url),
    });
    found.ok_or_else(|| Error::NotFound {
        reason: "--relay: the registry does not hold this URL".to_owned(),
        fix: "bigbrotr relay list shows the relays of the registry".to_owned(),
    })
}

/// The relay URLs with a secret path that the files of `select` name, the statistics files among them.
async fn secret_paths(job: Job<'_>, select: &Select) -> Result<u64, Error> {
    let params = [
        ("as_of", select.as_of.into()),
        ("relay", select.relay.into()),
    ];
    let sql = include_str!("sql/secret_paths.sql");
    let found: Vec<u64> = run::rows(job, sql, &params, "export.secret_paths").await?;
    Ok(found.into_iter().sum())
}

/// The word of the manifest for a folder that may leave the machine, or for the complete copy.
const fn access_mode(public: bool) -> &'static str {
    if public { "public" } else { "private" }
}

/// A filter as a terminal or an error shows it: a secret path is no part of it.
fn on_screen(filter: &Filter) -> Filter {
    let relay = filter
        .relay
        .as_ref()
        .map(|text| match url::canonical(text) {
            Ok(url) if url.secret_path() => hide_path(text),
            _ => text.clone(),
        });
    Filter {
        relay,
        ..filter.clone()
    }
}

/// The configurations of `[collect]` that were in force up to the end of the day `as_of`.
async fn periods(job: Job<'_>, as_of: u16) -> Result<Vec<Period>, Stop> {
    let starts: Vec<(i64, String, String, String)> = run::rows(
        job,
        include_str!("sql/config.sql"),
        &[("as_of", as_of.into())],
        "export.config",
    )
    .await?;
    let mut periods: Vec<Period> = Vec::new();
    for (from_ms, config_hash, provenance, levels) in starts {
        let levels: Value = serde_json::from_str(&levels)
            .map_err(|e| Stop::Text(format!("the levels of a config_log row are not JSON: {e}")))?;
        if let Some(last) = periods.last_mut() {
            if last.config_hash == config_hash
                && last.provenance == provenance
                && last.levels == levels
            {
                continue;
            }
            last.to_ms = Some(from_ms);
        }
        periods.push(Period {
            from_ms,
            to_ms: None,
            config_hash,
            provenance,
            levels,
        });
    }
    Ok(periods)
}

/// What the sessions of the folder say: how they ended, and the months that the ok ones cover.
async fn coverage(job: Job<'_>, select: &Select) -> Result<Coverage, Stop> {
    let [_, sessions, ..] = &SOURCES;
    let (ok, other, first, last) = sessions.covered(job, select).await?;
    Ok(Coverage {
        sessions: Sessions { ok, other },
        months: first
            .zip(last)
            .map(|(first, last)| [time::month_at(first), time::month_at(last)]),
    })
}

/// The geohash of the place that the census measured from, at the cut.
async fn vantage(job: Job<'_>, as_of: u16) -> Result<Option<String>, Stop> {
    let cells: Vec<String> = run::rows(
        job,
        include_str!("sql/vantage.sql"),
        &[("as_of", as_of.into())],
        "export.vantage",
    )
    .await?;
    Ok(cells.into_iter().next().filter(|cell| !cell.is_empty()))
}

/// The statistics files as one line of the plan and of the end.
const STATS: &str = "stats";

/// The rows of the filter that entered after the cut.
async fn entered_after(job: Job<'_>, select: &Select, form: Form) -> Result<u64, Error> {
    let select = Select {
        first_ins: select.as_of.saturating_add(1),
        as_of: u16::MAX,
        ..select.clone()
    };
    let mut rows = 0;
    // A relay has no insert day: it is known or not. A request outside the filter is no row of it.
    for source in &SOURCES {
        if ["relays", REQUESTS].contains(&source.table.name) {
            continue;
        }
        rows += source.count(job, &select, form).await?;
    }
    Ok(rows)
}

/// The most rows of a table that `select` meets, in its partition `id` or in all, and the bytes of the record that hold as
/// many.
async fn most_of(
    job: Job<'_>,
    source: &Source,
    select: &Select,
    form: Form,
    months: &Months,
    id: Option<&str>,
) -> Result<(u64, u64), Error> {
    let rows = source.at_most(job, select, form).await?;
    let (all, bytes) = months
        .iter()
        .filter(|(table, part, ..)| table == source.stored() && id.is_none_or(|id| id == part))
        .fold((0_u64, 0_u64), |(r, b), part| (r + part.2, b + part.3));
    let bytes = u128::from(bytes) * u128::from(rows) / u128::from(all.max(1));
    Ok((rows, u64::try_from(bytes).unwrap_or(u64::MAX)))
}

/// The bytes of the graph that the folder does not have; `None` when it has it, or the installation has none.
async fn without_graph(
    job: Job<'_>,
    graph: &Graph,
    form: Form,
    months: &Months,
) -> Result<Option<u64>, Error> {
    let mut left_out = None;
    for (source, select) in graph.left_out() {
        let (_, bytes) = most_of(job, source, select, form, months, None).await?;
        left_out = Some(left_out.unwrap_or(0) + bytes);
    }
    Ok(left_out)
}

/// Per table the most rows of its files and the bytes of the record that hold as many, by the months of the filter: a
/// row of one month can have many times the bytes of a row of another. The statistics files as one; not the requests
/// outside the filter, which no index counts.
async fn at_most(
    job: Job<'_>,
    select: &Select,
    graph: &Graph,
    form: Form,
    months: &Months,
) -> Result<Vec<(&'static str, u64, u64)>, Error> {
    let of = async |source: &Source, select: &Select, id: Option<&str>| {
        most_of(job, source, select, form, months, id).await
    };
    let mut counts = (0, 0);
    let whole = stats::select(select.as_of, select.public, &[]);
    for source in &stats::SOURCES {
        let (rows, bytes) = of(source, &whole, None).await?;
        counts = (counts.0 + rows, counts.1 + bytes);
    }
    let mut tables = vec![(STATS, counts.0, counts.1)];
    for (source, select) in graph.sources() {
        let (rows, bytes) = of(source, select, None).await?;
        tables.push((source.table.name, rows, bytes));
    }
    for source in SOURCES.iter().filter(|s| s.table.name != REQUESTS) {
        let mut counts = (0, 0);
        if source.table.monthly {
            for (id, of_month) in in_months(source, select, months) {
                let (rows, bytes) = of(source, &of_month, Some(id)).await?;
                counts = (counts.0 + rows, counts.1 + bytes);
            }
        } else {
            counts = of(source, select, None).await?;
        }
        tables.push((source.table.name, counts.0, counts.1));
    }
    Ok(tables)
}

impl fmt::Display for Said<'_> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Said::Waits => writeln!(
                f,
                "waits     collect needs the machine: export starts when it can"
            ),
            Said::Plan(plan) => plan.fmt(f),
            Said::Table { name, rows, files } => {
                writeln!(
                    f,
                    "{name:<9} {} · {}",
                    counted(*rows, "row"),
                    counted(*files, "file")
                )
            }
            Said::LeftOut(levels) => {
                if levels.is_empty() {
                    return Ok(());
                }
                let levels: Vec<String> = levels
                    .iter()
                    .map(|(level, rows)| format!("{} {level}", thousands(*rows)))
                    .collect();
                writeln!(
                    f,
                    "left out  events {}: JSONL holds only events that\n          verify; Parquet keeps them, with their level",
                    levels.join(", ")
                )
            }
            Said::Done {
                out,
                form,
                manifest,
            } => {
                let bytes: u64 = manifest.files.iter().map(|x| x.bytes).sum();
                writeln!(
                    f,
                    "✓ {} · {} · {}",
                    out.display(),
                    size(bytes),
                    counted(
                        u64::try_from(manifest.files.len()).unwrap_or(u64::MAX),
                        "file"
                    )
                )?;
                let mut next = flags(&on_screen(&manifest.filter), *form);
                let has_graph = || GRAPH.iter().any(|t| manifest.tables.contains_key(t.name));
                if manifest.filter != Filter::default() && has_graph() {
                    next.push_str(" --graph");
                }
                if manifest.access_mode == access_mode(true) {
                    next.push_str(" --public");
                }
                writeln!(
                    f,
                    "next time:\n  bigbrotr export --after {} \\\n      --out <DIR>{}",
                    shell_word(&out.join(MANIFEST).to_string_lossy()),
                    next
                )
            }
        }
    }
}

impl fmt::Display for Plan {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let [filter, window] = words(&on_screen(&self.filter));
        writeln!(f, "plan      filter {filter}")?;
        writeln!(f, "          {window}")?;
        writeln!(
            f,
            "          levels as stored (an export never adds content)"
        )?;
        if let Some(left_out) = no_requests(&self.filter) {
            writeln!(
                f,
                "          {left_out} left out: read with a later folder,\n          an event of this one shows no \
                 deletion or vanish request that\n          entered after the cut"
            )?;
        }
        if self.requests {
            writeln!(
                f,
                "          with the requests to delete or to vanish that name these\n          events, of any kind and \
                 time: their marks rest on them"
            )?;
        }
        if !self.removed.is_empty() {
            let what: Vec<String> = self.removed.iter().map(removed::words).collect();
            let text = format!(
                "on purpose here, so in it only where an import brought it back: {}",
                what.join("; ")
            );
            f.write_str(&labelled("removed", TEXT, &text))?;
        }
        writeln!(f, "          format {}", self.form.as_str())?;
        if let Some(after) = &self.after {
            writeln!(f, "          only rows inserted after insert day {after}")?;
        }
        if let Some(other) = &self.other_filter {
            let [filter, window] = words(&on_screen(other));
            writeln!(
                f,
                "          the folder of --after has another filter, so the two do not"
            )?;
            writeln!(f, "          add up to one: {filter}")?;
            writeln!(f, "          {window}")?;
        }
        let urls = counted(self.secret_paths, "relay URL");
        match (self.public, self.secret_paths) {
            (false, 0) => {}
            (true, 0) => writeln!(f, "          public: no relay URL has a secret path")?,
            (true, _) => writeln!(
                f,
                "          public: the secret path of {urls} is written as {HIDDEN_PATH}"
            )?,
            (false, _) => writeln!(
                f,
                "          holds {urls} with a secret path · --public replaces their paths"
            )?,
        }
        if let Some(other) = &self.other_access {
            writeln!(
                f,
                "          the folder of --after is {other} and this one {}: over both,\n          a relay with a secret \
                 path reads as two",
                access_mode(self.public)
            )?;
        }
        writeln!(
            f,
            "          cut rows inserted up to insert day {}",
            self.as_of
        )?;
        writeln!(
            f,
            "          {} entered after it and {} in no folder:",
            counted(self.entered_after, "row"),
            if self.entered_after == 1 { "is" } else { "are" },
        )?;
        writeln!(
            f,
            "          export --after this manifest once {} is closed",
            self.next
        )?;
        if let Some(why) = &self.no_follows {
            writeln!(f, "          no follows: {why}")?;
        }
        if let Some(bytes) = self.without_graph {
            writeln!(
                f,
                "          without the follow graph and the ranking of the whole\n          installation, about {}: --graph \
                 adds them",
                size(bytes)
            )?;
        }
        for (n, (name, rows, _)) in self.at_most.iter().enumerate() {
            let head = if n == 0 {
                "size at most"
            } else {
                "            "
            };
            writeln!(f, "          {head} {} {name}", thousands(*rows))?;
        }
        writeln!(
            f,
            "          about {} (from the indexes, estimate)",
            size(self.bytes())
        )?;
        f.write_str(&stop(&self.stop))
    }
}

/// What a filter leaves out of the requests to delete and to vanish that a later folder brings: the marks of an event over
/// several folders come from them, and each folder has only those that name its own events.
fn no_requests(filter: &Filter) -> Option<String> {
    let of_kinds = |kinds: &Vec<u16>| match (kinds.contains(&5), kinds.contains(&62)) {
        (true, true) => None,
        (false, true) => Some("kind 5".to_owned()),
        (true, false) => Some("kind 62".to_owned()),
        (false, false) => Some("kinds 5 and 62".to_owned()),
    };
    let of_window = |until: u64| match time::whole_days(0, until) {
        true => format!("requests dated after {}", time::date(until / time::DAY_S)),
        false => format!("requests dated after {}", time::instant(until)),
    };
    let kinds = filter.kinds.as_ref().and_then(of_kinds);
    kinds.or(filter.until.map(of_window)).or(filter
        .relay
        .as_ref()
        .map(|_| "requests on other relays".to_owned()))
}

/// A filter in words: its kinds and its relay, and its window.
fn words(filter: &Filter) -> [String; 2] {
    let kinds = match &filter.kinds {
        Some(kinds) => format!("kinds {}", list(kinds, ", ")),
        None => "all kinds".to_owned(),
    };
    let relay = filter
        .relay
        .as_ref()
        .map_or_else(|| "all relays".to_owned(), |url| format!("relay {url}"));
    let window = match (filter.since, filter.until) {
        (None, None) => "every created_at".to_owned(),
        (Some(since), Some(until)) if time::whole_days(since, until) => format!(
            "created_at {} → {} (UTC), both days included",
            time::date(since / time::DAY_S),
            time::date(until / time::DAY_S)
        ),
        (since, until) => format!(
            "created_at {} → {}",
            since.map_or_else(|| "the first".to_owned(), time::instant),
            until.map_or_else(|| "the last".to_owned(), time::instant)
        ),
    };
    [format!("{kinds} · {relay}"), window]
}

/// The flags that give a filter and a form again.
fn flags(filter: &Filter, form: Form) -> String {
    let mut flags = String::new();
    if let Some(kinds) = &filter.kinds {
        flags.push_str(&format!(" --kinds {}", list(kinds, ",")));
    }
    let month = filter
        .since
        .zip(filter.until)
        .and_then(|(first, last)| time::month_of(first, last));
    if let Some(month) = month {
        flags.push_str(&format!(" --month {month}"));
    } else {
        for (flag, value) in [("since", filter.since), ("until", filter.until)] {
            if let Some(value) = value {
                flags.push_str(&format!(" --{flag} {}", time::instant(value)));
            }
        }
    }
    if let Some(url) = &filter.relay {
        flags.push_str(&format!(" --relay {}", shell_word(url)));
    }
    if form != Form::default() {
        flags.push_str(&format!(" --format {}", form.as_str()));
    }
    flags
}

fn list(kinds: &[u16], between: &str) -> String {
    let kinds: Vec<String> = kinds.iter().map(u16::to_string).collect();
    kinds.join(between)
}
