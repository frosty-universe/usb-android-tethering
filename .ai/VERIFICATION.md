# Verification, commit `78bf99e`, 2026-12-23

| Check | Result |
|---|---|
| `cargo fmt --check` | Verified |
| Clippy for macOS arm64, warnings as errors, stable (cross) | Verified |
| Same with Rust 1.88 (cross) | Verified |
| Unit tests on Linux through a libc shim | Verified: 158 passed, 0 failed |
| shellcheck, `zsh -n`, actionlint | Verified |
| CI on real macOS ([run](https://github.com/frosty-universe/usb-android-tethering/actions/runs/51424981519)) | Pending when this was written: see the run |
| Website in Chromium | Verified by the agent that changed it; not repeated |
| Any phone, live `scutil`/`ioreg`/`adb` output, launchd install | Blocked: no Mac or phone |
| Latency, throughput, CPU | Not measured |

The Linux shim stands in for macOS-only system calls, so it proves the logic, not the system behaviour.
