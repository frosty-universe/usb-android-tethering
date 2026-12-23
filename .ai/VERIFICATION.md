# Verification of the unreleased changes after 0.3.0, 2026-12-23

| Check | Result |
|---|---|
| `cargo fmt --check`; Clippy for macOS arm64, warnings as errors (cross) | Verified |
| Unit tests on Linux through a libc shim, including the simulated phone | Verified: 186 passed, 0 failed |
| Root tests on real macOS 15 (Intel): `feth` pair, BPF, kernel filter, ARP and ping through the pair, `scutil` service order, install copy | Verified: 13 passed (CI run 51446694962) |
| End-to-end script on real macOS 15 (Intel): run, signals, `kill -9`, install, reinstall, uninstall | Verified except one defect it found (program file deleted while running); fixed in the next commit, whose CI run is the proof |
| The same on Apple silicon | See the CI run of the latest commit |
| Fuzzing (`fuzz/`), overflow checks on | Verified: about 90 million inputs in several runs, no failure; seven planted bugs were all caught |
| shellcheck, `zsh -n`, actionlint, `cargo deny check` | Verified |
| Packing NCM frames of 60 bytes, Linux x86-64 | Measured: 13.7 ns before, 5.3 ns after. Large frames and RNDIS unchanged |
| Website in Chromium, five widths, light and dark | Verified by the agent that changed it; Safari not tested |
| Any phone, live `adb`, `ioreg` with a phone attached, sleep and wake | Blocked: no phone |
| Latency, throughput, CPU with a phone | Not measured |

No check proves the absence of bugs; an independent security audit has not been done.
