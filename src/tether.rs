//! The tethering engine: finds the phone, brings the link up, and keeps it up.
//!
//! ```text
//! phone ⇄ USB (RNDIS, async bulk) ⇄ this process ⇄ BPF ⇄ feth peer ⇄ feth host (Ethernet) ⇄ macOS
//! ```
//!
//! * Phone → Mac: an [`usbio::RxRing`] keeps several bulk-IN transfers queued; completions are
//!   unpacked on the USB event thread and written straight into the virtual NIC.
//! * Mac → phone: the NIC thread reads frames from BPF in batches, packs as many as the phone
//!   accepts into each transfer (RNDIS multi-packet), and queues them on a [`usbio::TxPool`].
//! * Everything else is event-driven: no polling while idle.
//!
//! The host side is registered as the network service "USB Android Tethering", so macOS runs
//! DHCP, routing and DNS for it natively.

use crate::net::{self, ETHERTYPE_ARP, ETHERTYPE_IPV4};
use crate::{adb, dhcp, feth, launchd, netservice, state, usbio, usbnet};
use anyhow::Result;
use log::{debug, error, info, trace, warn};
use std::collections::HashMap;
use std::ops::Range;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::mpsc::{self, SyncSender};
use std::sync::{Arc, OnceLock};
use std::thread;
use std::time::{Duration, Instant};

pub static STOP: AtomicBool = AtomicBool::new(false);

/// Bulk-IN transfers kept queued (the phone never waits for a free buffer).
const RX_QUEUE: usize = 8;
/// Bulk-OUT transfers that may be in flight at once.
const TX_QUEUE: usize = 8;
/// Stack space for re-addressing one frame; comfortably above a 1500-byte MTU frame.
const FIXUP_BUF: usize = 2048;
/// DHCP replies waiting for the readiness check.
const DHCP_QUEUE: usize = 32;
/// `probe` gives up waiting for macOS's verdict on an NCM/ECM phone after this long.
const PROBE_WAIT: Duration = Duration::from_secs(30);
/// Sent commands after which a remembered USB function is no longer trusted.
const REMEMBERED_TRIES: u32 = 3;

/// Asks the engine to stop and wakes every wait (safe to call from a signal-handler thread).
pub fn request_stop() {
    STOP.store(true, Ordering::Relaxed);
    usbio::wake();
}

#[derive(Clone, Default)]
pub struct Options {
    pub once: bool,
    pub probe: bool,
    pub no_primary: bool,
    pub no_adb: bool,
}

#[derive(Default)]
pub struct Counters {
    pub rx_packets: AtomicU64,
    pub rx_bytes: AtomicU64,
    pub tx_packets: AtomicU64,
    pub tx_bytes: AtomicU64,
}

/// State shared by the USB event thread, the NIC thread and the control loop.
pub struct Link {
    pub dev: usbnet::Device,
    pub mac: [u8; 6],
    nic: OnceLock<Arc<feth::Feth>>,
    dhcp_tx: SyncSender<Vec<u8>>,
    alive: AtomicBool,
    pub counters: Counters,
}

impl Link {
    pub fn is_alive(&self) -> bool {
        self.alive.load(Ordering::Relaxed) && !STOP.load(Ordering::Relaxed)
    }

    fn kill(&self) {
        self.alive.store(false, Ordering::Relaxed);
        if let Some(nic) = self.nic.get() {
            nic.interrupt();
        }
        usbio::wake();
    }

    /// One bulk-IN transfer from the phone (runs on the USB event thread: keep it short).
    fn on_phone_transfer(&self, buf: &[u8]) {
        let (mut packets, mut bytes) = (0u64, 0u64);
        self.dev.framing.parse(buf, |f| {
            if self.on_phone_frame(f) {
                packets += 1;
                bytes += f.len() as u64;
            }
        });
        if packets > 0 {
            self.counters
                .rx_packets
                .fetch_add(packets, Ordering::Relaxed);
            self.counters.rx_bytes.fetch_add(bytes, Ordering::Relaxed);
        }
    }

    /// One frame from the phone; returns true if it was delivered to macOS.
    fn on_phone_frame(&self, f: &[u8]) -> bool {
        let Some(eth) = net::parse_eth(f) else {
            return false;
        };
        // Point-to-point link, so every unicast frame is ours. Some phones (e.g. ZTE) put a wrong
        // destination MAC on them; rewrite it like Linux's DST_MAC_FIXUP quirk instead of dropping.
        if net::is_unicast(&eth.dst) && eth.dst != self.mac {
            return self.on_misaddressed_frame(f);
        }
        self.deliver(f, &eth)
    }

    /// Kept out of line so correctly addressed frames don't pay for the stack buffer.
    #[inline(never)]
    fn on_misaddressed_frame(&self, f: &[u8]) -> bool {
        let mut buf = [0u8; FIXUP_BUF];
        let Some(fixed) = readdress(f, self.mac, &mut buf) else {
            return false;
        };
        net::parse_eth(fixed).is_some_and(|eth| self.deliver(fixed, &eth))
    }

