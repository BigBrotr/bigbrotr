//! `bigbrotr-replay serve` (docs/spec/code.md#replay-serve): the signed events of a file as relays, for an installation
//! that is to collect what a script made and signed itself.

use std::io::{self, BufRead, BufReader};
use std::net::{Ipv4Addr, SocketAddr};
use std::path::PathBuf;

use bigbrotr_core::verify::admit;
use bigbrotr_core::{Event, KindPolicy, Level};

use crate::fixtures::received;
use crate::{Config, Handle, Rate, ServedLog, Server};

#[derive(clap::Args, Clone, Debug)]
pub struct Args {
    /// The signed events: a NIP-01 event in JSON on each line.
    #[arg(long)]
    pub events: PathBuf,
    /// How many relays there are, each with every event of the file.
    #[arg(long, default_value_t = 1, value_parser = clap::value_parser!(u16).range(1..))]
    pub relays: u16,
    /// Where they listen: /r0 is the first one, /r1 the next.
    #[arg(long, default_value_t = SocketAddr::from((Ipv4Addr::LOCALHOST, 7777)))]
    pub listen: SocketAddr,
    /// Writes a line for each copy that a relay sent: its address, the id, how it left, the Unix time in ms.
    #[arg(long)]
    pub served_log: Option<PathBuf>,
}

/// Starts the relays. `InvalidData`: a line that holds no event with its own id and signature, by its number, and then
/// no relay starts.
pub async fn start(args: &Args) -> io::Result<Handle> {
    let corpus = events(args)?;
    let served_log = args.served_log.as_deref().map(ServedLog::create);
    let config = Config {
        corpus,
        relays: args.relays.into(),
        rate: Rate::off(),
        hostile: Vec::new(),
        classes: Vec::new(),
        served_log: served_log.transpose()?,
    };
    Server::spawn_beside(args.listen, config).await
}

fn events(args: &Args) -> io::Result<Vec<Event>> {
    let all = KindPolicy::all(Level::Full);
    let lines = BufReader::new(std::fs::File::open(&args.events)?).split(b'\n');
    let event = |(n, line): (usize, io::Result<Vec<u8>>)| {
        let refused = |why: &str| {
            let at = format!("{}, line {}: {why}", args.events.display(), n + 1);
            io::Error::new(io::ErrorKind::InvalidData, at)
        };
        let line = received(line?).ok_or_else(|| refused("too_large"))?;
        let admitted = admit(&line, &all, u32::MAX, |_| None);
        admitted
            .map(|a| a.event().clone())
            .map_err(|why| refused(why.reason()))
    };
    lines.enumerate().map(event).collect()
}
