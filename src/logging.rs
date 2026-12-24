//! Leveled logger: timestamped lines on stderr (coloured on a terminal unless NO_COLOR is
//! set) and optionally appended to a file that is rotated at 5 MB.

use log::{Level, LevelFilter, Log, Metadata, Record};
use std::borrow::Cow;
use std::fs::{File, OpenOptions};
use std::io::{ErrorKind, IsTerminal, Write};
use std::os::fd::{AsFd, AsRawFd};
use std::os::unix::fs::{MetadataExt, OpenOptionsExt};
use std::path::{Path, PathBuf};
use std::sync::Mutex;
use std::sync::atomic::{AtomicBool, Ordering};

const ROTATE_AT: u64 = 5 * 1024 * 1024;

struct Logger {
    level: LevelFilter,
    color: bool,
    to_stderr: bool,
    /// Log file, its path, and bytes written so far (tracked to avoid a stat() per line).
    file: Option<Mutex<(File, PathBuf, u64)>>,
    /// A broken log file is reported once, not on every line.
    file_error_reported: AtomicBool,
    /// Likewise for a log file that cannot be rotated and so grows without bound.
    rotate_error_reported: AtomicBool,
}

/// Characters that drive a terminal, break a line or reorder the text around them.
pub fn is_hostile(c: char) -> bool {
    (c.is_control() && c != '\t')
        || matches!(c, '\u{61c}' | '\u{200e}' | '\u{200f}' | '\u{2028}'..='\u{202e}' | '\u{2066}'..='\u{2069}')
}

/// Keep one record per line and escape hostile characters in phone-supplied text.
fn sanitize(msg: &str) -> Cow<'_, str> {
    if !msg.chars().any(is_hostile) {
        return Cow::Borrowed(msg);
    }
    let mut out = String::with_capacity(msg.len());
    for c in msg.chars() {
        match c {
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            c if is_hostile(c) => out.push_str(&format!("\\u{{{:x}}}", c as u32)),
            c => out.push(c),
        }
    }
    Cow::Owned(out)
}

fn warn_once(flag: &AtomicBool, msg: std::fmt::Arguments<'_>) {
    if !flag.swap(true, Ordering::Relaxed) {
        // Not `eprintln!`, which panics on a closed stderr, here with the log lock held.
        let _ = writeln!(std::io::stderr(), "warning: {msg}");
    }
}

/// Where a full log is moved: `x.log` → `x.log.1`, `x.txt` → `x.txt.1`.
fn rotated(path: &Path) -> PathBuf {
    PathBuf::from(format!("{}.1", path.display()))
}

fn timestamp() -> String {
    let mut tv = libc::timeval {
        tv_sec: 0,
        tv_usec: 0,
    };
    let mut tm: libc::tm = unsafe { std::mem::zeroed() };
    unsafe {
        libc::gettimeofday(&mut tv, std::ptr::null_mut());
        libc::localtime_r(&tv.tv_sec, &mut tm);
    }
    format!(
        "{:04}-{:02}-{:02} {:02}:{:02}:{:02}.{:03}",
        tm.tm_year + 1900,
        tm.tm_mon + 1,
        tm.tm_mday,
        tm.tm_hour,
        tm.tm_min,
        tm.tm_sec,
        tv.tv_usec / 1000
    )
}

/// Root must not append to whatever a symlink planted by another user points at.
fn may_follow(euid: u32, link_owner: u32) -> bool {
    euid != 0 || link_owner == 0
}

fn open_append(path: &Path) -> std::io::Result<File> {
    let euid = unsafe { libc::geteuid() };
    // Anything that is not a link now is opened as such, so one swapped in later is refused too.
    let refuse_link =
        !std::fs::symlink_metadata(path).is_ok_and(|m| m.is_symlink() && may_follow(euid, m.uid()));
    OpenOptions::new()
        .create(true)
        .append(true)
        .mode(0o644)
        .custom_flags(if refuse_link { libc::O_NOFOLLOW } else { 0 })
        .open(path)
}

/// Under launchd stderr is the log file too: move it along, or panic messages end up in the
/// rotated copy and are later deleted with it.
fn follow_rotation(old: &File, new: &File, stream: &impl AsFd) {
    let fd = stream.as_fd();
    let Ok(current) = fd
        .try_clone_to_owned()
        .and_then(|f| File::from(f).metadata())
    else {
        return;
    };
    if old
        .metadata()
        .is_ok_and(|m| (m.dev(), m.ino()) == (current.dev(), current.ino()))
    {
        unsafe { libc::dup2(new.as_raw_fd(), fd.as_raw_fd()) };
    }
}

