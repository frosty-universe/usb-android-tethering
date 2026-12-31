//! Registers the virtual NIC as a real macOS network service ("USB Android Tethering"),
//! exactly like one added in System Settings → Network. macOS itself then runs DHCP on it,
//! installs routes and DNS, and ranks it by service order — so every app and VPN client that
//! uses the standard SystemConfiguration APIs sees an ordinary wired Ethernet network.
//!
//! A foreground run removes the service on exit (or the crash guard or next start does). The
//! installed background service keeps it until `uninstall`, like a USB Ethernet adapter's.

use anyhow::{Context, Result, bail};
use std::io::{Read, Write};
use std::net::Ipv4Addr;
use std::process::{Command, Output, Stdio};
use std::sync::mpsc;
use std::time::{Duration, Instant};

/// Fixed ID so a leftover service is always recognisable as ours.
pub const SERVICE_ID: &str = "0A5B7E7E-7E7E-4A4A-8D8D-0000000A7070";
pub const SERVICE_NAME: &str = "USB Android Tethering";
const RETRY_DELAY: Duration = Duration::from_millis(300);
const ATTEMPTS: u32 = 3;
/// A preference change may wait on another writer's lock; a store read is polled and must not.
const PREFS_TIMEOUT: Duration = Duration::from_secs(20);
const STORE_TIMEOUT: Duration = Duration::from_secs(5);
/// scutil reads lines into a 2 KiB buffer and caps a command's arguments at about 100.
const MAX_ORDER_LINE: usize = 2000;
const MAX_ORDER_IDS: usize = 90;

/// scutil reports failures on stdout and still exits 0, so its own wording is what we check.
/// "No such key" is deliberately absent: it is the expected answer when removing a link that
/// is already gone.
const FAILURES: [&str; 4] = [
    "preference changes abandoned",
    "Invalid argument",
    ": unknown,",
    "too many arguments",
];

/// A failed `commit` or `apply` prints only the error string, so these must be a whole line:
/// inside a dumped dictionary the same words follow a `key : `.
const FAILURE_LINES: [&str; 7] = [
    "Permission denied",
    "Failed!",
    "Lock already held",
    "Write attempted on stale version of object",
    "Preference session not active",
    "Configuration daemon session not active",
    "Configuration daemon not (no longer) available",
];

fn check(text: &str) -> Result<()> {
    let found = FAILURES.iter().find(|f| text.contains(**f)).or_else(|| {
        FAILURE_LINES
            .iter()
            .find(|f| text.lines().any(|l| l.trim() == **f))
    });
    if let Some(f) = found {
        bail!("scutil: {f}: {}", text.trim());
    }
    Ok(())
}

/// Reads a pipe to its end on a thread, so the caller can stop waiting for it.
fn drain(pipe: Option<impl Read + Send + 'static>) -> mpsc::Receiver<Vec<u8>> {
    let (tx, rx) = mpsc::channel();
    std::thread::spawn(move || {
        let mut buf = Vec::new();
        if let Some(mut p) = pipe {
            let _ = p.read_to_end(&mut buf);
        }
        let _ = tx.send(buf);
    });
    rx
}

/// Like `Command::output` with `input` on stdin, but killed if not finished within `limit`:
/// the callers run on the supervision loop, which must never block for good.
pub(crate) fn output_within(cmd: &mut Command, input: &[u8], limit: Duration) -> Result<Output> {
    let deadline = Instant::now() + limit;
    let mut child = cmd
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .context("start")?;
    let stdout = drain(child.stdout.take());
    let stderr = drain(child.stderr.take());
    let sent = match child.stdin.take() {
        Some(mut s) => s.write_all(input),
        None => Ok(()),
    };
    let left = || deadline.saturating_duration_since(Instant::now());
    let finished = (|| {
        let out = stdout.recv_timeout(left()).ok()?;
        let err = stderr.recv_timeout(left()).ok()?;
        loop {
            if let Some(status) = child.try_wait().ok()? {
                return Some((status, out, err));
            }
            if left().is_zero() {
                return None;
            }
            std::thread::sleep(Duration::from_millis(2));
        }
    })();
    let Some((status, stdout, stderr)) = finished else {
        let _ = child.kill();
        // Reaped elsewhere: a child stuck in the kernel ignores the kill until it gets out.
        std::thread::spawn(move || child.wait());
        bail!("no answer within {limit:?}");
    };
    sent.context("send commands")?;
    Ok(Output {
        status,
        stdout,
        stderr,
    })
}

