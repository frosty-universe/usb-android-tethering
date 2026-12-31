//! Optional automation: if the phone has USB debugging on and `adb` is installed, switch USB
//! tethering on from the Mac, so plugging the phone in is all that's needed.
//! The phone asks once to trust this computer; after that it is fully automatic.
//!
//! Security: the daemon runs as root, but `adb` lives in user-writable places (Homebrew, the
//! Android SDK). It is therefore never run as root: it runs as the logged-in console user, with
//! that user's HOME (so their already-trusted adb keys are used), and only if the binary is
//! owned by root or that user and not writable by anyone else.

use log::{Level, debug, log};
use std::ffi::CStr;
use std::io::Read;
use std::os::fd::AsRawFd;
use std::os::unix::fs::MetadataExt;
use std::os::unix::process::CommandExt;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::atomic::Ordering;
use std::sync::{Mutex, PoisonError};
use std::time::{Duration, Instant};

/// Bound on one adb call: adb can hang while a phone is re-enumerating.
const TIMEOUT: Duration = Duration::from_secs(10);
/// Output kept per stream; the rest is read and dropped so the child never blocks on a full pipe.
const OUTPUT_CAP: usize = 64 * 1024;

/// Who adb runs as.
struct RunAs {
    uid: u32,
    gid: u32,
    home: PathBuf,
}

/// The user logged in at the console (owner of /dev/console), if any.
fn console_user() -> Option<RunAs> {
    let uid = std::fs::metadata("/dev/console").ok()?.uid();
    if uid == 0 {
        return None; // nobody logged in (login window)
    }
    // The passwd entry may not fit in the first buffer; grow it on ERANGE.
    let mut buf = vec![0 as libc::c_char; 4096];
    loop {
        let mut pw: libc::passwd = unsafe { std::mem::zeroed() };
        let mut result = std::ptr::null_mut();
        let rc =
            unsafe { libc::getpwuid_r(uid, &mut pw, buf.as_mut_ptr(), buf.len(), &mut result) };
        if rc == libc::ERANGE && buf.len() < 1 << 20 {
            buf.resize(buf.len() * 2, 0);
            continue;
        }
        if rc != 0 || result.is_null() || pw.pw_dir.is_null() {
            return None;
        }
        let home = unsafe { CStr::from_ptr(pw.pw_dir) }
            .to_string_lossy()
            .into_owned();
        return Some(RunAs {
            uid,
            gid: pw.pw_gid,
            home: home.into(),
        });
    }
}

/// Where `bin` really is, if that is safe to execute on behalf of `user`: a regular file owned by
/// root or the user and not writable by group or others, in directories where nobody else can
/// replace it. Run the returned path, not `bin`: a link could be changed after the check.
/// The error says what was found wrong, for the log.
fn trusted(bin: &Path, user: Option<&RunAs>) -> Result<PathBuf, String> {
    let real = bin.canonicalize().map_err(|e| format!("{bin:?}: {e}"))?;
    let ours = |uid: u32| uid == 0 || user.is_some_and(|u| u.uid == uid);
    for (depth, path) in real.ancestors().enumerate() {
        let m = std::fs::metadata(path).map_err(|e| format!("{path:?}: {e}"))?;
        let (uid, gid, mode) = (m.uid(), m.gid(), m.mode() & 0o7777);
        let safe_mode = match depth {
            0 if !m.is_file() => return Err(format!("{path:?} is not a file")),
            0 => mode & 0o022 == 0,
            _ => only_ours_can_replace(mode, gid),
        };
        if !ours(uid) {
            return Err(format!(
                "{path:?} belongs to uid {uid}, not to root or the logged-in user"
            ));
        }
        if !safe_mode {
            return Err(format!(
                "{path:?} is writable by others (mode {mode:o}, group {gid})"
            ));
        }
    }
    Ok(real)
}

/// Whether a directory's mode keeps other users from replacing its files. Homebrew's directories
/// are writable by `admin`, whose members can become root anyway.
fn only_ours_can_replace(mode: u32, gid: u32) -> bool {
    const STICKY: u32 = 0o1000;
    const WHEEL: u32 = 0;
    const ADMIN: u32 = 80;
    mode & STICKY != 0 || (mode & 0o002 == 0 && (mode & 0o020 == 0 || matches!(gid, WHEEL | ADMIN)))
}

