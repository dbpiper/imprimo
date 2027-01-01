# Imprimo 0.9

Imposition of print-ready PDFs for macOS, Windows and Linux (x86_64 and ARM64) – business cards, labels, booklets,
signatures, cut & stack, posters, gang runs – with PDF/X export, preflight, separations and extra
layers (varnish, white, die-cut, foil).

Pages are placed as vector Form XObjects: fonts, CMYK, spot colors and gradients stay exactly as they
were – nothing is rasterized, no color conversion, no transparency flattening.

The user interface is in Slovak, Czech and English (*Settings → Language*).

**Website:** https://imprimo-imposition.github.io/imprimo/ · **Download:** [Releases](https://github.com/imprimo-imposition/imprimo/releases)

> **Imprimo 0.9 is a new app, rebuilt in Rust** – one native program, a faster preview and many new
> tools. The previous Python version (0.4 – 0.8.1) is kept on the [`python`](https://github.com/imprimo-imposition/imprimo/tree/python)
> branch and all its downloads stay in Releases; it is no longer developed.

## New in 0.9

- **Separations and ink coverage** – every CMYK and spot plate, coverage, a single plate in gray,
  values under the cursor and a total ink limit with hatching (MuPDF).
- **Summary before saving** – the files that come out, sheets, standard, checks and ink, and a
  reminder to print a proof sheet.
- **Print run and paper** – sheets to prepare with make-ready and overs, clicks, spare pieces.
- **Tools panel** – Select (V), Hand (H), Measure (M, Shift keeps the angle) and Zoom (Z).
- **Job tabs** – every PDF or project in its own tab with its own settings.
- **Numbered tickets** – any number of numbers per piece, placed by clicking in the preview, own color
  (white, CMYK, spot), a frame with fill and outline, turned by any angle by dragging past a corner.
- **JPG and PNG pictures** – choose the trimmed size, what is cut off and the bleed; Imprimo says if the
  picture will be sharp. The JPG goes into the PDF without a second compression
- **Skip tool** – leave places on the sheet empty (damaged paper, a test); counts, numbering and the cutting plan follow
- **Crease tool** – click a piece to add a crease and drag it with the mouse; all pieces and the crease marks follow
- **Color tool** – a click on the sheet tells the inks in that place (C, M, Y, K, spot colors) and their total
- **Texts from a table** – names, seats or codes from a CSV file (Excel, Numbers, LibreOffice), as
  text or QR codes (a page to open or a plain text), one piece for every row
- **Cutting plan** – the order of the cuts on a guillotine, the size for each and when to turn the
  pile, with drawings and a slip to print
- **Help where you need it** – the start screen finds a setting by the problem, question marks in the
  panel show what a setting does
- **Folders from single pages** – pages exported panel by panel (a menu of 6 pages 140 × 297 mm) are
  joined into one product of 2 – 4 panels in print order, with creases at the joins.
- **Page list with turns** – `6-8,1,6-8,1,2-5@180,2-5@180` turns pages upside down in their place
  (tracts printed heads together); a preset can keep the page list.
- **Text to outlines** on export, for print shops that want no fonts in the PDF.
- **RGB to CMYK** on export (off by default), to the chosen output profile: images, vectors and
  gradients; black text and lines become K 100 only, CMYK and spot colors stay as they are. The
  preview shows the pages before and after.
- **Page edits** (blank, duplicate, rotate, move, append PDFs) and **projects** (`.imprimo`).
- **Printing** straight to a printer in real size, both sides by the printer or turned by hand.
- **Hot folder** and **batch processing**, **best sheet** finder, **back-side correction** with a
  calibration sheet, **CMYK control strip**.
- **Beginner guide** “What are you printing?”, first-start tips, keyboard shortcuts (`?`),
  warnings shown right on the pages, notices and questions inside Imprimo's window.

The downloads are not signed with a certificate yet: on macOS, after the first try to start
Imprimo, click *Open Anyway* in *System Settings → Privacy & Security*; on Windows click *More info → Run anyway*.

## Features

| Mode | Use |
|---|---|
| **Step & repeat** | Business cards, labels: each page fills a whole sheet. |
| **Sequential (n-up)** | Pages in order: 1, 2, 3, 4 on the first sheet, the rest on the next. |
| **Cut & stack** | After cutting and stacking, pieces are in order (numbered tickets). |
| **Gang run** | Different PDFs of the same size on one sheet, each with its own quantity. |
| **Saddle-stitch booklet** | Page count padded to a multiple of 4, creep, folding animation. |
| **Signatures** | Perfect or sewn binding: signatures of 4–32 pages, milling, collation marks, cover with spine. |
| **Poster in pieces** | A big page split into overlapping pieces for gluing. |

- **Presets** for common jobs, your own presets as `.json` files to share with a class.
- **Sheet and layout:** sheet presets (SRA3, A3+, A3, SRA4, A4, B3, SRA2, B2), the most pieces per
  sheet automatically or a grid of your own; bleed from the PDF, generated bleed (mirror / stretch)
  for PDFs without it; spreads are split into pages.
- **Double-sided printing** for long- or short-edge flipping; crop, fold and registration marks and
  an info line.
- **Creasing** from presets or from lines in the *Crease* spot color, with marks for a manual creaser.
- **Spot color palette** (.ase) for Illustrator, InDesign and Affinity – also in [`spot-colors/`](spot-colors/).
- **Layers** – varnish, white, die-cut, foil – imposed exactly like the print, saved separately or as PDF layers.
- **PDF/X-1a, X-3, X-4 export** with an output intent; **preflight** of fonts, RGB, resolution and bleed.

## Sample files

[`examples/`](examples/) has 12 lessons with sample PDFs, each with a preset, steps and an exercise
([Slovak guide](examples/CITAJ-MA.md), [English](examples/README.md)). In Imprimo: **Help → Sample files…**

## Building from source

Requires [Rust](https://rustup.rs) (stable). The preview uses the pdfium library: `tools/fetch_pdfium.sh <platform>`
downloads it into `vendor/`.

```bash
cargo run -p imprimo-app            # the desktop app
cargo run -p imprimo-cli -- in.pdf out.pdf --set mode=booklet
cargo test -p imprimo-core
tools/package_mac.sh                # macOS package (universal .app + zip in dist/)
```

Windows and Linux packages are built by GitHub Actions (`.github/workflows/build.yml`).

## Project structure

```
crates/imprimo-core   library: geometry, analyze, plan (all modes), signatures, crease, rendering
                      (marks, info line, layers, fold dummy), PDF/X export, preflight, presets, texts
crates/imprimo-cli    command line
crates/imprimo-app    desktop app (Slint UI, pdfium preview, MuPDF separations)
docs/                 website (GitHub Pages)
examples/             lessons with sample PDFs
packaging/            icons, release notes, package read-me files
spot-colors/          spot color palette (.ase)
site/                 draft of the new website
tools/                packaging, icons, comparison with the Python version
```

## Reporting problems

*Help → Report a problem…* in the app, or [open an issue](https://github.com/imprimo-imposition/imprimo/issues).

## How Imprimo is made

Imprimo is designed and tested by **Maxim Darák**, a teacher of print media, together with students of
**SOŠ služieb, Košická 20, Prešov** (Slovakia), field of study **GTM – grafik tlačových médií**
(print media graphic designer), as part of their SOČ project (Slovak secondary-school
research competition). Maxim is not a programmer: the code is written with AI assistance
([Claude Code](https://claude.com/claude-code) by Anthropic) under his direction. He brings the know-how
of print production, decides what Imprimo does and how it works, and tests it on real print jobs
with his students. Every change is checked by automated tests.

## Support the project

Imprimo is free. If it saves you time at school or in your print shop, you can support its development with a
voluntary donation on **[Ko-fi](https://ko-fi.com/imprimo)** – thank you!

## License

Imprimo is free software, licensed under the **GNU General Public License v3.0 or later** ([LICENSE](LICENSE)).
You may use it free of charge – at school, at home and in companies, also for commercial print work –
share it and change it. If you distribute a modified version, it has to be under the GPL too, with its source code.

The app bundles **MuPDF** (AGPL-3.0, [packaging/LICENSE-MuPDF.txt](packaging/LICENSE-MuPDF.txt)) for the separations preview
and **pdfium** for the page preview; all third-party licenses are in [THIRD-PARTY-NOTICES.txt](THIRD-PARTY-NOTICES.txt).

**Commercial license:** companies that want to build Imprimo into a closed-source product, or need other
terms, can ask the author – open an issue on GitHub. (A closed-source build with MuPDF would also need a
commercial MuPDF license from Artifex.)

**Contributions:** by sending a pull request you agree that your contribution is licensed under
GPL-3.0-or-later and may also be included in the author's commercial license.

**No warranty:** Imprimo is provided as is. Always check the imposed PDF and a proof sheet before printing the full run.

---
Author: Maxim Darák, with students of SOŠ služieb, Košická 20, Prešov, field of study GTM · developed with AI assistance (Claude Code)
