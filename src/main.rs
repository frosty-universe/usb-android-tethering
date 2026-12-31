//! usb-android-tethering: Android USB tethering for macOS, entirely in userspace.
//!
//! The phone's RNDIS function is driven over libusb and presented to macOS as an ordinary
//! Ethernet interface (a `feth` pair) with its own network service, "USB Android Tethering",
//! so macOS, apps and VPN clients treat it like a wired network. A foreground
//! run removes both on exit; the installed background service keeps its network service, like
//! a USB Ethernet adapter's. A crash guard cleans up if the process dies.

mod adb;
mod dhcp;
mod diagnose;
mod feth;
mod guard;
mod launchd;
mod logging;
mod ncm;
mod net;
mod netservice;
mod rndis;
#[cfg(test)]
mod sim;
mod state;
mod tether;
mod usbio;
mod usbnet;

use clap::{Args, CommandFactory, Parser, Subcommand};
use log::{error, info, warn};
use serde_json::json;
use std::io::Write;
use std::path::PathBuf;
use std::process::ExitCode;
use std::sync::atomic::Ordering;
use std::time::Duration;

#[derive(Parser)]
#[command(
    name = "usb-android-tethering",
    version,
    about = "Android USB tethering for macOS — no kernel extension, works with VPNs",
    long_about = "Android USB tethering for macOS — no kernel extension, works with VPNs.\n\n\
        Plug in the phone, turn on USB tethering on it, and run:\n\n    \
        sudo usb-android-tethering\n\n\
        or install it once so it runs automatically in the background:\n\n    \
        sudo usb-android-tethering install",
    after_help = "Run without a command to connect now and keep reconnecting (same as `run`).\n\n\
        Exit status:\n  \
        0    success, or stopped with Ctrl+C (`status` also when nothing is running)\n  \
        1    failed; the message says why (`run --once` and `probe`: no working link)\n  \
        2    invalid command line, or the --log-file cannot be opened\n  \
        130  forced to quit by a second Ctrl+C\n\n\
        Not connecting? Start with `usb-android-tethering status`.\n\
        Reporting a problem? Run `usb-android-tethering diagnose` and paste its output."
)]
struct Cli {
    #[command(subcommand)]
    cmd: Option<Cmd>,

    /// More detail: -v debug, -vv trace (per-packet)
    #[arg(short, long, action = clap::ArgAction::Count, global = true)]
    verbose: u8,

    /// Only show warnings and errors
    #[arg(short, long, global = true, conflicts_with = "verbose")]
    quiet: bool,

    /// Also append logs to this file (rotated at 5 MB)
    #[arg(long, global = true, value_name = "PATH")]
    log_file: Option<PathBuf>,
}

#[derive(Args, Clone, Default)]
struct RunArgs {
    /// Exit when the phone disconnects instead of waiting for it to come back (`run` only)
    #[arg(long)]
    once: bool,
    /// Add the phone after your other networks instead of before them (used only as a fallback)
    #[arg(long)]
    no_primary: bool,
    /// Don't switch on tethering through adb when the phone has USB debugging on
    #[arg(long)]
    no_adb: bool,
}

impl RunArgs {
    fn to_args(&self) -> Vec<String> {
        [
            (self.once, "--once"),
            (self.no_primary, "--no-primary"),
            (self.no_adb, "--no-adb"),
        ]
        .iter()
        .filter(|(on, _)| *on)
        .map(|(_, f)| f.to_string())
        .collect()
    }
}

/// `println!` panics on a closed pipe, as in `status | head -1`.
macro_rules! say {
    ($($t:tt)*) => {{
        let _ = writeln!(std::io::stdout(), $($t)*);
    }};
}

/// Quotes a word so that a suggested command can be pasted into a shell.
fn quote(word: &str) -> String {
    let plain = |c: char| c.is_ascii_alphanumeric() || "-_./=:,+@%".contains(c);
    if !word.is_empty() && word.chars().all(plain) {
        word.into()
    } else {
        format!("'{}'", word.replace('\'', r"'\''"))
    }
}

/// The command as typed, so that no flag is lost when repeating it with sudo.
fn sudo_hint(argv: &[String]) -> String {
    std::iter::once("sudo".to_string())
        .chain(argv.iter().map(|a| quote(a)))
        .collect::<Vec<_>>()
        .join(" ")
}

/// The command to suggest once installed. A path may be a temporary build (`install.sh`), so
/// only a bare name, found on `PATH`, is repeated.
fn installed_program(argv0: &str) -> &str {
    if argv0.is_empty() || argv0.contains('/') {
        launchd::BIN
    } else {
        argv0
    }
}

