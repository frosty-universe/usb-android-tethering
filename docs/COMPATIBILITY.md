# Compatibility

`usb-android-tethering` is a userspace program. It uses only facilities that every supported macOS release provides: `feth` interfaces, BPF devices, `scutil` preferences, launchd and libusb. It contains no kernel extension and no architecture-specific code beyond libusb's own.

The short version: **if macOS runs on your Mac, this tool runs on your Mac.** It follows macOS, not a fixed hardware list.

## macOS versions

The project supports macOS 11 and later. An Apple silicon build has a deployment target of 11.0 (`minos 11.0` in its `LC_BUILD_VERSION` load command); an Intel build gets Rust's older default, 10.12, which does not mean older releases are supported. The releases below are the ones the project documents.

| macOS | Latest release | Macs | Status |
|---|---|---|---|
| **27 Golden Gate** | 27.2.1 | Apple silicon only | Builds, tests and CLI verified on 27.2. First Apple-silicon-only release. |
| **26 Tahoe** | 26.7.3 | Apple silicon and four Intel models | Verified end to end with a Samsung phone. Last release for Intel Macs. |
| **15 Sequoia** | 15.8.3 | Apple silicon and Intel | Supported. |
| **14 Sonoma** | 14.8.9 | Apple silicon and Intel | Supported. Apple no longer ships regular updates for it. |
| **11 Big Sur to 13 Ventura** | (final releases) | Apple silicon and Intel | Expected to work, but not part of the documented test matrix. |

Nothing in the code branches on the macOS version. The features it depends on (`feth`, BPF, SystemConfiguration preferences, `launchctl bootstrap`) have existed for far longer than macOS 11.

Version numbers are from [Apple's security releases page](https://support.apple.com/en-us/100100).

## Apple silicon

Every Apple silicon Mac runs every macOS release from its introduction onward, and this tool runs on all of them. Nothing in the code depends on the CPU family: it uses `feth`, BPF, `scutil` and libusb, which behave the same on an M-series Mac and on the A-series MacBook Neo.

macOS 27, the current release, covers these families: M1, M2, M3, M4, M5 and M6 (with their Pro, Max and Ultra variants), plus the A18 Pro in the 13-inch MacBook Neo. The full model list is on [Apple's macOS 27 compatibility page](https://support.apple.com/en-us/127255).

## Intel Macs

| Model | Notes |
|---|---|
| MacBook Pro 16-inch (2019) | Supported through macOS 26 |
| MacBook Pro 13-inch (2020, four Thunderbolt ports) | Supported through macOS 26 |
| iMac (2020) | Supported through macOS 26 |
| Mac Pro (2019) | Supported through macOS 26 |

Releases attach no binary. Homebrew and `install.sh` compile the tagged source for the Mac they run on, Apple silicon or Intel. There is no Rosetta requirement.

## What the binary needs

- macOS 11 or later.
- Root for `run`, `install`, `uninstall` and `cleanup`. `status`, `devices` and `probe` need no root.
- A free `/dev/bpfN` device (the first 256 are tried).
- The `feth7070` and `feth7071` interface names to be free. They are fixed so leftovers are recognisable.
- For the optional automatic tethering switch: USB debugging on the phone, Android 9 or later, and a trusted `adb` binary.

## Phones and protocols

Detection is by USB interface class, not a model list. A phone does not have to be listed to work.

| Phone / protocol | Handled by | Status |
|---|---|---|
| Android with **RNDIS** (Samsung, Xiaomi, OnePlus, OPPO/realme, vivo, Huawei/Honor, Motorola, Sony, LG, Nokia/HMD, ASUS, ZTE, Lenovo, Fairphone and others) | **This tool**, always | Verified end to end on Samsung. macOS has no RNDIS driver, so there is no alternative. |
| Android with **CDC-NCM** (Pixel 6 and later, newer phones) | macOS's built-in driver if it claims the phone, otherwise **this tool** | The native path works on macOS. The userspace fallback is unit-tested only. If macOS claims the phone but creates no interface, see the [FAQ](FAQ.md#my-pixel-or-other-newer-phone-uses-ncm-does-it-need-this-tool); that path is not verified on hardware. |
| Devices with **CDC-ECM** | macOS's built-in driver if it claims it, otherwise **this tool** | Unit-tested only. |
| iPhone / iPad | macOS Personal Hotspot | Built into macOS. `devices` identifies it. |

The NCM/ECM userspace fallback has not been tested on hardware, because no phone that macOS declines to claim was available. If yours is one, open a device report with `usb-android-tethering devices --json` and the connection log.

## USB and network requirements

- **USB 2.0 High-Speed or better.** A USB 1.1 port works but is far slower than the phone's connection. Charge-only cables carry no data and will not work.
- **A data cable** that exposes the phone's USB network function. Some cheap cables expose only power.
- **IPv4.** The bridge carries IPv4 and ARP only. IPv6 is not available over the tether, by design.

## Not compatible

- **iOS devices as tethering targets.** macOS handles Personal Hotspot natively; this tool does not drive it.
- **Phones whose tethering interface is claimed by another driver** (an old HoRNDIS or DroidTether install, for example). Remove the other driver. The tool tries to detach an RNDIS holder, which may not succeed, and never detaches NCM or ECM drivers.
- **Windows, Linux or BSD.** The program uses macOS-only interfaces (`feth`, BPF, `scutil`, launchd).
