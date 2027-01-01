# Imprimo – notes for Claude

Imprimo imposes print-ready PDFs (business cards, labels, booklets, signatures, cut & stack,
posters, gang runs) – like Imposition Wizard or Quite Imposing – with PDF/X export, preflight,
separations and extra layers (varnish, white, die-cut, foil). Since 0.9 it is a native Rust app
(Slint UI, lopdf, pdfium preview, MuPDF separations) for macOS, Windows and Linux. The Python
version (0.4 – 0.8.1, PySide6) is frozen on the `python` branch. Feature overview: `README.md`.

Author: Maxim Darák, with students of SOŠ služieb, Košická 20, Prešov, field of study GTM
(SOČ project) – this credit is public on purpose (README, About dialog). Code is written with
AI assistance, as stated in README “How Imprimo is made”. Imprimo is used by beginners as well as
print shops, so the UI must be understandable for beginners. Maxim writes in Slovak – answer him in
Slovak, technically precise and practical. Private notes (not in git): `CLAUDE.local.md`.

## Rules

- Code, comments, file names, README.md, CLAUDE.md: **English**, US spelling (color, center, gray, license).
- User interface: Slovak and English, all texts in `crates/imprimo-core/assets/strings.json`. Every key
  must exist in both languages (a unit test checks that the SK and EN key sets are equal).
- License: GPL-3.0-or-later (`LICENSE`). A new or updated bundled dependency must be listed in
  `THIRD-PARTY-NOTICES.txt` (`tools/make_notices.py`); MuPDF is AGPL-3.0 (`packaging/LICENSE-MuPDF.txt`).
- Exported file suffix: `_imposed` (layers: `_imposed_varnish`, …, `_imposed_layers`).
- Releases: version in `Cargo.toml` (workspace), notes in `packaging/notes/X.Y.Z.md` (SK + EN), zips
  `Imprimo-X.Y.Z-macOS.zip` (local `tools/package_mac.sh`), `-windows.zip`, `-linux-x86_64.zip`
  (GitHub Actions; macOS in CI only with the `macos` input). `docs/latest.json` (read by the apps'
  update check, also by Python 0.8.1) changes only after the GitHub release exists – betas don't
  change it.
- Page content is never changed: vector Form XObjects, no rasterizing, no transparency flattening.
  Only when the user turns it on for export: text to outlines, RGB to CMYK (`color`, `cmyk`).
- The preview must never crash the app; heavy work must not freeze the UI (worker threads).
- New features: a mockup first, Maxim approves, then build. After each change rebuild the macOS
  package locally. Never drive the GUI with synthetic input; screenshots only with `tools/shot.sh`
  (own settings folder via `IMPRIMO_CONFIG_DIR`, captures only the launched process).

## Layout

```
crates/imprimo-core/src   geom, analyze (PageInfo, spreads), settings, plan (all modes), signatures,
                          crease, render (marks, info line, numbering, color bar, layers/OCG, fold
                          dummy), outline (text to outlines), color + cmyk (RGB to CMYK),
                          cutplan (guillotine cuts + slip), backfix (back correction from the crosses), data (CSV tables, QR), fonts_uni,
                          export (PDF/X), preflight, presets, pages (page edits),
                          pictures (JPG/PNG to PDF pages), i18n
crates/imprimo-core/assets strings.json (SK/EN), DejaVu subset, FOGRA39L ICC
crates/imprimo-cli        command line (`--set field=value`, fields of Settings)
crates/imprimo-app/src    main.rs (startup, callbacks, winit hooks), app.rs (controller), preview.rs
                          (worker thread: pdfium bitmaps, overview, separations), seps.rs (MuPDF),
                          windows.rs (panels), start.rs (problem search), extras.rs (cutting plan, tables, help drawings), images.rs (JPG/PNG panel), ink.rs (Color tool), crease_tool.rs (Crease tool), skip_tool.rs (Skip tool), print.rs (printing per system), print_tool.rs (Print + Adjust the back panels), hotfolder.rs, dialogs.rs (file dialogs: dialogs::file),
                          crash.rs (panic guard + log), macos_open.rs (Finder open, title bar, Dock,
                          menu icons), linux.rs (.desktop, X11)
crates/imprimo-app/ui     main.slint (window), dialogs.slint (in-window panels: global XDlg +
                          XPanel inherits Modal), widgets.slint (Theme, controls), start.slint
                          (screen without a file), menubar.part
                          (macOS menus), icons/ (Lucide), icons/menu/ (tools/make_menu_icons.py)
docs/                     website on GitHub Pages (https://imprimo-imposition.github.io/imprimo/)
site/                     draft of the 0.9 website (becomes docs/ at the 0.9.0 release)
examples/                 lesson PDFs (12), CITAJ-MA.md + README.md
packaging/                icons (tools/make_icons.py), notes/, package read-me files, licenses
tools/                    package_mac.sh, fetch_pdfium.sh, shot.sh, compare*.py (vs the Python
                          branch checked out as ../imprimo-python), make_*.py, mupdf-jpeg-symbols.txt
```

Coordinates: PDF points, y up. Affine matrices are `[a, b, c, d, e, f]` in PDF order; `compose(m1, m2)`
applies m1 first, `chain(&[…])` composes left to right. An `Item` places a page: `matrix` maps the
upright page (0..w × 0..h) to the sheet.

## Working

```bash
tools/fetch_pdfium.sh mac-univ            # once: pdfium into vendor/
cargo run -p imprimo-app -- file.pdf      # run (debug)
cargo test -p imprimo-core
tools/package_mac.sh                      # macOS package → dist/, replaces /Applications/Imprimo.app
IMPRIMO_DEBUG_WINDOW=settings tools/shot.sh cfg.json file.pdf out.png   # screenshot of a panel
```

Test against real files too: large Affinity/InDesign PDFs with CMYK photos, PDFs exported as
spreads, PDFs without TrimBox, rotated pages.

## Plans (not started)

- Separations for layer PDFs (varnish, white, die-cut), several hot folders.
- 0.9.0 release: replace docs/ with site/, then latest.json → 0.9.0 (offers the update to 0.8.1 users).
- Code signing (macOS notarization, Windows certificate) – Maxim.
- Windows testing feedback from school.
- Donations: live at https://ko-fi.com/imprimo (PayPal, no Stripe – Maxim donates privately, not
  through his živnosť; never promise anything in return).
