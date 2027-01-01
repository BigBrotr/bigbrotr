//! The documents that the binary itself defines (docs/spec/cli.md#json-contract), and the list of every document
//! type that `bigbrotr schema json` prints: core's, each `*Cmd`'s, and these.

use bigbrotr_core::doc::{self as core_doc, Document, schema_of};
use bigbrotr_store::StoreCmd;

/// Every document type of the binary, by the name that `schema json` takes.
pub(crate) fn documents() -> Vec<Document> {
    let own = [
        Document {
            name: "migrate",
            major: 1,
            schema: schema_of::<bigbrotr_store::MigrateDoc>,
        },
        Document {
            name: "alert_rules",
            major: 1,
            schema: schema_of::<crate::alerts::AlertRulesDoc>,
        },
        Document {
            name: "settings",
            major: 1,
            schema: schema_of::<crate::settings::show::SettingsDoc>,
        },
        Document {
            name: "apply",
            major: 1,
            schema: schema_of::<crate::install::apply::ApplyDoc>,
        },
        Document {
            name: "keep",
            major: 1,
            schema: schema_of::<crate::keep::KeepDoc>,
        },
        Document {
            name: "upgrade",
            major: 1,
            schema: schema_of::<crate::upgrade::UpgradeDoc>,
        },
        Document {
            name: "init",
            major: 1,
            schema: schema_of::<crate::init::InitDoc>,
        },
        Document {
            name: "report",
            major: 1,
            schema: schema_of::<crate::report::ReportDoc>,
        },
        Document {
            name: "relay.check",
            major: 1,
            schema: schema_of::<crate::relay::check::CheckDoc>,
        },
        Document {
            name: "relay.add",
            major: 1,
            schema: schema_of::<crate::relay::AddDoc>,
        },
        Document {
            name: "relay.block",
            major: 1,
            schema: schema_of::<crate::relay::BlockDoc>,
        },
        Document {
            name: "relay.unblock",
            major: 1,
            schema: schema_of::<crate::relay::UnblockDoc>,
        },
        Document {
            name: "relay.alias",
            major: 1,
            schema: schema_of::<crate::relay::AliasDoc>,
        },
        Document {
            name: "relay.sync",
            major: 1,
            schema: schema_of::<crate::relay::SyncDoc>,
        },
        Document {
            name: "relay.normalize",
            major: 1,
            schema: schema_of::<crate::relay::NormalizeDoc>,
        },
        Document {
            name: "relay.discover",
            major: 1,
            schema: schema_of::<crate::relay::DiscoverDoc>,
        },
        Document {
            name: "keys",
            major: 1,
            schema: schema_of::<crate::key::ShowDoc>,
        },
        Document {
            name: "key.new",
            major: 1,
            schema: schema_of::<crate::key::WrittenDoc<crate::key::NewFormat>>,
        },
        Document {
            name: "key.import",
            major: 1,
            schema: schema_of::<crate::key::WrittenDoc<crate::key::ImportFormat>>,
        },
        Document {
            name: "open",
            major: 1,
            schema: schema_of::<crate::open::OpenDoc>,
        },
        Document {
            name: "token.new",
            major: 1,
            schema: schema_of::<crate::token::NewDoc>,
        },
        Document {
            name: "tokens",
            major: 1,
            schema: schema_of::<crate::token::ListDoc>,
        },
        Document {
            name: "maintain.rebuild",
            major: 1,
            schema: schema_of::<crate::rebuild::RebuildDoc>,
        },
        Document {
            name: "notify",
            major: 1,
            schema: schema_of::<crate::alerts::notify::NotifyDoc>,
        },
        Document {
            name: "notify.test",
            major: 1,
            schema: schema_of::<crate::alerts::notify::by_hand::NotifyTestDoc>,
        },
        Document {
            name: "status.collect",
            major: 1,
            schema: schema_of::<crate::status::parts::CollectDoc>,
        },
        Document {
            name: "status.history",
            major: 1,
            schema: schema_of::<crate::status::parts::HistoryDoc>,
        },
        Document {
            name: "status.disk",
            major: 1,
            schema: schema_of::<crate::status::parts::DiskDoc>,
        },
        Document {
            name: "status.relays",
            major: 1,
            schema: schema_of::<crate::status::relays::RelaysDoc>,
        },
        bigbrotr_query::config::DOCUMENT,
        Document {
            name: "export",
            major: 1,
            schema: schema_of::<crate::export::ExportDoc>,
        },
        Document {
            name: "import",
            major: 1,
            schema: schema_of::<crate::import::ImportDoc>,
        },
        Document {
            name: "remove",
            major: 1,
            schema: schema_of::<crate::remove::RemoveDoc>,
        },
        Document {
            name: "removed",
            major: 1,
            schema: schema_of::<crate::remove::RemovedDoc>,
        },
        Document {
            name: "backup",
            major: 1,
            schema: schema_of::<crate::backup::BackupDoc>,
        },
        Document {
            name: "backup.check",
            major: 1,
            schema: schema_of::<crate::backup::CheckDoc>,
        },
        Document {
            name: "restore",
            major: 1,
            schema: schema_of::<crate::restore::RestoreDoc>,
        },
    ];
    core_doc::DOCUMENTS
        .iter()
        .copied()
        .chain(StoreCmd::documents())
        .chain(bigbrotr_census::CensusCmd::documents())
        .chain(own)
        .collect()
}
