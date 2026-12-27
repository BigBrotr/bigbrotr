//! `stats zaps`: the amounts that zap receipts state, by month, and by receiver, zapped event or stated sender when a
//! request names one, from `zap_month` and `zap_signer_month`. A receipt is a claim of its publisher, so each answer
//! has the share of the receipts that the largest signers signed, of the whole period.

use bigbrotr_core::doc::{
    Missing, MissingWord, NoParams, Period, Question, Reference, Unverified, ZapClass, ZapTarget,
    Zaps, ZapsDoc, ZapsDocFields, ZapsFormat, ZapsMeaning, share,
};
use bigbrotr_core::nip19::{Input, decode, encode};
use bigbrotr_core::{EventId, PubKey};
use clickhouse::Row;
use serde::Deserialize;

use super::ask::{Filter, Paging, Range};
use super::cited::unknown;
use super::frame::{Frame, Origin, Reads, Start, Tables, bad};
use super::months::{broken, list};
use crate::cost::{answered, costed};
use crate::denominator::month_name;
use crate::{Budget, Query, ReadError};

pub(super) const TABLES: Tables = Tables {
    needed: &["zap_month", "zap_signer_month"],
    daily: &[],
    monthly: &[],
    by_run: None,
    origin: Origin::Record,
};
const VIEW: &str = "bb.zap_month";

/// The signers of `top10_signer_share`.
const LARGEST: usize = 10;

/// The forms of a target, for `Bad::words`.
const TARGET_FORMS: [&str; 2] = ["a target", "npub1…, nprofile1…, note1… or nevent1…"];

const EVERY: [ZapTarget; 3] = [ZapTarget::Receiver, ZapTarget::Event, ZapTarget::Sender];

#[derive(Clone, Debug, Default)]
pub struct ZapsAsk {
    pub range: Range,
    /// The targets of this type, one item each; with `None` and no `target` an item is a month, with every receipt of it.
    pub target_type: Option<ZapTarget>,
    pub target: Option<Zapped>,
    /// The last insert day of the answer, days since 1970-01-01.
    pub as_of: Option<u16>,
}

/// What receipts name.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Zapped {
    Key(PubKey),
    Event(EventId),
    /// 64 hex characters say neither.
    Hex(EventId),
}

impl Zapped {
    /// 64 hex characters or a bech32 form of a key or an event. The reason of a refusal never holds the text: it can be a
    /// secret key.
    pub fn parse(text: &str) -> Result<Zapped, String> {
        match decode(text) {
            Ok(Input::Author(key)) => Ok(Zapped::Key(key)),
            Ok(Input::Event(id)) => Ok(Zapped::Event(id)),
            Ok(Input::Hex(id)) => Ok(Zapped::Hex(id)),
            Ok(Input::Address(_)) => {
                let why =
                    "receipts are counted by a key and by the id of an event, not by an address";
                Err(why.to_owned())
            }
            Err(why) => Err(why.words(text, TARGET_FORMS)),
        }
    }

    /// The types that it can be.
    fn types(self) -> &'static [ZapTarget] {
        match self {
            Zapped::Key(_) => &[ZapTarget::Receiver, ZapTarget::Sender],
            Zapped::Event(_) => &[ZapTarget::Event],
            Zapped::Hex(_) => &EVERY,
        }
    }

    fn bytes(self) -> [u8; 32] {
        match self {
            Zapped::Key(key) => key.0,
            Zapped::Event(id) | Zapped::Hex(id) => id.0,
        }
    }

    fn text(self) -> String {
        encode(&match self {
            Zapped::Key(key) => Input::Author(key),
            Zapped::Event(id) => Input::Event(id),
            Zapped::Hex(id) => Input::Hex(id),
        })
    }
}

impl ZapsAsk {
    /// The types of the targets of the items; `None`: an item is a month.
    fn types(&self) -> Result<Option<Vec<ZapTarget>>, ReadError> {
        let of_target = self.target.map_or(&EVERY[..], Zapped::types);
        match self.target_type {
            None => Ok(self.target.is_some().then(|| of_target.to_vec())),
            Some(asked) if of_target.contains(&asked) => Ok(Some(vec![asked])),
            Some(_) => {
                let words: Vec<&str> = of_target.iter().map(|t| t.word()).collect();
                let reason = format!("the target can be {} alone", words.join(" or "));
                Err(bad("target_type", &reason))
            }
        }
    }
}

