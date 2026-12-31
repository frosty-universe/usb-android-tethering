# Changelog

All notable changes to this project are documented in this file.

The format is based on [Keep a Changelog](https://keepachangelog.com/en/1.1.0/), and this project adheres to [Semantic Versioning](https://semver.org/spec/v2.0.0.html).

## [Unreleased]

### Changed

- Error messages say what to do next: when tethering is off, when the phone gives no address, when every BPF device is busy, and when the background service is already running. `--help` points to `status`.
- The website says that 0.3.0 has not been tried with a real phone, that the phone goes ahead of Wi-Fi, what runs as root, and how to update, remove and fix the tool. The comparison with TetherKit follows its current README. It no longer names phone brands nobody has tested. There is a page for broken links.
- The website is light only, and has a Persian page for readers in Iran. `README.fa.md` is a Persian guide.
- The website's pages allow no scripts, styles or requests other than their own.
- The README and Homebrew guide no longer put a comment after a command you copy.

## [0.3.0] - 2026-12-31

Checked by unit tests, fuzzing of every parser that reads phone data, and install, crash and uninstall tests on real Intel and Apple silicon Macs. **This version has not been tried with a real phone yet.** If it misbehaves, please [report it](https://github.com/frosty-universe/usb-android-tethering/issues) and go back to v0.2.1.

### Added

- **`diagnose`**, a report about the Mac and the phone that is safe to paste into a public bug report. It leaves out serial numbers, addresses and the names of devices, networks and people.
- `status` ends with a `Next:` line when something needs doing, and `--help` lists the exit codes.
- Tests on real macOS as root: the network interfaces, the network service, and install, crash and uninstall of the background service. Also a simulated phone, a permanent fuzzer (`fuzz/`) and a weekly dependency check.

### Security

- `install` copies only the program's contents into a new root-owned file. The old copy could keep the original file's owner and access list on macOS, which left a moment in which that user could change a program about to run as root.
- `adb` is run from the exact path that was checked, and only from directories that other users cannot write to.
- A hostile USB device can no longer send terminal control codes through its name, turn one NCM block into thousands of frames, or fill memory with queued DHCP replies.
- The log file cannot be swapped for a link between the check and the open.
- `serde` updated from 1.0.229, which its authors withdrew, to 1.0.230. `cargo audit` reports nothing.
- `adb` runs without access to the terminal the tether was started from. Someone who could replace that user's `adb` could otherwise have typed commands into another user's `sudo` shell.
- Releases are tested in a job that has no write access; publishing runs in a separate one.
- Phone names and log text can no longer use Unicode direction controls to disguise what a line says.

### Fixed

- **Phones that stall on NCM recover** ([#12](https://github.com/frosty-universe/usb-android-tethering/issues/12)). An adb attempt that never reached the phone no longer uses up a turn, is logged, and is retried after about 2 s. The USB function that last worked for a phone is tried first; otherwise `rndis` gets three turns out of four. If macOS claims an NCM phone but creates no network interface within about 15 s, `devices` and the log say so and the phone is switched to RNDIS over adb.
- A hung or very chatty `adb`, `ioreg`, `scutil`, `ifconfig` or `launchctl` can no longer block the daemon, `install` or `uninstall`.
- The tether connects again after you switch to another network location. The network service was missing there, so macOS never asked for an address.
- With two phones plugged in, one that keeps failing (for example because another program holds it) no longer shuts out the other.
- If something removes the `feth7070` interface, it is created again instead of restarting DHCP on it for ever.
- The network service order is never written back incomplete, and a failed `scutil` query is no longer taken for a deleted service or a lost address.
- Two instances starting together, or a start during crash cleanup, can no longer remove each other's interfaces.
- NCM: the phone's alignment remainder applies to the datagram's payload, and odd alignment values no longer drop full-size frames.
- RNDIS: device keepalives are answered, invalid phone MAC addresses are rejected, and the last message in a transfer is padded to the phone's alignment.
- Data that arrives in a USB transfer as it times out is delivered instead of dropped, and an endpoint that keeps failing ends the session instead of spinning.
- NCM and ECM receive buffers are a multiple of the USB packet size, so a full last packet cannot overflow them.
- Stopping no longer waits up to 5 s when the phone has stopped taking data, and a slow RNDIS phone gets the full 5 s to answer.
- `install` works again after `launchctl disable`, and suggested commands use the path the program was started with.
- BPF errors report the real cause, and truncated captures are dropped instead of sent on.
- `install` creates `/Library/PrivilegedHelperTools` when it is missing, refuses it if it is a symlink, and restores the previous service if the new one does not start.
- Log rotation no longer follows symlinks, and output to a closed pipe no longer panics.
- `install.sh` runs nothing if its download is cut short, and prints the full path of the installed command. `bench.sh` measures the daemon rather than its `sudo` wrapper.
- Documentation, the website's example output and its preview image corrected where they no longer matched the program.
- A stop, or a phone plugged back in, while a session was ending is acted on at once. It could wait out the retry delay of 2 to 60 s.
- `status` works again after its file was removed while waiting for a phone.
- A tether whose program file was deleted while it ran is still recognised. `status` said it was not running. Found by the new tests on a real Mac.
- A log file that was deleted or moved is created again, instead of the log growing unseen.
- `install` refuses while a foreground run is active even if the service is already installed, and gives the old service up to 30 s to stop.
- `devices --json` prints JSON when USB cannot be read.
- Unplugging during the DHCP check is no longer reported as tethering being off.
- The log says which `adb` was refused and why, and the `adb` server no longer keeps the folder you started from busy.
- `install.sh` checks for Rust, the Xcode Command Line Tools and a way to ask for the password before it downloads and builds, does not depend on GitHub's rate-limited API, and gives up on a stalled download.
- `bench.sh` rejects runs that did not go through the phone.
- Website: install commands are no longer cut off, and copy buttons have their styling back.

### Changed

- **Faster connection.** The DHCP readiness check is repeated after 0.5 s and then every second instead of every 4 s, and the address macOS obtains is noticed within about 100 ms instead of up to 500 ms.
- The USB and transmit threads run at macOS's interactive priority, and the transmit queue no longer locks a mutex or allocates per transfer.
- DHCP restarts after a lost address back off from 30 s to 5 minutes, because each one disturbs other network clients.
- `devices --json` reports `native_status` for phones that a macOS driver has claimed.
- Every dependency is at its newest version that supports Rust 1.88, including `libc` 0.2.192, `ctrlc` 3.5.4 and `serde_json` 1.0.158. `codeql-action` is at 4.39.7.
- A pre-release tag is published as a pre-release and leaves the Homebrew tap alone.
- NCM packets are packed without divisions: about 5 ns instead of 14 ns for a small frame (measured on Linux, x86-64).
- `bench.sh` downloads three times and reports medians.
- The website has a new design: one accent colour, thin rules instead of cards, no blur or gradients. The page is about 11 KB compressed plus an 11 KB font, and still loads nothing from other servers.
- README and FAQ are shorter and start with installing and troubleshooting.

## [0.2.1] - 2026-11-20

### Changed

- Releases remain source-only. `install.sh` and Homebrew build the tagged source.
- Root daemon installation uses `/Library/PrivilegedHelperTools`, independent of Homebrew's prefix.
- Release builds use abort-on-panic for a smaller optimized daemon.

### Fixed

- Hardened BPF, RNDIS, DHCP, ECM framing, service-order validation and shutdown paths.
- Corrected full-MTU CDC-ECM transmit handling.
- CI validates every shell script independently.

## [0.2.0] - 2026-11-16

### Changed

- Dependencies refreshed to current releases compatible with the Rust 1.88 minimum: `libc` 0.2.191, `log` 0.4.35, `serde_json` 1.0.154, plus transitive updates.
- README: concise macOS compatibility and install guidance for Apple silicon and supported Intel Macs.
- Comments: decorative section banners removed and long notes cut to one or two lines. No code changes.

### Added

- **Homebrew tap, live.** `brew install frosty-universe/usb-android-tethering/usb-android-tethering` builds the tagged source from [the published tap](https://github.com/frosty-universe/homebrew-usb-android-tethering); `brew audit --strict --new` passes. The release workflow updates the tap on every version tag when a `TAP_TOKEN` secret is set, and docs/HOMEBREW.md documents the manual path. See docs/HOMEBREW.md.
- **Installer improvements.** `install.sh` now takes `--help` and `--uninstall`, rejects unknown options, builds a selected `UAT_VERSION=vX.Y.Z` from source, and prints actionable failures.
- `scripts/check-install.sh`, a no-root check that downloads a release source archive and verifies its tag metadata.
- `.env.example`. The real `.env`, `CLAUDE.md` and `AGENTS.md` are gitignored; `AGENTS.md` points at `CLAUDE.md`, which `scripts/merge-claude-md.sh` maintains from `scripts/claude-antislop.md` behind a hash guard that never overwrites local edits.
- docs/COMPATIBILITY.md and docs/FAQ.md.
- Compatibility pages cite Apple's published latest releases (27.2.1, 26.7.3, 15.8.3, 14.8.9) with source links, keep the four Intel models that reach macOS 26, and separate hardware verification from unit and smoke tests.

### Fixed

- A failed USB setup could leave an interface claimed until the handle was dropped; both interfaces are now released on every error path.
- `RxRing::start` leaked its transfers if a later submit failed; the ring is now dropped, which cancels and frees them.
- Hardened the engine and protocol paths against panics from device-controlled input, and added tests for state, logging, guard, NCM/RNDIS packing, scutil parsing and BPF record parsing (80 tests).

## [0.1.0] - 2026-09-27

First public release.

### Added

- **Userspace USB tethering driver** for Android on macOS (Apple Silicon and Intel). No kernel extension, no SIP changes.
- **Universal protocol support.**
  - RNDIS, with Linux `rndis_host` interface matching (including the `EF/01/01` variant), packet-filter fallbacks and destination-MAC fixup.
  - CDC-NCM (NTB16) and CDC-ECM, for phones macOS's native driver doesn't claim, never detaching a native driver.
  - The data interface is found through the CDC Union descriptor.
  - A stable host MAC per phone.
- **Native network integration.** The phone appears as a real Ethernet interface (`feth` pair) backed by the network service "USB Android Tethering". macOS runs DHCP, routing and DNS itself, and ranks it by service order.
- **VPN compatibility.** It uses a real Ethernet interface rather than a `utun` tunnel, and bridges IPv4 and ARP only so IPv6 can't bypass a VPN.
- **High-throughput, low-overhead data path.**
  - Asynchronous libusb I/O: 8 queued receive transfers and 8 pipelined transmit transfers.
  - RNDIS multi-packet aggregation within the phone's announced limits.
  - A kernel BPF filter.
  - Allocation-free transmit packing.
  - Event-driven threads with no idle polling.
- **Background service** (`install` / `uninstall`) using launchd. It starts at boot, reacts to USB hotplug, and reconnects automatically.
- **Durability.**
  - A crash guard process (kqueue).
  - Cleanup at start-up and a `cleanup` command.
  - Self-healing if the network service is deleted or DHCP fails (the link is brought up only after the data path is wired, so macOS's first DHCP exchange can't be lost).
  - Exponential backoff on repeated failures.
  - Safe reinstall over a running daemon.
- **Diagnostics.** `status` and `devices` (both with `--json`), and `probe` for testing the link without root. Hints for phones with tethering off, CDC-NCM phones and iPhones.
- **Optional automatic tethering switch** through `adb` (USB debugging, Android 9+). It alternates between the `rndis` and `ncm` gadget functions, and adb runs as the logged-in console user, never as root.
- **Logging.** Leveled (`-v`, `-vv`, `-q`), coloured (honours `NO_COLOR`), optional file output with 5 MB rotation.
- **One-command installer** (`install.sh`). It downloads the latest tagged source, builds it for the current Mac, and installs the service. `--uninstall` removes everything.
- **Automated releases.** A version tag tests and publishes release notes without attaching an executable.
- **Documentation:** README with a step-by-step guide, architecture, performance methodology, contributing guide, security policy.
- **Continuous integration** on Apple Silicon and Intel runners and on the minimum supported Rust version (1.88).

[Unreleased]: https://github.com/frosty-universe/usb-android-tethering/compare/v0.3.0...HEAD
[0.3.0]: https://github.com/frosty-universe/usb-android-tethering/releases/tag/v0.3.0
[0.2.1]: https://github.com/frosty-universe/usb-android-tethering/releases/tag/v0.2.1
[0.2.0]: https://github.com/frosty-universe/usb-android-tethering/releases/tag/v0.2.0
[0.1.0]: https://github.com/frosty-universe/usb-android-tethering/releases/tag/v0.1.0
