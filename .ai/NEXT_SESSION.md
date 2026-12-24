# Next session

**Done:** 0.3.0, two rounds of review and fixes (`FINDINGS.md`). Install, crash cleanup, uninstall and
the network code are tested on real macOS in CI. Check that the `v0.3.0` tag and release exist, and
that the Homebrew tap points at it.

**Blocked:** hardware tests and performance numbers need a Mac and phones.

**Next, on a Mac:**

1. `cargo build --release`, then `sudo target/release/usb-android-tethering run -v`.
2. Samsung or other RNDIS phone: goes online, survives unplug and replug, and Wi-Fi takes over when unplugged.
3. Pixel or other NCM phone that works natively: must be left alone. `devices --json` should reach
   `"native_status": "working"`.
4. The phone from #12, USB debugging on: should be reported as stalled after about 15 s, switched to
   `rndis`, and go online.
5. `sudo … install`, reboot, plug in. (Install and uninstall without a phone are covered by CI.)
6. `scripts/bench.sh before` on v0.2.1 and `scripts/bench.sh after` on v0.3.0; record both in
   `docs/PERFORMANCE.md`.

If step 3 or 4 fails, save the output of `diagnose` with the phone attached and add it as a test case for `parse_ioreg`.
