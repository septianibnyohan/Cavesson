# cavesson brand assets

**cavesson** — *a harness for AI coding agents*.

A cavesson is the noseband of a horse's headgear: it guides and trains a horse
with gentle pressure instead of force. The mark pairs that idea with a
geometric horse head — cream silhouette, amber noseband, brass ring — set on a
deep-ink tile.

## Files

| File | Use |
| --- | --- |
| `icon.svg` | Master app icon (512×512, vector) |
| `icon-1024.png` … `icon-16.png` | Raster app icons (1024, 512, 256, 128, 64, 48, 32, 16 px) |
| `favicon.ico` | Web favicon (16, 32, 48, 64 px, PNG payloads) |
| `logo.svg` / `logo.png` | Primary horizontal lockup for light backgrounds (PNG at 2×) |
| `logo-inverse.svg` / `logo-inverse.png` | Horizontal lockup for dark backgrounds (PNG at 2×) |
| `preview.png` | Social preview card (1280×640) — GitHub Settings → Social preview |
| `brand-sheet.png` | Brand sheet — lockups, icon sizes, palette |
| `demo/cavesson-demo.gif` | Demo screencast of `cavesson chat` (hero image at the top of README.md) |
| `demo/cavesson-demo.png` | Poster frame of that screencast (static fallback) |
| `demo/cavesson-tui.png` | Full-screen TUI screenshot with the approval dialog open |

All SVGs are self-contained (text is converted to glyph paths), so they render
identically without the Fira Sans fonts installed.

## Palette

| Name | Hex | Role |
| --- | --- | --- |
| Ink | `#0E141B` | Wordmark on light backgrounds |
| Night | `#0A0F15` | Dark backgrounds, tile gradient end |
| Tile | `#111922` → `#0A0F15` | Icon tile gradient |
| Cream | `#F4EFE6` | Horse silhouette, inverse wordmark |
| Amber | `#F2A93B` | Noseband, brass ring, brand accent |
| Muted | `#626E7B` | Tagline on light backgrounds |
| Muted dark | `#8B96A3` | Tagline on dark backgrounds |
| Paper | `#F6F4F0` | Preview sheet / light surface |

## Typography

- **Wordmark:** Fira Sans SemiBold
- **Tagline:** Fira Sans Medium, uppercase, tracked
- **Code / specs:** Fira Mono

## Usage

- Use `logo.svg` (dark text) on light surfaces and `logo-inverse.svg` on dark surfaces.
- Keep clear space around the lockup of at least 25% of the tile height; never
  recolor the horse, noseband, or ring individually.
- Use the app icon at 24 px or larger; `favicon.ico` covers browser tabs.
- Don't stretch, rotate, add shadows, or place the light-background wordmark on
  a dark background.

## Regenerate

Assets are generated, not hand-edited:

```bash
python3 scripts/generate-brand-assets.py     # icons, logos, favicon, sheet, social preview
cargo build --release && python3 scripts/record-demo.py   # demo GIF + TUI screenshot
```

`generate-brand-assets.py` requires `python3-cairo` and the Fira Sans / Fira Mono fonts.

`record-demo.py` runs the *real* `cavesson` binary against a throw-away demo repo with the
offline `mock` provider, captures the coloured output through a pty and renders it with
cairo (the TUI picture comes from ratatui's `TestBackend` via
`cargo run --example screenshot --manifest-path tui/Cargo.toml`). It needs `python3-cairo`,
`ffmpeg`, fontconfig (`fc-list`) and the Fira / DejaVu fonts. Session ids and mock tool
timings are normalised so re-recording is stable.