    fn deliver(&self, f: &[u8], eth: &net::Eth<'_>) -> bool {
        if !matches!(eth.ethertype, ETHERTYPE_IPV4 | ETHERTYPE_ARP) {
            // IPv6 and others are dropped: IPv4-only keeps v6 from leaking around a VPN.
            trace!("dropping ethertype {:#06x} from phone", eth.ethertype);
            return false;
        }
        let Some(nic) = self.nic.get() else {
            // Before the NIC exists, only the readiness-check DHCP client listens.
            if let Some(d) = net::trim_ipv4(eth.payload).and_then(|p| net::udp_payload_to(p, 68)) {
                // Bounded, and dropped when full: a flooding phone must not grow our memory.
                let _ = self.dhcp_tx.try_send(d.to_vec());
            }
            return false;
        };
        match nic.inject(f) {
            Ok(()) => true,
            Err(e) => {
                trace!("inject into {}: {e}", nic.host);
                false
            }
        }
    }
}

/// Copies `f` into `buf` with `mac` as destination; `None` if it cannot fit.
fn readdress<'a>(f: &[u8], mac: [u8; 6], buf: &'a mut [u8]) -> Option<&'a [u8]> {
    let out = buf.get_mut(..f.len())?;
    out.copy_from_slice(f);
    out.get_mut(..6)?.copy_from_slice(&mac);
    Some(out)
}

/// Ends the session if the owning thread exits for any reason, including a panic.
struct KillOnDrop(Arc<Link>);

impl Drop for KillOnDrop {
    fn drop(&mut self) {
        self.0.kill();
    }
}

/// Mac → phone: batch frames from BPF, pack them per the phone's limits, queue asynchronously.
fn nic_loop(link: &Arc<Link>, nic: &feth::Feth) -> Result<()> {
    let framing = link.dev.framing;
    let mut pool = usbio::TxPool::new(
        link.dev.raw_handle(),
        link.dev.ep_out,
        TX_QUEUE,
        framing.tx_buf_len(),
        {
            let link = link.clone();
            move |why| {
                warn!("sending to the phone failed ({why})");
                link.kill();
            }
        },
    )?;
    // The kernel BPF filter already restricts this to IPv4/ARP; no per-batch allocation.
    let mut buf = vec![0u8; nic.read_buf_len()];
    let mut ranges = Vec::with_capacity(256);
    while link.is_alive() {
        if !nic.read_batch(&mut buf, &mut ranges)? {
            continue; // interrupted: re-check liveness
        }
        ranges.retain(|r| r.len() >= net::ETH_HDR);
        if ranges.is_empty() {
            continue;
        }
        let (packets, bytes) = send_batch(&framing, &buf, &ranges, |fill| {
            pool.send(|| link.is_alive(), fill)
        })?;
        link.counters
            .tx_packets
            .fetch_add(packets, Ordering::Relaxed);
        link.counters.tx_bytes.fetch_add(bytes, Ordering::Relaxed);
    }
    Ok(())
}

pub(crate) type Fill<'a> = dyn FnMut(&mut [u8]) -> usize + 'a;

