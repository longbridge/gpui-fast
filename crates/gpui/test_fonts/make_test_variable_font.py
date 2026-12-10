#!/usr/bin/env python3
"""Generate GpuiTestVariable.ttf: a variable font with Regular and Bold
named instances.

Each glyph is a stem that is 100 units wide at weight 400 and 250 units wide
at weight 700. Tests use this to verify that asking for bold draws the Bold
instance instead of the default one.

Besides `wght`, the font has a `MONO` axis whose only value is named "Mono".
DirectWrite puts that name in the weight-stretch-style family name
("GpuiTestVariable Mono"), so tests also cover selecting the font by its
typographic family name ("GpuiTestVariable").

Run from this directory: `python3 make_test_variable_font.py`.
"""

from fontTools.fontBuilder import FontBuilder
from fontTools.pens.ttGlyphPen import TTGlyphPen
from fontTools.ttLib.tables.TupleVariation import TupleVariation

UPEM = 1000
OUT = "GpuiTestVariable.ttf"
FAMILY = "GpuiTestVariable"
ADVANCE = 600
STEM_LEFT = 100
REGULAR_STEM = 100
BOLD_STEM = 250
# GPUI skips primary fonts without an "m", which it measures layout with.
CHARS = "bdhilmnot"


def stem():
    pen = TTGlyphPen(None)
    right = STEM_LEFT + REGULAR_STEM
    pen.moveTo((STEM_LEFT, 0))
    pen.lineTo((STEM_LEFT, 700))
    pen.lineTo((right, 700))
    pen.lineTo((right, 0))
    pen.closePath()
    return pen.glyph()


def main():
    glyph_order = [".notdef", "space", *CHARS]
    builder = FontBuilder(UPEM, isTTF=True)
    builder.setupGlyphOrder(glyph_order)
    builder.setupCharacterMap({ord(" "): "space", **{ord(c): c for c in CHARS}})
    builder.setupGlyf(
        {
            ".notdef": TTGlyphPen(None).glyph(),
            "space": TTGlyphPen(None).glyph(),
            **{c: stem() for c in CHARS},
        }
    )
    builder.setupHorizontalMetrics({name: (ADVANCE, 0) for name in glyph_order})
    builder.setupHorizontalHeader(ascent=800, descent=-200)
    builder.setupNameTable(
        {
            "familyName": FAMILY,
            "styleName": "Regular",
            "uniqueFontIdentifier": f"{FAMILY}-Regular",
            "fullName": f"{FAMILY} Regular",
            "psName": f"{FAMILY}-Regular",
            "version": "Version 1.0",
        }
    )
    builder.setupOS2(
        sTypoAscender=800,
        sTypoDescender=-200,
        usWinAscent=800,
        usWinDescent=200,
        usWeightClass=400,
    )
    builder.setupPost()

    builder.setupFvar(
        axes=[
            ("wght", 400, 400, 700, "Weight"),
            ("MONO", 1, 1, 1, "Monospace"),
        ],
        instances=[
            {"location": {"wght": 400, "MONO": 1}, "stylename": "Regular"},
            {"location": {"wght": 700, "MONO": 1}, "stylename": "Bold"},
        ],
    )
    # The right edge (the last two points) moves out by the stem difference.
    # The four phantom points that follow the outline don't move.
    stem_deltas = [(0, 0), (0, 0)] + [(BOLD_STEM - REGULAR_STEM, 0)] * 2 + [(0, 0)] * 4
    builder.setupGvar(
        {c: [TupleVariation({"wght": (0, 1, 1)}, stem_deltas)] for c in CHARS}
    )
    builder.setupStat(
        [
            {
                "tag": "wght",
                "name": "Weight",
                "values": [
                    {"value": 400, "name": "Regular", "flags": 0x2},
                    {"value": 700, "name": "Bold"},
                ],
            },
            {
                "tag": "MONO",
                "name": "Monospace",
                "values": [{"value": 1, "name": "Mono"}],
            },
        ]
    )
    builder.save(OUT)


if __name__ == "__main__":
    main()
