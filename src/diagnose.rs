//! `diagnose`: a report about this Mac and the phone that is safe to paste into a bug report.
//!
//! It is posted publicly, so everything is printed by allow-list: a value or word that is not
//! known to be harmless is left out, rather than known secrets being searched for.

use crate::usbnet::{self, Hint};
use crate::{launchd, netservice, rndis, state};
use rusb::UsbContext;
use std::fmt::Write as _;
use std::io::{Read, Seek, SeekFrom, Write};
use std::process::{Command, Stdio};
use std::sync::mpsc;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

const APPLE_VID: u16 = 0x05ac;
const LIMIT: Duration = Duration::from_secs(5);
const OUTPUT_CAP: u64 = 4 << 20;
const LOG_TAIL: u64 = 64 * 1024;
const LOG_LINES: usize = 50;
const IOREG_LINES: usize = 400;

/// Prints the report. Returns false if it could not be produced.
pub fn run() -> bool {
    // Fenced, or GitHub's markdown would swallow everything written in angle brackets.
    let mut r = String::from("```text\n");
    system(&mut r);
    service(&mut r);
    let phones = usb(&mut r);
    registry(&mut r, phones.as_deref());
    network(&mut r);
    adb(&mut r);
    log_lines(&mut r);
    r.push_str("```\nRead this report before posting it; remove anything you don't want public.\n");
    std::io::stdout().write_all(r.as_bytes()).is_ok()
}

/// The command's standard output, or `None` if it fails or outlives [`LIMIT`].
fn output(program: &str, args: &[&str]) -> Option<String> {
    let deadline = Instant::now() + LIMIT;
    let mut child = Command::new(program)
        .args(args)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
        .ok()?;
    let stdout = child.stdout.take()?;
    let (tx, rx) = mpsc::channel();
    std::thread::spawn(move || {
        let mut out = Vec::new();
        let read = stdout.take(OUTPUT_CAP).read_to_end(&mut out);
        let _ = tx.send(read.ok().map(|_| out));
    });
    if let Some(out) = rx.recv_timeout(LIMIT).ok().flatten() {
        while Instant::now() < deadline {
            match child.try_wait() {
                Ok(Some(s)) if s.success() => {
                    return Some(String::from_utf8_lossy(&out).into_owned());
                }
                Ok(None) => std::thread::sleep(Duration::from_millis(5)),
                _ => break,
            }
        }
    }
    let _ = child.kill();
    std::thread::spawn(move || child.wait()); // reap without risking a block here
    None
}

/// `text` if it is a short plain identifier (version, class or interface name), else "?".
fn ident(text: &str) -> &str {
    let t = text.trim();
    let plain = |b: u8| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'_' | b'-');
    if !t.is_empty() && t.len() <= 80 && t.bytes().all(plain) {
        t
    } else {
        "?"
    }
}

fn system(r: &mut String) {
    let sw = |flag| output("/usr/bin/sw_vers", &[flag]);
    let version = sw("-productVersion");
    let build = sw("-buildVersion");
    let root = unsafe { libc::geteuid() } == 0;
    let _ = writeln!(
        r,
        "usb-android-tethering {}\nmacOS {} (build {}), {}, run as root: {}",
        env!("CARGO_PKG_VERSION"),
        version.as_deref().map_or("?", ident),
        build.as_deref().map_or("?", ident),
        std::env::consts::ARCH,
        yes_no(root),
    );
}

fn yes_no(b: bool) -> &'static str {
    if b { "yes" } else { "no" }
}

fn launchd_pid(print: &str) -> Option<u32> {
    print
        .lines()
        .find_map(|l| l.trim().strip_prefix("pid = "))
        .and_then(|p| p.trim().parse().ok())
}

