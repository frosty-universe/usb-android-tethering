# Product map

| User goal | Entry point | Code |
|---|---|---|
| Install or update the background service | `install`, `install.sh`, Homebrew | `launchd.rs` |
| Share the phone's connection | plug in, turn on USB tethering | `tether.rs`, `usbnet.rs` |
| Have tethering switched on automatically | USB debugging + `adb` | `adb.rs`, `AdbPolicy` in `tether.rs` |
| Run without installing | `run` | `main.rs` |
| See what is happening | `status`, `devices` (both have `--json`) | `state.rs`, `main.rs` |
| Report a problem | `diagnose` | `diagnose.rs` |
| Test the phone link only | `probe` | `tether.rs` |
| Remove leftovers | `cleanup` | `tether.rs`, `netservice.rs` |
| Uninstall | `uninstall [--purge]` | `launchd.rs` |
