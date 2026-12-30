//! The meter: the parts of a whole in one line. It is the one meter of the design system, a row of boxes whose widths
//! are classes: one class for each digit of a share in thousandths (`design/study/system/base.css`).

use askama::Template;

use super::draw::portions;
use super::{Cell, Chart, Frame, Head, figure, no_rows, table};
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
    source = r#"<span class="meter" role="img" aria-label="{{ what }}"{% if let Some(id) = id %} aria-describedby="nums-{{ id }}"{% endif %}>{% for part in parts %}{% if !part.width.is_empty() %}<i class="{{ part.share.class() }} {{ part.width }}" title="{{ part.name }} {{ part.count }}"></i>{% endif %}{% endfor %}</span>"#,
    ext = "html"
)]
struct Bar<'a> {
    what: &'a str,
    id: Option<&'a str>,
    parts: Vec<Drawn>,
}

/// The line for a wide and for a narrow box, and its key.
#[derive(Template)]
#[template(path = "chart-meter.html")]
struct Forms {
    wide: Html,
    narrow: Html,
    parts: Vec<Drawn>,
}

/// The smallest boxes of the two forms of a chart, in pixels.
const WIDE: u64 = 720;
const NARROW: u64 = 236;

/// A meter with its key, its numbers and its source line: two to five parts, which add up to the whole.
pub fn meter(frame: &Frame<'_>, parts: &[Part]) -> Chart {
    if parts.iter().all(|part| part.count == 0) {
        return no_rows(frame);
    }
    let bar = |box_px| {
        Html::of(&Bar {
            what: frame.what,
            id: Some(frame.id),
            parts: drawn(parts, box_px),
        })
    };
    let body = Html::of(&Forms {
        wide: bar(WIDE),
        narrow: bar(NARROW),
        parts: drawn(parts, WIDE),
    });
    let head = vec![
        Head::Words("Part".to_owned()),
        Head::Number("Count".to_owned()),
        Head::Number("Share".to_owned()),
    ];
    let rows = drawn(parts, WIDE)
        .into_iter()
        .map(|part| {
            vec![
                Cell::Text(part.name.to_owned()),
                Cell::Number(part.count),
                Cell::Quantity(part.ratio),
            ]
        })
        .collect();
    figure(Html::default(), body, table(frame, head, rows))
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

/// The key of the lines of `meter_bar` in a list: the form of each part with its name.
pub fn meter_key(parts: &[(Share, &str)]) -> Html {
    #[derive(Template)]
    #[template(
        source = r##"<p class="chart-key meter-key">{% for (share, name) in parts %}<span class="kp"><span class="state {{ share.class() }} w"><svg class="sign lens" viewBox="0 0 12 12" width="12" height="12" aria-hidden="true" focusable="false"><use href="#s-lens-{{ share.lens() }}"/></svg>{{ name }}</span></span>{% endfor %}</p>"##,
        ext = "html"
    )]
    struct Key<'a> {
        parts: &'a [(Share, &'a str)],
    }
    Html::of(&Key { parts })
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
/// `box_px`, so that it can be seen. The parts stand 1 px apart.
fn widths(parts: &[Part], box_px: u64) -> Vec<u64> {
    let boxes =
        u64::try_from(parts.iter().filter(|part| part.count > 0).count()).unwrap_or(u64::MAX);
    let least = 10_000_u64.div_ceil(box_px.saturating_sub(boxes.saturating_sub(1)).max(1));
    let parts: Vec<(f64, f64)> = parts
        .iter()
        .map(|part| (fmt::float(part.count), fmt::float(least)))
        .collect();
    let widths = portions(&parts, 1000.0).into_iter();
    widths.map(|width| fmt::whole(width.round())).collect()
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
