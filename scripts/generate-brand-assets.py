#!/usr/bin/env python3
"""Generate the cavesson brand assets (icon, favicon, logos, preview).

Requirements: python3 with pycairo (`python3-cairo`) and the
`Fira Sans` / `Fira Sans Medium` fonts installed.  Everything is drawn from
vector geometry, so PNGs are rendered directly at the target resolution and
SVGs stay crisp and self-contained (text is converted to glyph paths).

Usage:
    python3 scripts/generate-brand-assets.py
"""

from __future__ import annotations

import io
import math
import struct
from pathlib import Path

import cairo

ROOT = Path(__file__).resolve().parent.parent
OUT = ROOT / "assets"

# Brand palette
INK = (0x0E / 255, 0x14 / 255, 0x1B / 255)      # #0E141B
NIGHT = (0x0A / 255, 0x0F / 255, 0x15 / 255)    # #0A0F15
TILE_A = (0x11 / 255, 0x19 / 255, 0x22 / 255)   # #111922
TILE_B = (0x0A / 255, 0x0F / 255, 0x15 / 255)   # #0A0F15
CREAM = (0xF4 / 255, 0xEF / 255, 0xE6 / 255)    # #F4EFE6
AMBER = (0xF2 / 255, 0xA9 / 255, 0x3B / 255)    # #F2A93B
MUTED = (0x62 / 255, 0x6E / 255, 0x7B / 255)    # #626E7B
MUTED_DARK = (0x8B / 255, 0x96 / 255, 0xA3 / 255)  # #8B96A3
PAPER = (0xF6 / 255, 0xF4 / 255, 0xF0 / 255)    # #F6F4F0

FONT_BOLD = "Fira Sans SemiBold"
FONT_MED = "Fira Sans Medium"
FONT_MONO = "Fira Mono"

TILE_SIZE = 200
LOGO_MARGIN = 56
LOGO_GAP = 54
WORDMARK_SIZE = 176
TAGLINE_SIZE = 27
TAGLINE_TRACKING = 7.2
TAGLINE_GAP = 30
TAGLINE = "AI AGENT HARNESS"


def rounded_rect(ctx: cairo.Context, x: float, y: float, w: float, h: float, r: float) -> None:
    ctx.new_sub_path()
    ctx.arc(x + w - r, y + r, r, -math.pi / 2, 0)
    ctx.arc(x + w - r, y + h - r, r, 0, math.pi / 2)
    ctx.arc(x + r, y + h - r, r, math.pi / 2, math.pi)
    ctx.arc(x + r, y + r, r, math.pi, 3 * math.pi / 2)
    ctx.close_path()


def horse_path(ctx: cairo.Context) -> None:
    """Stylised horse head facing right, drawn in a 512x512 space."""
    ctx.move_to(148, 424)
    ctx.curve_to(142, 352, 172, 292, 208, 240)
    ctx.curve_to(220, 220, 222, 196, 214, 174)
    ctx.curve_to(216, 152, 228, 132, 248, 112)
    ctx.curve_to(258, 104, 270, 108, 270, 122)
    ctx.curve_to(270, 142, 272, 158, 282, 174)
    ctx.curve_to(314, 198, 350, 226, 380, 260)
    ctx.curve_to(398, 282, 412, 304, 414, 326)
    ctx.curve_to(416, 346, 404, 362, 384, 366)
    ctx.curve_to(366, 369, 348, 360, 338, 346)
    ctx.curve_to(330, 336, 320, 332, 308, 332)
    ctx.curve_to(296, 332, 294, 350, 310, 374)
    ctx.curve_to(328, 398, 346, 410, 370, 420)
    ctx.line_to(369, 424)
    ctx.line_to(148, 424)
    ctx.close_path()


def draw_mark(ctx: cairo.Context) -> None:
    """Horse head + amber cavesson noseband and brass ring (512 space)."""
    # Cream silhouette with cut-out eye and nostril
    ctx.save()
    horse_path(ctx)
    ctx.set_source_rgb(*CREAM)
    ctx.fill_preserve()
    ctx.clip()

    ctx.move_to(286, 218)
    ctx.curve_to(293, 204, 310, 201, 322, 210)
    ctx.curve_to(314, 222, 298, 227, 286, 218)
    ctx.close_path()
    ctx.set_source_rgb(*NIGHT)
    ctx.fill()

    ctx.save()
    ctx.translate(380, 322)
    ctx.rotate(math.radians(-25))
    ctx.scale(7, 5)
    ctx.arc(0, 0, 1, 0, 2 * math.pi)
    ctx.restore()
    ctx.set_source_rgb(*NIGHT)
    ctx.fill()

    # Noseband strap, clipped to the silhouette so it wraps the muzzle
    ctx.set_line_cap(cairo.LINE_CAP_BUTT)
    ctx.set_line_width(22)
    ctx.set_source_rgb(*AMBER)
    ctx.move_to(384, 252)
    ctx.curve_to(368, 282, 346, 314, 324, 342)
    ctx.stroke()
    ctx.restore()

    # Brass ring hanging from the noseband
    ctx.save()
    ctx.set_line_width(10)
    ctx.set_line_cap(cairo.LINE_CAP_ROUND)
    ctx.arc(316, 352, 22, 0, 2 * math.pi)
    ctx.set_source_rgb(*AMBER)
    ctx.stroke()
    ctx.restore()


