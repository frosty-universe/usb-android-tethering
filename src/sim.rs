//! A simulated phone for tests: the device side of the tethering protocols, in memory.
//! It reads and writes the wire formats from the specs, never through our own parsers.

use crate::dhcp::{Client, Lease, Step};
use crate::ncm::Params;
use crate::net::{self, BROADCAST, ETH_HDR, ETHERTYPE_IPV4};
use crate::rndis::{HOST_MAX_TRANSFER, TxLimits};
use crate::tether;
use crate::usbnet::Framing;
use std::net::Ipv4Addr;
use std::time::Duration;

const MAC: [u8; 6] = [2, 0, 0, 0, 0, 1];
const PHONE_MAC: [u8; 6] = [2, 0, 0, 0, 0, 2];
const PHONE_IP: [u8; 4] = [192, 168, 42, 129];
const LEASED: [u8; 4] = [192, 168, 42, 77];
const MAGIC: [u8; 4] = [99, 130, 83, 99];

/// xorshift64*: fixed seeds keep every failure reproducible.
struct Rng(u64);

impl Rng {
    fn next(&mut self) -> u64 {
        self.0 ^= self.0 >> 12;
        self.0 ^= self.0 << 25;
        self.0 ^= self.0 >> 27;
        self.0.wrapping_mul(0x2545_F491_4F6C_DD1D)
    }

    fn below(&mut self, n: usize) -> usize {
        (self.next() % n as u64) as usize
    }

    fn pick<const N: usize>(&mut self, v: [usize; N]) -> usize {
        v[self.below(N)]
    }
}

fn le16(b: &[u8], at: usize) -> usize {
    u16::from_le_bytes(b[at..at + 2].try_into().unwrap()).into()
}

fn le32(b: &[u8], at: usize) -> usize {
    u32::from_le_bytes(b[at..at + 4].try_into().unwrap()) as usize
}

fn put16(b: &mut [u8], at: usize, v: usize) {
    b[at..at + 2].copy_from_slice(&u16::try_from(v).unwrap().to_le_bytes());
}

fn put32(b: &mut [u8], at: usize, v: usize) {
    b[at..at + 4].copy_from_slice(&u32::try_from(v).unwrap().to_le_bytes());
}

fn crc32(data: &[u8]) -> u32 {
    !data.iter().fold(!0u32, |c, &byte| {
        (0..8).fold(c ^ u32::from(byte), |c, _| {
            (c >> 1) ^ (0xEDB8_8320 & (c & 1).wrapping_neg())
        })
    })
}

/// What the phone announced about the transfers it accepts.
#[derive(Clone, Copy)]
enum Wire {
    Rndis {
        max_pkts: usize,
        max_xfer: usize,
        align: usize,
    },
    /// The NTB parameters of CDC NCM 1.0, table 6-3, for the OUT direction.
    Ncm {
        out_max: usize,
        divisor: usize,
        remainder: usize,
        ndp_align: usize,
        max_datagrams: usize,
    },
    Ecm,
}

#[derive(Default)]
struct DhcpFaults {
    /// The phone does not hear this many messages.
    lose: usize,
    delay: Duration,
    duplicate_offer: bool,
    /// Refuse this many REQUESTs.
    nak: usize,
}

struct Phone {
    wire: Wire,
    mps: usize,
    sequence: u16,
    last_sequence: Option<usize>,
    rng: Rng,
    dhcp: DhcpFaults,
}

impl Phone {
    fn new(wire: Wire, mps: usize, seed: u64) -> Self {
        Phone {
            wire,
            mps,
            sequence: 0xfffe, // wraps during the test
            last_sequence: None,
            rng: Rng(seed),
            dhcp: DhcpFaults::default(),
        }
    }

    /// The host side as configured from what this phone announced.
    fn host(&self) -> Framing {
        let mps = self.mps;
        match self.wire {
            Wire::Rndis {
                max_pkts,
                max_xfer,
                align,
            } => Framing::Rndis(TxLimits {
                max_pkts,
                max_xfer,
                align,
                mps,
            }),
            Wire::Ncm {
                out_max,
                divisor,
                remainder,
                ndp_align,
                max_datagrams,
            } => Framing::Ncm(Params {
                in_max: 16384,
                out_max,
                out_divisor: divisor,
                // Params wants the datagram's residue; the wire gives the payload's.
                out_remainder: (remainder + divisor - ETH_HDR % divisor) % divisor,
                out_ndp_align: ndp_align,
                out_max_datagrams: max_datagrams,
                mps,
            }),
            Wire::Ecm => Framing::Ecm { mps, mtu: 1500 },
        }
    }

