//! RNDIS (Microsoft Remote NDIS), the USB tethering protocol most Android phones use:
//! the control handshake and the data framing. Device discovery and USB plumbing live in
//! `usbnet.rs`; this module only speaks the protocol.
//!
//! Compatibility follows Linux's `rndis_host` (the reference host implementation):
//! the same interface classes are matched, the same default packet filter is used, and
//! phones that reject parts of the handshake degrade gracefully instead of failing.

use crate::tether::STOP;
use anyhow::{Context, Result, bail};
use rusb::{DeviceHandle, GlobalContext};
use std::time::Duration;

const MSG_PACKET: u32 = 0x0000_0001;
const MSG_INIT: u32 = 0x0000_0002;
const MSG_QUERY: u32 = 0x0000_0004;
const MSG_SET: u32 = 0x0000_0005;
const MSG_KEEPALIVE: u32 = 0x0000_0008;
const CMPLT: u32 = 0x8000_0000;

const OID_802_3_PERMANENT_ADDRESS: u32 = 0x0101_0101;
const OID_GEN_CURRENT_PACKET_FILTER: u32 = 0x0001_010E;
/// Packet filters to try, most capable first. The first is Linux's RNDIS_DEFAULT_FILTER
/// (DIRECTED | BROADCAST | ALL_MULTICAST | PROMISCUOUS); some phones reject parts of it.
const PACKET_FILTERS: [u32; 3] = [0x0000_002D, 0x0000_000D, 0x0000_0009];

const PACKET_HDR_LEN: usize = 44;
/// Largest transfer we accept from the phone (announced in INITIALIZE); also the RX buffer size.
pub const HOST_MAX_TRANSFER: u32 = 0x4000;
const CTRL_TIMEOUT: Duration = Duration::from_secs(1);
const COMMAND_DEADLINE: Duration = Duration::from_secs(5);

/// Interface class/subclass/protocol triples that identify an RNDIS control interface.
/// Mirrors the class matches in Linux `drivers/net/usb/rndis_host.c`.
pub fn is_control_interface(class: u8, sub: u8, proto: u8) -> bool {
    matches!(
        (class, sub, proto),
        (0xE0, 0x01, 0x03) // Wireless controller / RNDIS: Android's default
            | (0x02, 0x02, 0xFF) // CDC ACM with vendor protocol: Windows-style RNDIS
            | (0xEF, 0x04, 0x01) // Miscellaneous / RNDIS over Ethernet
            | (0xEF, 0x01, 0x01) // Miscellaneous / "ActiveSync" RNDIS variant
    )
}

/// Transmit limits the phone announced in INITIALIZE_CMPLT.
#[derive(Clone, Copy, Debug)]
pub struct TxLimits {
    /// Frames the phone accepts per bulk transfer (RNDIS multi-packet aggregation).
    pub max_pkts: usize,
    /// Largest bulk-OUT transfer the phone accepts.
    pub max_xfer: usize,
    /// Each RNDIS message starts on this boundary.
    pub align: usize,
    /// Bulk-OUT max packet size (to avoid transfers that would need a zero-length packet).
    pub mps: usize,
}

impl TxLimits {
    /// Reads the phone's limits from INITIALIZE_CMPLT: MaxPacketsPerTransfer @32,
    /// MaxTransferSize @36, PacketAlignmentFactor @40 (2^n).
    fn apply_init_cmplt(&mut self, r: &[u8]) {
        if r.len() >= 44 {
            self.max_pkts = (le32(r, 32) as usize).clamp(1, 32);
            self.max_xfer = (le32(r, 36) as usize).clamp(1600, 64 * 1024);
            self.align = 1 << le32(r, 40).min(7);
        }
    }

    /// Size of a transmit buffer that can always hold at least one full frame.
    pub fn buf_len(&self) -> usize {
        self.max_xfer.max(2048)
    }

    /// Test convenience: [`Self::pack_with`] over a slice of frames.
    #[cfg(test)]
    pub fn pack(&self, frames: &[&[u8]], out: &mut [u8]) -> (usize, usize) {
        self.pack_with(frames.len(), |i| frames[i], out)
    }

