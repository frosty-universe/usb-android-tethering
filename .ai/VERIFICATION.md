# Verification of 0.3.0, 2026-12-31

| Check | Result |
|---|---|
| `cargo fmt --check`; Clippy for macOS arm64, warnings as errors (cross) | Verified |
| Unit tests on Linux through a libc shim, including the simulated phone | Verified: 190 passed, 0 failed |
| Root tests on real macOS, Intel and Apple silicon: `feth` pair, BPF, kernel filter, ARP and ping through the pair, `scutil` service order, install copy | Verified: 13 passed on each (CI run 51448698209, commit `45218e5`) |
| End-to-end script on both: run, signals, `kill -9`, program replaced or deleted, install, reinstall, uninstall | Verified: every check passed (same run). An earlier run found the deleted-program defect, since fixed |
| Clippy, unit tests and build on real macOS, stable and Rust 1.88 | See the same run |
| Fuzzing (`fuzz/`), overflow checks on | Verified: about 90 million inputs in several runs, no failure; seven planted bugs were all caught |
| shellcheck, `zsh -n`, actionlint, `cargo deny check` | Verified |
| Packing NCM frames of 60 bytes, Linux x86-64 | Measured: 13.7 ns before, 5.3 ns after. Large frames and RNDIS unchanged |
| Website in Chromium | Verified at eight widths from 320 to 1920 px, light and dark: no overflow, contrast at least 4.5:1, no outside requests, no layout shift. Safari not tested |
| Any phone, live `adb`, `ioreg` with a phone attached, sleep and wake | Blocked: no phone |
| Latency, throughput, CPU with a phone | Not measured |

No check proves the absence of bugs; an independent security audit has not been done.