fn scutil(args: &[&str], script: &str, limit: Duration) -> Result<String> {
    let mut input = String::with_capacity(script.len() + 8);
    input.push_str(script);
    if !input.ends_with('\n') {
        input.push('\n');
    }
    input.push_str("quit\n");
    let out = output_within(
        Command::new("/usr/sbin/scutil").args(args),
        input.as_bytes(),
        limit,
    )
    .context("run scutil (needed to change macOS network settings)")?;
    let stdout = String::from_utf8_lossy(&out.stdout).into_owned();
    let stderr = String::from_utf8_lossy(&out.stderr);
    check(&format!("{stdout}{stderr}"))?;
    anyhow::ensure!(out.status.success(), "scutil exited with {}", out.status);
    Ok(stdout)
}

fn prefs(script: &str) -> Result<String> {
    scutil(&["--prefs"], script, PREFS_TIMEOUT)
}

/// IDs listed under a `list <dir>` path, with `prefix` removed and any deeper path dropped.
fn list_ids(text: &str, prefix: &str) -> Vec<String> {
    text.lines()
        .filter_map(|l| l.split_once("= ").map(|(_, p)| p.trim()))
        .filter_map(|p| p.strip_prefix(prefix))
        .filter(|id| !id.is_empty() && !id.contains('/'))
        .map(str::to_string)
        .collect()
}

fn sets() -> Result<Vec<String>> {
    Ok(list_ids(&prefs("list /Sets\n")?, "/Sets/")
        .into_iter()
        .map(|s| format!("/Sets/{s}"))
        .collect())
}

fn service_ids() -> Result<Vec<String>> {
    Ok(list_ids(
        &prefs("list /NetworkServices\n")?,
        "/NetworkServices/",
    ))
}

fn current_set() -> Result<String> {
    prefs("get /\nd.show\n")?
        .lines()
        .find_map(|l| {
            l.trim()
                .strip_prefix("CurrentSet : ")
                .map(|s| s.trim().to_string())
        })
        .context(
            "macOS has no current network location; open System Settings → Network and try again",
        )
}

/// Set paths and interface names are pasted into scutil commands, so anything unexpected is
/// refused rather than escaped: macOS only ever produces `/Sets/<uuid>` and `feth<digits>`.
fn checked_set(path: &str) -> Result<&str> {
    if path.starts_with("/Sets/")
        && path
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'/' | b'-' | b'_'))
    {
        Ok(path)
    } else {
        bail!("unexpected network location path from macOS: {path:?}")
    }
}

fn checked_ifname(ifname: &str) -> Result<&str> {
    if !ifname.is_empty() && ifname.bytes().all(|b| b.is_ascii_alphanumeric()) {
        Ok(ifname)
    } else {
        bail!("unexpected interface name: {ifname:?}")
    }
}

/// scutil only treats `"` and `\` specially inside a quoted value.
fn quote(s: &str) -> String {
    let mut out = String::with_capacity(s.len() + 2);
    out.push('"');
    for c in s.chars() {
        if c == '"' || c == '\\' {
            out.push('\\');
        }
        out.push(c);
    }
    out.push('"');
    out
}

/// IDs made only of these need no quoting and survive the `d.show` round trip unchanged.
fn valid_order_id(id: &str) -> bool {
    !id.is_empty()
        && id
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'.'))
}

/// The ServiceOrder in a `d.show` dump, or `None` if any entry could not be written back
/// verbatim: rewriting a partial list would drop the user's own services from it.
fn parse_service_order(text: &str) -> Option<Vec<String>> {
    let mut lines = text.lines().map(str::trim_start);
    let Some(head) = lines.find(|l| l.starts_with("ServiceOrder :")) else {
        return Some(Vec::new());
    };
    if !head.trim_end().ends_with("<array> {") {
        return None;
    }
    let mut out = Vec::new();
    for l in lines {
        if l.trim_end() == "}" {
            return Some(out);
        }
        let (index, id) = l.split_once(" : ")?;
        if index.parse() != Ok(out.len()) || !valid_order_id(id) {
            return None;
        }
        out.push(id.to_string());
    }
    None
}

