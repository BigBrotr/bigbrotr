//! Prints a page for a terminal: one function for each part, in the columns of the `Screen`. A section that is `asked`
//! prints only when its id is given; the last line names these. What only a browser can use (filters, tabs, links to go
//! on) is not printed: in a terminal they are the options of the command.

pub use crate::ink::Screen;
use crate::ink::{Paint, Piece};
use crate::page::{
    AsOf, Bit, Cell, Column, Dot, Fact, Grid, Layers, Line, Look, Message, Order, Page, Part, Post,
    Role, Rows, Section, Series, Sign, Table, Text, Where, whole,
};
use crate::say;

/// The columns of the names of a ledger.
const NAMES: usize = 28;
/// The rows of a table, the lines of a text and the rows of the field that print without `--all`.
const ROWS: usize = 12;
const LINES: usize = 24;
const FIELD_ROWS: usize = 4;
/// The squares in a row of the field, as on a page of the usual size.
const FIELD: usize = 72;
const GAP: usize = 2;

/// The rows of the section `id` of `page` without their heads: they go on under those that were printed before.
pub fn rows(page: &Page, screen: &Screen, id: &str) -> String {
    let mut out = Out {
        screen,
        text: String::new(),
        heads: false,
    };
    let sections = page.sections().filter(|section| section.id == id);
    for part in sections.flat_map(|section| &section.parts) {
        if let Part::Table(table) = part {
            out.table(table);
        }
    }
    out.text
}

/// The screen of `page`, or its section `only`; `None` when the page has no such section.
pub fn page(page: &Page, screen: &Screen, only: Option<&str>) -> Option<String> {
    let mut out = Out {
        screen,
        text: String::new(),
        heads: true,
    };
    out.flow(vec![], out.line(&page.title, Paint::Accent));
    let about = out.line(&page.about, Paint::Muted);
    out.flow(vec![], about);
    if page.as_of != AsOf::Now {
        out.say(&page.as_of.words(), Paint::Muted);
    }
    let sections = || page.sections();
    if let Some(id) = only {
        out.section(sections().find(|section| section.id == id)?);
        return Some(out.text);
    }
    sections()
        .filter(|section| !section.asked)
        .for_each(|section| out.section(section));
    out.blank();
    let options = |rows: &Rows, last: &[&str]| {
        let asked = rows.iter().flatten().filter(|section| section.asked);
        let ids = asked.map(|section| section.id).chain(last.iter().copied());
        let ids: Vec<String> = ids.map(|id| format!("--{id}")).collect();
        vec![screen.piece(&ids.join(" · "), Paint::Ink)]
    };
    let first = [("more", options(&page.rows, &["json"]))];
    let groups = page.groups.iter();
    let lines = first
        .into_iter()
        .chain(groups.map(|group| (group.name, options(&group.rows, &[]))));
    let wide = page.groups.iter().map(|group| group.name.len()).max();
    let wide = wide.unwrap_or(0).max("more".len()) + GAP + 1;
    for (name, options) in lines {
        out.flow(
            vec![screen.piece(&format!("{name:wide$}"), Paint::Muted)],
            options,
        );
    }
    Some(out.text)
}

struct Out<'s> {
    screen: &'s Screen,
    text: String,
    /// Whether a table has the names of its columns.
    heads: bool,
}

