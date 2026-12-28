//! The texts of the questions on what the relays give and keep (docs/spec/statistics.md#v08), of their reach, and of how
//! many there are and what they have in common.

use std::collections::BTreeSet;

use bigbrotr_core::doc::{
    ArrivalSpread, ArrivalSpreadDoc, ArrivalSpreadItem, AuthorCell, CensusFact, CensusScope,
    DeletionCompliance, DeletionComplianceDoc, DeletionComplianceItem, Explanation, KBand,
    MissingWord, NoHolderLeft, NoHolderLeftDoc, NoHolderLeftItem, OneGroup, OneGroupDoc,
    OneGroupItem, RelayCensus, RelayCensusDoc, RelayReach, RelayReachDoc, SelectiveAbsence,
    SelectiveAbsenceDoc, SelectiveAbsenceItem, SpotCheckCounts, SpotChecks, SpotChecksDoc,
    SpreadBucket, StatedLimit,
};

use super::super::form::{Columns, DASH, Listing, count, or_dash, percent, span, thousands, word};
use super::super::inert::{inert, inert_line};
use super::{
    Answer, Covered, Fact, Frame, PLAIN, Paged, length, months, no_rows, not_recorded, share, some,
    table, why,
};
use crate::cli::Style;

/// The authors that a terminal names under one relay and kind.
const AUTHORS: usize = 3;

/// The row of a month that is not recorded: the month, and no number in each of the other `columns`.
fn no_numbers(month: &str, columns: usize) -> Vec<String> {
    let dashes = std::iter::repeat_n(DASH.to_owned(), columns);
    std::iter::once(inert_line(month)).chain(dashes).collect()
}

/// The fact that names the months with no number.
fn months_without<'a>(months: impl Iterator<Item = &'a String>) -> Option<Fact> {
    let mut months: Vec<String> = months.cloned().collect();
    months.dedup();
    not_recorded(&months)
}

/// Why the arrival spread has no row before the insert day `day`.
pub(super) fn first_rows(day: &str) -> String {
    format!(
        "not yet: an event has 7 days to arrive, so the first rows are those of insert day {}",
        inert_line(day)
    )
}

impl Answer for ArrivalSpreadDoc {
    fn frame(&self) -> Frame<'_> {
        frame!(self, &[])
    }

    fn none(&self) -> String {
        match (why(&self.missing, "items"), &self.first_day) {
            (Some(MissingWord::NotYet), Some(day)) => first_rows(day),
            _ => no_rows(&self.missing),
        }
    }

    fn facts(&self, style: &Style) -> Vec<Fact> {
        let items = || self.items.iter().flat_map(|items| items.iter());
        let mut facts = Vec::new();
        // The whole distribution of one month, kind and band; of more of them `--json` has it.
        let counted: Vec<&ArrivalSpread> = items().filter_map(spread).collect();
        if let [only] = counted[..] {
            let bucket = |b: &bigbrotr_core::doc::SpreadEvents| {
                format!("{}: {}", under(style, b.bounds), count(style, b.events))
            };
            facts.extend(some("spread", only.buckets.iter().map(bucket).collect()));
        }
        facts.extend(months_without(items().filter_map(|i| match i {
            ArrivalSpreadItem::NotRecorded(i) => Some(&i.month),
            ArrivalSpreadItem::Counted(_) => None,
        })));
        facts
    }
}

fn spread(item: &ArrivalSpreadItem) -> Option<&ArrivalSpread> {
    match item {
        ArrivalSpreadItem::Counted(item) => Some(item),
        ArrivalSpreadItem::NotRecorded(_) => None,
    }
}

/// The end of a bucket: each of its spreads is under it.
fn under(style: &Style, bucket: SpreadBucket) -> String {
    let to = length(style, bucket.to_ms);
    if style.tty { format!("< {to}") } else { to }
}

/// The numbers of relays of a band.
fn relays(style: &Style, band: KBand) -> String {
    let least = u8::from(band);
    if !style.tty {
        return least.to_string();
    }
    let next = KBand::ALL.into_iter().map(u8::from).find(|b| *b > least);
    match next.map(|next| next - 1) {
        None => format!("{least}+"),
        Some(most) if most == least => least.to_string(),
        Some(most) => format!("{least}-{most}"),
    }
}

impl Paged for ArrivalSpreadDoc {
    fn next(&self) -> Option<&String> {
        self.page.next.as_ref()
    }