fn service_order(set: &str) -> Result<Option<Vec<String>>> {
    let set = checked_set(set)?;
    Ok(parse_service_order(&prefs(&format!(
        "get {set}/Network/Global/IPv4\nd.show\n"
    ))?))
}

/// Script fragment that rewrites a set's ServiceOrder, keeping the dict's other keys.
/// `None` if the list is too long for scutil, which would truncate it.
fn set_order_script(set: &str, order: &[String]) -> Option<String> {
    let path = format!("{set}/Network/Global/IPv4");
    let change = if order.is_empty() {
        "d.remove ServiceOrder".to_string()
    } else {
        format!("d.add ServiceOrder * {}", order.join(" "))
    };
    (order.len() <= MAX_ORDER_IDS && change.len() <= MAX_ORDER_LINE)
        .then(|| format!("d.init\nget {path}\n{change}\nset {path}\n"))
}

/// The order change that goes with adding the service; `None` if the order can't be rewritten.
fn add_to_order(set: &str, current: Option<Vec<String>>, first: bool) -> Option<String> {
    let mut order = current?;
    order.retain(|s| s != SERVICE_ID);
    if first {
        order.insert(0, SERVICE_ID.into());
    } else if order.is_empty() {
        // Listing only ourselves would rank us above every unlisted network.
        return Some(String::new());
    } else {
        order.push(SERVICE_ID.into());
    }
    set_order_script(set, &order)
}

fn install_script(ifname: &str, set: &str, order_change: &str) -> String {
    let (id, name) = (SERVICE_ID, quote(SERVICE_NAME));
    format!(
        "d.init\n\
         d.add UserDefinedName {name}\n\
         set /NetworkServices/{id}\n\
         d.init\n\
         d.add DeviceName {}\n\
         d.add Hardware Ethernet\n\
         d.add Type Ethernet\n\
         d.add UserDefinedName {name}\n\
         set /NetworkServices/{id}/Interface\n\
         d.init\n\
         d.add ConfigMethod DHCP\n\
         set /NetworkServices/{id}/IPv4\n\
         d.init\n\
         d.add FTPPassive # 1\n\
         set /NetworkServices/{id}/Proxies\n\
         {}",
        quote(ifname),
        link_script(set, order_change),
    )
}

/// Adds the defined service to a network location and commits.
fn link_script(set: &str, order_change: &str) -> String {
    let id = SERVICE_ID;
    format!("set {set}/Network/Service/{id} /NetworkServices/{id}\n{order_change}commit\napply\n")
}

/// Whether the service is in the preferences. An `Err` means scutil could not say, which
/// callers must not read as "missing": re-creating a live service would drop the connection.
pub fn exists() -> Result<bool> {
    Ok(service_ids()?.iter().any(|id| id == SERVICE_ID))
}

/// Whether the current network location includes the service: macOS configures no others.
fn linked() -> Result<bool> {
    let current = current_set()?;
    let prefix = format!("{}/Network/Service/", checked_set(&current)?);
    let listed = prefs(&format!("list {current}/Network/Service\n"))?;
    Ok(list_ids(&listed, &prefix).iter().any(|id| id == SERVICE_ID))
}

/// Whether macOS can use the service right now. An `Err` means scutil could not say.
pub fn configured() -> Result<bool> {
    Ok(exists()? && linked()?)
}

/// The current location and the order change that goes with putting the service in it.
fn placement(first: bool) -> Result<(String, String)> {
    let current = current_set()?;
    let set = checked_set(&current)?;
    let order_change = add_to_order(set, service_order(set)?, first).unwrap_or_else(|| {
        log::warn!("leaving the network service order unchanged: it cannot be rewritten safely");
        String::new()
    });
    Ok((current, order_change))
}

fn install_once(ifname: &str, first: bool) -> Result<()> {
    let (set, order_change) = placement(first)?;
    prefs(&install_script(ifname, &set, &order_change))?;
    Ok(())
}

/// Creates the service if it is missing, and adds it to the current location if only that
/// is missing (the user switched or made a location since it was created).
pub fn ensure(ifname: &str, first: bool) -> Result<()> {
    if !retry(RETRY_DELAY, exists)? {
        return install(ifname, first);
    }
    retry(RETRY_DELAY, || {
        if !linked()? {
            let (set, order_change) = placement(first)?;
            prefs(&link_script(&set, &order_change))?;
            anyhow::ensure!(linked()?, "the service was not listed after the commit");
        }
        Ok(())
    })
    .context("could not add the network service to this network location")
}