fn service(r: &mut String) {
    let target = format!("system/{}", launchd::LABEL);
    let pid = output("/bin/launchctl", &["print", &target]).and_then(|o| launchd_pid(&o));
    let _ = writeln!(
        r,
        "\n== Service\ninstalled: {}, running: {}",
        yes_no(launchd::is_installed()),
        yes_no(pid.is_some()),
    );
    let Some(v) = state::read() else {
        r.push_str("tether: not running\n");
        return;
    };
    let now = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| d.as_secs());
    let text = |k: &serde_json::Value| ident(k.as_str().unwrap_or("-")).to_string();
    let _ = writeln!(
        r,
        "tether: phase {} for {}s, interface {}, protocol {}",
        text(&v["phase"]),
        now.saturating_sub(v["since"].as_u64().unwrap_or(now)),
        text(&v["interface"]),
        text(&v["device"]["protocol"]),
    );
}

/// An interface that only a phone (or a USB network gadget) would offer.
fn phone_interface(class: u8, sub: u8, proto: u8) -> bool {
    rndis::is_control_interface(class, sub, proto)
        || matches!((class, sub), (0x02, 0x0D | 0x06) | (0x06, 0x01))
        || (class, sub, proto) == (0xff, 0x42, 0x01)
}

/// Lists the phones; returns their IDs, or `None` if USB could not be read.
fn usb(r: &mut String) -> Option<Vec<(u16, u16)>> {
    r.push_str("\n== USB phones\n");
    let list = match rusb::GlobalContext::default().devices() {
        Ok(l) => l,
        Err(e) => {
            let _ = writeln!(r, "USB enumeration failed: {}", scrub(&e.to_string()));
            return None;
        }
    };
    let hints = usbnet::hints();
    // Phones known by brand alone, such as one in charge-only mode.
    let known: Vec<(u16, u16)> = hints
        .iter()
        .filter_map(|h| match *h {
            Hint::TetheringOff { vid, pid, .. } | Hint::Native { vid, pid, .. } => Some((vid, pid)),
            Hint::Apple { .. } => None,
        })
        .collect();
    let mut phones = Vec::new();
    let mut others = 0;
    for device in list.iter() {
        let Ok(desc) = device.device_descriptor() else {
            continue;
        };
        let (vid, pid) = (desc.vendor_id(), desc.product_id());
        if vid == APPLE_VID {
            continue;
        }
        let config = device.active_config_descriptor().ok();
        let alts: Vec<_> = config
            .iter()
            .flat_map(|c| c.interfaces())
            .flat_map(|i| i.descriptors().collect::<Vec<_>>())
            .map(|a| {
                (
                    a.interface_number(),
                    a.setting_number(),
                    (a.class_code(), a.sub_class_code(), a.protocol_code()),
                )
            })
            .collect();
        let looks = alts
            .iter()
            .any(|&(_, _, (c, s, p))| phone_interface(c, s, p));
        if !looks && !known.contains(&(vid, pid)) {
            others += 1;
            continue;
        }
        phones.push((vid, pid));
        let _ = writeln!(
            r,
            "{vid:04x}:{pid:04x} {:?} speed, active configuration {} of {}",
            device.speed(),
            config
                .as_ref()
                .map_or_else(|| "none".into(), |c| c.number().to_string()),
            desc.num_configurations(),
        );
        // Opened only to ask about drivers; nothing is claimed, detached or configured.
        let handle = device.open();
        if let Err(e) = &handle {
            let _ = writeln!(r, "  cannot open: {}", scrub(&e.to_string()));
        }
        for (number, alt, (c, s, p)) in alts {
            let driver = match handle.as_ref().map(|h| h.kernel_driver_active(number)) {
                Ok(Ok(active)) => yes_no(active),
                _ => "unknown",
            };
            let _ = writeln!(
                r,
                "  interface {number} alt {alt}: class {c:02x}/{s:02x}/{p:02x}, macOS driver: {driver}"
            );
        }
    }
    if phones.is_empty() {
        r.push_str("none found\n");
    }
    let _ = writeln!(r, "other non-Apple USB devices (not listed): {others}");
    for h in &hints {
        let _ = writeln!(r, "{}", h.describe());
    }
    Some(phones)
}

