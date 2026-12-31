# usb-android-tethering

Android USB tethering for macOS 11 and later, on Apple silicon and Intel. The driver runs in userspace, with no kernel extension, and the phone shows up as a wired Ethernet network.

[![CI](https://github.com/frosty-universe/usb-android-tethering/actions/workflows/ci.yml/badge.svg)](https://github.com/frosty-universe/usb-android-tethering/actions/workflows/ci.yml)
[![Release](https://img.shields.io/github/v/release/frosty-universe/usb-android-tethering?sort=semver)](https://github.com/frosty-universe/usb-android-tethering/releases/latest)
[![License](https://img.shields.io/badge/license-MIT%20OR%20Apache--2.0-blue.svg)](#license)

[Website](https://frosty-universe.github.io/usb-android-tethering/) · [فارسی](README.fa.md) · [Get online](#get-online) · [Troubleshooting](#troubleshooting) · [Update and uninstall](#update-and-uninstall) · [FAQ](docs/FAQ.md) · [Wiki](https://github.com/frosty-universe/usb-android-tethering/wiki)

[![The website: the install command beside a phone connected to a Mac](docs/screenshots/home-en.png)](https://frosty-universe.github.io/usb-android-tethering/)

## Get online

You need a USB **data** cable and either [Homebrew](https://brew.sh) or [Rust](https://rustup.rs) 1.88+.

**1. Install** (builds from source):

```sh
brew install frosty-universe/usb-android-tethering/usb-android-tethering
sudo usb-android-tethering install
```

Without Homebrew (needs Rust 1.88+ and the Xcode Command Line Tools, `xcode-select --install`; run it without `sudo`, it asks for your password when needed):

```sh
curl -fsSL https://raw.githubusercontent.com/frosty-universe/usb-android-tethering/main/install.sh | sh
```

This installs to `/Library/PrivilegedHelperTools`, which is not on your `PATH`. Wherever this page says `usb-android-tethering`, type `/Library/PrivilegedHelperTools/usb-android-tethering`.

**2. Connect** the phone and turn on **USB tethering** (search Android settings for it).

**3. Check:**

```sh
usb-android-tethering status
```

A line starting `Tether: online` means you are connected. The phone goes ahead of Wi-Fi, so the Mac uses its mobile data; `--no-primary` changes that. The network is named **USB Android Tethering** in System Settings → Network. The background service starts at boot and reconnects when you replug.

## Troubleshooting

Start with `usb-android-tethering status`: when something needs doing, it prints a `Next:` line.

| Symptom | What to do |
|---|---|
| `command not found` | Use `/Library/PrivilegedHelperTools/usb-android-tethering`. |
| `no phone with USB tethering on` | Turn USB tethering on again. Try another cable (charge-only cables carry no data) and port. |
| `status` stays `connecting`, or the address is `169.254.x.x` | Check that the phone has mobile data. Turn tethering off and on. |
| `online`, but no internet | Check the phone's mobile data. If a VPN was already connected, reconnect it. |
| `Access denied` in the log | Another driver holds the phone, often an old HoRNDIS or DroidTether. Remove it and replug. |
| `macOS never created a network interface` | Turn on USB debugging and install `adb` (`brew install android-platform-tools`), or replug. [Details](docs/FAQ.md#my-pixel-or-other-newer-phone-uses-ncm-does-it-need-this-tool). |
| `allow USB debugging on the phone` | Tap **Allow** on the phone. |
| Something is left over after a crash | `sudo usb-android-tethering cleanup` |

Still stuck? Run `usb-android-tethering diagnose` (0.3.0 or later). It prints a privacy-safe report. Paste it into a [bug report](https://github.com/frosty-universe/usb-android-tethering/issues/new/choose) with the log from `/var/log/usb-android-tethering.log`. Remove serial numbers and IP addresses from the log first.

## Update and uninstall

Update with `brew upgrade`, then run `sudo usb-android-tethering install` again: the service runs its own copy of the program. Without Homebrew, run the install script again.

```sh
sudo usb-android-tethering uninstall --purge
```

This removes the service, the network entry and the installed program; `--purge` also deletes the logs. With Homebrew, then run `brew uninstall usb-android-tethering`.

## Commands

| Command | Root | Purpose |
|---|:---:|---|
| `run` | Yes | Connect and keep reconnecting, in the foreground. Also runs with no command |
| `status [--json]` | No | Service state, address, traffic, primary network |
| `devices [--json]` | No | Attached phones and what to do about each |
| `probe` | No | Test USB and DHCP without changing settings. Stop a running tether first |
| `diagnose` | No | Privacy-safe report for bug reports |
| `install` | Yes | Install the background service |
| `uninstall [--purge]` | Yes | Remove it |
| `cleanup` | Yes | Remove leftovers after a crash |

Options for `run` and `install`:

- `--no-primary`: use the phone only when your other networks are down.
- `--no-adb`: never switch tethering on through adb.
- `--once` (`run` only): exit when the phone disconnects.

Options for every command: `-v`, `-vv`, `-q`, `--log-file PATH`.

Exit codes: `0` success or stopped with Ctrl+C, `1` failure, `2` usage error or a log file that cannot be opened, `130` forced quit by a second Ctrl+C.

With USB debugging on and `adb` installed, the tool can switch tethering on by itself. This is optional.

## Compatibility

- RNDIS, which most Android phones use: verified end to end with Samsung in earlier releases.
- CDC-NCM and CDC-ECM: macOS's own driver is used when it claims the phone. This tool's fallback is unit-tested only.
- **0.3.0 has not been tried with a real phone yet.** If it fails, please report it.

Details: [docs/COMPATIBILITY.md](docs/COMPATIBILITY.md).

## How it works

macOS has no RNDIS driver. This program drives the phone over USB and connects it to macOS through a `feth` (virtual Ethernet) pair. macOS handles DHCP, routes and DNS, and VPN clients treat it as wired Ethernet. Only IPv4 and ARP are carried, so IPv6 cannot bypass an IPv4-only VPN.

[TetherKit](https://github.com/XiaoMiku01/TetherKit) is another userspace RNDIS driver for macOS.

## Development

See [CONTRIBUTING.md](CONTRIBUTING.md), [docs/ARCHITECTURE.md](docs/ARCHITECTURE.md) and [docs/PERFORMANCE.md](docs/PERFORMANCE.md).

## Security

The service runs as root to manage network interfaces and settings. It listens on no port (the `adb` server, if used, listens on localhost). Releases attach no prebuilt program. Read [SECURITY.md](SECURITY.md) before installing, and report vulnerabilities privately as described there.

## License

[Apache-2.0](LICENSE-APACHE) or [MIT](LICENSE-MIT), at your option. Not affiliated with Apple, Google or any phone manufacturer.