    /// Packs frames `frame(0..count)` into `out` as consecutive RNDIS_PACKET_MSGs, within the
    /// phone's limits. The closure avoids collecting slices first. Returns (bytes, frames).
    pub fn pack_with<'a>(
        &self,
        count: usize,
        frame: impl Fn(usize) -> &'a [u8],
        out: &mut [u8],
    ) -> (usize, usize) {
        // One spare byte keeps the transfer off a max-packet boundary (no zero-length packet).
        // `soft` is the smaller of the phone's transfer limit and the buffer.
        let soft = self.max_xfer.min(out.len()).saturating_sub(1);
        if soft == 0 {
            return (0, 0);
        }
        let (mut len, mut used, mut last) = (0, 0, 0);
        for i in 0..count {
            let f = frame(i);
            let raw = PACKET_HDR_LEN + f.len();
            if used > 0 && (used == self.max_pkts || len + raw > soft) {
                break;
            }
            if len + raw > soft {
                // A frame bigger than the phone accepts: drop it rather than wedge the queue.
                return (0, 1);
            }
            // The last message needs no alignment padding, so padding must not push a frame out.
            let msg = raw.next_multiple_of(self.align).min(soft - len);
            let hdr = [
                MSG_PACKET,
                msg as u32,
                36,
                f.len() as u32,
                0,
                0,
                0,
                0,
                0,
                0,
                0,
            ];
            for (i, v) in hdr.iter().enumerate() {
                out[len + 4 * i..len + 4 * i + 4].copy_from_slice(&v.to_le_bytes());
            }
            out[len + PACKET_HDR_LEN..len + PACKET_HDR_LEN + f.len()].copy_from_slice(f);
            out[len + PACKET_HDR_LEN + f.len()..len + msg].fill(0);
            last = len;
            len += msg;
            used += 1;
        }
        // A transfer that ends exactly on a max-packet boundary would need a zero-length packet;
        // grow the last message by one byte instead (allowed: MessageLength covers padding).
        if len > 0 && len.is_multiple_of(self.mps) {
            let grown = le32(out, last + 4) + 1;
            out[last + 4..last + 8].copy_from_slice(&grown.to_le_bytes());
            out[len] = 0;
            len += 1;
        }
        (len, used)
    }
}

/// Calls `on_frame` for every Ethernet frame in a bulk-IN transfer (one or more
/// RNDIS_PACKET_MSGs); malformed trailing data is ignored.
pub fn parse_packets(buf: &[u8], mut on_frame: impl FnMut(&[u8])) {
    let n = buf.len();
    let mut off = 0;
    while off + PACKET_HDR_LEN <= n {
        let (t, len) = (le32(buf, off), le32(buf, off + 4) as usize);
        if t != MSG_PACKET || len < PACKET_HDR_LEN || off + len > n {
            break;
        }
        let start = off + 8 + le32(buf, off + 8) as usize;
        let dlen = le32(buf, off + 12) as usize;
        if start.checked_add(dlen).is_some_and(|end| end <= off + len) {
            on_frame(&buf[start..start + dlen]);
        }
        off += len;
    }
}

/// Control channel of one RNDIS function.
struct Control<'a> {
    h: &'a DeviceHandle<GlobalContext>,
    ctrl_if: u16,
    int_ep: Option<u8>,
    next_id: u32,
}

