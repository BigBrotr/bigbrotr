//! Every setting, once: its name, its type with its default, its help, and which services read it. From this table come
//! the struct, the file that `init` writes, `bigbrotr settings`, the reference page, what the pages show, and which
//! services start again after a change. A new setting is one entry here.

use bigbrotr_core::PubKey;
use bigbrotr_core::keep::{Events, Since};
use bigbrotr_core::pace::OwnHosts;
use bigbrotr_core::service::Service;
use bigbrotr_core::service::Service::{Census, Collect, Maintain, Serve};
use bigbrotr_core::url::{Network, RelayUrl};
use bigbrotr_net::addr;
use bigbrotr_serve::settings::{Access, Block, Origin, Surface};
use bigbrotr_store::disk::DiskFreeMin;

use super::fit::Parts;
use super::kinds::{Kinds, SearchKinds};
use super::value::{
    Auto, Contact, Database, Days, Folder, Item, KeyPath, Licence, Limit, Name, Nip05, Notify,
    Place, Port, Project, QuietHour, Relays, Site, Size, Target, Value, Whole, Wrong,
};

/// A table of the file.
pub(crate) struct Table {
    /// `collect`
    pub(crate) name: &'static str,
    /// What is in it, in some words.
    pub(crate) about: &'static str,
    pub(crate) rows: &'static [Row],
}

/// A setting.
pub(crate) struct Row {
    pub(crate) table: &'static str,
    pub(crate) name: &'static str,
    /// The lines of its help; the first ones, up to an empty line, stand above it in the file.
    pub(crate) help: &'static [&'static str],
    pub(crate) takes: fn() -> String,
    /// The services that read it from the file, and so start again when it changes.
    pub(crate) readers: &'static [Service],
    /// Few people need it: it is not in the file that `init` writes, and `settings --all` shows it.
    pub(crate) is_rare: bool,
    pub(crate) read: fn(&mut Settings, &Item<'_>) -> Result<(), Wrong>,
    /// As the file has it.
    pub(crate) write: fn(&Settings) -> String,
    /// As other people can see it.
    pub(crate) shown: fn(&Settings) -> String,
}

impl Row {
    /// `collect.relays`
    pub(crate) fn path(&self) -> String {
        format!("{}.{}", self.table, self.name)
    }

    /// The help as one text, with its paragraphs.
    pub(crate) fn about(&self) -> String {
        let lines = self.help.iter().map(|line| match line.trim() {
            "" => "\n\n",
            text => text,
        });
        let text = lines.collect::<Vec<_>>().join(" ");
        text.replace(" \n\n ", "\n\n")
    }

    /// The first paragraph of the help.
    pub(crate) fn short(&self) -> String {
        let text = self.about();
        text.split("\n\n").next().unwrap_or_default().to_owned()
    }

    pub(crate) fn default(&self) -> String {
        (self.write)(super::defaults())
    }
}