    /// One bulk-OUT transfer from the host, checked as strictly as a gadget may check it.
    fn unpack(&mut self, t: &[u8]) -> Vec<Vec<u8>> {
        if !matches!(self.wire, Wire::Ecm) {
            assert_ne!(t.len() % self.mps, 0, "would need a zero-length packet");
        }
        let mut frames = Vec::new();
        match self.wire {
            Wire::Rndis {
                max_pkts,
                max_xfer,
                align,
            } => {
                assert!(t.len() <= max_xfer);
                let mut at = 0;
                while at < t.len() {
                    assert_eq!(at % align, 0, "misaligned message");
                    let m = &t[at..];
                    let (len, off, n) = (le32(m, 4), le32(m, 8), le32(m, 12));
                    assert_eq!(le32(m, 0), 1, "REMOTE_NDIS_PACKET_MSG");
                    assert!(m[16..44].iter().all(|&b| b == 0), "OOB, per-packet info");
                    assert!(off >= 36 && 8 + off + n <= len && len <= m.len());
                    frames.push(m[8 + off..8 + off + n].to_vec());
                    at += len;
                }
                assert!(frames.len() <= max_pkts);
            }
            Wire::Ncm {
                out_max,
                divisor,
                remainder,
                ndp_align,
                max_datagrams,
            } => {
                assert!(t.len() <= out_max);
                assert_eq!(&t[0..4], b"NCMH");
                assert_eq!((le16(t, 4), le16(t, 8)), (12, t.len()));
                assert_ne!(self.last_sequence.replace(le16(t, 6)), Some(le16(t, 6)));
                let ndp = le16(t, 10);
                assert!(ndp >= 12 && ndp.is_multiple_of(ndp_align));
                assert_eq!(&t[ndp..ndp + 4], b"NCM0");
                let len = le16(t, ndp + 4);
                assert!(len >= 16 && len.is_multiple_of(4) && ndp + len <= t.len());
                assert_eq!(le16(t, ndp + 6), 0);
                assert_eq!(le32(t, ndp + len - 4), 0, "terminator entry");
                let mut end = 12;
                for e in (ndp + 8..ndp + len - 4).step_by(4) {
                    let (idx, n) = (le16(t, e), le16(t, e + 2));
                    assert!(idx >= end && n >= ETH_HDR && idx + n <= ndp, "overlap");
                    assert_eq!((idx + ETH_HDR) % divisor, remainder, "payload residue");
                    frames.push(t[idx..idx + n].to_vec());
                    end = idx + n;
                }
                assert!(frames.len() <= max_datagrams);
            }
            Wire::Ecm => frames.push(t.to_vec()),
        }
        frames
    }

    /// Packs frames into bulk-IN transfers, cut at limits the host did not choose.
    fn pack(&mut self, frames: &[Vec<u8>]) -> Vec<Vec<u8>> {
        let mut out = Vec::new();
        let mut i = 0;
        while i < frames.len() {
            let limit = 2048 + self.rng.below(HOST_MAX_TRANSFER as usize - 2048);
            let mut count = 0;
            let mut bytes = 64;
            while let Some(f) = frames.get(i + count) {
                // Worst case per frame: header, padding, CRC and its share of an NDP.
                bytes += f.len() + 160;
                if count > 0 && (bytes > limit || matches!(self.wire, Wire::Ecm)) {
                    break;
                }
                count += 1;
            }
            let batch = &frames[i..i + count];
            out.push(match self.wire {
                Wire::Rndis { .. } => self.rndis(batch),
                Wire::Ncm { .. } => self.ntb(batch),
                Wire::Ecm => {
                    let mut t = batch[0].clone();
                    if t.len().is_multiple_of(self.mps) {
                        t.push(0);
                    }
                    t
                }
            });
            i += count;
        }
        out
    }

    fn rndis(&mut self, frames: &[Vec<u8>]) -> Vec<u8> {
        let align = 1 << self.rng.below(8);
        let mut t = Vec::new();
        for f in frames {
            let len = (44 + f.len()).next_multiple_of(align);
            let mut m = vec![0xAA; len];
            m[..44].fill(0);
            put32(&mut m, 0, 1);
            put32(&mut m, 4, len);
            put32(&mut m, 8, 36);
            put32(&mut m, 12, f.len());
            m[44..44 + f.len()].copy_from_slice(f);
            t.extend_from_slice(&m);
        }
        // Linux's gadget adds one byte outside any message instead of a zero-length packet.
        if t.len().is_multiple_of(self.mps) {
            t.push(0);
        }
        t
    }

