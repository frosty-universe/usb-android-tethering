# Decisions

| Date | Decision | Why |
|---|---|---|
| 2026-12-23 | Switch a stalled NCM phone to RNDIS over adb instead of detaching the macOS driver | Keeps rule 1; detaching would fight the system driver |
| 2026-12-23 | `rndis` gets three turns in four, then the last working function goes first | #12: the strict alternation kept landing on the function that stalls |
| 2026-12-23 | Wait 15 s before calling an NCM phone stalled | Slow phones need time; a wrong switch would break a working link. Not tuned on hardware |
| 2026-12-23 | Instance lock with `flock` | Released by the kernel however the process dies |
| 2026-12-23 | Keep `scutil` subprocesses, now with time limits | Runs a few times per session; a CoreFoundation FFI adds unsafe code for no measured gain |
| 2026-12-23 | Did not add a speculative read before `poll` on BPF | No measurement shows a benefit |
| 2026-12-23 | Repeat the DHCP check every second, not every 4 s | A cable to one phone: the extra packets cost nothing |
| 2026-12-23 | After a failed open, USB changes during the attempt do not skip the retry delay | Opening can itself re-enumerate the phone, which would loop without a pause |
| 2026-12-23 | `diagnose` prints by allow-list | It is posted publicly; an unknown value must not be shown |
| 2026-12-23 | Root tests run in GitHub's macOS runners | The only real macOS available; the script refuses to run outside CI |
| 2026-12-31 | Website: one accent colour that means "connected", self-hosted 11 KB font | Follows the two design skills the owner chose, except their Google Fonts links and serif/terracotta look: the page must load nothing from other servers |
| 2026-12-23 | No new dependencies | None were needed |
| 2026-12-31 | Website direction "Plugged in": one green line, honest test status, breakpoints in em | See `docs/ui-ux/DESIGN.md`. Three reviewers found the old page claimed more than the documentation supports |
| 2026-12-31 | Light theme only; Persian page at `/fa/` beside the English one | The owner asked for a white theme and the Iranian market. English stays at the root: existing links, search results and most users of the project depend on it |
