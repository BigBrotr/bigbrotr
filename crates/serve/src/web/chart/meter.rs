//! The meter: the parts of a whole in one line. It is the one meter of the design system, a row of boxes whose widths
//! are classes: one class for each digit of a share in thousandths (`design/study/system/base.css`).

use askama::Template;

use super::{Cell, Frame, Numbers, Row, Tables, nothing};
use crate::web::fmt;
use crate::web::html::Html;

/// What a part of a whole says: its form in the meter and its lens.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Share {
    /// Looked, and it is there: covered, served.
    Yes,
    /// In part, or by its word alone: partly covered, announced.
    Partly,
    /// Looked, and it is not there: absent.
    No,
    /// Did not look: refused, not asked. The hatch.
    Unknown,
}

impl Share {
    fn class(self) -> &'static str {
        match self {
            Share::Yes => "ok",
            Share::Partly => "open",
            Share::No => "none",
            Share::Unknown => "unknown",
        }
    }

    fn lens(self) -> &'static str {
        match self {
            Share::Yes => "full",
            Share::Partly => "half",
            Share::No => "ring",
            Share::Unknown => "dots",
        }
    }
}

/// A part of a meter: `covered`, 1,294.
#[derive(Clone, Copy, Debug)]
pub struct Part {
    pub share: Share,
    pub name: &'static str,
    pub count: u64,
}

/// A part as the templates write it.
struct Drawn {
    share: Share,
    name: &'static str,
    count: String,
    ratio: Html,
    /// `mh-5 mt-8 mu-2`; empty for a part that is zero, which has no box.
    width: String,
}

#[derive(Template)]
#[template(
    source = r#"<div class="meter" role="img" aria-label="{{ what }}"{% if let Some(id) = id %} aria-describedby="nums-{{ id }}"{% endif %}>{% for part in parts %}{% if !part.width.is_empty() %}<i class="{{ part.share.class() }} {{ part.width }}" title="{{ part.name }} {{ part.count }}"></i>{% endif %}{% endfor %}</div>"#,
    ext = "html"
)]
struct Bar<'a> {
    what: &'a str,
    id: Option<&'a str>,
    parts: Vec<Drawn>,
}

#[derive(Template)]
#[template(path = "chart-meter.html")]
struct Figure {
    /// For a wide and for a narrow box.
    wide: Html,
    narrow: Html,
    parts: Vec<Drawn>,
    numbers: Html,
    source: Html,
}

/// The smallest boxes of the two forms of a chart, in pixels.
const WIDE: u64 = 720;
const NARROW: u64 = 236;

/// A meter with its key, its numbers and its source line: two to five parts, which add up to the whole.
pub fn meter(frame: &Frame<'_>, parts: &[Part]) -> Html {
    if parts.iter().all(|part| part.count == 0) {
        return nothing(frame);
    }
    let bar = |box_px| {
        Html::of(&Bar {
            what: frame.what,
            id: Some(frame.id),
            parts: drawn(parts, box_px),
        })
    };
    let rows = drawn(parts, WIDE)
        .into_iter()
        .map(|part| {
            let cells = vec![Cell::Number(part.count), Cell::Share(part.ratio)];
            Row::Values(part.name.to_owned(), cells, String::new())
        })
        .collect();
    Html::of(&Figure {
        wide: bar(WIDE),
        narrow: bar(NARROW),
        parts: drawn(parts, WIDE),
        numbers: Html::of(&Numbers {
            id: frame.id,
            open: frame.tables == Tables::Open,
            head: ["Part", "Count", "Share"].map(ToOwned::to_owned).into(),
            noted: false,
            rows,
        }),
        source: frame.source.clone().into(),
    })
}

/// The line alone, for a place whose words or cells have its numbers beside it. Nothing for a whole of 0.
pub fn meter_bar(what: &str, parts: &[Part]) -> Html {
    if parts.iter().all(|part| part.count == 0) {
        return Html::default();
    }
    Html::of(&Bar {
        what,
        id: None,
        parts: drawn(parts, NARROW),
    })
}

/// The parts for a box of `box_px` pixels.
fn drawn(parts: &[Part], box_px: u64) -> Vec<Drawn> {
    let whole = parts
        .iter()
        .fold(0_u64, |sum, part| sum.saturating_add(part.count));
    parts
        .iter()
        .zip(widths(parts, box_px))
        .map(|(part, width)| Drawn {
            share: part.share,
            name: part.name,
            count: fmt::count(part.count),
            ratio: fmt::share(fmt::ratio(part.count, whole)),
            width: digits(width),
        })
        .collect()
}

/// The thousandths of the width that each part takes. A part that is not zero is at least 10 px wide in a box of
/// `box_px`, so that it can be seen; it takes them from the parts that are wider. The parts stand 1 px apart.
fn widths(parts: &[Part], box_px: u64) -> Vec<u64> {
    let boxes =
        u64::try_from(parts.iter().filter(|part| part.count > 0).count()).unwrap_or(u64::MAX);
    let least = 10_000_u64.div_ceil(box_px.saturating_sub(boxes.saturating_sub(1)).max(1));
    let mut small = vec![false; parts.len()];
    loop {
        let held = small.iter().filter(|s| **s).map(|_| least).sum::<u64>();
        let rest = 1000_u64.saturating_sub(held);
        let free: u128 = parts
            .iter()
            .zip(&small)
            .filter(|(_, s)| !**s)
            .map(|(p, _)| u128::from(p.count))
            .sum();
        // to the nearest thousandth
        let widths: Vec<u64> = parts
            .iter()
            .zip(&small)
            .map(|(part, small)| match (part.count, small) {
                (0, _) => 0,
                (_, true) => least,
                (count, false) => {
                    let share = (u128::from(count) * u128::from(rest) * 2 + free) / (free * 2);
                    u64::try_from(share).unwrap_or(rest)
                }
            })
            .collect();
        let mut settled = true;
        for ((small, width), part) in small.iter_mut().zip(&widths).zip(parts) {
            if part.count > 0 && !*small && *width < least {
                *small = true;
                settled = false;
            }
        }
        if settled {
            return widths;
        }
    }
}

/// The classes of a width: a digit 0 has none.
fn digits(thousandths: u64) -> String {
    if thousandths >= 1000 {
        return "mh-10".to_owned();
    }
    let digits = [
        ("mh", thousandths / 100),
        ("mt", thousandths / 10 % 10),
        ("mu", thousandths % 10),
    ];
    let classes: Vec<String> = digits
        .into_iter()
        .filter(|(_, digit)| *digit > 0)
        .map(|(name, digit)| format!("{name}-{digit}"))
        .collect();
    classes.join(" ")
}