def draw_tile(ctx: cairo.Context, x: float, y: float, size: float, border: bool = True) -> None:
    """App icon: dark rounded tile with the cavesson mark."""
    ctx.save()
    ctx.translate(x, y)
    ctx.scale(size / 512.0, size / 512.0)
    rounded_rect(ctx, 0, 0, 512, 512, 112)
    grad = cairo.LinearGradient(0, 0, 512, 512)
    grad.add_color_stop_rgb(0, *TILE_A)
    grad.add_color_stop_rgb(1, *TILE_B)
    ctx.set_source(grad)
    ctx.fill()
    if border:
        rounded_rect(ctx, 6, 6, 500, 500, 106)
        ctx.set_source_rgba(1, 1, 1, 0.08)
        ctx.set_line_width(4)
        ctx.stroke()
    draw_mark(ctx)
    ctx.restore()


def draw_text(
    ctx: cairo.Context,
    text: str,
    x: float,
    baseline: float,
    family: str,
    size: float,
    color: tuple[float, float, float],
    tracking: float = 0.0,
) -> float:
    """Draw text with the cairo toy API; returns the advance width."""
    ctx.save()
    ctx.select_font_face(family, cairo.FONT_SLANT_NORMAL, cairo.FONT_WEIGHT_NORMAL)
    ctx.set_font_size(size)
    ctx.set_source_rgb(*color)
    if tracking == 0.0:
        ctx.move_to(x, baseline)
        ctx.show_text(text)
        width = ctx.text_extents(text).x_advance
        ctx.restore()
        return width
    cur = x
    for i, ch in enumerate(text):
        ctx.move_to(cur, baseline)
        ctx.show_text(ch)
        cur += ctx.text_extents(ch).x_advance + (tracking if i < len(text) - 1 else 0.0)
    ctx.restore()
    return cur - x


def _measure_logo() -> tuple[float, float, float, float, float, float]:
    """Returns (wordmark_advance, tagline_width, x_height, cap_height, gap, block_h)."""
    tmp = cairo.ImageSurface(cairo.FORMAT_ARGB32, 8, 8)
    ctx = cairo.Context(tmp)
    ctx.select_font_face(FONT_BOLD, cairo.FONT_SLANT_NORMAL, cairo.FONT_WEIGHT_NORMAL)
    ctx.set_font_size(WORDMARK_SIZE)
    wm = ctx.text_extents("cavesson")
    ctx.select_font_face(FONT_MED, cairo.FONT_SLANT_NORMAL, cairo.FONT_WEIGHT_NORMAL)
    ctx.set_font_size(TAGLINE_SIZE)
    tag = ctx.text_extents(TAGLINE)
    tag_w = sum(ctx.text_extents(ch).x_advance for ch in TAGLINE) + TAGLINE_TRACKING * (len(TAGLINE) - 1)
    x_height = -wm.y_bearing
    cap_height = -tag.y_bearing
    block_h = x_height + TAGLINE_GAP + cap_height
    return wm.x_advance, tag_w, x_height, cap_height, TAGLINE_GAP, block_h


def draw_logo(ctx: cairo.Context, x: float, y: float, dark: bool = False) -> float:
    """Horizontal lockup: tile mark + wordmark + tagline. Returns right edge."""
    ink = CREAM if dark else INK
    muted = MUTED_DARK if dark else MUTED
    wm_adv, tag_w, x_height, _cap, gap, block_h = _measure_logo()

    draw_tile(ctx, x, y, TILE_SIZE)
    tx = x + TILE_SIZE + LOGO_GAP
    top = y + (TILE_SIZE - block_h) / 2.0
    baseline = top + x_height
    tag_baseline = baseline + gap + (block_h - x_height - gap)

    draw_text(ctx, "cavesson", tx, baseline, FONT_BOLD, WORDMARK_SIZE, ink)
    draw_text(ctx, TAGLINE, tx + 3, tag_baseline, FONT_MED, TAGLINE_SIZE, muted, TAGLINE_TRACKING)
    return tx + max(wm_adv, tag_w)


