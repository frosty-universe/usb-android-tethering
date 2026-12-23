# Verification of 0.3.0, 2026-12-23

| Check | Result |
|---|---|
| `cargo fmt --check` | Verified |
| Clippy for macOS arm64, warnings as errors (cross) | Verified |
| Unit tests on Linux through a libc shim | Verified: 163 passed, 0 failed |
| Fuzzing with overflow checks: NCM, RNDIS, DHCP, Ethernet/IP, USB descriptors, BPF records | Verified: about 41 million mutated inputs, no panic |
| `cargo audit` (1,689 advisories) | Verified: no advisories, no yanked crates |
| shellcheck, `zsh -n`, actionlint | Verified |
| CI on real macOS (Intel, arm64, Rust 1.88) | Required to pass before the merge; see the pull request |
| Website in Chromium, desktop, light and phone width | Verified: no overflow, no script errors |
| Any phone, live `scutil`/`ioreg`/`adb` output, launchd install | Blocked: no Mac or phone |
| Latency, throughput, CPU | Not measured |

The Linux shim stands in for macOS-only system calls, so it proves the logic, not the system behaviour.
No check proves the absence of bugs; an independent security audit has not been done.