/// Finds adb in PATH, Homebrew, or the console user's Android SDK. The error says why each adb
/// that was found is refused; it is empty if there is none.
fn find(user: Option<&RunAs>) -> Result<PathBuf, String> {
    let mut candidates: Vec<PathBuf> = std::env::var_os("PATH")
        .map(|p| std::env::split_paths(&p).map(|d| d.join("adb")).collect())
        .unwrap_or_default();
    candidates.push("/opt/homebrew/bin/adb".into());
    candidates.push("/usr/local/bin/adb".into());
    if let Some(u) = user {
        candidates.push(u.home.join("Library/Android/sdk/platform-tools/adb"));
    }
    first_trusted(&candidates, user)
}

fn first_trusted(candidates: &[PathBuf], user: Option<&RunAs>) -> Result<PathBuf, String> {
    let mut refused: Vec<String> = Vec::new();
    for bin in candidates.iter().filter(|p| usable(p)) {
        match trusted(bin, user) {
            Ok(real) => return Ok(real),
            Err(why) => {
                let why = format!("{bin:?} ({why})");
                // PATH usually repeats a fixed candidate.
                if !refused.contains(&why) {
                    refused.push(why);
                }
            }
        }
    }
    Err(refused.join("; "))
}

/// A relative path would be checked against the cwd but looked up in the child's PATH.
fn usable(p: &Path) -> bool {
    p.is_absolute() && p.is_file()
}

/// `adb get-state`, from a run that may also have printed daemon banners on either stream.
#[derive(Debug, PartialEq)]
enum State {
    Device,
    Unauthorized,
    Other,
}

fn parse_state(text: &str) -> State {
    let lines: Vec<&str> = text
        .lines()
        .map(str::trim)
        .filter(|l| !l.is_empty())
        .collect();
    if lines.iter().any(|l| l.contains("unauthorized")) {
        return State::Unauthorized;
    }
    if lines.contains(&"device") {
        return State::Device;
    }
    State::Other
}

/// Reads what `svc usb setFunctions` printed, which may also be adb's own complaints.
fn parse_reply(text: &str) -> Outcome {
    let lines: Vec<&str> = text
        .lines()
        .map(str::trim)
        .filter(|l| !l.is_empty() && !l.starts_with("* "))
        .collect();
    let adb_says = |what: &str| {
        lines
            .iter()
            .any(|l| (l.starts_with("error:") || l.starts_with("adb:")) && l.contains(what))
    };
    if lines.is_empty() || adb_says("closed") {
        // The phone drops the adb connection while switching USB modes; that's expected.
        Outcome::Sent
    } else if adb_says("unauthorized") {
        Outcome::Unauthorized
    } else if [
        "not found",
        "offline",
        "no devices",
        "still authorizing",
        "still connecting",
        "protocol fault",
    ]
    .iter()
    .any(|w| adb_says(w))
    {
        Outcome::NotReady
    } else {
        Outcome::Refused
    }
}

/// Runs `cmd` for at most `limit` and returns stdout followed by stderr, or `None` on timeout.
/// Never waits for end-of-file alone: a forked adb server may hold the pipes open for ever.
fn run(cmd: &mut Command, limit: Duration) -> std::io::Result<Option<String>> {
    let mut child = cmd
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()?;
    let result = collect(&mut child, Instant::now() + limit);
    if !matches!(result, Ok(Some(_))) {
        let _ = child.kill();
        let _ = child.wait();
    }
    result
}

