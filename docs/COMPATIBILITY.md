# Compatibility

The tool needs macOS 11 or later, on Apple silicon or Intel. It uses `feth`, BPF, `scutil`, launchd and libusb, has no kernel extension, and does not branch on the macOS version. Releases attach no binary: Homebrew and `install.sh` build from source on your Mac.

## macOS versions

| macOS | Status |
|---|---|
| 27 | Builds, tests and command line verified on 27.2. No phone test recorded. |
| 26 | Verified end to end with a Samsung phone (before 0.3.0). |
| 14, 15 | Supported; no phone test recorded. |
| 11 to 13 | Expected to work; not part of the documented test matrix. |

**0.3.0 has not been tried with a real phone on any release.** For which Macs run which macOS, see [Apple's security releases page](https://support.apple.com/en-us/100100).

## Phones and protocols

Detection is by USB interface class, not a model list. A phone does not have to be listed to work.

| Phone / protocol | Handled by | Status |
|---|---|---|
| Android with **RNDIS** (most phones) | This tool | Verified end to end on Samsung. Reports for other brands are welcome. |
| Android with **CDC-NCM** (Pixel 6 and later, some newer phones) | macOS's driver if it claims the phone, otherwise this tool | macOS's driver works. This tool's path is unit-tested only. See the [FAQ](FAQ.md#my-pixel-or-other-newer-phone-uses-ncm-does-it-need-this-tool). |
| **CDC-ECM** devices | macOS's driver if it claims the device, otherwise this tool | Unit-tested only. |
| iPhone / iPad | macOS Personal Hotspot | Built into macOS. `devices` identifies it. |

If macOS declines to claim your NCM or ECM phone, please open a device report: no such phone has been available for testing.

## Requirements

- Root for `run`, `install`, `uninstall` and `cleanup` only.
- A free `/dev/bpfN` device and the interface names `feth7070` and `feth7071`.
- A USB data cable. A USB 1.1 port works but is much slower.
- For automatic tethering (optional): USB debugging, Android 9 or later, and an `adb` owned by root or you that others cannot modify.

## Not supported

- Driving an iPhone or iPad. Use Personal Hotspot.
- A phone already held by another driver, such as an old HoRNDIS or DroidTether install. Remove it.
- IPv6 over the tether.
- Windows, Linux or BSD.