impl Out<'_> {
    fn line(&self, line: &Line, paint: Paint) -> Vec<Piece> {
        line.iter().flat_map(|bit| self.bit(bit, paint)).collect()
    }

    fn bit(&self, bit: &Bit, paint: Paint) -> Vec<Piece> {
        let paint = match bit.look {
            Look::Plain | Look::Strong | Look::Code => paint,
            Look::Quiet | Look::Below => Paint::Muted,
            Look::Care => Paint::Care,
            Look::Way => return Vec::new(),
            Look::Sign(sign) => {
                return vec![
                    self.sign(sign),
                    self.screen.piece(&format!(" {}", bit.text), paint),
                ];
            }
        };
        vec![self.screen.piece(&bit.text, paint)]
    }

    fn sign(&self, sign: Sign) -> Piece {
        let paint = match sign {
            Sign::Yes | Sign::Part | Sign::Was => Paint::Accent,
            Sign::Refuses | Sign::Error | Sign::NoAnswer => Paint::Care,
            Sign::No | Sign::Unknown => Paint::Muted,
        };
        self.screen.piece(glyph(sign), paint)
    }

    /// Ends a line; no space stands at its end.
    fn end(&mut self, mut pieces: Vec<Piece>) {
        while pieces.last().is_some_and(Piece::is_blank) {
            pieces.pop();
        }
        let last = pieces.pop().map(|piece| piece.trimmed());
        pieces.extend(last);
        pieces
            .iter()
            .for_each(|piece| piece.write(self.screen, &mut self.text));
        self.text.push('\n');
    }

    /// One empty line, never two.
    fn blank(&mut self) {
        if !self.text.is_empty() && !self.text.ends_with("\n\n") {
            self.text.push('\n');
        }
    }

    fn say(&mut self, words: &str, paint: Paint) {
        self.flow(vec![], vec![self.screen.piece(words, paint)]);
    }

    /// `head`, and beside it the words of `line`, in as many lines as they need.
    fn flow(&mut self, head: Vec<Piece>, line: Vec<Piece>) {
        let left: usize = head.iter().map(Piece::width).sum();
        let room = self.screen.width.saturating_sub(left).max(1);
        let margin = self.screen.piece(&" ".repeat(left), Paint::Ink);
        let mut is_open = !head.is_empty();
        let (mut row, mut used) = (head, 0);
        for word in line.iter().flat_map(Piece::words) {
            let wide = word.trimmed().width();
            // an id that only a whole line can hold has one, so that it can be copied
            if wide > room && wide <= self.screen.width {
                self.end(std::mem::replace(&mut row, vec![margin.clone()]));
                self.end(vec![word]);
                (is_open, used) = (false, 0);
                continue;
            }
            for word in if wide > room {
                word.chunks(room)
            } else {
                vec![word]
            } {
                if used > 0 && used + word.trimmed().width() > room {
                    self.end(std::mem::replace(&mut row, vec![margin.clone()]));
                    used = 0;
                }
                used += word.width();
                row.push(word);
            }
        }
        if is_open || used > 0 {
            self.end(row);
        }
    }

    fn section(&mut self, section: &Section) {
        self.blank();
        if !section.name.is_empty() {
            let name = self
                .screen
                .piece(&format!("{} ", section.name), Paint::Accent);
            let count = self
                .screen
                .piece(&format!("{}  ", section.count), Paint::Muted);
            let note = self.line(&section.note, Paint::Muted);
            self.flow(vec![], [vec![name, count], note].concat());
        }
        for part in &section.parts {
            // a part that is of a browser only leaves no empty line behind
            self.part(part);
            if part.has_gap() {
                let gap = self.bit(&crate::page::gap(), Paint::Muted);
                self.flow(vec![], gap);
            }
            self.blank();
        }
    }

    fn part(&mut self, part: &Part) {
        match part {
            Part::Text(text) => self.prose(text),
            Part::Where(places) => self.places(places),
            Part::Facts(facts) => facts.iter().for_each(|fact| self.fact(fact)),
            Part::Table(table) => self.table(table),
            Part::Chart(series) => self.chart(series),
            Part::Layers(layers) => self.layers(layers),
            Part::Grid(grid) => self.grid(grid),
            Part::Thread(posts) => posts.iter().for_each(|post| self.post(post)),
            Part::Message(message) => self.message(message),
            Part::Line(line) => self.flow(vec![], self.line(line, Paint::Ink)),
            Part::Title(title) => self.say(title, Paint::Accent),
            Part::Ways(_) | Part::Tabs(_) | Part::Filter(_) | Part::Search(_) | Part::Login => {}
        }
    }

    fn prose(&mut self, text: &Text) {
        let (Text::Prose(text) | Text::Code(text)) = text;
        let mut whole_text = Out {
            screen: self.screen,
            text: String::new(),
            heads: self.heads,
        };
        // so many characters fill more lines than are shown
        let most = if self.screen.all {
            usize::MAX
        } else {
            (LINES + 1) * self.screen.width
        };
        let start: String = text.chars().take(most).collect();
        for line in start.lines() {
            whole_text.flow(
                vec![self.screen.piece("", Paint::Ink)],
                vec![self.screen.piece(line, Paint::Ink)],
            );
        }
        let mut lines = whole_text.text.split_inclusive('\n');
        if self.screen.all {
            self.text.extend(lines);
            return;
        }
        self.text.extend(lines.by_ref().take(LINES));
        if lines.next().is_some() {
            let length = say::count(whole(text.chars().count()));
            self.say(
                &format!("the first {LINES} lines of {length} characters; --all"),
                Paint::Muted,
            );
        }
    }

    fn places(&mut self, places: &Where) {
        let (mut row, mut used) = (Vec::new(), 0);
        for (state, count) in places.counted() {
            let Look::Sign(sign) = state.look else {
                continue;
            };
            let words = self
                .screen
                .piece(&format!(" {count} {}   ", state.text), Paint::Ink);
            let width = 1 + words.width();
            if used + width > self.screen.width + 3 {
                self.end(std::mem::take(&mut row));
                used = 0;
            }
            used += width;
            row.extend([self.sign(sign), words]);
        }
        self.end(row);
        self.blank();
        let rows = if self.screen.all {
            usize::MAX
        } else {
            FIELD_ROWS
        };
        let columns = FIELD.min(self.screen.width).max(1);
        for row in places.relays.chunks(columns).take(rows) {
            let signs = row.iter().map(|sign| self.sign(*sign)).collect();
            self.end(signs);
        }
        let (shown, total) = (columns.saturating_mul(rows), places.relays.len());
        if shown < total {
            let (shown, total) = (say::count(whole(shown)), say::count(whole(total)));
            self.say(
                &format!("the first {shown} of {total} relays; --all"),
                Paint::Muted,
            );
        }
    }

    fn fact(&mut self, fact: &Fact) {
        let name = self.screen.piece(
            &format!("{:<NAMES$}", format!("{}  ", fact.name)),
            Paint::Muted,
        );
        let mut value = self.cell(&fact.value);
        if !fact.more.is_empty() {
            value.push(self.screen.piece("  ", Paint::Ink));
            value.extend(self.line(&fact.more, Paint::Muted));
        }
        self.flow(vec![name], value);
    }

    fn cell(&self, cell: &Cell) -> Vec<Piece> {
        match cell {
            Cell::Line(line) => self.line(line, Paint::Ink),
            Cell::Bar(part) => {
                // a small part has one sign, and none has none
                let most = if *part > 0.0 {
                    (20.0 * part).max(1.0)
                } else {
                    0.0
                };
                let signs = (1..=20_u8).filter(|i| f64::from(*i) <= most);
                vec![self.screen.piece(&"■".repeat(signs.count()), Paint::Ink)]
            }
            Cell::Signs(signs) => squeeze(signs, 15, worst)
                .iter()
                .map(|s| self.sign(*s))
                .collect(),
            Cell::Series(series) => vec![self.screen.piece(&spark(&series.values, 24), Paint::Ink)],
            Cell::Fold(..) => vec![],
        }
    }

    fn table(&mut self, table: &Table) {
        let shown = if self.screen.all {
            table.rows.len()
        } else {
            ROWS.min(table.rows.len())
        };
        let rows = || table.rows.iter().take(shown);
        let cells = |i: usize| {
            rows()
                .filter_map(move |row| row.get(i))
                .map(|cell| self.cell(cell))
        };
        let heads = |i: usize, column: &Column| {
            let head = match self.heads {
                true => head(column, table.time(i)),
                false => String::new(),
            };
            self.screen.piece(&head, Paint::Muted)
        };
        let indexed = table.columns.iter().enumerate();
        let mut columns: Vec<Shown> = indexed
            .filter(|(_, column)| column.role != Role::Fold)
            .map(|(i, column)| {
                let (head, cells) = (heads(i, column), cells(i).collect::<Vec<_>>());
                let widths = cells.iter().map(|cell| cell.iter().map(Piece::width).sum());
                let width = widths.chain([head.width()]).max().unwrap_or(0);
                Shown {
                    role: column.role,
                    orders: column.order.is_some(),
                    right: column.right,
                    head,
                    cells,
                    width,
                }
            })
            .collect();
        fit(&mut columns, self.screen.width);
        if columns.iter().any(|column| !column.head.is_blank()) {
            let heads = columns
                .iter()
                .map(|column| column.row(vec![column.head.clone()], self.screen));
            self.end(heads.flatten().collect());
        }
        for i in 0..shown {
            let cells = columns
                .iter()
                .filter_map(|c| Some(c.row(c.cells.get(i)?.clone(), self.screen)));
            self.end(cells.flatten().collect());
        }
        let (first, total) = table
            .pages
            .as_ref()
            .map_or((1, whole(table.rows.len()).into()), |p| (p.first, p.total));
        let last = first + whole(shown).saturating_sub(1);
        if total.n.is_none_or(|n| last < n) {
            let [first, last] = [first, last].map(say::count);
            let of = total.words().map(|total| format!(" of {total}"));
            self.blank();
            self.say(
                &format!("{first} to {last}{}; --all", of.unwrap_or_default()),
                Paint::Muted,
            );
        }
    }

    fn chart(&mut self, series: &Series) {
        self.say(&spark(&series.values, 72), Paint::Ink);
        self.say(&axis(&series.axis(), series.values.len(), 72), Paint::Muted);
        self.say(
            &format!("most {}", say::amount(series.most(), series.unit)),
            Paint::Muted,
        );
    }

    fn layers(&mut self, layers: &Layers) {
        let shares = layers.shares();
        for (i, name) in layers.names.iter().enumerate() {
            let part: Vec<Option<f64>> =
                shares.iter().map(|s| s.as_ref()?.get(i).copied()).collect();
            let last = part
                .iter()
                .rev()
                .find_map(|share| *share)
                .map_or(String::new(), say::share);
            let words = format!("{last:>8}  {}", spark(&part, 48));
            let name = self.screen.piece(&format!("{name:<20}"), Paint::Ink);
            self.flow(vec![name], vec![self.screen.piece(&words, Paint::Ink)]);
        }
        let words = axis(&layers.axis(), layers.values.len(), 48);
        self.say(&format!("{:30}{words}", ""), Paint::Muted);
    }

    fn grid(&mut self, grid: &Grid) {
        let names = grid.rows.iter().map(|(name, _)| name.chars().count());
        let left = names.max().unwrap_or(0).min(20) + 1;
        for (name, dots) in &grid.rows {
            let name = self.screen.piece(&format!("{name:<left$}"), Paint::Ink);
            let mut row = name.chunks(left);
            row.truncate(1);
            for dot in dots {
                let sign = match dot {
                    Dot::Nothing => " ",
                    Dot::NoData => "░",
                    Dot::Amount(amount) => ["·", "▁", "▂", "▄", "▆"]
                        .get(usize::from(grid.step(*amount)))
                        .unwrap_or(&"▆"),
                };
                row.push(self.screen.piece(sign, Paint::Ink));
            }
            self.end(row);
        }
        let heads = grid
            .heads()
            .enumerate()
            .filter(|(_, (_, has_room))| *has_room);
        let heads: Vec<_> = heads.map(|(i, (name, _))| (i, name.to_owned())).collect();
        let words = axis(&heads, grid.columns.len(), grid.columns.len());
        self.say(&format!("{:left$}{words}", ""), Paint::Muted);
    }

    fn post(&mut self, post: &Post) {
        // as on the page, from the fourth step on a reply stands no further in
        let margin = self
            .screen
            .piece(&"  ".repeat(post.depth.min(4)), Paint::Ink);
        let sign = self
            .screen
            .piece(if post.here { "■ " } else { "  " }, Paint::Accent);
        let space = self.screen.piece("  ", Paint::Ink);
        self.flow(
            vec![margin.clone(), sign],
            self.line(&post.by, Paint::Muted),
        );
        self.flow(vec![margin, space], self.line(&post.text, Paint::Ink));
    }

    fn message(&mut self, message: &Message) {
        self.say(
            &message.title,
            if message.failed {
                Paint::Care
            } else {
                Paint::Accent
            },
        );
        for line in [&message.text].into_iter().chain(&message.ways) {
            let line = self.line(line, Paint::Ink);
            self.flow(vec![], line);
        }
    }
}