/// The receipts of one month, each in one of the counts, whoever they name.
#[derive(Clone, Copy, Row, Deserialize)]
struct Signed {
    month: u32,
    receipts: u64,
    invalid: u64,
    repeated: u64,
    implausible: u64,
    own: u64,
    receiver_signed: u64,
    unknown: u64,
    /// Those of the whole period that count and that its largest signers signed.
    of_largest: u64,
}

/// What the receipts of one month state.
#[derive(Clone, Copy, Default, Row, Deserialize)]
struct Stated {
    month: u32,
    msat: u64,
    p50_msat: Option<u64>,
    own_msat: u64,
    receiver_signed_msat: u64,
}

/// The receipts of one month that name one target.
#[derive(Row, Deserialize)]
struct Named {
    month: u32,
    /// The number of the type in the table, which is its place in the order of the items.
    target_type: u8,
    target: String,
    receipts: u64,
    msat: u64,
    p50_msat: Option<u64>,
    invalid: u64,
    repeated: u64,
    implausible: u64,
    own: (u64, u64),
    receiver_signed: (u64, u64),
}

/// The order of the items: the month, the type of the target, the largest amount first, the four words of the target.
type Place = [u64; 7];

/// The receipts by month, the oldest first. Of the targets of a month the receivers come first, then the events, then the
/// senders, each the largest amount first.
pub async fn zaps(
    q: &Query,
    ask: &ZapsAsk,
    page: Paging<'_>,
    budget: Budget,
) -> Result<ZapsDoc, ReadError> {
    let has_targets = ask.target_type.is_some() || ask.target.is_some();
    let read = async {
        ask.range.check()?;
        let types = ask.types()?;
        let mut filter = Filter::new(Period::Month);
        filter.range(&ask.range);
        if let Some(target_type) = ask.target_type {
            filter.word(format!("target_type {}", target_type.word()));
            filter.arg("target_type", target_type.word());
        }
        if let Some(target) = ask.target {
            let text = target.text();
            filter.word(format!("target {text}"));
            filter.arg("target", &text);
        }

        let r = Reads::new(q, budget);
        let start = Start::Page(ask.as_of, page);
        let frame: Frame<7> = Frame::open(r, Question::Zaps, filter, &TABLES, start).await?;
        let months = signed(r, &frame).await?;
        let receipts = months.iter().map(|m| m.receipts).sum();
        let of_largest = months.first().map_or(0, |m| m.of_largest);
        let unknown_receipts = months.iter().any(|m| m.unknown > 0);
        let (items, next) = match types {
            Some(types) => named(r, &frame, (&types, ask.target), &months).await?,
            None => by_month(r, &frame, &months).await?,
        };

        let of_kind = unknown(q, Reference::Zap);
        let share = share(of_largest, receipts).filter(|_| of_kind.is_none());
        let has_none = items.is_empty() && unknown_receipts;
        let mut missing = Missing::default();
        let items = frame.known(q, items, ("items", Reference::Zap.kinds()), &mut missing);
        let of_list = missing.0.pop().map(|(_, word)| word);
        let word = of_kind.or(of_list);
        let word = word.or(has_none.then_some(MissingWord::NotMeasured));
        if let Some(word) = word {
            let fields = ["top10_signer_share", "items"];
            let fields = fields.into_iter().skip(usize::from(share.is_some()));
            missing
                .0
                .extend(fields.map(|field| (field.to_owned(), word)));
        }
        let items = items.filter(|_| word.is_none());

        let params = NoParams {};
        let page = frame.page(next);
        let doc = ZapsDoc::try_from(ZapsDocFields {
            format: ZapsFormat::V1,
            meaning: ZapsMeaning::Sentence,
            params,
            range: frame.range(),
            top10_signer_share: share,
            verified: Unverified,
            items: list(VIEW, items)?,
            missing,
            complete: frame.complete(),
            citation: frame.citation_with(&params)?,
            page,
        });
        doc.map_err(broken(VIEW))
    };
    if has_targets {
        // the items hold the public keys of persons: no later reader gets this answer
        costed(q, budget, read).await
    } else {
        answered(q, (ask, page), budget, read).await
    }
}

