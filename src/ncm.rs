//! CDC-NCM (USB Communications Class, Network Control Model 1.0): the tethering protocol of
//! Pixel 6 and later and of a growing number of Android phones (Linux is retiring RNDIS).
//!
//! macOS has a native NCM driver. This userspace implementation is used only when that driver
//! did not take the phone, so the tool never competes with, or detaches, a working native
//! driver. Datagrams travel in NCM Transfer Blocks (NTB16): a header (NTH16), the datagrams,
//! and a datagram pointer table (NDP16).

use crate::net::ETH_HDR;
use anyhow::{Context, Result};
use rusb::{DeviceHandle, GlobalContext};
use std::sync::atomic::{AtomicU16, Ordering};
use std::time::Duration;

const NTH16_SIG: u32 = 0x484D_434E; // "NCMH"
const NDP16_SIG: u32 = 0x304D_434E; // "NCM0": no CRC
const NDP16_SIG_CRC: u32 = 0x314D_434E; // "NCM1": each datagram carries a 4-byte CRC
const NTH16_LEN: usize = 12;
const GET_NTB_PARAMETERS: u8 = 0x80;
const SET_NTB_INPUT_SIZE: u8 = 0x86;
const SET_ETHERNET_PACKET_FILTER: u8 = 0x43;
/// Largest NTB we ask the phone to send us (also the receive buffer size).
const HOST_MAX_NTB_IN: u32 = 0x4000;
/// Upper bound on datagrams we pack per NTB, whatever the phone allows.
const MAX_DATAGRAMS: usize = 32;
const TIMEOUT: Duration = Duration::from_secs(1);

static SEQUENCE: AtomicU16 = AtomicU16::new(0);

/// NTB parameters negotiated with the phone (from GET_NTB_PARAMETERS).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Params {
    /// Size of NTBs the phone will send us (our receive buffers).
    pub in_max: usize,
    /// Largest NTB the phone accepts from us.
    pub out_max: usize,
    /// Datagram placement: its offset % out_divisor == out_remainder.
    /// Both this and `out_ndp_align` must be powers of two: the packer masks with them.
    pub out_divisor: usize,
    pub out_remainder: usize,
    /// NDP16 alignment in NTBs we send.
    pub out_ndp_align: usize,
    /// Datagrams per NTB the phone accepts.
    pub out_max_datagrams: usize,
    /// Bulk-OUT max packet size (to avoid transfers that would need a zero-length packet).
    pub mps: usize,
}

fn le16(b: &[u8], off: usize) -> usize {
    u16::from_le_bytes([b[off], b[off + 1]]) as usize
}

fn le32(b: &[u8], off: usize) -> u32 {
    u32::from_le_bytes(b[off..off + 4].try_into().unwrap())
}

fn put16(b: &mut [u8], off: usize, v: usize) {
    b[off..off + 2].copy_from_slice(&(v as u16).to_le_bytes());
}

impl Params {
    /// Decodes the 28-byte NTB parameter structure (CDC NCM 1.0, table 6-3).
    fn from_ntb_parameters(p: &[u8], mps: usize) -> Option<Self> {
        if p.len() < 28 {
            return None;
        }
        let out_max = (le32(p, 16) as usize).clamp(2048, 65535);
        // Linux's cdc_ncm rule (power of two, at least 4) with a ceiling that guarantees a
        // full frame still fits; otherwise a bogus value makes every frame get dropped.
        let align = |v: usize| {
            if v.is_power_of_two() && (4..=out_max / 8).contains(&v) {
                v
            } else {
                4
            }
        };
        let out_divisor = align(le16(p, 20));
        let remainder = Some(le16(p, 22)).filter(|&r| r < out_divisor).unwrap_or(0);
        Some(Params {
            in_max: (le32(p, 4) as usize).clamp(2048, 65535),
            out_max,
            out_divisor,
            // The device's remainder places the payload behind the Ethernet header (NCM 1.0
            // 3.3.4, as Linux reads it); store where the datagram itself must start.
            out_remainder: (remainder + out_divisor - ETH_HDR % out_divisor) % out_divisor,
            out_ndp_align: align(le16(p, 24)),
            out_max_datagrams: match le16(p, 26) {
                0 => MAX_DATAGRAMS,
                n => n.min(MAX_DATAGRAMS),
            },
            mps: mps.max(1),
        })
    }

