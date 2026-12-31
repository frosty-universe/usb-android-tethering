//! USB network-function layer: finds tethering phones, opens them, and hides which of the
//! three tethering protocols a phone speaks behind one [`Framing`] used by the data path.
//!
//! | Protocol | Used by | Control interface | Handled by |
//! |---|---|---|---|
//! | RNDIS | most Android phones | `E0/01/03`, `02/02/FF`, `EF/04/01`, `EF/01/01` | this tool |
//! | CDC-NCM | Pixel 6+, newer phones | `02/0D/00` | macOS natively; this tool as fallback |
//! | CDC-ECM | some phones and gadgets | `02/06/00` | macOS natively; this tool as fallback |
//!
//! For NCM and ECM the tool only steps in when macOS's own driver has not claimed the phone,
//! and it never detaches a native driver.

use crate::{ncm, rndis};
use anyhow::{Context, Result};
use rusb::{Direction, GlobalContext, TransferType, UsbContext};
use std::collections::HashMap;
use std::io::Read;
use std::process::{Command, Stdio};
use std::sync::{Arc, Mutex, MutexGuard, mpsc};
use std::time::{Duration, Instant};

/// How long a new NCM/ECM phone is left alone so macOS's native driver can claim it first.
const NATIVE_GRACE: Duration = Duration::from_secs(4);
/// How long macOS gets to create a network interface before the phone counts as stalled.
const STALL_AFTER: Duration = Duration::from_secs(15);
/// Lets the poll that crosses [`STALL_AFTER`] still run; bounds polling if nothing asks.
const SETTLE_SLACK: Duration = Duration::from_secs(3);
/// Slightly under the 30 s hotplug backstop, so each backstop pass looks again.
const STALLED_RECHECK: Duration = Duration::from_secs(25);
/// Upper bound on the `ioreg` call, which runs on the main loop.
const IOREG_TIMEOUT: Duration = Duration::from_secs(2);
const APPLE_VID: u16 = 0x05ac;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Protocol {
    Rndis,
    Ncm,
    Ecm,
}

impl Protocol {
    pub fn name(self) -> &'static str {
        match self {
            Protocol::Rndis => "RNDIS",
            Protocol::Ncm => "CDC-NCM",
            Protocol::Ecm => "CDC-ECM",
        }
    }

    fn of_control(class: u8, sub: u8, proto: u8) -> Option<Self> {
        if rndis::is_control_interface(class, sub, proto) {
            Some(Protocol::Rndis)
        } else {
            match (class, sub) {
                (0x02, 0x0D) => Some(Protocol::Ncm),
                (0x02, 0x06) => Some(Protocol::Ecm),
                _ => None,
            }
        }
    }
}

/// A tethering function found on the bus (not yet opened).
pub struct Found {
    device: rusb::Device<GlobalContext>,
    pub vid: u16,
    pub pid: u16,
    pub protocol: Protocol,
    config: u8,
    ctrl_if: u8,
    int_ep: Option<u8>,
    data_if: u8,
    data_alt: u8,
    ep_in: u8,
    ep_out: u8,
    out_mps: usize,
}

impl Found {
    pub fn describe(&self) -> String {
        let name = self
            .device
            .open()
            .ok()
            .and_then(|h| {
                let d = self.device.device_descriptor().ok()?;
                h.read_product_string_ascii(&d).ok()
            })
            .map_or_else(|| "unknown".into(), |n| printable(&n));
        format!(
            "{:04x}:{:04x} \"{}\" {} (bus {} addr {}, ctrl if {}, data if {})",
            self.vid,
            self.pid,
            name,
            self.protocol.name(),
            self.device.bus_number(),
            self.device.address(),
            self.ctrl_if,
            self.data_if
        )
    }
}

/// A name the device chose, safe to print: it must not drive the terminal or reorder the line.
fn printable(name: &str) -> String {
    name.chars()
        .map(|c| {
            if c == '\t' || crate::logging::is_hostile(c) {
                '?'
            } else {
                c
            }
        })
        .collect()
}

/// CDC class-specific descriptors (CS_INTERFACE, type 0x24) attached to a control interface.
fn cs_descriptors(extra: &[u8]) -> impl Iterator<Item = &[u8]> {
    let mut rest = extra;
    std::iter::from_fn(move || {
        let len = *rest.first()? as usize;
        if len < 3 || len > rest.len() {
            return None;
        }
        let (d, tail) = rest.split_at(len);
        rest = tail;
        Some(d)
    })
    .filter(|d| d[1] == 0x24)
}

/// The data interface named by the CDC Union functional descriptor (subtype 0x06).
fn union_data_interface(extra: &[u8]) -> Option<u8> {
    cs_descriptors(extra)
        .find(|d| d[2] == 0x06 && d.len() >= 5)
        .map(|d| d[4])
}

type DataIface = (u8, u8, u8, u8, usize); // interface, alt, ep in, ep out, out mps

/// Picks the CDC-Data interface: the Union descriptor's choice if it has bulk endpoints,
/// otherwise the one right after the control interface, otherwise any.
fn data_interface(
    cfg: &rusb::ConfigDescriptor,
    ctrl_if: u8,
    union: Option<u8>,
) -> Option<DataIface> {
    let mut best: Option<(u8, DataIface)> = None; // (rank, candidate): lower rank wins
    for iface in cfg.interfaces() {
        for alt in iface.descriptors() {
            if alt.class_code() != 0x0A {
                continue;
            }
            let bulk = |dir| {
                alt.endpoint_descriptors()
                    .find(|e| e.transfer_type() == TransferType::Bulk && e.direction() == dir)
            };
            let (Some(i), Some(o)) = (bulk(Direction::In), bulk(Direction::Out)) else {
                continue;
            };
            let n = alt.interface_number();
            let rank = if Some(n) == union {
                0
            } else if ctrl_if.checked_add(1) == Some(n) {
                1
            } else {
                2
            };
            let cand = (
                n,
                alt.setting_number(),
                i.address(),
                o.address(),
                o.max_packet_size() as usize,
            );
            if best.is_none_or(|(r, _)| rank < r) {
                best = Some((rank, cand));
            }
        }
    }
    best.map(|(_, c)| c)
}