    fn rows(&self, s: &mut String, style: &Style, listing: &mut Listing) {
        let row = |i: &ArrivalSpreadItem| match i {
            ArrivalSpreadItem::NotRecorded(i) => no_numbers(&i.month, 6),
            ArrivalSpreadItem::Counted(i) => vec![
                inert_line(&i.month),
                i.kind.to_string(),
                relays(style, i.k_band),
                count(style, i.events),
                under(style, i.p50_ms),
                under(style, i.p95_ms),
                under(style, i.max_ms),
            ],
        };
        let items = self.items.iter().flat_map(|items| items.iter());
        let rows: Vec<Vec<String>> = items.map(row).collect();
        let columns = Columns {
            header: &[
                "MONTH", "KIND", "RELAYS", "EVENTS", "HALF IN", "95 % IN", "ALL IN",
            ],
            right: &[1, 2, 3, 4, 5, 6],
            ..PLAIN
        };
        table(s, style, &columns, &rows, listing);
    }
}

impl Answer for SpotChecksDoc {
    fn frame(&self) -> Frame<'_> {
        frame!(self, &[])
    }

    fn facts(&self, _style: &Style) -> Vec<Fact> {
        Vec::new()
    }
}

/// What stands for a share of too few answers.
fn fewer(least: u64, what: &str) -> String {
    match least {
        0 | 1 => format!("no {what}"),
        least => format!("fewer than {} {what}s", thousands(least)),
    }
}

/// The answers for one group of ids on a terminal: `part` of the classified ones, with its share, or both counts and why
/// there is no share.
fn answers(
    of: &str,
    counts: &SpotCheckCounts,
    (part, verb): (u64, &str),
    share: Option<f64>,
    least: u64,
) -> String {
    let (served, not_served) = (counts.served, counts.not_served);
    let text = match share {
        Some(share) => format!(
            "{} of {} {verb} ({})",
            thousands(part),
            thousands(served.saturating_add(not_served)),
            percent(share)
        ),
        None => format!(
            "{}: {} served, {} not served",
            fewer(least, "answer"),
            thousands(served),
            thousands(not_served)
        ),
    };
    let not_checkable = thousands(counts.not_checkable);
    format!("{of}: {text}; {not_checkable} not checkable")
}

impl Paged for SpotChecksDoc {
    fn next(&self) -> Option<&String> {
        self.page.next.as_ref()
    }

    fn rows(&self, s: &mut String, style: &Style, listing: &mut Listing) {
        let least = self.params.min_answers;
        let row = |i: &SpotChecks| {
            let (a, c) = (&i.announced, &i.claimed_absent);
            let mut row = vec![inert_line(&i.month), inert(&i.relay)];
            if style.tty {
                let not_served = (a.counts.not_served, "not served");
                let served = (c.counts.served, "served");
                row.extend([
                    answers(
                        "announced",
                        &a.counts,
                        not_served,
                        a.not_served_share,
                        least,
                    ),
                    answers(
                        "said to be absent",
                        &c.counts,
                        served,
                        c.served_share,
                        least,
                    ),
                ]);
                return row;
            }
            for (counts, share) in [(a.counts, a.not_served_share), (c.counts, c.served_share)] {
                row.extend([
                    counts.served.to_string(),
                    counts.not_served.to_string(),
                    counts.not_checkable.to_string(),
                    share.map_or_else(|| fewer(least, "answer"), |share| share.to_string()),
                ]);
            }
            row
        };
        let items = self.items.iter().flat_map(|items| items.iter());
        let rows: Vec<Vec<String>> = items.map(row).collect();
        let columns = Columns {
            header: &["MONTH", "RELAY"],
            cut: Some(1),
            ..PLAIN
        };
        table(s, style, &columns, &rows, listing);
    }
}

impl Answer for DeletionComplianceDoc {
    fn frame(&self) -> Frame<'_> {
        frame!(self, &self.kept)
    }

    fn facts(&self, _style: &Style) -> Vec<Fact> {
        let items = || self.items.iter().flat_map(|items| items.iter());
        let not_asked = |i: &DeletionComplianceItem| match i {
            DeletionComplianceItem::Counted(i) => i.still_served.is_none(),
            DeletionComplianceItem::NotRecorded(_) => false,
        };
        let mut facts = Vec::new();
        if items().any(not_asked) {
            let what = "still served, where it has a dash";
            let why = MissingWord::NotMeasured.label();
            facts.push(("missing".into(), vec![format!("{what}: {why}")]));
        }
        facts.extend(months_without(items().filter_map(|i| match i {
            DeletionComplianceItem::NotRecorded(i) => Some(&i.month),
            DeletionComplianceItem::Counted(_) => None,
        })));
        facts
    }
}

