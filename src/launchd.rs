//! Installs the tether as a launchd daemon so it runs automatically at boot and picks up
//! the phone whenever USB tethering is switched on.

use anyhow::{Context, Result, bail};
use std::os::unix::fs::{DirBuilderExt, MetadataExt, OpenOptionsExt, PermissionsExt};
use std::path::{Path, PathBuf};
use std::process::{Command, Output, Stdio};
use std::time::{Duration, Instant};

pub const LABEL: &str = "com.usb-android-tethering";
pub const PLIST: &str = "/Library/LaunchDaemons/com.usb-android-tethering.plist";
pub const BIN: &str = "/Library/PrivilegedHelperTools/usb-android-tethering";
pub const LOG: &str = "/var/log/usb-android-tethering.log";
/// Longer than the 20 s after which launchd, by its long-documented default, kills a job that
/// ignores SIGTERM: giving up sooner would fail an upgrade that was about to succeed.
const STOP_WAIT: Duration = Duration::from_secs(30);

/// Like `Command::output`, but kills a command that outlives `limit`. For short output only:
/// the pipes are read after the exit, so a long one would fill them and count as hung.
fn output_within(cmd: &mut Command, limit: Duration) -> std::io::Result<Output> {
    let mut child = cmd.stdin(Stdio::null()).stderr(Stdio::piped()).spawn()?;
    let deadline = Instant::now() + limit;
    while child.try_wait()?.is_none() {
        if Instant::now() >= deadline {
            let _ = child.kill();
            // Not waited for here: a child stuck in the kernel would block us after all.
            std::thread::spawn(move || child.wait());
            return Err(std::io::ErrorKind::TimedOut.into());
        }
        std::thread::sleep(Duration::from_millis(10));
    }
    child.wait_with_output()
}

fn launchctl(args: &[&str]) -> Result<()> {
    // `bootout` can take until the job has exited, so it gets as long as that may.
    let mut cmd = Command::new("/bin/launchctl");
    cmd.args(args).stdout(Stdio::piped());
    let out = output_within(&mut cmd, STOP_WAIT)
        .with_context(|| format!("run launchctl {}", args.join(" ")))?;
    if !out.status.success() {
        let mut msg = String::from_utf8_lossy(&out.stderr).trim().to_string();
        if msg.is_empty() {
            msg = String::from_utf8_lossy(&out.stdout).trim().to_string();
        }
        bail!("launchctl {} failed: {msg}", args.join(" "));
    }
    Ok(())
}

fn is_loaded() -> bool {
    let mut cmd = Command::new("/bin/launchctl");
    cmd.args(["print", &format!("system/{LABEL}")])
        .stdout(Stdio::null());
    loaded(output_within(&mut cmd, Duration::from_secs(5)))
}

/// No answer counts as loaded: taking it as "gone" would remove the files of a live daemon.
fn loaded(answer: std::io::Result<Output>) -> bool {
    answer.map_or(true, |o| o.status.success())
}

/// Unloads the job and waits until launchd has really let go of it (the daemon's teardown
/// takes a moment; bootstrapping again before that fails with "Input/output error").
fn bootout() -> Result<()> {
    if !is_loaded() {
        return Ok(());
    }
    let _ = launchctl(&["bootout", &format!("system/{LABEL}")]);
    let deadline = Instant::now() + STOP_WAIT;
    while is_loaded() {
        if Instant::now() >= deadline {
            bail!(
                "the background service did not stop; run `sudo launchctl bootout system/{LABEL}` and try again"
            );
        }
        std::thread::sleep(Duration::from_millis(200));
    }
    Ok(())
}

/// Runs `op` up to `attempts` times, pausing only between tries.
fn retry(attempts: u32, delay: Duration, mut op: impl FnMut() -> Result<()>) -> Result<()> {
    let mut result = op();
    for _ in 1..attempts {
        if result.is_ok() {
            break;
        }
        std::thread::sleep(delay);
        result = op();
    }
    result
}

fn bootstrap() -> Result<()> {
    retry(5, Duration::from_secs(1), || {
        launchctl(&["bootstrap", "system", PLIST])
    })
}

pub fn is_installed() -> bool {
    Path::new(PLIST).exists()
}