/// Runs `op` until it succeeds, a few times: a commit fails if System Settings (or the crash
/// guard) changed the preferences concurrently, and scutil can fail transiently.
fn retry<T>(pause: Duration, mut op: impl FnMut() -> Result<T>) -> Result<T> {
    let mut attempt = 1;
    loop {
        match op() {
            Err(_) if attempt < ATTEMPTS => std::thread::sleep(pause),
            done => return done,
        }
        attempt += 1;
    }
}

/// Creates the service for `ifname`. `first` puts it at the top of the service order so
/// macOS (and VPN clients) prefer it over Wi-Fi.
pub fn install(ifname: &str, first: bool) -> Result<()> {
    let ifname = checked_ifname(ifname)?;
    if retry(RETRY_DELAY, exists)? {
        remove().context("remove the previous network service first")?;
    }
    retry(RETRY_DELAY, || {
        install_once(ifname, first)?;
        anyhow::ensure!(exists()?, "the service was not listed after the commit");
        Ok(())
    })
    .context("could not add the network service; open System Settings → Network, then try again")
}

fn remove_once() -> Result<()> {
    let mut script = String::new();
    for set in sets()? {
        let set = checked_set(&set)?;
        // Reordering is best effort: a stale ID left in the order is ignored by macOS.
        if let Ok(Some(order)) = service_order(set)
            && order.iter().any(|s| s == SERVICE_ID)
        {
            let rest: Vec<String> = order.into_iter().filter(|s| s != SERVICE_ID).collect();
            script += &set_order_script(set, &rest).unwrap_or_default();
        }
        script += &format!("remove {set}/Network/Service/{SERVICE_ID}\n");
    }
    script += &format!("remove /NetworkServices/{SERVICE_ID}\ncommit\napply\n");
    prefs(&script)?;
    Ok(())
}

/// Removes the service from every network location. Returns true if it existed.
pub fn remove() -> Result<bool> {
    if !retry(RETRY_DELAY, exists)? {
        return Ok(false);
    }
    retry(RETRY_DELAY, || {
        remove_once()?;
        anyhow::ensure!(!exists()?, "the service is still listed after the commit");
        Ok(true)
    })
    .with_context(|| {
        format!(
            "could not remove the network service; close System Settings → Network and retry, \
             or run `sudo {} cleanup`",
            crate::program()
        )
    })
}

fn store_get(key: &str) -> Result<String> {
    scutil(&[], &format!("show {key}\n"), STORE_TIMEOUT)
}

/// First IPv4 address under `key` in a `d.show` dump: either a scalar (`Router : 1.2.3.4`)
/// or the first entry of an array (`Addresses : <array> { 0 : 1.2.3.4 }`).
fn first_addr(text: &str, key: &str) -> Option<Ipv4Addr> {
    let mut lines = text.lines().map(str::trim);
    while let Some(l) = lines.next() {
        let Some(v) = l.strip_prefix(key).and_then(|r| r.strip_prefix(" : ")) else {
            continue;
        };
        if v.starts_with('<') {
            // Array: the entries that follow are "0 : a.b.c.d". Stop at the closing brace so a
            // later key (e.g. Router) can never be mistaken for an address.
            return lines
                .take_while(|l| !l.starts_with('}'))
                .filter_map(|l| l.split_once(" : "))
                .filter(|(k, _)| k.chars().all(|c| c.is_ascii_digit()))
                .find_map(|(_, a)| a.trim().parse().ok());
        }
        if let Ok(a) = v.parse() {
            return Some(a);
        }
    }
    None
}

/// Server addresses from a `d.show` dump of a DNS dictionary.
fn parse_dns(text: &str) -> Vec<Ipv4Addr> {
    let mut lines = text.lines().map(str::trim);
    if !lines.any(|l| l.starts_with("ServerAddresses")) {
        return Vec::new();
    }
    lines
        .take_while(|l| !l.starts_with('}'))
        .filter_map(|l| l.split_once(" : "))
        .filter(|(k, _)| k.chars().all(|c| c.is_ascii_digit()))
        .filter_map(|(_, a)| a.trim().parse().ok())
        .collect()
}