impl Paged for DeletionComplianceDoc {
    fn next(&self) -> Option<&String> {
        self.page.next.as_ref()
    }

    fn rows(&self, s: &mut String, style: &Style, listing: &mut Listing) {
        let counted = |i: &DeletionCompliance| {
            vec![
                inert_line(&i.month),
                i.kind.to_string(),
                count(style, i.told),
                or_dash(i.still_served, |n| count(style, n)),
                count(style, i.still_announced),
                count(style, i.removed),
                count(style, i.unknown),
                inert(&i.relay),
            ]
        };
        let row = |i: &DeletionComplianceItem| match i {
            DeletionComplianceItem::Counted(i) => counted(i),
            DeletionComplianceItem::NotRecorded(i) => by_relay(no_numbers(&i.month, 7), style),
        };
        let items = self.items.iter().flat_map(|items| items.iter());
        let rows: Vec<Vec<String>> = items.map(row).collect();
        let columns = Columns {
            header: &[
                "MONTH",
                "KIND",
                "TOLD",
                "STILL SERVED",
                "STILL ANNOUNCED",
                "REMOVED",
                "UNKNOWN",
            ],
            right: &[1, 2, 3, 4, 5, 6],
            ..PLAIN
        };
        table(s, style, &columns, &rows, listing);
    }
}

/// The row of a month with no number in a table whose relay stands under the numbers on a terminal: no line for it.
fn by_relay(mut row: Vec<String>, style: &Style) -> Vec<String> {
    if style.tty {
        row.pop();
    }
    row
}

impl Answer for NoHolderLeftDoc {
    fn frame(&self) -> Frame<'_> {
        frame!(self, &self.kept)
    }

    fn facts(&self, _style: &Style) -> Vec<Fact> {
        let items = self.items.iter().flat_map(|items| items.iter());
        let months = months_without(items.filter_map(|i| match i {
            NoHolderLeftItem::NotRecorded(i) => Some(&i.month),
            NoHolderLeftItem::Counted(_) => None,
        }));
        let holders = "the relays seen with it here: others may still have it";
        let holders = ("holders".to_owned(), vec![holders.to_owned()]);
        [holders].into_iter().chain(months).collect()
    }
}

impl Paged for NoHolderLeftDoc {
    fn next(&self) -> Option<&String> {
        self.page.next.as_ref()
    }

    fn rows(&self, s: &mut String, style: &Style, listing: &mut Listing) {
        let counted = |i: &NoHolderLeft| {
            let mut row = vec![inert_line(&i.month), i.kind.to_string()];
            let counts = [i.events, i.none_left, i.caused, i.not_audited];
            row.extend(counts.map(|n| count(style, n)));
            row
        };
        let row = |i: &NoHolderLeftItem| match i {
            NoHolderLeftItem::Counted(i) => counted(i),
            NoHolderLeftItem::NotRecorded(i) => no_numbers(&i.month, 5),
        };
        let items = self.items.iter().flat_map(|items| items.iter());
        let rows: Vec<Vec<String>> = items.map(row).collect();
        let columns = Columns {
            header: &[
                "MONTH",
                "KIND",
                "EVENTS",
                "NO HOLDER LEFT",
                "CAUSE STATED",
                "NOT AUDITED",
            ],
            right: &[1, 2, 3, 4, 5],
            ..PLAIN
        };
        table(s, style, &columns, &rows, listing);
    }
}

impl Answer for SelectiveAbsenceDoc {
    fn frame(&self) -> Frame<'_> {
        frame!(self, &self.kept)
    }

    fn facts(&self, _style: &Style) -> Vec<Fact> {
        let items = self.items.iter().flat_map(|items| items.iter());
        let months = months_without(items.filter_map(|i| match i {
            SelectiveAbsenceItem::NotRecorded(i) => Some(&i.month),
            SelectiveAbsenceItem::Counted(_) => None,
        }));
        months.into_iter().collect()
    }

    fn before(&self) -> Option<Fact> {
        let explanations: Vec<Explanation> = self.explanations.into();
        let explanations = explanations.iter().map(word).collect();
        Some(("Other causes of a missing event".into(), explanations))
    }
}

