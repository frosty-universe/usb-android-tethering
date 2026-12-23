//! One function per input the phone (or a tool reading it) controls. Each asserts what the
//! driver relies on, not merely that nothing panics.

use crate::input::Rng;
use crate::subject::{dhcp, feth, ncm, net, rndis, usbnet};
use std::net::Ipv4Addr;

pub struct Target {
    pub name: &'static str,
    pub run: fn(&[u8]),
    pub seeds: fn() -> Vec<Vec<u8>>,
}

macro_rules! target {
    ($name:ident, $seeds:ident) => {
        Target {
            name: stringify!($name),
            run: $name,
            seeds: $seeds,
        }
    };
}

pub const ALL: &[Target] = &[
    target!(ntb, ntb_seeds),
    target!(ntb_params, params_seeds),
    target!(rndis_packets, rndis_seeds),
    target!(rndis_replies, reply_seeds),
    target!(ecm, ecm_seeds),
    target!(dhcp_reply, dhcp_seeds),
    target!(ip_udp, ip_seeds),
    target!(descriptors, descriptor_seeds),
    target!(bpf, bpf_seeds),
    target!(ioreg, ioreg_seeds),
];

const MACADDR: [u8; 6] = [2, 0, 0, 0, 0, 1];
/// Ethernet header plus a 1500-byte MTU: the largest frame the driver must never drop.
const FULL_FRAME: usize = 1514;

fn le(words: &[u32]) -> Vec<u8> {
    words.iter().flat_map(|w| w.to_le_bytes()).collect()
}

/// Asserts `part` is a slice of `whole` and returns its offset.
fn offset_in(whole: &[u8], part: &[u8]) -> usize {
    let at = (part.as_ptr() as usize).wrapping_sub(whole.as_ptr() as usize);
    assert!(
        at <= whole.len() && part.len() <= whole.len() - at,
        "delivered bytes outside the input"
    );
    at
}

/// Runs a parser and checks that everything it delivered fits in the input.
fn delivered(input: &[u8], parse: impl FnOnce(&mut dyn FnMut(&[u8]))) -> Vec<(usize, usize)> {
    let (mut total, mut frames) = (0, Vec::new());
    parse(&mut |f| {
        total += f.len();
        frames.push((offset_in(input, f), f.len()));
    });
    assert!(
        total <= input.len(),
        "delivered {total} bytes from a {}-byte transfer",
        input.len()
    );
    frames
}

/// Frames of pseudo-random sizes and contents, derived from the input.
fn frames_from(rng: &mut Rng) -> Vec<Vec<u8>> {
    (0..rng.below(40))
        .map(|i| {
            let len = match rng.below(8) {
                0 => FULL_FRAME,
                1 => 14,
                2 => 1515 + rng.below(3000),
                _ => 14 + rng.below(FULL_FRAME - 13),
            };
            vec![i as u8; len]
        })
        .collect()
}

fn seed_of(input: &[u8]) -> u64 {
    input.iter().fold(0xcbf2_9ce4_8422_2325, |h, &b| {
        (h ^ u64::from(b)).wrapping_mul(0x100_0000_01b3)
    })
}

/// Checks one packed transfer: within the buffer and the phone's limit, never needing a
/// zero-length packet, and parsing back to exactly the frames it claims to hold.
#[allow(clippy::too_many_arguments)]
fn check_pack(
    frames: &[Vec<u8>],
    out: &[u8],
    (n, used): (usize, usize),
    limit: usize,
    max_frames: usize,
    mps: usize,
    parse: impl FnOnce(&[u8], &mut dyn FnMut(&[u8])),
) -> Vec<(usize, usize)> {
    assert!(
        n <= out.len() && n <= limit,
        "{n} bytes over the limit {limit}"
    );
    assert!(used <= frames.len() && used <= max_frames.max(1));
    if frames.first().is_some_and(|f| f.len() <= FULL_FRAME) {
        assert!(n > 0 && used > 0, "a full-size frame was dropped");
    }
    if n == 0 {
        // Either nothing to do, or one oversized frame dropped so the queue moves on.
        assert!(used == usize::from(!frames.is_empty()));
        return Vec::new();
    }
    assert!(
        mps == 1 || !n.is_multiple_of(mps),
        "transfer of {n} needs a zero-length packet (mps {mps})"
    );
    let sent = &out[..n];
    let mut got = Vec::new();
    parse(sent, &mut |f| got.push((offset_in(sent, f), f.len())));
    assert_eq!(got.len(), used, "packed frames lost or invented");
    for (&(at, len), frame) in got.iter().zip(frames) {
        assert!(sent[at..at + len] == frame[..], "frame changed in transit");
    }
    got
}

fn ntb(input: &[u8]) {
    for (_, len) in delivered(input, |f| ncm::parse_ntb(input, f)) {
        assert!(len > 0);
    }
}