/// PID of the running daemon, if launchd has it running.
pub fn daemon_pid() -> Option<u32> {
    let mut cmd = Command::new("/bin/launchctl");
    cmd.args(["print", &format!("system/{LABEL}")]);
    let out = crate::usbnet::run_bounded(&mut cmd, Duration::from_secs(5))?;
    String::from_utf8_lossy(&out)
        .lines()
        .find_map(|l| l.trim().strip_prefix("pid = "))
        .and_then(|p| p.trim().parse().ok())
}

/// A directory the daemon's binary lives in must not be writable by non-root users, or they
/// could replace code that launchd runs as root.
fn safe_dir(uid: u32, mode: u32) -> bool {
    uid == 0 && mode & 0o022 == 0
}

/// A Mac that never had a privileged helper installed has no such directory yet.
fn create_dir_if_missing(dir: &Path) -> Result<()> {
    match std::fs::DirBuilder::new().mode(0o755).create(dir) {
        // Set the mode again: the caller's umask may have narrowed it.
        Ok(()) => std::fs::set_permissions(dir, std::fs::Permissions::from_mode(0o755)),
        Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => Ok(()),
        Err(e) => Err(e),
    }
    .with_context(|| format!("create {}", dir.display()))
}

fn check_dir(dir: &Path) -> Result<()> {
    // Not `metadata`: it follows a symlink and would vet the target instead of this path.
    let meta = std::fs::symlink_metadata(dir)
        .with_context(|| format!("inspect {} (the daemon's binary directory)", dir.display()))?;
    if !meta.is_dir() {
        bail!(
            "{} is a symlink or a file, not a directory; move it aside and try again",
            dir.display()
        );
    }
    if !safe_dir(meta.uid(), meta.mode()) {
        bail!(
            "{} is writable by users other than root, so the daemon's binary could be replaced; \
             run: sudo chown root:wheel {} && sudo chmod 755 {}",
            dir.display(),
            dir.display(),
            dir.display()
        );
    }
    Ok(())
}

fn set_root_owned(path: &Path) -> Result<()> {
    let c = std::ffi::CString::new(path.as_os_str().as_encoded_bytes())
        .with_context(|| format!("path {}", path.display()))?;
    if unsafe { libc::chown(c.as_ptr(), 0, 0) } != 0 {
        return Err(std::io::Error::last_os_error())
            .with_context(|| format!("chown {} to root", path.display()));
    }
    std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o755))
        .with_context(|| format!("make {} executable", path.display()))
}

/// The temp name [`copy_into_place`] writes before renaming.
fn temp_path(bin: &Path) -> PathBuf {
    let mut tmp = bin.as_os_str().to_owned();
    tmp.push(".new");
    tmp.into()
}

/// Copies `exe` to `bin` via a temp name, so a daemon that launchd restarts mid-install never
/// sees a half-written file.
/// Copies only the contents, into a new file that is ours from the start. `std::fs::copy` clones
/// on macOS, which as root also takes over the source's owner and access list: its owner could
/// then write to the program that is about to run as root.
fn copy_bytes(from: &Path, to: &Path) -> std::io::Result<()> {
    remove_file_if_present(to)?;
    let mut src = std::fs::File::open(from)?;
    let mut dst = std::fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .mode(0o700)
        .open(to)?;
    std::io::copy(&mut src, &mut dst)?;
    dst.sync_all()
}

fn copy_into_place(exe: &Path, bin: &Path) -> Result<()> {
    let tmp = temp_path(bin);
    let result = (|| {
        copy_bytes(exe, &tmp).with_context(|| format!("copy binary to {}", bin.display()))?;
        // Set owner and mode before the rename, so the file is never briefly unsafe or unusable.
        set_root_owned(&tmp)?;
        std::fs::rename(&tmp, bin).with_context(|| format!("install {}", bin.display()))
    })();
    if result.is_err() {
        let _ = std::fs::remove_file(&tmp);
    }
    result
}

fn install_binary(exe: &Path) -> Result<()> {
    let dir = Path::new(BIN).parent().expect("BIN has a parent");
    create_dir_if_missing(dir)?;
    check_dir(dir)?;
    copy_into_place(exe, Path::new(BIN))
}