fn argv() -> Vec<String> {
    std::env::args_os()
        .map(|a| a.to_string_lossy().into_owned())
        .collect()
}

/// This program the way it was started, for suggesting another command.
fn program() -> String {
    match argv().first() {
        Some(a) if !a.is_empty() => quote(a),
        _ => env!("CARGO_PKG_NAME").into(),
    }
}

fn report_hint(program: &str) -> String {
    format!("to report a problem, run `{program} diagnose` and paste its output")
}

/// Whether the tether described by the status file is the launchd job, not a foreground run.
fn is_service(status: &serde_json::Value, daemon: Option<u32>) -> bool {
    daemon.is_some_and(|p| status["pid"] == p)
}

/// Who is already tethering, and what to do about it.
fn running_advice(status: &serde_json::Value, service: bool, program: &str) -> String {
    let pid = &status["pid"];
    if service {
        format!(
            "the background service (pid {pid}) is already running; check it with `{program} status`. \
             To use this command instead, first remove the service with `sudo {program} uninstall`"
        )
    } else {
        format!("already running (pid {pid}); stop it with Ctrl+C in its terminal first")
    }
}

/// What `status` tells the user to do next, if anything. `phase` is the running tether's phase
/// and its age in seconds; `hinted` means the phone lines already carry their own advice.
fn next_step(
    program: &str,
    installed: bool,
    daemon_up: bool,
    phase: Option<(&str, u64)>,
    ready: bool,
    hinted: bool,
) -> Option<String> {
    if installed && !daemon_up && phase.is_none() {
        return Some(format!(
            "restart the service with `sudo {program} install`; if it stops again, see {} \
             and run `{program} diagnose`",
            launchd::LOG
        ));
    }
    if phase.is_some_and(|(p, _)| p == "online") || (hinted && !ready) {
        return None;
    }
    if !ready {
        return Some("connect the phone with a USB data cable and turn on USB tethering".into());
    }
    match phase {
        None => Some(format!("start tethering with `sudo {program}`")),
        // A new session needs a few seconds; only a stuck one calls for action.
        Some((_, age)) if age >= 30 => Some(format!(
            "unplug and replug the phone; if it stays like this, run `{program} diagnose`"
        )),
        Some(_) => None,
    }
}

#[derive(Subcommand)]
enum Cmd {
    /// Connect now and keep reconnecting; the default command (requires root)
    Run(RunArgs),
    /// Show whether the phone is connected and how traffic is flowing
    Status {
        /// Machine-readable output
        #[arg(long)]
        json: bool,
    },
    /// List attached phones and whether they can tether
    Devices {
        /// Machine-readable output
        #[arg(long)]
        json: bool,
    },
    /// Test the phone link (USB handshake + DHCP) without changing any network settings
    Probe,
    /// Install as a background service: starts at boot, connects whenever the phone tethers (requires root)
    Install(RunArgs),
    /// Remove the background service (requires root)
    Uninstall {
        /// Also delete the log files
        #[arg(long)]
        purge: bool,
    },
    /// Remove the network service and interface left behind by a crash (requires root)
    Cleanup,
    /// Print a report about this Mac and the phone that is safe to paste into a bug report
    Diagnose,
    #[command(name = "__guard", hide = true)]
    Guard { pid: u32 },
}

fn require_root(what: &str) -> bool {
    if unsafe { libc::geteuid() } == 0 {
        return true;
    }
    error!(
        "`{what}` needs administrator rights — run: {}",
        sudo_hint(&argv())
    );
    false
}

fn verbosity(quiet: bool, verbose: u8) -> i8 {
    if quiet { -1 } else { verbose.min(2) as i8 }
}

fn install_signal_handler() {
    if let Err(e) = ctrlc::set_handler(|| {
        if tether::STOP.load(Ordering::Relaxed) {
            std::process::exit(130); // second Ctrl+C: leave now
        }
        info!("stopping… (restoring network settings)");
        tether::request_stop();
    }) {
        warn!("cannot install signal handler: {e}");
    }
}