    /// Receive buffer size.
    pub fn rx_buf_len(&self) -> usize {
        self.in_max
    }

    /// Transmit buffer size (always enough for one full frame).
    pub fn tx_buf_len(&self) -> usize {
        self.out_max.max(2048)
    }

    /// Packs frames `frame(0..count)` into one NTB16. Returns (bytes, frames consumed); a frame
    /// too large to fit alone is dropped rather than wedging the queue.
    pub fn pack_with<'a>(
        &self,
        count: usize,
        frame: impl Fn(usize) -> &'a [u8],
        out: &mut [u8],
    ) -> (usize, usize) {
        // One spare byte keeps the transfer off a max-packet boundary (no zero-length packet).
        // `soft` is the smaller of the phone's NTB limit and the buffer.
        let soft = self.out_max.min(out.len()).saturating_sub(1);
        if soft == 0 {
            return (0, 0);
        }
        let mut entries = [(0usize, 0usize); MAX_DATAGRAMS];
        let (mut pos, mut n) = (NTH16_LEN, 0);
        for i in 0..count {
            let f = frame(i);
            // Both alignments are powers of two: mask instead of dividing.
            let start = pos + (self.out_remainder.wrapping_sub(pos) & (self.out_divisor - 1));
            let end = start + f.len();
            let ndp = (end + self.out_ndp_align - 1) & !(self.out_ndp_align - 1);
            let total = ndp + 8 + 4 * (n + 2); // NDP header + entries + terminator
            if n > 0 && (n == self.out_max_datagrams || total > soft) {
                break;
            }
            if total > soft {
                return (0, 1);
            }
            out[pos..start].fill(0);
            out[start..end].copy_from_slice(f);
            entries[n] = (start, f.len());
            pos = end;
            n += 1;
        }
        if n == 0 {
            return (0, 0);
        }
        let ndp = pos.next_multiple_of(self.out_ndp_align);
        out[pos..ndp].fill(0);
        let ndp_len = 8 + 4 * (n + 1);
        out[ndp..ndp + 4].copy_from_slice(&NDP16_SIG.to_le_bytes());
        put16(out, ndp + 4, ndp_len);
        put16(out, ndp + 6, 0); // no next NDP
        for (k, &(idx, len)) in entries[..n].iter().enumerate() {
            put16(out, ndp + 8 + 4 * k, idx);
            put16(out, ndp + 10 + 4 * k, len);
        }
        out[ndp + 8 + 4 * n..ndp + ndp_len].fill(0); // terminator entry
        let mut total = ndp + ndp_len;
        if total.is_multiple_of(self.mps) {
            out[total] = 0; // padding covered by wBlockLength
            total += 1;
        }
        out[0..4].copy_from_slice(&NTH16_SIG.to_le_bytes());
        put16(out, 4, NTH16_LEN);
        put16(out, 6, SEQUENCE.fetch_add(1, Ordering::Relaxed) as usize);
        put16(out, 8, total);
        put16(out, 10, ndp);
        (total, n)
    }
}

