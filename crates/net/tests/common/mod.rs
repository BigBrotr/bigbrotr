//! What the net tests share.

// Each test binary uses a part of this module.
#![allow(dead_code, unused_imports)]

pub(crate) mod actor;
pub(crate) mod log;
pub(crate) mod meter;
pub(crate) mod raw;
pub(crate) mod socks;
pub(crate) mod tls;

use std::net::{IpAddr, Ipv4Addr};

use bigbrotr_net::dial::{Dns, Resolve};
pub(crate) use bigbrotr_replay::tap;

pub(crate) const LOOPBACK: IpAddr = IpAddr::V4(Ipv4Addr::LOCALHOST);

/// The resolver of a test: every host name is the address of `self`, most often `LOOPBACK`, where the relays of
/// the tests listen, one port each.
pub(crate) struct At(pub(crate) IpAddr);

impl Resolve for At {
    async fn lookup(&self, _host: &str) -> Result<Vec<IpAddr>, Dns> {
        Ok(vec![self.0])
    }
}
