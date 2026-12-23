# Risks

| Risk | Severity | State |
|---|---|---|
| Nothing since `eacbe76` has run with a real phone | High | Accepted by the owner for 0.3.0, stated in the release notes. Test as soon as possible (`NEXT_SESSION.md`) |
| `ioreg` output may differ between macOS versions, so stall detection could misjudge | Medium | Open: hardware test. Unknown output is meant to count as "not stalled" |
| Phones that reject RNDIS while NCM stalls stay offline | Low | Retries back off to every 5 minutes |
| The source archive used by `install.sh` is not signed | Medium | Known, documented in `SECURITY.md` |
| Whole process runs as root | Medium | Known, documented |
| A pre-release tag would publish as "latest" and update the tap | Low | Open: do not push pre-release tags |