/// What a relay states of itself, as a sentence.
fn stated(limit: &StatedLimit) -> String {
    let mut limits = Vec::new();
    if limit.payment_required {
        limits.push("it asks for a payment".to_owned());
    }
    if limit.restricted_writes {
        limits.push("it takes events only on some condition".to_owned());
    }
    if limit.min_pow_difficulty > 0 {
        let bits = limit.min_pow_difficulty;
        limits.push(format!("it asks for {bits} bits of proof of work"));
    }
    format!("the relay states: {}", limits.join(", "))
}

/// An author that stands out, on a terminal under its relay and kind.
fn author(cell: &AuthorCell) -> String {
    format!(
        "{}: {} of {} missing ({}), on {} days",
        inert_line(&cell.author),
        thousands(
            cell.refused_or_never
                .saturating_add(cell.removed.unwrap_or(0))
        ),
        thousands(cell.expected),
        percent(cell.missing_share),
        thousands(cell.days)
    )
}

impl Paged for SelectiveAbsenceDoc {
    fn next(&self) -> Option<&String> {
        self.page.next.as_ref()
    }

    /// Two lists: on a terminal the authors stand under their relay and kind, and in a pipe each row begins with the
    /// name of its list.
    fn rows(&self, s: &mut String, style: &Style, listing: &mut Listing) {
        let cells = || self.authors.iter().flat_map(|cells| cells.iter());
        let counted = |i: &SelectiveAbsence| {
            let mut row = vec![inert_line(&i.month), i.kind.to_string()];
            // on a terminal the word stands for the number, as nothing else on the line says why there is none
            let unknown = |field: &str| match why(&i.missing, field).filter(|_| style.tty) {
                Some(word) => word.label().to_owned(),
                None => DASH.to_owned(),
            };
            row.extend([i.expected, i.refused_or_never].map(|n| count(style, n)));
            row.push(
                i.removed
                    .map_or_else(|| unknown("removed"), |n| count(style, n)),
            );
            row.push(count(style, i.audited));
            let of = i.missing_share.map(|part| share(style, part));
            row.push(of.unwrap_or_else(|| unknown("missing_share")));
            row.push(inert(&i.relay));
            if !style.tty {
                let limit = i.stated_limit.as_ref();
                row.extend([
                    i.authors_standing_out.to_string(),
                    or_dash(limit, |l| l.payment_required.to_string()),
                    or_dash(limit, |l| l.restricted_writes.to_string()),
                    or_dash(limit, |l| l.min_pow_difficulty.to_string()),
                ]);
                return row;
            }
            row.extend(i.stated_limit.as_ref().map(stated));
            let of = |c: &&AuthorCell| c.month == i.month && c.relay == i.relay && c.kind == i.kind;
            let shown: Vec<String> = cells().filter(of).take(AUTHORS).map(author).collect();
            let shown_number = u64::try_from(shown.len()).unwrap_or(u64::MAX);
            let more = i.authors_standing_out.saturating_sub(shown_number);
            row.extend(shown);
            row.extend((more > 0).then(|| format!("… {} more authors", thousands(more))));
            row
        };
        let row = |i: &SelectiveAbsenceItem| match i {
            SelectiveAbsenceItem::Counted(i) => counted(i),
            SelectiveAbsenceItem::NotRecorded(i) if style.tty => no_numbers(&i.month, 6),
            SelectiveAbsenceItem::NotRecorded(i) => no_numbers(&i.month, 11),
        };
        let items = self.items.iter().flat_map(|items| items.iter());
        let mut rows: Vec<Vec<String>> = items.map(row).collect();
        if !style.tty {
            for row in &mut rows {
                row.insert(0, "relays".to_owned());
            }
            rows.extend(cells().map(|c| {
                vec![
                    "authors".to_owned(),
                    inert_line(&c.month),
                    c.kind.to_string(),
                    c.expected.to_string(),
                    c.refused_or_never.to_string(),
                    or_dash(c.removed, |n| n.to_string()),
                    c.audited.to_string(),
                    c.missing_share.to_string(),
                    inert(&c.relay),
                    inert_line(&c.author),
                    c.days.to_string(),
                ]
            }));
        }
        let columns = Columns {
            header: &[
                "MONTH",
                "KIND",
                "EXPECTED",
                "NEVER SERVED",
                "REMOVED",
                "AUDITED",
                "MISSING",
            ],
            right: &[1, 2, 3, 4, 5, 6],
            ..PLAIN
        };
        table(s, style, &columns, &rows, listing);
    }
}

