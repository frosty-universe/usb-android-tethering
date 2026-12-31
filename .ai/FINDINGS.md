# Findings, 2026-12-23

All were found by reading the code; "fixed" means fixed and covered by the checks in
`VERIFICATION.md`, not confirmed on a phone. Commits are on `claude/elegant-heisenberg-8j7ufc`.

| Pri | Finding | Commit |
|---|---|---|
| P0 | #12: a skipped adb attempt used up a turn, so phones kept landing on the USB function that stalls; an NCM phone claimed by macOS without an interface was never recovered | `cc91496` `372f92f` `9bd55d4` `06a7c6f` |
| P1 | A failed `scutil` query was read as "service deleted" or "address lost" | `cc91496` `01165aa` |
| P1 | The service order could be written back incomplete | `14c34da` |
| P1 | A hung `adb`, `ioreg` or `scutil` blocked the daemon | `372f92f` `06a7c6f` `14c34da` |
| P1 | Two starts at once, or a start during crash cleanup, could remove each other's interfaces | `14c34da` `01165aa` |
| P1 | NCM alignment was applied to the wrong offset; odd values dropped full-size frames | `f9b6fec` |
| P1 | `install` failed without `/Library/PrivilegedHelperTools`; a failed update could leave no service | `0398cae` |
| P1 | Docs did not say that `brew upgrade` leaves the service on its old binary | `21a3c5e` |
| P1 | `install` could copy the source file's owner and access list onto the root program (macOS clone) | "Harden against hostile USB devices" |
| P1 | `adb` was checked at one path and run by another; writable parent directories were not checked | same |
| P2 | USB device name printed with control codes; overlapping NCM datagrams multiplied; unbounded DHCP queue; log file link race | same |
| P2 | `serde` 1.0.229 had been yanked | version 0.3.0 commit |
| P2 | DHCP check waited 4 s before resending and restarted from scratch | `dd05c3d` |
| P2 | Mutex and allocation per USB send; default thread priority | `bd42b64` `74d9279` |
| P2 | Data in a timed-out USB transfer was dropped; a failing endpoint could spin | `bd42b64` |
| P2 | BPF open hid the real error; truncated captures were forwarded | `6d41305` |
| P2 | RNDIS keepalive unanswered, invalid MAC accepted, last message not padded | `f9b6fec` |
| P2 | Log file: symlink, rotation and closed-pipe problems | `0398cae` |
| P2 | Installer, benchmark, release and tap script defects | `a128f65` `805dafc` |
| P3 | Website contrast, focus, narrow-screen and copy-button defects | `78bf99e` |

## Second round (also in 0.3.0)

| Pri | Finding | Commit subject |
|---|---|---|
| P2 | A stop or replug while a session ended waited out the retry delay (2 to 60 s) | "Do not sleep through a stop or a replug" |
| P2 | A live tether whose program file was deleted read as not running. Found on real macOS | "Recognise a running tether whose program file was deleted" |
| P2 | A deleted log file was never recreated; direction controls could disguise a log line | "Escape direction controls in log lines" |
| P2 | `install` could start a second job beside a foreground run | "Tell the user what to do next in CLI output" |
| P2 | A status file removed while waiting was not written again | "Do not sleep through a stop or a replug" |
| P2 | The installer found missing tools only after the download, and depended on the rate-limited API | "Make the installer check first" |
| P3 | USB buffers were moved in a way Rust's aliasing model does not allow | "Keep transfer buffers valid across moves" |

## Third round (also in 0.3.0)

Three auditors: local privilege boundary, hostile phone and network, connection and retry logic. Found by reading; none was reported by a user.

| Pri | Finding | Commit subject |
|---|---|---|
| P2 | `adb`, run as the console user, kept the controlling terminal of whoever ran `sudo` | "Bound launchctl calls, detach adb from the terminal" |
| P2 | A hung `launchctl` hung `install` and `uninstall` | same |
| P2 | After a change of network location the service was missing and DHCP never ran | "Recover from dead ends in connecting and cleanup" |
| P3 | A failing phone shut out a second; a removed `feth7070` was never recreated; `ifconfig` had no time limit | same |
| P3 | Release tests ran with a write token | "Bound launchctl calls, detach adb from the terminal" |
| P3 | USB transfer queues relied on their caller to keep the device handle open | "Keep the USB handle open for as long as transfers use it" |
| P3 | A phone still connecting to adb used up a turn | "Reuse one time limit helper" |

`scutil` committing after a failed `get` was examined and is harmless: both commands read the same snapshot.

Open items are in `TASK_BACKLOG.md`.