def render_png(path: Path, width: int, height: int, draw, scale: float = 1.0) -> None:
    surf = cairo.ImageSurface(cairo.FORMAT_ARGB32, width, height)
    ctx = cairo.Context(surf)
    if scale != 1.0:
        ctx.scale(scale, scale)
    draw(ctx)
    surf.write_to_png(str(path))


def render_svg(path: Path, width: float, height: float, draw) -> None:
    surf = cairo.SVGSurface(str(path), width, height)
    ctx = cairo.Context(surf)
    draw(ctx)
    surf.finish()


def png_bytes_icon(size: int) -> bytes:
    surf = cairo.ImageSurface(cairo.FORMAT_ARGB32, size, size)
    ctx = cairo.Context(surf)
    draw_tile(ctx, 0, 0, size)
    buf = io.BytesIO()
    surf.write_to_png(buf)
    return buf.getvalue()


def write_ico(path: Path, sizes: list[int]) -> None:
    """Write an ICO file embedding PNG payloads (Vista+ format)."""
    images = [(s, png_bytes_icon(s)) for s in sizes]
    header = struct.pack("<HHH", 0, 1, len(images))
    offset = 6 + 16 * len(images)
    entries = b""
    payload = b""
    for size, data in images:
        dim = 0 if size >= 256 else size
        entries += struct.pack(
            "<BBBBHHII", dim, dim, 0, 0, 1, 32, len(data), offset
        )
        payload += data
        offset += len(data)
    path.write_bytes(header + entries + payload)


def draw_brand_sheet(ctx: cairo.Context, width: int, height: int) -> None:
    """Brand sheet: light + dark lockups, icon sizes, palette."""
    light_h = 360
    ctx.set_source_rgb(*PAPER)
    ctx.rectangle(0, 0, width, light_h)
    ctx.fill()
    draw_logo(ctx, 70, 56, dark=False)

    # Palette row (light panel bottom)
    swatches = [
        ("Ink", INK, "#0E141B"),
        ("Cream", CREAM, "#F4EFE6"),
        ("Amber", AMBER, "#F2A93B"),
        ("Night", NIGHT, "#0A0F15"),
        ("Muted", MUTED, "#626E7B"),
    ]
    sx = 70
    sy = 300
    for name, color, hexval in swatches:
        ctx.save()
        rounded_rect(ctx, sx, sy, 26, 26, 7)
        ctx.set_source_rgb(*color)
        ctx.fill_preserve()
        ctx.set_source_rgba(0, 0, 0, 0.14)
        ctx.set_line_width(1.5)
        ctx.stroke()
        ctx.restore()
        draw_text(ctx, name, sx + 36, sy + 12, FONT_MED, 13, INK)
        draw_text(ctx, hexval, sx + 36, sy + 27, FONT_MONO, 11, MUTED)
        sx += 188

    # Dark panel (bottom)
    dark_y = light_h
    ctx.set_source_rgb(*NIGHT)
    ctx.rectangle(0, dark_y, width, height - dark_y)
    ctx.fill()
    draw_logo(ctx, 70, dark_y + 50, dark=True)

    # Icon size strip (dark panel, lower-left)
    draw_text(ctx, "ICON", 70, dark_y + 306, FONT_MED, 12, MUTED_DARK, 2.4)
    sizes = [96, 64, 48, 32, 24, 16]
    x = 70
    strip_y = dark_y + 320
    for s in sizes:
        draw_tile(ctx, x, strip_y + (96 - s) / 2, s)
        x += s + 22

    # Large app icon preview (dark panel, lower-right)
    draw_tile(ctx, width - 70 - 160, dark_y + 300, 160)

    # Right-aligned footer text (toy API has no alignment)
    footer = "cavesson · a harness for AI coding agents"
    ctx.select_font_face(FONT_MED, cairo.FONT_SLANT_NORMAL, cairo.FONT_WEIGHT_NORMAL)
    ctx.set_font_size(14)
    fw = ctx.text_extents(footer).x_advance
    draw_text(ctx, footer, width - 70 - fw, height - 34, FONT_MED, 14, MUTED_DARK)


def _text_width(family: str, size: float, text: str) -> float:
    """Advance width of `text` in `family`/`size` (for centring)."""
    tmp = cairo.ImageSurface(cairo.FORMAT_ARGB32, 8, 8)
    ctx = cairo.Context(tmp)
    ctx.select_font_face(family, cairo.FONT_SLANT_NORMAL, cairo.FONT_WEIGHT_NORMAL)
    ctx.set_font_size(size)
    return ctx.text_extents(text).x_advance


