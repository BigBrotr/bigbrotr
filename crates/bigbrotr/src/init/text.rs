//! The texts of `init` for people (docs/spec/cli.md#init): the facts of the machine, the summary, what was written and
//! the commands to run next.

use super::{Host, InitDoc, SecretsDoc, cores_text};
use crate::cli::Style;
use crate::config::{HistoryDownload, Part, size};
use crate::deploy::owner::Owner;
use crate::doc::EstimateDoc;
use crate::machine::Disk;
use crate::render::form::{
    DOT, about_bytes, backup_need, disk_size, gb1, millions, runway, text_index, thousands,
};
use crate::render::host as render;
use crate::render::inert::inert;
use crate::render::mark::Mark;
use crate::render::screen::{Screen, WIDTH, width, words};

/// The columns where the facts of the machine, the summary and the written files start.
const FACTS: usize = 15;
const SUMMARY: usize = 12;
const FILES: usize = 24;

const TERMINAL: Style = Style {
    tty: true,
    color: false,
    quiet: false,
    detail: false,
    cite: false,
    width: WIDTH,
};

/// The first lines: the facts of the machine, and in a session how it goes. They go to stderr with the questions.
pub(super) fn head(host: &Host<'_>, session: bool) -> String {
    let mut s = Screen::new(&TERMINAL, FACTS);
    facts(&mut s, host);
    if session {
        for slow in host.speed.judge(None).1 {
            s.text(
                &format!("{} ", Mark::Attention.show(&TERMINAL)),
                &slow.sentence(),
            );
        }
        s.line("Four questions. Enter keeps the default. Every answer has a flag.");
        s.line("The machine facts are shown to check the answers, never to choose them.");
        if !host.seeds.lines.is_empty() {
            s.line("To try it small first, answer 2 with 20 relays, then 7d.");
        }
    }
    s.end()
}

fn facts(s: &mut Screen<'_>, host: &Host<'_>) {
    s.line(&format!(
        "bigbrotr init {}{DOT}this folder becomes an installation",
        host.version
    ));
    let memory = format!(
        "{} GB RAM, {} GB available",
        gb1(host.memory.total),
        gb1(host.memory.available)
    );
    s.row("this machine", &[vec![cores_text(host.cores), memory]]);
    s.row("data folder", &[data(host)]);
    let (probe, _) = host.speed.judge(None);
    let speeds: Vec<Vec<String>> = render::speeds(&probe)
        .into_iter()
        .map(|s| vec![s])
        .collect();
    s.row("speed", &speeds);
    let all = u64::try_from(host.seeds.lines.len()).unwrap_or(u64::MAX);
    let carries = super::carries(host).map(|c| {
        let relays = if c.relays == all {
            format!("the whole seed list, {} relays", thousands(all))
        } else {
            format!("the best {} relays of the seed list", thousands(c.relays))
        };
        format!("{relays}, with {} of memory", size::text(c.memory_bytes))
    });
    let none = || "no relays that are supported".to_owned();
    s.row("carries", &[vec![carries.unwrap_or_else(none)]]);
    let seeds = host.seeds;
    let rate = match &seeds.date {
        Some(date) => format!(
            "{} new events a day (seed list of {})",
            millions(seeds.network_rate),
            inert(date)
        ),
        None => "not known: this build has no seed list".to_owned(),
    };
    s.row("network rate", &[vec![rate]]);
}

/// The data folder with its disk: `./data on /dev/nvme0n1p2 (ext4, NVMe)`, `3.6 TB free`.
fn data(host: &Host<'_>) -> Vec<String> {
    let folder = inert(&host.data);
    let Some(Disk {
        device,
        file_system,
        kind,
        free,
    }) = &host.disk
    else {
        return vec![folder, "not mounted here, so its disk is not known".into()];
    };
    let kind = kind.map_or(String::new(), |kind| format!(", {kind}"));
    vec![
        format!(
            "{folder} on {} ({}{kind})",
            inert(device),
            inert(file_system)
        ),
        format!("{} free", disk_size(*free)),
    ]
}