pub struct Info {
    pub ip: Ipv4Addr,
    pub router: Option<Ipv4Addr>,
    pub dns: Vec<Ipv4Addr>,
}

/// Splits the output of two `show` commands after the first answer: scutil closes a
/// dictionary with an unindented `}`, and a missing key is a single line.
fn split_answers(text: &str) -> (&str, &str) {
    let mut end = 0;
    for l in text.split_inclusive('\n') {
        end += l.len();
        if l.trim_end() == "}" || l.trim() == "No such key" {
            break;
        }
    }
    text.split_at(end)
}

fn parse_info(text: &str) -> Option<Info> {
    let (v4, dns) = split_answers(text);
    let ip = first_addr(v4, "Addresses")?;
    // 169.254/16 means DHCP failed and macOS self-assigned an address: not usable.
    if ip.is_link_local() {
        return None;
    }
    Some(Info {
        ip,
        router: first_addr(v4, "Router"),
        dns: parse_dns(dns),
    })
}

/// Address macOS configured on the service, once DHCP has completed (`None` while there is
/// no address or only a self-assigned link-local one). An `Err` means scutil could not say,
/// which is no reason to restart DHCP on a link that may be fine.
pub fn info() -> Result<Option<Info>> {
    // One scutil run for both keys: this is polled while the link comes up.
    Ok(parse_info(&store_get(&format!(
        "State:/Network/Service/{SERVICE_ID}/IPv4\nshow State:/Network/Service/{SERVICE_ID}/DNS"
    ))?))
}

