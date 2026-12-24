//! Deterministic random numbers and structure-preserving mutation.

pub struct Rng(u64);

impl Rng {
    pub fn new(seed: u64) -> Self {
        Rng(seed | 1)
    }

    pub fn next(&mut self) -> u64 {
        self.0 ^= self.0 << 13;
        self.0 ^= self.0 >> 7;
        self.0 ^= self.0 << 17;
        self.0
    }

    /// Uniform-enough value in `0..n`; 0 when `n` is 0.
    pub fn below(&mut self, n: usize) -> usize {
        (self.next() % n.max(1) as u64) as usize
    }

    pub fn bytes(&mut self, len: usize) -> Vec<u8> {
        (0..len).map(|_| self.next() as u8).collect()
    }
}

/// Longest input tried: past the 64 KiB ceiling of every 16-bit length field.
const MAX_LEN: usize = 70_000;

/// Values that sit on the edges of length and offset checks.
const EDGES: [u32; 20] = [
    0,
    1,
    2,
    3,
    4,
    8,
    12,
    16,
    44,
    0x7f,
    0xff,
    512,
    1514,
    0x4000,
    0x7fff,
    0xffff,
    0x1_0000,
    0x7fff_ffff,
    0xffff_fff8,
    0xffff_ffff,
];

fn write_edge(rng: &mut Rng, b: &mut [u8]) {
    let mut v = EDGES[rng.below(EDGES.len())];
    match rng.below(4) {
        0 => v = v.wrapping_add(1),
        1 => v = v.wrapping_sub(1),
        2 => v = (b.len() as u32).wrapping_sub(rng.below(48) as u32),
        _ => {}
    }
    let at = rng.below(b.len());
    let wide = if rng.below(2) == 0 {
        v.to_le_bytes().to_vec()
    } else {
        (v as u16).to_le_bytes().to_vec()
    };
    let mut bytes = wide;
    if rng.below(3) == 0 {
        bytes.reverse(); // big-endian fields (IP, UDP, DHCP)
    }
    for (dst, src) in b[at..].iter_mut().zip(bytes) {
        *dst = src;
    }
}

/// A corrupted copy of one of the seeds (occasionally pure noise).
pub fn mutate(rng: &mut Rng, seeds: &[Vec<u8>]) -> Vec<u8> {
    if rng.below(32) == 0 {
        let len = rng.below(2048);
        return rng.bytes(len);
    }
    let mut b = seeds[rng.below(seeds.len())].clone();
    for _ in 0..rng.below(8) {
        if b.is_empty() {
            b.push(rng.next() as u8);
        }
        let len = b.len();
        let at = rng.below(len);
        let n = 1 + rng.below(64).min(len - at - 1);
        match rng.below(9) {
            0 => b[at] ^= 1 << rng.below(8),
            1 => b[at] = rng.next() as u8,
            2 | 3 => write_edge(rng, &mut b),
            4 => b.truncate(at),
            5 => {
                b.drain(at..at + n);
            }
            6 => {
                let chunk = b[at..at + n].to_vec();
                let to = rng.below(len);
                b.splice(to..to, chunk);
            }
            7 => {
                let other = &seeds[rng.below(seeds.len())];
                b.truncate(at);
                b.extend_from_slice(&other[rng.below(other.len())..]);
            }
            _ => {
                let extra = rng.below(256);
                b.extend(rng.bytes(extra));
            }
        }
        b.truncate(MAX_LEN);
    }
    b
}