/// What `init` did: with `first` the facts first, as a session has shown them before its questions.
pub(super) fn installed(doc: &InitDoc, host: &Host<'_>, first: bool, style: &Style) -> String {
    if style.quiet {
        return format!("{} bigbrotr.toml{DOT}hash {}\n", style.ok(), doc.hash);
    }
    let mut s = Screen::new(style, FACTS);
    if first {
        facts(&mut s, host);
        s.gap();
    }
    let mut text = s.end();
    if let Some(kept) = &doc.kept {
        text.push_str(&to_restore(doc, kept, style));
        return text;
    }
    // after the questions a person knows the answers: what they cost together, and what was not asked
    text.push_str(&summary(doc, host, first || !style.tty, style));
    text.push_str(&written(doc, host, style));
    text
}

/// The folder of `init --restore`: what it takes from the old installation, and the commands of the restore.
fn to_restore(doc: &InitDoc, kept: &[String], style: &Style) -> String {
    let mut s = Screen::new(style, FACTS);
    let one = |text: &str| vec![text.to_owned()];
    let has = |name: &str| kept.iter().any(|k| k == name);
    let mut backup = vec![one(
        "the target in BIGBROTR_BACKUP_URL of .env, to restore from",
    )];
    if doc.backup.as_deref() == Some("s3") && !has("backup_credentials") {
        backup.push(one("first write secrets/backup_credentials, mode 0600"));
    }
    backup.push(one(
        "no backup of this host yet: the restore says the two ways",
    ));
    s.row("backup", &backup);
    s.row(
        "keys",
        &[if has(super::files::IDENTITY) {
            vec!["that of the old host: secrets/identity_key was here".to_owned()]
        } else {
            vec![
                "a new identity".to_owned(),
                "for the old one copy its identity_key to secrets/, then: ./bigbrotr config env"
                    .to_owned(),
            ]
        }],
    );
    s.row(
        "bigbrotr.toml",
        &[one(
            "a placeholder until the restore puts that of the backup here",
        )],
    );
    s.row(
        "memory",
        &[one(&format!(
            "{} for the restore; after it the size in the file of the backup",
            size::text(doc.answers.memory_bytes)
        ))],
    );
    s.row(
        "wrote",
        &[one(&format!("{} files, as init does", doc.files.len()))],
    );
    for folder in &doc.not_mounted {
        let what = "is not mounted here, so it was neither made nor checked";
        s.text(
            &format!("{} ", style.attention()),
            &format!("{} {what}", inert(folder)),
        );
    }
    for warning in &doc.warnings {
        s.text(&format!("{} ", style.attention()), warning);
    }
    block(&mut s, style, "next:", &doc.next);
    if style.tty {
        s.line("run the restore in tmux: one that stops starts again from its beginning");
    }
    s.end()
}

