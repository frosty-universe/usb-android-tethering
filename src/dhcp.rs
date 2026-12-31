//! Tiny DHCPv4 client (RFC 2131) run over the RNDIS link.

use crate::net::{self, BROADCAST, ETHERTYPE_IPV4};
use crate::tether::Link;
use anyhow::{Result, bail};
use std::collections::HashMap;
use std::net::Ipv4Addr;
use std::sync::mpsc::{Receiver, RecvTimeoutError};
use std::time::{Duration, Instant};

const DISCOVER: u8 = 1;
const OFFER: u8 = 2;
const REQUEST: u8 = 3;
const ACK: u8 = 5;
const NAK: u8 = 6;
const MAGIC: [u8; 4] = [99, 130, 83, 99];
/// No new DISCOVER is sent after this long without a lease.
const BUDGET: Duration = Duration::from_secs(24);
/// REQUESTs sent for one offer before going back to DISCOVER (RFC 2131 §4.4.1).
const REQUEST_SENDS: u32 = 4;

/// Wait after the `n`th send (from 0). Short: a phone that has only just switched tethering on
/// often misses the first DISCOVER, and on a cable to one phone nobody else pays for a retry.
fn retry_timeout(n: u32) -> Duration {
    Duration::from_millis(500 << n.min(1))
}

#[derive(Clone, Debug)]
pub struct Lease {
    pub ip: Ipv4Addr,
    pub mask: Ipv4Addr,
    pub router: Ipv4Addr,
    pub dns: Vec<Ipv4Addr>,
    pub mtu: Option<u16>,
}

struct Reply {
    msg_type: u8,
    yiaddr: Ipv4Addr,
    opts: HashMap<u8, Vec<u8>>,
}

fn build(
    msg_type: u8,
    xid: u32,
    mac: [u8; 6],
    ciaddr: Ipv4Addr,
    extra: &[(u8, Vec<u8>)],
) -> Vec<u8> {
    let mut m = vec![0u8; 236];
    m[0] = 1; // BOOTREQUEST
    m[1] = 1; // Ethernet
    m[2] = 6;
    m[4..8].copy_from_slice(&xid.to_be_bytes());
    if ciaddr.is_unspecified() {
        m[10] = 0x80; // ask the server to broadcast replies: we have no address yet
    }
    m[12..16].copy_from_slice(&ciaddr.octets());
    m[28..34].copy_from_slice(&mac);
    m.extend_from_slice(&MAGIC);
    m.extend_from_slice(&[53, 1, msg_type]);
    let mut cid = vec![1u8];
    cid.extend_from_slice(&mac);
    m.extend_from_slice(&[61, cid.len() as u8]);
    m.extend_from_slice(&cid);
    // Request the options used to build the lease.
    m.extend_from_slice(&[55, 8, 1, 3, 6, 26, 51, 54, 58, 59]);
    for (code, val) in extra {
        m.extend_from_slice(&[*code, val.len() as u8]);
        m.extend_from_slice(val);
    }
    m.push(255);
    if m.len() < 300 {
        m.resize(300, 0);
    }
    m
}

fn parse(p: &[u8], xid: u32) -> Option<Reply> {
    if p.len() < 240 || p[0] != 2 || p[4..8] != xid.to_be_bytes() || p[236..240] != MAGIC {
        return None;
    }
    let mut opts = HashMap::new();
    let mut i = 240;
    while i < p.len() {
        match p[i] {
            0 => i += 1,
            255 => break,
            code => {
                // A truncated option ends the list; what came before it is still usable.
                let Some(&len) = p.get(i + 1) else { break };
                let len = usize::from(len);
                let Some(val) = p.get(i + 2..i + 2 + len) else {
                    break;
                };
                opts.insert(code, val.to_vec());
                i += 2 + len;
            }
        }
    }
    Some(Reply {
        msg_type: *opts.get(&53)?.first()?,
        yiaddr: Ipv4Addr::new(p[16], p[17], p[18], p[19]),
        opts,
    })
}

fn addr(o: &HashMap<u8, Vec<u8>>, code: u8) -> Option<Ipv4Addr> {
    let v = o.get(&code)?;
    (v.len() >= 4).then(|| Ipv4Addr::new(v[0], v[1], v[2], v[3]))
}