fn collect(child: &mut Child, deadline: Instant) -> std::io::Result<Option<String>> {
    let mut pipes: [Option<(std::os::fd::RawFd, Box<dyn Read>)>; 2] = [
        child
            .stdout
            .take()
            .map(|p| (p.as_raw_fd(), Box::new(p) as Box<dyn Read>)),
        child
            .stderr
            .take()
            .map(|p| (p.as_raw_fd(), Box::new(p) as Box<dyn Read>)),
    ];
    let mut out = [Vec::new(), Vec::new()];
    let mut chunk = [0u8; 4096];
    loop {
        // Checked before polling: once it has exited, all it wrote is already in the pipes.
        let exited = child.try_wait()?.is_some();
        // poll ignores negative descriptors.
        let mut fds = [0, 1].map(|i| libc::pollfd {
            fd: pipes[i].as_ref().map_or(-1, |p| p.0),
            events: libc::POLLIN,
            revents: 0,
        });
        let wait_ms = match () {
            () if exited => 0,
            // Both closed: the exit is imminent.
            () if pipes.iter().all(Option::is_none) => 5,
            // Output and end-of-file wake poll at once; this only notices an exit without them.
            () => 20,
        };
        // SAFETY: `fds` is a valid array of the length passed.
        let ready = unsafe { libc::poll(fds.as_mut_ptr(), fds.len() as libc::nfds_t, wait_ms) };
        if ready > 0 {
            for i in 0..2 {
                let Some((_, pipe)) = pipes[i].as_mut().filter(|_| fds[i].revents != 0) else {
                    continue;
                };
                match pipe.read(&mut chunk) {
                    Ok(0) | Err(_) => pipes[i] = None,
                    Ok(n) => {
                        let keep = n.min(OUTPUT_CAP - out[i].len());
                        out[i].extend_from_slice(&chunk[..keep]);
                    }
                }
            }
        }
        // Ctrl+C no longer reaches adb in its own session, so a stop has to end the wait.
        let late = Instant::now() >= deadline || crate::tether::STOP.load(Ordering::Relaxed);
        if exited && (ready == 0 || late) {
            break;
        }
        if late {
            return Ok(None);
        }
    }
    Ok(Some(
        out.iter().map(|b| String::from_utf8_lossy(b)).collect(),
    ))
}

/// The adb invocation, before deciding who runs it.
fn command(bin: &Path, serial: &str, args: &[&str]) -> Command {
    let mut cmd = Command::new(bin);
    // adb takes the argument after `-s` as the serial even if it starts with `-`.
    cmd.arg("-s")
        .arg(serial)
        .args(args)
        .env_clear()
        .env("PATH", "/usr/bin:/bin:/usr/sbin:/sbin")
        // The adb server outlives us: it must not pin the directory `sudo` was run from.
        .current_dir("/");
    // Its own session, so it has no controlling terminal: the user it runs as could otherwise
    // type into the shell of whoever ran `sudo`, by TIOCSTI on /dev/tty.
    // SAFETY: setsid is async-signal-safe, and cannot fail in a just-forked child.
    unsafe {
        cmd.pre_exec(|| {
            libc::setsid();
            Ok(())
        });
    }
    cmd
}

fn adb(
    bin: &Path,
    user: Option<&RunAs>,
    serial: &str,
    args: &[&str],
) -> std::io::Result<Option<String>> {
    let mut cmd = command(bin, serial, args);
    if unsafe { libc::geteuid() } == 0 {
        // Never run a user-writable binary as root: drop to the console user. Root's
        // supplementary groups go too (`CommandExt::groups` is unstable; pre_exec is the only
        // stable hook, and it runs before exec, in the child).
        let Some(user) = user else {
            return Err(std::io::Error::other("nobody is logged in to run it as"));
        };
        let (uid, gid) = (user.uid, user.gid);
        cmd.env("HOME", &user.home);
        unsafe {
            cmd.pre_exec(move || {
                if libc::setgroups(0, std::ptr::null()) != 0
                    || libc::setgid(gid) != 0
                    || libc::setuid(uid) != 0
                {
                    return Err(std::io::Error::last_os_error());
                }
                Ok(())
            });
        }
    } else if let Some(home) = std::env::var_os("HOME") {
        cmd.env("HOME", home);
    }
    run(&mut cmd, TIMEOUT)
}

/// What one attempt to switch on tethering came to.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Outcome {
    /// The `svc usb setFunctions` command reached the phone.
    Sent,
    /// The phone answered but rejected the command.
    Refused,
    /// adb does not list the phone as ready yet (common right after plugging in).
    NotReady,
    /// The user has not allowed USB debugging from this Mac.
    Unauthorized,
    /// No adb binary that is safe to run was found.
    NoAdb,
}

/// The last outcome per serial, so that retries every few seconds are not all logged.
struct Notes(Vec<(String, Outcome, Instant)>);

impl Notes {
    const MAX: usize = 16;
    /// A phone not tried for this long was away, so its next outcome is news again.
    const FORGET: Duration = Duration::from_secs(120);