/// Calls `on_frame` for every datagram in a received NTB16. Malformed data is skipped;
/// nothing here can panic on hostile input.
pub fn parse_ntb(buf: &[u8], mut on_frame: impl FnMut(&[u8])) {
    if buf.len() < NTH16_LEN || le32(buf, 0) != NTH16_SIG {
        return;
    }
    let block = match le16(buf, 8) {
        0 => buf.len(),
        n => n.min(buf.len()),
    };
    let mut ndp = le16(buf, 10);
    // Datagrams never overlap, so together they fit in the block. Without this, entries that all
    // point at the same bytes would turn one transfer into thousands of frames.
    let mut budget = block;
    // Follow the NDP chain; the bound stops a malicious loop of NDPs pointing at each other.
    for _ in 0..8 {
        if ndp < NTH16_LEN || ndp + 8 > block {
            return;
        }
        let crc = match le32(buf, ndp) {
            NDP16_SIG => 0,
            NDP16_SIG_CRC => 4,
            _ => return,
        };
        let ndp_len = le16(buf, ndp + 4).min(block - ndp);
        let mut e = ndp + 8;
        while e + 4 <= ndp + ndp_len {
            let (idx, len) = (le16(buf, e), le16(buf, e + 2));
            if idx == 0 || len == 0 {
                break;
            }
            if len > crc && idx + len <= block {
                if len > budget {
                    return;
                }
                budget -= len;
                on_frame(&buf[idx..idx + len - crc]);
            }
            e += 4;
        }
        let next = le16(buf, ndp + 6);
        // Only forward links are legal; a backwards or self link would replay datagrams.
        if next <= ndp {
            return;
        }
        ndp = next;
    }
}