fn lease_from(r: &Reply, fallback_server: Ipv4Addr) -> Result<Lease> {
    let server = addr(&r.opts, 54).unwrap_or(fallback_server);
    let router = addr(&r.opts, 3).unwrap_or(server);
    if r.yiaddr.is_unspecified() || router.is_unspecified() {
        bail!("DHCP ACK without address or router");
    }
    let dns = r
        .opts
        .get(&6)
        .map(|v| {
            v.as_chunks::<4>()
                .0
                .iter()
                .map(|c| Ipv4Addr::new(c[0], c[1], c[2], c[3]))
                .collect()
        })
        .filter(|v: &Vec<_>| !v.is_empty())
        .unwrap_or_else(|| vec![router]);
    let mtu = r
        .opts
        .get(&26)
        .filter(|v| v.len() == 2)
        .map(|v| u16::from_be_bytes([v[0], v[1]]))
        // Below the RFC 2132 minimum it is noise; clamping it would cripple the link.
        .filter(|&mtu| mtu >= 68);
    Ok(Lease {
        ip: r.yiaddr,
        mask: addr(&r.opts, 1).unwrap_or(Ipv4Addr::new(255, 255, 255, 0)),
        router,
        dns,
        mtu,
    })
}

struct Offer {
    ip: Ipv4Addr,
    server: Option<Ipv4Addr>,
}

/// What to do after a datagram from the phone.
pub(crate) enum Step {
    Wait,
    SendNow,
    Done(Result<Lease>),
}

/// The DISCOVER → OFFER → REQUEST → ACK exchange, free of I/O.
pub(crate) struct Client {
    mac: [u8; 6],
    /// Kept across retransmissions so a slow reply still counts; changed on every restart so a
    /// late ACK or NAK can't answer a newer REQUEST.
    xid: u32,
    /// `Some` while requesting that offer.
    offer: Option<Offer>,
    sends: u32,
}

impl Client {
    pub(crate) fn new(mac: [u8; 6], xid: u32) -> Self {
        Client {
            mac,
            xid,
            offer: None,
            sends: 0,
        }
    }

    fn restart(&mut self) {
        self.offer = None;
        self.xid = self.xid.wrapping_add(1);
    }

    /// The next message to broadcast and how long to wait for its answer; `None` gives up.
    pub(crate) fn transmit(&mut self, elapsed: Duration) -> Option<(Vec<u8>, Duration)> {
        if self.offer.is_some() && self.sends >= REQUEST_SENDS {
            self.restart();
            self.sends = 0;
        }
        let (msg_type, extra) = match &self.offer {
            None if elapsed >= BUDGET => return None,
            None => (DISCOVER, Vec::new()),
            Some(o) => {
                let mut extra = vec![(50, o.ip.octets().to_vec())];
                if let Some(server) = o.server {
                    extra.push((54, server.octets().to_vec()));
                }
                (REQUEST, extra)
            }
        };
        let timeout = retry_timeout(self.sends);
        self.sends += 1;
        let msg = build(msg_type, self.xid, self.mac, Ipv4Addr::UNSPECIFIED, &extra);
        Some((msg, timeout))
    }

    pub(crate) fn receive(&mut self, p: &[u8]) -> Step {
        let Some(r) = parse(p, self.xid) else {
            return Step::Wait;
        };
        match (&self.offer, r.msg_type) {
            (None, OFFER) => {
                let server = addr(&r.opts, 54);
                log::debug!(
                    "DHCP offer {} from {}",
                    r.yiaddr,
                    server.unwrap_or(Ipv4Addr::UNSPECIFIED)
                );
                self.offer = Some(Offer {
                    ip: r.yiaddr,
                    server,
                });
                self.sends = 0;
                Step::SendNow
            }
            (Some(o), ACK) => Step::Done(lease_from(&r, o.server.unwrap_or(Ipv4Addr::UNSPECIFIED))),
            (Some(_), NAK) => {
                log::debug!("DHCP NAK, restarting");
                // The next DISCOVER waits out this timeout, so a refusing server isn't hammered.
                self.restart();
                Step::Wait
            }
            _ => Step::Wait,
        }
    }
}

fn broadcast(link: &Link, payload: &[u8]) -> Result<()> {
    let ip = net::udp_ipv4(Ipv4Addr::UNSPECIFIED, Ipv4Addr::BROADCAST, 68, 67, payload);
    link.dev
        .send_frame(&net::eth_frame(BROADCAST, link.mac, ETHERTYPE_IPV4, &ip))
}