struct Node<'a> {
    column: usize,
    name: &'a str,
    class: &'a str,
    props: Vec<(&'a str, &'a str)>,
    /// Index of the nearest USB device at or above this node.
    device: Option<usize>,
}

fn nodes(text: &str) -> Vec<Node<'_>> {
    let mut out: Vec<Node> = Vec::new();
    let mut path: Vec<usize> = Vec::new();
    for line in text.lines() {
        let body = line.trim_start_matches([' ', '|']);
        if let Some(node) = body.strip_prefix("+-o ") {
            let column = line.len() - body.len();
            while path.last().is_some_and(|&i| out[i].column >= column) {
                path.pop();
            }
            let (name, rest) = node.split_once("<class ").unwrap_or((node, ""));
            let class = rest.split([',', '>']).next().unwrap_or("");
            let device = if matches!(class, "IOUSBHostDevice" | "IOUSBDevice") {
                Some(out.len())
            } else {
                path.last().and_then(|&i| out[i].device)
            };
            path.push(out.len());
            out.push(Node {
                column,
                name: name.trim().split('@').next().unwrap_or(""),
                class,
                props: Vec::new(),
                device,
            });
        } else if let Some((key, value)) = body.split_once("\" = ")
            && let Some(&i) = path.last()
        {
            out[i].props.push((key.trim_start_matches('"'), value));
        }
    }
    out
}

fn property<'a>(node: &Node<'a>, key: &str) -> Option<&'a str> {
    node.props.iter().find(|p| p.0 == key).map(|p| p.1)
}

fn is_ethernet_name(name: &str) -> bool {
    name.strip_prefix("en")
        .is_some_and(|n| n.len() <= 3 && all_digits(n, 3))
}

/// The value as it may be shown, or `None` if the key is not on the list or looks unexpected.
fn allowed<'a>(key: &str, value: &'a str) -> Option<&'a str> {
    const NUMBERS: [&str; 18] = [
        "idVendor",
        "idProduct",
        "locationID",
        "USB Address",
        "kUSBAddress",
        "bDeviceClass",
        "bDeviceSubClass",
        "bDeviceProtocol",
        "bNumConfigurations",
        "kUSBCurrentConfiguration",
        "bConfigurationValue",
        "bInterfaceNumber",
        "bAlternateSetting",
        "bInterfaceClass",
        "bInterfaceSubClass",
        "bInterfaceProtocol",
        "bNumEndpoints",
        "IOLinkStatus",
    ];
    const NAMES: [&str; 4] = [
        "IOClass",
        "IOProviderClass",
        "IOUserClass",
        "CFBundleIdentifier",
    ];
    let text = value.trim_matches('"');
    let ok = if NUMBERS.contains(&key) {
        all_digits(text, 20)
    } else if NAMES.contains(&key) {
        ident(text) == text
    } else {
        key == "BSD Name" && is_ethernet_name(text)
    };
    ok.then_some(text)
}

/// Node names are often the product's own name, which the owner may have chosen.
fn node_name(name: &str) -> &str {
    if is_ethernet_name(name) || name.starts_with("IO") || name.starts_with("AppleUSB") {
        ident(name)
    } else {
        "(name omitted)"
    }
}