/// The rows of `frame` in a table whose alias is `t`.
fn of_frame(frame: &Frame<7>) -> String {
    let (from, to) = frame.months;
    format!("t.month BETWEEN {from} AND {to} AND t.ins <= {}", frame.day)
}

/// The months of `frame` with a receipt, the oldest first: every receipt has one row by its signer, also one that names
/// nobody.
async fn signed(r: Reads<'_>, frame: &Frame<7>) -> Result<Vec<Signed>, ReadError> {
    let of = of_frame(frame);
    let sql = format!(
        "WITH (SELECT sum(n) FROM (SELECT sum(t.receipts) AS n FROM bigbrotr.zap_signer_month AS t FINAL WHERE {of} \
               GROUP BY t.signer ORDER BY n DESC LIMIT {LARGEST})) AS largest \
         SELECT toUInt32(t.month) AS month, sum(t.receipts) AS receipts, sum(t.invalid) AS invalid, \
                sum(t.repeated) AS repeated, sum(t.implausible) AS implausible, sum(t.self_n) AS own, \
                sum(t.recv_n) AS receiver_signed, sum(t.unknown) AS unknown, toUInt64(ifNull(largest, 0)) AS of_largest \
         FROM bigbrotr.zap_signer_month AS t FINAL WHERE {of} GROUP BY month ORDER BY month"
    );
    r.rows("zap receipts by signer", &sql, &[]).await
}

/// The page of the months `months`, and the cursor of the next one.
async fn by_month(
    r: Reads<'_>,
    frame: &Frame<7>,
    months: &[Signed],
) -> Result<(Vec<Zaps>, Option<String>), ReadError> {
    let after = frame.key.map(|[month, ..]| month);
    let left = |m: &&Signed| after.is_none_or(|after| u64::from(m.month) > after);
    let mut page: Vec<Signed> = months.iter().filter(left).copied().collect();
    let has_next = page.len() > frame.limit;
    page.truncate(frame.limit);
    let (Some(first), Some(last)) = (page.first(), page.last()) else {
        return Ok((Vec::new(), None));
    };
    // a receipt that states an amount names a receiver, so these rows have each one once
    let sql = format!(
        "SELECT toUInt32(t.month) AS month, sum(t.msat) AS msat, {MEDIAN} AS p50_msat, sum(t.self_msat) AS own_msat, \
                sum(t.recv_msat) AS receiver_signed_msat \
         FROM bigbrotr.zap_month AS t FINAL \
         WHERE {of} AND t.month BETWEEN {} AND {} AND t.target_type = 'p' GROUP BY month",
        first.month,
        last.month,
        of = of_frame(frame),
    );
    let stated: Vec<Stated> = r.rows("amounts of zap receipts", &sql, &[]).await?;
    let next = has_next.then(|| frame.next([last.month.into(), 0, 0, 0, 0, 0, 0]));
    let item = |m: Signed| {
        let of = stated.iter().find(|s| s.month == m.month);
        let of = of.copied().unwrap_or_default();
        let class = |count, msat| ZapClass { count, msat };
        Zaps {
            month: month_name(m.month),
            target_type: None,
            target: None,
            receipts: m.receipts,
            msat: of.msat,
            p50_msat: of.p50_msat,
            invalid: m.invalid,
            repeated: m.repeated,
            implausible: m.implausible,
            own: class(m.own, of.own_msat),
            receiver_signed: class(m.receiver_signed, of.receiver_signed_msat),
            unknown: m.unknown,
        }
    };
    Ok((page.into_iter().map(item).collect(), next))
}

/// The nearest-rank median of the amounts of a group.
const MEDIAN: &str = "if(sum(length(t.amounts)) = 0, NULL, quantileExactLowArray(0.5)(t.amounts))";