/// `table: Struct = "name" "what is in it" { /// help \n name: Type = default, for [readers]; … }`. `rare` before a name:
/// few people need it.
macro_rules! settings {
    (@rare) => { false };
    (@rare rare) => { true };
    ($($table:ident: $struct:ident = $name:literal $about:literal {
        $($(#[doc = $help:literal])+ $([$rare:ident])? $key:ident: $type:ty = $default:expr, $readers:expr;)+
    })+) => {
        /// The value of every setting: of the file, or its default.
        #[derive(Clone, Debug)]
        pub(crate) struct Settings { $(pub(crate) $table: $struct,)+ }

        $(
            #[doc = $about]
            #[derive(Clone, Debug)]
            pub(crate) struct $struct { $($(#[doc = $help])+ pub(crate) $key: $type,)+ }
        )+

        impl Default for Settings {
            fn default() -> Settings {
                Settings { $($table: $struct { $($key: $default,)+ },)+ }
            }
        }

        pub(crate) const TABLES: &[Table] = &[$(Table {
            name: $name,
            about: $about,
            rows: &[$(Row {
                table: $name,
                name: stringify!($key),
                help: &[$($help),+],
                takes: <$type as Value>::takes,
                readers: $readers,
                is_rare: settings!(@rare $($rare)?),
                read: |settings, item| {
                    settings.$table.$key = Value::read(item)?;
                    Ok(())
                },
                write: |settings| Value::write(&settings.$table.$key),
                shown: |settings| Value::shown(&settings.$table.$key),
            },)+],
        },)+];
    };
}

const ROLES: &[Service] = &[Collect, Census, Maintain, Serve];

settings! {
    collect: CollectSettings = "collect" "What it reads from relays" {
        /// The relays. "discovered": it starts from a list of known relays and finds the others by itself. A list: only
        /// these, as ["wss://relay.example.com"]. An empty list: none; the record holds what you import.
        relays: Relays = Relays::Discovered, ROLES;
        /// The networks. "tor" starts a Tor proxy, and with it the .onion relays are read too.
        networks: Vec<Network> = vec![Network::Clearnet], ROLES;
        /// Log in with the identity key at a relay that asks for it. That relay then knows who reads it.
        log_in: bool = false, &[Collect];
    }
    keep: KeepSettings = "keep" "What is stored, and for how long" {
        /// The events: "all" that the relays have, "new" from now on, those of the last months ("18mo"), from a day on
        /// ("2024-01-01"), or as many as fit in a room on the disk ("500GB"). With "all" none of them is ever removed.
        /// Anything shorter removes what is older, for good.
        ///
        /// Months are kept whole, and the newest 3 always stay. What a change of this table would take from a record that has
        /// events stays until you say yes: `bigbrotr keep` shows what would go, and asks.
        events: Events = Events::Since(Since::All), &[Collect, Maintain];
        /// The text of events: "all", or only that of the last months ("18mo") or from a day on ("2024-01-01"). Older events
        /// stay, without what they say.
        [rare] text: Since = Since::All, &[Collect, Maintain];
        /// A longer text is not stored, only that the event exists: "none" for no limit, or a size, as "16KiB". What people
        /// write to each other, as notes and articles, is always stored whole.
        text_max: Limit<false> = Limit(None), ROLES;
        /// How whole each kind is stored: "whole", "without text" or "not kept". For a kind ("7"), a range
        /// ("30000-30099") or a group: encrypted, regular, replaceable, addressable, and others for all the rest.
        ///
        /// The narrowest line counts. Ephemeral kinds (20000 to 29999) are not kept, except one that a line names. What was
        /// not kept does not come back by itself when a line keeps more.
        kinds: Kinds = Kinds::default(), ROLES;
    }
    search: SearchSettings = "search" "The search in the text of events" {
        /// The kinds that it reads: "text" (what people write), "all", "none" for no search, or a list, as [1, 30023]. Its
        /// index takes about as much disk as the text itself.
        kinds: SearchKinds = SearchKinds::Text, &[Maintain, Serve];
    }
    identity: IdentitySettings = "identity" "Who runs this installation" {
        /// Its name, on the pages and beside each number that somebody cites.
        name: Name = Name(None), ROLES;
        /// Where a relay can reach you: "https://…", "mailto:…" or "nostr:npub1…". Every relay sees it.
        contact: Contact = Contact(None), ROLES;
        /// Its NIP-05 name, as "_@example.org".
        nip05: Nip05 = Nip05(None), &[Collect, Census, Maintain];
        /// The licence of what it observed, for who gets an export, as "CC0-1.0".
        licence: Licence = Licence(None), &[];
    }
    machine: MachineSettings = "machine" "What it may use of this machine" {
        /// The memory of all its services together. "auto": half of this machine, or more when the relays need it, and at
        /// most three quarters.
        memory: Auto<Size> = Auto::Auto, &[];
        /// The processor cores. "auto": all but one.
        cores: Auto<Whole<1, 1_024>> = Auto::Auto, &[Maintain];
        /// The room of the disk that always stays free. "auto": what the engine needs for its own work, from the size of the
        /// largest month. Near it, first history waits, then everything.
        disk_free: DiskFreeMin = DiskFreeMin::Auto, &[Collect, Maintain];
        /// The folder of the data.
        ///
        /// To move it: stop, move the folder, write its new place here, then `bigbrotr apply --moved`.
        data: Folder = Folder("./data".to_owned()), &[];
        /// The most that the reading of the past takes of your connection, or "none" for no limit. New events come first and
        /// are not in it.
        bandwidth: Limit<true> = Limit(Some(5_000_000)), &[Collect];
        /// The most that it downloads in a month, or "none". Near it, relays that bring little are asked only each hour or
        /// each day.
        transfer_per_month: Limit<false> = Limit(None), &[Collect];
        /// The new connections to relays in a second. A home router can need fewer.
        new_connections_per_second: Whole<1, 1_000> = Whole(addr::NEW_CONNECTIONS_PER_SECOND), &[Collect, Census];
        /// The hosts of your own relays: there the limits that protect the relays of others do not hold.
        own_hosts: OwnHosts = OwnHosts::default(), &[Collect, Census, Serve];
        /// When the daily work starts, which makes reading slower for some minutes: in UTC, or with your offset.
        quiet_hour: QuietHour = QuietHour::default(), &[Maintain];
        /// The connections to relays at one time. "auto": one for each relay, as far as the memory goes.
        [rare] connections: Auto<Whole<1, 1_000_000>> = Auto::Auto, &[Collect];
        /// The questions about the past that wait for an answer at one relay.
        [rare] questions_at_once: Whole<1, 16> = Whole(default_questions()), &[Collect];
        /// How much of the reading of the past, in percent, goes into asking again what was read, for events that came to a
        /// relay late.
        [rare] read_again_percent: Whole<0, 100> = Whole(25), &[Collect];
        /// The memory of one service, in place of what it gets by itself, as { clickhouse = "8GB" }.
        [rare] memory_parts: Parts = Parts::default(), &[Collect, Maintain, Serve];
        /// The port of ClickHouse on this computer, for your own SQL tools.
        [rare] sql_port: Port = Whole(8_123), &[];
        /// The name of its Docker Compose project, which names the containers. Another one for a second installation.
        [rare] project: Project = Project("bigbrotr".to_owned()), &[Maintain];
        /// The addresses of the network between `serve` and its proxy, when another network has these.
        [rare] edge_subnet: Block = Block::EDGE, &[];
        /// IPv6 in its networks. A host without IPv6 can need false.
        [rare] ipv6: bool = true, &[];
        /// The largest packet of its networks. A tunnel, as a VPN, can need less.
        [rare] mtu: Whole<1_280, 9_000> = Whole(1_280), &[];
    }
    serve: ServeSettings = "serve" "Its pages, its API and its relay" {
        /// Who can read. "private": only who has a token or a login link (`bigbrotr login-link`). "public": everyone; a token is
        /// then needed only for what is about this machine.
        access: Access = Access::Private, &[Census, Serve];
        /// What it opens: the pages ("web"), the API ("api") and the archive as a Nostr relay ("relay").
        doors: Vec<Surface> = Surface::ALL.to_vec(), ROLES;
        /// The address at which other people open it, as "https://observatory.example.org". Its relay is at /relay there.
        url: Site = Site::default(), ROLES;
        /// Make the certificate of that address and answer on the ports 80 and 443, which must reach this machine.
        https: bool = false, &[Serve];
        /// The port of the pages on this computer.
        port: Port = Whole(7_070), &[Serve];
        /// The address of your own proxy, when one stands in front: it says who the visitor is.
        trusted_proxies: Vec<Block> = Vec::new(), &[Serve];
        /// How many days back the newest events can be read in the order in which they came.
        arrivals: Days<1> = Days(35), &[Maintain];
        /// Web pages of yours that can use this installation with a token from the browser of a visitor. In public mode every
        /// page can read without one.
        [rare] allowed_origins: Vec<Origin> = Vec::new(), &[Serve];
    }
    backup: BackupSettings = "backup" "A copy at another place" {
        /// Where a copy goes each night: "file:///mnt/usb/bigbrotr", or "s3://bucket/folder" with its login in
        /// secrets/backup_credentials. Empty: no copy.
        to: Target = Target(None), &[Maintain];
        /// How many nights back a restore can go.
        days: Days<7> = Days(30), &[Maintain];
    }
    alerts: AlertSettings = "alerts" "How it calls you" {
        /// Which alerts are messages, when secrets/notify_url has an address: "action" (those on which you must act) or "all".
        notify: Notify = Notify::Action, &[Maintain];
        /// Start a Prometheus that keeps its metrics.
        prometheus: bool = false, &[];
    }
    rank: RankSettings = "rank" "The ranking of people, from your point of view" {
        /// The keys of people that you trust, as your own: the ranking starts from them. None: no ranking.
        seeds: Vec<PubKey> = Vec::new(), ROLES;
        /// Publish the ranking (NIP-85), signed with secrets/nip85_key: your relay gives it, and it goes to `publish_to`.
        publish: bool = false, ROLES;
        /// The relays that get it.
        publish_to: Vec<RelayUrl> = Vec::new(), ROLES;
    }
    census: CensusSettings = "census" "What it measures of the relays" {
        /// Relays that are always up: when all of them are silent, your own network is down and not the relays. Empty: it
        /// takes some known ones.
        [rare] canary: Vec<RelayUrl> = Vec::new(), &[Census];
        /// Send one short-lived event to each relay to see if it takes it.
        [rare] write_probe: bool = false, &[Census];
        /// The file of a place database, as of MaxMind or DB-IP, for the country of each relay.
        [rare] geo_database: Database = Database(None), ROLES;
        /// The file of a network database, for the network of each relay.
        [rare] asn_database: Database = Database(None), ROLES;
    }
    monitor: MonitorSettings = "monitor" "What it says of the relays to others (NIP-66)" {
        /// Publish what it knows of each relay that answers: one event an hour for each, signed. Your relay gives them, and
        /// they go to `publish_to`.
        [rare] publish: bool = false, ROLES;
        /// The relays that get them.
        [rare] publish_to: Vec<RelayUrl> = Vec::new(), &[Collect, Serve];
        /// From where it sees them: "auto" by the place database, a geohash of 2 letters, or "" for not said.
        [rare] place: Place = Place::Auto, &[Collect, Census];
        /// A key of its own in secrets/ that signs them. Empty: the identity key.
        [rare] key_file: KeyPath = KeyPath(None), &[Collect];
    }
}

fn default_questions() -> u32 {
    u32::try_from(addr::QUESTIONS_AT_ONCE).unwrap_or(1)
}