/// The `ioreg` subtrees of non-Apple devices in `phones` (all non-Apple ones if unknown).
fn reduce_ioreg(text: &str, phones: Option<&[(u16, u16)]>) -> String {
    let nodes = nodes(text);
    let id = |n: &Node, key| property(n, key).and_then(|v| v.parse::<u16>().ok());
    let mut out = String::new();
    let mut lines = 0;
    for node in &nodes {
        let Some(device) = node.device.map(|i| &nodes[i]) else {
            continue;
        };
        let (Some(vid), Some(pid)) = (id(device, "idVendor"), id(device, "idProduct")) else {
            continue;
        };
        if vid == APPLE_VID || phones.is_some_and(|p| !p.contains(&(vid, pid))) {
            continue;
        }
        if lines >= IOREG_LINES {
            out.push_str("(cut)\n");
            break;
        }
        let pad = " ".repeat(node.column.min(40));
        let _ = writeln!(
            out,
            "{pad}+-o {} <class {}>",
            node_name(node.name),
            ident(node.class)
        );
        lines += 1;
        for &(key, value) in &node.props {
            if let Some(v) = allowed(key, value) {
                let _ = writeln!(out, "{pad}    {key} = {v}");
                lines += 1;
            }
        }
    }
    out
}

fn registry(r: &mut String, phones: Option<&[(u16, u16)]>) {
    r.push_str("\n== IORegistry\n");
    let args = ["-r", "-c", "IOUSBHostDevice", "-l", "-w", "0"];
    match output("/usr/sbin/ioreg", &args) {
        None => r.push_str("ioreg failed\n"),
        Some(text) => match reduce_ioreg(&text, phones) {
            s if s.is_empty() => r.push_str("no phone listed\n"),
            s => r.push_str(&s),
        },
    }
}

/// `networksetup -listnetworkserviceorder` as positions and kinds; only our name is kept.
fn service_order(text: &str) -> String {
    let mut out = String::new();
    let mut lines = text.lines().map(str::trim);
    let mut position = 0;
    while let Some(line) = lines.next() {
        let Some((mark, name)) = line.strip_prefix('(').and_then(|l| l.split_once(") ")) else {
            continue;
        };
        if mark != "*" && !all_digits(mark, 3) {
            continue;
        }
        position += 1;
        let (port, dev) = lines
            .next()
            .and_then(|l| l.strip_prefix("(Hardware Port: "))
            .and_then(|l| l.strip_suffix(')'))
            .and_then(|l| l.rsplit_once(", Device:"))
            .unwrap_or(("", ""));
        let dev = dev.trim();
        let unit = dev.trim_end_matches(|c: char| c.is_ascii_digit());
        let dev = if ["en", "feth", "bridge", "utun", "ppp", "ipsec", "fw"].contains(&unit) {
            ident(dev)
        } else {
            "-"
        };
        let kind = if name == netservice::SERVICE_NAME {
            netservice::SERVICE_NAME
        } else if ["Wi-Fi", "Thunderbolt Bridge", "Bluetooth PAN", "iPhone USB"].contains(&port) {
            port
        } else if unit == "en" || port.contains("Ethernet") || port.contains("LAN") {
            "Ethernet-like"
        } else {
            "other (VPN or virtual)"
        };
        let disabled = if mark == "*" { ", disabled" } else { "" };
        let _ = writeln!(out, "{position}. {kind} [{dev}]{disabled}");
    }
    out
}

fn network(r: &mut String) {
    r.push_str("\n== Network service order\n");
    match output("/usr/sbin/networksetup", &["-listnetworkserviceorder"]) {
        None => r.push_str("networksetup failed\n"),
        Some(text) => r.push_str(&service_order(&text)),
    }
    let primary = netservice::primary_interface();
    let _ = writeln!(
        r,
        "primary interface: {}",
        primary.as_deref().map_or("none", ident)
    );
}

fn adb(r: &mut String) {
    let home = std::env::var_os("HOME").map(std::path::PathBuf::from);
    let path = std::env::var_os("PATH").unwrap_or_default();
    // Only the kind of place is printed: the paths hold the user's name.
    let place = if ["/opt/homebrew/bin/adb", "/usr/local/bin/adb"]
        .iter()
        .any(|p| std::path::Path::new(p).is_file())
    {
        "found (Homebrew or /usr/local)"
    } else if home.is_some_and(|h| h.join("Library/Android/sdk/platform-tools/adb").is_file()) {
        "found (Android SDK)"
    } else if std::env::split_paths(&path).any(|d| d.is_absolute() && d.join("adb").is_file()) {
        "found (PATH)"
    } else {
        "not found"
    };
    let _ = writeln!(r, "\n== adb\n{place}");
}

