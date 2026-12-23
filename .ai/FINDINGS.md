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

Open items are in `TASK_BACKLOG.md`.