/// Current primary interface according to configd (what VPN clients follow).
pub fn primary_interface() -> Option<String> {
    store_get("State:/Network/Global/IPv4")
        .ok()?
        .lines()
        .find_map(|l| {
            l.trim()
                .strip_prefix("PrimaryInterface : ")
                .map(|s| s.trim().to_string())
        })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn ip(a: u8, b: u8, c: u8, d: u8) -> Ipv4Addr {
        Ipv4Addr::new(a, b, c, d)
    }

    #[test]
    fn parses_scutil_arrays() {
        let t = "<dictionary> {\n  Addresses : <array> {\n    0 : 192.168.211.47\n  }\n  Router : 192.168.211.44\n}\n";
        assert_eq!(first_addr(t, "Addresses"), Some(ip(192, 168, 211, 47)));
        assert_eq!(first_addr(t, "Router"), Some(ip(192, 168, 211, 44)));
        assert_eq!(first_addr(t, "Missing"), None);
    }

    #[test]
    fn first_addr_does_not_leak_a_later_key() {
        // An empty array must not hand back the Router that follows it.
        let t = "<dictionary> {\n  Addresses : <array> {\n  }\n  Router : 10.0.0.1\n}\n";
        assert_eq!(first_addr(t, "Addresses"), None);
        // A non-address entry inside the array is skipped, the next real one is used.
        let t =
            "<dictionary> {\n  Addresses : <array> {\n    0 : garbage\n    1 : 10.0.0.2\n  }\n}\n";
        assert_eq!(first_addr(t, "Addresses"), Some(ip(10, 0, 0, 2)));
    }

    #[test]
    fn link_local_is_not_an_address() {
        // What macOS publishes when DHCP fails; `info()` must treat it as "not ready".
        let t = "<dictionary> {\n  Addresses : <array> {\n    0 : 169.254.217.186\n  }\n}\n";
        assert!(first_addr(t, "Addresses").unwrap().is_link_local());
    }

    #[test]
    fn parses_dns_servers() {
        let t = "<dictionary> {\n  DomainName : lan\n  ServerAddresses : <array> {\n    0 : 1.1.1.1\n    1 : 8.8.8.8\n  }\n  SearchDomains : <array> {\n    0 : 9.9.9.9\n  }\n}\n";
        assert_eq!(parse_dns(t), vec![ip(1, 1, 1, 1), ip(8, 8, 8, 8)]);
        assert!(parse_dns("<dictionary> {\n}\n").is_empty());
        assert!(parse_dns("").is_empty());
    }

    #[test]
    fn parses_service_order() {
        let t = "<dictionary> {\n  ServiceOrder : <array> {\n    0 : A\n    1 : com.example.vpn\n  }\n  Other : 1\n}\n";
        assert_eq!(parse_service_order(t).unwrap(), ["A", "com.example.vpn"]);
        let empty = "<dictionary> {\n  ServiceOrder : <array> {\n  }\n}\n";
        assert!(parse_service_order(empty).unwrap().is_empty());
        assert!(parse_service_order("").unwrap().is_empty());
    }

    #[test]
    fn an_order_that_cannot_be_reproduced_is_never_rewritten() {
        for entries in [
            "    0 : A\n    1 : has space\n",
            "    0 : A\n    1 : x\"; remove /Sets\n",
            "    0 : A\n    1 : \n",
            "    0 : A\n    1 : B \n",
            "    0 : A\nsplit value\n",
            "    0 : A\n    2 : C\n",
        ] {
            let t = format!("<dictionary> {{\n  ServiceOrder : <array> {{\n{entries}  }}\n}}\n");
            assert_eq!(parse_service_order(&t), None, "{entries:?}");
        }
        // Truncated output, and a value that is not an array.
        assert_eq!(
            parse_service_order("  ServiceOrder : <array> {\n    0 : A\n"),
            None
        );
        assert_eq!(parse_service_order("  ServiceOrder : A\n"), None);
        assert_eq!(add_to_order("/Sets/X", None, true), None);
    }

    #[test]
    fn an_empty_order_removes_the_key() {
        let s = set_order_script("/Sets/X", &[]).unwrap();
        assert!(s.contains("\nd.remove ServiceOrder\n"), "{s}");
        assert!(!s.contains("d.add"), "{s}");
    }

    #[test]
    fn an_order_too_long_for_scutil_is_left_alone() {
        let uuids: Vec<String> = vec![SERVICE_ID.into(); 60];
        assert_eq!(set_order_script("/Sets/X", &uuids), None);
        let short: Vec<String> = vec!["0".into(); MAX_ORDER_IDS + 1];
        assert_eq!(set_order_script("/Sets/X", &short), None);
    }

    #[test]
    fn a_fallback_service_never_jumps_an_unlisted_network() {
        let none = add_to_order("/Sets/X", Some(Vec::new()), false);
        assert_eq!(none.as_deref(), Some(""));
        let s = add_to_order("/Sets/X", Some(vec![SERVICE_ID.into(), "A".into()]), false).unwrap();
        assert!(s.contains(&format!("* A {SERVICE_ID}\n")), "{s}");
    }

    #[test]
    fn parses_listed_paths() {
        let t = "  path [0] = /NetworkServices/AAA\n  path [1] = /NetworkServices/BBB\n";
        assert_eq!(list_ids(t, "/NetworkServices/"), vec!["AAA", "BBB"]);
        // Deeper paths and other prefixes are ignored.
        let t = "path [0] = /Sets/XYZ\npath [1] = /Sets/XYZ/Network/Service/A\n";
        assert_eq!(list_ids(t, "/Sets/"), vec!["XYZ"]);
    }

    #[test]
    fn order_script_keeps_other_keys() {
        let s = set_order_script("/Sets/X", &["A".into(), "B".into()]).unwrap();
        assert_eq!(
            s,
            "d.init\nget /Sets/X/Network/Global/IPv4\nd.add ServiceOrder * A B\nset /Sets/X/Network/Global/IPv4\n"
        );
    }

    #[test]
    fn install_script_quotes_values_and_orders_the_service() {
        let order = add_to_order("/Sets/X", Some(vec!["A".into()]), true).unwrap();
        let s = install_script("feth7070", "/Sets/X", &order);
        assert!(s.contains("d.add DeviceName \"feth7070\"\n"));
        assert!(s.contains(&format!("d.add UserDefinedName \"{SERVICE_NAME}\"\n")));
        assert!(s.contains(&format!(
            "set /Sets/X/Network/Service/{SERVICE_ID} /NetworkServices/{SERVICE_ID}\n"
        )));
        assert!(s.contains(&format!("d.add ServiceOrder * {SERVICE_ID} A\n")));
        assert!(s.ends_with("commit\napply\n"));
    }

    #[test]
    fn quotes_are_escaped_for_scutil() {
        assert_eq!(quote("plain"), "\"plain\"");
        assert_eq!(quote("a\"b"), "\"a\\\"b\"");
        assert_eq!(quote("a\\b"), "\"a\\\\b\"");
    }

    #[test]
    fn rejects_values_that_would_split_a_scutil_command() {
        for bad in [
            "feth 7070",
            "feth7070\nset /x",
            "feth7070\"",
            "",
            "/Sets/X/../Y",
        ] {
            assert!(checked_ifname(bad).is_err(), "accepted ifname {bad:?}");
        }
        assert_eq!(checked_ifname("feth7070").unwrap(), "feth7070");
        for bad in [
            "/Sets/X Y",
            "/Sets/X\nremove /NetworkServices/X",
            "/NetworkServices/X",
            "/Sets/../../etc",
            "",
        ] {
            assert!(checked_set(bad).is_err(), "accepted set path {bad:?}");
        }
        assert_eq!(
            checked_set("/Sets/6B650309-2EDD-491A-B9D5-EA2AD9719E6D").unwrap(),
            "/Sets/6B650309-2EDD-491A-B9D5-EA2AD9719E6D"
        );
    }

    #[test]
    fn recognises_scutil_failures() {
        for bad in [
            "Invalid argument\npreference changes abandoned\n",
            "d.add: too many arguments\n",
            "bogus: unknown, type \"help\" for command info\n",
            "preference changes abandoned\n",
        ] {
            assert!(check(bad).is_err(), "missed failure in {bad:?}");
        }
        // What a failed commit or apply prints: the bare error string.
        for bad in [
            "Permission denied\n",
            "  Write attempted on stale version of object\n",
        ] {
            assert!(check(bad).is_err(), "missed failure in {bad:?}");
        }
        check("<dictionary> {\n  UserDefinedName : Permission denied\n}\n").unwrap();
        // The expected answer when removing a link that is already gone is not a failure.
        check("  No such key\n<dictionary> {\n}\n").unwrap();
        check("<dictionary> {\n  CurrentSet : /Sets/X\n}\n").unwrap();
    }

    #[test]
    fn one_transient_failure_does_not_end_the_retries() {
        let mut calls = 0;
        let r = retry(Duration::ZERO, || {
            calls += 1;
            anyhow::ensure!(calls > 1, "scutil hiccup");
            Ok(calls)
        });
        assert_eq!(r.unwrap(), 2);
        let mut calls = 0;
        let r: Result<()> = retry(Duration::ZERO, || {
            calls += 1;
            bail!("down")
        });
        assert!(r.is_err());
        assert_eq!(calls, ATTEMPTS);
    }

    #[test]
    fn a_hung_command_is_abandoned() {
        // `; true` keeps a grandchild holding the pipes after the shell is killed.
        let started = Instant::now();
        let r = output_within(
            Command::new("/bin/sh").args(["-c", "sleep 5; true"]),
            b"",
            Duration::from_millis(200),
        );
        assert!(r.is_err());
        assert!(started.elapsed() < Duration::from_secs(3));
        let out = output_within(&mut Command::new("/bin/cat"), b"hi", PREFS_TIMEOUT).unwrap();
        assert_eq!(out.stdout, b"hi");
        assert!(out.status.success());
    }

    #[test]
    fn one_run_answers_for_address_and_dns() {
        let v4 = "<dictionary> {\n  Addresses : <array> {\n    0 : 192.168.1.2\n  }\n  Router : 192.168.1.1\n}\n";
        let dns = "<dictionary> {\n  ServerAddresses : <array> {\n    0 : fe80::1\n    1 : 1.1.1.1\n  }\n}\n";
        let i = parse_info(&format!("{v4}{dns}")).unwrap();
        assert_eq!(i.ip, ip(192, 168, 1, 2));
        assert_eq!(i.router, Some(ip(192, 168, 1, 1)));
        assert_eq!(i.dns, vec![ip(1, 1, 1, 1)]);
        let i = parse_info(&format!("{v4}  No such key\n")).unwrap();
        assert!(i.dns.is_empty());
        // Without an address, nothing of the DNS answer may be taken for one.
        let stray = "<dictionary> {\n  Addresses : <array> {\n    0 : 10.0.0.9\n  }\n}\n";
        assert!(parse_info(&format!("  No such key\n{stray}")).is_none());
    }

    // The tests below edit this Mac's real network preferences.
    static PREFS: std::sync::Mutex<()> = std::sync::Mutex::new(());
    const HOST: &str = "feth7070";

    /// Service names as System Settings ranks them.
    fn listed() -> Vec<String> {
        let out = Command::new("/usr/sbin/networksetup")
            .arg("-listnetworkserviceorder")
            .output()
            .unwrap();
        assert!(out.status.success(), "{out:?}");
        String::from_utf8_lossy(&out.stdout)
            .lines()
            .filter(|l| l.starts_with('(') && !l.starts_with("(Hardware Port:"))
            .filter_map(|l| l.split_once(") ").map(|(_, name)| name.to_string()))
            .collect()
    }

    fn others() -> Vec<String> {
        let mut names = listed();
        names.retain(|n| n != SERVICE_NAME);
        names
    }

    fn raw_order() -> Option<Vec<String>> {
        service_order(&current_set().unwrap()).unwrap()
    }

    fn ifconfig(action: &str) -> bool {
        Command::new("/sbin/ifconfig")
            .args([HOST, action])
            .status()
            .is_ok_and(|s| s.success())
    }

    /// Removes what a test added, also when it fails.
    struct Restore {
        names: Vec<String>,
        order: Option<Vec<String>>,
        made_interface: bool,
        _lock: std::sync::MutexGuard<'static, ()>,
    }

    impl Restore {
        fn new() -> Self {
            let lock = PREFS.lock().unwrap_or_else(|e| e.into_inner());
            // Never delete a service that was here before the test.
            assert!(!exists().unwrap(), "run `cleanup` or `uninstall` first");
            let (names, order) = (listed(), raw_order());
            assert!(!names.is_empty(), "networksetup listed no services");
            Self {
                names,
                order,
                made_interface: ifconfig("create"),
                _lock: lock,
            }
        }

        /// Ours is listed once and the user's services keep their order.
        fn check_installed(&self) -> Vec<String> {
            assert!(exists().unwrap());
            let names = listed();
            assert_eq!(others(), self.names);
            assert_eq!(names.len(), self.names.len() + 1, "{names:?}");
            names
        }
    }

    impl Drop for Restore {
        fn drop(&mut self) {
            if let Err(e) = remove() {
                eprintln!("could not restore the network preferences: {e:#}");
            }
            if self.made_interface {
                ifconfig("destroy");
            }
        }
    }

    #[test]
    #[ignore = "needs root on macOS"]
    fn macos_install_as_primary_goes_first() {
        let before = Restore::new();
        install(HOST, true).unwrap();
        assert_eq!(before.check_installed()[0], SERVICE_NAME);
    }

    #[test]
    #[ignore = "needs root on macOS"]
    fn macos_install_as_fallback_goes_last() {
        let before = Restore::new();
        install(HOST, false).unwrap();
        let names = before.check_installed();
        assert_eq!(names.last().map(String::as_str), Some(SERVICE_NAME));
    }

    #[test]
    #[ignore = "needs root on macOS"]
    fn macos_reinstall_then_remove_restores_the_order() {
        let before = Restore::new();
        install(HOST, true).unwrap();
        install(HOST, true).unwrap();
        assert_eq!(before.check_installed()[0], SERVICE_NAME);
        assert!(remove().unwrap());
        assert_eq!(listed(), before.names);
        assert_eq!(raw_order(), before.order);
        assert!(!remove().unwrap());
    }

    #[test]
    #[ignore = "needs root on macOS"]
    fn macos_ensure_restores_a_service_missing_from_the_location() {
        let before = Restore::new();
        install(HOST, true).unwrap();
        // As after switching to a location made without it.
        let set = current_set().unwrap();
        prefs(&format!(
            "remove {set}/Network/Service/{SERVICE_ID}\ncommit\napply\n"
        ))
        .unwrap();
        assert!(exists().unwrap() && !configured().unwrap());
        ensure(HOST, true).unwrap();
        assert!(configured().unwrap());
        assert_eq!(before.check_installed()[0], SERVICE_NAME);
    }

    #[test]
    #[ignore = "needs root on macOS"]
    fn macos_service_without_an_address_has_no_info() {
        let _restore = Restore::new();
        // The link stays down, so DHCP never runs.
        install(HOST, true).unwrap();
        assert!(info().unwrap().is_none());
    }

    #[test]
    #[ignore = "needs root on macOS"]
    fn macos_reports_a_primary_interface() {
        let _lock = PREFS.lock().unwrap_or_else(|e| e.into_inner());
        // A CI machine is online, so `None` would mean the store output was not understood.
        assert!(primary_interface().is_some());
    }
}