/// Packs the frames into as many transfers as needed. Returns the (packets, bytes) handed to
/// `send`, leaving out frames the packer had to drop.
pub(crate) fn send_batch(
    framing: &usbnet::Framing,
    buf: &[u8],
    ranges: &[Range<usize>],
    mut send: impl FnMut(&mut Fill<'_>) -> Result<()>,
) -> Result<(u64, u64)> {
    let (mut packets, mut bytes) = (0, 0);
    let mut i = 0;
    while i < ranges.len() {
        let rest = &ranges[i..];
        let (mut len, mut used) = (0, 0);
        send(&mut |out: &mut [u8]| {
            (len, used) = framing.pack_with(rest.len(), |k| &buf[rest[k].clone()], out);
            len
        })?;
        if len > 0 {
            packets += used as u64;
            bytes += rest[..used].iter().map(|r| r.len() as u64).sum::<u64>();
        }
        i += used.max(1);
    }
    Ok((packets, bytes))
}

/// `base` seconds doubled `n` times, capped at `cap` seconds.
fn doubling(base: u64, n: u32, cap: u64) -> Duration {
    Duration::from_secs((base << n.min(5)).min(cap))
}

/// How soon to ask macOS for the address again: quickly while DHCP is likely to finish.
fn address_poll(waited: Duration) -> Duration {
    Duration::from_millis(match waited.as_secs() {
        0..2 => 100,
        2..4 => 250,
        _ => 500,
    })
}

/// Spaces out DHCP restarts while there is no address: each one disturbs every network client.
#[derive(Default)]
struct Kicks {
    count: u32,
    next: Option<Instant>,
}

impl Kicks {
    fn due(&mut self, now: Instant) -> bool {
        if self.next.is_some_and(|t| now < t) {
            return false;
        }
        self.next = Some(now + doubling(30, self.count, 300));
        self.count = self.count.saturating_add(1);
        true
    }
}

fn human_bytes(b: u64) -> String {
    match b {
        0..1_000_000 => format!("{:.1} KB", b as f64 / 1e3),
        1_000_000..1_000_000_000 => format!("{:.1} MB", b as f64 / 1e6),
        _ => format!("{:.2} GB", b as f64 / 1e9),
    }
}

fn join_addrs(v: &[std::net::Ipv4Addr]) -> String {
    v.iter()
        .map(|d| d.to_string())
        .collect::<Vec<_>>()
        .join(", ")
}

/// Once both data paths are down, sets `mark` so that later USB changes cut the retry pause short.
fn session(
    found: &usbnet::Found,
    opts: &Options,
    policy: &mut AdbPolicy,
    mark: &mut Option<u64>,
) -> Result<()> {
    let dev = usbnet::Device::open(found)?;
    let mac = dev.mac;
    info!(
        "link up: {} (host MAC {})",
        dev.framing.describe(),
        net::fmt_mac(&mac)
    );
    let (dhcp_tx, dhcp_rx) = mpsc::sync_channel(DHCP_QUEUE);
    let link = Arc::new(Link {
        dev,
        mac,
        nic: OnceLock::new(),
        dhcp_tx,
        alive: AtomicBool::new(true),
        counters: Counters::default(),
    });

    // Phone → Mac: queued receive transfers, unpacked on the USB event thread.
    let rx = usbio::RxRing::start(
        link.dev.raw_handle(),
        link.dev.ep_in,
        RX_QUEUE,
        link.dev.framing.rx_buf_len(),
        {
            let link = link.clone();
            move |buf| link.on_phone_transfer(buf)
        },
        {
            let link = link.clone();
            move |why| {
                warn!("phone disconnected ({why})");
                link.kill();
            }
        },
    )?;

    let mut nic_thread = None;
    let mut service_created = false;
    let result = (|| -> Result<()> {
        // `probe` must never write the status file: the background service may be online, and
        // probe would otherwise replace its status with its own.
        if !opts.probe {
            state::write(state::Phase::Connecting, Some(found), None, None, None);
        }
        // Readiness check: the phone's DHCP server answers, so its tethering stack is up.
        let lease = dhcp::acquire(&link, &dhcp_rx)?;
        let summary = format!(
            "{}/{} via {}, DNS {}",
            lease.ip,
            net::mask_prefix(lease.mask),
            lease.router,
            join_addrs(&lease.dns)
        );
        if opts.probe {
            info!("phone network OK: {summary}");
            return Ok(());
        }
        debug!("phone offers {summary}");

        let mtu = lease.mtu.unwrap_or(1500).clamp(576, 1500);
        let nic = Arc::new(feth::Feth::create(mac, mtu)?);
        debug!("created Ethernet interface {} (MTU {mtu})", nic.host);
        let _ = link.nic.set(nic.clone());
        nic_thread = Some(thread::Builder::new().name("nic-tx".into()).spawn({
            let (link, nic) = (link.clone(), nic.clone());
            move || {
                let _end_session = KillOnDrop(link.clone()); // also on panic
                usbio::prefer_low_latency();
                if let Err(e) = nic_loop(&link, &nic)
                    && link.is_alive()
                {
                    error!("transmit path failed: {e:#}");
                }
            }
        })?);

        if launchd::is_installed() {
            // Background mode keeps the service permanently, like a USB Ethernet adapter's,
            // so VPN clients already know it before the phone connects.
            netservice::ensure(&nic.host, !opts.no_primary)?;
        } else {
            netservice::install(&nic.host, !opts.no_primary)?;
            service_created = true;
        }

        // Both directions are wired and the service exists: only now bring the link up, so
        // macOS's very first DHCP exchange can't race the data path.
        nic.bring_up()?;

        // macOS runs DHCP now. Without a real address after 10 s, bounce the link to restart it
        // rather than wait out macOS's long retry backoff.
        let started = Instant::now();
        let mut last_kick = started;
        let mut seen = usbio::change_count();
        let info = loop {
            if let Ok(Some(i)) = netservice::info() {
                break i;
            }
            anyhow::ensure!(link.is_alive(), "phone disconnected during setup");
            anyhow::ensure!(
                started.elapsed() < Duration::from_secs(40),
                "macOS did not get an address from the phone — turn USB tethering off and on, or replug the phone"
            );
            if last_kick.elapsed() >= Duration::from_secs(10) {
                warn!("no address from the phone yet; restarting DHCP");
                nic.bounce()?;
                last_kick = Instant::now();
            }
            // Unplug and stop wake this early.
            usbio::wait_for_change(&mut seen, address_poll(started.elapsed()));
        };
        if let Some(function) = usb_function(found.protocol) {
            policy.worked(&link.dev.serial, function);
        }
        let mut primary = netservice::primary_interface();
        state::write(
            state::Phase::Online,
            Some(found),
            Some(&nic.host),
            Some(&info),
            Some(&link.counters),
        );
        info!(
            "✔ online: \"{}\" ({}) {} via {}, DNS {}{}",
            netservice::SERVICE_NAME,
            nic.host,
            info.ip,
            info.router.map_or_else(|| "?".into(), |r| r.to_string()),
            join_addrs(&info.dns),
            if primary.as_deref() == Some(&nic.host) {
                " — primary network"
            } else {
                ""
            }
        );

        // Event-driven supervision: wakes on unplug, stop, or every few seconds for stats.
        let mut info = Some(info);
        let mut seen = usbio::change_count();
        let (mut last_net, mut last_log) = (Instant::now(), Instant::now());
        let mut kicks = Kicks::default();
        while link.is_alive() {
            usbio::wait_for_change(&mut seen, Duration::from_secs(5));
            if !link.is_alive() {
                break;
            }
            let full = last_net.elapsed() >= Duration::from_secs(30);
            let mut recreated = false;
            if full {
                last_net = Instant::now();
                // Self-heal: the service was deleted, or the network location changed.
                if matches!(netservice::configured(), Ok(false)) {
                    warn!(
                        "network service \"{}\" disappeared; adding it again",
                        netservice::SERVICE_NAME
                    );
                    recreated = true;
                    if let Err(e) = netservice::ensure(&nic.host, !opts.no_primary) {
                        warn!("could not restore the network service: {e:#}");
                    } else if !launchd::is_installed() {
                        service_created = true;
                    }
                }
                let now_primary = netservice::primary_interface();
                if now_primary != primary {
                    info!(
                        "primary network is now {}",
                        now_primary.as_deref().unwrap_or("none")
                    );
                    primary = now_primary;
                }
            }
            // While the address is missing, look every tick so recovery shows promptly.
            if full || info.is_none() {
                match netservice::info() {
                    Ok(now) => info = now,
                    Err(e) => {
                        debug!("could not read the address: {e:#}");
                        continue;
                    }
                }
                if info.is_some() {
                    kicks = Kicks::default();
                } else if !recreated && kicks.due(Instant::now()) {
                    // Self-heal: the address was lost or degraded to link-local (e.g. a lease
                    // renewal failed while the phone was busy).
                    // Without its interface no restart can help: start over.
                    anyhow::ensure!(feth::exists(&nic.host), "{} was removed", nic.host);
                    warn!("lost the address from the phone; restarting DHCP");
                    if let Err(e) = nic.bounce() {
                        warn!("could not restart DHCP: {e:#}");
                    }
                }
            }
            // No address means the link is not usable: report connecting, not online, so
            // `status` never shows an online tether with a blank address.
            state::write(
                if info.is_some() {
                    state::Phase::Online
                } else {
                    state::Phase::Connecting
                },
                Some(found),
                Some(&nic.host),
                info.as_ref(),
                Some(&link.counters),
            );
            if last_log.elapsed() >= Duration::from_secs(60) {
                last_log = Instant::now();
                let c = &link.counters;
                debug!(
                    "traffic: ↓ {} ({} pkts)  ↑ {} ({} pkts)",
                    human_bytes(c.rx_bytes.load(Ordering::Relaxed)),
                    c.rx_packets.load(Ordering::Relaxed),
                    human_bytes(c.tx_bytes.load(Ordering::Relaxed)),
                    c.tx_packets.load(Ordering::Relaxed)
                );
            }
        }
        Ok(())
    })();

    // Teardown order matters: stop both data paths (their transfers must finish before the USB
    // handle closes), then remove the service; the NIC and handle go with `link`.
    link.kill();
    if let Some(t) = nic_thread {
        let _ = t.join();
    }
    drop(rx);
    // Not earlier: our own `kill` calls bump the counter. Not later: the phone may re-enumerate
    // while the service and interfaces are being removed.
    *mark = Some(usbio::change_count());
    if (service_created || (!launchd::is_installed() && netservice::exists().unwrap_or(true)))
        && let Err(e) = netservice::remove()
    {
        error!(
            "could not remove network service: {e:#} — run `sudo {} cleanup`",
            crate::program()
        );
    }
    drop(link);
    result
}

/// Removes anything a previous, killed instance left behind.
pub fn cleanup_leftovers() -> bool {
    // An installed background service owns a permanent network service; keep it.
    let service = if launchd::is_installed() {
        Ok(false)
    } else {
        netservice::remove()
    };
    let removed_service = service.unwrap_or_else(|e| {
        warn!("could not remove leftover network service: {e:#}");
        false
    });
    feth::remove_stale() | removed_service
}

/// The `svc usb setFunctions` name that brings up this protocol.
fn usb_function(protocol: usbnet::Protocol) -> Option<&'static str> {
    match protocol {
        usbnet::Protocol::Rndis => Some("rndis"),
        usbnet::Protocol::Ncm => Some("ncm"),
        usbnet::Protocol::Ecm => None,
    }
}

