//! The text of `stats zaps` (docs/spec/statistics.md#zap-month). What a receipt is and who signed most of them stand
//! before the first amount. A document has millisatoshi; a terminal shows sats.

use bigbrotr_core::doc::{ZapTarget, Zaps, ZapsDoc};

use super::super::event::{npub, short};
use super::super::form::{Columns, Listing, count, or_dash, percent_whole, thousands, word};
use super::super::inert::inert_line;
use super::{Answer, Fact, Frame, PLAIN, Paged, table};
use crate::cli::Style;

/// The width of a terminal that shows the whole key or id of a target.
const WHOLE: usize = 230;

impl Answer for ZapsDoc {
    fn frame(&self) -> Frame<'_> {
        frame!(self, &[])
    }

    fn before(&self) -> Option<Fact> {
        let mut said =
            vec!["a receipt is a claim of its publisher: it proves no payment".to_owned()];
        said.extend(self.top10_signer_share.map(|share| {
            let share = percent_whole(share);
            format!(
                "the 10 largest signers signed {share} of all receipts that count in the period"
            )
        }));
        Some(("Receipt amounts (unverified)".into(), said))
    }

    fn facts(&self, style: &Style) -> Vec<Fact> {
        let mut months: Vec<(&str, u64)> = Vec::new();
        for item in self.items.iter().flat_map(|items| items.iter()) {
            if item.unknown > 0 && months.last().is_none_or(|(month, _)| *month != item.month) {
                months.push((&item.month, item.unknown));
            }
        }
        let of = months
            .into_iter()
            .map(|(month, n)| format!("{} {}", inert_line(month), count(style, n)));
        let of: Vec<String> = of.collect();
        let why =
            "receipts stored without their tags: whom they name and what they state is not known";
        let unknown = (!of.is_empty()).then(|| format!("{why} ({})", of.join(", ")));
        let unit = (!style.tty).then(|| "in millisatoshi, 1,000 to a sat".to_owned());
        let facts = [("unknown", unknown), ("amounts", unit)];
        facts
            .into_iter()
            .filter_map(|(label, said)| Some((label.into(), vec![said?])))
            .collect()
    }
}

/// An amount in millisatoshi: as sats on a terminal, with the part of a sat when there is one, and as it is in a pipe.
fn sats(style: &Style, msat: u64) -> String {
    if !style.tty {
        return msat.to_string();
    }
    match (msat / 1_000, msat % 1_000) {
        (whole, 0) => thousands(whole),
        (whole, part) => format!("{}.{part:03}", thousands(whole)),
    }
}

/// The type and the name of a target; an item with no number has them as they were asked.
fn target(style: &Style, item: &Zaps) -> [String; 2] {
    let name = |target: &String| {
        let name = match item.target_type {
            Some(ZapTarget::Receiver | ZapTarget::Sender) if style.tty => npub(target),
            _ => inert_line(target),
        };
        if style.tty && style.width < WHOLE {
            short(&name)
        } else {
            name
        }
    };
    let word = |of: ZapTarget| match of {
        _ if !style.tty => of.word(),
        ZapTarget::Receiver => "receiver",
        ZapTarget::Event => "event",
        ZapTarget::Sender => "sender",
    };
    [
        or_dash(item.target_type, |of| word(of).to_owned()),
        or_dash(item.target.as_ref(), name),
    ]
}

impl Paged for ZapsDoc {
    fn next(&self) -> Option<&String> {
        self.page.next.as_ref()
    }

    fn rows(&self, s: &mut String, style: &Style, listing: &mut Listing) {
        let items = || self.items.iter().flat_map(|items| items.iter());
        // a pipe has every column, whatever was asked
        let has_targets =
            !style.tty || items().any(|i| i.target_type.is_some() || i.target.is_some());
        let row = |i: &Zaps| {
            let n = |n: Option<u64>| or_dash(n, |n| count(style, n));
            let sats = |msat: Option<u64>| or_dash(msat, |msat| sats(style, msat));
            let [own, by_receiver] = [i.own, i.receiver_signed];
            let mut row = vec![inert_line(&i.month)];
            if has_targets {
                row.extend(target(style, i));
            }
            row.extend([
                n(i.receipts),
                sats(i.msat),
                sats(i.p50_msat),
                n(i.invalid),
                n(i.repeated),
                n(i.implausible),
                n(own.map(|c| c.count)),
                sats(own.map(|c| c.msat)),
                n(by_receiver.map(|c| c.count)),
                sats(by_receiver.map(|c| c.msat)),
            ]);
            // a terminal has it once for each month, under the rows
            row.extend((!style.tty).then(|| n(Some(i.unknown))));
            row
        };
        let rows: Vec<Vec<String>> = items().map(row).collect();
        let names: &[&str] = if has_targets {
            &["MONTH", "TYPE", "TARGET"]
        } else {
            &["MONTH"]
        };
        let numbers = [
            "RECEIPTS",
            "SATS",
            "MEDIAN",
            "INVALID",
            "REPEATED",
            "IMPLAUSIBLE",
            "SELF",
            "SATS TO SELF",
            "BY RECEIVER",
            "SATS BY RECEIVER",
        ];
        let at = names.len();
        let header = [names, &numbers].concat();
        let right: Vec<usize> = (at..header.len()).collect();
        // where each class has room beside amounts of 1,000 bitcoin: a target takes the columns of two of them
        let wide = if at == 1 {
            [0, 0, 104, 104, 150, 150, 150]
        } else {
            [104, 120, 120, 120, 180, 180, 180]
        };
        let from: Vec<(usize, usize)> = (at + 3..).zip(wide).collect();
        let columns = Columns {
            header: &header,
            right: &right,
            from: &from,
            ..PLAIN
        };
        table(s, style, &columns, &rows, listing);
    }
}