fn cmd_run(a: &RunArgs) -> bool {
    if !require_root("run") {
        return false;
    }
    if let Some(v) = state::read().filter(|v| v["pid"] != std::process::id()) {
        let service = is_service(&v, launchd::daemon_pid());
        error!("{}", running_advice(&v, service, &program()));
        return false;
    }
    // Two starts at the same moment both pass the check above. The wait covers the crash guard
    // of a previous instance still cleaning up.
    let _lock = match state::lock(Duration::from_secs(10)) {
        Ok(Some(l)) => l,
        Ok(None) => {
            error!("another instance is starting or cleaning up; try again in a moment");
            return false;
        }
        Err(e) => {
            error!("cannot take the instance lock: {e}");
            return false;
        }
    };
    install_signal_handler();
    guard::spawn();
    let opts = tether::Options {
        once: a.once,
        probe: false,
        no_primary: a.no_primary,
        no_adb: a.no_adb,
    };
    // Without `--once` only Ctrl+C or launchd ends the run, so an earlier failed session is
    // not the outcome.
    let ok = tether::run(&opts) || !a.once;
    info!("stopped; network settings restored");
    if !ok {
        info!("{}", report_hint(&program()));
    }
    ok
}

fn cmd_probe() -> bool {
    if let Some(v) = state::read() {
        let service = is_service(&v, launchd::daemon_pid());
        error!("{}", running_advice(&v, service, &program()));
        return false;
    }
    install_signal_handler();
    let ok = tether::run(&tether::Options {
        probe: true,
        once: true,
        ..Default::default()
    });
    if ok {
        info!(
            "probe OK — the phone link works. Start it with: sudo {}",
            program()
        );
    } else if !tether::STOP.load(Ordering::Relaxed) {
        info!(
            "probe failed; `{} devices` shows what is attached; {}",
            program(),
            report_hint(&program())
        );
    }
    ok
}

/// Seconds since a Unix time.
fn age(since: u64) -> u64 {
    let now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0);
    now.saturating_sub(since)
}

fn ago(secs: u64) -> String {
    let d = age(secs);
    match d {
        0..60 => format!("{d}s"),
        60..3600 => format!("{}m {}s", d / 60, d % 60),
        _ => format!("{}h {}m", d / 3600, (d % 3600) / 60),
    }
}

fn mb(v: &serde_json::Value) -> String {
    format!("{:.1} MB", v.as_u64().unwrap_or(0) as f64 / 1e6)
}

fn cmd_status(as_json: bool) -> bool {
    let st = state::read();
    let primary = netservice::primary_interface();
    let usb = usbnet::find_all();
    let devices: Vec<String> = usb
        .as_ref()
        .map(|v| v.iter().map(|f| f.describe()).collect())
        .unwrap_or_default();
    // An enumeration failure is not "no phone": say so instead of implying the cable is out.
    let usb_error = usb.as_ref().err().map(|e| format!("{e:#}"));
    let installed = launchd::is_installed();
    let daemon = launchd::daemon_pid();
    if as_json {
        say!(
            "{}",
            json!({
                "service_installed": installed,
                "daemon_pid": daemon,
                "running": st,
                "primary_interface": primary,
                "tethering_devices": devices,
                "usb_error": usb_error,
            })
        );
        return usb_error.is_none();
    }
    say!(
        "Background service: {}",
        match (installed, daemon) {
            (true, Some(p)) => format!("installed, running (pid {p})"),
            (true, None) => "installed, not running".into(),
            (false, _) => format!("not installed (enable with: sudo {} install)", program()),
        }
    );
    match &st {
        None => say!("Tether:             not running"),
        Some(v) => {
            let phase = v["phase"].as_str().unwrap_or("?");
            say!(
                "Tether:             {phase} for {} (pid {})",
                ago(v["since"].as_u64().unwrap_or(0)),
                v["pid"]
            );
            if let Some(i) = v["interface"].as_str() {
                let is_primary = primary.as_deref() == Some(i);
                say!(
                    "Interface:          {i}{}",
                    if is_primary { " (primary network)" } else { "" }
                );
            }
            if let Some(l) = v["network"].as_object() {
                say!(
                    "Address:            {} via {}  DNS {}",
                    l["ip"].as_str().unwrap_or("?"),
                    l["gateway"].as_str().unwrap_or("?"),
                    l["dns"]
                        .as_array()
                        .map(|a| a
                            .iter()
                            .filter_map(|d| d.as_str())
                            .collect::<Vec<_>>()
                            .join(", "))
                        .unwrap_or_default()
                );
            }
            if let Some(t) = v["traffic"].as_object() {
                say!(
                    "Traffic:            ↓ {}  ↑ {}",
                    mb(&t["rx_bytes"]),
                    mb(&t["tx_bytes"])
                );
            }
        }
    }
    say!(
        "Primary network:    {}",
        primary.unwrap_or_else(|| "none".into())
    );
    if let Some(e) = usb_error {
        say!("Phone:              USB enumeration failed: {e}");
        say!("Next:               {}", report_hint(&program()));
        return false;
    }
    let mut hinted = false;
    if devices.is_empty() {
        let hints = usbnet::hints();
        hinted = !hints.is_empty();
        let native = |h: &usbnet::Hint| matches!(h, usbnet::Hint::Native { .. });
        if hints.iter().any(native) && st.as_ref().is_some_and(|v| v["phase"] == "online") {
            // This process cannot tell which driver has an NCM/ECM phone; the tether can.
            say!("Phone:              in use by the running tether");
        } else {
            if !hints.iter().any(native) {
                say!("Phone:              no phone with USB tethering on");
            }
            for h in &hints {
                say!("                    {}", h.describe());
            }
        }
    } else {
        devices.iter().for_each(|d| say!("Phone:              {d}"));
    }
    let phase = st.as_ref().map(|v| {
        let since = v["since"].as_u64().unwrap_or(0);
        (v["phase"].as_str().unwrap_or("?"), age(since))
    });
    let step = next_step(
        &program(),
        installed,
        daemon.is_some(),
        phase,
        !devices.is_empty(),
        hinted,
    );
    if let Some(step) = step {
        say!("Next:               {step}");
    }
    true
}