/// (bus, address, vid, pid).
type Key = (u8, u8, u16, u16);

fn key_of(device: &rusb::Device<GlobalContext>, vid: u16, pid: u16) -> Key {
    (device.bus_number(), device.address(), vid, pid)
}

/// What is remembered about one attached NCM/ECM device.
struct Seen {
    first: Instant,
    /// The last [`find_all`] took it for this tool.
    ours: bool,
    /// Nothing left to wait for.
    settled: bool,
    checked: Option<(Instant, NativeStatus)>,
    serial: Option<String>,
}

#[derive(Default)]
struct Tracker(HashMap<Key, Seen>);

impl Tracker {
    fn entry(&mut self, key: Key, now: Instant) -> &mut Seen {
        self.0.entry(key).or_insert(Seen {
            first: now,
            ours: false,
            settled: false,
            checked: None,
            serial: None,
        })
    }

    /// Forgets unplugged devices, so a replug starts a fresh grace period.
    fn retain_attached(&mut self, attached: &[Key]) {
        self.0.retain(|k, _| attached.contains(k));
    }

    fn set_ours(&mut self, key: Key, ours: bool, now: Instant) {
        let seen = self.entry(key, now);
        seen.ours = ours;
        seen.settled |= ours;
    }

    fn is_ours(&self, key: Key) -> bool {
        self.0.get(&key).is_some_and(|s| s.ours)
    }

    fn needs_probe(&mut self, key: Key, now: Instant) -> bool {
        match self.entry(key, now).checked {
            None => true,
            Some((_, NativeStatus::Working)) => false,
            Some((at, NativeStatus::Stalled)) => now.duration_since(at) >= STALLED_RECHECK,
            Some((at, NativeStatus::Pending)) => {
                now.duration_since(at) >= Duration::from_millis(500)
            }
        }
    }

    /// `interface` is whether macOS has one for the device, or `None` if that is unknown.
    fn record(&mut self, key: Key, interface: Option<bool>, now: Instant) {
        let seen = self.entry(key, now);
        let age = now.duration_since(seen.first);
        let status = native_status(age, interface);
        seen.settled |= status == NativeStatus::Working || age >= STALL_AFTER;
        seen.checked = Some((now, status));
    }

    fn status(&self, key: Key) -> NativeStatus {
        self.0
            .get(&key)
            .and_then(|s| s.checked)
            .map_or(NativeStatus::Pending, |(_, status)| status)
    }

    fn pending(&self, now: Instant) -> bool {
        self.0
            .values()
            .any(|s| !s.settled && now.duration_since(s.first) < STALL_AFTER + SETTLE_SLACK)
    }
}

static TRACKER: Mutex<Option<Tracker>> = Mutex::new(None);

fn tracker() -> MutexGuard<'static, Option<Tracker>> {
    TRACKER.lock().unwrap_or_else(|e| e.into_inner())
}

fn with_tracker<T>(f: impl FnOnce(&mut Tracker) -> T) -> T {
    f(tracker().get_or_insert_with(Tracker::default))
}

fn native_status(age: Duration, interface: Option<bool>) -> NativeStatus {
    match interface {
        Some(true) => NativeStatus::Working,
        Some(false) if age >= STALL_AFTER => NativeStatus::Stalled,
        _ => NativeStatus::Pending,
    }
}

/// For each USB device in `ioreg -r -c IOUSBHostDevice -l -w 0` output, whether its own subtree
/// (not that of a device behind it, as on a hub) holds an `enN` interface.
fn parse_ioreg(text: &str) -> Vec<(Key, bool)> {
    #[derive(Default)]
    struct Usb {
        location: Option<u32>,
        address: Option<u8>,
        vid: Option<u16>,
        pid: Option<u16>,
        ethernet: bool,
    }
    let mut devices: Vec<Usb> = Vec::new();
    let mut path: Vec<(usize, Option<usize>)> = Vec::new(); // (column, device index)
    let mut in_properties = false;
    for line in text.lines() {
        let body = line.trim_start_matches([' ', '|']);
        if let Some(node) = body.strip_prefix("+-o ") {
            let column = line.len() - body.len();
            while path.last().is_some_and(|&(c, _)| c >= column) {
                path.pop();
            }
            let is_device = node.split_once("<class ").is_some_and(|(_, c)| {
                matches!(
                    c.split([',', '>']).next(),
                    Some("IOUSBHostDevice" | "IOUSBDevice")
                )
            });
            path.push((
                column,
                is_device.then(|| {
                    devices.push(Usb::default());
                    devices.len() - 1
                }),
            ));
        } else if body == "{" {
            in_properties = true;
        } else if body == "}" {
            in_properties = false;
        } else if let Some((key, value)) = body.split_once("\" = ") {
            let key = key.trim_start_matches('"');
            if key == "BSD Name" {
                let unit = value.trim_matches('"').strip_prefix("en");
                if unit.is_some_and(|n| !n.is_empty() && n.bytes().all(|b| b.is_ascii_digit()))
                    && let Some(i) = path.iter().rev().find_map(|&(_, d)| d)
                {
                    devices[i].ethernet = true;
                }
            } else if let Some(&(_, Some(i))) = path.last() {
                let d = &mut devices[i];
                match key {
                    "locationID" => d.location = value.parse().ok(),
                    "USB Address" | "kUSBAddress" => d.address = value.parse().ok(),
                    "idVendor" => d.vid = value.parse().ok(),
                    "idProduct" => d.pid = value.parse().ok(),
                    _ => {}
                }
            }
        }
    }
    // In a cut-off dump a missing interface may simply not have been printed.
    let truncated = in_properties || !text.ends_with('\n');
    devices
        .into_iter()
        .filter(|d| d.ethernet || !truncated)
        .filter_map(|d| {
            let bus = (d.location? >> 24) as u8; // as libusb numbers buses on macOS
            Some(((bus, d.address?, d.vid?, d.pid?), d.ethernet))
        })
        .collect()
}

fn has_interface(devices: &[(Key, bool)], key: Key) -> Option<bool> {
    devices
        .iter()
        .filter(|(k, _)| *k == key)
        .map(|&(_, e)| e)
        .reduce(|a, b| a || b)
}

