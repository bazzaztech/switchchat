#!/usr/bin/env python3
"""Capture `switchchat tui` under a pty and render the final frame to PNG.

Capture: a 120x36 pty, keys jjjjj (cursor onto the cold model) + l (a load
op, so the log pane has a real exchange). The process is KILLED, not quit —
pyte would otherwise restore the (empty) main buffer on LeaveAlternateScreen.

Render: pyte replays the raw stream; Pillow draws the screen in Menlo.
pyte 0.8 gives fg/bg as names or hex and no bold flags — names resolve
through FG_BG_256's first 16 entries.

Deps in a scratch venv: python3 -m venv /tmp/shot/venv &&
/tmp/shot/venv/bin/pip install pyte pillow. Edit BIN/CONFIG at the top.
"""
import fcntl
import os
import pty
import select
import struct
import subprocess
import termios
import time

COLS, ROWS = 120, 36
BIN = "/Users/ak/Projects/switchchat/target/release/switchchat"
CONFIG = "/tmp/shot/engines.json"
RAW_OUT = "/tmp/shot/tui.raw"
TXT_OUT = "/tmp/shot/tui.txt"
PNG_OUT = "/tmp/shot/tui.png"

# ── capture ────────────────────────────────────────────────────────────────
master, slave = pty.openpty()
fcntl.ioctl(slave, termios.TIOCSWINSZ, struct.pack("HHHH", ROWS, COLS, 0, 0))
env = {**os.environ, "TERM": "xterm-256color"}
proc = subprocess.Popen(
    [BIN, "tui", "--config", CONFIG],
    stdin=slave, stdout=slave, stderr=slave, env=env, close_fds=True,
)
os.close(slave)

buf = bytearray()

def pump(dur):
    end = time.time() + dur
    while time.time() < end:
        r, _, _ = select.select([master], [], [], 0.05)
        if r:
            try:
                chunk = os.read(master, 65536)
            except OSError:
                return
            if not chunk:
                return
            buf.extend(chunk)

pump(3.2)                    # first draw + a poller cycle
os.write(master, b"jjjjj")   # cursor: SPLASH, qwen3-32b, mistral, LLAMA,
pump(0.6)                    # qwen3-coder, glm-4.5-air (the cold one)
os.write(master, b"l")       # load op → a real exchange in the log pane
pump(2.8)                    # op completes, redraws land
proc.terminate()             # kill, don't quit — keep the alt screen
try:
    proc.wait(timeout=2)
except subprocess.TimeoutExpired:
    proc.kill()
os.close(master)
raw = bytes(buf)
open(RAW_OUT, "wb").write(raw)
print(f"captured {len(raw)} bytes")

# ── replay ─────────────────────────────────────────────────────────────────
import pyte

screen = pyte.Screen(COLS, ROWS)
pyte.Stream(screen).feed(raw.decode("utf-8", "replace"))
with open(TXT_OUT, "w") as f:
    f.write("\n".join(line.rstrip() for line in screen.display))
print("--- screen dump ---")
for line in screen.display:
    print(line.rstrip())

# ── render ─────────────────────────────────────────────────────────────────
from PIL import Image, ImageDraw, ImageFont

import pyte.graphics as pg

# name → rgb via the base-16 slice of the 256 table; hex values parse direct
NAME_IDX = {}
for code, name in pg.FG.items():          # 30-37 → 0-7, 90-97 → 8-15
    if 30 <= code <= 37:
        NAME_IDX[name] = code - 30
    elif 90 <= code <= 97:
        NAME_IDX[name] = 8 + code - 90

def resolve(color, default):
    if color == "default" or color is None:
        return default
    if isinstance(color, str) and len(color) == 6:
        try:
            return tuple(int(color[i:i + 2], 16) for i in (0, 2, 4))
        except ValueError:
            return default
    if isinstance(color, str) and color in NAME_IDX:
        return pg.FG_BG_256[NAME_IDX[color]]
    return default

FG_DEFAULT = (191, 191, 191)
BG_DEFAULT = (12, 12, 15)          # near-black, matches the web theme's surface

FONT_PX = 26
font = ImageFont.truetype("/System/Library/Fonts/Menlo.ttc", FONT_PX)
cw = round(font.getlength("M"))
asc, desc = font.getmetrics()
ch = asc + desc + 2
PAD = 18

img = Image.new("RGB", (COLS * cw + 2 * PAD, ROWS * ch + 2 * PAD), BG_DEFAULT)
draw = ImageDraw.Draw(img)

for y in range(ROWS):
    for x in range(COLS):
        c = screen.buffer[y][x]
        fg = resolve(c.fg, FG_DEFAULT)
        bg = resolve(c.bg, BG_DEFAULT)
        px, py = PAD + x * cw, PAD + y * ch
        if bg != BG_DEFAULT:
            draw.rectangle((px, py, px + cw, py + ch), fill=bg)
        if c.data and c.data != " ":
            draw.text((px, py + (ch - asc - desc) // 2), c.data,
                      font=font, fill=fg)

img.save(PNG_OUT)
print(f"rendered {img.size[0]}x{img.size[1]} → {PNG_OUT}")