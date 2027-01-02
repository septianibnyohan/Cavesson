#!/usr/bin/env python3
"""Record the cavesson demo GIF (and poster PNG) used at the top of README.md.

The transcript is **real**: the script runs the built `cavesson` binary against
a throw-away demo repo with the offline `mock` provider, captures the coloured
output through a pty, and renders it as a screencast (the prompt is typed, then
the captured lines appear one after another) with cairo/pango.  `ffmpeg`
encodes the frames into a GIF.  Session ids and mock tool timings are normalised
so that re-recording is stable.

Outputs (committed to the repo so the README renders without running this):

    assets/demo/cavesson-demo.gif   hero GIF  (README.md, top of the page)
    assets/demo/cavesson-demo.png   poster frame / static fallback

Usage:

    cargo build --release
    python3 scripts/record-demo.py
    python3 scripts/record-demo.py --bin target/debug/cavesson --out /tmp/demo --keep

Requirements: python3 + pycairo (`python3-cairo`), `ffmpeg`, fontconfig
(`fc-list`) and the Fira Mono / Fira Sans fonts (`fonts-firacode`/`fonts-fira`).
Symbols the mono face lacks (❯ ▸ ✓) fall back to DejaVu Sans Mono via fontconfig.
"""

from __future__ import annotations

import argparse
import fcntl
import json
import os
import pty
import re
import shutil
import struct
import subprocess
import sys
import tempfile
import termios
from dataclasses import dataclass
from pathlib import Path

import cairo

ROOT = Path(__file__).resolve().parent.parent
OUT_DIR = ROOT / "assets" / "demo"

# ---------------------------------------------------------------------------
# Brand palette (assets/README.md) + terminal colours
# ---------------------------------------------------------------------------

def _rgb(hexstr: str) -> tuple:
    h = hexstr.lstrip("#")
    return tuple(int(h[i : i + 2], 16) / 255 for i in (0, 2, 4))


NIGHT = _rgb("#0A0F15")
INK = _rgb("#0E141B")
BORDER = _rgb("#1E2A36")
CREAM = _rgb("#F4EFE6")
AMBER = _rgb("#F2A93B")
MUTED = _rgb("#626E7B")
MUTED_DARK = _rgb("#8B96A3")

DEFAULT_FG = _rgb("#E4DED2")

# ANSI 0-15, tuned to the brand palette instead of the harsh xterm defaults.
BASE16 = [
    _rgb("#0B1017"),  # black
    _rgb("#FF6B6B"),  # red
    _rgb("#8FD46A"),  # green
    AMBER,            # yellow
    _rgb("#7AA2F7"),  # blue
    _rgb("#BB9AF7"),  # magenta
    _rgb("#7DCFFF"),  # cyan
    DEFAULT_FG,       # white
    _rgb("#4A5560"),  # bright black
    _rgb("#FF8A8A"),
    _rgb("#A9DC8B"),
    _rgb("#FFC25C"),
    _rgb("#9EB8FF"),
    _rgb("#CBA9FF"),
    _rgb("#9BE1FF"),
    CREAM,
]


