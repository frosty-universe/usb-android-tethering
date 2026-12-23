# Baseline (commit `eacbe76`, before this work)

| Check | Result |
|---|---|
| `cargo fmt --check` | Verified: clean |
| Clippy, macOS target (cross) | Verified: clean |
| Unit tests on Linux through a libc shim | 80 passed (one needs `plutil`; a stand-in was used) |
| Open pull requests | #15, #16 (dependency updates) |
| Open issues | #11 and #12 (same bug: no recovery when NCM stalls) |
| Throughput, latency, CPU | Not measured: needs a Mac and a phone |
| Code-scanning alerts | Blocked: no permission to read them |
