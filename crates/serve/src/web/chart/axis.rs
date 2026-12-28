//! The x axis of a chart: periods of one length, in UTC, or buckets.

use super::super::fmt::{self, DAY_MS, To};
use super::super::html::Html;
use super::draw::{Anchor, Drawing, Mark, Pc, Px, Text, width};

const HOUR_MS: i64 = 3_600_000;

/// The periods of a chart, one per value.
#[derive(Clone, Debug)]
pub enum Axis {
    /// Buckets of `step_ms`, under a day, from `from_ms`.
    Time { from_ms: i64, step_ms: i64 },
    /// UTC days, from days since 1970-01-01.
    Days { first: i64 },
    /// Weeks, by their Monday, from days since 1970-01-01.
    Weeks { first: i64 },
    /// Two weeks each, by its first UTC day, from days since 1970-01-01.
    TwoWeeks { first: i64 },
    /// UTC months, from a year and a month from 1 to 12.
    Months { year: i64, month: i64 },
    /// Named buckets, in order. `log`: each is a multiple of the one before, and the chart says "log scale".
    /// `marks`: a bucket and the words over it, as "half by here".
    Buckets {
        names: Vec<String>,
        log: bool,
        marks: Vec<(usize, &'static str)>,
    },
}

/// A tick: its place, its label, a second line, and whether it is the last period.
pub(super) struct Tick {
    pub at: f64,
    pub label: String,
    pub under: Option<String>,
    pub last: bool,
}

/// The centre of period `k` of `n`, as a fraction of the plot.
pub(super) fn centre(k: usize, n: usize) -> f64 {
    (index(k) + 0.5) / index(n.max(1))
}

pub(super) fn index(k: usize) -> f64 {
    u32::try_from(k).map_or(f64::MAX, f64::from)
}

impl Axis {
    /// The full name of period `k`, as the numbers and the titles write it.
    pub(super) fn key(&self, k: usize) -> String {
        let step = i64::try_from(k).unwrap_or(i64::MAX);
        match self {
            Axis::Time { from_ms, step_ms } => {
                let ms = from_ms.saturating_add(step_ms.saturating_mul(step));
                fmt::moment(ms, To::Minute)
            }
            Axis::Days { first } => fmt::day(first.saturating_add(step)),
            Axis::Weeks { first } => fmt::day(first.saturating_add(step.saturating_mul(7))),
            Axis::TwoWeeks { first } => fmt::day(first.saturating_add(step.saturating_mul(14))),
            Axis::Months { year, month } => {
                let months = year
                    .saturating_mul(12)
                    .saturating_add(month - 1)
                    .saturating_add(step);
                format!(
                    "{:04}-{:02}",
                    months.div_euclid(12),
                    months.rem_euclid(12) + 1
                )
            }
            Axis::Buckets { names, .. } => names.get(k).cloned().unwrap_or_default(),
        }
    }

    /// The short name of period `k`, under a tick and beside a value.
    pub(super) fn short(&self, k: usize) -> String {
        let key = self.key(k);
        let step = i64::try_from(k).unwrap_or(i64::MAX);
        match self {
            Axis::Time { .. } => match key.split_once(' ') {
                Some((_, time)) => time.to_owned(),
                None => key,
            },
            Axis::Days { first } => fmt::day_short(first.saturating_add(step)),
            // they go over more than a year, so a day with no year would have two meanings
            Axis::Weeks { first } => {
                let day = first.saturating_add(step.saturating_mul(7));
                format!("{} {}", fmt::day_short(day), fmt::civil(day).0)
            }
            Axis::TwoWeeks { first } => {
                let (year, month, _) = fmt::civil(first.saturating_add(step.saturating_mul(14)));
                format!("{} {year}", fmt::month_short(month))
            }
            Axis::Months { year, month } => {
                let month = month.saturating_add(step);
                let year = year.saturating_add((month - 1).div_euclid(12));
                format!("{} {year}", fmt::month_short(month))
            }
            Axis::Buckets { .. } => key,
        }
    }