/// The command's output, or `None` if it fails or outlives `timeout`.
pub(crate) fn run_bounded(cmd: &mut Command, timeout: Duration) -> Option<Vec<u8>> {
    let deadline = Instant::now() + timeout;
    let mut child = cmd
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
        .ok()?;
    let stdout = child.stdout.take()?;
    // Drained on a thread: a full pipe would stall the child until the deadline.
    let (tx, rx) = mpsc::channel();
    std::thread::spawn(move || {
        let mut out = Vec::new();
        let read = stdout.take(16 << 20).read_to_end(&mut out);
        let _ = tx.send(read.ok().map(|_| out));
    });
    let out = rx.recv_timeout(timeout).ok().flatten();
    while out.is_some() && Instant::now() < deadline {
        match child.try_wait() {
            Ok(Some(status)) => return out.filter(|_| status.success()),
            Ok(None) => std::thread::sleep(Duration::from_millis(5)),
            Err(_) => break,
        }
    }
    let _ = child.kill();
    std::thread::spawn(move || child.wait()); // reap without risking a block here
    None
}

fn read_ioreg() -> Vec<(Key, bool)> {
    let mut cmd = Command::new("/usr/sbin/ioreg");
    cmd.args(["-r", "-c", "IOUSBHostDevice", "-l", "-w", "0"]);
    run_bounded(&mut cmd, IOREG_TIMEOUT)
        .map(|out| parse_ioreg(&String::from_utf8_lossy(&out)))
        .unwrap_or_default()
}

/// The interfaces that must have no driver before an NCM/ECM phone may be taken. Driver state
/// is only known for the active configuration, and switching away from it drops every driver.
fn must_be_free(active: Option<(u8, Vec<u8>)>, config: u8, ctrl_if: u8) -> Vec<u8> {
    match active {
        Some((number, interfaces)) if number != config => interfaces,
        _ => vec![ctrl_if],
    }
}

/// True once an NCM/ECM device has been present long enough and macOS's native driver has
/// not claimed it; false while macOS may still be attaching or when it owns the device.
fn ncm_ecm_is_ours(f: &Found) -> bool {
    // iPhones carry NCM too, but those interfaces are never a tether for us.
    if f.vid == APPLE_VID {
        return false;
    }
    let key = key_of(&f.device, f.vid, f.pid);
    let now = Instant::now();
    let first = with_tracker(|t| t.entry(key, now).first);
    // If the native driver is attached (or we can't tell), leave the phone to macOS.
    let ours = now.duration_since(first) >= NATIVE_GRACE
        && f.device.open().is_ok_and(|h| {
            let active = f
                .device
                .active_config_descriptor()
                .ok()
                .map(|c| (c.number(), c.interfaces().map(|i| i.number()).collect()));
            must_be_free(active, f.config, f.ctrl_if)
                .into_iter()
                .all(|i| h.kernel_driver_active(i).is_ok_and(|active| !active))
        });
    with_tracker(|t| t.set_ours(key, ours, now));
    ours
}

/// True while a new NCM/ECM phone's fate is open (callers should rescan soon).
pub fn native_check_pending() -> bool {
    tracker()
        .as_ref()
        .is_some_and(|t| t.pending(Instant::now()))
}

/// The tethering function a device offers, preferring the active configuration. Reads only
/// descriptors: the device is not opened.
fn tether_function(
    device: &rusb::Device<GlobalContext>,
    desc: &rusb::DeviceDescriptor,
) -> Option<Found> {
    let active = device.active_config_descriptor().ok().map(|c| c.number());
    let mut configs: Vec<_> = (0..desc.num_configurations())
        .filter_map(|i| device.config_descriptor(i).ok())
        .collect();
    configs.sort_by_key(|c| Some(c.number()) != active);
    configs.iter().find_map(|cfg| {
        let (protocol, ctrl_if, int_ep, union) = cfg
            .interfaces()
            .flat_map(|i| i.descriptors().collect::<Vec<_>>())
            .find_map(|alt| {
                let protocol = Protocol::of_control(
                    alt.class_code(),
                    alt.sub_class_code(),
                    alt.protocol_code(),
                )?;
                let int_ep = alt
                    .endpoint_descriptors()
                    .find(|e| {
                        e.transfer_type() == TransferType::Interrupt
                            && e.direction() == Direction::In
                    })
                    .map(|e| e.address());
                Some((
                    protocol,
                    alt.interface_number(),
                    int_ep,
                    union_data_interface(alt.extra()),
                ))
            })?;
        let (data_if, data_alt, ep_in, ep_out, out_mps) = data_interface(cfg, ctrl_if, union)?;
        Some(Found {
            vid: desc.vendor_id(),
            pid: desc.product_id(),
            protocol,
            config: cfg.number(),
            ctrl_if,
            int_ep,
            data_if,
            data_alt,
            ep_in,
            ep_out,
            out_mps: out_mps.max(1),
            device: device.clone(),
        })
    })
}

/// Every tethering function this tool should drive: all RNDIS phones, plus NCM/ECM phones
/// that macOS's native driver did not claim.
pub fn find_all() -> Result<Vec<Found>> {
    let mut out = Vec::new();
    let mut attached = Vec::new();
    for device in GlobalContext::default().devices()?.iter() {
        let Ok(desc) = device.device_descriptor() else {
            continue;
        };
        attached.push(key_of(&device, desc.vendor_id(), desc.product_id()));
        if let Some(f) = tether_function(&device, &desc)
            && (f.protocol == Protocol::Rndis || ncm_ecm_is_ours(&f))
        {
            out.push(f);
        }
    }
    with_tracker(|t| t.retain_attached(&attached));
    // RNDIS first: it is the protocol macOS can never handle itself.
    out.sort_by_key(|f| f.protocol != Protocol::Rndis);
    Ok(out)
}

/// How Ethernet frames are wrapped in USB transfers for the phone's protocol.
#[derive(Clone, Copy, Debug)]
pub enum Framing {
    Rndis(rndis::TxLimits),
    Ncm(ncm::Params),
    /// One raw Ethernet frame per transfer.
    Ecm {
        mps: usize,
        mtu: usize,
    },
}