/// The page of the targets of `types`, of `target` alone when there is one, and the cursor of the next one.
async fn named(
    r: Reads<'_>,
    frame: &Frame<7>,
    (types, target): (&[ZapTarget], Option<Zapped>),
    months: &[Signed],
) -> Result<(Vec<Zaps>, Option<String>), ReadError> {
    let types: Vec<String> = types.iter().map(|t| format!("'{}'", t.word())).collect();
    let types = types.join(", ");
    let of_target = target.map(|t| format!(" AND t.target = unhex('{}')", hex::encode(t.bytes())));
    let of_target = of_target.unwrap_or_default();
    let (from, after) = frame.key.map(after).unwrap_or_default();
    let left = months.iter().map(|m| m.month);
    let left: Vec<u32> = left.filter(|month| u64::from(*month) >= from).collect();
    // the rows of one target lie together; those of every target of a type are many, and a page ends in its first months
    let whole = if target.is_some() { left.len() } else { 1 };
    let mut found: Vec<Named> = Vec::new();
    for span in left.chunks(whole.max(1)) {
        let (Some(first), Some(last)) = (span.first(), span.last()) else {
            break;
        };
        let limit = frame.limit + 1 - found.len();
        let sql = format!(
            "SELECT toUInt32(t.month) AS month, toUInt8(t.target_type) AS target_type, lower(hex(t.target)) AS target, \
                    sum(t.receipts) AS receipts, sum(t.msat) AS msat, {MEDIAN} AS p50_msat, sum(t.invalid) AS invalid, \
                    sum(t.repeated) AS repeated, sum(t.implausible) AS implausible, \
                    (sum(t.self_n), sum(t.self_msat)) AS own, (sum(t.recv_n), sum(t.recv_msat)) AS receiver_signed \
             FROM bigbrotr.zap_month AS t FINAL \
             WHERE {of} AND t.month BETWEEN {first} AND {last} AND t.target_type IN ({types}){of_target} \
             GROUP BY t.month, t.target_type, t.target {after} \
             ORDER BY month, target_type, msat DESC, target LIMIT {limit}",
            of = of_frame(frame),
        );
        found.extend(r.rows::<Named>("zap receipts by target", &sql, &[]).await?);
        if found.len() > frame.limit {
            break;
        }
    }
    let has_next = found.len() > frame.limit;
    found.truncate(frame.limit);
    let last = found.last().filter(|_| has_next);
    let next = last.map(|n| frame.next(n.place()));
    let items = found.into_iter().map(|n| n.item(months));
    Ok((items.collect(), next))
}

/// The first month of the page after the item at the place `key`, and the condition of the groups that come after it.
fn after([month, target_type, msat, target @ ..]: Place) -> (u64, String) {
    let target: String = target.iter().map(|word| format!("{word:016x}")).collect();
    let after = format!(
        "HAVING (month, target_type) > ({month}, {target_type}) \
         OR (month, target_type) = ({month}, {target_type}) AND (msat < {msat} OR msat = {msat} AND target > '{target}')"
    );
    (month, after)
}

impl Named {
    fn place(&self) -> Place {
        // `lower(hex())` of 32 bytes: 64 digits
        let word = |n: usize| {
            let digits = self.target.get(16 * n..16 * (n + 1)).unwrap_or_default();
            u64::from_str_radix(digits, 16).unwrap_or_default()
        };
        [
            self.month.into(),
            self.target_type.into(),
            self.msat,
            word(0),
            word(1),
            word(2),
            word(3),
        ]
    }

    fn item(self, months: &[Signed]) -> Zaps {
        let of = months.iter().find(|m| m.month == self.month);
        let target_type = match self.target_type {
            1 => ZapTarget::Receiver,
            2 => ZapTarget::Event,
            _ => ZapTarget::Sender,
        };
        let class = |(count, msat)| ZapClass { count, msat };
        Zaps {
            month: month_name(self.month),
            target_type: Some(target_type),
            target: Some(self.target),
            receipts: self.receipts,
            msat: self.msat,
            p50_msat: self.p50_msat,
            invalid: self.invalid,
            repeated: self.repeated,
            implausible: self.implausible,
            own: class(self.own),
            receiver_signed: class(self.receiver_signed),
            unknown: of.map_or(0, |m| m.unknown),
        }
    }
}