fn cmd_devices(as_json: bool) -> bool {
    let found = match usbnet::find_all() {
        Ok(f) => f,
        Err(e) => {
            error!("USB enumeration failed: {e:#}");
            info!("{}", report_hint(&program()));
            if as_json {
                say!("{}", json!({ "usb_error": format!("{e:#}") }));
            }
            return false;
        }
    };
    let hints = usbnet::hints();
    if as_json {
        let mut list: Vec<_> = found
            .iter()
            .map(|f| json!({"vid": format!("{:04x}", f.vid), "pid": format!("{:04x}", f.pid), "state": "ready", "description": f.describe()}))
            .collect();
        list.extend(hints.iter().map(usbnet::Hint::to_json));
        say!("{}", serde_json::Value::Array(list));
        return true;
    }
    if found.is_empty() && hints.is_empty() {
        say!(
            "No Android phone found. Connect it with a data cable (not charge-only) and turn on \
             USB tethering."
        );
    }
    for f in &found {
        say!("✔ ready: {}", f.describe());
    }
    for h in &hints {
        say!("• {}", h.describe());
    }
    if !found.is_empty() && !launchd::is_installed() && state::read().is_none() {
        say!("Next: start tethering with `sudo {}`", program());
    }
    true
}

fn cmd_install(a: &RunArgs, verbose: u8, log_file: Option<&std::path::Path>) -> bool {
    if !require_root("install") {
        return false;
    }
    if log_file.is_some_and(|p| p != std::path::Path::new(launchd::LOG)) {
        warn!("the background service always logs to {}", launchd::LOG);
    }
    // Also when installed: the new job cannot start while a foreground run holds the phone.
    if let Some(v) = state::read().filter(|v| !is_service(v, launchd::daemon_pid())) {
        error!("{}", running_advice(&v, false, &program()));
        return false;
    }
    match launchd::install(&a.to_args(), verbose, !a.no_primary) {
        Ok(()) => {
            info!(
                "installed: {} (runs at boot, connects whenever the phone tethers)",
                launchd::BIN
            );
            info!(
                "\"{}\" was added to System Settings → Network",
                netservice::SERVICE_NAME
            );
            let argv0 = argv().into_iter().next().unwrap_or_default();
            info!(
                "logs: {}   status: {} status",
                launchd::LOG,
                quote(installed_program(&argv0))
            );
            info!("next: connect the phone with a USB data cable and turn on USB tethering");
            true
        }
        Err(e) => {
            error!("install failed: {e:#}");
            let argv0 = argv().into_iter().next().unwrap_or_default();
            info!("{}", report_hint(&quote(installed_program(&argv0))));
            false
        }
    }
}

fn cmd_uninstall(purge: bool) -> bool {
    if !require_root("uninstall") {
        return false;
    }
    match launchd::uninstall(purge) {
        Ok(true) => {
            info!("background service removed; network settings restored");
            true
        }
        Ok(false) => {
            info!("background service was not installed");
            true
        }
        Err(e) => {
            error!("uninstall failed: {e:#}");
            info!("{}", report_hint(&program()));
            false
        }
    }
}

