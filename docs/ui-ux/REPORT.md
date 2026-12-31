# Website redesign report

> **Later the same day** the site became light only, moved its styles and script into shared files, and gained a Persian page. The sizes, scores and dark theme below describe the version before that. Checks of the current version: three pages, 10 widths, normal and doubled text, light and dark system settings (120 combinations): no sideways scrolling, text contrast at least 6.2:1, no request to another server, no Content-Security-Policy violation, axe reports nothing. Chromium only. The Persian text has not been reviewed by a native editor.

31 December 2026. Design guide: [DESIGN.md](DESIGN.md). Three reviewers (design research, user experience, front-end engineering) audited the old page separately, then reviewed the new one, then rechecked the fixes.

## What was wrong and what changed

| Severity | Before | Now |
|---|---|---|
| P0 | The page never said that 0.3.0 is untested with a real phone | Stated under the install command and in the TetherKit table |
| P1 | It claimed more than the documentation supports: untested phone brands, reconnecting after sleep, NCM and ECM as plain "Yes" | Claims match the README, `docs/` and the code |
| P1 | Nothing about root, updating, removing or fixing problems | Sections "If it doesn't connect" and "Before you enter your password" |
| P1 | Nothing said that the phone goes ahead of Wi-Fi and uses mobile data | Stated in the steps, the features and the README |
| P1 | On a phone, this tool's column in the tables was off-screen | Every column fits from 320 px up |
| P1 | Script users got "command not found" with no explanation | Full path in Help; script steps for update and removal |
| P1 | The drawing sat below the first screen | In the first screen from 900 px |
| P2 | TetherKit's column had no source and left out its app and speed test | Rewritten from its README and license |
| P2 | Large text overflowed; printing, forced colours, jump links and list semantics had faults | Fixed |
| P2 | No page for broken links | `docs/404.html` |

The command line's error messages now say what to do next. JSON keys and exit codes are unchanged.

## Coverage

| Surface | Audited | Changed | Checked |
|---|:-:|:-:|---|
| `docs/index.html` | Yes | Rewritten | 9 widths from 320 to 1920 px and landscape, dark and light |
| `docs/404.html` | New | New | Same widths and themes |
| `docs/og-image.png` | Yes | Redrawn | 1280 and 600 px |
| Command-line messages | Yes | 6 messages | Unit tests |
| `README.md`, `docs/FAQ.md`, `docs/HOMEBREW.md` | Yes | Small fixes | Links and anchors |
| `install.sh` | Yes | No | Not needed |

## Measurements

Chromium on a local server, so these are laboratory values, not visitors' experience.

| Check | Before | After |
|---|---|---|
| axe rule violations (2 widths, 2 themes) | 1 | 0 |
| Page size, gzip | 10.7 KB | 11.9 KB |
| Requests, all from this site | 2 | 2 |
| Largest contentful paint, 1280 / 390 px | 76 / 68 ms | 72 / 68 ms |
| Same, slow 3G-like network and 4× slower processor | 2.20 / 2.24 s | 2.22 / 2.22 s |
| Layout shift, slow network | up to 0.0031 | 0.0008 |
| Sideways scrolling at 320 px with doubled text | Yes | No |
| Rust unit tests | 190 pass | 190 pass |

## Scores

Given by the reviewers after the final recheck. They are judgements, not measurements.

| Category | Weight | Before | After |
|---|--:|--:|--:|
| Visual sophistication | 12 | 7 | 9 |
| Originality | 8 | 5 | 6 |
| Typography | 8 | 5 | 6 |
| Layout | 8 | 5 | 6.5 |
| Consistency | 8 | 6 | 7 |
| User experience | 12 | 6 | 10 |
| Mobile | 10 | 6 | 8.5 |
| Interaction | 7 | 5 | 6 |
| Accessibility | 9 | 6 | 8 |
| Performance | 7 | 6.5 | 6.5 |
| Content | 4 | 2 | 3 |
| Engineering | 7 | 5 | 6 |
| **Total** | **100** | **64.5** | **82.5** |

The target was 95. It was not reached, and part of the gap cannot be closed without the checks below.

## Not verified

- **Safari, Firefox and VoiceOver.** Only Chromium was available. Safari matters most: check the cable animation and Tab order there.
- **A real phone** with 0.3.0.
- Real visitors: no field data, no user test. INP was not measured.
- Full WCAG 2.2 AA conformance. Automated checks and keyboard tests cover only part of it.

Known and left: the lower half of the page is long and mostly text, and two sections in a row use the same list layout.

## Research

External material was read as data. None of its scripts were run and no dependency was added.

| Repository | Inspected | Decision | Why |
|---|---|---|---|
| [anthropics/skills](https://github.com/anthropics/skills) | Skill files | Adopt | Design from the subject, one bold element |
| [vercel-labs/agent-skills](https://github.com/vercel-labs/agent-skills) | Interface guidelines | Adopt | Focus, motion and typography checks |
| [dequelabs/axe-core](https://github.com/dequelabs/axe-core) | Rule list; tool run | Adopt | Accessibility checks |
| [microsoft/playwright](https://github.com/microsoft/playwright) | Testing docs; tool run | Adopt | Rendering and keyboard checks |
| [adobe/react-spectrum](https://github.com/adobe/react-spectrum) | Tokens, hover and focus hooks | Adapt | Paired light and dark tokens; no hover on touch |
| [shadcn-ui/ui](https://github.com/shadcn-ui/ui) | Theming text | Adapt | Colour names by meaning |
| [radix-ui/primitives](https://github.com/radix-ui/primitives) | Philosophy, hidden text | Reference | Native elements are enough |
| [storybookjs/storybook](https://github.com/storybookjs/storybook) | Theme file | Reference | Named status colours |
| [nextlevelbuilder/ui-ux-pro-max-skill](https://github.com/nextlevelbuilder/ui-ux-pro-max-skill) | Skill, data tables | Reference | Useful checklist, generic palettes |
| [luukalleman/premium-design-skill](https://github.com/luukalleman/premium-design-skill) | Skill, tokens, motion | Reject | External fonts, long motion, React |
| [tailwindlabs/headlessui](https://github.com/tailwindlabs/headlessui) | Disclosure source | Reject | `<details>` does it |
| [motiondivision/motion](https://github.com/motiondivision/motion) | Reduced-motion setting | Reject | CSS is enough |

**Skills:** frontend-design and web-design-guidelines adopted; ui-ux-pro-max and canvas-design for reference; premium-design, theme-factory and brand-guidelines rejected.

**Comparable pages:** [Homebrew](https://brew.sh), [Tailscale](https://tailscale.com), [Raycast](https://www.raycast.com), [Linear](https://linear.app/method), [HoRNDIS](https://joshuawise.com/horndis), [Speedify's tethering guide](https://support.speedify.com/article/415-tether-android-mac-usb), [TetherKit](https://github.com/XiaoMiku01/TetherKit).

**Guidance:** [WCAG 2.2, focus not obscured](https://www.w3.org/WAI/WCAG22/Understanding/focus-not-obscured-minimum.html), Nielsen Norman Group on [mobile tables](https://www.nngroup.com/articles/mobile-tables/) and [error messages](https://www.nngroup.com/articles/error-message-guidelines/), [Command Line Interface Guidelines](https://clig.dev/), [Practical Typography](https://practicaltypography.com/summary-of-key-rules.html), [WebKit on scroll-driven animation](https://webkit.org/blog/17101/a-guide-to-scroll-driven-animations-with-just-css/).