/// A column as it prints.
struct Shown {
    role: Role,
    /// The rows stand by it, so it stays.
    orders: bool,
    right: bool,
    head: Piece,
    cells: Vec<Vec<Piece>>,
    width: usize,
}

impl Shown {
    /// One cell in the width of the column, and the space behind it.
    fn row(&self, cell: Vec<Piece>, screen: &Screen) -> Vec<Piece> {
        let space = |n: usize| screen.piece(&" ".repeat(n), Paint::Ink);
        let width: usize = cell.iter().map(Piece::width).sum();
        if width <= self.width {
            let free = self.width - width;
            let (before, behind) = if self.right { (free, 0) } else { (0, free) };
            return [vec![space(before)], cell, vec![space(behind + GAP)]].concat();
        }
        let mut room = self.width.saturating_sub(1);
        let mut out = Vec::new();
        for piece in cell {
            if room == 0 {
                break;
            }
            let start = piece.chunks(room).into_iter().next();
            let used = start.as_ref().map_or(0, Piece::width);
            out.extend(start);
            room = room.saturating_sub(used);
        }
        [
            out,
            vec![screen.piece("…", Paint::Muted), space(room + GAP)],
        ]
        .concat()
    }
}

/// Makes the columns fit `width`: the lesser ones go, then the widest name or text is cut, but not below `LEAST`; when
/// that is not enough, the last column goes first. The first one stays, and the one that the rows stand by.
fn fit(columns: &mut Vec<Shown>, width: usize) {
    const LEAST: usize = 16;
    while columns.len() > 1 {
        let needed: usize = columns.iter().map(|c| c.width + GAP).sum();
        let over = needed.saturating_sub(GAP + width);
        if over == 0 {
            return;
        }
        if let Some(less) = columns
            .iter()
            .rposition(|c| c.role == Role::Less && !c.orders)
        {
            columns.remove(less);
            continue;
        }
        let is_text = |c: &&mut Shown| matches!(c.role, Role::Name | Role::Words | Role::Text);
        let widest = columns.iter_mut().filter(is_text).max_by_key(|c| c.width);
        if let Some(text) = widest.filter(|c| c.width >= LEAST + over) {
            text.width -= over;
            return;
        }
        let Some(last) = columns.iter().skip(1).rposition(|c| !c.orders) else {
            break;
        };
        columns.remove(last + 1);
    }
    columns
        .iter_mut()
        .for_each(|c| c.width = c.width.min(width));
}