/// DISCOVER → OFFER → REQUEST → ACK.
pub fn acquire(link: &Link, rx: &Receiver<Vec<u8>>) -> Result<Lease> {
    let mut client = Client::new(link.mac, unsafe { libc::arc4random() });
    let started = Instant::now();
    while link.is_alive() {
        let Some((msg, timeout)) = client.transmit(started.elapsed()) else {
            break;
        };
        log::debug!("DHCP send, waiting {timeout:?}");
        broadcast(link, &msg)?;
        let deadline = Instant::now() + timeout;
        while link.is_alive() {
            let Some(left) = deadline.checked_duration_since(Instant::now()) else {
                break;
            };
            // Nothing wakes the channel when the link dies, so look every 250 ms.
            match rx.recv_timeout(left.min(Duration::from_millis(250))) {
                Ok(p) => match client.receive(&p) {
                    Step::Wait => {}
                    Step::SendNow => break,
                    Step::Done(lease) => return lease,
                },
                Err(RecvTimeoutError::Timeout) => {}
                Err(RecvTimeoutError::Disconnected) => bail!("DHCP receive channel closed"),
            }
        }
    }
    bail!(no_lease(link.is_alive()))
}

/// An unplug or stop must not be reported as a phone with tethering switched off.
fn no_lease(link_alive: bool) -> &'static str {
    if link_alive {
        "no DHCP lease from the phone — turn USB tethering off and on, or replug the phone"
    } else {
        "DHCP check interrupted: the phone disconnected or the driver is stopping"
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parse_ack() {
        let xid = 0x1234_5678;
        let mut p = build(ACK, xid, [2, 0, 0, 0, 0, 1], Ipv4Addr::UNSPECIFIED, &[]);
        p[0] = 2;
        p[16..20].copy_from_slice(&[192, 168, 42, 77]);
        // Replace options after the magic cookie.
        p.truncate(240);
        p.extend_from_slice(&[53, 1, ACK, 1, 4, 255, 255, 255, 0, 3, 4, 192, 168, 42, 129]);
        p.extend_from_slice(&[
            6, 8, 8, 8, 8, 8, 1, 1, 1, 1, 51, 4, 0, 0, 0x0e, 0x10, 54, 4, 192, 168, 42, 129, 255,
        ]);
        let r = parse(&p, xid).unwrap();
        let l = lease_from(&r, Ipv4Addr::UNSPECIFIED).unwrap();
        assert_eq!(l.ip, Ipv4Addr::new(192, 168, 42, 77));
        assert_eq!(l.router, Ipv4Addr::new(192, 168, 42, 129));
        assert_eq!(
            l.dns,
            vec![Ipv4Addr::new(8, 8, 8, 8), Ipv4Addr::new(1, 1, 1, 1)]
        );
        assert!(parse(&p, xid + 1).is_none());
    }

    const MAC: [u8; 6] = [2, 0, 0, 0, 0, 1];
    const PHONE: [u8; 4] = [192, 168, 42, 129];

    fn reply(msg_type: u8, xid: u32, opts: &[u8]) -> Vec<u8> {
        let mut p = build(msg_type, xid, MAC, Ipv4Addr::UNSPECIFIED, &[]);
        p[0] = 2;
        p[16..20].copy_from_slice(&[192, 168, 42, 77]);
        p.truncate(240);
        p.extend_from_slice(&[53, 1, msg_type, 54, 4]);
        p.extend_from_slice(&PHONE);
        p.extend_from_slice(opts);
        p
    }

    fn sent(msg: &[u8]) -> (u8, u32) {
        assert_eq!(msg[240..242], [53, 1]);
        (msg[242], u32::from_be_bytes(msg[4..8].try_into().unwrap()))
    }

    #[test]
    fn interrupted_check_does_not_blame_tethering() {
        assert!(no_lease(true).contains("tethering"));
        assert!(!no_lease(false).contains("tethering"));
    }

    #[test]
    fn retry_schedule_starts_short_and_caps() {
        let ms: Vec<u128> = (0..6).map(|n| retry_timeout(n).as_millis()).collect();
        assert_eq!(ms, [500, 1000, 1000, 1000, 1000, 1000]);
        assert_eq!(retry_timeout(u32::MAX), Duration::from_secs(1));
    }

    #[test]
    fn silent_phone_gets_one_xid_for_the_whole_budget() {
        let mut c = Client::new(MAC, 7);
        let mut elapsed = Duration::ZERO;
        while let Some((msg, timeout)) = c.transmit(elapsed) {
            assert_eq!(sent(&msg), (DISCOVER, 7));
            elapsed += timeout;
        }
        assert!(elapsed >= Duration::from_secs(24), "{elapsed:?}");
    }

    #[test]
    fn late_offer_is_accepted_and_request_retransmitted() {
        let mut c = Client::new(MAC, 7);
        c.transmit(Duration::ZERO).unwrap();
        c.transmit(Duration::from_millis(500)).unwrap();
        assert!(matches!(c.receive(&reply(OFFER, 7, &[255])), Step::SendNow));
        for n in 0..REQUEST_SENDS {
            let (msg, timeout) = c.transmit(BUDGET).unwrap();
            assert_eq!(sent(&msg), (REQUEST, 7));
            assert_eq!(timeout, retry_timeout(n));
            // A duplicate OFFER must not restart the REQUEST.
            assert!(matches!(c.receive(&reply(OFFER, 7, &[255])), Step::Wait));
        }
        let Step::Done(Ok(lease)) = c.receive(&reply(ACK, 7, &[255])) else {
            panic!("no lease");
        };
        assert_eq!(lease.ip, Ipv4Addr::new(192, 168, 42, 77));
        assert_eq!(lease.router, Ipv4Addr::from(PHONE));
    }

    #[test]
    fn unanswered_request_returns_to_discover_with_new_xid() {
        let mut c = Client::new(MAC, 7);
        c.transmit(Duration::ZERO).unwrap();
        c.receive(&reply(OFFER, 7, &[255]));
        for _ in 0..REQUEST_SENDS {
            c.transmit(Duration::ZERO).unwrap();
        }
        let (msg, timeout) = c.transmit(Duration::from_secs(8)).unwrap();
        assert_eq!(sent(&msg), (DISCOVER, 8));
        assert_eq!(timeout, retry_timeout(0));
        assert!(matches!(c.receive(&reply(NAK, 7, &[255])), Step::Wait));
        assert!(matches!(c.receive(&reply(ACK, 7, &[255])), Step::Wait));
    }

    #[test]
    fn nak_restarts_and_stale_replies_are_ignored() {
        let mut c = Client::new(MAC, 7);
        c.transmit(Duration::ZERO).unwrap();
        // A NAK before any REQUEST means nothing.
        assert!(matches!(c.receive(&reply(NAK, 7, &[255])), Step::Wait));
        assert_eq!(c.xid, 7);
        c.receive(&reply(OFFER, 7, &[255]));
        c.transmit(Duration::ZERO).unwrap();
        assert!(matches!(c.receive(&reply(NAK, 7, &[255])), Step::Wait));
        let (msg, _) = c.transmit(Duration::from_millis(500)).unwrap();
        assert_eq!(sent(&msg), (DISCOVER, 8));
        assert!(matches!(c.receive(&reply(OFFER, 7, &[255])), Step::Wait));
        assert!(matches!(c.receive(&reply(OFFER, 8, &[255])), Step::SendNow));
        c.transmit(Duration::ZERO).unwrap();
        assert!(matches!(c.receive(&reply(NAK, 7, &[255])), Step::Wait));
        assert!(c.offer.is_some());
    }

    #[test]
    fn truncated_trailing_option_keeps_the_reply() {
        for tail in [&[12u8][..], &[12, 200, b'x']] {
            let r = parse(&reply(OFFER, 7, tail), 7).expect("reply dropped");
            assert_eq!(r.msg_type, OFFER);
            assert_eq!(addr(&r.opts, 54), Some(Ipv4Addr::from(PHONE)));
        }
    }

    #[test]
    fn nonsense_mtu_is_ignored() {
        let mtu = |v: u16| {
            let [a, b] = v.to_be_bytes();
            let r = parse(&reply(ACK, 7, &[26, 2, a, b, 255]), 7).unwrap();
            lease_from(&r, Ipv4Addr::UNSPECIFIED).unwrap().mtu
        };
        assert_eq!(mtu(0), None);
        assert_eq!(mtu(67), None);
        assert_eq!(mtu(68), Some(68));
        assert_eq!(mtu(65535), Some(65535));
    }
}