fn ntb_params(input: &[u8]) {
    let mut rng = Rng::new(seed_of(input));
    let mps = [8, 16, 32, 64, 512, 1024][rng.below(6)];
    let Some(p) = ncm::from_ntb_parameters(input, mps) else {
        assert!(input.len() < 28, "a complete structure was refused");
        return;
    };
    assert!((2048..=65535).contains(&p.in_max) && (2048..=65535).contains(&p.out_max));
    for align in [p.out_divisor, p.out_ndp_align] {
        assert!(align.is_power_of_two() && (4..=p.out_max / 8).contains(&align));
    }
    assert!(p.out_remainder < p.out_divisor);
    assert!((1..=32).contains(&p.out_max_datagrams) && p.mps == mps);
    assert!(p.tx_buf_len() >= p.out_max);

    let frames = frames_from(&mut rng);
    let mut out = vec![0xa5; p.tx_buf_len()];
    let packed = p.pack_with(frames.len(), |i| &frames[i], &mut out);
    let got = check_pack(
        &frames,
        &out,
        packed,
        p.out_max,
        p.out_max_datagrams,
        mps,
        |b, f| ncm::parse_ntb(b, f),
    );
    for (at, _) in got {
        assert_eq!(at % p.out_divisor, p.out_remainder, "datagram misplaced");
    }
}

fn rndis_packets(input: &[u8]) {
    delivered(input, |f| rndis::parse_packets(input, f));
}

fn rndis_replies(input: &[u8]) {
    let mut rng = Rng::new(seed_of(input));
    let mps = [8, 16, 32, 64, 512, 1024][rng.below(6)];
    if let Some(v) = rndis::query_reply(input) {
        assert!(v.len() <= input.len());
        if let Some(mac) = rndis::mac(&v) {
            assert!(mac != [0; 6] && net::is_unicast(&mac));
        }
    }
    if let Some(r) = rndis::keepalive_reply(input) {
        assert_eq!(r[8..12], input[8..12], "request ID not echoed");
    }

    let l = rndis::limits_from_init_cmplt(input, mps);
    assert!((1..=32).contains(&l.max_pkts));
    assert!((1600..=65536).contains(&l.max_xfer));
    assert!(l.align.is_power_of_two() && l.align <= 128);
    let frames = frames_from(&mut rng);
    let mut out = vec![0xa5; l.buf_len()];
    let packed = l.pack_with(frames.len(), |i| &frames[i], &mut out);
    let got = check_pack(
        &frames,
        &out,
        packed,
        l.max_xfer,
        l.max_pkts,
        mps,
        |b, f| rndis::parse_packets(b, f),
    );
    for (at, _) in got {
        // The frame follows its 44-byte message header.
        assert_eq!((at - 44) % l.align, 0, "message misaligned");
    }
}

fn ecm(input: &[u8]) {
    let mut rng = Rng::new(seed_of(input));
    let mps = [64, 512, 1024][rng.below(3)];
    let mtu = 576 + rng.below(9000 - 575);
    let framing = usbnet::Framing::Ecm { mps, mtu };
    assert_eq!(framing.rx_buf_len() % mps, 0);
    assert!(framing.rx_buf_len() >= 14 + mtu);
    let got = delivered(input, |f| framing.parse(input, f));
    assert_eq!(got.len(), usize::from(input.len() >= 14));
    if let Some(&(at, len)) = got.first() {
        assert!(at == 0 && (14..=14 + mtu + 4).contains(&len));
    }

    let len = input.len().min(framing.tx_buf_len() + 8);
    let mut out = vec![0xa5; framing.tx_buf_len()];
    let (n, used) = framing.pack_with(1, |_| &input[..len], &mut out);
    assert!(n <= out.len() && used == 1);
    if len <= 14 + mtu {
        assert!(n >= len && !n.is_multiple_of(mps));
        assert_eq!(out[..len], input[..len]);
    } else {
        assert_eq!(n, 0, "oversized frame sent");
    }
}

fn check_lease(l: &dhcp::Lease) {
    assert!(!l.ip.is_unspecified() && !l.router.is_unspecified());
    assert!(!l.dns.is_empty() && l.dns.len() <= 63);
    assert!(l.mtu.is_none_or(|m| m >= 68));
}

fn dhcp_reply(input: &[u8]) {
    // Echo the input's own transaction ID so parsing reaches the options.
    let xid = input
        .get(4..8)
        .map_or(0, |x| u32::from_be_bytes([x[0], x[1], x[2], x[3]]));
    if let Some((kept, lease)) = dhcp::reply(input, xid) {
        assert!(kept <= input.len() - 240);
        if let Some(l) = &lease {
            check_lease(l);
        }
    }
    // The same bytes as a conversation: each half may be an OFFER, ACK or NAK.
    let mid = input.len() / 2;
    let half = [&input[..mid], &input[mid..]];
    let replies = [
        (true, input),
        (true, input),
        (false, half[0]),
        (true, half[1]),
    ];
    dhcp::exchange(MACADDR, replies.into_iter(), check_lease);
}