fn head(column: &Column, time: Option<&Series>) -> String {
    let order = match column.order {
        Some(Order::Up) => " ↑",
        Some(Order::Down) => " ↓",
        None => "",
    };
    match time {
        Some(series) => axis(&series.axis(), series.values.len(), 24),
        None => format!("{}{order}", column.name.text),
    }
}

fn glyph(sign: Sign) -> &'static str {
    match sign {
        Sign::Yes => "■",
        Sign::Part => "▄",
        Sign::Was => "□",
        Sign::Refuses => "≡",
        Sign::No => "·",
        Sign::Error => "×",
        Sign::NoAnswer => "─",
        Sign::Unknown => "░",
    }
}

/// `items` as at most `most` ones, each made from some neighbours.
fn squeeze<T: Clone, U>(items: &[T], most: usize, one: impl Fn(&[T]) -> U) -> Vec<U> {
    let n = items.len().min(most);
    let part = |i: usize| items.get(i * items.len() / n..(i + 1) * items.len() / n);
    (0..n).filter_map(part).map(one).collect()
}

/// The worst sign of some days; a day without data says nothing beside one that has some.
fn worst(signs: &[Sign]) -> Sign {
    let known = signs.iter().filter(|sign| **sign != Sign::Unknown);
    known.max().copied().unwrap_or(Sign::Unknown)
}