/// What the installation costs. `with_answers`: with the relays and what is stored of an event too.
fn summary(doc: &InitDoc, host: &Host<'_>, with_answers: bool, style: &Style) -> String {
    let mut s = Screen::new(style, SUMMARY);
    if style.tty {
        s.line("summary");
    }
    let mut row = |label: &str, groups: &[Vec<String>]| {
        let label = if style.tty {
            format!("  {label}")
        } else {
            label.to_owned()
        };
        s.row(&label, groups);
    };
    let one = |text: String| vec![text];
    let (answers, estimate) = (&doc.answers, &doc.estimate);

    let count = thousands(estimate.relays);
    let relays = match answers.relays.strip_prefix("seeds:") {
        Some(n) => format!(
            "the best {n} of seeds.txt ({}), written as a list",
            inert(host.seeds.date.as_deref().unwrap_or_default())
        ),
        None if answers.relays == "discovered" => format!("discovered{DOT}{count} now"),
        None if estimate.relays <= 3 => answers.relays.replace(' ', DOT),
        None => format!("{count} of your own"),
    };
    let mut relays = vec![one(relays)];
    if answers.relays.starts_with("seeds:") {
        let of = super::ppm(estimate.events_per_day, host.seeds.network_rate);
        relays.push(one(format!(
            "{} of events (seed list)",
            super::share_text(of)
        )));
    }
    if with_answers {
        row("relays", &relays);
    }

    let collects = estimate.collects;
    let mut store = vec![answers.store.clone()];
    if let Some(kinds) = &answers.kinds {
        let word = if kinds.contains([',', '-']) {
            "kinds"
        } else {
            "kind"
        };
        store[0].push_str(&format!(" for {word} {} only", kinds.replace(',', ", ")));
    }
    store.push(format!(
        "provenance {}",
        if answers.provenance { "all" } else { "off" }
    ));
    store.push(match answers.encrypted.as_str() {
        "full" => "encrypted content stored".to_owned(),
        "lean" => "encrypted content not stored".to_owned(),
        "meta" => "encrypted kinds at meta".to_owned(),
        _ => "encrypted kinds not stored".to_owned(),
    });
    let mut store = vec![store];
    if let Some(most) = answers.content_max_bytes {
        store.push(one(format!(
            "no content above {} of a kind that people do not read",
            size::text(most.into())
        )));
    }
    if !collects {
        store = vec![vec![
            "nothing".to_owned(),
            "collect does not run".to_owned(),
        ]];
    }
    if with_answers {
        row("store", &store);
    }

    let history = match (estimate.once(), estimate.monthly()) {
        _ if !collects => vec!["none".to_owned()],
        _ if answers.since == "none" && estimate.month_bytes.is_none() => {
            vec!["none: live only".to_owned()]
        }
        (Some(_), Some(month)) if answers.since == "none" => {
            vec!["none: live only".to_owned(), format!("{month} a month")]
        }
        (Some(once), Some(month)) => {
            vec![
                answers.since.clone(),
                format!("{once} once, then {month} a month"),
            ]
        }
        _ => vec![answers.since.clone(), unknown(estimate)],
    };
    let present = estimate.present().filter(|_| collects);
    let history: Vec<_> = [history].into_iter().chain(present.map(one)).collect();
    row("history", &history);
    let disk = match (estimate.months_to_history_guard, doc.data.free_bytes) {
        _ if !collects => "the checks of the relays only".to_owned(),
        (Some(months), _) => format!("history guard {} (estimate)", runway(months)),
        (None, Some(_)) if estimate.history_bytes.is_some() => {
            "too small for this history (estimate)".to_owned()
        }
        (None, None) => "its free space is not known here".to_owned(),
        _ => unknown(estimate),
    };
    let mut disk = vec![one(disk)];
    if let Some(search) = &estimate.search
        && let Some(once) = search.disk_bytes
        && search.largest_text_bytes > Some(0)
    {
        disk.push(vec![
            text_index(once, search.month_bytes, search.at_most),
            "none with --search off".to_owned(),
        ]);
    }
    if let Some(size) = &doc.keep_proposed {
        disk.push(one(format!("proposed: keep = \"{size}\"")));
    }
    row("disk", &disk);
    row(
        "data",
        &[data(host), one("elsewhere: --data <dir>".to_owned())],
    );
    let live = match estimate.live_month_bytes {
        Some(_) if !collects => one("the checks of the relays only".to_owned()),
        Some(bytes) => vec![format!("live about {} a month", about_bytes(bytes))],
        None => one("unknown until 24 h of collection".to_owned()),
    };
    let once = estimate
        .history_download
        .as_ref()
        .and_then(HistoryDownload::size);
    let mut traffic: Vec<String> = live
        .into_iter()
        .chain(once.map(|size| format!("history {size} once")))
        .collect();
    let estimated = collects && estimate.live_month_bytes.is_some();
    if let (Some(last), true) = (traffic.last_mut(), estimated) {
        last.push_str(" (estimate)");
    }
    let mut traffic = vec![traffic];
    if collects {
        traffic.push(one(
            "to cap it: transfer_per_month in [resources]; a low cap has fewer relays live"
                .to_owned(),
        ));
    }
    row("traffic", &traffic);
    let need = estimate.memory_need_bytes;
    // Below its need ClickHouse has room for the index anyway, so the relays decide.
    let is_small = |index: u64| 2 * index <= Part::ClickHouse.need();
    let search = estimate.search.as_ref();
    let search = search.filter(|s| !s.index_memory_bytes.is_some_and(is_small));
    let of_index = search.and_then(|s| s.memory_bytes);
    let memory = if answers.memory_bytes == super::whole_gb(need) {
        let what = if of_index == Some(need) {
            ", that of the text index"
        } else {
            ""
        };
        format!(
            "{}, the computed need{what}",
            size::text(answers.memory_bytes)
        )
    } else {
        format!(
            "{}; the computed need is {}",
            size::text(answers.memory_bytes),
            size::text(super::whole_gb(need))
        )
    };
    let available = format!("{} GB available", gb1(host.memory.available));
    row("memory", &[vec![memory, available]]);

    let mut setup = vec![format!(
        "backup {}",
        doc.backup.as_deref().unwrap_or("none")
    )];
    setup.extend(["notify off".to_owned(), "heartbeat off".to_owned()]);
    let mut setup = vec![setup];
    setup.extend(backup_need(estimate).map(one));
    if doc.backup.as_deref() == Some("s3") {
        setup.push(one(
            "write secrets/backup_credentials before the first start".to_owned(),
        ));
    }
    setup.push(one(format!("how: {}", host.docs("setup"))));
    row("setup", &setup);
    for warning in &doc.warnings {
        s.text(&format!("{} ", Mark::Attention.show(style)), warning);
    }
    s.end()
}