    /// Records an outcome; true if it should be logged.
    fn changed(&mut self, serial: &str, outcome: Outcome, now: Instant) -> bool {
        self.0
            .retain(|n| now.saturating_duration_since(n.2) < Self::FORGET);
        if let Some(n) = self.0.iter_mut().find(|n| n.0 == serial) {
            let changed = n.1 != outcome;
            (n.1, n.2) = (outcome, now);
            return changed;
        }
        if self.0.len() >= Self::MAX {
            let oldest = (0..self.0.len()).min_by_key(|&i| self.0[i].2);
            self.0.swap_remove(oldest.unwrap_or(0));
        }
        self.0.push((serial.to_owned(), outcome, now));
        true
    }
}

static NOTES: Mutex<Notes> = Mutex::new(Notes(Vec::new()));

/// Phone and adb text on one short line, without characters that could drive a terminal.
fn one_line(text: &str) -> String {
    text.lines()
        .map(str::trim)
        .filter(|l| !l.is_empty() && !l.starts_with("* "))
        .collect::<Vec<_>>()
        .join(" ")
        .chars()
        .filter(|c| *c != '\t' && !crate::logging::is_hostile(*c))
        .take(200)
        .collect()
}

/// Tries to turn on USB tethering on the phone with this serial.
/// `function` is the USB gadget function to select: `rndis` or `ncm`.
pub fn enable_tethering(serial: &str, function: &str) -> Outcome {
    let (outcome, detail) = attempt(serial, function);
    let (level, message) = match outcome {
        Outcome::Sent => (
            Level::Info,
            format!("asked the phone to switch on USB tethering via adb ({function})"),
        ),
        Outcome::Refused => (
            Level::Warn,
            format!("phone refused to switch on tethering: {detail}"),
        ),
        Outcome::NotReady => (
            Level::Info,
            format!("waiting for adb to list the phone {serial:?} as ready ({detail})"),
        ),
        Outcome::Unauthorized => (
            Level::Warn,
            "allow USB debugging on the phone (tap \"Allow\" on the prompt) so tethering can switch on automatically"
                .to_owned(),
        ),
        Outcome::NoAdb if detail.is_empty() => (
            Level::Info,
            "no adb found; switch on USB tethering on the phone by hand".to_owned(),
        ),
        Outcome::NoAdb => (
            Level::Warn,
            format!("will not run {detail}; switch on USB tethering on the phone by hand"),
        ),
    };
    let changed = NOTES
        .lock()
        .unwrap_or_else(PoisonError::into_inner)
        .changed(serial, outcome, Instant::now());
    // Every command sent is logged: which function was tried, and when, is what explains a
    // slow reconnect.
    if changed || outcome == Outcome::Sent {
        log!(level, "{message}");
    } else {
        debug!("{message}");
    }
    outcome
}