    /// An NTB16 with NCM0 or NCM1 (CRC) tables, chained forward, before or after their data.
    fn ntb(&mut self, frames: &[Vec<u8>]) -> Vec<u8> {
        let crc = self.rng.below(2) == 1;
        let table_first = self.rng.below(2) == 1;
        let divisor = self.rng.pick([4, 8, 16, 32]);
        let remainder = 1 + self.rng.below(divisor - 1);
        let tables = 1 + self.rng.below(frames.len().min(4));
        let mut t = vec![0u8; 12];
        let mut link = 10; // where the offset of the next table goes
        for group in frames.chunks(frames.len().div_ceil(tables)) {
            let len = 8 + 4 * (group.len() + 1);
            let reserve = |t: &mut Vec<u8>| {
                let at = t.len().next_multiple_of(4);
                t.resize(at + len, 0);
                at
            };
            let early = table_first.then(|| reserve(&mut t));
            let mut entries = Vec::new();
            for f in group {
                let mut at = t.len();
                while (at + ETH_HDR) % divisor != remainder {
                    at += 1;
                }
                t.resize(at, 0x55);
                t.extend_from_slice(f);
                if crc {
                    t.extend_from_slice(&crc32(f).to_le_bytes());
                }
                entries.push((at, t.len() - at));
            }
            let ndp = early.unwrap_or_else(|| reserve(&mut t));
            t[ndp..ndp + 4].copy_from_slice(if crc { b"NCM1" } else { b"NCM0" });
            put16(&mut t, ndp + 4, len);
            for (k, (at, n)) in entries.into_iter().enumerate() {
                put16(&mut t, ndp + 8 + 4 * k, at);
                put16(&mut t, ndp + 10 + 4 * k, n);
            }
            put16(&mut t, link, ndp);
            link = ndp + 6;
        }
        t[..4].copy_from_slice(b"NCMH");
        put16(&mut t, 4, 12);
        put16(&mut t, 6, self.sequence.into());
        self.sequence = self.sequence.wrapping_add(1);
        // wBlockLength 0 means "ends with the short packet" (NCM 1.0, 3.2.1).
        let block = if self.rng.below(4) == 0 { 0 } else { t.len() };
        put16(&mut t, 8, block);
        t
    }

    /// The DHCP server: each answer is an Ethernet frame and how late it arrives.
    fn dhcp(&mut self, frame: &[u8]) -> Vec<(Duration, Vec<u8>)> {
        assert_eq!(frame[..6], BROADCAST);
        assert_eq!(frame[12..14], [8, 0]);
        let ip = &frame[ETH_HDR..];
        assert_eq!((ip[0], ip[9]), (0x45, 17));
        assert_eq!(net::checksum(&ip[..20]), 0, "IPv4 header checksum");
        let total = usize::from(u16::from_be_bytes([ip[2], ip[3]]));
        let udp = &ip[20..total];
        assert_eq!(udp[..4], [0, 68, 0, 67]);
        assert_eq!(usize::from(u16::from_be_bytes([udp[4], udp[5]])), udp.len());
        let req = &udp[8..];
        assert_eq!((req[0], &req[236..240]), (1, &MAGIC[..]));
        if self.dhcp.lose > 0 {
            self.dhcp.lose -= 1;
            return Vec::new();
        }
        let mut opts = &req[240..];
        let mut kind = 0;
        while let [code, len, rest @ ..] = opts {
            if *code == 255 {
                break;
            }
            let (val, tail) = rest.split_at(usize::from(*len));
            if *code == 53 {
                kind = val[0];
            }
            opts = tail;
        }
        let answer = match kind {
            1 => 2, // DISCOVER → OFFER
            3 if self.dhcp.nak > 0 => {
                self.dhcp.nak -= 1;
                6
            }
            3 => 5,
            other => panic!("unexpected DHCP message {other}"),
        };
        let mut reply = vec![0u8; 240];
        reply[0..3].copy_from_slice(&[2, 1, 6]);
        reply[4..8].copy_from_slice(&req[4..8]);
        if answer != 6 {
            reply[16..20].copy_from_slice(&LEASED);
        }
        reply[28..34].copy_from_slice(&req[28..34]);
        reply[236..240].copy_from_slice(&MAGIC);
        reply.extend_from_slice(&[53, 1, answer, 54, 4]);
        reply.extend_from_slice(&PHONE_IP);
        reply.extend_from_slice(&[1, 4, 255, 255, 255, 0, 3, 4]);
        reply.extend_from_slice(&PHONE_IP);
        reply.extend_from_slice(&[6, 4, 8, 8, 8, 8, 26, 2, 5, 0x78, 255]);
        let ip = net::udp_ipv4(PHONE_IP.into(), Ipv4Addr::BROADCAST, 67, 68, &reply);
        let f = net::eth_frame(BROADCAST, PHONE_MAC, ETHERTYPE_IPV4, &ip);
        let copies = 1 + usize::from(answer == 2 && self.dhcp.duplicate_offer);
        vec![(self.dhcp.delay, f); copies]
    }
}

