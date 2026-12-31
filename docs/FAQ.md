# FAQ

For fixes to common problems, see [Troubleshooting](../README.md#troubleshooting). See also [COMPATIBILITY.md](COMPATIBILITY.md), [ARCHITECTURE.md](ARCHITECTURE.md) and [SECURITY.md](../SECURITY.md).

## Why doesn't my Mac see my Android phone's USB tethering?

Most Android phones tether with **RNDIS**, a Microsoft protocol that macOS does not implement, so nothing appears on the Mac. This tool supplies the missing driver.

## Is this HoRNDIS?

No. It solves the same problem but shares no code. HoRNDIS is a kernel extension that no longer loads on current macOS. This tool runs in userspace: no kernel extension, no boot-security change, no reboot. The cost is that every frame is copied through the CPU (see [PERFORMANCE.md](PERFORMANCE.md)).

## Will my VPN work over it?

Yes. The tether is a `feth` Ethernet interface, not a `utun` tunnel, which VPN clients commonly skip. If the VPN was connected before the phone, reconnect it once.

## Why IPv4 only?

By design. If IPv6 were bridged, it would bypass a VPN that only tunnels IPv4. So the tether has no IPv6 address, route or DNS, and IPv6-only destinations are unreachable unless your VPN carries IPv6.

## What happens when I unplug the phone, or the Mac sleeps?

On unplug, the session ends and macOS falls back to your other networks. The background service reconnects when the phone returns with tethering on.

The tool does not prevent sleep. After waking, it reconnects when it sees the phone again. If it does not within a few seconds, replug the phone.

## Does it change my DNS, firewall or other networks?

No. It adds one network service, "USB Android Tethering", and macOS configures it: DHCP, routes, DNS and service order. Uninstalling removes that service from every network location.

## Why does it need my password?

`run`, `install`, `uninstall` and `cleanup` create interfaces, open BPF devices or edit network settings, which needs root. `status`, `devices`, `probe` and `diagnose` do not. [SECURITY.md](../SECURITY.md) lists what runs as root and why.

## My Pixel or other newer phone uses NCM. Does it need this tool?

Maybe not. macOS has its own CDC-NCM driver. If it claims the phone, you need nothing else, and `usb-android-tethering devices` says so.

If macOS does not claim the phone, this tool drives it. It waits 4 seconds first and never detaches a native driver.

Sometimes macOS claims an NCM phone but creates no network interface. After about 15 s the tool reports the phone as stalled and, with USB debugging on and `adb` installed, switches it to RNDIS.

The NCM and ECM paths, including this recovery, have not been tested on hardware.

## Do I need USB debugging or adb?

No. Turn on USB tethering by hand and it connects.

With USB debugging on and `adb` installed (`brew install android-platform-tools`), the tool switches tethering on when you plug in (Android 9 or later). Tap **Allow** once on the phone. It tries the USB mode that last worked for that phone, and otherwise mostly `rndis`, sometimes `ncm`. `--no-adb` turns this off.

## Can I use two phones at once?

No. One session runs at a time, RNDIS phones first. A second phone is used only when the first is unplugged or keeps failing.

## Why are the interfaces always `feth7070` and `feth7071`?

So leftovers from a crash are recognisable. Start-up, `cleanup` and the crash guard remove only these names and the tool's one network service.

## Where are the logs?

The background service logs to `/var/log/usb-android-tethering.log`, rotated to `.log.1` at 5 MB. In the foreground, logs go to the terminal. `-v` adds diagnostics, `-vv` per-packet detail, `--log-file PATH` appends to a file you choose.
