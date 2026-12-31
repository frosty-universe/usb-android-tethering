# Backlog

| Priority | Task | Why it is open |
|---|---|---|
| P1 | Hardware test: Samsung (RNDIS), Pixel (NCM), the phone from #12 | Needs a Mac and phones |
| P2 | Measure before and after with `scripts/bench.sh` | Needs a live tether |
| P3 | One-shot `devices`/`status` never say "stalled", only "pending" or "working" | They exit before the 15 s have passed. `sessionID` in `ioreg` may hold the attach time; needs a Mac with a phone to confirm |
| P3 | A phone that resets RNDIS without re-enumerating might not recover | Hypothetical; needs a phone |
| P3 | A log on a stalled volume blocks the thread that logs | A logger thread would fix it; no report of it happening |
| P3 | A USB product name containing a line break might forge "has an interface" in `ioreg` output | Only affects hints and the adb switch; needs a Mac to see whether `ioreg` escapes it |