fn xml_escape(s: &str) -> String {
    s.chars()
        // XML 1.0 forbids most control characters outright.
        .filter(|c| !c.is_control() || matches!(c, '\t' | '\n' | '\r'))
        .flat_map(|c| match c {
            '&' => "&amp;".chars().collect::<Vec<_>>(),
            '<' => "&lt;".chars().collect(),
            '>' => "&gt;".chars().collect(),
            c => vec![c],
        })
        .collect()
}

/// The launchd job. Split from [`install`] so it can be checked without touching the system.
fn plist(run_args: &[String], verbose: u8) -> String {
    let mut args = vec![
        BIN.to_string(),
        "run".into(),
        "--log-file".into(),
        LOG.into(),
    ];
    if verbose > 0 {
        args.push(format!("-{}", "v".repeat(verbose as usize)));
    }
    args.extend_from_slice(run_args);
    let args_xml: String = args
        .iter()
        .map(|a| format!("\t\t<string>{}</string>\n", xml_escape(a)))
        .collect();
    format!(
        r#"<?xml version="1.0" encoding="UTF-8"?>
<!DOCTYPE plist PUBLIC "-//Apple//DTD PLIST 1.0//EN" "http://www.apple.com/DTDs/PropertyList-1.0.dtd">
<plist version="1.0">
<dict>
	<key>Label</key>
	<string>{LABEL}</string>
	<key>ProgramArguments</key>
	<array>
{args_xml}	</array>
	<key>RunAtLoad</key>
	<true/>
	<key>KeepAlive</key>
	<true/>
	<key>ThrottleInterval</key>
	<integer>5</integer>
	<key>ProcessType</key>
	<string>Interactive</string>
	<key>StandardErrorPath</key>
	<string>{LOG}</string>
</dict>
</plist>
"#
    )
}

/// The system changes made while replacing the job, as a trait so failure paths are testable.
trait Job {
    fn stop(&mut self) -> Result<()>;
    fn add_service(&mut self) -> Result<()>;
    fn remove_service(&mut self) -> Result<()>;
    fn write_plist(&mut self, body: &[u8]) -> Result<()>;
    fn remove_plist(&mut self) -> Result<()>;
    fn start(&mut self) -> Result<()>;
}

struct System {
    first: bool,
}

impl Job for System {
    fn stop(&mut self) -> Result<()> {
        bootout()
    }

    fn add_service(&mut self) -> Result<()> {
        crate::netservice::install(&crate::feth::host_name(), self.first)
    }

    fn remove_service(&mut self) -> Result<()> {
        crate::netservice::remove().map(drop)
    }

    fn write_plist(&mut self, body: &[u8]) -> Result<()> {
        // launchd refuses a job file that others can write, whatever the caller's umask.
        std::fs::write(PLIST, body)
            .and_then(|()| std::fs::set_permissions(PLIST, std::fs::Permissions::from_mode(0o644)))
            .with_context(|| format!("write {PLIST}"))
    }

    fn remove_plist(&mut self) -> Result<()> {
        remove_if_present(Path::new(PLIST)).map(drop)
    }

    fn start(&mut self) -> Result<()> {
        // A job switched off with `launchctl disable` refuses to load; asking to install it is
        // asking for it to run. Loading reports the error if this did not help.
        let _ = launchctl(&["enable", &format!("system/{LABEL}")]);
        bootstrap()
    }
}

/// Removes a file; `false` if there was none.
fn remove_if_present(path: &Path) -> Result<bool> {
    remove_file_if_present(path).with_context(|| format!("remove {}", path.display()))
}

fn remove_file_if_present(path: &Path) -> std::io::Result<bool> {
    match std::fs::remove_file(path) {
        Ok(()) => Ok(true),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(false),
        Err(e) => Err(e),
    }
}