impl Control<'_> {
    /// Sends an encapsulated command and waits for its completion message.
    fn command(&mut self, mut msg: Vec<u8>) -> Result<Vec<u8>> {
        self.next_id = self.next_id.wrapping_add(1).max(1);
        msg[8..12].copy_from_slice(&self.next_id.to_le_bytes());
        let (msg_type, req_id) = (le32(&msg, 0), self.next_id);
        if STOP.load(std::sync::atomic::Ordering::Relaxed) {
            bail!("stopping RNDIS command")
        }
        let deadline = std::time::Instant::now() + COMMAND_DEADLINE;
        self.h
            .write_control(0x21, 0x00, 0, self.ctrl_if, &msg, CTRL_TIMEOUT)
            .context("RNDIS SEND_ENCAPSULATED_COMMAND")?;
        let mut buf = vec![0u8; 4096];
        loop {
            if STOP.load(std::sync::atomic::Ordering::Relaxed) {
                bail!("stopping RNDIS command")
            }
            if std::time::Instant::now() >= deadline {
                break;
            }
            // Some devices only answer once their RESPONSE_AVAILABLE notification is read.
            if let Some(ep) = self.int_ep {
                let mut n = [0u8; 16];
                let _ = self.h.read_interrupt(ep, &mut n, Duration::from_millis(20));
            }
            match self
                .h
                .read_control(0xA1, 0x01, 0, self.ctrl_if, &mut buf, CTRL_TIMEOUT)
            {
                Ok(n)
                    if n >= 16
                        && le32(&buf, 0) == (msg_type | CMPLT)
                        && le32(&buf, 8) == req_id =>
                {
                    let status = le32(&buf, 12);
                    if status != 0 {
                        bail!("RNDIS message {msg_type:#x} failed with status {status:#010x}");
                    }
                    buf.truncate(n);
                    return Ok(buf);
                }
                // Stale replies, status indications, "not ready yet": keep waiting.
                Ok(n) => {
                    // The device may probe us mid-handshake; Linux's rndis_host answers it.
                    if let Some(reply) = keepalive_cmplt(&buf[..n]) {
                        let _ =
                            self.h
                                .write_control(0x21, 0x00, 0, self.ctrl_if, &reply, CTRL_TIMEOUT);
                    }
                }
                Err(rusb::Error::Pipe) | Err(rusb::Error::Timeout) => {}
                Err(e) => return Err(e).context("RNDIS GET_ENCAPSULATED_RESPONSE"),
            }
            std::thread::sleep(Duration::from_millis(10));
        }
        bail!("RNDIS device did not answer message {msg_type:#x}")
    }

    fn message(words: &[u32], payload: &[u8]) -> Vec<u8> {
        let mut m: Vec<u8> = words.iter().flat_map(|v| v.to_le_bytes()).collect();
        m.extend_from_slice(payload);
        m
    }

    fn query(&mut self, oid: u32) -> Result<Vec<u8>> {
        let r = self.command(Self::message(&[MSG_QUERY, 28, 0, oid, 0, 20, 0], &[]))?;
        parse_query_cmplt(&r).context("malformed RNDIS QUERY_CMPLT")
    }

    fn set(&mut self, oid: u32, value: &[u8]) -> Result<()> {
        let total = 28 + value.len() as u32;
        let msg = Self::message(&[MSG_SET, total, 0, oid, value.len() as u32, 20, 0], value);
        self.command(msg).map(|_| ())
    }
}

/// Runs the RNDIS handshake on a claimed control interface. Returns the phone's transmit
/// limits and the host MAC address the phone expects (if it reports one).
pub fn initialize(
    h: &DeviceHandle<GlobalContext>,
    ctrl_if: u8,
    int_ep: Option<u8>,
    out_mps: usize,
) -> Result<(TxLimits, Option<[u8; 6]>)> {
    let mut c = Control {
        h,
        ctrl_if: ctrl_if as u16,
        int_ep,
        next_id: 0,
    };
    let mut limits = TxLimits {
        max_pkts: 1,
        max_xfer: 2048,
        align: 1,
        mps: out_mps.max(1),
    };
    let r = c
        .command(Control::message(
            &[MSG_INIT, 24, 0, 1, 0, HOST_MAX_TRANSFER],
            &[],
        ))
        .context("RNDIS INITIALIZE")?;
    limits.apply_init_cmplt(&r);
    let mac = c
        .query(OID_802_3_PERMANENT_ADDRESS)
        .ok()
        .and_then(|b| unicast_mac(&b));
    let mut last = None;
    for filter in PACKET_FILTERS {
        match c.set(OID_GEN_CURRENT_PACKET_FILTER, &filter.to_le_bytes()) {
            Ok(()) => return Ok((limits, mac)),
            Err(e) => last = Some(e),
        }
    }
    Err(last.unwrap()).context("RNDIS set packet filter")
}

/// The completion owed to a device-sent REMOTE_NDIS_KEEPALIVE_MSG, echoing its request ID.
fn keepalive_cmplt(msg: &[u8]) -> Option<[u8; 16]> {
    if msg.len() < 12 || le32(msg, 0) != MSG_KEEPALIVE {
        return None;
    }
    let mut r = [0u8; 16];
    r[..4].copy_from_slice(&(CMPLT | MSG_KEEPALIVE).to_le_bytes());
    r[4..8].copy_from_slice(&16u32.to_le_bytes());
    r[8..12].copy_from_slice(&msg[8..12]);
    Some(r)
}

