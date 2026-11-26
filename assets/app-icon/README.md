# Samlut PDF app icon

<img src="pdfcraft.svg" alt="Samlut PDF app icon: the 550 Biltmore lion in gold on black" width="128">

**Mark:** the lion medallion of **550 Biltmore Way**, the firm's office building (as printed on its
tenant directory form), recoloured to the firm's black and gold: gold `#C5A55A` lion and mane on a
near-black `#0A0A0A` tile. The medallion is the source artwork; nothing is redrawn — only the bronze
is mapped to gold and the tile is inverted to black.

**Why this mark:** the firm is a tenant at 550 Biltmore (Suite 200) and the lion is the building's own
sign. The earlier mark in this fork was the firm's "SC" favicon monogram from the brand kit; the lion
replaced it at the owner's request.

**Tile:** `viewBox="0 0 512 512"`, a rounded square with `rx=112`. Windows and Linux icons use the
full-bleed tile; macOS icons put it on Apple's grid.

**PDF file icon:** a gold page with a folded corner and black rules on the same black tile, so a PDF
in Explorer reads as a document next to the lion app icon.

## Files

| File | What it is |
|---|---|
| `pdfcraft.svg` | the master; embeds the 512 px PNG, since the mark is a recoloured medallion, not vector art |
| `pdfcraft-small.svg` | a copy for placeholders such as this README |
| `pdfcraft-1024.png` | 1024 px; also the runtime Dock icon on macOS |
| `pdfcraft.ico` | Windows icon (16–256 px), embedded in `samlutpdf.exe` by `apps/pdfcraft/build.rs` |
| `pdfcraft-document.svg` / `pdfcraft-document.ico` | Windows PDF file icon, embedded as resource 2 |
| `hicolor/<n>x<n>/apps/ai.storyteller.pdfcraft.png` | Linux hicolor theme, 16–512 px; the 256 px one is the runtime icon on Windows and Linux |
| `hicolor/scalable/apps/ai.storyteller.pdfcraft.svg` | Linux scalable icon (copy of the master) |

Windows PDF files use resource 2 (`"samlutpdf.exe",-2`) when Samlut PDF is chosen as the default
reader; the app keeps resource 1.

`pdfcraft.icns` is still the upstream lion-esque ICNS: this machine has no ICNS writer, so the macOS
bundle keeps the old mark. Every Windows and Linux surface is rebranded.

## Regenerate

```sh
brand/make_samlut_icons.py      # reads the medallion out of the tenant directory form on K:
cargo xtask assets --write      # then update the sha256 values in ATTRIBUTION.toml
```

The script reads the medallion from
`K:\550 Building\Digital Directory\Digital Directory Form.pdf` (page 1, the embedded header logo).
A copy of the trimmed source is kept at `brand/src/` on the build host.