const ETHERNET_MTU: usize = 1500;

impl Framing {
    pub fn rx_buf_len(&self) -> usize {
        match self {
            Framing::Rndis(_) => rndis::HOST_MAX_TRANSFER as usize,
            // A bulk-IN buffer that is not a multiple of the max packet size can be overflowed.
            // At high speed and above IN and OUT share that size; 64 covers full speed.
            Framing::Ncm(p) => p.rx_buf_len().next_multiple_of(p.mps.max(64)),
            Framing::Ecm { mps, mtu } => {
                (crate::net::ETH_HDR + mtu + 4).next_multiple_of((*mps).max(64))
            }
        }
    }

    pub fn tx_buf_len(&self) -> usize {
        match self {
            Framing::Rndis(l) => l.buf_len(),
            Framing::Ncm(p) => p.tx_buf_len(),
            Framing::Ecm { mtu, .. } => crate::net::ETH_HDR + mtu + 4,
        }
    }

    /// Calls `on_frame` for each Ethernet frame in one received transfer.
    pub fn parse(&self, buf: &[u8], on_frame: impl FnMut(&[u8])) {
        match self {
            Framing::Rndis(_) => rndis::parse_packets(buf, on_frame),
            Framing::Ncm(_) => ncm::parse_ntb(buf, on_frame),
            Framing::Ecm { mtu, .. } => {
                let mut on_frame = on_frame;
                let buf = &buf[..buf.len().min(crate::net::ETH_HDR + *mtu + 4)];
                if buf.len() >= crate::net::ETH_HDR {
                    let frame = match crate::net::parse_eth(buf) {
                        Some(eth) if eth.ethertype == crate::net::ETHERTYPE_IPV4 => {
                            crate::net::trim_ipv4(eth.payload)
                                .map_or(&buf[..crate::net::ETH_HDR], |payload| {
                                    &buf[..crate::net::ETH_HDR + payload.len()]
                                })
                        }
                        _ => buf,
                    };
                    on_frame(frame);
                }
            }
        }
    }

    /// Packs frames `0..count` (from the front) into one transfer; returns (bytes, frames used).
    pub fn pack_with<'a>(
        &self,
        count: usize,
        frame: impl Fn(usize) -> &'a [u8],
        out: &mut [u8],
    ) -> (usize, usize) {
        match self {
            Framing::Rndis(l) => l.pack_with(count, frame, out),
            Framing::Ncm(p) => p.pack_with(count, frame, out),
            Framing::Ecm { mps, mtu } => {
                if count == 0 {
                    return (0, 0);
                }
                let f = frame(0);
                if f.len() > crate::net::ETH_HDR + *mtu || f.len() + 1 > out.len() {
                    return (0, 1);
                }
                out[..f.len()].copy_from_slice(f);
                // A frame ending on a max-packet boundary would need a zero-length packet;
                // append one pad byte instead, as Linux usbnet does.
                let mut n = f.len();
                if n.is_multiple_of(*mps) {
                    out[n] = 0;
                    n += 1;
                }
                (n, 1)
            }
        }
    }

    pub fn describe(&self) -> String {
        match self {
            Framing::Rndis(l) => format!(
                "RNDIS, phone accepts {} frame(s) / {} B per transfer, alignment {}",
                l.max_pkts, l.max_xfer, l.align
            ),
            Framing::Ncm(p) => format!(
                "CDC-NCM, NTB in {} B / out {} B, up to {} datagrams per NTB",
                p.in_max, p.out_max, p.out_max_datagrams
            ),
            Framing::Ecm { .. } => "CDC-ECM, one frame per transfer".into(),
        }
    }
}

/// An opened, initialised tethering function.
pub struct Device {
    h: Arc<rusb::DeviceHandle<GlobalContext>>,
    ctrl_if: u8,
    data_if: u8,
    pub ep_in: u8,
    pub ep_out: u8,
    pub framing: Framing,
    /// Host-side MAC address to use (what the phone sends to).
    pub mac: [u8; 6],
    /// USB serial number (empty if the phone reports none); adb uses the same one.
    pub serial: String,
    /// Buffer for the synchronous send path (setup traffic before the async pool exists).
    tx: Mutex<Vec<u8>>,
}

/// A stable, locally administered MAC derived from the phone's identity, so the phone's DHCP
/// server hands out the same address every time (FNV-1a over vid, pid and serial number).
fn stable_mac(vid: u16, pid: u16, serial: &str) -> [u8; 6] {
    let mut h: u64 = 0xcbf2_9ce4_8422_2325;
    for b in vid
        .to_le_bytes()
        .iter()
        .chain(&pid.to_le_bytes())
        .chain(serial.as_bytes())
    {
        h = (h ^ *b as u64).wrapping_mul(0x0000_0100_0000_01b3);
    }
    let b = h.to_be_bytes();
    [(b[0] & 0xfe) | 0x02, b[1], b[2], b[3], b[4], b[5]]
}

/// Claims the control interface, then the data interface. If the second claim fails, the first
/// is released so the next attempt (or another tool) isn't blocked by a half-open claim.
fn claim_both(
    h: &rusb::DeviceHandle<GlobalContext>,
    ctrl: u8,
    data: u8,
    may_detach: bool,
) -> Result<()> {
    claim(h, ctrl, may_detach)?;
    if let Err(e) = claim(h, data, may_detach) {
        let _ = h.release_interface(ctrl);
        return Err(e);
    }
    Ok(())
}

fn claim(h: &rusb::DeviceHandle<GlobalContext>, iface: u8, may_detach: bool) -> Result<()> {
    match h.claim_interface(iface) {
        Ok(()) => Ok(()),
        Err(first) if may_detach => {
            // Only for RNDIS, which no macOS driver implements: a class driver that matched
            // the interface by accident can be detached safely.
            let _ = h.detach_kernel_driver(iface);
            h.claim_interface(iface)
                .with_context(|| format!("claim USB interface {iface} (first error: {first})"))
        }
        Err(e) => {
            Err(e).with_context(|| format!("claim USB interface {iface} (a macOS driver owns it)"))
        }
    }
}

