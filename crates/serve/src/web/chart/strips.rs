//! Strips under each other on one time axis, each with its words beside it, or over it in a narrow box: one drawing of
//! each strip fits every width.

use askama::Template;

use super::axis::Tick;
use super::draw::{Anchor, Pc, Px, Text, width};
use crate::web::html::Html;

/// `rows`: the words of a strip and its drawing. `axis`: the names of the ticks. `below`: what the axis is, and why strips
/// have empty places.
pub(super) fn strips(
    rows: Vec<(Html, Html)>,
    axis: Html,
    (below, empty): (Html, Option<String>),
) -> Html {
    #[derive(Template)]
    #[template(
        source = r#"<div class="strips">{% for (words, svg) in rows %}<div class="strip"><p class="strip-l">{{ words }}</p>{{ svg }}</div>{% endfor %}<div class="strip"><p class="strip-l"></p>{{ axis }}</div></div><p class="chart-x">{{ below }}</p>{% if let Some(words) = empty %}<p class="chart-x">{{ words }}</p>{% endif %}"#,
        ext = "html"
    )]
    struct Strips {
        rows: Vec<(Html, Html)>,
        axis: Html,
        below: Html,
        empty: Option<String>,
    }
    Html::of(&Strips {
        rows,
        axis,
        below,
        empty,
    })
}

/// The names of the ticks, which have room in a box of `smallest` pixels. The words of the chart say the axis to a
/// reader who does not see them.
pub(super) fn names(ticks: &[Tick], smallest: f64) -> Html {
    #[derive(Template)]
    #[template(
        source = r#"<svg class="ch ch-yticks" width="100%" height="16" aria-hidden="true">{% for text in texts %}<text x="{{ text.x }}" y="{{ text.y }}" class="{{ text.class }}"{% if text.anchor == Anchor::Middle %} text-anchor="middle"{% else if text.anchor == Anchor::End %} text-anchor="end"{% endif %}>{% for (_, words) in text.parts %}{{ words }}{% endfor %}</text>{% endfor %}</svg>"#,
        ext = "html"
    )]
    struct Names {
        texts: Vec<Text>,
    }
    let texts = ticks.iter().map(|tick| {
        let parts = vec![("tick", tick.label.clone())];
        let half = width(&parts) / 2.0;
        Text {
            x: Pc(tick.at),
            dx: Px(0.0),
            y: Px(12.0),
            anchor: match tick.at * smallest {
                x if x < half => Anchor::Start,
                x if x > smallest - half => Anchor::End,
                _ => Anchor::Middle,
            },
            class: "tick",
            parts,
        }
    });
    Html::of(&Names {
        texts: texts.collect(),
    })
}
