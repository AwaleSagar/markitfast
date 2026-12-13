"""Render the markitfast GitHub social preview card (1280x640 PNG).

Brand: orange-red #e13a01, indigo #2b2061, amber #e1ab0c, hand-drawn accents
matching the benchmark charts.

Requirements: `pip install cairocffi`, plus these fonts installed for fontconfig:
Inter Display (rsms.me/inter), and Gochi Hand and Patrick Hand from
github.com/google/fonts (ofl/gochihand, ofl/patrickhand), all under the SIL OFL.

Usage: python scripts/brand/social_card.py docs/images/social-preview.png
Then upload the PNG in GitHub: Settings > General > Social preview.
"""

import math
import random
import sys

import cairocffi as cairo

W, H = 1280, 640
ORANGE = (0xE1 / 255, 0x3A / 255, 0x01 / 255)
INDIGO = (0x2B / 255, 0x20 / 255, 0x61 / 255)
AMBER = (0xE1 / 255, 0xAB / 255, 0x0C / 255)
PAPER = (0xFB / 255, 0xF8 / 255, 0xF3 / 255)
MUTED = (0x5A / 255, 0x52 / 255, 0x80 / 255)

HAND = "Gochi Hand"
HAND2 = "Patrick Hand"
SANS = "Inter Display"

random.seed(7)


def rounded_rect(cr, x, y, w, h, r):
    cr.new_sub_path()
    cr.arc(x + w - r, y + r, r, -math.pi / 2, 0)
    cr.arc(x + w - r, y + h - r, r, 0, math.pi / 2)
    cr.arc(x + r, y + h - r, r, math.pi / 2, math.pi)
    cr.arc(x + r, y + r, r, math.pi, 3 * math.pi / 2)
    cr.close_path()


def wobbly_line(cr, x0, y0, x1, y1, amp=1.6, steps=24, start=True):
    if start:
        cr.move_to(x0, y0)
    for i in range(1, steps + 1):
        t = i / steps
        x = x0 + (x1 - x0) * t
        y = y0 + (y1 - y0) * t
        jitter = amp * math.sin(t * math.pi * 3 + random.random()) if i < steps else 0
        cr.line_to(x + jitter * 0.3, y + jitter)


def wobbly_rect(cr, x, y, w, h, amp=1.2):
    wobbly_line(cr, x, y, x + w, y, amp)
    wobbly_line(cr, x + w, y, x + w, y + h, amp, start=False)
    wobbly_line(cr, x + w, y + h, x, y + h, amp, start=False)
    wobbly_line(cr, x, y + h, x, y, amp, start=False)
    cr.close_path()


def logo(cr, x, y, size):
    """The repository logo (docs/images/logo.svg), drawn at `size` px."""
    s = size / 120
    cr.save()
    cr.translate(x, y)
    cr.scale(s, s)
    rounded_rect(cr, 0, 0, 120, 120, 28)
    cr.set_source_rgb(*ORANGE)
    cr.fill()
    # skewX(-12) about the centre
    cr.translate(60, 60)
    cr.transform(cairo.Matrix(1, 0, math.tan(math.radians(-12)), 1, 0, 0))
    cr.translate(-60, -60)
    cr.set_source_rgb(1, 1, 1)
    cr.set_line_width(11)
    cr.set_line_cap(cairo.LINE_CAP_ROUND)
    cr.set_line_join(cairo.LINE_JOIN_ROUND)
    cr.move_to(24, 84)
    cr.line_to(24, 38)
    cr.line_to(44, 62)
    cr.line_to(64, 38)
    cr.line_to(64, 84)
    cr.stroke()
    cr.move_to(92, 38)
    cr.line_to(92, 82)
    cr.move_to(79, 69)
    cr.line_to(92, 83)
    cr.line_to(105, 69)
    cr.stroke()
    cr.restore()


def text(cr, s, x, y, family, size, color, weight=cairo.FONT_WEIGHT_NORMAL):
    cr.select_font_face(family, cairo.FONT_SLANT_NORMAL, weight)
    cr.set_font_size(size)
    cr.set_source_rgb(*color)
    cr.move_to(x, y)
    cr.show_text(s)
    return cr.text_extents(s)


def width(cr, s, family, size, weight=cairo.FONT_WEIGHT_NORMAL):
    cr.select_font_face(family, cairo.FONT_SLANT_NORMAL, weight)
    cr.set_font_size(size)
    return cr.text_extents(s)[4]


def main(out):
    surface = cairo.ImageSurface(cairo.FORMAT_RGB24, W, H)
    cr = cairo.Context(surface)
    cr.set_source_rgb(*PAPER)
    cr.paint()

    # Faint hatched stripe along the bottom, echoing the chart bars.
    cr.save()
    cr.rectangle(0, H - 18, W, 18)
    cr.set_source_rgb(*ORANGE)
    cr.fill()
    cr.restore()

    margin = 72
    # Logo + wordmark
    logo(cr, margin, 70, 132)
    bold = cairo.FONT_WEIGHT_BOLD
    text(cr, "markitfast", margin + 132 + 36, 170, SANS, 112, INDIGO, bold)
    text(cr, "Documents to Markdown for LLMs, in Rust", margin + 132 + 40, 222, HAND2, 40, MUTED)

    # Headline stat
    y = 352
    # Lead with the warm Python API range; the CLI range is mostly Python startup.
    parts = [("15–87×", ORANGE), (" faster than MarkItDown", INDIGO)]
    x = margin
    for s, c in parts:
        ext = text(cr, s, x, y, HAND, 76, c)
        if s == "15–87×":
            # hand-drawn underline under the number
            cr.set_source_rgb(*ORANGE)
            cr.set_line_width(5)
            cr.set_line_cap(cairo.LINE_CAP_ROUND)
            wobbly_line(cr, x - 4, y + 16, x + ext[4] + 2, y + 12, amp=2.2)
            cr.stroke()
        x += ext[4]
    text(cr, "through the Python API, with both tools loaded", margin + 2, y + 62, HAND2, 50, INDIGO)

    # Format chips
    chips = ["PDF", "Word", "Excel", "PowerPoint", "HTML", "EPUB", "Outlook", "ZIP", "+ more"]
    cx, cy, ch = margin, 500, 50
    for label in chips:
        w = width(cr, label, HAND2, 30) + 34
        if cx + w > W - margin:
            break
        cr.set_source_rgb(1, 1, 1)
        wobbly_rect(cr, cx, cy, w, ch, amp=1.0)
        cr.fill_preserve()
        cr.set_source_rgb(*INDIGO)
        cr.set_line_width(2.6)
        cr.stroke()
        text(cr, label, cx + 17, cy + 35, HAND2, 30, INDIGO)
        cx += w + 14

    # Surfaces, bottom line
    text(cr, "CLI  ·  drop-in Python package  ·  MCP server  ·  MIT", margin, 596, HAND2, 30, MUTED)

    surface.write_to_png(out)


if __name__ == "__main__":
    main(sys.argv[1] if len(sys.argv) > 1 else "social-preview.png")