fn cmd_cleanup() -> bool {
    if !require_root("cleanup") {
        return false;
    }
    if let Some(v) = state::read() {
        let service = is_service(&v, launchd::daemon_pid());
        error!("{}", running_advice(&v, service, &program()));
        return false;
    }
    let _lock = match state::lock(Duration::ZERO) {
        Ok(Some(l)) => l,
        Ok(None) => {
            error!("a tether is starting or stopping; try again in a moment");
            return false;
        }
        Err(e) => {
            error!("cannot take the instance lock: {e}");
            return false;
        }
    };
    if tether::cleanup_leftovers() {
        info!("removed the leftover network service and interfaces");
    } else {
        info!("nothing to clean up");
    }
    let _ = std::fs::remove_file(state::PATH);
    true
}

fn main() -> ExitCode {
    let cli = Cli::parse();
    let verbosity = verbosity(cli.quiet, cli.verbose);
    if let Err(e) = logging::init(verbosity, cli.log_file.as_deref()) {
        let _ = writeln!(std::io::stderr(), "error: {e:#}");
        return ExitCode::from(2);
    }
    let ok = match cli.cmd.unwrap_or(Cmd::Run(RunArgs::default())) {
        Cmd::Run(a) => cmd_run(&a),
        Cmd::Status { json } => cmd_status(json),
        Cmd::Devices { json } => cmd_devices(json),
        Cmd::Probe => cmd_probe(),
        Cmd::Install(a) => {
            if a.once {
                Cli::command()
                    .error(
                        clap::error::ErrorKind::ArgumentConflict,
                        "`--once` does not work with the background service, which always waits \
                         for the phone; use `run --once` instead",
                    )
                    .exit();
            }
            if cli.quiet {
                warn!(
                    "the background service always logs at info level; `--quiet` only applies now"
                );
            }
            cmd_install(&a, verbosity.max(0) as u8, cli.log_file.as_deref())
        }
        Cmd::Uninstall { purge } => cmd_uninstall(purge),
        Cmd::Cleanup => cmd_cleanup(),
        Cmd::Diagnose => diagnose::run(),
        Cmd::Guard { pid } => {
            if !require_root("__guard") {
                false
            } else {
                guard::run(pid);
                true
            }
        }
    };
    if ok {
        ExitCode::SUCCESS
    } else {
        ExitCode::FAILURE
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_sudo_hint_keeps_every_flag() {
        let argv = [
            "usb-android-tethering",
            "-vv",
            "--log-file",
            "/tmp/my log",
            "uninstall",
            "--purge",
        ]
        .map(String::from);
        assert_eq!(
            sudo_hint(&argv),
            "sudo usb-android-tethering -vv --log-file '/tmp/my log' uninstall --purge"
        );
    }

    #[test]
    fn a_foreground_run_is_not_called_the_service() {
        let status = json!({"pid": 7});
        assert!(is_service(&status, Some(7)));
        assert!(!is_service(&status, Some(8)));
        assert!(!is_service(&status, None));
        assert!(running_advice(&status, false, "x").contains("Ctrl+C"));
        assert!(running_advice(&status, true, "x").contains("x status"));
    }

    #[test]
    fn status_names_the_next_step() {
        let step = |installed, up, phase, ready, hinted| {
            next_step("x", installed, up, phase, ready, hinted).unwrap_or_default()
        };
        assert!(step(true, false, None, true, false).contains("sudo x install"));
        assert!(step(false, false, None, false, false).contains("data cable"));
        assert!(step(false, false, None, true, false).contains("`sudo x`"));
        assert!(step(true, true, Some(("connecting", 90)), true, false).contains("x diagnose"));
        // Nothing to add: working, still starting, or the phone line already says what to do.
        assert_eq!(step(true, true, Some(("online", 90)), false, true), "");
        assert_eq!(step(true, true, Some(("connecting", 5)), true, false), "");
        assert_eq!(step(true, true, Some(("waiting", 90)), false, true), "");
    }

    #[test]
    fn help_is_consistent_and_names_diagnose() {
        Cli::command().debug_assert();
        let help = Cli::command().render_help().to_string();
        assert!(
            help.contains("Exit status:") && help.contains("diagnose"),
            "{help}"
        );
    }

    #[test]
    fn words_are_quoted_for_the_shell() {
        assert_eq!(quote("./target/release/x"), "./target/release/x");
        assert_eq!(quote("it's"), r"'it'\''s'");
        assert_eq!(quote(""), "''");
    }

    #[test]
    fn after_install_a_path_is_replaced_by_the_installed_binary() {
        assert_eq!(
            installed_program("usb-android-tethering"),
            "usb-android-tethering"
        );
        assert_eq!(
            installed_program("/tmp/x/target/release/usb-android-tethering"),
            launchd::BIN
        );
        assert_eq!(installed_program(""), launchd::BIN);
    }
}