/// The reported MAC, unless it cannot be an interface address (all-zero or group bit set).
fn unicast_mac(b: &[u8]) -> Option<[u8; 6]> {
    let mac: [u8; 6] = b.get(..6)?.try_into().ok()?;
    (mac != [0; 6] && mac[0] & 1 == 0).then_some(mac)
}

/// Payload of a QUERY_CMPLT: InformationBufferLength @16, InformationBufferOffset @20.
/// A device may answer with only the 16-byte completion header, so both fields are bounds-checked.
fn parse_query_cmplt(r: &[u8]) -> Option<Vec<u8>> {
    let hdr = r.get(..24)?;
    let len = le32(hdr, 16) as usize;
    let off = (le32(hdr, 20) as usize).checked_add(8)?;
    r.get(off..off.checked_add(len)?).map(<[u8]>::to_vec)
}

fn le32(b: &[u8], off: usize) -> u32 {
    u32::from_le_bytes(b[off..off + 4].try_into().unwrap())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::hint::black_box;

    fn limits(max_pkts: usize, align: usize, mps: usize) -> TxLimits {
        TxLimits {
            max_pkts,
            max_xfer: 16384,
            align,
            mps,
        }
    }

    #[test]
    fn pack_parse_roundtrip_multi_packet() {
        let frames: Vec<Vec<u8>> = (0..5u8).map(|i| vec![i; 60 + i as usize * 100]).collect();
        let refs: Vec<&[u8]> = frames.iter().map(Vec::as_slice).collect();
        let l = limits(3, 4, 512);
        let mut out = vec![0; l.buf_len()];
        let (n, used) = l.pack(&refs, &mut out);
        assert_eq!(used, 3, "respects MaxPacketsPerTransfer");
        let mut got = Vec::new();
        parse_packets(&out[..n], |f| got.push(f.to_vec()));
        assert_eq!(got, frames[..3]);
        // Every message starts aligned.
        let mut off = 0;
        while off < n.saturating_sub(PACKET_HDR_LEN) {
            assert_eq!(off % 4, 0);
            off += le32(&out, off + 4) as usize;
        }
    }

    #[test]
    fn pack_avoids_zero_length_packet() {
        // 44-byte header + 468-byte frame = 512 = one full max-size packet.
        let frame = vec![7u8; 468];
        let l = limits(1, 1, 512);
        let mut out = vec![0; l.buf_len()];
        let (n, used) = l.pack(&[&frame], &mut out);
        assert_eq!((n, used), (513, 1));
        let mut got = Vec::new();
        parse_packets(&out[..n], |f| got.push(f.to_vec()));
        assert_eq!(got, vec![frame]);
    }

    #[test]
    fn reads_init_cmplt_layout() {
        // Values as Android's f_rndis reports them: 10 packets, 16 KiB, alignment 2^2.
        let fields = [CMPLT | MSG_INIT, 52, 1, 0, 1, 0, 1, 0, 10, 16384, 2, 0, 0];
        let r: Vec<u8> = fields.iter().flat_map(|v| v.to_le_bytes()).collect();
        let mut l = limits(1, 1, 512);
        l.apply_init_cmplt(&r);
        assert_eq!((l.max_pkts, l.max_xfer, l.align), (10, 16384, 4));
    }

    #[test]
    fn parse_rejects_truncated_packet() {
        let frame = [0x5au8; 60];
        let l = limits(2, 4, 512);
        let mut out = vec![0u8; l.buf_len()];
        let (n, _) = l.pack(&[&frame], &mut out);
        for cut in 0..n {
            let mut calls = 0;
            parse_packets(&out[..cut], |_| calls += 1);
            assert_eq!(calls, 0, "{cut} bytes must not yield a frame");
        }
        // DataOffset/DataLength that run past MessageLength are dropped.
        let mut bad = out[..n].to_vec();
        bad[8..12].copy_from_slice(&1000u32.to_le_bytes());
        let mut calls = 0;
        parse_packets(&bad, |_| calls += 1);
        assert_eq!(calls, 0);
    }

    #[test]
    fn pack_respects_max_xfer_smaller_than_buffer() {
        let l = TxLimits {
            max_pkts: 2,
            max_xfer: 1600,
            align: 1,
            mps: 512,
        };
        let mut out = vec![0u8; l.buf_len()];
        assert!(out.len() > l.max_xfer);
        let ok = vec![0u8; 1500];
        assert_eq!(l.pack(&[&ok], &mut out), (1544, 1));
        let big = vec![0u8; 1600];
        assert_eq!(l.pack(&[&big], &mut out), (0, 1), "over MaxTransferSize");
    }

    #[test]
    fn parse_rejects_garbage() {
        let mut calls = 0;
        parse_packets(&[0xff; 100], |_| calls += 1);
        parse_packets(&[], |_| calls += 1);
        assert_eq!(calls, 0);
    }

    #[test]
    fn query_cmplt_bounds() {
        let cmplt = |value: &[u8], off: u32| {
            let mut r = Vec::new();
            for v in [CMPLT | MSG_QUERY, 0, 1, 0, value.len() as u32, off] {
                r.extend_from_slice(&v.to_le_bytes());
            }
            r.extend_from_slice(value);
            r
        };
        // InformationBufferOffset is relative to byte 8 of the message.
        assert_eq!(
            parse_query_cmplt(&cmplt(b"MAC123", 16)),
            Some(b"MAC123".to_vec())
        );
        // 16..23-byte completions lack the length/offset fields entirely.
        let short = cmplt(b"", 0);
        for n in 0..24 {
            assert_eq!(parse_query_cmplt(&short[..n]), None);
        }
        // Hostile length/offset must not overflow the slice arithmetic.
        let mut r = cmplt(b"x", 24);
        r[16..20].copy_from_slice(&u32::MAX.to_le_bytes());
        assert_eq!(parse_query_cmplt(&r), None);
        r[16..20].copy_from_slice(&1u32.to_le_bytes());
        r[20..24].copy_from_slice(&u32::MAX.to_le_bytes());
        assert_eq!(parse_query_cmplt(&r), None);
        assert_eq!(parse_query_cmplt(&cmplt(b"x", 64)), None);
    }

    #[test]
    fn alignment_padding_never_drops_a_frame() {
        // 44 + 1514 = 1558 fits in 1600, but rounded up to 128 it is 1664.
        let l = TxLimits {
            max_pkts: 4,
            max_xfer: 1600,
            align: 128,
            mps: 512,
        };
        let frame = [3u8; 1514];
        let mut out = vec![0u8; l.buf_len()];
        let (n, used) = l.pack(&[&frame, &frame], &mut out);
        assert_eq!(used, 1);
        assert!((1558..=l.max_xfer).contains(&n));
        let mut got = 0;
        parse_packets(&out[..n], |f| got += usize::from(f == frame));
        assert_eq!(got, 1);
    }

    #[test]
    fn answers_device_keepalive() {
        let msg: Vec<u8> = [MSG_KEEPALIVE, 12, 77]
            .iter()
            .flat_map(|v: &u32| v.to_le_bytes())
            .collect();
        let want: Vec<u8> = [CMPLT | MSG_KEEPALIVE, 16, 77, 0]
            .iter()
            .flat_map(|v: &u32| v.to_le_bytes())
            .collect();
        assert_eq!(keepalive_cmplt(&msg).map(|r| r.to_vec()), Some(want));
        assert_eq!(keepalive_cmplt(&msg[..11]), None);
        assert_eq!(keepalive_cmplt(&[0u8; 16]), None);
    }

    #[test]
    fn rejects_unusable_mac() {
        assert_eq!(unicast_mac(&[0; 6]), None);
        assert_eq!(unicast_mac(&[0xff; 6]), None);
        assert_eq!(unicast_mac(&[1, 0, 0x5e, 0, 0, 1]), None);
        assert_eq!(unicast_mac(&[2, 1, 2, 3, 4]), None);
        assert_eq!(unicast_mac(&[2, 1, 2, 3, 4, 5]), Some([2, 1, 2, 3, 4, 5]));
    }

    /// xorshift64: deterministic, so a failure reproduces.
    struct Rng(u64);

    impl Rng {
        fn below(&mut self, n: usize) -> usize {
            self.0 ^= self.0 << 13;
            self.0 ^= self.0 >> 7;
            self.0 ^= self.0 << 17;
            (self.0 % n as u64) as usize
        }
    }

    fn random_limits(r: &mut Rng) -> TxLimits {
        let mut cmplt = [0u8; 52];
        for off in [32, 36, 40] {
            let v = match r.below(4) {
                0 => 0,
                1 => u32::MAX as usize,
                2 => r.below(16),
                _ => r.below(70_000),
            } as u32;
            cmplt[off..off + 4].copy_from_slice(&v.to_le_bytes());
        }
        let mut l = limits(1, 1, [64, 512, 1024][r.below(3)]);
        l.apply_init_cmplt(&cmplt);
        l
    }

    #[test]
    fn random_pack_parse_roundtrip() {
        let mut r = Rng(0x9e37_79b9_7f4a_7c15);
        let pool: Vec<u8> = (0..4096).map(|i| (i % 251) as u8).collect();
        let mut out = vec![0u8; 64 * 1024];
        for _ in 0..3000 {
            let l = random_limits(&mut r);
            let frames: Vec<&[u8]> = (0..1 + r.below(40))
                .map(|_| {
                    let at = r.below(64);
                    &pool[at..at + 14 + r.below(1501)]
                })
                .collect();
            let (n, used) = l.pack(&frames, &mut out[..l.buf_len()]);
            assert!(used > 0 && used <= l.max_pkts && n > 0, "{l:?}");
            assert!(n <= l.max_xfer && !n.is_multiple_of(l.mps), "{l:?} {n}");
            let mut got = 0;
            parse_packets(&out[..n], |f| {
                assert_eq!(f, frames[got]);
                got += 1;
            });
            assert_eq!(got, used, "{l:?}");
        }
    }

    #[test]
    fn random_input_never_panics_the_parsers() {
        let mut r = Rng(1);
        let frame = [0xa5u8; 200];
        let mut valid = vec![0u8; 2048];
        let (n, _) = limits(3, 8, 512).pack(&[&frame, &frame, &frame], &mut valid);
        for _ in 0..5000 {
            let mut b = if r.below(2) == 0 {
                valid[..n].to_vec()
            } else {
                (0..r.below(256)).map(|_| r.below(256) as u8).collect()
            };
            for _ in 0..1 + r.below(8) {
                if b.len() >= 4 {
                    let at = r.below(b.len() - 3);
                    let v = match r.below(3) {
                        0 => u32::MAX,
                        1 => r.below(1024) as u32,
                        _ => MSG_PACKET,
                    };
                    b[at..at + 4].copy_from_slice(&v.to_le_bytes());
                }
            }
            b.truncate(r.below(b.len() + 1));
            parse_packets(&b, |f| assert!(f.len() <= b.len()));
            let _ = parse_query_cmplt(&b);
            let _ = keepalive_cmplt(&b);
            limits(1, 1, 512).apply_init_cmplt(&b);
        }
    }

    /// Best of 7 runs, so scheduler noise does not count.
    fn ns_per_frame(mut run: impl FnMut() -> usize) -> f64 {
        (0..7)
            .map(|_| {
                let (t, mut frames) = (std::time::Instant::now(), 0);
                for _ in 0..20_000 {
                    frames += run();
                }
                t.elapsed().as_nanos() as f64 / frames as f64
            })
            .fold(f64::MAX, f64::min)
    }

    #[test]
    #[ignore = "benchmark"]
    fn bench_rndis() {
        // A Samsung phone's limits: 15 packets, 23,700 bytes, alignment 16.
        let l = TxLimits {
            max_pkts: 15,
            max_xfer: 23_700,
            align: 16,
            mps: 512,
        };
        let mut out = vec![0u8; l.buf_len()];
        for size in [1514, 60] {
            let frame = vec![0xa5u8; size];
            let (n, used) = l.pack_with(15, |_| &frame, &mut out);
            assert_eq!(used, 15);
            let pack = ns_per_frame(|| {
                let f = black_box(frame.as_slice());
                let r = black_box(&l).pack_with(black_box(15), |_| f, &mut out);
                black_box(&mut out);
                r.1
            });
            let parse = ns_per_frame(|| {
                let mut got = 0;
                parse_packets(black_box(&out[..n]), |f| {
                    black_box(f);
                    got += 1;
                });
                got
            });
            println!("rndis {size:>4} B x{used}: pack {pack:.2}, parse {parse:.2} ns/frame");
        }
    }
}