fn unknown(estimate: &EstimateDoc) -> String {
    if estimate.bytes_per_event.is_some() || estimate.seeds_date.is_none() {
        "size unknown until 24 h of collection".to_owned()
    } else {
        "size unknown: the seed list has no bytes".to_owned()
    }
}

fn written(doc: &InitDoc, host: &Host<'_>, style: &Style) -> String {
    let mut s = Screen::new(style, FILES);
    if style.tty && !style.detail {
        let folder = host.data.trim_start_matches("./");
        let names = format!(
            "wrote compose.yaml, bigbrotr.toml, .env, secrets/, deploy/, {}/, bigbrotr, README",
            inert(folder)
        );
        s.text(&format!("{} ", style.ok()), &names);
    } else {
        each_file(&mut s, doc, host, style);
    }
    for folder in &doc.not_mounted {
        let head = format!("{} ", style.attention());
        let what = "is not mounted here, so it was neither made nor checked";
        s.text(&head, &format!("{} {what}", inert(folder)));
    }
    match &doc.same {
        Some(command) => {
            block(
                &mut s,
                style,
                "same result without questions:",
                std::slice::from_ref(command),
            );
        }
        None => s.line("a relay has a secret path, so no command shows the answers"),
    }
    let mut note = |text: &str| match style.tty {
        true => s.text(&format!("{} ", style.attention()), text),
        false => s.line(&format!("note\t{text}")),
    };
    if Owner::of(host.uid, host.gid).is_another() {
        note(&format!(
            "init ran as root: what it made belongs to uid {}, the user of the services",
            host.uid
        ));
    }
    note("keep a copy of secrets/identity_key off this host: no backup holds it");
    block(&mut s, style, "next:", &doc.next);
    if style.tty {
        let check = ["./bigbrotr config check".to_owned()];
        block(&mut s, style, "after an edit of bigbrotr.toml:", &check);
        let link = ["sudo ln -s \"$PWD/bigbrotr\" /usr/local/bin/bigbrotr".to_owned()];
        block(&mut s, style, "to type bigbrotr in any folder:", &link);
    }
    s.end()
}

