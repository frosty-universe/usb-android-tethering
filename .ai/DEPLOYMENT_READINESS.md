# Release readiness

**Not ready to tag.** The code passes its automated checks, but this release changes how phones are
recovered and nothing in it has been tried on hardware.

| Gate | State |
|---|---|
| Automated checks | See `VERIFICATION.md` |
| Hardware test (steps in `NEXT_SESSION.md`) | Blocked: no Mac or phone here |
| Before/after performance numbers | Not measured |
| Version bump and dated changelog section | Not done; owner's decision |
| Rollback | Check out the previous tag, build it, and run its `install` as root; no data format changed |

Tagging publishes a release, so it needs the owner's approval.
