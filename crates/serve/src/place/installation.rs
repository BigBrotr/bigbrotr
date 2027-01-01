//! This installation: the record and the file say how it is, and serve adds what only serve knows: its relay, the keys that
//! sign, and who may read.

use bigbrotr_core::doc::AccessMode;
use bigbrotr_core::filter::MAX_LIMIT;
use bigbrotr_pages::installation::{self as place, ItsRelay, Signs, Token};
use bigbrotr_pages::list::List;
use bigbrotr_pages::page::Page;
use bigbrotr_query::Publication;

use super::guide::own_relay;
use super::{By, Section, Served};
use crate::http::Problem;
use crate::http::params::Params;
use crate::tokens::Scope;

pub(crate) struct Installation;

impl Served for Installation {
    const PATH: &'static str = "/installation";
    const NAME: &'static str = "installation";
    const SAYS: &'static str =
        "This installation: what it looks at, whether its numbers can be trusted, and how it is";
    const EXAMPLE: &'static str = include_str!("../../tests/data/installation.json");
    const NAMES: &'static [(&'static str, &'static str)] = &[];
    const SECTIONS: &'static [Section] = place::SECTIONS;
    type Asked = ();
    type Answer = place::Installation;

    fn asked(_: &[String], _: Option<String>, _: &mut Params) -> Result<(), Problem> {
        Ok(())
    }

    async fn answer(by: By<'_>, (): &()) -> Result<place::Installation, Problem> {
        let (app, caller) = (by.app, by.caller);
        let answer = by.query().this_installation(
            &app.installation,
            caller.is_ops(),
            caller.limits(),
            by.budget(),
        );
        let mut answer = Box::pin(answer).await?;
        let about = &app.installation.about;
        let signers = app.own_signers().await?;
        answer.signs = [
            (
                "66",
                "relays",
                about.nip66,
                Publication::Nip66,
                &about.nip66_to,
            ),
            (
                "85",
                "pubkeys",
                about.nip85,
                Publication::Nip85,
                &about.nip85_to,
            ),
        ]
        .map(|(nip, of, is_on, publication, to)| {
            let of_it = signers.iter().find(|s| s.publication == publication);
            Signs {
                nip,
                about: of,
                is_on,
                pubkey: of_it.map(|signer| hex::encode(signer.pubkey)),
                also_sent_to: if is_on { to.clone() } else { Vec::new() },
            }
        })
        .to_vec();
        if about.relay {
            answer.relay = Some(ItsRelay {
                url: own_relay(by),
                reads: (about.access_mode == AccessMode::Private)
                    .then(|| "who has a token".to_owned()),
                writes: false,
                nips: crate::relay::nips(app).await?,
                max_limit: MAX_LIMIT.into(),
            });
        }
        if let Some(operator) = &mut answer.operator {
            let tokens = app.access.names().into_iter().map(|(name, scope)| Token {
                name,
                may: match scope {
                    Scope::Ops => "everything",
                    Scope::Read => "read",
                }
                .to_owned(),
                last_used: None,
            });
            let rows: Vec<Token> = tokens.collect();
            operator.tokens = (!rows.is_empty()).then(|| List {
                approximate: false,
                total: u64::try_from(rows.len()).ok(),
                first: 1,
                rows,
                next: None,
            });
        }
        Ok(answer)
    }

    fn page(answer: &place::Installation, (): &()) -> Page {
        place::page(answer)
    }
}