fn ip_udp(input: &[u8]) {
    if let Some(eth) = net::parse_eth(input) {
        assert_eq!(offset_in(input, eth.payload), net::ETH_HDR);
    }
    if let Some(t) = net::trim_ipv4(input) {
        assert!(offset_in(input, t) == 0 && t.len() >= 20);
    }
    for port in [67, 68] {
        // Aim at the port the packet names, so the payload path is reached.
        let at = usize::from(input.first().map_or(0, |b| b & 15)) * 4 + 2;
        let named = input
            .get(at..at + 2)
            .map_or(port, |p| u16::from_be_bytes([p[0], p[1]]));
        for port in [port, named] {
            if let Some(p) = net::udp_payload_to(input, port) {
                assert!(offset_in(input, p) >= 28);
            }
        }
    }
    net::checksum(input);

    let payload = &input[..input.len().min(65_507)];
    let p = net::udp_ipv4(Ipv4Addr::UNSPECIFIED, Ipv4Addr::BROADCAST, 68, 67, payload);
    assert_eq!(net::checksum(&p[..20]), 0);
    assert_eq!(net::udp_payload_to(&p, 67), Some(payload));
    let f = net::eth_frame(net::BROADCAST, MACADDR, net::ETHERTYPE_IPV4, &p);
    let eth = net::parse_eth(&f).expect("own frame");
    assert_eq!(net::trim_ipv4(eth.payload), Some(p.as_slice()));
}

fn descriptors(input: &[u8]) {
    let mut total = 0;
    for d in usbnet::class_descriptors(input) {
        offset_in(input, d);
        assert!(d.len() >= 3 && d[1] == 0x24 && usize::from(d[0]) == d.len());
        total += d.len();
    }
    assert!(total <= input.len());
    usbnet::union_interface(input);
}

fn bpf(input: &[u8]) {
    let mut frames = Vec::new();
    feth::records(input, &mut frames);
    let mut end = 0;
    for r in frames {
        // In order, past a header, never overlapping and inside the read.
        assert!(r.start >= end + 18 && r.start <= r.end && r.end <= input.len());
        end = r.end;
    }
}

fn ioreg(input: &[u8]) {
    let text = String::from_utf8_lossy(input);
    let seen = usbnet::ioreg(&text);
    assert!(seen.len() <= text.matches("+-o ").count());
    if !text.ends_with('\n') {
        assert!(
            seen.iter().all(|d| d.1),
            "cut-off dump reported no interface"
        );
    }
}

fn packed_ntb(frames: &[Vec<u8>], params: &[u8]) -> Vec<u8> {
    let p = ncm::from_ntb_parameters(params, 512).expect("seed parameters");
    let mut out = vec![0; p.tx_buf_len()];
    let (n, _) = p.pack_with(frames.len(), |i| &frames[i], &mut out);
    out.truncate(n);
    out
}

fn sample_frames() -> Vec<Vec<u8>> {
    vec![vec![1; 60], vec![2; 342], vec![3; FULL_FRAME]]
}

/// GET_NTB_PARAMETERS as Android's f_ncm reports it, then with odd alignments.
fn params_seeds() -> Vec<Vec<u8>> {
    let android = le(&[0x0001_001c, 16384, 0x0004, 4, 16384, 0x0004, 0x0000_0004]);
    let odd = le(&[0x0001_001c, 65535, 0, 0, 2048, 0x00ff_0100, 0x0001_0100]);
    vec![android, odd]
}

fn ntb_seeds() -> Vec<Vec<u8>> {
    let good = packed_ntb(&sample_frames(), &params_seeds()[0]);
    // Two chained NDPs with a CRC on each datagram.
    let mut chained = vec![0u8; 96];
    chained[..4].copy_from_slice(b"NCMH");
    for (at, v) in [(4, 12u16), (8, 96), (10, 12)] {
        chained[at..at + 2].copy_from_slice(&v.to_le_bytes());
    }
    for (ndp, next, idx) in [(12usize, 32u16, 56u16), (32, 0, 72)] {
        chained[ndp..ndp + 4].copy_from_slice(b"NCM1");
        for (at, v) in [(4, 16u16), (6, next), (8, idx), (10, 16)] {
            chained[ndp + at..ndp + at + 2].copy_from_slice(&v.to_le_bytes());
        }
    }
    vec![good, chained]
}