/// Sends as the transmit thread does and hands each transfer to the phone.
fn host_send(framing: &Framing, frames: &[Vec<u8>], phone: &mut Phone) -> Vec<Vec<u8>> {
    let mut end = 0;
    let ranges: Vec<_> = frames
        .iter()
        .map(|f| {
            end += f.len();
            end - f.len()..end
        })
        .collect();
    let mut got = Vec::new();
    let sent = tether::send_batch(framing, &frames.concat(), &ranges, |fill| {
        let mut out = vec![0xEE; framing.tx_buf_len()]; // stale bytes must not leak into padding
        let len = fill(&mut out);
        got.extend(phone.unpack(&out[..len]));
        Ok(())
    });
    assert_eq!(sent.unwrap().0, frames.len() as u64, "frames dropped");
    got
}

fn host_receive(framing: &Framing, transfers: &[Vec<u8>]) -> Vec<Vec<u8>> {
    let mut got = Vec::new();
    for t in transfers {
        assert!(t.len() <= framing.rx_buf_len(), "overflows the RX buffer");
        framing.parse(t, |f| got.push(f.to_vec()));
    }
    got
}

fn random_frame(rng: &mut Rng, mps: usize) -> Vec<u8> {
    let len = match rng.below(8) {
        0 => ETH_HDR,
        1 => 1514,
        2 => mps * (1 + rng.below(1500 / mps)), // exactly on a packet boundary
        3 => mps * (1 + rng.below(1400 / mps)) - rng.pick([44, 43, 45]).min(mps - ETH_HDR),
        _ => ETH_HDR + rng.below(1501),
    };
    let mut f: Vec<u8> = (0..len).map(|_| rng.next() as u8).collect();
    f[..6].copy_from_slice(&MAC);
    f[12..14].copy_from_slice(&[0x88, 0xB5]); // IEEE local experimental: never trimmed
    f
}

fn echo(wire: Wire, mps: usize, seed: u64) {
    let mut phone = Phone::new(wire, mps, seed);
    let framing = phone.host();
    let mut rng = Rng(seed ^ 0x5eed);
    let mut left = 1500;
    while left > 0 {
        let n = (1 + rng.below(40)).min(left);
        left -= n;
        let sent: Vec<_> = (0..n).map(|_| random_frame(&mut rng, mps)).collect();
        let at_phone = host_send(&framing, &sent, &mut phone);
        let ecm = matches!(wire, Wire::Ecm);
        let want: Vec<_> = sent
            .iter()
            .map(|f| {
                let mut f = f.clone();
                // ECM has no length field: the byte that avoids a zero-length packet arrives.
                if ecm && f.len().is_multiple_of(mps) {
                    f.push(0);
                }
                f
            })
            .collect();
        assert!(
            at_phone == want,
            "seed {seed} mps {mps}: host to phone differs"
        );
        let back = host_receive(&framing, &phone.pack(&sent));
        let want = if ecm { want } else { sent };
        assert!(back == want, "seed {seed} mps {mps}: phone to host differs");
    }
}

#[test]
fn rndis_traffic_survives_both_directions() {
    let mut rng = Rng(1);
    for seed in 1..=6 {
        let wire = Wire::Rndis {
            max_pkts: rng.pick([1, 3, 10, 32]),
            max_xfer: rng.pick([1600, 2048, 16384, 65536]),
            align: 1 << rng.below(8),
        };
        echo(wire, rng.pick([64, 512, 1024]), seed);
    }
}

