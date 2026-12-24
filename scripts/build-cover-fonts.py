#!/usr/bin/env python3
"""Rebuilds the cover fonts in assets/ from the upstream variable fonts.

    pip install fonttools uharfbuzz
    python scripts/build-cover-fonts.py GeistSerif-Regular.ttf Geist[wght].ttf assets/

Source: https://github.com/vercel/geist-font, fonts/GeistSerif/ttf and fonts/Geist/variable.

Each face is pinned to one weight and optical size, subset to Latin and
Cyrillic (Geist Serif has Latin only), and stripped of hinting and layout tables. ab_glyph reads only the
legacy `kern` table, so the kerning of the common pairs is copied into one.
The faces are renamed because they are modified versions.
"""
import io
import sys
from concurrent.futures import ProcessPoolExecutor
from pathlib import Path

import uharfbuzz as hb
from fontTools import subset
from fontTools.ttLib import TTFont, newTable
from fontTools.ttLib.tables._k_e_r_n import KernTable_format_0
from fontTools.varLib.instancer import instantiateVariableFont

CHARS = {
    *range(0x20, 0x7F), *range(0xA0, 0x180), *range(0x218, 0x21C),
    *range(0x400, 0x460), 0x490, 0x491, *range(0x1E80, 0x1E86), 0x1E9E, *range(0x1EA0, 0x1EFA),
    *range(0x2010, 0x2016), *range(0x2018, 0x201F), 0x2020, 0x2022, 0x2026, 0x202F, 0x2030, 0x2032,
    0x2033, 0x2039, 0x203A, 0x20AC, 0x20BD, 0x2116, 0x2122, *range(0x2190, 0x2194), 0x2212, 0x2248,
    0x2260, 0x2264, 0x2265,
}
KERNED = ("ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789"
          ".,:;-!?'\"/&()\u2013\u2014\u2018\u2019\u201c\u201d\u00ab\u00bb\u00c4\u00d6\u00dc\u00e4\u00f6\u00fc\u00e9\u00e8\u00e0")
MIN_KERN_EM = 0.008

FACES = [
    ("cover-serif-display.ttf", 0, None, "Feedbook Serif Display"),
    ("cover-sans-display.ttf", 1, {"wght": 700}, "Feedbook Sans Display"),
    ("cover-sans-text.ttf", 1, {"wght": 500}, "Feedbook Sans Text"),
]


def kern_pairs(data, cmap, upem):
    font = hb.Font(hb.Face(data))

    def advance(text, kern):
        buf = hb.Buffer()
        buf.add_str(text)
        buf.guess_segment_properties()
        hb.shape(font, buf, {"kern": kern, "liga": False, "calt": False, "clig": False})
        return sum(p.x_advance for p in buf.glyph_positions)

    pairs = {}
    for a in KERNED:
        for b in KERNED:
            value = advance(a + b, True) - advance(a + b, False)
            if abs(value) >= MIN_KERN_EM * upem and ord(a) in cmap and ord(b) in cmap:
                pairs[cmap[ord(a)], cmap[ord(b)]] = value
    return pairs


def build(source, axes, name, out):
    font = TTFont(source)
    if axes:
        font = instantiateVariableFont(font, axes)
    buf = io.BytesIO()
    font.save(buf)
    pairs = kern_pairs(buf.getvalue(), font.getBestCmap(), font["head"].unitsPerEm)

    options = subset.Options(hinting=False, layout_features=[], notdef_outline=True, glyph_names=False)
    options.drop_tables += ["GPOS", "GSUB", "GDEF", "STAT", "MVAR", "DSIG", "BASE", "meta"]
    # Keep glyph names while subsetting so the kern pairs still resolve.
    subsetter = subset.Subsetter(options)
    subsetter.populate(unicodes=CHARS)
    subsetter.subset(font)

    table = KernTable_format_0()
    table.coverage, table.format, table.tupleIndex, table.apple = 1, 0, None, False
    table.kernTable = pairs
    font["kern"] = newTable("kern")
    font["kern"].version, font["kern"].kernTables = 0, [table]

    keep = {0: font["name"].getDebugName(0), 13: font["name"].getDebugName(13), 14: font["name"].getDebugName(14),
            1: name, 2: "Regular", 4: name, 6: name.replace(" ", "")}
    font["name"].names = []
    for name_id, text in keep.items():
        if text:
            font["name"].setName(text, name_id, 3, 1, 0x409)
    font.save(out)
    print(f"{out}: {out.stat().st_size} bytes, {len(font.getBestCmap())} characters, {len(pairs)} kern pairs")


if __name__ == "__main__":
    if len(sys.argv) != 4:
        sys.exit(__doc__)
    with ProcessPoolExecutor() as pool:
        jobs = [pool.submit(build, sys.argv[1 + source], axes, name, Path(sys.argv[3]) / file)
                for file, source, axes, name in FACES]
        for job in jobs:
            job.result()
