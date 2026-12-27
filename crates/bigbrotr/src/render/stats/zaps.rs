//! The text of `stats zaps` (docs/spec/statistics.md#zap-month). What a receipt is and who signed most of them stand
//! before the first amount. A document has millisatoshi; a terminal shows sats.

use bigbrotr_core::doc::{ZapTarget, Zaps, ZapsDoc};

use super::super::event::{npub, short};
use super::super::form::{Columns, Listing, count, counted, or_dash, percent_whole, thousands};
use super::super::inert::inert_line;
use super::{Answer, Fact, Frame, PLAIN, Paged, table};
use crate::cli::Style;

/// The width of a terminal that shows the whole key or id of a target.
const WHOLE: usize = 200;

impl Answer for ZapsDoc {
    fn frame(&self) -> Frame<'_> {
        frame!(self, &[])
    }

    fn before(&self) -> Option<Fact> {
        let mut said =
            vec!["a receipt is a claim of its publisher: it proves no payment".to_owned()];
        said.extend(self.top10_signer_share.map(|share| {
            let share = percent_whole(share);
            format!("the 10 largest signers signed {share} of the receipts that count")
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
        let unknown = months.into_iter().map(|(month, n)| {
            let receipts = counted(style, n, "receipt", "receipts");
            let month = inert_line(month);
            let why = "stored without the tags: what they state is not known";
            ("unknown".into(), vec![format!("{month}: {receipts} {why}")])
        });
        unknown.collect()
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

/// The type and the name of a target.
fn target(style: &Style, of: ZapTarget, target: &str) -> [String; 2] {
    if !style.tty {
        return [of.word().to_owned(), inert_line(target)];
    }
    let (word, name) = match of {
        ZapTarget::Receiver => ("receiver", npub(target)),
        ZapTarget::Event => ("event", inert_line(target)),
        ZapTarget::Sender => ("sender", npub(target)),
    };
    let name = if style.width < WHOLE {
        short(&name)
    } else {
        name
    };
    [word.to_owned(), name]
}

impl Paged for ZapsDoc {
    fn next(&self) -> Option<&String> {
        self.page.next.as_ref()
    }

    fn rows(&self, s: &mut String, style: &Style, listing: &mut Listing) {
        let items = || self.items.iter().flat_map(|items| items.iter());
        let row = |i: &Zaps| {
            let n = |n| count(style, n);
            let sats = |msat| sats(style, msat);
            let mut row = vec![inert_line(&i.month)];
            row.extend(
                i.target_type
                    .zip(i.target.as_deref())
                    .into_iter()
                    .flat_map(|(of, name)| target(style, of, name)),
            );
            row.extend([
                n(i.receipts),
                sats(i.msat),
                or_dash(i.p50_msat, sats),
                n(i.invalid),
                n(i.repeated),
                n(i.implausible),
                n(i.own.count),
                sats(i.own.msat),
                n(i.receiver_signed.count),
                sats(i.receiver_signed.msat),
            ]);
            // a terminal has it once for each month, under the rows
            row.extend((!style.tty).then(|| n(i.unknown)));
            row
        };
        let rows: Vec<Vec<String>> = items().map(row).collect();
        let names: &[&str] = if items().any(|i| i.target.is_some()) {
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
        // the classes that a terminal of 80 columns has no room for, fewer of them where no target stands beside them
        let from: Vec<(usize, usize)> = (at..header.len())
            .filter_map(|i| match (i - at, at) {
                (7.., 1) => Some((i, 125)),
                (_, 1) | (..4, _) => None,
                (4..7, _) => Some((i, 104)),
                _ => Some((i, 150)),
            })
            .collect();
        let columns = Columns {
            header: &header,
            right: &right,
            from: &from,
            ..PLAIN
        };
        table(s, style, &columns, &rows, listing);
    }
}