/// Replaces the running job with `job`, putting the previous one back if any step fails.
fn switch_job(sys: &mut impl Job, job: &[u8], previous: Option<&[u8]>) -> Result<()> {
    // Stop first: a live daemon re-creates a missing service with its old settings.
    sys.stop().context(
        "the old background service did not stop; its definition and the network settings \
         were not changed",
    )?;
    let Err(e) = sys
        .add_service()
        .and_then(|()| sys.write_plist(job))
        .and_then(|()| sys.start())
    else {
        return Ok(());
    };
    // A failed bootstrap can leave the job half loaded.
    let _ = sys.stop();
    let outcome = match previous {
        // The daemon re-creates the network service itself if the failure left none.
        Some(old) => match sys.write_plist(old).and_then(|()| sys.start()) {
            Ok(()) => format!(
                "the previous background service was restarted (the program at {BIN} was \
                 not rolled back)"
            ),
            Err(r) => format!(
                "restarting the previous background service also failed ({r:#}); \
                 run `sudo {BIN} install` again"
            ),
        },
        None => {
            let plist = sys.remove_plist();
            let service = sys.remove_service();
            match plist.and(service) {
                Ok(()) => format!(
                    "no background service or network service was left behind (the program \
                     stays at {BIN})"
                ),
                Err(r) => format!("cleaning up also failed ({r:#}); run `sudo {BIN} uninstall`"),
            }
        }
    };
    Err(e.context(format!(
        "could not start the background service (log: {LOG}); {outcome}"
    )))
}

pub fn install(run_args: &[String], verbose: u8, first: bool) -> Result<()> {
    let exe = std::env::current_exe().context("locate own executable")?;
    if exe != Path::new(BIN) {
        install_binary(&exe)?;
    } else {
        check_dir(Path::new(BIN).parent().expect("BIN has a parent"))?;
    }
    set_root_owned(Path::new(BIN))?;
    let job = plist(run_args, verbose);
    let previous = std::fs::read(PLIST).ok();
    switch_job(&mut System { first }, job.as_bytes(), previous.as_deref())
}