    /// Period `k` in the words of a page, "November 2026" and "8 December 2026": what stands under a pointer.
    pub(super) fn said(&self, k: usize) -> String {
        let step = i64::try_from(k).unwrap_or(i64::MAX);
        match self {
            Axis::Time { .. } => format!("{} UTC", self.key(k)),
            Axis::Days { first } => fmt::day_said(first.saturating_add(step)),
            Axis::Weeks { first } => {
                let day = first.saturating_add(step.saturating_mul(7));
                format!("week of {}", fmt::day_said(day))
            }
            Axis::TwoWeeks { .. } => format!("two weeks from {}", self.key(k)),
            Axis::Months { year, month } => fmt::month_said(*year, month.saturating_add(step)),
            Axis::Buckets { .. } => self.key(k),
        }
    }

    /// The words over some of its buckets.
    pub(super) fn marks(&self) -> &[(usize, &'static str)] {
        match self {
            Axis::Buckets { marks, .. } => marks,
            _ => &[],
        }
    }

    /// Its last period is the newest one. The last bucket is only the largest of them.
    pub(super) fn has_newest(&self) -> bool {
        !matches!(self, Axis::Buckets { .. })
    }

    /// The word between a value and the short name of its period: "0.98 at 14:00", "7,900 on 9 Dec".
    pub(super) fn joint(&self) -> &'static str {
        match self {
            Axis::Time { .. } => " at ",
            Axis::Days { .. } => " on ",
            Axis::Weeks { .. } => " from ",
            Axis::TwoWeeks { .. } | Axis::Months { .. } | Axis::Buckets { .. } => " in ",
        }
    }

    /// The head of the first column of the numbers.
    pub(super) fn head(&self, period: &str) -> String {
        match self {
            Axis::Buckets { .. } => period.to_owned(),
            Axis::Weeks { .. } => format!("{period} from (UTC)"),
            _ => format!("{period} (UTC)"),
        }
    }

    /// The words under the drawing, where its ticks do not say what the periods are: the buckets, and the clock of a time
    /// of day.
    pub(super) fn words(&self, period: &str) -> Html {
        match self {
            Axis::Buckets { log: true, .. } => Html::text(&format!("{period}\u{a0}· log scale")),
            Axis::Buckets { .. } => Html::text(period),
            Axis::Time { .. } => Html::text(&self.head(period)),
            Axis::Days { .. }
            | Axis::Weeks { .. }
            | Axis::TwoWeeks { .. }
            | Axis::Months { .. } => Html::default(),
        }
    }

    /// Draws the axis under the plot whose floor is `y`, and gives the drawing its height.
    pub(super) fn draw(&self, drawing: &mut Drawing, n: usize, y: f64) {
        let ticks = self.ticks(n, drawing.plot());
        draw(drawing, ticks, y);
    }

