# Website design

For anyone editing [`docs/index.html`](../index.html) (English), [`docs/fa/index.html`](../fa/index.html) (Persian), their shared [`site.css`](../site.css) and [`site.js`](../site.js), [`docs/404.html`](../404.html) or the preview images in `scripts/`. How it was checked, with scores and sources: [REPORT.md](REPORT.md).

## Direction: "Plugged in"

The reader has a Mac, an Android phone and no Wi-Fi, and is about to give a root program their password. The page should feel calm, exact and candid.

One green line is the signature: from the phone's USB port to a row in the Mac's network list, and again through phone, driver and Mac further down. **Green means "connected", or "yes" in a table. Nothing else is green**, apart from the brand mark's cable and the focus ring.

Two other directions were rejected: a page that looks like macOS network settings (it would imitate Apple and read as a tested screenshot), and a single-column manual (light and usable, but no identity).

## Tokens

They are CSS variables at the top of `site.css`. The 404 page and preview images repeat the values they need. **The site is light only**, also when the reader's system is dark.

| Token | Value | Use |
|---|---|---|
| `--bg`, `--raised` | `#fff` | Page, surfaces in the drawing |
| `--soft` | `#f4f7f4` | Commands and example output |
| `--tint` | `#f0f7f2` | This tool's column in tables |
| `--text` | `#141816` | Text, solid buttons |
| `--muted` | `#4d5650` | Secondary text, at least 4.5:1 |
| `--accent` | `#0a6a3b` | Connected |
| `--cable` | `#c3cac5` | Cable jacket, plugs |
| `--line`, `--line-strong` | `#dfe4e0`, `#a9b1ab` | Borders |

- **Type:** "Tether Display" (an 11 KB subset of Mona Sans, weight 500, licence in `docs/fonts/OFL.txt`) for `h1`, `h2`, step numbers and the brand. The system font for everything else. Persian uses Vazirmatn (a 21 KB subset without Latin letters). All sizes are in `rem`.
- **Spacing:** 8, 12, 16, 24, 32, 48, 64 px (`--s1` to `--s7`); `--section` between sections. **Corners:** 6 px controls, 10 px surfaces.
- **Motion:** the cable is drawn once in 0.7 s, then the switch and "Connected" appear. Hover and disclosure take 0.16 s. With reduced motion the page is still.

## Rules

- Nothing is loaded from another server. No framework. JavaScript only copies commands; without it the copy buttons are hidden and everything else works.
- A Content-Security-Policy in each page allows only this site's own files, so no inline scripts or `style` attributes (the 404 page has no script and keeps its styles inline).
- Every statement needs a source in the README, `docs/`, `SECURITY.md` or the code. The page says what has not been tested.
- Breakpoints are in `em`, so large text gets the narrow layout. Hover styles sit inside `@media (hover: hover)`.
- Tables fit a phone without sideways scrolling, this tool's column first.
- The FAQ text and the `FAQPage` data in the head must match word for word.
- When a phone test of the current version is recorded, update the note under the command, the TetherKit table, the README and `COMPATIBILITY.md` together.

## Persian

- It is written for readers in Iran, not translated word for word. Change both pages when a fact changes.
- Use the words people search for: «تترینگ», «اینترنت گوشی», «حجم بسته», «سوالات متداول». The phone setting is «اشتراک‌گذاری اینترنت با USB», as in Android's own Persian translation; other makers may name it differently.
- Persian digits in sentences and steps; Latin digits in versions, commands and macOS numbers.
- Never use letter spacing: it pulls joined letters apart. Use logical CSS properties (`inline-start`, not `left`).
- Commands stay left to right (`code` does this); wrap English phrases in `<bdi>`.
- The drawing is mirrored so that the cable follows the reading direction. Its text is placed separately.

## Screenshots

One per page, in `docs/screenshots/`, 1280×800 at double resolution: `home-fa.png`, `home-en.png`, `404.png`. Replace them when the first screen changes. Never combine several pages in one image.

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
