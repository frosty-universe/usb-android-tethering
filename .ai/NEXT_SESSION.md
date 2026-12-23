# Next session

**Done:** ten areas reviewed and fixed (`FINDINGS.md`), dependency updates from #15 and #16 included,
issues #11/#12 addressed in code, docs and website corrected.

**Blocked:** hardware tests and performance numbers need a Mac and phones.

**Next, on a Mac:**

1. `cargo build --release`, then `sudo target/release/usb-android-tethering run -v`.
2. Samsung or other RNDIS phone: goes online, survives unplug and replug, and Wi-Fi takes over when unplugged.
3. Pixel or other NCM phone that works natively: must be left alone. `devices --json` should reach
   `"native_status": "working"`.
4. The phone from #12, USB debugging on: should be reported as stalled after about 15 s, switched to
   `rndis`, and go online.
5. `sudo … install`, reboot, plug in; then `sudo … uninstall --purge` leaves nothing behind.
6. `scripts/bench.sh before` on v0.2.1 and `scripts/bench.sh after` on this branch; record both in
   `docs/PERFORMANCE.md`.

If step 3 or 4 fails, save `ioreg -r -c IOUSBHostDevice -l -w 0` with the phone attached (remove
serial numbers) and add it as a test case for `parse_ioreg`.