/// Words that may appear in the report's copy of the log: those of this program's messages and
/// of the usual USB and system errors. Anything else could be a name, so it is dropped.
const WORDS: &str = "\
a absent accept accepts access ack activate adb add added addr address administrator after again \
alignment all allow already also alternate always an and android another answer appear applies \
are arp as aside ask asked asking at attempt authorizing automatically avoid b back background \
bad be become been before begin behind being below binary biocpromisc biocsblen biocsetf \
biocsetif boot bootout bounce bpf broadcast broken buffer bulk bus busy but by bytes cable call \
called can cannot cdc cdc-ecm cdc-ncm change changed channel check chmod choose chown claim \
claimed clean cleaning cleanup close closed code command commands commit completed config \
configuration configure confirmed connect connected connecting connection connects continuing \
control copy could crash create created creating ctrl current daemon's data datagram datagrams \
debug debugging definition denied descriptor detach dev/bpf device devices dhcp dhcp/arp did \
directory disabled disappeared disconnected discover dns do does done down driver drop dropped \
dropping due during ecm either empty enable enabled enough entity enumeration error errors \
ethernet ethertype event every exclusive executable exists exit exited expected failed fails \
failure fallback feth few ff file filter finish finished first for foreground found frame frames \
from full function gadget gateway gb geometry get give giving got growing guard hand handle \
handler handling hard has have held hint host hotplug hotspot how i if ifconfig in info \
initialize inject input inspect install installed instance instead insufficient interface \
interfaces internal interrupted into invalid io ios ipad iphone is it its kb keeps kernel kext \
key kill killed later launchctl launchd leaking lease leaving left leftover leftovers length \
level libusb link list listed locate location lock log logging logs long looks lost mac macos \
made make malformed mask may mb memory message mode moment more move mtu nak name natively ncm \
need needed needs network networks never new next nic nic-tx no nobody none not nothing now ntb \
occurred of off offer offers ok old on once one online only open opened operation option or \
order os other others otherwise our out output over overflow own owns packet panic panicked \
parameter parameters path per permission permissions permitted personal phone pid pipe pkts \
please plug plugged plugs poll pool port previous primary probe problem process program protocol \
public purge qos queue queued quiet raise ran rc re-create re-creating read reading ready reboot \
receive received reconnect reconnecting refused release reload remove removed removing replaced \
replug request requeue required rescan reset resource response restart restarted restarting \
restored restoring retry retrying returned rewritten rights rndis rolled root rotate rotated \
router run running runs rx safe safely scutil second seconds see seize select selected send \
sending sent server service serviceorder set sets settings setup should show signal silent size \
so some spawn speed stale stalled start started starting state status stay stays still stop \
stopped stopping such sudo supervision support supported supports switch switched switching \
symlink system table take tap tether tethering tethers than that the their them then there this \
thread through time timed timeout tmp to too tool trace traffic transfer transfers transmit try \
trying turn tx unable unavailable unchanged unexpected uninstall unknown unsupported until \
unusable up update usb usb-android-tethering use used user users using value version via vpn \
wait waited waiting waits wake warn warning was we went were when whenever which while will with \
within without work worked works would writable write xml yet you your";

fn all_digits(s: &str, max: usize) -> bool {
    !s.is_empty() && s.len() <= max && s.bytes().all(|b| b.is_ascii_digit())
}

fn known(word: &str) -> bool {
    WORDS
        .split_ascii_whitespace()
        .any(|k| k.eq_ignore_ascii_case(word))
}