impl Device {
    pub fn open(f: &Found) -> Result<Self> {
        let h = f.device.open().context("open USB device")?;
        if h.active_configuration().unwrap_or(0) != f.config {
            h.set_active_configuration(f.config)
                .context("select the tethering USB configuration")?;
        }
        let rndis = f.protocol == Protocol::Rndis;
        claim_both(&h, f.ctrl_if, f.data_if, rndis)?;
        let serial = f
            .device
            .device_descriptor()
            .ok()
            .and_then(|d| h.read_serial_number_string_ascii(&d).ok())
            .unwrap_or_default();
        let fallback_mac = stable_mac(f.vid, f.pid, &serial);

        // Past this point the interfaces are claimed: every error path releases them, so a
        // failed attempt doesn't leave the phone half-owned until the USB handle is dropped.
        match Self::configure(&h, f, fallback_mac) {
            Ok((framing, mac)) => Ok(Device {
                h: Arc::new(h),
                ctrl_if: f.ctrl_if,
                data_if: f.data_if,
                ep_in: f.ep_in,
                ep_out: f.ep_out,
                framing,
                mac,
                serial,
                tx: Mutex::new(vec![0; framing.tx_buf_len()]),
            }),
            Err(e) => {
                let _ = h.release_interface(f.data_if);
                let _ = h.release_interface(f.ctrl_if);
                Err(e)
            }
        }
    }

    /// Runs the protocol setup once both interfaces are claimed. No cleanup here: `open`
    /// releases the interfaces if this returns an error.
    fn configure(
        h: &rusb::DeviceHandle<GlobalContext>,
        f: &Found,
        fallback_mac: [u8; 6],
    ) -> Result<(Framing, [u8; 6])> {
        let (framing, mac) = match f.protocol {
            Protocol::Rndis => {
                if f.data_alt != 0 {
                    h.set_alternate_setting(f.data_if, f.data_alt)?;
                }
                let (limits, mac) = rndis::initialize(h, f.ctrl_if, f.int_ep, f.out_mps)?;
                (Framing::Rndis(limits), mac.unwrap_or(fallback_mac))
            }
            Protocol::Ncm | Protocol::Ecm => {
                // CDC reset sequence: data interface to alt 0 (no endpoints), configure, then
                // select the alt setting with the bulk endpoints to start the data path.
                let _ = h.set_alternate_setting(f.data_if, 0);
                let framing = if f.protocol == Protocol::Ncm {
                    Framing::Ncm(ncm::setup(h, f.ctrl_if, f.out_mps)?)
                } else {
                    // SET_ETHERNET_PACKET_FILTER: DIRECTED | BROADCAST | ALL_MULTICAST.
                    let _ = h.write_control(
                        0x21,
                        0x43,
                        0x000E,
                        f.ctrl_if as u16,
                        &[],
                        Duration::from_secs(1),
                    );
                    Framing::Ecm {
                        mps: f.out_mps,
                        mtu: ETHERNET_MTU,
                    }
                };
                h.set_alternate_setting(f.data_if, f.data_alt)
                    .context("activate the data interface")?;
                (framing, fallback_mac)
            }
        };
        Ok((framing, mac))
    }

    /// The open handle, shared with the asynchronous transfer engine.
    pub fn raw_handle(&self) -> Arc<rusb::DeviceHandle<GlobalContext>> {
        self.h.clone()
    }

    /// Sends one frame synchronously (setup traffic; the data path uses `usbio::TxPool`).
    pub fn send_frame(&self, frame: &[u8]) -> Result<()> {
        let mut buf = self.tx.lock().unwrap_or_else(|e| e.into_inner());
        let (n, _) = self.framing.pack_with(1, |_| frame, &mut buf);
        if n > 0 {
            self.h
                .write_bulk(self.ep_out, &buf[..n], Duration::from_secs(2))?;
        }
        Ok(())
    }
}

impl Drop for Device {
    fn drop(&mut self) {
        let _ = self.h.release_interface(self.data_if);
        let _ = self.h.release_interface(self.ctrl_if);
    }
}

// Phones we can't (or needn't) drive, with advice

/// How far macOS's own driver got with an NCM/ECM phone.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum NativeStatus {
    /// Still inside the grace period, or it cannot be determined.
    Pending,
    /// macOS created a network interface for the phone.
    Working,
    /// macOS holds the phone but never created a network interface: no connectivity.
    Stalled,
}

/// A phone that is attached but not tethering through this tool right now.
pub enum Hint {
    /// Android phone in MTP/charging/ADB mode: USB tethering is switched off.
    /// `adb_serial` is set when USB debugging is on, so tethering can be switched on remotely.
    TetheringOff {
        vid: u16,
        pid: u16,
        brand: &'static str,
        adb_serial: Option<String>,
    },
    /// Phone tethering over CDC-NCM/ECM that this tool leaves to macOS's native driver.
    Native {
        vid: u16,
        pid: u16,
        protocol: Protocol,
        status: NativeStatus,
        /// Set when USB debugging is on, so the phone can be switched to RNDIS if needed.
        adb_serial: Option<String>,
    },
    /// iPhone/iPad: Personal Hotspot over USB is built into macOS.
    Apple { pid: u16 },
}

impl Hint {
    /// One-line explanation with what the user should do.
    pub fn describe(&self) -> String {
        match self {
            Hint::TetheringOff {
                vid,
                pid,
                brand,
                adb_serial,
            } => format!(
                "{brand} phone {vid:04x}:{pid:04x} is connected but USB tethering is off — on the phone, \
                 search Settings for \"USB tethering\" and turn it on{}",
                if adb_serial.is_some() {
                    " (USB debugging is on: it is switched on automatically when adb is installed)"
                } else {
                    ""
                }
            ),
            Hint::Native {
                vid,
                pid,
                protocol,
                status,
                adb_serial,
            } => {
                let phone = format!("phone {vid:04x}:{pid:04x} tethers over {}", protocol.name());
                let debugging = if adb_serial.is_some() {
                    "USB debugging is on: it is switched to RNDIS automatically when adb is installed; otherwise"
                } else {
                    "turn on USB debugging so it is switched to RNDIS automatically (needs adb), or"
                };
                match status {
                    NativeStatus::Working => {
                        format!("{phone}, which macOS is handling natively — nothing to do")
                    }
                    NativeStatus::Pending => format!(
                        "{phone}; no macOS network interface is confirmed for it yet — if there is still \
                         no connection in a few seconds, {debugging} choose RNDIS on the phone or replug it"
                    ),
                    NativeStatus::Stalled => format!(
                        "{phone}, but macOS never created a network interface for it, so there is no \
                         connection — {debugging} choose RNDIS on the phone or replug it"
                    ),
                }
            }
            Hint::Apple { pid } => {
                format!(
                    "iPhone/iPad 05ac:{pid:04x} — use Personal Hotspot, which macOS supports over USB natively"
                )
            }
        }
    }