fn rndis_seeds() -> Vec<Vec<u8>> {
    let frames = sample_frames();
    let l = rndis::limits_from_init_cmplt(&reply_seeds()[0], 512);
    let mut out = vec![0; l.buf_len()];
    let (n, _) = l.pack_with(frames.len(), |i| &frames[i], &mut out);
    out.truncate(n);
    vec![out]
}

/// INITIALIZE_CMPLT and QUERY_CMPLT as Android's f_rndis sends them, and a keepalive.
fn reply_seeds() -> Vec<Vec<u8>> {
    let init = le(&[0x8000_0002, 52, 1, 0, 1, 0, 1, 0, 10, 16384, 2, 0, 0]);
    let mut query = le(&[0x8000_0004, 30, 2, 0, 6, 16]);
    query.extend_from_slice(&MACADDR);
    let keepalive = le(&[8, 12, 7]);
    vec![init, query, keepalive]
}

fn ecm_seeds() -> Vec<Vec<u8>> {
    ip_seeds()
}

fn dhcp_message(msg_type: u8) -> Vec<u8> {
    let mut p = dhcp::request(u32::MAX, MACADDR);
    p[0] = 2;
    p[16..20].copy_from_slice(&[192, 168, 42, 77]);
    p.truncate(240);
    p.extend_from_slice(&[53, 1, msg_type, 1, 4, 255, 255, 255, 0]);
    p.extend_from_slice(&[3, 4, 192, 168, 42, 129, 54, 4, 192, 168, 42, 129]);
    p.extend_from_slice(&[6, 8, 8, 8, 8, 8, 1, 1, 1, 1, 26, 2, 5, 220, 0, 255]);
    p
}

fn dhcp_seeds() -> Vec<Vec<u8>> {
    let (offer, ack, nak) = (dhcp_message(2), dhcp_message(5), dhcp_message(6));
    // Equal halves, so the conversation replay sees an OFFER and then an ACK.
    let both = [offer.clone(), ack.clone()].concat();
    vec![offer, ack, nak, both]
}

fn ip_seeds() -> Vec<Vec<u8>> {
    let ip = net::udp_ipv4(
        Ipv4Addr::new(192, 168, 42, 129),
        Ipv4Addr::BROADCAST,
        67,
        68,
        &dhcp_message(5),
    );
    let frame = net::eth_frame(net::BROADCAST, MACADDR, net::ETHERTYPE_IPV4, &ip);
    let short = net::eth_frame(MACADDR, MACADDR, net::ETHERTYPE_ARP, &[0; 28]);
    vec![ip, frame, short]
}

/// CDC header, Union, Ethernet and an unrelated descriptor.
fn descriptor_seeds() -> Vec<Vec<u8>> {
    let mut d = vec![5, 0x24, 0, 0x10, 0x01, 5, 0x24, 6, 0, 1];
    d.extend_from_slice(&[13, 0x24, 0x0f, 3, 0, 0, 0, 0, 0xea, 5, 0, 0, 0]);
    d.extend_from_slice(&[4, 0x05, 0, 0]);
    vec![d]
}

/// Native-endian `bpf_hdr` records, each padded to four bytes.
fn bpf_seeds() -> Vec<Vec<u8>> {
    let mut b = Vec::new();
    for len in [60usize, 61, 342] {
        b.resize(b.len().next_multiple_of(4), 0);
        b.extend_from_slice(&[0; 8]);
        b.extend_from_slice(&(len as u32).to_ne_bytes());
        b.extend_from_slice(&(len as u32).to_ne_bytes());
        b.extend_from_slice(&18u16.to_ne_bytes());
        b.resize(b.len() + len, 0x55);
    }
    vec![b]
}

fn ioreg_node(depth: usize, class: &str, props: &[&str]) -> String {
    let pad = "  ".repeat(depth);
    let mut s = format!("{pad}+-o Node@1  <class {class}, id 0x1, registered>\n{pad}  | {{\n");
    for p in props {
        s += &format!("{pad}  |   {p}\n");
    }
    s + &format!("{pad}  | }}\n{pad}  | \n")
}

/// A hub with a phone behind it that has a network interface.
fn ioreg_seeds() -> Vec<Vec<u8>> {
    let device = |depth, location: u32| {
        ioreg_node(
            depth,
            "IOUSBHostDevice",
            &[
                &format!("\"locationID\" = {location}"),
                "\"USB Address\" = 3",
                "\"idVendor\" = 4817",
                "\"idProduct\" = 4234",
            ],
        )
    };
    let text = device(0, 0x0110_0000)
        + &device(1, 0x0111_0000)
        + &ioreg_node(2, "IOUSBHostInterface", &["\"idVendor\" = 1"])
        + &ioreg_node(3, "IOEthernetInterface", &["\"BSD Name\" = \"en5\""]);
    vec![text.into_bytes()]
}
