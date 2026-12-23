# Backlog

| Priority | Task | Why it is open |
|---|---|---|
| P1 | Hardware test: Samsung (RNDIS), Pixel (NCM), the phone from #12 | Needs a Mac and phones |
| P2 | Measure before and after with `scripts/bench.sh` | Needs a live tether |
| P3 | `scutil` commits even when an earlier command in the script failed | Errors are detected and retried afterwards |
| P3 | One-shot `devices`/`status` never say "stalled", only "pending" or "working" | They exit before the 15 s have passed |