/// Why a phone needs an adb command.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Need {
    /// USB tethering is off.
    TetheringOff,
    /// Tethering over NCM/ECM, but macOS never created an interface for it.
    Stalled,
}

#[derive(Default)]
struct PhoneMemory {
    /// The function that last gave a working link.
    worked: Option<&'static str>,
    /// Tethering-on commands the phone received since a link last worked.
    sent: u32,
    /// Stalled-phone switches since a link last worked.
    flips: u32,
    /// Consecutive "not ready" or "unauthorized" answers.
    waits: u32,
    next: Option<Instant>,
    next_flip: Option<Instant>,
}

/// What to send to which phone, and when (keyed by USB serial number).
#[derive(Default)]
struct AdbPolicy(HashMap<String, PhoneMemory>);

impl AdbPolicy {
    /// Earliest time for the next command; `None` means right away.
    fn ready_at(&self, serial: &str, need: Need) -> Option<Instant> {
        let m = self.0.get(serial)?;
        match need {
            Need::TetheringOff => m.next,
            Need::Stalled => m.next.max(m.next_flip),
        }
    }

    fn function(&self, serial: &str, need: Need) -> &'static str {
        if need == Need::Stalled {
            return "rndis";
        }
        let m = self.0.get(serial);
        if let Some(f) = m.and_then(|m| m.worked) {
            return f;
        }
        // RNDIS is what most phones need, so NCM only gets every fourth turn.
        if m.map_or(0, |m| m.sent) % 4 == 3 {
            "ncm"
        } else {
            "rndis"
        }
    }

    fn record(&mut self, serial: &str, need: Need, outcome: adb::Outcome, now: Instant) {
        use adb::Outcome::{NoAdb, NotReady, Refused, Sent, Unauthorized};
        let m = self.0.entry(serial.to_owned()).or_default();
        // A long silence means the phone was away: the streak is over.
        if m.next
            .is_some_and(|t| now.saturating_duration_since(t) > Duration::from_secs(60))
        {
            m.waits = 0;
        }
        let secs = match outcome {
            Sent | Refused => 20,
            NotReady => match m.waits {
                0..5 => 2,
                5..15 => 5,
                _ => 10,
            },
            // Soon at first, to catch the tap on "Allow"; rarely once it is clearly not coming.
            Unauthorized => match m.waits {
                0..12 => 5,
                _ => 30,
            },
            NoAdb => 30,
        };
        m.waits = if matches!(outcome, NotReady | Unauthorized) {
            m.waits.saturating_add(1)
        } else {
            0
        };
        m.next = Some(now + Duration::from_secs(secs));
        // Only a command the phone received uses up a turn.
        if !matches!(outcome, Sent | Refused) {
            return;
        }
        match need {
            Need::TetheringOff => {
                m.sent = m.sent.saturating_add(1);
                if m.worked.is_some() && m.sent >= REMEMBERED_TRIES {
                    (m.worked, m.sent) = (None, 0);
                }
            }
            Need::Stalled => {
                // A phone that rejects RNDIS must not be flipped forever.
                m.next_flip = Some(now + doubling(20, m.flips, 300));
                m.flips = m.flips.saturating_add(1);
            }
        }
    }

    /// A link over `function` works: try it first next time, and start the counts afresh.
    fn worked(&mut self, serial: &str, function: &'static str) {
        if serial.is_empty() {
            return;
        }
        let m = self.0.entry(serial.to_owned()).or_default();
        *m = PhoneMemory {
            worked: Some(function),
            ..PhoneMemory::default()
        };
    }

    /// NCM just failed to produce an interface: don't prefer it any more.
    fn ncm_stalled(&mut self, serial: &str) {
        if let Some(m) = self.0.get_mut(serial)
            && m.worked == Some("ncm")
        {
            m.worked = None;
        }
    }
}