impl Logger {
    /// Puts a fresh file at the log's path, unless moving the old one away failed.
    fn reopen(&self, g: &mut (File, PathBuf, u64), moved: std::io::Result<()>) {
        // Reset either way: a failed rotation must not be retried on every line.
        g.2 = 0;
        match moved.and_then(|()| open_append(&g.1)) {
            Ok(new) => {
                follow_rotation(&g.0, &new, &std::io::stderr());
                g.0 = new;
                self.rotate_error_reported.store(false, Ordering::Relaxed);
            }
            // Logging goes on through the old handle.
            Err(e) => warn_once(
                &self.rotate_error_reported,
                format_args!("cannot rotate or reopen log file {}: {e}", g.1.display()),
            ),
        }
    }
}

impl Log for Logger {
    fn enabled(&self, m: &Metadata) -> bool {
        m.level() <= self.level && m.target().starts_with("usb_android_tethering")
    }

    fn log(&self, r: &Record) {
        if !self.enabled(r.metadata()) {
            return;
        }
        let ts = timestamp();
        let lvl = match r.level() {
            Level::Error => "ERROR",
            Level::Warn => "WARN ",
            Level::Info => "INFO ",
            Level::Debug => "DEBUG",
            Level::Trace => "TRACE",
        };
        let raw = r.args().to_string();
        let msg = sanitize(&raw);
        if self.to_stderr {
            let line = if self.color {
                let c = match r.level() {
                    Level::Error => "31;1",
                    Level::Warn => "33;1",
                    Level::Info => "32",
                    Level::Debug => "36",
                    Level::Trace => "90",
                };
                format!("\x1b[90m{ts}\x1b[0m \x1b[{c}m{lvl}\x1b[0m {msg}\n")
            } else {
                format!("{ts} {lvl} {msg}\n")
            };
            let _ = std::io::stderr().write_all(line.as_bytes());
        }
        if let Some(f) = &self.file {
            let line = format!("{ts} {lvl} {msg}\n");
            // A panic elsewhere must never silence (or crash) logging: ignore poisoning.
            let mut g = f.lock().unwrap_or_else(|e| e.into_inner());
            // `rm` leaves us writing to an unlinked file. A syscall, so not for debug and trace lines.
            if r.level() <= Level::Info
                && g.0.metadata().is_ok_and(|m| m.is_file() && m.nlink() == 0)
            {
                self.reopen(&mut g, Ok(()));
            }
            // A full disk can cut a line short: do not glue the next one to it.
            if self.file_error_reported.load(Ordering::Relaxed) {
                let _ = g.0.write_all(b"\n");
            }
            if g.0.write_all(line.as_bytes()).is_ok() {
                g.2 += line.len() as u64;
                // Arm the once-only warning again, so a later failure is not silent.
                self.file_error_reported.store(false, Ordering::Relaxed);
            } else {
                warn_once(
                    &self.file_error_reported,
                    format_args!(
                        "cannot write log file {} — continuing without it",
                        g.1.display()
                    ),
                );
            }
            // A device or pipe (`--log-file /dev/null`) must never be renamed.
            if g.2 > ROTATE_AT && g.0.metadata().is_ok_and(|m| m.is_file()) {
                let moved = match std::fs::rename(&g.1, rotated(&g.1)) {
                    // Already moved away by someone else: just start a new file.
                    Err(e) if e.kind() != ErrorKind::NotFound => Err(e),
                    _ => Ok(()),
                };
                self.reopen(&mut g, moved);
            }
        }
    }

    fn flush(&self) {}
}

/// Verbosity flag to a filter: -1 quiet (warnings+), 0 info, 1 debug, 2+ trace.
fn level_for(verbosity: i8) -> LevelFilter {
    match verbosity {
        i8::MIN..=-1 => LevelFilter::Warn,
        0 => LevelFilter::Info,
        1 => LevelFilter::Debug,
        _ => LevelFilter::Trace,
    }
}

/// Colour only on a terminal, and never when `NO_COLOR` is set to a non-empty value
/// (https://no-color.org).
fn use_color(stderr_tty: bool, no_color: bool) -> bool {
    stderr_tty && !no_color
}