def ansi256(n: int) -> tuple:
    """xterm 256-colour index -> (r, g, b) floats."""
    if n < 16:
        return BASE16[n]
    if n < 232:
        n -= 16
        levels = [0, 95, 135, 175, 215, 255]
        r, g, b = levels[n // 36], levels[(n // 6) % 6], levels[n % 6]
        return (r / 255, g / 255, b / 255)
    v = 8 + (n - 232) * 10
    return (v / 255, v / 255, v / 255)


def mix(a: tuple, b: tuple, t: float) -> tuple:
    """Blend `a` towards `b` by `t` (0 = a, 1 = b)."""
    return tuple(a[i] + (b[i] - a[i]) * t for i in range(3))


# ---------------------------------------------------------------------------
# ANSI parsing
# ---------------------------------------------------------------------------

OSC_RE = re.compile(r"\x1b\][^\x07\x1b]*(?:\x07|\x1b\\)")
CSI_RE = re.compile(r"\x1b\[([0-9;?]*)([A-Za-z])")


@dataclass(frozen=True)
class Style:
    fg: tuple = DEFAULT_FG
    bold: bool = False
    dim: bool = False
    bg: tuple | None = None


Run = tuple  # (text, Style)
Line = list  # list[Run]


def _apply_sgr(params: list, state: dict) -> None:
    """Apply one SGR sequence to the parser state (fg / bg / bold / dim)."""
    i = 0
    while i < len(params):
        p = params[i]
        if p == 0:
            state.update(fg=DEFAULT_FG, bg=None, bold=False, dim=False)
        elif p == 1:
            state["bold"] = True
        elif p == 2:
            state["dim"] = True
        elif p == 22:
            state["bold"] = state["dim"] = False
        elif p == 39:
            state["fg"] = DEFAULT_FG
        elif p == 49:
            state["bg"] = None
        elif 30 <= p <= 37:
            state["fg"] = BASE16[p - 30]
        elif 90 <= p <= 97:
            state["fg"] = BASE16[p - 90 + 8]
        elif 40 <= p <= 47:
            state["bg"] = BASE16[p - 40]
        elif 100 <= p <= 107:
            state["bg"] = BASE16[p - 100 + 8]
        elif p in (38, 48) and i + 1 < len(params):
            key = "fg" if p == 38 else "bg"
            if params[i + 1] == 5 and i + 2 < len(params):
                state[key] = ansi256(params[i + 2])
                i += 2
            elif params[i + 1] == 2 and i + 4 < len(params):
                state[key] = tuple(c / 255 for c in params[i + 2 : i + 5])
                i += 4
        i += 1


def parse_ansi(raw: bytes) -> list:
    """Split a coloured byte stream into lines of styled runs."""
    text = OSC_RE.sub("", raw.decode("utf-8", "replace"))
    lines: list = []
    cur: Line = []
    buf: list = []
    state: dict = {"fg": DEFAULT_FG, "bg": None, "bold": False, "dim": False}

    def flush() -> None:
        if buf:
            cur.append(("".join(buf), Style(**state)))
            buf.clear()

    i, n = 0, len(text)
    while i < n:
        ch = text[i]
        if ch == "\x1b":
            m = CSI_RE.match(text, i)
            if m:
                if m.group(2) == "m":
                    flush()
                    raw_params = m.group(1).lstrip("?")
                    params = [int(p) if p else 0 for p in raw_params.split(";")] if raw_params else [0]
                    _apply_sgr(params, state)
                i = m.end()
                continue
            i += 1
            continue
        if ch == "\r":
            i += 1
            continue
        if ch == "\n":
            flush()
            lines.append(cur)
            cur = []
            i += 1
            continue
        buf.append(ch)
        i += 1
    flush()
    lines.append(cur)
    return lines


def line_text(line: Line) -> str:
    return "".join(t for t, _ in line)


SES_RE = re.compile(r"ses_[0-9a-f]{6,}")
MS_RE = re.compile(r"\b\d+ ms\b")


def normalise(line: Line, tmp_root: str = "") -> Line:
    """Hide run-to-run noise (session id, mock timing, temp checkout path)."""
    out = []
    for text, style in line:
        text = SES_RE.sub("ses_5f3c9a1d7e2b", text)
        text = MS_RE.sub("2 ms", text)
        if tmp_root:
            text = text.replace(tmp_root, "~/demo-repo")
        out.append((text, style))
    return out


# ---------------------------------------------------------------------------
# Capture: run the real binary in a pty
# ---------------------------------------------------------------------------

MOCK_SCRIPT = [
    {
        "text": "Let me see what is in the project first.",
        "tool_calls": [{"name": "list_dir", "arguments": {"path": "."}}],
    },
    {
        "text": "`main.rs` greets without the name it was given. Reading it in full:",
        "tool_calls": [{"name": "read_file", "arguments": {"path": "main.rs"}}],
    },
    {
        "text": "`greet()` ignores its argument — it should print the name.",
        "tool_calls": [
            {
                "name": "apply_patch",
                "arguments": {
                    "diff": (
                        "--- a/main.rs\n"
                        "+++ b/main.rs\n"
                        "@@ -6,3 +6,3 @@\n"
                        " fn greet(name: &str) {\n"
                        '-    println!("hello");\n'
                        '+    println!("hello, {name}");\n'
                        " }\n"
                    )
                },
            },
            {"name": "run_command", "arguments": {"command": "cargo run -- Alice"}},
        ],
    },
    {
        "text": (
            "Fixed. `greet()` now prints the name it receives:\n\n"
            "```rust\n"
            "fn greet(name: &str) {\n"
            '    println!("hello, {name}");\n'
            "}\n"
            "```\n\n"
            "`cargo run -- Alice` now prints `hello, Alice`."
        )
    },
]

DEMO_FILES = {
    "main.rs": (
        "fn main() {\n"
        '    let name = std::env::args().nth(1).unwrap_or("world".into());\n'
        "    greet(&name);\n"
        "}\n"
        "\n"
        "fn greet(name: &str) {\n"
        '    println!("hello");\n'
        "}\n"
    ),
    "Cargo.toml": (
        '[package]\nname = "demo-repo"\nversion = "0.1.0"\nedition = "2021"\n'
    ),
}

PROMPT = "make greet() print the name it was given"
PANE_COLS = 78
PANE_ROWS = 26
# TUI screenshot (cells) — see tui/examples/screenshot.rs
TUI_COLS = 100
TUI_ROWS = 26


def capture(binary: Path, repo: Path, cols: int, rows: int) -> bytes:
    """Run `cavesson chat --provider mock --mode yolo`, stdout on a pty."""
    master, slave = pty.openpty()
    fcntl.ioctl(slave, termios.TIOCSWINSZ, struct.pack("HHHH", rows, cols, 0, 0))
    env = dict(os.environ)
    env["AGENT_MOCK_SCRIPT"] = json.dumps(MOCK_SCRIPT)
    env["HOME"] = str(repo.parent / "home")  # keep the user's session store clean
    env["NO_COLOR"] = ""
    proc = subprocess.Popen(
        [str(binary), "chat", "--provider", "mock", "--mode", "yolo"],
        stdin=subprocess.PIPE,
        stdout=slave,
        stderr=slave,
        cwd=str(repo),
        env=env,
    )
    os.close(slave)
    assert proc.stdin is not None
    proc.stdin.write(f"{PROMPT}\n/exit\n".encode())
    proc.stdin.close()
    chunks = []
    while True:
        try:
            data = os.read(master, 65536)
        except OSError:
            break
        if not data:
            break
        chunks.append(data)
    os.close(master)
    try:
        proc.wait(timeout=30)
    except subprocess.TimeoutExpired:  # pragma: no cover
        proc.kill()
        raise SystemExit("cavesson chat did not exit — refusing to record a broken demo")
    return b"".join(chunks)


# ---------------------------------------------------------------------------
# Renderer
# ---------------------------------------------------------------------------

FONT_PX = 16.0
LINE_H = 24.0
TITLE_PX = 13.0
PAD_X = 22.0
PAD_TOP = 18.0
PAD_BOTTOM = 16.0
TITLEBAR_H = 36.0
MARGIN = 30.0
CORNER = 12.0


MONO_FAMILY = "Fira Mono"
UI_FAMILY = "Fira Sans"
# fontconfig fallback chain for symbols the mono face does not carry (❯ ▸ ✓ …)
FALLBACK_FAMILIES = ("DejaVu Sans Mono", "DejaVu Sans", "Noto Sans Symbols2", "FreeSans")

_family_cache: dict = {}


def family_for(ch: str) -> str:
    """First family of the chain that has a glyph for `ch` (asked once per char)."""
    if ord(ch) < 0x7F:
        return MONO_FAMILY
    if ch in _family_cache:
        return _family_cache[ch]
    picked = MONO_FAMILY
    try:
        out = subprocess.run(
            ["fc-list", f":charset={ord(ch):x}", "family"],
            capture_output=True, text=True, check=False,
        ).stdout
    except OSError:  # pragma: no cover - no fontconfig
        out = ""
    families = {f.strip() for line in out.splitlines() for f in line.split(",")}
    for cand in (MONO_FAMILY, *FALLBACK_FAMILIES):
        if cand in families:
            picked = cand
            break
    _family_cache[ch] = picked
    return picked


class Renderer:
    def __init__(self, cols: int, rows: int) -> None:
        self.cols, self.rows = cols, rows
        self.cell_w, self.ascent = self._measure_mono()
        self.win_w = PAD_X * 2 + cols * self.cell_w
        self.win_h = TITLEBAR_H + PAD_TOP + rows * LINE_H + PAD_BOTTOM
        self.width = int(round(self.win_w + MARGIN * 2))
        self.height = int(round(self.win_h + MARGIN * 2))

    # -- fonts -------------------------------------------------------------
    @staticmethod
    def _use_mono(ctx: cairo.Context, bold: bool = False) -> None:
        ctx.select_font_face(
            MONO_FAMILY,
            cairo.FONT_SLANT_NORMAL,
            cairo.FONT_WEIGHT_BOLD if bold else cairo.FONT_WEIGHT_NORMAL,
        )
        ctx.set_font_size(FONT_PX)

    def _measure_mono(self) -> tuple:
        """Cell width and ascent of the monospace face, in pixels."""
        surf = cairo.ImageSurface(cairo.FORMAT_RGB24, 8, 8)
        ctx = cairo.Context(surf)
        self._use_mono(ctx)
        advance = ctx.text_extents("M" * 32)[4] / 32
        return advance, ctx.font_extents()[0]

    # -- drawing -----------------------------------------------------------
    def render(self, screen: list, title: str, cursor: tuple | None, path: Path) -> None:
        surf = cairo.ImageSurface(cairo.FORMAT_RGB24, self.width, self.height)
        ctx = cairo.Context(surf)
        ctx.set_antialias(cairo.ANTIALIAS_GRAY)

        ctx.set_source_rgb(*NIGHT)
        ctx.paint()
        # subtle vertical vignette: the top is a touch lighter than the bottom
        grad = cairo.LinearGradient(0, 0, 0, self.height)
        grad.add_color_stop_rgba(0.0, *mix(NIGHT, (1, 1, 1), 0.03), 1)
        grad.add_color_stop_rgba(1.0, 0, 0, 0, 0.35)
        ctx.set_source(grad)
        ctx.paint()

        x0, y0 = MARGIN, MARGIN
        # drop shadow
        for i, alpha in ((7, 0.10), (4, 0.14), (1.5, 0.18)):
            self._rounded(ctx, x0 - i, y0 - i + 4, self.win_w + i * 2, self.win_h + i * 2, CORNER + i)
            ctx.set_source_rgba(0, 0, 0, alpha)
            ctx.fill()

        self._rounded(ctx, x0, y0, self.win_w, self.win_h, CORNER)
        ctx.set_source_rgb(*INK)
        ctx.fill_preserve()
        ctx.set_source_rgb(*BORDER)
        ctx.set_line_width(1.0)
        ctx.stroke()

        # title bar
        ctx.save()
        self._rounded(ctx, x0, y0, self.win_w, self.win_h, CORNER)
        ctx.clip()
        ctx.rectangle(x0, y0, self.win_w, TITLEBAR_H)
        ctx.set_source_rgba(*mix(INK, (1, 1, 1), 0.05), 1)
        ctx.fill()
        ctx.restore()

        for i, col in enumerate((_rgb("#3A4450"), _rgb("#3A4450"), AMBER)):
            ctx.arc(x0 + 20 + i * 17, y0 + TITLEBAR_H / 2, 4.6, 0, 6.2832)
            ctx.set_source_rgb(*col)
            ctx.fill()

        ctx.select_font_face(UI_FAMILY, cairo.FONT_SLANT_NORMAL, cairo.FONT_WEIGHT_NORMAL)
        ctx.set_font_size(TITLE_PX)
        tw = ctx.text_extents(title)[4]
        ctx.set_source_rgb(*MUTED_DARK)
        ctx.move_to(x0 + (self.win_w - tw) / 2, y0 + TITLEBAR_H / 2 + TITLE_PX * 0.36)
        ctx.show_text(title)

        # terminal area
        tx = x0 + PAD_X
        ty = y0 + TITLEBAR_H + PAD_TOP
        ctx.save()
        ctx.rectangle(x0 + 1, y0 + TITLEBAR_H, self.win_w - 2, self.win_h - TITLEBAR_H - 1)
        ctx.clip()
        for row, line in enumerate(screen):
            self._draw_line(ctx, tx, ty + row * LINE_H, line)
        if cursor is not None:
            crow, ccol = cursor
            ctx.rectangle(
                tx + ccol * self.cell_w - 1,
                ty + crow * LINE_H + 2,
                self.cell_w + 1,
                FONT_PX * 1.15,
            )
            ctx.set_source_rgba(*mix(AMBER, INK, 0.25), 0.85)
            ctx.fill()
        ctx.restore()

        surf.write_to_png(str(path))

    def _draw_line(self, ctx: cairo.Context, x: float, y: float, line: list) -> None:
        """Draw one line of styled runs; `y` is the top of the line box."""
        baseline = y + (LINE_H - FONT_PX) / 2 + self.ascent
        col = 0
        for text, style in line:
            if not text:
                continue
            fg = mix(style.fg, INK, 0.55) if style.dim else style.fg
            if style.bg is not None:
                ctx.rectangle(x + col * self.cell_w, y, len(text) * self.cell_w, LINE_H)
                ctx.set_source_rgb(*style.bg)
                ctx.fill()
            ctx.set_source_rgb(*fg)
            self._draw_run(ctx, x + col * self.cell_w, baseline, text, style.bold)
            col += len(text)

    def _draw_run(self, ctx: cairo.Context, x: float, baseline: float, text: str, bold: bool) -> None:
        if text.isascii():
            self._use_mono(ctx, bold)
            ctx.move_to(x, baseline)
            ctx.show_text(text)
            return
        # mixed run: one glyph per cell, so symbol fallbacks stay on the grid
        for i, ch in enumerate(text):
            cx = x + i * self.cell_w
            fam = family_for(ch)
            if fam == MONO_FAMILY:
                self._use_mono(ctx, bold)
            else:
                ctx.select_font_face(fam, cairo.FONT_SLANT_NORMAL, cairo.FONT_WEIGHT_NORMAL)
                ctx.set_font_size(FONT_PX)
            ctx.move_to(cx + max(0.0, (self.cell_w - ctx.text_extents(ch)[4]) / 2), baseline)
            ctx.show_text(ch)

    @staticmethod
    def _rounded(ctx: cairo.Context, x: float, y: float, w: float, h: float, r: float) -> None:
        ctx.new_sub_path()
        ctx.arc(x + w - r, y + r, r, -1.5707963, 0)
        ctx.arc(x + w - r, y + h - r, r, 0, 1.5707963)
        ctx.arc(x + r, y + h - r, r, 1.5707963, 3.1415927)
        ctx.arc(x + r, y + r, r, 3.1415927, 4.7123890)
        ctx.close_path()


# ---------------------------------------------------------------------------
# Timeline: typed prompt, then the captured lines one by one
# ---------------------------------------------------------------------------

def clip_line(line: Line, cols: int) -> Line:
    out: Line = []
    left = cols
    for text, style in line:
        if left <= 0:
            break
        piece = text[:left]
        out.append((piece, style))
        left -= len(piece)
    return out


def hold_for(line: Line) -> int:
    """How long a captured line stays on screen before the next one appears."""
    text = line_text(line)
    if not text.strip():
        return 60
    if text.lstrip().startswith("▸"):
        return 300
    if "✓ ok" in text:
        return 130
    if "Done" in text:
        return 900
    if text.startswith("  ") and "Session" not in text and "Resume" not in text:
        return 120
    if text.startswith("─") or "Turn " in text:
        return 200
    return 55


def build_steps(lines: list, prompt: str, cols: int, rows: int) -> list:
    """Return [(screen_lines, hold_ms, cursor_or_None)]."""
    steps = []
    screen: list = []

    def snap(hold: int, cursor=None) -> None:
        steps.append((screen[-rows:], hold, cursor))

    screen.append([
        ("~/demo-repo  ", Style(MUTED)),
        ("❯ ", Style(AMBER, bold=True)),
        ("cavesson chat --provider mock --mode yolo", Style(_rgb("#C9D1D9"))),
    ])
    snap(900)
    screen.append([])
    snap(220)

    prompt_row = len(screen)
    for i in range(len(prompt) + 1):
        typed = [
            ("❯ ", Style(AMBER, bold=True)),
            (prompt[:i], Style(CREAM, bold=True)),
        ]
        if i == 0:
            screen.append(typed)
        else:
            screen[prompt_row] = typed
        row = prompt_row - max(0, len(screen) - rows)
        snap(30 if i else 200, (row, 2 + i))
    snap(420, (prompt_row - max(0, len(screen) - rows), 2 + len(prompt)))

    for line in lines:
        screen.append(clip_line(line, cols))
        snap(hold_for(line))
    snap(1900)
    return steps


# ---------------------------------------------------------------------------
# Encoding
# ---------------------------------------------------------------------------

def encode_gif(pngs: list, holds: list, out: Path, fps: int) -> None:
    """Encode the rendered frames with ffmpeg (variable frame durations)."""
    listing = out.with_suffix(".txt")
    shortest = int(1000 / fps)
    with listing.open("w", encoding="utf-8") as fh:
        for png, hold in zip(pngs, holds):
            fh.write(f"file '{png.as_posix()}'\nduration {max(hold, shortest) / 1000:.3f}\n")
        fh.write(f"file '{pngs[-1].as_posix()}'\n")
    subprocess.run(
        [
            "ffmpeg", "-y", "-loglevel", "error",
            "-f", "concat", "-safe", "0", "-i", str(listing),
            "-fps_mode", "vfr",
            "-filter_complex",
            "[0:v]split[a][b];[a]palettegen=max_colors=200:stats_mode=diff[p];"
            "[b][p]paletteuse=dither=bayer:bayer_scale=5:diff_mode=rectangle",
            "-loop", "0", str(out),
        ],
        check=True,
    )
    listing.unlink(missing_ok=True)


# ---------------------------------------------------------------------------
# main
# ---------------------------------------------------------------------------

def find_binary(explicit: str | None) -> Path:
    if explicit:
        path = Path(explicit)
        if not path.is_file():
            raise SystemExit(f"binary not found: {path}")
        return path
    for rel in ("target/release/cavesson", "target/debug/cavesson"):
        cand = ROOT / rel
        if cand.is_file():
            return cand
    raise SystemExit("no cavesson binary found — run `cargo build --release` first")


def tui_demo_ansi(cols: int, rows: int) -> bytes:
    """The TUI's scripted screen, dumped by `tui/examples/screenshot.rs`."""
    cargo = shutil.which("cargo")
    if cargo is None:
        raise SystemExit("cargo is required to render the TUI screenshot")
    proc = subprocess.run(
        [
            cargo, "run", "--quiet", "--release",
            "--manifest-path", str(ROOT / "tui" / "Cargo.toml"),
            "--example", "screenshot", "--", str(cols), str(rows),
        ],
        cwd=str(ROOT),
        capture_output=True,
        check=False,
    )
    if proc.returncode != 0:
        raise SystemExit(f"tui screenshot failed:\n{proc.stderr.decode('utf-8', 'replace')}")
    return proc.stdout


def main() -> int:
    ap = argparse.ArgumentParser(description="Record the cavesson demo GIF")
    ap.add_argument("--bin", default=None, help="path to the cavesson binary")
    ap.add_argument("--out", default=str(OUT_DIR), help="output directory")
    ap.add_argument("--fps", type=int, default=25)
    ap.add_argument("--keep", action="store_true", help="keep the rendered frames")
    ap.add_argument("--no-tui", action="store_true", help="skip the TUI screenshot")
    args = ap.parse_args()

    if shutil.which("ffmpeg") is None:
        raise SystemExit("ffmpeg is required to encode the GIF")

    binary = find_binary(args.bin)
    out_dir = Path(args.out)
    out_dir.mkdir(parents=True, exist_ok=True)

    work = Path(tempfile.mkdtemp(prefix="cavesson-demo-"))
    repo = work / "demo-repo"
    repo.mkdir(parents=True)
    for name, body in DEMO_FILES.items():
        (repo / name).write_text(body, encoding="utf-8")
    subprocess.run(["git", "init", "-q", "."], cwd=repo, check=True)

    raw = capture(binary, repo, PANE_COLS, PANE_ROWS)
    lines = [normalise(line, str(repo)) for line in parse_ansi(raw)]
    while lines and not line_text(lines[-1]).strip():
        lines.pop()
    if not any("Turn 1" in line_text(line) for line in lines):
        dump = "\n".join(line_text(line) for line in lines)
        raise SystemExit(f"capture did not produce a cavesson chat session:\n{dump}")

    renderer = Renderer(PANE_COLS, PANE_ROWS)
    steps = build_steps(lines, PROMPT, PANE_COLS, PANE_ROWS)

    frames = work / "frames"
    frames.mkdir()
    pngs, holds = [], []
    title = "cavesson — demo-repo — chat --provider mock --mode yolo"
    for i, (screen, hold, cursor) in enumerate(steps):
        png = frames / f"f{i:04d}.png"
        renderer.render(screen, title, cursor, png)
        pngs.append(png)
        holds.append(hold)

    gif = out_dir / "cavesson-demo.gif"
    poster = out_dir / "cavesson-demo.png"
    encode_gif(pngs, holds, gif, args.fps)
    shutil.copyfile(pngs[-1], poster)

    seconds = sum(holds) / 1000
    print(f"captured {len(lines)} lines from {binary}")
    print(f"  {gif}  ({gif.stat().st_size / 1024:.0f} KB, {seconds:.1f}s, {renderer.width}x{renderer.height})")
    print(f"  {poster}  ({poster.stat().st_size / 1024:.0f} KB)")

    if not args.no_tui:
        # the full-screen TUI, drawn by ratatui's TestBackend and re-rendered
        # in the same window chrome so both README pictures match
        tui_png = out_dir / "cavesson-tui.png"
        tui_lines = parse_ansi(tui_demo_ansi(TUI_COLS, TUI_ROWS))[:TUI_ROWS]
        tui = Renderer(TUI_COLS, TUI_ROWS)
        tui.render(tui_lines, "cavesson tui — demo-repo — safe mode", None, tui_png)
        print(f"  {tui_png}  ({tui_png.stat().st_size / 1024:.0f} KB)")
    if args.keep:
        print(f"frames kept in {frames}")
    else:
        shutil.rmtree(work, ignore_errors=True)
    return 0


if __name__ == "__main__":
    sys.exit(main())