/// Runs the adb commands that are due for the phones in `hints`. Returns when the next one is
/// due, or `None` if no listed phone needs one.
fn try_adb(
    hints: &[usbnet::Hint],
    policy: &mut AdbPolicy,
    mut enable: impl FnMut(&str, &str) -> adb::Outcome,
    clock: impl Fn() -> Instant,
) -> Option<Instant> {
    let mut due: Option<Instant> = None;
    for h in hints {
        let (serial, need) = match h {
            usbnet::Hint::TetheringOff {
                adb_serial: Some(s),
                ..
            } => (s, Need::TetheringOff),
            usbnet::Hint::Native {
                protocol,
                status,
                adb_serial: Some(s),
                ..
            } => match status {
                usbnet::NativeStatus::Stalled => (s, Need::Stalled),
                usbnet::NativeStatus::Working => {
                    if *protocol == usbnet::Protocol::Ncm {
                        policy.worked(s, "ncm");
                    }
                    continue;
                }
                usbnet::NativeStatus::Pending => continue,
            },
            _ => continue,
        };
        if STOP.load(Ordering::Relaxed) {
            break;
        }
        if need == Need::Stalled {
            policy.ncm_stalled(serial);
        }
        if policy.ready_at(serial, need).is_none_or(|t| t <= clock()) {
            let outcome = enable(serial, policy.function(serial, need));
            policy.record(serial, need, outcome, clock());
            if need == Need::Stalled && outcome == adb::Outcome::Sent {
                info!("macOS made no network interface for the phone: asked it to use RNDIS");
            }
        }
        if let Some(t) = policy.ready_at(serial, need) {
            due = Some(due.map_or(t, |d| d.min(t)));
        }
    }
    due
}

/// How long to sleep while no phone is tethering. USB events wake the wait early.
fn idle_wait(recheck: bool, due: Option<Instant>, now: Instant, rescan: Duration) -> Duration {
    let wait = if recheck {
        rescan.min(Duration::from_secs(1))
    } else {
        rescan
    };
    due.map_or(wait, |t| {
        wait.min(
            t.saturating_duration_since(now)
                .max(Duration::from_millis(100)),
        )
    })
}

/// Pause before reconnecting: 2 s normally, doubling per consecutive failure, capped at 60 s.
fn retry_delay(failures: u32) -> Duration {
    Duration::from_secs((2u64 << failures.saturating_sub(1).min(5)).min(60))
}

/// Which of `n` phones to try: the first, moving on while it keeps failing, so that one held by
/// another program cannot shut out the rest.
fn pick(n: usize, failures: u32) -> usize {
    failures as usize % n.max(1)
}

/// Waits out `delay`, unless the USB change count has moved past `mark` or a stop was requested,
/// possibly before `mark` was taken.
fn pause(stop: &AtomicBool, mut mark: u64, delay: Duration) {
    if !stop.load(Ordering::Relaxed) {
        usbio::wait_for_change(&mut mark, delay);
    }
}