/// One attempt, and what adb or the phone said if it did not go through.
fn attempt(serial: &str, function: &str) -> (Outcome, String) {
    // One lookup, so the binary is checked against the same user it then runs as.
    let user = console_user();
    let bin = match find(user.as_ref()) {
        Ok(bin) => bin,
        Err(refused) => return (Outcome::NoAdb, refused),
    };
    let call = |args: &[&str]| adb(&bin, user.as_ref(), serial, args);
    match call(&["get-state"]) {
        Ok(Some(text)) => match parse_state(&text) {
            State::Device => {}
            State::Unauthorized => return (Outcome::Unauthorized, String::new()),
            State::Other => return (Outcome::NotReady, one_line(&text)),
        },
        Ok(None) => return (Outcome::NotReady, "adb did not answer in time".to_owned()),
        Err(e) => return (Outcome::NotReady, format!("could not run adb: {e}")),
    }
    // Android 9+: selects the gadget function; the tethering service starts on it if it is the
    // function this phone tethers over.
    match call(&["shell", "svc", "usb", "setFunctions", function]) {
        Ok(Some(text)) => (parse_reply(&text), one_line(&text)),
        // Hanging here is the connection dropping as the phone switches USB modes.
        Ok(None) => (Outcome::Sent, String::new()),
        Err(e) => (Outcome::NotReady, format!("could not run adb: {e}")),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::os::unix::fs::PermissionsExt;

    #[test]
    fn rejects_writable_or_foreign_binaries() {
        let dir = std::env::temp_dir().join(format!("uat-adb-test-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let bin = dir.join("adb");
        std::fs::write(&bin, b"#!/bin/sh\n").unwrap();
        let me = RunAs {
            uid: unsafe { libc::getuid() },
            gid: 0,
            home: dir.clone(),
        };

        std::fs::set_permissions(&bin, std::fs::Permissions::from_mode(0o755)).unwrap();
        assert!(
            trusted(&bin, Some(&me)).is_ok(),
            "owned by the user, not writable by others"
        );

        std::fs::set_permissions(&bin, std::fs::Permissions::from_mode(0o777)).unwrap();
        assert!(
            trusted(&bin, Some(&me)).is_err(),
            "world-writable must be rejected"
        );

        std::fs::set_permissions(&bin, std::fs::Permissions::from_mode(0o755)).unwrap();
        let stranger = RunAs {
            uid: me.uid.wrapping_add(4242),
            gid: 0,
            home: dir.clone(),
        };
        if me.uid != 0 {
            assert!(
                trusted(&bin, Some(&stranger)).is_err(),
                "owned by someone else must be rejected"
            );
        }
        assert!(trusted(&dir.join("missing"), Some(&me)).is_err());
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn a_directory_is_not_a_trusted_binary() {
        let dir = std::env::temp_dir().join(format!("uat-adb-dir-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let me = RunAs {
            uid: unsafe { libc::getuid() },
            gid: 0,
            home: dir.clone(),
        };
        assert!(trusted(&dir, Some(&me)).is_err());
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn reads_state_through_adb_banners() {
        // The first adb run starts a daemon and prints banners on the same stream.
        let t = "* daemon not running; starting now at tcp:5037\n* daemon started successfully\ndevice\n";
        assert_eq!(parse_state(t), State::Device);
        assert_eq!(parse_state("device\n"), State::Device);
        assert_eq!(parse_state("unauthorized\n"), State::Unauthorized);
        assert_eq!(
            parse_state("error: device unauthorized.\n"),
            State::Unauthorized
        );
        assert_eq!(parse_state("offline\n"), State::Other);
        assert_eq!(parse_state(""), State::Other);
        assert_eq!(
            parse_state("error: no devices/emulators found\n"),
            State::Other
        );
    }

    #[test]
    fn real_adb_answers_that_are_not_ready() {
        for t in [
            "error: device offline\n",
            "error: device 'R58M' not found\n",
            "error: device still authorizing\n",
            "recovery\n",
            "no permissions; see [http://developer.android.com/tools/device.html]\n",
            "* daemon not running; starting now at tcp:5037\n* daemon started successfully\n",
        ] {
            assert_eq!(parse_state(t), State::Other, "{t}");
        }
    }

    #[test]
    fn adb_errors_are_not_a_refusal_by_the_phone() {
        assert_eq!(parse_reply(""), Outcome::Sent);
        assert_eq!(
            parse_reply("* daemon started successfully\n"),
            Outcome::Sent
        );
        assert_eq!(parse_reply("error: closed\n"), Outcome::Sent);
        assert_eq!(
            parse_reply("error: device 'R58M' not found\n"),
            Outcome::NotReady
        );
        assert_eq!(parse_reply("adb: device offline\n"), Outcome::NotReady);
        assert_eq!(
            parse_reply("error: device still connecting\n"),
            Outcome::NotReady
        );
        assert_eq!(
            parse_reply("error: protocol fault (couldn't read status): Undefined error: 0\n"),
            Outcome::NotReady
        );
        assert_eq!(
            parse_reply("error: device unauthorized.\n"),
            Outcome::Unauthorized
        );
        assert_eq!(
            parse_reply("/system/bin/sh: svc: not found\n"),
            Outcome::Refused
        );
    }

    fn sh(script: &str, limit: Duration) -> Option<String> {
        let started = Instant::now();
        let out = run(Command::new("/bin/sh").args(["-c", script]), limit).unwrap();
        assert!(started.elapsed() < Duration::from_secs(8), "{script}");
        out
    }

    #[test]
    fn a_descendant_holding_the_pipes_does_not_block() {
        let out = sh("sleep 30 & echo $!; echo device", Duration::from_secs(10)).unwrap();
        assert_eq!(parse_state(&out), State::Device);
        let pid = out.lines().next().unwrap().parse().unwrap();
        unsafe { libc::kill(pid, libc::SIGKILL) };
    }

    #[test]
    fn output_larger_than_the_pipe_is_drained_and_capped() {
        let script = "head -c 200000 /dev/zero | tr '\\0' x; echo late >&2";
        let out = sh(script, Duration::from_secs(5)).expect("must not stall on a full pipe");
        assert_eq!(out.len(), OUTPUT_CAP + "late\n".len());
        assert!(out.ends_with("late\n"));
    }

    #[test]
    fn a_hung_call_is_cut_off() {
        assert_eq!(sh("exec sleep 30", Duration::from_millis(200)), None);
    }

    #[test]
    fn logs_an_outcome_only_when_it_changes() {
        let mut notes = Notes(Vec::new());
        let t = Instant::now();
        assert!(notes.changed("a", Outcome::NotReady, t));
        assert!(!notes.changed("a", Outcome::NotReady, t));
        assert!(notes.changed("b", Outcome::NotReady, t));
        assert!(notes.changed("a", Outcome::Unauthorized, t));
        // Replugged much later.
        assert!(notes.changed("a", Outcome::Unauthorized, t + Notes::FORGET));
        for i in 0..100 {
            notes.changed(&i.to_string(), Outcome::Sent, t + Notes::FORGET);
        }
        assert_eq!(notes.0.len(), Notes::MAX);
    }

    #[test]
    fn a_relative_candidate_is_not_used() {
        assert!(!usable(Path::new("Cargo.toml")));
        assert!(usable(&std::env::current_dir().unwrap().join("Cargo.toml")));
    }

    #[test]
    fn runs_the_checked_file_and_only_from_a_safe_directory() {
        let dir = std::env::temp_dir().join(format!("uat-adb-link-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let dir = dir.canonicalize().unwrap();
        let mode = |p: &Path, m| {
            std::fs::set_permissions(p, std::fs::Permissions::from_mode(m)).unwrap();
        };
        mode(&dir, 0o755);
        let (bin, link) = (dir.join("adb"), dir.join("link"));
        std::fs::write(&bin, b"#!/bin/sh\n").unwrap();
        mode(&bin, 0o755);
        std::os::unix::fs::symlink(&bin, &link).unwrap();
        let me = RunAs {
            uid: unsafe { libc::getuid() },
            gid: 0,
            home: dir.clone(),
        };
        assert_eq!(trusted(&link, Some(&me)), Ok(bin.clone()));
        mode(&dir, 0o777);
        // Found twice, refused once, naming the candidate and what is wrong with it.
        let why = first_trusted(&[link.clone(), link.clone()], Some(&me)).unwrap_err();
        assert_eq!(why.matches(&format!("{link:?}")).count(), 1, "{why}");
        assert!(
            why.contains(&format!("{dir:?} is writable by others (mode 777")),
            "{why}"
        );
        assert_eq!(
            first_trusted(&[dir.join("none")], Some(&me)),
            Err(String::new())
        );
        mode(&dir, 0o755);
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn adb_does_not_inherit_our_working_directory() {
        let cmd = command(Path::new("/bin/adb"), "s", &["get-state"]);
        assert_eq!(cmd.get_current_dir(), Some(Path::new("/")));
    }

    #[test]
    fn adb_has_no_controlling_terminal() {
        // The arguments become `sh -s <serial>`, which waits on stdin while we look at it.
        let mut child = command(Path::new("/bin/sh"), "x", &[])
            .stdin(Stdio::piped())
            .spawn()
            .unwrap();
        let pid = child.id() as libc::pid_t;
        let session = unsafe { libc::getsid(pid) };
        drop(child.stdin.take());
        child.wait().unwrap();
        assert_eq!(session, pid, "a new session has no terminal");
    }

    #[test]
    fn directory_rules_allow_homebrew_but_not_shared_groups() {
        assert!(only_ours_can_replace(0o755, 20));
        assert!(only_ours_can_replace(0o775, 80), "Homebrew: group admin");
        assert!(!only_ours_can_replace(0o775, 20), "staff is every user");
        assert!(!only_ours_can_replace(0o757, 0));
        assert!(only_ours_can_replace(0o1777, 0), "sticky, like /tmp");
    }
}