/// Each file that `init` wrote, with what is in it.
fn each_file(s: &mut Screen<'_>, doc: &InitDoc, host: &Host<'_>, style: &Style) {
    let ok = style.ok();
    let sep = if style.tty { " " } else { "\t" };
    let row = |s: &mut Screen<'_>, did: &str, name: &str, facts: &[Vec<String>]| {
        let did = if style.tty {
            format!("{did:<5}")
        } else {
            did.to_owned()
        };
        s.row(&format!("{ok}{sep}{did}{sep}{name}"), facts);
    };
    let one = |text: String| vec![text];
    row(
        s,
        "wrote",
        "compose.yaml",
        &[one(format!(
            "bigbrotr {}, every image pinned by digest",
            host.version
        ))],
    );
    let keys = doc.active.len();
    let active = format!("{keys} active lines ({})", doc.active.join(", "));
    row(
        s,
        "wrote",
        "bigbrotr.toml",
        &[
            vec![active, format!("hash {}", doc.hash)],
            one("every other key as a comment".to_owned()),
        ],
    );
    row(
        s,
        "wrote",
        ".env",
        &[vec![
            format!("data {}", inert(&host.data)),
            format!("uid {}", host.uid),
            format!("gid {}", host.gid),
            format!("instance {}", inert(&host.instance)),
        ]],
    );
    let engine = |f: &&String| f.starts_with("secrets/ch_") || f.starts_with("secrets/pg_");
    let passwords = doc.files.iter().filter(engine).count();
    row(
        s,
        "wrote",
        "secrets/",
        &[
            one(format!(
                "{passwords} engine passwords and the identity key, mode 0600"
            )),
            one("the token and the cookie key of serve".to_owned()),
        ],
    );
    row(
        s,
        "wrote",
        "deploy/",
        &[vec![
            "compose.yaml".to_owned(),
            "clickhouse config and users".to_owned(),
            "rules".to_owned(),
        ]],
    );
    let engines = [("clickhouse", "clickhouse/"), ("postgres", "postgres/")];
    let made: Vec<String> = engines
        .into_iter()
        .filter(|(name, _)| {
            doc.folders
                .iter()
                .any(|f| *f == format!("{}/{name}", host.data))
        })
        .map(|(_, shown)| shown.to_owned())
        .collect();
    if !made.is_empty() {
        let folder = host.data.trim_start_matches("./");
        row(s, "made", &format!("{}/", inert(folder)), &[made]);
    }
    s.line(&format!("{ok}{sep}wrote{sep}bigbrotr, README"));
}

/// A title and its commands. A command longer than a line goes on after a `\`, so it works as pasted. Inside a word, as
/// in a long path or between quotes, a shell takes the line end as a part of it: that command stays one line.
fn block(s: &mut Screen<'_>, style: &Style, title: &str, commands: &[String]) {
    if !style.tty {
        for command in commands {
            s.line(&format!("{}\t{command}", title.trim_end_matches(':')));
        }
        return;
    }
    s.line(title);
    for command in commands {
        let command = inert(command);
        let long_word = command.split(' ').any(|word| width(word) > WIDTH - 6);
        if width(&command) + 2 <= WIDTH || long_word || command.contains('\'') {
            s.line(&format!("  {command}"));
            continue;
        }
        let lines = words(&command, WIDTH - 6);
        for (i, line) in lines.iter().enumerate() {
            let head = if i == 0 { "  " } else { "    " };
            let end = if i + 1 == lines.len() { "" } else { " \\" };
            s.line(&format!("{head}{line}{end}"));
        }
    }
}

/// `init --secrets`.
pub(super) fn secrets(doc: &SecretsDoc, style: &Style) -> String {
    let mut s = Screen::new(style, FILES);
    let sep = if style.tty { ' ' } else { '\t' };
    if doc.files.is_empty() {
        s.line(&format!("{}{sep}no secret file is missing", style.ok()));
    }
    for file in &doc.files {
        s.line(&format!("{}{sep}wrote{sep}{file}", style.ok()));
    }
    if !style.quiet {
        for note in &doc.notes {
            s.text(&format!("{} ", style.attention()), note);
        }
        for command in &doc.then {
            s.line(&format!("then: {command}"));
        }
    }
    s.end()
}