impl Answer for RelayReachDoc {
    fn frame(&self) -> Frame<'_> {
        frame!(self, &[], None)
    }

    fn facts(&self, _style: &Style) -> Vec<Fact> {
        let first = self.items.iter().flat_map(|items| items.iter()).next();
        let window = |r: &RelayReach| {
            let days = thousands(self.params.days);
            vec![format!("the {days} days to {}", inert_line(&r.as_of))]
        };
        let window = first.map(|r| ("window".to_owned(), window(r)));
        window.into_iter().collect()
    }
}

/// The columns of `reached`.
pub(super) const REACHED: [&str; 6] = ["REACHED", "CHECKS", "OPEN", "READ", "UNKNOWN", "REFUSED"];

/// How long a relay was reached and how fast it answered, two measures side by side; in a pipe also what they rest on.
pub(super) fn reached(r: &RelayReach, style: &Style) -> Vec<String> {
    let time = |s: u64| match s {
        0 => "0 s".to_owned(),
        s => span(s.saturating_mul(1_000)),
    };
    let median = |ms: Option<u32>| or_dash(ms, |ms| length(style, ms.into()));
    let mut row = vec![
        r.reachable_share
            .map_or_else(|| "not measured".to_owned(), |part| share(style, part)),
        count(style, r.checks),
        median(r.open_p50_ms),
        median(r.read_p50_ms),
    ];
    if style.tty {
        row.extend([time(r.unknown_s), time(r.refused_s)]);
    } else {
        let more = [
            r.unknown_s,
            r.refused_s,
            r.reachable_s,
            r.unreachable_s,
            r.open_values,
            r.read_values,
        ];
        row.extend(more.map(|n| n.to_string()));
    }
    row
}

impl Paged for RelayReachDoc {
    fn next(&self) -> Option<&String> {
        self.page.next.as_ref()
    }

    fn rows(&self, s: &mut String, style: &Style, listing: &mut Listing) {
        let row = |i: &RelayReach| {
            let mut row = vec![inert(&i.relay), i.network.as_str().to_owned()];
            row.extend(reached(i, style));
            row
        };
        let items = self.items.iter().flat_map(|items| items.iter());
        let rows: Vec<Vec<String>> = items.map(row).collect();
        let header = [&["RELAY", "NETWORK"], &REACHED[..]].concat();
        let columns = Columns {
            header: &header,
            right: &[2, 3, 4, 5, 6, 7],
            from: &[(6, 110), (7, 110)],
            cut: Some(0),
        };
        table(s, style, &columns, &rows, listing);
    }
}

impl Answer for RelayCensusDoc {
    fn frame(&self) -> Frame<'_> {
        frame!(self, &[])
    }

    fn facts(&self, _style: &Style) -> Vec<Fact> {
        let relays = match self.params.scope {
            CensusScope::Answered => "those that answered a check on the day",
            CensusScope::Known => "every one that this installation knew at the end of the day",
        };
        let mut facts = vec![("relays".to_owned(), vec![relays.to_owned()])];
        if self.params.by != CensusFact::All {
            let of = "OF: those whose value is known; one relay can have several values, or none";
            facts.push((word(&self.params.by), vec![of.to_owned()]));
        }
        facts
    }
}

impl Paged for RelayCensusDoc {
    fn next(&self) -> Option<&String> {
        self.page.next.as_ref()
    }

    fn rows(&self, s: &mut String, style: &Style, listing: &mut Listing) {
        let by = self.params.by;
        // On a terminal a column that says the same in each row says nothing.
        let has_value = !style.tty || by != CensusFact::All;
        let none = match by {
            CensusFact::Operator if style.tty => "the keys of one relay each",
            _ => DASH,
        };
        let row = |i: &RelayCensus| {
            let mut row = vec![inert_line(&i.day)];
            row.extend(has_value.then(|| i.value.as_deref().map_or(none.to_owned(), inert_line)));
            row.extend([
                count(style, i.relays),
                count(style, i.counted),
                or_dash(i.share, |part| share(style, part)),
                count(style, i.addresses),
                count(style, i.addresses_cdn),
            ]);
            row
        };
        let items = self.items.iter().flat_map(|items| items.iter());
        let rows: Vec<Vec<String>> = items.map(row).collect();
        let name = word(&by).replace('_', " ").to_uppercase();
        let name: &str = if by == CensusFact::All {
            "VALUE"
        } else {
            &name
        };
        let numbers = ["RELAYS", "OF", "SHARE", "ADDRESSES", "BEHIND A CDN"];
        let header: Vec<&str> = ["DAY"]
            .into_iter()
            .chain(has_value.then_some(name))
            .chain(numbers)
            .collect();
        let first = header.len() - numbers.len();
        let right: Vec<usize> = (first..header.len()).collect();
        let columns = Columns {
            header: &header,
            right: &right,
            // a relay states its software itself, at any length
            cut: has_value.then_some(1),
            ..PLAIN
        };
        table(s, style, &columns, &rows, listing);
    }
}