/// A count or duration too short to be a serial number.
fn number(word: &str) -> bool {
    let digits = word.trim_end_matches(|c: char| c.is_ascii_alphabetic());
    matches!(
        &word[digits.len()..],
        "" | "s" | "ms" | "m" | "h" | "B" | "KB" | "MB" | "GB"
    ) && match digits.split_once('.') {
        Some((a, b)) => all_digits(a, 6) && all_digits(b, 3),
        None => all_digits(digits, 6),
    }
}

/// Whether a word without surrounding punctuation is known to say nothing about the user.
fn safe_word(w: &str) -> bool {
    let hex = |s: &str, n: usize| s.len() == n && s.bytes().all(|b| b.is_ascii_hexdigit());
    match w.split(':').collect::<Vec<_>>()[..] {
        // USB IDs, a time of day, or a source position in a panic message.
        [v, p] if hex(v, 4) && hex(p, 4) => return true,
        [h, m, s] if all_digits(h, 2) && all_digits(m, 2) && number(s) => return true,
        [file, line, col] if all_digits(line, 6) && all_digits(col, 6) => {
            return file
                .strip_prefix("src/")
                .and_then(|f| f.strip_suffix(".rs"))
                .is_some_and(|f| !f.is_empty() && f.bytes().all(|b| b.is_ascii_lowercase()));
        }
        _ => {}
    }
    let date = matches!(
        w.split('-').collect::<Vec<_>>()[..],
        [y, m, d] if y.len() == 4 && all_digits(y, 4) && all_digits(m, 2) && all_digits(d, 2)
    );
    date || known(w)
        || [launchd::LOG, launchd::BIN, state::PATH].contains(&w)
        || w.strip_prefix("0x")
            .is_some_and(|h| h.len() <= 8 && hex(h, h.len()))
        || is_ethernet_name(w)
        || matches!(w, "feth7070" | "feth7071")
        // The digit cap stops a serial number written as short groups.
        || (w.bytes().filter(u8::is_ascii_digit).count() <= 8
            && w.split(['-', '/', '=']).all(|p| known(p) || number(p)))
}

/// A log line with every word that is not known to be harmless replaced by `_`.
fn scrub(line: &str) -> String {
    let mark = |c: char| "()[]{},.;:!?\"'✔—…→↓↑-+=*/`%<>&|".contains(c);
    let marks = |s: &str| s.chars().filter(|&c| mark(c)).collect::<String>();
    let mut out: Vec<String> = Vec::new();
    for token in line.split_whitespace().take(60) {
        let core = token.trim_matches(mark);
        let word = if core.is_empty() {
            marks(token)
        } else if safe_word(core) {
            let (before, after) = token.split_once(core).unwrap_or_default();
            format!("{}{core}{}", marks(before), marks(after))
        } else {
            "_".into()
        };
        if !word.is_empty() && !(word == "_" && out.last().is_some_and(|l| l == "_")) {
            out.push(word);
        }
    }
    out.join(" ")
}

/// The last lines of the file, reading no more than its tail.
fn tail(path: &str) -> std::io::Result<Vec<String>> {
    let mut file = std::fs::File::open(path)?;
    let meta = file.metadata()?;
    if !meta.is_file() {
        return Ok(Vec::new());
    }
    let from = meta.len().saturating_sub(LOG_TAIL);
    file.seek(SeekFrom::Start(from))?;
    let mut bytes = Vec::new();
    file.take(LOG_TAIL).read_to_end(&mut bytes)?;
    let text = String::from_utf8_lossy(&bytes);
    // A tail that starts mid-line could begin with half of a longer word.
    let lines: Vec<&str> = text.lines().skip(usize::from(from > 0)).collect();
    let first = lines.len().saturating_sub(LOG_LINES);
    Ok(lines[first..].iter().map(|l| l.to_string()).collect())
}

