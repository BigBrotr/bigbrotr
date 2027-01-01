//! Prints a page as HTML: one function for each part, with the classes of `style/bigbrotr.css`. No script and nothing
//! from outside. The narrow form of a part is the same HTML; the style sets it.

use crate::draw::{self, Size};
use crate::markup::Markup;
use crate::page::{
    AsOf, Bit, Cell, Column, Dot, Fact, Field, Grid, Input, Layers, Line, Look, Message, Order,
    Page, Part, Post, Role, Rows, Section, Sign, Table, Text, Where, words,
};
use crate::say;
use crate::to::{BAR, Place, To};

/// The characters of a prose that a page shows at once; the rest opens.
const SHOWN: usize = 1_200;
/// Up to here a prose is set large.
const SHORT: usize = 300;
/// From so many sections on, a page lists them under its title.
const LISTED: usize = 4;

/// The whole document. `files` is the address of the folder with `style::FILES`; `has_token`: its reader is logged in.
pub fn page(page: &Page, files: &str, has_token: bool) -> String {
    let mut out = Markup::default();
    head(page, files, &mut out);
    bar(page, &mut out);
    out.raw(r#"<main class="w">"#);
    title(page, &mut out);
    rows(page, &page.rows, &mut out);
    for group in &page.groups {
        out.raw(r#"<h2 class="group""#)
            .attr("id", group.id)
            .raw(">")
            .text(group.name)
            .raw("</h2>");
        rows(page, &group.rows, &mut out);
    }
    out.raw("</main>");
    foot(page, has_token, &mut out);
    out.raw("</body></html>\n");
    out.into_string()
}

fn rows(page: &Page, rows: &Rows, out: &mut Markup) {
    for row in rows {
        let class = match row.len() {
            2 => "two",
            3 => "three",
            _ => "",
        };
        // what stands directly under the title begins no section
        let plain = row.iter().all(|section| section.name.is_empty());
        out.raw(if plain { "<div" } else { "<section" });
        if class.is_empty() {
            out.raw(">");
            row.iter().for_each(|one| section(page, one, out));
        } else {
            out.raw(if plain { "" } else { "><div" })
                .class(class)
                .raw(">");
            for one in row {
                out.raw("<div>");
                section(page, one, out);
                out.raw("</div>");
            }
            out.raw(if plain { "" } else { "</div>" });
        }
        out.raw(if plain { "</div>" } else { "</section>" });
    }
}

fn head(page: &Page, files: &str, out: &mut Markup) {
    let name = words(&page.title);
    out.raw(r#"<!doctype html><html lang="en"><head><meta charset="utf-8">"#);
    out.raw(r#"<meta name="viewport" content="width=device-width,initial-scale=1"><title>"#);
    out.plain(&name).raw(" · BigBrotr</title>");
    for (key, value) in [
        ("og:site_name", "BigBrotr"),
        ("og:title", &name),
        ("og:description", &preview(page)),
    ] {
        out.raw("<meta")
            .attr("property", key)
            .attr("content", value)
            .raw(">");
    }
    out.raw(r#"<link rel="icon""#)
        .attr("href", &format!("{files}/mark/favicon.svg"))
        .raw(">");
    out.raw(r#"<link rel="stylesheet""#)
        .attr("href", &format!("{files}/bigbrotr.css"))
        .raw(">");
    out.raw("</head><body>").raw(draw::HATCH);
}

/// What a chat shows beside a link: the start of the text, if there is one, and the first fact.
fn preview(page: &Page) -> String {
    let mut out = String::new();
    let sections = page.sections();
    let parts: Vec<&Part> = sections.flat_map(|section| &section.parts).collect();
    if let Some(prose) = parts.iter().find_map(|part| match part {
        Part::Text(Text::Prose(prose)) => Some(prose),
        _ => None,
    }) {
        let start: String = prose.chars().take(120).collect();
        let more = if start.len() < prose.len() { "…" } else { "" };
        out = format!("“{start}{more}” ");
    }
    let fact = parts.iter().find_map(|part| match part {
        Part::Facts(facts) => facts.first(),
        _ => None,
    });
    match fact.map(|fact| (fact.name, &fact.value)) {
        Some((name, Cell::Line(value))) => out + name + " " + &words(value),
        _ => out + &words(&page.about),
    }
}

fn bar(page: &Page, out: &mut Markup) {
    out.raw(r#"<header class="bar"><div class="w"><div class="in"><a class="brand" href="/">"#);
    // the mark without its frame, so that it takes its size from the style
    let mark = include_str!("../style/mark/mark.svg").split_once("</title>");
    out.raw(r#"<svg viewBox="0 0 96 96" aria-hidden="true">"#)
        .raw(mark.map_or("</svg>", |m| m.1));
    out.raw(
        r#"BigBrotr</a><input type="checkbox" id="menu" class="vh"><label for="menu">Menu</label>"#,
    );
    let search = page.sections().flat_map(|section| &section.parts);
    if !search
        .into_iter()
        .any(|part| matches!(part, Part::Search(_)))
    {
        out.raw(r#"<form role="search" action="/search"><input name="q" aria-label="Search. Never type a secret key""#);
        out.raw(r#" placeholder="Id, URL, name or words"></form>"#);
    }
    out.raw(r#"<nav class="places" aria-label="Places">"#);
    let here = page.to.place.bar();
    for (place, name) in BAR {
        out.raw("<a").class(if place == Place::Installation {
            "apart"
        } else {
            ""
        });
        out.raw(if here.as_ref() == Some(&place) {
            r#" aria-current="page""#
        } else {
            ""
        });
        out.attr("href", &To::from(place).address())
            .raw(">")
            .text(name)
            .raw("</a>");
    }
    out.raw("</nav></div></div></header>");
}

fn title(page: &Page, out: &mut Markup) {
    out.raw(r#"<div class="head"><h1>"#);
    line(&page.title, out);
    out.raw("</h1>");
    if let AsOf::Day(_) | AsOf::Counted(_) = page.as_of {
        out.raw(r#"<span class="asof">"#)
            .text(&page.as_of.words())
            .raw("</span>");
    }
    if !page.about.is_empty() {
        out.raw("<p>");
        line(&page.about, out);
        out.raw("</p>");
    }
    if page.as_of == AsOf::NotCounted {
        out.raw("<p>").text(&page.as_of.words()).raw("</p>");
    }
    out.raw("</div>");
    // the sections that stand first, and the groups of the others
    let first = page
        .rows
        .iter()
        .flatten()
        .filter(|one| !one.name.is_empty());
    let first = first.map(|one| (one.id, one.name.as_str(), one.count.as_str()));
    let groups = page.groups.iter().map(|group| (group.id, group.name, ""));
    let links: Vec<_> = first.chain(groups).collect();
    if links.len() >= LISTED {
        out.raw(r#"<nav class="go" aria-label="On this page">"#);
        for (id, name, count) in links {
            out.raw("<a")
                .attr("href", &format!("#{id}"))
                .raw(">")
                .text(name);
            number(count, out);
            out.raw("</a>");
        }
        out.raw("</nav>");
    }
}

/// ` 214`, quiet, behind a name.
fn number(count: &str, out: &mut Markup) {
    if !count.is_empty() {
        out.raw(" <span>").text(count).raw("</span>");
    }
}

fn foot(page: &Page, has_token: bool, out: &mut Markup) {
    out.raw(r#"<footer class="foot"><div class="w"><div class="two"><div>"#);
    if let Some(command) = page.to.command() {
        out.raw("<p>This page as <a")
            .attr("href", &page.to.clone().data().address())
            .raw(">JSON</a>");
        out.raw(r#", or in a terminal: <span class="mono">bigbrotr "#)
            .text(&command)
            .raw("</span></p>");
    }
    out.raw("</div><div><p>");
    let places = [
        (Place::Guide, "Guide"),
        (Place::Data, "Data"),
        (Place::Installation, "Installation"),
    ];
    for (i, (place, name)) in places.into_iter().enumerate() {
        out.raw(if i == 0 { "" } else { " · " });
        bit(&crate::page::text(name).to(place), out);
    }
    if has_token {
        out.raw(r#" · <button form="log-out">Log out</button></p>"#);
        out.raw(r#"<form id="log-out" method="post" action="/logout"></form>"#);
    } else {
        out.raw(" · ");
        bit(&crate::page::text("Log in").to(Place::Login), out);
        out.raw("</p>");
    }
    out.raw(r#"<fieldset class="theme"><legend>Theme</legend><label><input type="radio" name="theme" checked>System</label>"#);
    out.raw(r#"<label><input type="radio" name="theme" id="theme-light">Light</label>"#);
    out.raw(r#"<label><input type="radio" name="theme" id="theme-dark">Dark</label></fieldset></div></div></div></footer>"#);
}

fn section(page: &Page, section: &Section, out: &mut Markup) {
    if !section.name.is_empty() {
        out.raw(r#"<div class="sec""#)
            .attr("id", section.id)
            .raw("><h2>")
            .text(&section.name);
        number(&section.count, out);
        out.raw("</h2>");
        if !section.note.is_empty() {
            out.raw("<p>");
            line(&section.note, out);
            out.raw("</p>");
        }
        if !section.list.is_empty() {
            out.raw(r#"<details name="pop" class="pop data"><summary>Data</summary><p>"#);
            let list = page.to.clone().data().with("list", section.list.as_str());
            for (name, to) in [("CSV", list.clone().with("format", "csv")), ("JSON", list)] {
                out.raw("<a")
                    .attr("href", &to.address())
                    .raw(">")
                    .text(name)
                    .raw("</a>");
            }
            out.raw("</p></details>");
        }
        out.raw("</div>");
    }
    for one in &section.parts {
        match one {
            // no head stands between it and the title of the page
            Part::Title(title) if section.name.is_empty() => {
                out.raw("<h2>").text(title).raw("</h2>");
            }
            _ => part(one, out),
        }
        if one.has_gap() {
            out.raw(r#"<p class="gaps">"#);
            bit(&crate::page::gap(), out);
            out.raw("</p>");
        }
    }
}

fn part(part: &Part, out: &mut Markup) {
    match part {
        Part::Text(text) => prose(text, out),
        Part::Where(places) => place_of_each(places, out),
        Part::Facts(facts) => ledger(facts, out),
        Part::Table(one) => table(one, out),
        Part::Chart(series) => {
            out.raw(r#"<div class="scaled">"#);
            draw::series(series, Size::Tall, out);
            draw::axis(&series.axis(), series.values.len(), out);
            out.raw("</div>");
        }
        Part::Layers(one) => layers(one, out),
        Part::Grid(one) => grid(one, out),
        Part::Thread(posts) => thread(posts, out),
        Part::Message(one) => message(one, out),
        Part::Line(one) => {
            out.raw("<p>");
            line(one, out);
            out.raw("</p>");
        }
        Part::Title(title) => {
            out.raw("<h3>").text(title).raw("</h3>");
        }
        Part::Ways(ways) => {
            out.raw(r#"<p class="more">"#);
            for (i, way) in ways.iter().enumerate() {
                out.raw(if i == 0 { "" } else { " · " });
                bit(way, out);
            }
            out.raw("</p>");
        }
        Part::Tabs(tabs) => {
            out.raw(r#"<nav class="tabs" aria-label="Views">"#);
            for (tab, count) in tabs {
                out.raw("<a");
                match &tab.to {
                    Some(to) => out.attr("href", &to.address()),
                    None => out.raw(r#" aria-current="true""#),
                };
                out.raw(">").text(&tab.text);
                number(&say::count(*count), out);
                out.raw("</a>");
            }
            out.raw("</nav>");
        }
        Part::Filter(fields) => filter(fields, out),
        Part::Login => {
            out.raw(r#"<form class="filter" method="post" action="/login"><label>Token"#);
            out.raw(r#"<input type="password" name="token" autocomplete="current-password" required></label>"#);
            out.raw("<button>Log in</button></form>");
        }
        Part::Search(asked) => {
            out.raw(r#"<form class="search" role="search" action="/search"><input name="q" aria-label="Search""#);
            out.raw(r#" placeholder="Event, pubkey, relay, or words""#)
                .attr("value", asked);
            out.raw("><button>Search</button><p>Never paste a secret key (nsec1…).</p></form>");
        }
    }
}

fn line(line: &Line, out: &mut Markup) {
    line.iter().for_each(|one| bit(one, out));
}

fn bit(bit: &Bit, out: &mut Markup) {
    let (open, close) = match bit.look {
        Look::Plain | Look::Way => ("", ""),
        Look::Strong => ("<b>", "</b>"),
        Look::Quiet => (r#"<span class="mu">"#, "</span>"),
        Look::Below => (r#"<span class="mu below">"#, "</span>"),
        Look::Code => (r#"<span class="mono">"#, "</span>"),
        Look::Care => (r#"<span class="due">"#, "</span>"),
        Look::Sign(Sign::Unknown) => (r#"<span class="unk">"#, "</span>"),
        Look::Sign(sign) => (mark(sign), ""),
    };
    out.raw(open);
    // a strange name can be empty, and nobody finds a link without a word
    match bit.to.as_ref().filter(|_| !bit.text.trim().is_empty()) {
        Some(to) => out
            .raw("<a")
            .attr("href", &to.address())
            .raw(">")
            .text(&bit.text)
            .raw("</a>"),
        None => out.text(&bit.text),
    };
    out.raw(close);
}

fn mark(sign: Sign) -> &'static str {
    match sign {
        Sign::Yes => r#"<i class="m"></i>"#,
        Sign::Part => r#"<i class="m half"></i>"#,
        Sign::Was => r#"<i class="m was"></i>"#,
        Sign::Refuses => r#"<i class="m shut"></i>"#,
        Sign::No | Sign::NoAnswer | Sign::Error => r#"<i class="m no"></i>"#,
        Sign::Unknown => r#"<i class="m not"></i>"#,
    }
}

fn prose(text: &Text, out: &mut Markup) {
    let text = match text {
        Text::Prose(text) => text,
        Text::Code(code) => {
            out.raw(r#"<pre class="code wrap">"#)
                .text(code)
                .raw("</pre>");
            return;
        }
    };
    let length = text.chars().count();
    if length <= SHOWN {
        let class = if length <= SHORT {
            "text short"
        } else {
            "text"
        };
        out.raw("<p")
            .class(class)
            .raw(r#" dir="auto">"#)
            .text(text)
            .raw("</p>");
        return;
    }
    // the cut stands at the end of a paragraph or of a word, unless there is none
    let end = text
        .char_indices()
        .nth(SHOWN)
        .map_or(text.len(), |(at, _)| at);
    let (start, _) = text.split_at(end);
    let paragraph = start.rfind("\n\n").filter(|at| *at > end / 2);
    let cut = paragraph.or_else(|| start.rfind(char::is_whitespace));
    let (start, rest) = text.split_at(cut.unwrap_or(end));
    out.raw(r#"<p class="text" dir="auto">"#)
        .text(start)
        .raw(" …</p><details class=\"rest\"><summary>All ");
    out.text(&say::count(crate::page::whole(length)))
        .raw(" characters</summary>");
    out.raw(r#"<p class="text" dir="auto">"#)
        .text(rest.trim_start())
        .raw("</p></details>");
}

fn place_of_each(places: &Where, out: &mut Markup) {
    out.raw(r#"<dl class="key">"#);
    for (state, count) in places.counted() {
        let sign = match state.look {
            Look::Sign(sign) => mark(sign),
            _ => "",
        };
        out.raw("<div><dt>")
            .raw(sign)
            .text(&state.text)
            .raw("</dt><dd>");
        bit(
            &Bit {
                look: Look::Plain,
                text: count,
                to: state.to,
            },
            out,
        );
        out.raw("</dd></div>");
    }
    out.raw(r#"</dl><figure class="field">"#);
    draw::field(places, out);
    out.raw("<figcaption>One square, one relay, always in the same place.</figcaption></figure>");
}

fn ledger(facts: &[Fact], out: &mut Markup) {
    out.raw(r#"<dl class="led">"#);
    for fact in facts {
        out.raw("<div><dt>").text(fact.name).raw("</dt><dd>");
        cell(&fact.value, Role::Side, out);
        if !fact.more.is_empty() {
            out.raw(" <small>");
            line(&fact.more, out);
            out.raw("</small>");
        }
        out.raw("</dd></div>");
    }
    out.raw("</dl>");
}

/// The classes of a column, which set its narrow form too.
fn class(column: &Column) -> String {
    let role = match column.role {
        Role::Name => "nm",
        Role::Words => "nm txt",
        Role::Main => "main nb",
        Role::Side => "nb",
        Role::Text => "txt",
        Role::Less => "lo nb",
        Role::Bar => "b",
        Role::Days => "days",
        Role::Time => "time",
        Role::Fold => "",
    };
    format!("{}{role}", if column.right { "n " } else { "" })
}

/// The word before the value where the heads of the columns have no room: `first seen`. What says itself has none.
fn label(column: &Column) -> Option<String> {
    let name = &column.name.text;
    let has_word = matches!(column.role, Role::Side | Role::Less) && !name.is_empty();
    // `NIP` stays as it is, and so does the name of a thing
    let is_name = column.name.to.is_some() || name.chars().nth(1).is_some_and(char::is_uppercase);
    has_word.then(|| {
        if is_name {
            name.clone()
        } else {
            name.to_lowercase()
        }
    })
}

/// It needs no `role`: the narrow form sets `display` on the rows, and each browser since Safari 17 keeps them a table.
fn table(table: &Table, out: &mut Markup) {
    out.raw(r#"<table class="list"><thead><tr>"#);
    for (i, column) in table.columns.iter().enumerate() {
        out.raw(r#"<th scope="col""#).class(&class(column));
        out.raw(match column.order {
            Some(Order::Up) => r#" aria-sort="ascending">"#,
            Some(Order::Down) => r#" aria-sort="descending">"#,
            None => ">",
        });
        bit(&column.name, out);
        out.raw(match column.order {
            Some(Order::Up) => " ↑",
            Some(Order::Down) => " ↓",
            None => "",
        });
        if let Some(series) = table.time(i) {
            draw::axis(&series.axis(), series.values.len(), out);
        }
        out.raw("</th>");
    }
    out.raw("</tr></thead><tbody>");
    for (i, row) in table.rows.iter().enumerate() {
        out.raw("<tr").class(if is_rest(row) { "rest" } else { "" });
        if let Some(anchor) = table.anchors.get(i) {
            out.attr("id", anchor);
        }
        out.raw(">");
        for (column, value) in table.columns.iter().zip(row) {
            let names = matches!(column.role, Role::Name | Role::Words);
            out.raw(if names { r#"<th scope="row""# } else { "<td" });
            out.class(&class(column));
            let empty = matches!(value, Cell::Line(line) if line.is_empty());
            if let (Some(label), false) = (label(column), empty) {
                out.attr("data-l", &label);
            }
            out.raw(">");
            cell(value, column.role, out);
            out.raw(if names { "</th>" } else { "</td>" });
        }
        out.raw("</tr>");
    }
    out.raw("</tbody></table>");
    if let Some(pages) = &table.pages {
        let rows = crate::page::whole(table.rows.len());
        let last = pages.first + rows.saturating_sub(1);
        out.raw(r#"<p class="pager"><span>"#);
        let of = pages.total.words().map(|total| format!(" of {total}"));
        out.text(&format!(
            "{} to {}{}",
            say::count(pages.first),
            say::count(last),
            of.unwrap_or_default()
        ));
        out.raw("</span>");
        if let Some(next) = &pages.next {
            let end = (last + rows).min(pages.total.n.unwrap_or(u64::MAX));
            out.raw(r#"<a class="btn""#)
                .attr("href", &next.address())
                .raw(">");
            out.text(&format!(
                "Next: {} to {}",
                say::count(last + 1),
                say::count(end)
            ))
            .raw("</a>");
        }
        out.raw("</p>");
    }
}

/// A row for all others: its name is quiet.
pub(crate) fn is_rest(row: &[Cell]) -> bool {
    matches!(row.first(), Some(Cell::Line(line)) if line.iter().all(|bit| bit.look == Look::Quiet) && !line.is_empty())
}

fn cell(cell: &Cell, role: Role, out: &mut Markup) {
    match cell {
        Cell::Line(one) => line(one, out),
        Cell::Bar(part) => {
            let width = format!("{:.2}%", 100.0 * part.clamp(0.003, 1.0));
            out.raw(r#"<svg aria-hidden="true"><rect height="100%""#)
                .attr("width", &width)
                .raw("/></svg>");
        }
        Cell::Signs(signs) if signs.is_empty() => {}
        Cell::Signs(signs) => draw::days(signs, out),
        Cell::Series(series) => {
            draw::series(
                series,
                if role == Role::Time {
                    Size::Row
                } else {
                    Size::Low
                },
                out,
            );
        }
        Cell::Fold(_, lines) if lines.is_empty() => {}
        Cell::Fold(word, lines) => {
            out.raw(r#"<details name="pop" class="pop"><summary>"#)
                .text(word)
                .raw("</summary><p>");
            for (i, one) in lines.iter().enumerate() {
                out.raw(if i == 0 { "" } else { "<br>" });
                line(one, out);
            }
            out.raw("</p></details>");
        }
    }
}

fn layers(layers: &Layers, out: &mut Markup) {
    out.raw(r#"<p class="legend">"#);
    for (name, step) in layers.names.iter().zip(draw::STEPS) {
        out.raw("<span")
            .class(step)
            .raw("><i></i>")
            .text(name)
            .raw("</span>");
    }
    out.raw("</p>");
    draw::layers(layers, out);
    draw::axis(&layers.axis(), layers.values.len(), out);
}

fn grid(grid: &Grid, out: &mut Markup) {
    out.raw(r#"<table class="grid"><thead><tr><th></th>"#);
    for (name, has_room) in grid.heads() {
        out.raw(r#"<th scope="col">"#);
        if has_room {
            out.text(name);
        } else {
            out.raw(r#"<span class="vh">"#).text(name).raw("</span>");
        }
        out.raw("</th>");
    }
    out.raw("</tr></thead><tbody>");
    for (name, dots) in &grid.rows {
        out.raw(r#"<tr><th scope="row""#)
            .attr("title", name)
            .raw(">")
            .text(name)
            .raw("</th>");
        for dot in dots {
            match dot {
                Dot::Nothing => out.raw(r#"<td class="self"></td>"#),
                Dot::NoData => out.raw(r#"<td class="not">no data</td>"#),
                // the step stands in the cell for who does not see the colour
                Dot::Amount(amount) => {
                    let step = grid.step(*amount);
                    let class = ["", "g3", "g2", "g1", "g0"]
                        .get(usize::from(step))
                        .unwrap_or(&"g0");
                    out.raw("<td")
                        .class(class)
                        .raw(">")
                        .number(f64::from(step))
                        .raw("</td>")
                }
            };
        }
        out.raw("</tr>");
    }
    out.raw("</tbody></table>");
}

fn thread(posts: &[Post], out: &mut Markup) {
    out.raw(r#"<ol class="talk">"#);
    for post in posts {
        // from the fourth step on a reply stands no further in
        out.raw("<li").class(
            ["", "d1", "d2", "d3", "d4"]
                .get(post.depth)
                .unwrap_or(&"d4"),
        );
        out.raw(if post.here {
            r#" aria-current="true"><p class="sm mu">"#
        } else {
            r#"><p class="sm mu">"#
        });
        line(&post.by, out);
        out.raw(r#"</p><p class="said">"#);
        line(&post.text, out);
        out.raw("</p></li>");
    }
    out.raw("</ol>");
}

fn message(message: &Message, out: &mut Markup) {
    out.raw("<div")
        .class(if message.failed { "msg err" } else { "msg" })
        .raw("><h2>")
        .text(&message.title)
        .raw("</h2>");
    if !message.text.is_empty() {
        out.raw("<p>");
        line(&message.text, out);
        out.raw("</p>");
    }
    if !message.ways.is_empty() {
        out.raw("<ul>");
        for way in &message.ways {
            out.raw("<li>");
            line(way, out);
            out.raw("</li>");
        }
        out.raw("</ul>");
    }
    out.raw("</div>");
}

fn filter(fields: &[Field], out: &mut Markup) {
    out.raw(r#"<form class="filter">"#);
    for field in fields {
        let class = match field {
            Field { name: "order", .. } => "order",
            Field { less: true, .. } => "x",
            _ => "",
        };
        out.raw("<label").class(class).raw(">").text(field.label);
        match &field.input {
            Input::Words(value) => out
                .raw("<input")
                .attr("name", field.name)
                .attr("value", value)
                .raw(">"),
            Input::Long(value) => {
                // a line feed right behind the tag is not a part of the text
                out.raw("<textarea")
                    .attr("name", field.name)
                    .raw(" class=\"code\" rows=\"6\">\n");
                out.plain(value).raw("</textarea>")
            }
            Input::Choice(choices, chosen) => {
                out.raw("<select").attr("name", field.name).raw(">");
                for (i, (value, label)) in choices.iter().enumerate() {
                    out.raw("<option").attr("value", value);
                    out.raw(if i == *chosen { " selected>" } else { ">" })
                        .text(label)
                        .raw("</option>");
                }
                out.raw("</select>")
            }
        };
        out.raw("</label>");
    }
    if fields.iter().any(|field| field.less) {
        out.raw(r#"<input type="checkbox" id="all" class="vh"><label for="all" class="all">All filters</label>"#);
    }
    out.raw("<button>Show</button></form>");
}