/// `verbosity`: -1 quiet (warnings+), 0 info, 1 debug, 2+ trace.
pub fn init(verbosity: i8, file: Option<&Path>) -> anyhow::Result<()> {
    let level = level_for(verbosity);
    let stderr_tty = std::io::stderr().is_terminal();
    let file = match file {
        Some(p) => {
            let f = open_append(p)
                .map_err(|e| anyhow::anyhow!("cannot open log file {}: {e}", p.display()))?;
            let size = f.metadata().map(|m| m.len()).unwrap_or(0);
            Some(Mutex::new((f, p.to_path_buf(), size)))
        }
        None => None,
    };
    let logger = Logger {
        level,
        color: use_color(
            stderr_tty,
            std::env::var_os("NO_COLOR").is_some_and(|v| !v.is_empty()),
        ),
        // Under launchd (no terminal) with a log file, don't write every line twice.
        to_stderr: stderr_tty || file.is_none(),
        file,
        file_error_reported: AtomicBool::new(false),
        rotate_error_reported: AtomicBool::new(false),
    };
    log::set_boxed_logger(Box::new(logger)).map_err(|e| anyhow::anyhow!("{e}"))?;
    log::set_max_level(level);
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn logger(level: LevelFilter, file: Option<Mutex<(File, PathBuf, u64)>>) -> Logger {
        Logger {
            level,
            color: false,
            to_stderr: false,
            file,
            file_error_reported: AtomicBool::new(false),
            rotate_error_reported: AtomicBool::new(false),
        }
    }

    macro_rules! record {
        ($level:expr, $msg:expr) => {
            Record::builder()
                .level($level)
                .target("usb_android_tethering")
                .args(format_args!("{}", $msg))
                .build()
        };
    }

    #[test]
    fn verbosity_maps_to_a_level() {
        assert_eq!(level_for(-5), LevelFilter::Warn);
        assert_eq!(level_for(-1), LevelFilter::Warn);
        assert_eq!(level_for(0), LevelFilter::Info);
        assert_eq!(level_for(1), LevelFilter::Debug);
        assert_eq!(level_for(2), LevelFilter::Trace);
        assert_eq!(level_for(100), LevelFilter::Trace);
    }

    #[test]
    fn colour_needs_a_terminal_and_no_no_color() {
        assert!(use_color(true, false));
        assert!(!use_color(true, true), "NO_COLOR wins on a terminal");
        assert!(!use_color(false, false), "never colour a pipe");
    }

    #[test]
    fn rotation_name_only_appends_a_suffix() {
        assert_eq!(
            rotated(Path::new("/var/log/usb.log")),
            Path::new("/var/log/usb.log.1")
        );
        assert_eq!(
            rotated(Path::new("/tmp/daemon")),
            Path::new("/tmp/daemon.1")
        );
    }

    #[test]
    fn level_and_target_filtering() {
        let l = logger(LevelFilter::Info, None);
        let info = Metadata::builder()
            .level(Level::Info)
            .target("usb_android_tethering::tether")
            .build();
        let debug = Metadata::builder()
            .level(Level::Debug)
            .target("usb_android_tethering::tether")
            .build();
        let other = Metadata::builder()
            .level(Level::Error)
            .target("rusb")
            .build();
        assert!(l.enabled(&info));
        assert!(!l.enabled(&debug), "debug is below the info level");
        assert!(!l.enabled(&other), "other crates are not our log");
    }

    #[test]
    fn writes_lines_and_rotates_at_the_limit() {
        let path = std::env::temp_dir().join(format!("uat-log-{}.log", std::process::id()));
        let _ = std::fs::remove_file(&path);
        let _ = std::fs::remove_file(rotated(&path));
        // Start already past the rotation limit so the next line rotates.
        let f = open_append(&path).unwrap();
        let l = logger(
            LevelFilter::Trace,
            Some(Mutex::new((f, path.clone(), ROTATE_AT + 1))),
        );
        l.log(&record!(Level::Info, "hello"));
        let kept = std::fs::read_to_string(rotated(&path)).unwrap();
        assert!(
            kept.contains("INFO  hello"),
            "old file kept as .log.1: {kept:?}"
        );
        let fresh = std::fs::read_to_string(&path).unwrap();
        assert!(fresh.is_empty(), "new file starts empty");
        // The next line lands in the new file, and the counter restarts, so rotation does not loop.
        l.log(&record!(Level::Info, "after"));
        let fresh = std::fs::read_to_string(&path).unwrap();
        assert!(fresh.contains("INFO  after"), "{fresh:?}");
        let counted = l.file.as_ref().unwrap().lock().unwrap().2;
        assert_eq!(counted, fresh.len() as u64, "counter tracks the new file");
        let _ = std::fs::remove_file(&path);
        let _ = std::fs::remove_file(rotated(&path));
    }

    #[test]
    fn a_line_carries_timestamp_level_and_message() {
        let path = std::env::temp_dir().join(format!("uat-line-{}.log", std::process::id()));
        let _ = std::fs::remove_file(&path);
        let l = logger(
            LevelFilter::Trace,
            Some(Mutex::new((open_append(&path).unwrap(), path.clone(), 0))),
        );
        l.log(&record!(Level::Warn, "disk full"));
        // Below the limit: no rotation, file written and counter advanced.
        let body = std::fs::read_to_string(&path).unwrap();
        assert!(body.len() > 20, "{body:?}");
        assert!(body.ends_with("WARN  disk full\n"), "{body:?}");
        assert_eq!(&body[4..5], "-");
        assert!(
            !rotated(&path).exists(),
            "under the limit nothing is rotated"
        );
        let _ = std::fs::remove_file(&path);
    }

    #[test]
    fn messages_cannot_forge_lines_or_emit_escapes() {
        assert_eq!(sanitize("plain text"), "plain text");
        assert_eq!(sanitize("tab\tkept"), "tab\tkept");
        assert_eq!(sanitize("a\nb"), "a\\nb", "no forged log line");
        assert_eq!(sanitize("a\r\nb"), "a\\r\\nb");
        assert_eq!(sanitize("bell\u{7}"), "bell\\u{7}");
        assert_eq!(
            sanitize("\x1b[31mred"),
            "\\u{1b}[31mred",
            "no terminal escapes"
        );
        assert_eq!(sanitize("a\u{202e}b\u{2066}c"), "a\\u{202e}b\\u{2066}c");
        assert_eq!(sanitize("a\u{2028}b"), "a\\u{2028}b", "no forged line");
        assert_eq!(sanitize("né 📱"), "né 📱");
    }

    #[test]
    fn a_deleted_or_moved_log_file_is_recreated() {
        let path = std::env::temp_dir().join(format!("uat-gone-{}.log", std::process::id()));
        let _ = std::fs::remove_file(&path);
        let l = logger(
            LevelFilter::Trace,
            Some(Mutex::new((open_append(&path).unwrap(), path.clone(), 0))),
        );
        std::fs::remove_file(&path).unwrap();
        l.log(&record!(Level::Info, "after rm"));
        let body = std::fs::read_to_string(&path).unwrap();
        assert!(body.ends_with("INFO  after rm\n"), "{body:?}");
        // Moved by another tool: noticed when the size limit is reached.
        std::fs::rename(&path, rotated(&path)).unwrap();
        std::fs::rename(rotated(&path), path.with_extension("old")).unwrap();
        l.file.as_ref().unwrap().lock().unwrap().2 = ROTATE_AT + 1;
        l.log(&record!(Level::Info, "over"));
        l.log(&record!(Level::Info, "new file"));
        let body = std::fs::read_to_string(&path).unwrap();
        assert!(body.ends_with("INFO  new file\n"), "{body:?}");
        let _ = std::fs::remove_file(&path);
        let _ = std::fs::remove_file(path.with_extension("old"));
    }

    #[test]
    fn a_line_after_a_failed_write_starts_on_its_own() {
        let path = std::env::temp_dir().join(format!("uat-torn-{}.log", std::process::id()));
        std::fs::write(&path, b"cut sho").unwrap();
        let l = logger(
            LevelFilter::Trace,
            Some(Mutex::new((open_append(&path).unwrap(), path.clone(), 7))),
        );
        l.file_error_reported.store(true, Ordering::Relaxed);
        l.log(&record!(Level::Info, "back"));
        let body = std::fs::read_to_string(&path).unwrap();
        assert!(body.starts_with("cut sho\n2"), "{body:?}");
        let _ = std::fs::remove_file(&path);
    }

    #[test]
    fn a_rotation_that_fails_keeps_logging_and_says_so_once() {
        let path = std::env::temp_dir().join(format!("uat-rot-{}.log", std::process::id()));
        let _ = std::fs::remove_file(&path);
        let _ = std::fs::remove_file(rotated(&path));
        // A directory at the .1 name makes every rename fail.
        std::fs::create_dir_all(rotated(&path)).unwrap();
        let l = logger(
            LevelFilter::Trace,
            Some(Mutex::new((
                open_append(&path).unwrap(),
                path.clone(),
                ROTATE_AT + 1,
            ))),
        );
        l.log(&record!(Level::Info, "one"));
        l.log(&record!(Level::Info, "two"));
        assert!(l.rotate_error_reported.load(Ordering::Relaxed));
        let body = std::fs::read_to_string(&path).unwrap();
        assert_eq!(
            body.matches("INFO ").count(),
            2,
            "logging went on: {body:?}"
        );
        let _ = std::fs::remove_file(&path);
        let _ = std::fs::remove_dir(rotated(&path));
    }

    #[test]
    fn a_failing_file_is_skipped_not_crashed() {
        let path = std::env::temp_dir().join(format!("uat-ro-{}.log", std::process::id()));
        std::fs::write(&path, b"").unwrap();
        // A read-only handle fails every write, like a full disk.
        let l = logger(
            LevelFilter::Trace,
            Some(Mutex::new((File::open(&path).unwrap(), path.clone(), 0))),
        );
        l.log(&record!(Level::Error, "first"));
        l.log(&record!(Level::Error, "second"));
        assert!(l.file_error_reported.load(Ordering::Relaxed));
        let _ = std::fs::remove_file(&path);
    }

    #[test]
    fn the_log_file_stays_plain_text() {
        let path = std::env::temp_dir().join(format!("uat-plain-{}.log", std::process::id()));
        let _ = std::fs::remove_file(&path);
        let mut l = logger(
            LevelFilter::Trace,
            Some(Mutex::new((open_append(&path).unwrap(), path.clone(), 0))),
        );
        l.color = true; // as it would be on a terminal
        l.log(&record!(Level::Error, "boom"));
        let body = std::fs::read_to_string(&path).unwrap();
        assert!(
            !body.contains('\u{1b}'),
            "no colour escapes in the file: {body:?}"
        );
        assert!(body.ends_with("ERROR boom\n"), "{body:?}");
        let _ = std::fs::remove_file(&path);
    }

    #[test]
    fn only_a_root_owned_link_is_followed_by_root() {
        assert!(may_follow(501, 502));
        assert!(may_follow(0, 0));
        assert!(!may_follow(0, 501));
    }

    #[test]
    fn a_new_log_file_is_not_writable_by_others() {
        let path = std::env::temp_dir().join(format!("uat-mode-{}.log", std::process::id()));
        let _ = std::fs::remove_file(&path);
        let old = unsafe { libc::umask(0) };
        let f = open_append(&path);
        unsafe { libc::umask(old) };
        let mode = f.unwrap().metadata().unwrap().mode();
        assert_eq!(mode & 0o022, 0, "{mode:o}");
        let _ = std::fs::remove_file(&path);
    }

    #[test]
    fn a_pipe_is_never_rotated() {
        let path = std::env::temp_dir().join(format!("uat-fifo-{}", std::process::id()));
        let _ = std::fs::remove_file(&path);
        let c = std::ffi::CString::new(path.as_os_str().as_encoded_bytes()).unwrap();
        assert_eq!(unsafe { libc::mkfifo(c.as_ptr(), 0o600) }, 0);
        // Read and write, so that opening does not wait for a peer.
        let f = OpenOptions::new()
            .read(true)
            .write(true)
            .open(&path)
            .unwrap();
        let l = logger(
            LevelFilter::Trace,
            Some(Mutex::new((f, path.clone(), ROTATE_AT + 1))),
        );
        l.log(&record!(Level::Info, "x"));
        assert!(!rotated(&path).exists());
        let _ = std::fs::remove_file(&path);
    }

    #[test]
    fn a_stream_on_the_log_moves_with_the_rotation() {
        let path = std::env::temp_dir().join(format!("uat-follow-{}.log", std::process::id()));
        let other = path.with_extension("other");
        let _ = std::fs::remove_file(&path);
        let old = open_append(&path).unwrap();
        let mut stream = open_append(&path).unwrap();
        let mut unrelated = open_append(&other).unwrap();
        std::fs::rename(&path, rotated(&path)).unwrap();
        let new = open_append(&path).unwrap();
        follow_rotation(&old, &new, &stream);
        follow_rotation(&old, &new, &unrelated);
        stream.write_all(b"panic").unwrap();
        unrelated.write_all(b"kept").unwrap();
        assert_eq!(std::fs::read_to_string(&path).unwrap(), "panic");
        assert_eq!(std::fs::read_to_string(&other).unwrap(), "kept");
        for p in [path.clone(), rotated(&path), other] {
            let _ = std::fs::remove_file(p);
        }
    }

    #[test]
    fn timestamp_has_expected_shape() {
        let t = timestamp();
        // 2026-11-15 12:00:00.000
        assert_eq!(t.len(), 23, "{t}");
        assert_eq!(&t[4..5], "-");
        assert_eq!(&t[10..11], " ");
        assert_eq!(&t[19..20], ".");
    }
}
