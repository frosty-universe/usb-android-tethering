# Release readiness: 0.3.0

The owner asked for this release on 2026-12-23 and again on 2026-12-24, knowing that it has not been tried on hardware.

| Gate | State |
|---|---|
| Automated checks | See `VERIFICATION.md` |
| Hardware test (steps in `NEXT_SESSION.md`) | Not done: no Mac or phone here |
| Before/after performance numbers | Not measured |
| Rollback | `UAT_VERSION=v0.2.1` with `install.sh`; no data format changed |
| Homebrew tap | Updated by the release job only if the `TAP_TOKEN` secret is set, otherwise by hand (`docs/HOMEBREW.md`) |
