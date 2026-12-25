#!/usr/bin/env python3
"""Writes crates/caelum-ui/assets/emoticon/CaelumEmoticon.ttf.

GPUI lays out text without pictures in it, so a custom emoji among words keeps
its `:shortcode:` as text, drawn in this font, with its picture painted over
it. The font draws nothing: the printable ASCII characters take no room but
the colon, which takes 0.7 em, so a shortcode makes room for a picture as tall
as a line of text, whatever its length. Its vertical metrics are Inter's, so a
line holding one is as tall as any other.

    scripts/emoticon-font.py
"""

import struct
from pathlib import Path

OUT = Path(__file__).resolve().parent.parent / "crates/caelum-ui/assets/emoticon/CaelumEmoticon.ttf"

FAMILY = "Caelum Emoticon"
UNITS_PER_EM = 2048
# Inter's, from its hhea and OS/2 tables.
ASCENDER, DESCENDER = 1984, -494
# Two colons: 1.4 em, a 20 px line at 14 px text.
COLON = 1434

FIRST, LAST = 0x21, 0x7E
# Glyph 0 is .notdef; glyph `c - FIRST + 1` is character `c`.
GLYPHS = 1 + LAST - FIRST + 1
ADVANCES = [0] + [COLON if c == ord(":") else 0 for c in range(FIRST, LAST + 1)]


def checksum(data: bytes) -> int:
    data += b"\0" * (-len(data) % 4)
    return sum(struct.unpack(f">{len(data) // 4}I", data)) & 0xFFFFFFFF


def head() -> bytes:
    return struct.pack(
        ">IIIIHHqqhhhhHHhhh",
        0x00010000,  # version
        0x00010000,  # fontRevision 1.0
        0,  # checkSumAdjustment, set once the whole font is known
        0x5F0F3CF5,  # magicNumber
        0x0003,  # flags: baseline at y=0, left sidebearing at x=0
        UNITS_PER_EM,
        0,  # created
        0,  # modified
        0, 0, 0, 0,  # bounding box: no glyph draws anything
        0,  # macStyle
        8,  # lowestRecPPEM
        2,  # fontDirectionHint
        0,  # indexToLocFormat: short offsets
        0,  # glyphDataFormat
    )


def hhea() -> bytes:
    return struct.pack(
        ">IhhhHhhhhhhhhhhhH",
        0x00010000,
        ASCENDER,
        DESCENDER,
        0,  # lineGap
        max(ADVANCES),
        0, 0, 0,  # min left and right sidebearings, xMaxExtent
        1, 0, 0,  # caret slope rise, run, offset
        0, 0, 0, 0,  # reserved
        0,  # metricDataFormat
        GLYPHS,  # numberOfHMetrics
    )


def hmtx() -> bytes:
    return b"".join(struct.pack(">Hh", advance, 0) for advance in ADVANCES)


def maxp() -> bytes:
    # Version 1.0, for TrueType outlines; nothing to hint.
    return struct.pack(">IH13H", 0x00010000, GLYPHS, 0, 0, 0, 0, 2, 0, 0, 0, 0, 0, 0, 0, 0)