/// NCM setup on a claimed function, before the data alt setting is selected. Reads the NTB
/// parameters (the only mandatory step), then caps NTB size and sets a filter, best effort.
pub fn setup(h: &DeviceHandle<GlobalContext>, ctrl_if: u8, out_mps: usize) -> Result<Params> {
    let idx = ctrl_if as u16;
    let mut p = [0u8; 28];
    let n = h
        .read_control(0xA1, GET_NTB_PARAMETERS, 0, idx, &mut p, TIMEOUT)
        .context("NCM GET_NTB_PARAMETERS")?;
    let mut params =
        Params::from_ntb_parameters(&p[..n], out_mps).context("malformed NCM NTB parameters")?;
    let want = params.in_max.min(HOST_MAX_NTB_IN as usize) as u32;
    if h.write_control(
        0x21,
        SET_NTB_INPUT_SIZE,
        0,
        idx,
        &want.to_le_bytes(),
        TIMEOUT,
    )
    .is_ok()
    {
        params.in_max = want as usize;
    }
    // DIRECTED | BROADCAST | ALL_MULTICAST; optional in the spec, ignored by many phones.
    let _ = h.write_control(0x21, SET_ETHERNET_PACKET_FILTER, 0x000E, idx, &[], TIMEOUT);
    Ok(params)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::hint::black_box;

    fn params() -> Params {
        Params {
            in_max: 16384,
            out_max: 16384,
            out_divisor: 4,
            out_remainder: 2,
            out_ndp_align: 4,
            out_max_datagrams: 3,
            mps: 512,
        }
    }

    #[test]
    fn decodes_ntb_parameters() {
        // Values as Android's f_ncm reports them.
        let mut p = [0u8; 28];
        put16(&mut p, 0, 28);
        put16(&mut p, 2, 1);
        p[4..8].copy_from_slice(&16384u32.to_le_bytes());
        p[16..20].copy_from_slice(&16384u32.to_le_bytes());
        put16(&mut p, 20, 4);
        put16(&mut p, 22, 0);
        put16(&mut p, 24, 4);
        put16(&mut p, 26, 0);
        let got = Params::from_ntb_parameters(&p, 512).unwrap();
        assert_eq!(
            (
                got.out_max,
                got.out_divisor,
                got.out_ndp_align,
                got.out_max_datagrams
            ),
            (16384, 4, 4, 32)
        );
    }

    #[test]
    fn pack_parse_roundtrip() {
        let frames: Vec<Vec<u8>> = (0..5u8).map(|i| vec![i; 60 + 97 * i as usize]).collect();
        let p = params();
        let mut out = vec![0u8; p.tx_buf_len()];
        let (n, used) = p.pack_with(frames.len(), |i| &frames[i], &mut out);
        assert_eq!(used, 3, "respects wNtbOutMaxDatagrams");
        assert_eq!(le16(&out, 8), n, "wBlockLength covers the whole transfer");
        let mut got = Vec::new();
        parse_ntb(&out[..n], |f| got.push(f.to_vec()));
        assert_eq!(got, frames[..3]);
        // Datagram placement honours divisor/remainder.
        let ndp = le16(&out, 10);
        for k in 0..3 {
            assert_eq!(le16(&out, ndp + 8 + 4 * k) % 4, 2);
        }
    }

    #[test]
    fn parse_follows_forward_ndp_chain() {
        // Two NDPs, one datagram each: both frames arrive, and the chain stops at a null link.
        let mut b = vec![0u8; 80];
        b[0..4].copy_from_slice(&NTH16_SIG.to_le_bytes());
        put16(&mut b, 8, 80);
        put16(&mut b, 10, 12);
        for (ndp, next, idx) in [(12, 32, 48), (32, 0, 64)] {
            b[ndp..ndp + 4].copy_from_slice(&NDP16_SIG.to_le_bytes());
            put16(&mut b, ndp + 4, 16);
            put16(&mut b, ndp + 6, next);
            put16(&mut b, ndp + 8, idx);
            put16(&mut b, ndp + 10, 8);
            b[idx..idx + 8].fill(ndp as u8);
        }
        let mut got = Vec::new();
        parse_ntb(&b, |f| got.push(f.to_vec()));
        assert_eq!(got, vec![vec![12u8; 8], vec![32u8; 8]]);
        // A backwards link closes the chain after the NDP it reuses was already consumed.
        put16(&mut b, 38, 12);
        got.clear();
        parse_ntb(&b, |f| got.push(f.to_vec()));
        assert_eq!(got, vec![vec![12u8; 8], vec![32u8; 8]]);
    }

    #[test]
    fn parse_strips_crc_and_skips_bad_datagrams() {
        let mut b = vec![0u8; 48];
        b[0..4].copy_from_slice(&NTH16_SIG.to_le_bytes());
        put16(&mut b, 8, 48);
        put16(&mut b, 10, 12);
        b[12..16].copy_from_slice(&NDP16_SIG_CRC.to_le_bytes());
        put16(&mut b, 16, 16);
        put16(&mut b, 20, 40);
        put16(&mut b, 22, 8); // 4 bytes payload + 4-byte CRC
        b[40..48].copy_from_slice(b"abcdCRC!");
        let mut got = Vec::new();
        parse_ntb(&b, |f| got.push(f.to_vec()));
        assert_eq!(got, vec![b"abcd".to_vec()]);
        // Length equal to the CRC alone leaves no payload.
        put16(&mut b, 22, 4);
        got.clear();
        parse_ntb(&b, |f| got.push(f.to_vec()));
        assert!(got.is_empty());
        // Datagram running past wBlockLength is skipped, not sliced.
        put16(&mut b, 22, 0xffff);
        got.clear();
        parse_ntb(&b, |f| got.push(f.to_vec()));
        assert!(got.is_empty());
    }

    #[test]
    fn pack_respects_out_max_smaller_than_buffer() {
        let p = Params {
            out_max: 1600,
            ..params()
        };
        let mut out = vec![0u8; p.tx_buf_len()];
        assert!(out.len() > p.out_max);
        let ok = vec![0u8; 1400];
        let (n, used) = p.pack_with(1, |_| &ok, &mut out);
        assert_eq!(used, 1);
        assert!(n <= p.out_max);
        let big = vec![0u8; 1600];
        assert_eq!(
            p.pack_with(1, |_| &big, &mut out),
            (0, 1),
            "over wNtbOutMaxSize"
        );
    }

    #[test]
    fn parse_rejects_garbage_and_loops() {
        let mut calls = 0;
        parse_ntb(&[0xff; 64], |_| calls += 1);
        parse_ntb(&[], |_| calls += 1);
        // An NDP that points at itself must not loop forever.
        let mut b = vec![0u8; 64];
        b[0..4].copy_from_slice(&NTH16_SIG.to_le_bytes());
        put16(&mut b, 4, 12);
        put16(&mut b, 8, 64);
        put16(&mut b, 10, 12);
        b[12..16].copy_from_slice(&NDP16_SIG.to_le_bytes());
        put16(&mut b, 16, 16);
        put16(&mut b, 18, 12); // next NDP = itself
        parse_ntb(&b, |_| calls += 1);
        assert_eq!(calls, 0);
    }

    #[test]
    fn parse_survives_hostile_ntbs() {
        let mut calls = 0;
        // wBlockLength far beyond the transfer, then NDP entries beyond the block.
        let mut b = vec![0u8; 40];
        b[0..4].copy_from_slice(&NTH16_SIG.to_le_bytes());
        put16(&mut b, 8, 0xffff);
        put16(&mut b, 10, 12);
        parse_ntb(&b, |_| calls += 1);
        b[12..16].copy_from_slice(&NDP16_SIG.to_le_bytes());
        put16(&mut b, 16, 0xffff); // NDP length beyond the block
        put16(&mut b, 20, 0xfff0); // datagram offset beyond the block
        put16(&mut b, 22, 0xfff0); // datagram length beyond the block
        parse_ntb(&b, |_| calls += 1);
        assert_eq!(calls, 0);

        // Every truncation of a valid block parses and yields only in-bounds frames.
        let p = params();
        let frame = vec![9u8; 100];
        let mut out = vec![0u8; p.tx_buf_len()];
        let (n, _) = p.pack_with(1, |_| &frame, &mut out);
        for cut in 0..=n {
            parse_ntb(&out[..cut], |f| assert!(f.len() <= cut));
        }
    }

    fn ntb_parameters(out_max: u32, divisor: usize, remainder: usize, align: usize) -> [u8; 28] {
        let mut p = [0u8; 28];
        p[4..8].copy_from_slice(&16384u32.to_le_bytes());
        p[16..20].copy_from_slice(&out_max.to_le_bytes());
        put16(&mut p, 20, divisor);
        put16(&mut p, 22, remainder);
        put16(&mut p, 24, align);
        p
    }

    #[test]
    fn remainder_aligns_the_payload_not_the_ethernet_header() {
        let p = Params::from_ntb_parameters(&ntb_parameters(16384, 32, 4, 4), 512).unwrap();
        let mut out = vec![0u8; p.tx_buf_len()];
        let frame = [1u8; 60];
        let (_, used) = p.pack_with(3, |_| &frame, &mut out);
        assert_eq!(used, 3);
        let ndp = le16(&out, 10);
        for k in 0..3 {
            assert_eq!((le16(&out, ndp + 8 + 4 * k) + ETH_HDR) % 32, 4);
        }
    }

    #[test]
    fn hostile_alignment_values_still_send_full_frames() {
        let frame = [2u8; 1514];
        for v in [0, 1, 3, 1024, 2048, 32768, 65535] {
            for params in [
                ntb_parameters(2048, v, 0, 4),
                ntb_parameters(2048, 4, v, 4),
                ntb_parameters(2048, 4, 0, v),
            ] {
                let p = Params::from_ntb_parameters(&params, 512).unwrap();
                let mut out = vec![0u8; p.tx_buf_len()];
                let (n, used) = p.pack_with(1, |_| &frame, &mut out);
                assert!(n > 0 && used == 1, "{v}: {p:?}");
            }
        }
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

        fn edge(&mut self) -> usize {
            match self.below(4) {
                0 => self.below(8),
                1 => 1 << self.below(16),
                2 => 65535 - self.below(8),
                _ => self.below(65536),
            }
        }
    }

    #[test]
    fn random_pack_parse_roundtrip() {
        let mut r = Rng(0x9e37_79b9_7f4a_7c15);
        let pool: Vec<u8> = (0..4096).map(|i| (i % 251) as u8).collect();
        let mut out = vec![0u8; 65535];
        for _ in 0..3000 {
            let mut raw = ntb_parameters(r.edge() as u32, r.edge(), r.edge(), r.edge());
            put16(&mut raw, 26, r.edge());
            let p = Params::from_ntb_parameters(&raw, [64, 512, 1024][r.below(3)]).unwrap();
            let frames: Vec<&[u8]> = (0..1 + r.below(40))
                .map(|_| {
                    let at = r.below(64);
                    &pool[at..at + 14 + r.below(1501)]
                })
                .collect();
            let (n, used) = p.pack_with(frames.len(), |i| frames[i], &mut out[..p.tx_buf_len()]);
            assert!(used > 0 && used <= p.out_max_datagrams && n > 0, "{p:?}");
            assert!(n <= p.out_max && !n.is_multiple_of(p.mps), "{p:?} {n}");
            assert_eq!(le16(&out, 8), n);
            let mut got = 0;
            parse_ntb(&out[..n], |f| {
                assert_eq!(f, frames[got]);
                got += 1;
            });
            assert_eq!(got, used, "{p:?}");
        }
    }

    #[test]
    fn random_input_never_panics_the_parser() {
        let mut r = Rng(1);
        let frame = [0xa5u8; 200];
        let p = params();
        let mut valid = vec![0u8; p.tx_buf_len()];
        let (n, _) = p.pack_with(3, |_| &frame, &mut valid);
        let ndp = le16(&valid, 10);
        for _ in 0..5000 {
            let mut b = if r.below(4) > 0 {
                valid[..n].to_vec()
            } else {
                (0..r.below(256)).map(|_| r.below(256) as u8).collect()
            };
            for _ in 0..1 + r.below(8) {
                if b.len() >= 4 {
                    // Favour the NTH16 and NDP16 fields, where the offsets live.
                    let at = match r.below(3) {
                        0 => 4 + r.below(8),
                        1 => ndp + r.below(24),
                        _ => r.below(b.len()),
                    }
                    .min(b.len() - 2);
                    let v = r.edge() % [65536, 1024][r.below(2)];
                    put16(&mut b, at, v);
                }
            }
            if r.below(3) == 0 {
                b.truncate(r.below(b.len() + 1));
            }
            parse_ntb(&b, |f| assert!(f.len() <= b.len()));
            let _ = Params::from_ntb_parameters(&b, 512);
        }
    }

    #[test]
    fn overlapping_datagrams_cannot_multiply_a_transfer() {
        let mut b = vec![0u8; 16384];
        b[0..4].copy_from_slice(&NTH16_SIG.to_le_bytes());
        put16(&mut b, 8, 16384);
        put16(&mut b, 10, 2048);
        b[2048..2052].copy_from_slice(&NDP16_SIG.to_le_bytes());
        put16(&mut b, 2052, 16384 - 2048);
        for e in (2056..16384).step_by(4) {
            put16(&mut b, e, 12);
            put16(&mut b, e + 2, 1514);
        }
        let mut total = 0;
        parse_ntb(&b, |f| total += f.len());
        assert!(total > 0 && total <= b.len(), "{total}");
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
    fn bench_ncm() {
        // 16 KiB blocks, as Android's f_ncm asks for.
        let p = Params {
            out_max_datagrams: MAX_DATAGRAMS,
            ..params()
        };
        let mut out = vec![0u8; p.tx_buf_len()];
        for size in [1514, 60] {
            let frame = vec![0xa5u8; size];
            let (n, used) = p.pack_with(MAX_DATAGRAMS, |_| &frame, &mut out);
            let pack = ns_per_frame(|| {
                let f = black_box(frame.as_slice());
                let r = black_box(&p).pack_with(black_box(MAX_DATAGRAMS), |_| f, &mut out);
                black_box(&mut out);
                r.1
            });
            let parse = ns_per_frame(|| {
                let mut got = 0;
                parse_ntb(black_box(&out[..n]), |f| {
                    black_box(f);
                    got += 1;
                });
                got
            });
            println!("ncm {size:>4} B x{used}: pack {pack:.2}, parse {parse:.2} ns/frame");
        }
    }
}
