# Backlog

| Priority | Task | Why it is open |
|---|---|---|
| P1 | Hardware test: Samsung (RNDIS), Pixel (NCM), the phone from #12 | Needs a Mac and phones |
| P2 | Measure before and after with `scripts/bench.sh` | Needs a live tether |
| P2 | Mark pre-release tags as such in `release.yml` and keep them out of the tap | Not requested; no such tag exists |
| P3 | Stopping can take up to 5 s if every USB send is stuck | Rare; the phone must be wedged |
| P3 | RNDIS command loop can end before its 5 s deadline (100-iteration cap) | No report of it happening |
| P3 | `scutil` commits even when an earlier command in the script failed | Errors are detected and retried afterwards |
| P3 | `install` fails if the job was disabled with `launchctl disable` | Needs a decision: enabling it overrides the user |
| P3 | One-shot `devices`/`status` never say "stalled", only "pending" or "working" | They exit before the 15 s have passed |