#[test]
fn ncm_traffic_survives_both_directions() {
    let mut rng = Rng(2);
    for seed in 1..=6 {
        let divisor = rng.pick([4, 8, 32, 256]);
        let wire = Wire::Ncm {
            out_max: rng.pick([2048, 4095, 16384, 65535]),
            divisor,
            remainder: rng.below(divisor),
            ndp_align: rng.pick([4, 8, 32, 256]),
            max_datagrams: rng.pick([1, 2, 16, 32]),
        };
        echo(wire, rng.pick([64, 512, 1024]), seed);
    }
}

#[test]
fn ecm_traffic_survives_both_directions() {
    for (seed, mps) in [(1, 64), (2, 512), (3, 1024)] {
        echo(Wire::Ecm, mps, seed);
    }
}

#[test]
fn ecm_drops_the_pad_byte_behind_an_ipv4_packet() {
    let phone = Phone::new(Wire::Ecm, 64, 1);
    // 14 + 20 + 8 + 86 = 128 bytes: two full packets.
    let ip = net::udp_ipv4(PHONE_IP.into(), LEASED.into(), 1, 2, &[7; 86]);
    let f = net::eth_frame(MAC, PHONE_MAC, ETHERTYPE_IPV4, &ip);
    let mut wire = f.clone();
    wire.push(0);
    assert_eq!(host_receive(&phone.host(), &[wire]), [f]);
}

/// Sends one of the client's messages through `phone` and returns what `tether::Link` queues.
fn dhcp_exchange(phone: &mut Phone, msg: &[u8]) -> Vec<(Duration, Vec<u8>)> {
    let framing = phone.host();
    let ip = net::udp_ipv4(Ipv4Addr::UNSPECIFIED, Ipv4Addr::BROADCAST, 68, 67, msg);
    let frame = net::eth_frame(BROADCAST, MAC, ETHERTYPE_IPV4, &ip);
    let mut replies = Vec::new();
    for f in host_send(&framing, &[frame], phone) {
        for (delay, reply) in phone.dhcp(&f) {
            for f in host_receive(&framing, &phone.pack(&[reply])) {
                let eth = net::parse_eth(&f).unwrap();
                let ip = net::trim_ipv4(eth.payload).unwrap();
                let d = net::udp_payload_to(ip, 68).unwrap();
                replies.push((delay, d.to_vec()));
            }
        }
    }
    replies
}

#[test]
fn dhcp_reaches_the_phone_and_back_over_every_framing() {
    let rndis = Wire::Rndis {
        max_pkts: 10,
        max_xfer: 16384,
        align: 4,
    };
    let ncm = Wire::Ncm {
        out_max: 16384,
        divisor: 4,
        remainder: 0,
        ndp_align: 4,
        max_datagrams: 32,
    };
    for wire in [rndis, ncm, Wire::Ecm] {
        let mut phone = Phone::new(wire, 512, 3);
        phone.dhcp = DhcpFaults {
            lose: 2,
            delay: Duration::from_millis(1200),
            duplicate_offer: true,
            nak: 1,
        };
        let lease = acquire(&mut phone);
        assert_eq!(lease.ip, Ipv4Addr::from(LEASED));
        assert_eq!(lease.router, Ipv4Addr::from(PHONE_IP));
        assert_eq!(
            (lease.mask.octets(), lease.mtu),
            ([255, 255, 255, 0], Some(1400))
        );
        assert_eq!(phone.dhcp.nak, 0, "the NAK was never provoked");
    }
}

/// `dhcp::acquire` on virtual time, so that waiting costs nothing.
fn acquire(phone: &mut Phone) -> Lease {
    let mut client = Client::new(MAC, 7);
    let mut now = Duration::ZERO;
    let mut pending: Vec<(Duration, Vec<u8>)> = Vec::new();
    while let Some((msg, timeout)) = client.transmit(now) {
        let replies = dhcp_exchange(phone, &msg);
        pending.extend(replies.into_iter().map(|(late, d)| (now + late, d)));
        pending.sort_by_key(|p| p.0);
        let deadline = now + timeout;
        let mut send_now = false;
        while !send_now && pending.first().is_some_and(|p| p.0 <= deadline) {
            let (at, d) = pending.remove(0);
            now = at;
            match client.receive(&d) {
                Step::Wait => {}
                Step::SendNow => send_now = true,
                Step::Done(lease) => return lease.unwrap(),
            }
        }
        if !send_now {
            now = deadline;
        }
    }
    panic!("no lease");
}