/// Main loop: wait for a phone, run a session, repeat. Returns true on success.
pub fn run(opts: &Options) -> bool {
    if !opts.probe && cleanup_leftovers() {
        info!("removed leftovers from a previous run");
    }
    let hotplug = usbio::start();
    // With hotplug the rescan is only a backstop; without it, poll.
    let rescan = if hotplug {
        Duration::from_secs(30)
    } else {
        Duration::from_secs(2)
    };
    debug!(
        "USB hotplug {}",
        if hotplug {
            "enabled"
        } else {
            "unavailable; polling"
        }
    );

    let mut seen = usbio::change_count();
    let mut last_hints: Vec<String> = Vec::new();
    let mut adb_policy = AdbPolicy::default();
    let mut was_pending = false;
    let mut last_usb_error: Option<String> = None;
    let started = Instant::now();
    let mut announced_wait = false;
    // A probe only succeeds by running a session, not by being interrupted while waiting.
    let mut ok = !opts.probe;
    let mut failures = 0u32;
    while !STOP.load(Ordering::Relaxed) {
        // Every pass, so a status file removed while waiting comes back; unchanged, it costs a stat.
        if !opts.probe {
            state::write(state::Phase::Waiting, None, None, None, None);
        }
        let listed = usbnet::find_all();
        if listed.is_ok() {
            last_usb_error = None;
        }
        let found = match listed {
            Ok(mut v) if !v.is_empty() => v.swap_remove(pick(v.len(), failures)),
            Ok(_) => {
                let raw = usbnet::hints();
                let due = if opts.no_adb || opts.probe {
                    None
                } else {
                    try_adb(&raw, &mut adb_policy, adb::enable_tethering, Instant::now)
                };
                let hints: Vec<String> = raw.iter().map(usbnet::Hint::describe).collect();
                if hints != last_hints {
                    hints.iter().for_each(|h| info!("{h}"));
                    announced_wait = !hints.is_empty();
                    last_hints = hints;
                }
                // A new NCM/ECM phone is waiting to see whether macOS claims it: look again
                // soon, and once more after the verdict, which may land just after `find_all`.
                let pending = usbnet::native_check_pending();
                let recheck = pending || was_pending;
                was_pending = pending;
                if opts.probe && !(recheck && started.elapsed() < PROBE_WAIT) {
                    error!("no phone with USB tethering on was found");
                    return false;
                }
                if !announced_wait && !opts.probe {
                    info!("waiting for an Android phone with USB tethering on…");
                    announced_wait = true;
                }
                let wait = idle_wait(recheck, due, Instant::now(), rescan);
                usbio::wait_for_change(&mut seen, wait);
                continue;
            }
            Err(e) => {
                let msg = format!("{e:#}");
                if last_usb_error.as_ref() != Some(&msg) {
                    error!("USB enumeration failed: {msg}");
                    last_usb_error = Some(msg);
                }
                usbio::wait_for_change(&mut seen, Duration::from_secs(2));
                continue;
            }
        };
        last_hints.clear();
        announced_wait = false;
        info!("found phone {}", found.describe());
        let mut mark = None;
        let r = session(&found, opts, &mut adb_policy, &mut mark);
        if !opts.probe {
            state::write(state::Phase::Waiting, None, None, None, None);
        }
        match &r {
            Ok(()) if STOP.load(Ordering::Relaxed) || opts.probe => {}
            Ok(()) => info!("phone disconnected; back on your other networks"),
            Err(e) => {
                let msg = format!("{e:#}");
                let hint = if msg.contains("Access denied") {
                    " — another app (e.g. an old tethering driver) is using the phone"
                } else {
                    ""
                };
                error!("{msg}{hint}");
            }
        }
        ok = r.is_ok();
        if opts.once || opts.probe {
            break;
        }
        // The phone re-enumerates when tethering is toggled: give it a moment. Repeated failures
        // back off (2 s → 60 s) instead of hammering the phone; a USB plug event retries at once.
        failures = if ok { 0 } else { failures.saturating_add(1) };
        let delay = retry_delay(failures);
        if failures > 1 {
            info!(
                "retrying in {}s (or when a USB device is plugged in)",
                delay.as_secs()
            );
        }
        // Opening a phone can itself make it re-enumerate, so after a failed open only changes from
        // now on count: otherwise each attempt would trigger the next one without a pause.
        pause(&STOP, mark.unwrap_or_else(usbio::change_count), delay);
    }
    state::clear(); // pid-guarded: never removes another instance's status
    ok
}

#[cfg(test)]
mod tests {
    use super::*;
    use adb::Outcome::{NoAdb, NotReady, Refused, Sent, Unauthorized};
    use std::cell::Cell;
    use usbnet::{Hint, NativeStatus, Protocol};

    const S: &str = "SERIAL";

    fn secs(n: u64) -> Duration {
        Duration::from_secs(n)
    }