def glyf_loca() -> tuple[bytes, bytes]:
    # .notdef has no contours; every other glyph has no outline at all.
    notdef = struct.pack(">hhhhhH", 0, 0, 0, 0, 0, 0)
    offsets = [0] + [len(notdef) // 2] * GLYPHS
    return notdef, struct.pack(f">{len(offsets)}H", *offsets)


def cmap() -> bytes:
    # Format 4 with one segment for the printable ASCII range.
    ends, starts = [LAST, 0xFFFF], [FIRST, 0xFFFF]
    deltas = [(1 - FIRST) & 0xFFFF, 1]
    seg_count = len(ends)
    search_range = 2 * 2 ** (seg_count.bit_length() - 1)
    subtable = struct.pack(
        ">7H",
        4,
        16 + 8 * seg_count,
        0,
        seg_count * 2,
        search_range,
        seg_count.bit_length() - 1,
        seg_count * 2 - search_range,
    )
    subtable += struct.pack(f">{seg_count}H", *ends) + b"\0\0"
    subtable += struct.pack(f">{seg_count}H", *starts)
    subtable += struct.pack(f">{seg_count}H", *deltas)
    subtable += struct.pack(f">{seg_count}H", *[0] * seg_count)
    # Unicode BMP and Windows Unicode BMP, both to the one subtable.
    header = struct.pack(">HH", 0, 2) + struct.pack(">HHI", 0, 3, 20) + struct.pack(">HHI", 3, 1, 20)
    return header + subtable


def os2() -> bytes:
    return struct.pack(
        ">HhHHH" + "h" * 11 + "10s" + "4I" + "4s" + "3H" + "3h" + "2H" + "2I" + "2h" + "3H",
        4,  # version
        sum(ADVANCES) // len(ADVANCES),  # xAvgCharWidth
        400,  # usWeightClass
        5,  # usWidthClass
        0,  # fsType: installable
        1331, 1229, 0, 154,  # subscript
        1331, 1229, 0, 717,  # superscript
        102, 543,  # strikeout
        0,  # sFamilyClass
        bytes(10),  # panose
        1, 0, 0, 0,  # ulUnicodeRange: Basic Latin
        b"NONE",
        0x00C0,  # fsSelection: REGULAR, USE_TYPO_METRICS, as Inter's
        FIRST,
        LAST,
        ASCENDER,
        DESCENDER,
        0,  # sTypoLineGap
        ASCENDER,  # usWinAscent
        -DESCENDER,  # usWinDescent
        1, 0,  # ulCodePageRange: Latin 1
        1118, 1490,  # sxHeight, sCapHeight
        0,  # usDefaultChar
        0x20,  # usBreakChar
        0,  # usMaxContext
    )


def name() -> bytes:
    names = {
        1: FAMILY,
        2: "Regular",
        3: f"{FAMILY} Regular",
        4: FAMILY,
        5: "Version 1.000",
        6: FAMILY.replace(" ", "") + "-Regular",
    }
    records, strings = b"", b""
    for name_id, text in sorted(names.items()):
        encoded = text.encode("utf-16-be")
        records += struct.pack(">6H", 3, 1, 0x409, name_id, len(encoded), len(strings))
        strings += encoded
    return struct.pack(">3H", 0, len(names), 6 + len(records)) + records + strings


def post() -> bytes:
    # Version 3: no glyph names.
    return struct.pack(">IIhhIIIII", 0x00030000, 0, -150, 100, 0, 0, 0, 0, 0)


def font() -> bytes:
    glyf, loca = glyf_loca()
    tables = {
        b"OS/2": os2(),
        b"cmap": cmap(),
        b"glyf": glyf,
        b"head": head(),
        b"hhea": hhea(),
        b"hmtx": hmtx(),
        b"loca": loca,
        b"maxp": maxp(),
        b"name": name(),
        b"post": post(),
    }
    count = len(tables)
    search_range = 16 * 2 ** (count.bit_length() - 1)
    directory = struct.pack(
        ">IHHHH", 0x00010000, count, search_range, count.bit_length() - 1, count * 16 - search_range
    )
    offset = len(directory) + 16 * count
    records, body = b"", b""
    head_at = 0
    for tag, data in sorted(tables.items()):
        if tag == b"head":
            head_at = offset + len(body)
        records += struct.pack(">4sIII", tag, checksum(data), offset + len(body), len(data))
        body += data + b"\0" * (-len(data) % 4)
    whole = bytearray(directory + records + body)
    adjustment = (0xB1B0AFBA - checksum(bytes(whole))) & 0xFFFFFFFF
    whole[head_at + 8 : head_at + 12] = struct.pack(">I", adjustment)
    return bytes(whole)


if __name__ == "__main__":
    OUT.parent.mkdir(parents=True, exist_ok=True)
    OUT.write_bytes(font())
    print(f"wrote {OUT}")
