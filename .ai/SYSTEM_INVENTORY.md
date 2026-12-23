# System inventory

Last updated 2026-12-23. Details live in the linked files; this is the index.

| Part | Where | Notes |
|---|---|---|
| Daemon and CLI | `src/` (Rust 2024, MSRV 1.88) | macOS only; runs as root. Module map: `docs/ARCHITECTURE.md` |
| Dependencies | `Cargo.toml`, `Cargo.lock` | anyhow, clap, ctrlc, libc, log, rusb (vendored libusb), serde_json |
| Installer | `install.sh` | Builds the tagged source; no prebuilt binary |
| Homebrew tap | separate repository | Written by `scripts/brew/update-tap.sh` |
| CI | `.github/workflows/ci.yml` | macOS arm64 and Intel, Rust 1.88, root tests, `scripts/ci/integration.sh`, Linux lint and fuzz |
| Dependency policy | `deny.toml`, `.github/workflows/deny.yml` | Weekly and on lock-file changes |
| Fuzzer | `fuzz/` | Own crate, stable Rust |
| Code scanning | `.github/workflows/codeql.yml` | |
| Release | `.github/workflows/release.yml` | Runs on a version tag |
| Website | `docs/index.html` | Static, GitHub Pages |
| Benchmark | `scripts/bench.sh` | Needs a live tether |

External programs used at run time: `scutil`, `ifconfig`, `launchctl`, `ioreg`, optional `adb`.

Not present: server, database, user accounts, payments, telemetry, cloud infrastructure.
