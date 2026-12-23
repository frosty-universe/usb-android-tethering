//! The driver's own code (see build.rs), under the module names it uses for itself.
//! Each `use super::*` child below exposes private items to the fuzz targets.

#![allow(dead_code, unused_imports)]

macro_rules! copied {
    ($file:literal) => {
        include!(concat!(env!("OUT_DIR"), "/", $file));
    };
}

pub mod net {
    copied!("net.rs");
}

pub mod ncm {
    copied!("ncm.rs");

    pub fn from_ntb_parameters(p: &[u8], mps: usize) -> Option<Params> {
        Params::from_ntb_parameters(p, mps)
    }
}

pub mod rndis {
    copied!("rndis.rs");

    pub fn limits_from_init_cmplt(r: &[u8], mps: usize) -> TxLimits {
        let mut l = TxLimits {
            max_pkts: 1,
            max_xfer: 2048,
            align: 1,
            mps,
        };
        l.apply_init_cmplt(r);
        l
    }

    pub fn query_reply(r: &[u8]) -> Option<Vec<u8>> {
        parse_query_cmplt(r)
    }

    pub fn mac(b: &[u8]) -> Option<[u8; 6]> {
        unicast_mac(b)
    }

    pub fn keepalive_reply(r: &[u8]) -> Option<[u8; 16]> {
        keepalive_cmplt(r)
    }
}

pub mod dhcp {
    copied!("dhcp.rs");

    /// Plays `replies` to a client the way `acquire` does; `answer_xid` fixes up the
    /// transaction ID so the exchange gets past the first check.
    pub fn exchange<'a>(
        mac: [u8; 6],
        replies: impl Iterator<Item = (bool, &'a [u8])>,
        mut lease: impl FnMut(&Lease),
    ) {
        let mut client = Client::new(mac, u32::MAX);
        let mut elapsed = Duration::ZERO;
        for (answer_xid, reply) in replies {
            let Some((msg, timeout)) = client.transmit(elapsed) else {
                return;
            };
            assert!(msg.len() >= 300 && msg[0] == 1, "malformed request");
            assert!(timeout <= Duration::from_secs(4));
            elapsed += timeout;
            let mut reply = reply.to_vec();
            if answer_xid && reply.len() >= 8 {
                reply[4..8].copy_from_slice(&client.xid.to_be_bytes());
            }
            if let Step::Done(Ok(l)) = client.receive(&reply) {
                lease(&l);
                return;
            }
        }
    }

    /// Option bytes kept by the reply parser, and the lease it would yield.
    pub fn reply(p: &[u8], xid: u32) -> Option<(usize, Option<Lease>)> {
        let r = parse(p, xid)?;
        let kept = r.opts.values().map(Vec::len).sum();
        Some((kept, lease_from(&r, Ipv4Addr::UNSPECIFIED).ok()))
    }

    pub fn request(xid: u32, mac: [u8; 6]) -> Vec<u8> {
        build(DISCOVER, xid, mac, Ipv4Addr::UNSPECIFIED, &[])
    }
}

pub mod feth {
    use std::ops::Range;
    copied!("feth.rs");

    pub fn records(buf: &[u8], frames: &mut Vec<Range<usize>>) {
        parse_bpf(buf, frames);
    }
}

pub mod usbnet {
    use super::{ncm, rndis};
    use std::collections::HashMap;
    copied!("usbnet.rs");

    pub fn class_descriptors(extra: &[u8]) -> impl Iterator<Item = &[u8]> {
        cs_descriptors(extra)
    }

    pub fn union_interface(extra: &[u8]) -> Option<u8> {
        union_data_interface(extra)
    }

    pub fn ioreg(text: &str) -> Vec<(Key, bool)> {
        let seen = parse_ioreg(text);
        for &(key, ethernet) in &seen {
            assert!(has_interface(&seen, key) >= Some(ethernet));
        }
        seen
    }
}