impl Answer for OneGroupDoc {
    fn frame(&self) -> Frame<'_> {
        frame!(self, &self.kept)
    }

    fn coverage(&self) -> Vec<Covered> {
        months(&self.coverage)
    }

    fn facts(&self, _style: &Style) -> Vec<Fact> {
        let items = || self.items.iter().flat_map(|items| items.iter());
        let without = months_without(items().filter_map(|i| match i {
            OneGroupItem::NotRecorded(i) => Some(&i.month),
            OneGroupItem::Counted(_) => None,
        }));
        let counted = items().filter_map(|i| match i {
            OneGroupItem::Counted(i) => Some(i),
            OneGroupItem::NotRecorded(_) => None,
        });
        let (mut unknown, mut no_notes) = (BTreeSet::new(), false);
        for i in counted {
            unknown.extend(i.events.is_none().then(|| i.by.as_str()));
            no_notes |= why(&i.missing, "notes") == Some(MissingWord::NotCollected);
        }
        let unknown: Vec<&str> = unknown.into_iter().collect();
        let dash =
            |of: &str, word: MissingWord| format!("{of}, where there is a dash: {}", word.label());
        let mut dashes = Vec::new();
        if !unknown.is_empty() {
            dashes.push(dash(&unknown.join(", "), MissingWord::NotMeasured));
        }
        if no_notes {
            dashes.push(dash("notes", MissingWord::NotCollected));
        }
        let missing = (!dashes.is_empty()).then(|| ("missing".to_owned(), dashes));
        let holders = "the relays seen with it here: others may have it too";
        let holders = ("holders".to_owned(), vec![holders.to_owned()]);
        [holders]
            .into_iter()
            .chain(missing)
            .chain(without)
            .collect()
    }
}

impl Paged for OneGroupDoc {
    fn next(&self) -> Option<&String> {
        self.page.next.as_ref()
    }

    fn rows(&self, s: &mut String, style: &Style, listing: &mut Listing) {
        let of_groups = self.params.by.is_some();
        // On a terminal the property that was asked for is the head of its groups; a pipe has both.
        let has = [!style.tty || !of_groups, !style.tty || of_groups];
        let counted = |i: &OneGroup| {
            let names = [
                i.by.as_str().to_owned(),
                or_dash(i.name.as_deref(), inert_line),
            ];
            let names = names.into_iter().zip(has).filter(|(_, has)| *has);
            let mut row = vec![inert_line(&i.month)];
            row.extend(names.map(|(name, _)| name));
            row.extend([
                or_dash(i.events, |n| count(style, n)),
                or_dash(i.share, |part| share(style, part)),
                or_dash(i.notes, |n| count(style, n)),
                count(style, i.on_one_relay),
                count(style, i.not_known),
            ]);
            // what the share is of
            row.extend((!style.tty).then(|| i.of_events.to_string()));
            row
        };
        let by = self.params.by.map(|by| by.as_str().to_uppercase());
        let names = ["ONE", by.as_deref().unwrap_or("GROUP")];
        let names = names.into_iter().zip(has).filter(|(_, has)| *has);
        let numbers = ["EVENTS", "SHARE", "NOTES", "ON ONE RELAY", "NOT KNOWN"];
        let header: Vec<&str> = ["MONTH"]
            .into_iter()
            .chain(names.map(|(name, _)| name))
            .chain(numbers)
            .collect();
        let row = |i: &OneGroupItem| match i {
            OneGroupItem::Counted(i) => counted(i),
            OneGroupItem::NotRecorded(i) => {
                no_numbers(&i.month, header.len() - usize::from(style.tty))
            }
        };
        let items = self.items.iter().flat_map(|items| items.iter());
        let rows: Vec<Vec<String>> = items.map(row).collect();
        let first = header.len() - numbers.len();
        let right: Vec<usize> = (first..header.len()).collect();
        let columns = Columns {
            header: &header,
            right: &right,
            // a group can be a relay, by its URL
            cut: Some(first - 1),
            ..PLAIN
        };
        table(s, style, &columns, &rows, listing);
    }
}
