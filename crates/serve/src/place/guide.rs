//! How to read this installation and how to take its data: both pages say what stands in its file.

use bigbrotr_core::doc::AccessMode;
use bigbrotr_core::pace::HOST_CONNS;
use bigbrotr_pages::list::List;
use bigbrotr_pages::page::Page;
use bigbrotr_pages::relay::HowWeRead;
use bigbrotr_pages::{data, guide};
use bigbrotr_query::{CHECK_LIVE_MS, Publication};

use super::{By, Section, Served};
use crate::http::Problem;
use crate::http::params::Params;

const HOUR_MS: i64 = 3_600_000;

pub(crate) struct Guide;
pub(crate) struct Data;

/// The address of the relay of this installation; `None` when it is none, or when neither a browser nor `[serve] url` says
/// the address.
pub(super) fn own_relay(by: By<'_>) -> Option<String> {
    // `https` becomes `wss`, and `http` becomes `ws`
    let origin = by.origin?.replacen("http", "ws", 1);
    let about = &by.app.installation.about;
    about.relay.then(|| origin + crate::relay::PATH)
}

/// The name with which this installation comes to a relay.
pub(super) fn user_agent(by: By<'_>) -> String {
    let contact = by.app.installation.about.contact.as_deref();
    let agent = bigbrotr_net::user_agent(contact).ok();
    let agent = agent.and_then(|agent| Some(agent.to_str().ok()?.to_owned()));
    agent.unwrap_or_else(|| bigbrotr_net::USER_AGENT.to_owned())
}

impl Served for Guide {
    const PATH: &'static str = "/guide";
    const NAME: &'static str = "guide";
    const SAYS: &'static str = "What the guide says of this installation: its relay, what it signs, and how it reads a relay";
    const EXAMPLE: &'static str = include_str!("../../tests/data/guide.json");
    const NAMES: &'static [(&'static str, &'static str)] = &[];
    const SECTIONS: &'static [Section] = guide::SECTIONS;
    type Asked = ();
    type Answer = guide::Guide;

    fn asked(_: &[String], _: Option<String>, _: &mut Params) -> Result<(), Problem> {
        Ok(())
    }

    async fn answer(by: By<'_>, (): &()) -> Result<guide::Guide, Problem> {
        let about = &by.app.installation.about;
        let signers = by.app.own_signers().await?;
        let signer = |publication, is_on: bool| {
            let found = signers.iter().find(|one| one.publication == publication);
            let found = found.filter(|_| is_on);
            found.map(|signer| hex::encode(signer.pubkey))
        };
        Ok(guide::Guide {
            is_relay: about.relay,
            relay: own_relay(by),
            signs_relays: signer(Publication::Nip66, about.nip66),
            signs_pubkeys: signer(Publication::Nip85, about.nip85),
            pubkeys_signed: None,
            start_pubkeys: by.app.installation.start_pubkeys(),
            how_we_read: HowWeRead {
                user_agent: user_agent(by),
                contact: about.contact.clone(),
                connections_open: 1,
                new_connections_an_hour: u64::try_from(HOUR_MS / HOST_CONNS.every_ms).unwrap_or(0),
                live: true,
                negentropy: true,
                check_every_ms: CHECK_LIVE_MS,
                waits_until: None,
                waits_for: None,
            },
        })
    }

    fn page(answer: &guide::Guide, (): &()) -> Page {
        guide::page(answer)
    }
}

impl Served for Data {
    const PATH: &'static str = "/data";
    const NAME: &'static str = "data";
    const SAYS: &'static str = "How to take the data: the API, the tables of SQL and the files";
    const EXAMPLE: &'static str = include_str!("../../tests/data/data.json");
    const NAMES: &'static [(&'static str, &'static str)] = &[];
    const SECTIONS: &'static [Section] = data::SECTIONS;
    type Asked = ();
    type Answer = data::Data;

    fn asked(_: &[String], _: Option<String>, _: &mut Params) -> Result<(), Problem> {
        Ok(())
    }

    async fn answer(by: By<'_>, (): &()) -> Result<data::Data, Problem> {
        let installation = &by.app.installation;
        let quota = by.caller.limits().quota;
        let (counted_to, tables) = by.query().what_to_take(by.budget()).await;
        Ok(data::Data {
            // a terminal is on the machine of the installation, and a browser says where it asked
            address: by.origin.map_or_else(
                || format!("http://127.0.0.1:{}", installation.about.port),
                str::to_owned,
            ),
            with_token: installation.about.access_mode == AccessMode::Private,
            name: installation.name().map(str::to_owned),
            version: installation.about.software.version.clone(),
            counted_to,
            relay: own_relay(by),
            rows_a_minute: quota.per_minute,
            questions_at_once: quota.requests_at_once.map(u64::from),
            tables: tables.map(|rows| List {
                approximate: false,
                total: u64::try_from(rows.len()).ok(),
                first: 1,
                rows,
                next: None,
            }),
        })
    }

    fn page(answer: &data::Data, (): &()) -> Page {
        data::page(answer)
    }
}