/// `▁▂▄▆`, `░` for a time that has a gap.
fn spark(values: &[Option<f64>], most: usize) -> String {
    let highest = values
        .iter()
        .flatten()
        .fold(f64::MIN_POSITIVE, |a, b| a.max(*b));
    let average = |part: &[Option<f64>]| {
        let known: Option<Vec<f64>> = part.iter().copied().collect();
        known.map(|known| known.iter().sum::<f64>() / crate::draw::real(known.len()))
    };
    let sign = |value: Option<f64>| {
        let Some(value) = value else { return "░" };
        let step = (1..6_u8)
            .filter(|i| 6.0 * value / highest >= f64::from(*i))
            .count();
        ["▁", "▂", "▃", "▄", "▅", "▆"].get(step).unwrap_or(&"▆")
    };
    squeeze(values, most, average)
        .into_iter()
        .map(sign)
        .collect()
}

/// The words of an axis of `len` steps above or below `signs` signs; one that has no room is left out.
fn axis(words: &[(usize, String)], len: usize, signs: usize) -> String {
    let mut out = String::new();
    for (i, word) in words {
        let end = out.chars().count();
        // the last one ends with the signs
        let at = (i * signs.min(len) / len.max(1)).min(signs.saturating_sub(word.chars().count()));
        if end == 0 || at > end {
            out.push_str(&" ".repeat(at - end));
            out.push_str(word);
        }
    }
    out
}