pub fn uninstall(purge_logs: bool) -> Result<bool> {
    let had_job = is_installed() || is_loaded();
    bootout()?;
    remove_if_present(Path::new(PLIST))?;
    // The daemon keeps the service while installed. Without a job, a live tether is a
    // foreground run that owns the service and removes it itself.
    let removed_service = if !had_job && crate::state::read().is_some() {
        false
    } else {
        // Removed after the plist, so nothing re-creates it.
        crate::netservice::remove()
            .context("remove the network service from System Settings → Network")?
    };
    let removed_bin = remove_if_present(Path::new(BIN))?;
    remove_if_present(&temp_path(Path::new(BIN)))?;
    if purge_logs {
        let _ = std::fs::remove_file(LOG);
        let _ = std::fs::remove_file(format!("{LOG}.1"));
    }
    // Leftovers of an earlier, failed uninstall count as installed.
    Ok(had_job || removed_service || removed_bin)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn generated_plist_is_valid_and_escaped() {
        let args = vec!["--no-primary".to_string(), "a&b<c>d\"e".to_string()];
        let p = plist(&args, 2);
        assert!(p.starts_with("<?xml version=\"1.0\""));
        assert!(p.contains("<string>a&amp;b&lt;c&gt;d\"e</string>"));
        assert!(p.contains("<string>-vv</string>"));
        assert!(p.contains("<string>--no-primary</string>"));
        assert!(p.contains(&format!("<string>{BIN}</string>")));
        assert!(p.contains(&format!("<string>{LOG}</string>")));
        assert_eq!(p.matches("<key>Label</key>").count(), 1);

        // The real parser is the strongest check that launchd will accept it.
        let path = std::env::temp_dir().join(format!("uat-plist-{}.plist", std::process::id()));
        std::fs::write(&path, &p).unwrap();
        let out = Command::new("/usr/bin/plutil")
            .args(["-lint", path.to_str().unwrap()])
            .output()
            .expect("run plutil");
        let _ = std::fs::remove_file(&path);
        assert!(
            out.status.success(),
            "plutil rejected the plist: {}",
            String::from_utf8_lossy(&out.stdout)
        );
    }

    #[test]
    fn a_hung_launchctl_is_cut_off_and_not_taken_as_unloaded() {
        let started = Instant::now();
        let answer = output_within(
            Command::new("/bin/sleep").arg("30"),
            Duration::from_millis(100),
        );
        assert!(started.elapsed() < Duration::from_secs(8));
        assert!(loaded(answer));
        let mut fails = Command::new("/bin/sh");
        fails.args(["-c", "echo why >&2; exit 3"]);
        let out = output_within(&mut fails, Duration::from_secs(10)).unwrap();
        assert_eq!(out.stderr, b"why\n");
        assert!(!loaded(Ok(out)));
    }

    #[test]
    fn control_characters_are_dropped() {
        assert_eq!(xml_escape("a\u{1}b\tc"), "ab\tc");
    }

    #[test]
    fn binary_directory_must_be_root_owned_and_not_shared() {
        assert!(safe_dir(0, 0o755));
        assert!(safe_dir(0, 0o700));
        // Group- or world-writable: anyone could swap the binary launchd runs as root.
        assert!(!safe_dir(0, 0o775));
        assert!(!safe_dir(0, 0o757));
        // Not root-owned.
        assert!(!safe_dir(501, 0o755));
    }

    fn scratch(name: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("uat-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    #[test]
    fn a_missing_binary_directory_is_created_unshared() {
        let dir = scratch("mkdir").join("helpers");
        create_dir_if_missing(&dir).unwrap();
        create_dir_if_missing(&dir).unwrap();
        let mode = std::fs::metadata(&dir).unwrap().mode();
        assert_eq!(mode & 0o777, 0o755);
        let _ = std::fs::remove_dir_all(dir.parent().unwrap());
    }

    #[test]
    fn a_symlinked_or_shared_binary_directory_is_refused() {
        let root = scratch("checkdir");
        let real = root.join("real");
        create_dir_if_missing(&real).unwrap();
        let link = root.join("link");
        std::os::unix::fs::symlink(&real, &link).unwrap();
        create_dir_if_missing(&link).unwrap();
        let e = check_dir(&link).unwrap_err().to_string();
        assert!(e.contains("symlink"), "{e}");
        std::fs::set_permissions(&real, std::fs::Permissions::from_mode(0o777)).unwrap();
        assert!(check_dir(&real).is_err());
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn a_failed_copy_leaves_no_temp_file() {
        let root = scratch("copy");
        let exe = root.join("exe");
        std::fs::write(&exe, "x").unwrap();
        // A non-empty directory in the way fails the rename (chown fails first without root).
        let bin = root.join("bin");
        std::fs::create_dir_all(bin.join("full")).unwrap();
        assert!(copy_into_place(&exe, &bin).is_err());
        assert!(!temp_path(&bin).exists());
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn retrying_does_not_pause_after_the_last_try() {
        let started = Instant::now();
        let mut tries = 0;
        let r = retry(1, Duration::from_secs(5), || {
            tries += 1;
            bail!("no")
        });
        assert!(r.is_err());
        assert_eq!(tries, 1);
        assert!(started.elapsed() < Duration::from_secs(4));
        tries = 0;
        let r = retry(3, Duration::ZERO, || {
            tries += 1;
            anyhow::ensure!(tries == 2, "not yet");
            Ok(())
        });
        assert!(r.is_ok());
        assert_eq!(tries, 2);
    }

    #[derive(Default)]
    struct Fake {
        calls: Vec<String>,
        /// Call numbers (from 0) that fail.
        fail: Vec<usize>,
    }

    impl Fake {
        fn call(&mut self, name: &str) -> Result<()> {
            let n = self.calls.len();
            self.calls.push(name.into());
            anyhow::ensure!(!self.fail.contains(&n), "{name} broke");
            Ok(())
        }
    }

    impl Job for Fake {
        fn stop(&mut self) -> Result<()> {
            self.call("stop")
        }
        fn add_service(&mut self) -> Result<()> {
            self.call("add_service")
        }
        fn remove_service(&mut self) -> Result<()> {
            self.call("remove_service")
        }
        fn write_plist(&mut self, body: &[u8]) -> Result<()> {
            self.call(&format!("write {}", String::from_utf8_lossy(body)))
        }
        fn remove_plist(&mut self) -> Result<()> {
            self.call("remove_plist")
        }
        fn start(&mut self) -> Result<()> {
            self.call("start")
        }
    }

    fn run_switch(fail: &[usize], previous: Option<&str>) -> (Vec<String>, String) {
        let mut sys = Fake {
            fail: fail.to_vec(),
            ..Default::default()
        };
        let r = switch_job(&mut sys, b"new", previous.map(str::as_bytes));
        (
            sys.calls,
            r.err().map(|e| format!("{e:#}")).unwrap_or_default(),
        )
    }

    #[test]
    fn the_old_job_stops_before_the_service_changes() {
        let (calls, e) = run_switch(&[], Some("old"));
        assert_eq!(calls, ["stop", "add_service", "write new", "start"]);
        assert!(e.is_empty());
        let (calls, e) = run_switch(&[0], Some("old"));
        assert_eq!(calls, ["stop"]);
        assert!(e.contains("were not changed"), "{e}");
    }

    #[test]
    fn any_later_failure_restarts_the_previous_job() {
        for step in 1..4 {
            let (calls, e) = run_switch(&[step], Some("old"));
            assert_eq!(calls[step + 1..], ["stop", "write old", "start"], "{step}");
            assert!(
                e.contains("previous background service was restarted"),
                "{e}"
            );
        }
        // Restoring fails too: the message must not claim otherwise.
        let (_, e) = run_switch(&[3, 6], Some("old"));
        assert!(e.contains("also failed (start broke)"), "{e}");
    }

    #[test]
    fn a_failed_first_install_removes_what_it_added() {
        for step in 1..4 {
            let (calls, e) = run_switch(&[step], None);
            assert_eq!(
                calls[step + 1..],
                ["stop", "remove_plist", "remove_service"],
                "{step}"
            );
            assert!(e.contains("left behind"), "{e}");
        }
        let (_, e) = run_switch(&[1, 4], None);
        assert!(e.contains("cleaning up also failed"), "{e}");
    }

    #[test]
    fn the_copied_program_is_a_new_private_file() {
        let dir = scratch("copybytes");
        let (from, to, other) = (dir.join("from"), dir.join("to"), dir.join("other"));
        std::fs::write(&from, b"program").unwrap();
        std::fs::set_permissions(&from, std::fs::Permissions::from_mode(0o777)).unwrap();
        // A link left at the destination must be replaced, not written through.
        std::fs::write(&other, b"untouched").unwrap();
        std::os::unix::fs::symlink(&other, &to).unwrap();
        copy_bytes(&from, &to).unwrap();
        assert_eq!(std::fs::read(&to).unwrap(), b"program");
        assert_eq!(std::fs::read(&other).unwrap(), b"untouched");
        let meta = std::fs::symlink_metadata(&to).unwrap();
        assert!(meta.is_file());
        assert_eq!(meta.mode() & 0o077, 0, "nobody else can open it");
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    #[ignore = "needs root on macOS"]
    fn installing_over_a_binary_gives_a_new_root_owned_file_without_the_sources_access_list() {
        let dir = scratch("rootcopy");
        let (from, bin) = (dir.join("from"), dir.join("bin"));
        std::fs::write(&from, b"new").unwrap();
        std::os::unix::fs::chown(&from, Some(501), Some(20)).unwrap();
        let acl = Command::new("/bin/chmod")
            .args(["+a", "everyone allow write"])
            .arg(&from)
            .status()
            .unwrap();
        assert!(acl.success());
        std::fs::write(&bin, b"old").unwrap();
        let mut running = std::fs::File::open(&bin).unwrap();

        copy_into_place(&from, &bin).unwrap();

        let meta = std::fs::symlink_metadata(&bin).unwrap();
        assert_eq!(
            (meta.uid(), meta.gid(), meta.mode() & 0o7777),
            (0, 0, 0o755)
        );
        let ls = Command::new("/bin/ls")
            .arg("-le")
            .arg(&bin)
            .output()
            .unwrap();
        // An access list is printed as extra lines under the file.
        assert_eq!(String::from_utf8_lossy(&ls.stdout).lines().count(), 1);
        // Replaced, not overwritten: a running daemon keeps the file it was started from.
        let mut old = String::new();
        std::io::Read::read_to_string(&mut running, &mut old).unwrap();
        assert_eq!(old, "old");
        assert_eq!(std::fs::read(&bin).unwrap(), b"new");
        std::fs::remove_dir_all(&dir).unwrap();
    }
}