    /// The ticks of `n` periods whose names have room in a plot of `plot` pixels.
    pub(super) fn ticks(&self, n: usize, plot: f64) -> Vec<Tick> {
        let step = plot / index(n.max(1));
        let tick = |k: usize, label: String| Tick {
            at: centre(k, n),
            label,
            under: None,
            last: k + 1 == n,
        };
        // the last period always, and before it each one that `named` gives a label and that leaves the last its room
        let and_last = |room: f64, named: &dyn Fn(usize) -> Option<String>| -> Vec<Tick> {
            (0..n)
                .filter_map(|k| {
                    if k + 1 == n {
                        return Some(tick(k, self.short(k)));
                    }
                    let label = named(k).filter(|_| index(n - 1 - k) * step >= room)?;
                    Some(tick(k, label))
                })
                .collect()
        };
        match self {
            Axis::Time { from_ms, step_ms } => {
                let whole = index(n) * fmt::float(step_ms.unsigned_abs().max(1));
                let hours = [1, 3, 6, 12, 24, 48, 168, 336, 672]
                    .into_iter()
                    .find(|h| fmt::float(h * HOUR_MS.unsigned_abs()) / whole * plot >= 44.0)
                    .unwrap_or(1344);
                let every = i64::try_from(hours).unwrap_or(1) * HOUR_MS;
                let first = from_ms
                    .div_euclid(every)
                    .saturating_add(1)
                    .saturating_mul(every);
                (0..64)
                    .map(|i| first.saturating_add(every * i))
                    .map(|ms| (ms, fmt::float(ms.abs_diff(*from_ms)) / whole))
                    .take_while(|(_, at)| *at <= 1.0)
                    .map(|(ms, at)| {
                        let day = fmt::day(ms.div_euclid(DAY_MS));
                        let day = day.split_once('-').map_or("", |(_, d)| d).to_owned();
                        let (label, under) = if hours >= 24 {
                            (day, None)
                        } else {
                            let midnight = ms.rem_euclid(DAY_MS) == 0;
                            (fmt::clock(ms, To::Minute), midnight.then_some(day))
                        };
                        Tick {
                            at,
                            label,
                            under,
                            last: false,
                        }
                    })
                    .collect()
            }
            Axis::Days { .. } | Axis::Weeks { .. } | Axis::TwoWeeks { .. } => {
                // a week has its year beside its day
                let (room, last) = match self {
                    Axis::Weeks { .. } => (92.0, 80.0),
                    _ => (60.0, 40.0),
                };
                let every = [1, 7, 14, 28, 56, 112]
                    .into_iter()
                    .find(|days| index(*days) * step >= room)
                    .unwrap_or(224);
                and_last(last, &|k| k.is_multiple_of(every).then(|| self.short(k)))
            }
            Axis::Months { year, month } => {
                let of = |k: usize| {
                    let month = month.saturating_add(i64::try_from(k).unwrap_or(i64::MAX)) - 1;
                    (
                        year.saturating_add(month.div_euclid(12)),
                        month.rem_euclid(12) + 1,
                    )
                };
                // each month, or each second, third or sixth one, with its year under the first of them and under a
                // January; where these have no room, the years alone
                let every = [1, 2, 3, 6]
                    .into_iter()
                    .find(|m| fmt::float(*m) * step >= 36.0);
                let mut years = 0;
                let ticks = (0..n).filter_map(|k| {
                    let (year, month) = of(k);
                    let Some(every) = every else {
                        return (month == 1).then(|| tick(k, year.to_string()));
                    };
                    let is_named = (month - 1) % i64::try_from(every).unwrap_or(1) == 0;
                    is_named.then(|| {
                        let is_new = years != year;
                        years = year;
                        Tick {
                            under: is_new.then(|| year.to_string()),
                            ..tick(k, fmt::month_short(month).to_owned())
                        }
                    })
                });
                ticks.collect()
            }
            Axis::Buckets { names, .. } => {
                let widest = names
                    .iter()
                    .map(|name| width(&[("tick", name.clone())]))
                    .fold(0.0, f64::max);
                let every = (1..=n.max(1))
                    .find(|k| index(*k) * step >= widest + 8.0)
                    .unwrap_or(n.max(1));
                (0..n)
                    .filter(|k| k.is_multiple_of(every))
                    .map(|k| tick(k, self.short(k)))
                    .collect()
            }
        }
    }
}

/// Draws the ticks of an axis under the plot whose floor is `y`, and gives the drawing its height.
pub(super) fn draw(drawing: &mut Drawing, ticks: Vec<Tick>, y: f64) {
    let base = y + 0.5;
    let mut lines = false;
    for tick in ticks {
        let label = [("tick", tick.label)];
        let half = width(&label) / 2.0;
        let anchor = if tick.at * drawing.plot() + drawing.left < half {
            Anchor::Start
        } else if (1.0 - tick.at) * drawing.plot() + drawing.right < half {
            Anchor::End
        } else {
            Anchor::Middle
        };
        let at = Pc(tick.at);
        drawing.marks.push(Mark::Vertical {
            x: at,
            y0: Px(base),
            y1: Px(base + 4.0),
            class: "axis",
        });
        let class = if tick.last { "tick sub" } else { "tick" };
        drawing.write(Text {
            x: at,
            dx: Px(0.0),
            y: Px(base + 16.0),
            anchor,
            class,
            parts: label.into(),
        });
        if let Some(under) = tick.under {
            lines = true;
            drawing.write(Text {
                x: at,
                dx: Px(0.0),
                y: Px(base + 30.0),
                anchor,
                class: "tick sub",
                parts: vec![("tick", under)],
            });
        }
    }
    drawing.height = Px(base + if lines { 36.0 } else { 22.0 });
}