def draw_social_preview(ctx: cairo.Context, width: int, height: int) -> None:
    """GitHub social preview card: 1280x640 (1.91:1) dark lockup on ink."""
    grad = cairo.LinearGradient(0, 0, width, height)
    grad.add_color_stop_rgb(0, *TILE_A)
    grad.add_color_stop_rgb(1, *NIGHT)
    ctx.set_source(grad)
    ctx.rectangle(0, 0, width, height)
    ctx.fill()

    # hairline frame, inset: keeps the card readable when the edges get cropped
    rounded_rect(ctx, 26, 26, width - 52, height - 52, 30)
    ctx.set_source_rgba(1, 1, 1, 0.07)
    ctx.set_line_width(2)
    ctx.stroke()

    wm_adv, tag_w, _xh, _cap, _gap, _block_h = _measure_logo()
    logo_w = TILE_SIZE + LOGO_GAP + max(wm_adv, tag_w)
    logo_x = (width - logo_w) / 2.0
    logo_y = 132
    draw_logo(ctx, logo_x, logo_y, dark=True)

    # amber rule under the lockup
    rule_w = 72
    rule_y = logo_y + TILE_SIZE + 42
    rounded_rect(ctx, (width - rule_w) / 2.0, rule_y, rule_w, 5, 2.5)
    ctx.set_source_rgb(*AMBER)
    ctx.fill()

    # one-line pitch, centred, mono
    pitch = "deterministic · crash-recoverable · secure"
    pitch_size = 30
    pw = _text_width(FONT_MONO, pitch_size, pitch)
    draw_text(ctx, pitch, (width - pw) / 2.0, rule_y + 62, FONT_MONO, pitch_size, CREAM)

    # repo url at the bottom
    url = "github.com/septianibnyohan/Cavesson"
    url_size = 20
    uw = _text_width(FONT_MONO, url_size, url)
    draw_text(ctx, url, (width - uw) / 2.0, height - 54, FONT_MONO, url_size, MUTED_DARK)


def main() -> None:
    OUT.mkdir(parents=True, exist_ok=True)

    # --- Icon master SVG + PNG sizes -------------------------------------
    render_svg(OUT / "icon.svg", 512, 512, lambda ctx: draw_tile(ctx, 0, 0, 512))
    for size in (1024, 512, 256, 128, 64, 48, 32, 16):
        render_png(OUT / f"icon-{size}.png", size, size, lambda ctx, s=size: draw_tile(ctx, 0, 0, s))
    write_ico(OUT / "favicon.ico", [16, 32, 48, 64])

    # --- Logos: SVG + 2x PNG ---------------------------------------------
    wm_adv, tag_w, _xh, _cap, _gap, _bh = _measure_logo()
    logo_end = TILE_SIZE + LOGO_GAP + max(wm_adv, tag_w)
    logo_w = int(math.ceil(logo_end + 2 * LOGO_MARGIN))
    logo_h = TILE_SIZE + 2 * LOGO_MARGIN
    content_x = LOGO_MARGIN
    content_y = LOGO_MARGIN

    for name, dark in (("logo", False), ("logo-inverse", True)):
        render_svg(
            OUT / f"{name}.svg",
            logo_w,
            logo_h,
            lambda ctx, d=dark: draw_logo(ctx, content_x, content_y, dark=d),
        )
        render_png(
            OUT / f"{name}.png",
            logo_w * 2,
            logo_h * 2,
            lambda ctx, d=dark: draw_logo(ctx, content_x, content_y, dark=d),
            scale=2.0,
        )

    # --- Brand sheet (docs) ----------------------------------------------
    sheet_w, sheet_h = 1280, 900
    render_png(
        OUT / "brand-sheet.png",
        sheet_w,
        sheet_h,
        lambda ctx: draw_brand_sheet(ctx, sheet_w, sheet_h),
    )

    # --- GitHub social preview card (Settings -> Social preview) ----------
    # GitHub's social preview is 1.91:1 (1280x640); other ratios get cropped.
    social_w, social_h = 1280, 640
    render_png(
        OUT / "preview.png",
        social_w,
        social_h,
        lambda ctx: draw_social_preview(ctx, social_w, social_h),
    )

    print(f"Generated brand assets in {OUT}")
    print(f"  logo canvas: {logo_w}x{logo_h} (PNG exported at {logo_w * 2}x{logo_h * 2})")


if __name__ == "__main__":
    main()
