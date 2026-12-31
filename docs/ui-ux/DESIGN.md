# Website design

For anyone editing [`docs/index.html`](../index.html), [`docs/404.html`](../404.html) or `scripts/og-image.html`. How it was checked, with scores and sources: [REPORT.md](REPORT.md).

## Direction: "Plugged in"

The reader has a Mac, an Android phone and no Wi-Fi, and is about to give a root program their password. The page should feel calm, exact and candid.

One green line is the signature: from the phone's USB port to a row in the Mac's network list, and again through phone, driver and Mac further down. **Green means "connected", or "yes" in a table. Nothing else is green**, apart from the brand mark's cable and the focus ring.

Two other directions were rejected: a page that looks like macOS network settings (it would imitate Apple and read as a tested screenshot), and a single-column manual (light and usable, but no identity).

## Tokens

They are CSS variables at the top of the page. The 404 page and preview image repeat the values they need.

| Token | Dark | Light | Use |
|---|---|---|---|
| `--bg` | `#0e1110` | `#f0f2ef` | Page |
| `--raised` | `#151918` | `#fafbf9` | Surfaces in the drawing |
| `--term` | `#090b0a` | `#141816` | Commands and output; dark in both themes |
| `--text` | `#e9ede9` | `#141816` | Text |
| `--muted` | `#a5ada7` | `#4d5650` | Secondary text, at least 4.5:1 |
| `--accent` | `#3ddc84` | `#0a6a3b` | Connected |
| `--cable` | `#39413d` | `#b9c0ba` | Cable jacket, plugs |

- **Type:** "Tether Display" (an 11 KB subset of Mona Sans, weight 500, licence in `docs/fonts/OFL.txt`) for `h1`, `h2`, step numbers and the brand. The system font for everything else. All sizes are in `rem`.
- **Spacing:** 8, 12, 16, 24, 32, 48, 64 px (`--s1` to `--s7`); `--section` between sections. **Corners:** 6 px controls, 10 px surfaces.
- **Motion:** the cable is drawn once in 0.7 s, then the switch and "Connected" appear. Hover and disclosure take 0.16 s. With reduced motion the page is still.

## Rules

- Nothing is loaded from another server. No framework. JavaScript only copies commands; without it the copy buttons are hidden and everything else works.
- Every statement needs a source in the README, `docs/`, `SECURITY.md` or the code. The page says what has not been tested.
- Breakpoints are in `em`, so large text gets the narrow layout. Hover styles sit inside `@media (hover: hover)`.
- Tables fit a phone without sideways scrolling, this tool's column first.
- The FAQ text and the `FAQPage` data in the head must match word for word.
- When a phone test of the current version is recorded, update the note under the command, the TetherKit table, the README and `COMPATIBILITY.md` together.

## Where things are

| Section | Answers |
|---|---|
| Top (`#install-box`) | What is it, how do I get it, does it run on my Mac, is it tested |
| `#install` | What do I do, and what does success look like |
| `#help` | It does not connect |
| `#security` | What runs as root, what is installed, how to update and remove it |
| `#why`, `#features` | Why it is needed, what it does |
| `#compare` | HoRNDIS, tunnel tools, TetherKit |
| `#faq` | What is left |