    pub fn to_json(&self) -> serde_json::Value {
        let (vid, pid, state) = match self {
            Hint::TetheringOff { vid, pid, .. } => (*vid, *pid, "tethering_off"),
            Hint::Native { vid, pid, .. } => (*vid, *pid, "native"),
            Hint::Apple { pid } => (0x05ac, *pid, "apple_native"),
        };
        let mut json = serde_json::json!({
            "vid": format!("{vid:04x}"),
            "pid": format!("{pid:04x}"),
            "state": state,
            "usb_debugging": matches!(
                self,
                Hint::TetheringOff { adb_serial: Some(_), .. }
                    | Hint::Native { adb_serial: Some(_), .. }
            ),
            "advice": self.describe(),
        });
        if let Hint::Native { status, .. } = self {
            json["native_status"] = match status {
                NativeStatus::Pending => "pending",
                NativeStatus::Working => "working",
                NativeStatus::Stalled => "stalled",
            }
            .into();
        }
        json
    }
}

/// USB vendor IDs of Android phone makers (for friendlier messages only; detection itself
/// works by interface class, so unknown brands are still recognised as "Android").
fn android_brand(vid: u16) -> Option<&'static str> {
    Some(match vid {
        0x18d1 => "Google",
        0x04e8 => "Samsung",
        0x2717 => "Xiaomi",
        0x2a70 => "OnePlus",
        0x22d9 => "OPPO/realme",
        0x2d95 => "vivo",
        0x12d1 => "Huawei",
        0x339b => "Honor",
        0x22b8 => "Motorola",
        0x0fce => "Sony",
        0x1004 => "LG",
        0x0bb4 => "HTC",
        0x2b0e => "Nothing",
        0x05c6 => "Qualcomm-based",
        0x0e8d => "MediaTek-based",
        0x1782 => "Unisoc-based",
        0x17ef => "Lenovo",
        0x2916 => "Yota",
        0x1bbb => "TCL/Alcatel",
        0x19d2 => "ZTE",
        0x2a45 => "Meizu",
        0x0489 => "Nokia/FIH",
        0x2e04 => "HMD",
        0x2ae5 => "Fairphone",
        0x1949 => "Amazon",
        0x0b05 => "ASUS",
        0x109b => "Hisense",
        0x1ebf => "Coolpad",
        0x29a9 => "Smartisan",
        0x0421 => "Nokia",
        0x091e => "Garmin",
        _ => return None,
    })
}

fn read_serial(
    device: &rusb::Device<GlobalContext>,
    desc: &rusb::DeviceDescriptor,
) -> Option<String> {
    let h = device.open().ok()?;
    let serial = h.read_serial_number_string_ascii(desc).ok()?;
    Some(serial).filter(|s| !s.is_empty())
}