fn log_lines(r: &mut String) {
    r.push_str("\n== Log of the background service (unrecognised words shown as _)\n");
    match tail(launchd::LOG) {
        Err(e) => {
            let _ = writeln!(r, "cannot read it: {}", scrub(&e.to_string()));
        }
        Ok(lines) if lines.is_empty() => r.push_str("empty\n"),
        Ok(lines) => {
            for l in lines {
                let _ = writeln!(r, "{}", scrub(&l));
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn our_own_log_lines_stay_readable() {
        for line in [
            "2026-12-23 10:11:12.345 INFO waiting for an Android phone with USB tethering on…",
            "2026-12-23 10:11:12.345 WARN no address from the phone yet; restarting DHCP",
            "2026-12-23 10:11:12.345 INFO retrying in 8s (or when a USB device is plugged in)",
            "2026-12-23 10:11:12.345 WARN phone disconnected (timed out)",
            "thread panicked at src/tether.rs:12:5:",
        ] {
            assert_eq!(scrub(line), line);
        }
        assert_eq!(
            scrub("INFO found phone 18d1:4ee4 \"Jane\" RNDIS (bus 1 addr 5, ctrl if 0)"),
            "INFO found phone 18d1:4ee4 _ RNDIS (bus 1 addr 5, ctrl if 0)"
        );
    }

    #[test]
    fn nothing_that_identifies_the_user_survives() {
        let secrets = [
            "192.168.42.129/24",
            "8.8.8.8,",
            "203.0.113.7",
            "fe80::1c2b:3dff:fe4e:5f60%en0",
            "2001:db8::1",
            "a2:3b:4c:5d:6e:7f)",
            "A2-3B-4C-5D-6E-7F",
            "a23b.4c5d.6e7f",
            "R58M12ABCDE",
            "\"R58M12ABCDE\"",
            "serial=0123456789ABCDEF",
            "1234567890123",
            "1234-5678-9012",
            "/Users/jdoe/Library/Android/sdk/platform-tools/adb",
            "~jdoe",
            "jdoe@Johns-MacBook-Pro.local",
            "Johns-MacBook-Pro",
            "MyHomeWiFi_5G",
            "ACME-Corp",
            "Müller",
            "'jdoe':",
            "\u{1b}[31mjdoe",
        ];
        for secret in secrets {
            let got = scrub(&format!("WARN phone refused: {secret} not found"));
            let middle = got
                .strip_prefix("WARN phone refused:")
                .and_then(|g| g.strip_suffix("not found"));
            assert!(
                middle.is_some_and(|m| !m.chars().any(char::is_alphanumeric)),
                "{secret} -> {got}"
            );
        }
        let adb = scrub(r#"list the phone "HT7A1B2C3" (error: device 'HT7A1B2C3' not found)"#);
        assert!(!adb.contains("HT7A"), "{adb}");
        let dump = scrub(r"scutil: Permission denied: UserDefinedName : Jane's\n  10.0.0.2");
        assert!(!dump.contains("Jane") && !dump.contains("10."), "{dump}");
    }

    const IOREG: &str = r#"+-o Jane's Pixel@14100000  <class IOUSBHostDevice, id 0x100000abc, registered, busy 0 (5 ms), retain 30>
  | {
  |   "idVendor" = 6353
  |   "idProduct" = 20196
  |   "locationID" = 336592896
  |   "USB Serial Number" = "HT7A1B2C3"
  |   "kUSBProductString" = "Jane's Pixel"
  | }
  |
  +-o IOUSBHostInterface@0  <class IOUSBHostInterface, id 0x100000abd, registered>
    | {
    |   "bInterfaceClass" = 2
    |   "bInterfaceSubClass" = 13
    | }
    |
    +-o AppleUSBNCMData  <class AppleUSBNCMData, id 0x100000abe, registered>
      +-o en7  <class IOEthernetInterface, id 0x100000abf, registered>
          {
            "BSD Name" = "en7"
            "IOMACAddress" = <a23b4c5d6e7f>
            "IOClass" = "IOEthernetInterface"
          }

+-o Magic Keyboard@14200000  <class IOUSBHostDevice, id 0x100000b00, registered>
  | {
  |   "idVendor" = 1452
  |   "idProduct" = 620
  | }
  |
+-o Backup Disk@14300000  <class IOUSBHostDevice, id 0x100000c00, registered>
    {
      "idVendor" = 3034
      "idProduct" = 100
    }
"#;

    #[test]
    fn only_listed_keys_of_phones_are_shown() {
        let got = reduce_ioreg(IOREG, Some(&[(0x18d1, 20196)]));
        for want in [
            "+-o (name omitted) <class IOUSBHostDevice>",
            "idVendor = 6353",
            "bInterfaceSubClass = 13",
            "+-o AppleUSBNCMData <class AppleUSBNCMData>",
            "+-o en7 <class IOEthernetInterface>",
            "BSD Name = en7",
        ] {
            assert!(got.contains(want), "{want}\n{got}");
        }
        for secret in ["Jane", "HT7A", "a23b", "Keyboard", "3034", "Serial"] {
            assert!(!got.contains(secret), "{secret}\n{got}");
        }
        // Without a phone list every non-Apple device is shown, still reduced.
        let all = reduce_ioreg(IOREG, None);
        assert!(all.contains("idVendor = 3034") && !all.contains("1452"));
        assert!(!all.contains("Backup"), "{all}");
        assert_eq!(reduce_ioreg("garbage\n\"x\" = 1\n+-o", None), "");
    }

    #[test]
    fn values_of_an_unexpected_shape_are_dropped() {
        assert_eq!(allowed("BSD Name", "\"disk2\""), None);
        assert_eq!(allowed("IOClass", "\"Jane Doe's driver\""), None);
        assert_eq!(allowed("idVendor", "<0123>"), None);
        assert_eq!(allowed("USB Serial Number", "\"12\""), None);
    }

    #[test]
    fn the_service_order_shows_kinds_not_names() {
        let got = service_order(
            "An asterisk (*) denotes that a network service is disabled.\n\
             (1) USB Android Tethering\n(Hardware Port: Ethernet, Device: feth7070)\n\n\
             (2) Jane's desk\n(Hardware Port: USB 10/100/1000 LAN, Device: en5)\n\n\
             (3) Wi-Fi\n(Hardware Port: Wi-Fi, Device: en0)\n\n\
             (*) ACME VPN\n(Hardware Port: com.acme.vpn, Device: )\n",
        );
        assert_eq!(
            got,
            "1. USB Android Tethering [feth7070]\n2. Ethernet-like [en5]\n3. Wi-Fi [en0]\n\
             4. other (VPN or virtual) [-], disabled\n"
        );
    }

    #[test]
    fn a_log_tail_is_the_last_whole_lines() {
        let path = std::env::temp_dir().join(format!("uat-diagnose-tail-{}", std::process::id()));
        let body: String = (0..9000).map(|i| format!("line {i} phone\n")).collect();
        std::fs::write(&path, body).unwrap();
        let got = tail(path.to_str().unwrap()).unwrap();
        let _ = std::fs::remove_file(&path);
        assert_eq!(got.len(), LOG_LINES);
        assert_eq!(got[LOG_LINES - 1], "line 8999 phone");
    }

    #[test]
    fn a_launchd_pid_is_read() {
        let print = "x = {\n\tstate = running\n\tpid = 42\n}";
        assert_eq!(launchd_pid(print), Some(42));
        assert_eq!(launchd_pid("state = not running"), None);
    }

    #[test]
    fn a_failing_or_missing_program_gives_nothing() {
        assert_eq!(output("/bin/echo", &["hi"]).as_deref(), Some("hi\n"));
        assert_eq!(output("/bin/sh", &["-c", "exit 1"]), None);
        assert_eq!(output("/nonexistent", &[]), None);
    }
}