    /// Sends `n` tethering-on commands, each when due, and returns the functions chosen.
    fn turns(p: &mut AdbPolicy, n: usize, outcome: adb::Outcome) -> Vec<&'static str> {
        let mut now = p
            .ready_at(S, Need::TetheringOff)
            .unwrap_or_else(Instant::now);
        (0..n)
            .map(|_| {
                let f = p.function(S, Need::TetheringOff);
                p.record(S, Need::TetheringOff, outcome, now);
                now = p.ready_at(S, Need::TetheringOff).unwrap();
                f
            })
            .collect()
    }

    fn delay_after(outcome: adb::Outcome) -> Duration {
        let (mut p, now) = (AdbPolicy::default(), Instant::now());
        p.record(S, Need::TetheringOff, outcome, now);
        p.ready_at(S, Need::TetheringOff).unwrap() - now
    }

    fn off() -> Hint {
        Hint::TetheringOff {
            vid: 1,
            pid: 2,
            brand: "Android",
            adb_serial: Some(S.into()),
        }
    }

    fn native(protocol: Protocol, status: NativeStatus) -> Hint {
        Hint::Native {
            vid: 1,
            pid: 2,
            protocol,
            status,
            adb_serial: Some(S.into()),
        }
    }

    /// One pass of `try_adb`; returns the function sent (if any) and the next due time.
    fn pass(
        p: &mut AdbPolicy,
        hint: Hint,
        outcome: adb::Outcome,
        now: Instant,
    ) -> (Option<String>, Option<Instant>) {
        let mut sent = None;
        let due = try_adb(
            &[hint],
            p,
            |_, f| {
                sent = Some(f.to_owned());
                outcome
            },
            || now,
        );
        (sent, due)
    }

    #[test]
    fn rndis_gets_three_turns_in_four() {
        let got = turns(&mut AdbPolicy::default(), 8, Sent);
        assert_eq!(
            got,
            [
                "rndis", "rndis", "rndis", "ncm", "rndis", "rndis", "rndis", "ncm"
            ]
        );
        // A refusal reached the phone too, so it also moves the rotation on.
        assert_eq!(turns(&mut AdbPolicy::default(), 4, Refused)[3], "ncm");
    }

    #[test]
    fn unsent_commands_do_not_use_up_a_turn() {
        for outcome in [NotReady, Unauthorized, NoAdb] {
            let mut p = AdbPolicy::default();
            turns(&mut p, 3, Sent);
            assert_eq!(turns(&mut p, 5, outcome), ["ncm"; 5], "{outcome:?}");
        }
    }

    #[test]
    fn delays_depend_on_the_outcome() {
        assert_eq!(delay_after(Sent), secs(20));
        assert_eq!(delay_after(Refused), secs(20));
        assert_eq!(delay_after(NotReady), secs(2));
        assert_eq!(delay_after(Unauthorized), secs(5));
        assert_eq!(delay_after(NoAdb), secs(30));
    }

    #[test]
    fn a_lasting_not_ready_backs_off_and_a_replug_starts_over() {
        let (mut p, mut now) = (AdbPolicy::default(), Instant::now());
        let mut delays = Vec::new();
        for _ in 0..17 {
            p.record(S, Need::TetheringOff, NotReady, now);
            let next = p.ready_at(S, Need::TetheringOff).unwrap();
            delays.push((next - now).as_secs());
            now = next;
        }
        assert_eq!(delays[..6], [2, 2, 2, 2, 2, 5]);
        assert_eq!(delays[15..], [10, 10]);
        now += secs(120);
        p.record(S, Need::TetheringOff, NotReady, now);
        assert_eq!(p.ready_at(S, Need::TetheringOff), Some(now + secs(2)));
    }

    #[test]
    fn an_ignored_debugging_prompt_is_asked_about_less_often() {
        let (mut p, mut now) = (AdbPolicy::default(), Instant::now());
        let mut delays = Vec::new();
        for _ in 0..14 {
            p.record(S, Need::TetheringOff, Unauthorized, now);
            let next = p.ready_at(S, Need::TetheringOff).unwrap();
            delays.push((next - now).as_secs());
            now = next;
        }
        assert_eq!(delays[..12], [5; 12]);
        assert_eq!(delays[12..], [30, 30]);
    }

    #[test]
    fn the_function_that_worked_goes_first_but_not_forever() {
        let mut p = AdbPolicy::default();
        p.worked(S, "ncm");
        assert_eq!(
            turns(&mut p, 7, Sent),
            ["ncm", "ncm", "ncm", "rndis", "rndis", "rndis", "ncm"]
        );
        // Success resets the count.
        p.worked(S, "rndis");
        turns(&mut p, 2, Sent);
        p.worked(S, "rndis");
        assert_eq!(turns(&mut p, 3, Sent), ["rndis"; 3]);
    }

    #[test]
    fn empty_serials_are_not_remembered() {
        let mut p = AdbPolicy::default();
        p.worked("", "ncm");
        assert!(p.0.is_empty());
    }

    #[test]
    fn only_stalled_native_phones_are_switched() {
        let (mut p, now) = (AdbPolicy::default(), Instant::now());
        for status in [NativeStatus::Pending, NativeStatus::Working] {
            let got = pass(&mut p, native(Protocol::Ncm, status), Sent, now);
            assert_eq!(got, (None, None), "{status:?}");
        }
        let got = pass(
            &mut p,
            native(Protocol::Ncm, NativeStatus::Stalled),
            Sent,
            now,
        );
        assert_eq!(got, (Some("rndis".into()), Some(now + secs(20))));
    }

    #[test]
    fn a_working_ncm_phone_is_remembered_until_it_stalls() {
        let (mut p, now) = (AdbPolicy::default(), Instant::now());
        pass(
            &mut p,
            native(Protocol::Ncm, NativeStatus::Working),
            Sent,
            now,
        );
        assert_eq!(p.function(S, Need::TetheringOff), "ncm");
        pass(
            &mut p,
            native(Protocol::Ncm, NativeStatus::Stalled),
            NotReady,
            now,
        );
        assert_eq!(p.function(S, Need::TetheringOff), "rndis");
    }

    #[test]
    fn a_phone_that_stays_stalled_is_switched_less_and_less_often() {
        let (mut p, mut now) = (AdbPolicy::default(), Instant::now());
        let stalled = || native(Protocol::Ncm, NativeStatus::Stalled);
        let mut gaps = Vec::new();
        for _ in 0..7 {
            let (sent, due) = pass(&mut p, stalled(), Sent, now);
            assert!(sent.is_some());
            let due = due.unwrap();
            assert_eq!(pass(&mut p, stalled(), Sent, due - secs(1)).0, None);
            gaps.push((due - now).as_secs());
            now = due;
        }
        assert_eq!(gaps, [20, 40, 80, 160, 300, 300, 300]);
        // Turning tethering back on is not held back by the switch backoff.
        let soon = now - secs(200);
        assert!(p.ready_at(S, Need::TetheringOff).unwrap() <= soon);
        // A working link forgives.
        p.worked(S, "rndis");
        assert_eq!(p.ready_at(S, Need::Stalled), None);
    }

    #[test]
    fn unsent_switches_do_not_grow_the_stalled_backoff() {
        let (mut p, mut now) = (AdbPolicy::default(), Instant::now());
        for outcome in [NotReady, Unauthorized, NoAdb].repeat(4) {
            p.record(S, Need::Stalled, outcome, now);
            now = p.ready_at(S, Need::Stalled).unwrap();
        }
        p.record(S, Need::Stalled, Sent, now);
        assert_eq!(p.ready_at(S, Need::Stalled), Some(now + secs(20)));
    }

    #[test]
    fn a_not_ready_phone_is_due_again_within_seconds() {
        let (mut p, now) = (AdbPolicy::default(), Instant::now());
        let (_, due) = pass(&mut p, off(), NotReady, now);
        assert_eq!(idle_wait(false, due, now, secs(30)), secs(2));
        // The time adb itself took counts from when the attempt is recorded.
        let clock = Cell::new(now + secs(2));
        let due = try_adb(
            &[off()],
            &mut p,
            |_, _| {
                clock.set(clock.get() + secs(7));
                Sent
            },
            || clock.get(),
        );
        assert_eq!(due, Some(now + secs(29)));
    }

    #[test]
    fn idle_wait_has_no_extra_timer_when_nothing_is_pending() {
        let now = Instant::now();
        assert_eq!(idle_wait(false, None, now, secs(30)), secs(30));
        assert_eq!(idle_wait(true, None, now, secs(30)), secs(1));
        assert_eq!(
            idle_wait(false, Some(now + secs(90)), now, secs(30)),
            secs(30)
        );
        assert_eq!(
            idle_wait(false, Some(now), now, secs(30)),
            Duration::from_millis(100),
            "overdue must not spin"
        );
    }

    #[test]
    fn readdressing_replaces_only_the_destination() {
        let frame: Vec<u8> = (0..60).collect();
        let mut buf = [0u8; FIXUP_BUF];
        let out = readdress(&frame, [0xaa; 6], &mut buf).unwrap();
        assert_eq!(out[..6], [0xaa; 6]);
        assert_eq!(out[6..], frame[6..]);
        assert!(readdress(&[0; FIXUP_BUF + 1], [0; 6], &mut buf).is_none());
    }

    #[test]
    fn dropped_frames_are_not_counted_as_sent() {
        let framing = usbnet::Framing::Ecm {
            mps: 512,
            mtu: 1500,
        };
        let buf = vec![0u8; 2000];
        let ranges = [0..60, 0..1600, 60..160]; // the middle one exceeds the MTU
        let mut out = vec![0u8; framing.tx_buf_len()];
        let mut transfers = 0;
        let got = send_batch(&framing, &buf, &ranges, |fill| {
            transfers += usize::from(fill(&mut out) > 0);
            Ok(())
        })
        .unwrap();
        assert_eq!((got, transfers), ((2, 160), 2));
    }

    #[test]
    fn dhcp_restarts_are_spaced_out() {
        let (mut k, start) = (Kicks::default(), Instant::now());
        let kicked: Vec<u64> = (0..=1000)
            .step_by(5)
            .filter(|&t| k.due(start + secs(t)))
            .collect();
        assert_eq!(kicked, [0, 30, 90, 210, 450, 750]);
    }

    #[test]
    fn address_polling_starts_fast_and_settles() {
        assert_eq!(address_poll(secs(0)), Duration::from_millis(100));
        assert_eq!(address_poll(secs(3)), Duration::from_millis(250));
        assert_eq!(address_poll(secs(30)), Duration::from_millis(500));
    }

    #[test]
    fn a_stop_requested_before_the_retry_pause_skips_it() {
        let started = Instant::now();
        pause(&AtomicBool::new(true), usbio::change_count(), secs(5));
        assert!(started.elapsed() < secs(1));
    }

    #[test]
    fn a_phone_that_keeps_failing_does_not_shut_out_another() {
        assert_eq!([0, 1, 2, 3].map(|f| pick(2, f)), [0, 1, 0, 1]);
        assert_eq!([0, 1, 7].map(|f| pick(1, f)), [0, 0, 0]);
    }

    #[test]
    fn retry_backoff_schedule() {
        let secs: Vec<u64> = (0..9).map(|f| retry_delay(f).as_secs()).collect();
        assert_eq!(secs, [2, 2, 4, 8, 16, 32, 60, 60, 60]);
    }
}