/// Phones that are plugged in but not tethering through this tool, with the reason.
/// Call [`find_all`] first: it decides which NCM/ECM phones this tool takes.
pub fn hints() -> Vec<Hint> {
    let mut out = Vec::new();
    let mut native = Vec::new(); // (index in `out`, key)
    let Ok(list) = GlobalContext::default().devices() else {
        return out;
    };
    for device in list.iter() {
        let Ok(desc) = device.device_descriptor() else {
            continue;
        };
        let (vid, pid) = (desc.vendor_id(), desc.product_id());
        let key = key_of(&device, vid, pid);
        if tether_function(&device, &desc)
            .is_some_and(|f| f.protocol == Protocol::Rndis || with_tracker(|t| t.is_ours(key)))
        {
            continue;
        }
        let Ok(cfg) = device.active_config_descriptor() else {
            continue;
        };
        let alts: Vec<_> = cfg
            .interfaces()
            .flat_map(|i| {
                i.descriptors()
                    .map(|a| (a.class_code(), a.sub_class_code(), a.protocol_code()))
                    .collect::<Vec<_>>()
            })
            .collect();
        if vid == APPLE_VID {
            // iPhone/iPad expose PTP (06/01) and/or the Apple tethering interface (ff/fd).
            if alts
                .iter()
                .any(|&(c, s, _)| (c, s) == (0x06, 0x01) || (c, s) == (0xff, 0xfd))
            {
                out.push(Hint::Apple { pid });
            }
            continue;
        }
        // ADB (ff/42/01) or MTP/PTP (06/01/01) interfaces identify an Android phone.
        let has_adb = alts.contains(&(0xff, 0x42, 0x01));
        if let Some(protocol) = alts
            .iter()
            .find_map(|&(c, s, p)| Protocol::of_control(c, s, p))
        {
            if protocol != Protocol::Rndis {
                let cached = with_tracker(|t| t.entry(key, Instant::now()).serial.clone());
                let adb_serial = has_adb
                    .then(|| cached.or_else(|| read_serial(&device, &desc)))
                    .flatten();
                with_tracker(|t| t.entry(key, Instant::now()).serial = adb_serial.clone());
                native.push((out.len(), key));
                out.push(Hint::Native {
                    vid,
                    pid,
                    protocol,
                    status: NativeStatus::Pending,
                    adb_serial,
                });
            }
            continue;
        }
        let is_phone_iface = has_adb || alts.iter().any(|&(c, s, _)| (c, s) == (0x06, 0x01));
        if let Some(brand) = android_brand(vid).or(is_phone_iface.then_some("Android")) {
            let adb_serial = has_adb.then(|| read_serial(&device, &desc)).flatten();
            out.push(Hint::TetheringOff {
                vid,
                pid,
                brand,
                adb_serial,
            });
        }
    }
    // One `ioreg` run answers for every phone, and only when an answer could have changed.
    let now = Instant::now();
    let stale = with_tracker(|t| {
        native
            .iter()
            .filter(|&&(_, key)| t.needs_probe(key, now))
            .map(|&(_, key)| key)
            .collect::<Vec<_>>()
    });
    if !stale.is_empty() {
        let seen = read_ioreg();
        let now = Instant::now();
        with_tracker(|t| {
            for &key in &stale {
                t.record(key, has_interface(&seen, key), now);
            }
        });
    }
    for (i, key) in native {
        if let Hint::Native { status, .. } = &mut out[i] {
            *status = with_tracker(|t| t.status(key));
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn finds_union_data_interface() {
        // Header (0x00), Union (0x06: control 0, data 1), Ethernet networking (0x0F).
        let extra = [
            5, 0x24, 0x00, 0x10, 0x01, 5, 0x24, 0x06, 0, 1, 13, 0x24, 0x0F, 4, 0, 0, 0, 0, 0xEA, 5,
            0, 0, 0,
        ];
        assert_eq!(union_data_interface(&extra), Some(1));
        assert_eq!(union_data_interface(&[]), None);
        assert_eq!(
            union_data_interface(&[2, 0x24]),
            None,
            "truncated descriptors are ignored"
        );
    }

    #[test]
    fn classifies_control_interfaces() {
        assert_eq!(Protocol::of_control(0xE0, 1, 3), Some(Protocol::Rndis));
        assert_eq!(Protocol::of_control(0xEF, 1, 1), Some(Protocol::Rndis));
        assert_eq!(Protocol::of_control(0x02, 0x0D, 0), Some(Protocol::Ncm));
        assert_eq!(Protocol::of_control(0x02, 0x06, 0), Some(Protocol::Ecm));
        assert_eq!(
            Protocol::of_control(0x02, 0x02, 0x01),
            None,
            "a plain modem (ACM) is not tethering"
        );
    }

    #[test]
    fn stable_mac_is_local_unicast_and_deterministic() {
        let a = stable_mac(0x18d1, 0x4eeb, "ABC123");
        assert_eq!(a, stable_mac(0x18d1, 0x4eeb, "ABC123"));
        assert_ne!(a, stable_mac(0x18d1, 0x4eeb, "ABC124"));
        assert_eq!(a[0] & 0x03, 0x02, "locally administered, unicast");
    }

    /// One `ioreg -l` node at `depth`, with its property block.
    fn node(depth: usize, name: &str, class: &str, props: &[&str]) -> String {
        let pad = "  ".repeat(depth);
        let mut s = format!("{pad}+-o {name}  <class {class}, id 0x1, registered, active>\n");
        s += &format!("{pad}  | {{\n");
        for p in props {
            s += &format!("{pad}  |   {p}\n");
        }
        s + &format!("{pad}  | }}\n{pad}  | \n")
    }

    fn usb(depth: usize, location: u32, address: u8, vid: u16, pid: u16) -> String {
        node(
            depth,
            "Phone@01100000",
            "IOUSBHostDevice",
            &[
                &format!("\"idProduct\" = {pid}"),
                &format!("\"USB Address\" = {address}"),
                &format!("\"locationID\" = {location}"),
                &format!("\"idVendor\" = {vid}"),
            ],
        )
    }

    /// Interface, driver and BSD client below a device at `depth`.
    fn stack(depth: usize, bsd: &str) -> String {
        node(
            depth + 1,
            "IOUSBHostInterface@0",
            "IOUSBHostInterface",
            &["\"idVendor\" = 1", "\"locationID\" = 9"],
        ) + &node(depth + 2, "AppleUSBNCMData", "AppleUSBNCMData", &[])
            + &node(
                depth + 3,
                bsd,
                "IOEthernetInterface",
                &[&format!("\"BSD Name\" = \"{bsd}\"")],
            )
    }

    #[test]
    fn ioreg_gives_the_interface_to_the_device_not_its_hub() {
        let (hub, phone) = ((1, 2, 0x05e3, 0x0610), (1, 3, 0x12d1, 0x108a));
        let twin = (1, 4, 0x12d1, 0x108a);
        let text = usb(0, 0x0110_0000, 2, 0x05e3, 0x0610)
            + &usb(2, 0x0111_0000, 3, 0x12d1, 0x108a)
            + &stack(2, "en5")
            + &usb(2, 0x0112_0000, 4, 0x12d1, 0x108a)
            + &stack(2, "disk4");
        let seen = parse_ioreg(&text);
        assert_eq!(has_interface(&seen, hub), Some(false));
        assert_eq!(has_interface(&seen, phone), Some(true));
        assert_eq!(
            has_interface(&seen, twin),
            Some(false),
            "a disk is not a NIC"
        );
        assert_eq!(has_interface(&seen, (2, 3, 0x12d1, 0x108a)), None);
        assert!(parse_ioreg("").is_empty());
    }

    #[test]
    fn truncated_ioreg_output_never_says_there_is_no_interface() {
        let key = (1, 3, 0x12d1, 0x108a);
        let full = usb(0, 0x0100_0000, 3, 0x12d1, 0x108a) + &stack(0, "en7");
        for cut in (0..full.len()).filter(|&n| n < full.find("\"BSD").unwrap()) {
            let seen = parse_ioreg(&full[..cut]);
            // A cut between two property blocks looks complete; the exit status covers that.
            if full[..cut].matches('{').count() != full[..cut].matches('}').count() {
                assert_eq!(has_interface(&seen, key), None, "cut at {cut}");
            }
        }
    }

    #[test]
    fn a_phone_stalls_only_after_the_window_and_only_on_evidence() {
        assert_eq!(
            native_status(Duration::ZERO, Some(true)),
            NativeStatus::Working
        );
        assert_eq!(
            native_status(STALL_AFTER - Duration::from_millis(1), Some(false)),
            NativeStatus::Pending
        );
        assert_eq!(
            native_status(STALL_AFTER, Some(false)),
            NativeStatus::Stalled
        );
        assert_eq!(
            native_status(STALL_AFTER * 100, None),
            NativeStatus::Pending
        );
    }

    #[test]
    fn polling_ends_once_every_phone_is_decided() {
        let (key, start) = ((1, 3, 0x12d1, 0x108a), Instant::now());
        let mut t = Tracker::default();
        t.record(key, Some(false), start);
        assert!(
            t.pending(start + STALL_AFTER),
            "the deciding poll still runs"
        );
        assert!(!t.pending(start + STALL_AFTER + SETTLE_SLACK), "unasked");
        t.record(key, Some(false), start + STALL_AFTER);
        assert_eq!(t.status(key), NativeStatus::Stalled);
        assert!(!t.pending(start + STALL_AFTER));
        assert!(!t.needs_probe(key, start + STALL_AFTER + Duration::from_secs(1)));
        assert!(t.needs_probe(key, start + STALL_AFTER + STALLED_RECHECK));

        let mut t = Tracker::default();
        t.record(key, Some(true), start);
        assert!(!t.pending(start));
        assert!(!t.needs_probe(key, start + Duration::from_secs(9999)));

        let mut t = Tracker::default();
        t.record(key, None, start + Duration::ZERO);
        assert!(t.pending(start));
        t.record(key, None, start + STALL_AFTER);
        assert!(
            !t.pending(start + STALL_AFTER),
            "unknown must not poll forever"
        );
    }

    #[test]
    fn only_unplugging_restarts_the_grace_period() {
        let (key, start) = ((1, 3, 0x12d1, 0x108a), Instant::now());
        let later = start + Duration::from_secs(7200);
        let mut t = Tracker::default();
        t.entry(key, start);
        t.retain_attached(&[key]);
        assert_eq!(t.entry(key, later).first, start);
        t.retain_attached(&[]);
        assert_eq!(t.entry(key, later).first, later);
    }

    #[test]
    fn a_switch_of_configuration_needs_every_interface_free() {
        assert_eq!(must_be_free(Some((1, vec![0, 1])), 1, 2), [2]);
        assert_eq!(must_be_free(Some((1, vec![0, 1])), 2, 0), [0, 1]);
        assert_eq!(must_be_free(None, 2, 0), [0]);
    }

    #[cfg(unix)]
    #[test]
    fn subprocess_is_bounded_and_drained() {
        let sh = |script: &str, timeout| {
            run_bounded(Command::new("/bin/sh").args(["-c", script]), timeout)
        };
        let long = Duration::from_secs(10);
        let big = sh("head -c 300000 /dev/zero", long).unwrap();
        assert_eq!(big.len(), 300_000);
        assert_eq!(sh("echo partial; exit 1", long), None);
        let start = Instant::now();
        assert_eq!(sh("exec sleep 30", Duration::from_millis(100)), None);
        assert!(start.elapsed() < long);
    }

    #[test]
    fn native_advice_matches_the_status() {
        let hint = |status, adb_serial: Option<&str>| Hint::Native {
            vid: 0x12d1,
            pid: 0x108a,
            protocol: Protocol::Ncm,
            status,
            adb_serial: adb_serial.map(Into::into),
        };
        for (status, name) in [
            (NativeStatus::Pending, "pending"),
            (NativeStatus::Working, "working"),
            (NativeStatus::Stalled, "stalled"),
        ] {
            let json = hint(status, None).to_json();
            assert_eq!(json["native_status"], name);
            assert_eq!(json["state"], "native");
            let text = hint(status, None).describe();
            assert_eq!(
                text.contains("nothing to do"),
                status == NativeStatus::Working
            );
        }
        let stalled = hint(NativeStatus::Stalled, None).describe();
        assert!(stalled.contains("turn on USB debugging") && stalled.contains("replug"));
        let debugging = hint(NativeStatus::Stalled, Some("X"));
        assert!(debugging.describe().contains("USB debugging is on"));
        assert_eq!(debugging.to_json()["usb_debugging"], true);
    }

    #[test]
    fn receive_buffers_are_whole_packets() {
        let ecm = |mps| Framing::Ecm {
            mps,
            mtu: ETHERNET_MTU,
        };
        assert_eq!(ecm(512).rx_buf_len(), 1536);
        assert_eq!(ecm(1024).rx_buf_len(), 2048);
        assert_eq!(ecm(8).rx_buf_len(), 1536);
        let ncm = |in_max| {
            Framing::Ncm(ncm::Params {
                in_max,
                out_max: 16384,
                out_divisor: 4,
                out_remainder: 0,
                out_ndp_align: 4,
                out_max_datagrams: 32,
                mps: 512,
            })
        };
        assert_eq!(ncm(16384).rx_buf_len(), 16384);
        assert_eq!(ncm(2049).rx_buf_len(), 2560);

        let mut got = Vec::new();
        ecm(512).parse(&[0u8; 1536], |f| got.push(f.len()));
        assert_eq!(got, [1518], "the slack is never passed on");
    }

    #[test]
    fn ecm_pads_to_avoid_zero_length_packets() {
        let f = Framing::Ecm {
            mps: 512,
            mtu: ETHERNET_MTU,
        };
        let frame = vec![1u8; 512];
        let mut out = vec![0u8; f.tx_buf_len()];
        assert_eq!(f.pack_with(1, |_| &frame, &mut out), (513, 1));
        let mut got = 0;
        f.parse(&out[..60], |_| got += 1);
        assert_eq!(got, 1);
    }

    #[test]
    fn ecm_drops_an_oversize_frame_without_panicking() {
        let f = Framing::Ecm {
            mps: 512,
            mtu: ETHERNET_MTU,
        };
        let big = vec![0u8; 200];
        let mut small = vec![0u8; 100];
        assert_eq!(f.pack_with(1, |_| &big, &mut small), (0, 1));
        let mut short = vec![0u8; 13];
        assert_eq!(f.pack_with(1, |_| &big, &mut short), (0, 1));
    }

    #[test]
    fn device_names_cannot_drive_the_terminal() {
        assert_eq!(printable("Pixel 9"), "Pixel 9");
        assert_eq!(printable("a\x1b]0;x\x07\r\nb"), "a?]0;x???b");
        assert_eq!(
            printable("a\u{202e}b\tc"),
            "a?b?c",
            "no reordering, one field"
        );
    }
}
