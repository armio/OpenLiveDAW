#!/usr/bin/env python3
"""Build the fonts bundled in the app (crates/oldaw-app/assets/fonts) from Inter.

Inter (https://rsms.me/inter, SIL Open Font License 1.1) is downloaded from the
Google Fonts repository as one variable font and cut into static fonts, because
GPUI loads static faces only:

  Inter          opsz 14, weights 400 500 600 700   text, controls, labels
  Inter Display  opsz 32, weights 400 600 700       clock, timecode, titles
  Inter Caps     opsz 14, weights 500 700, tracked  short all-caps labels

Small capitals clump together at caption sizes; they need a little space between
letters (tracking). GPUI has no letter-spacing, so Inter Caps is Inter with
0.06 em added to every glyph, like CSS letter-spacing but split evenly before and
after each letter, so that a word stays centered in its box. The app uses it only for
short all-caps labels (ARM, MUTE, SOLO, CLIP, PLAYHEAD, the transport).

Two of Inter's alternates are made the default glyphs, so that no letter can be
mistaken for another, on every platform and without OpenType features at run time:
a capital I with serifs (cv08) and a lowercase l with a tail (cv05). "Kick In"
can then never read as "Kick ln", and l, I and 1 are three different shapes.

The fonts are subset to Latin, punctuation and the symbols the app uses; other
characters (a track name in another script) fall back to a system font. All
OpenType layout features are kept; the app turns on `tnum` for numbers.

Needs: python3 -m pip install fonttools
Run:   python3 scripts/build-fonts.py
"""

import hashlib
import io
import shutil
import sys
import urllib.request
from pathlib import Path

from fontTools import subset
from fontTools.ttLib import TTFont
from fontTools.varLib import instancer

SOURCE = "https://raw.githubusercontent.com/google/fonts/main/ofl/inter/"
VARIABLE = "Inter%5Bopsz,wght%5D.ttf"
LICENSE = "OFL.txt"
# The variable font the bundled files were cut from. A new upstream release changes
# this; check the result in the app and update it.
VARIABLE_SHA256 = "29160a80ff49ddcab2c97711247e08b1fab27a484a329ce8b813d820dc559031"

OUT = Path(__file__).resolve().parent.parent / "crates/oldaw-app/assets/fonts"

TEXT_OPSZ = 14
DISPLAY_OPSZ = 32
STYLES = {400: "Regular", 500: "Medium", 600: "SemiBold", 700: "Bold"}
TEXT_WEIGHTS = (400, 500, 600, 700)
DISPLAY_WEIGHTS = (400, 600, 700)
CAPS_WEIGHTS = (500, 700)
# Tracking of Inter Caps, in em.
CAPS_TRACKING = 0.06

# Characters the app can show: Basic Latin, Latin-1, Latin Extended-A, general
# punctuation (dashes, ellipsis, en space, bullets), super/subscripts, currency, letter-like
# symbols, arrows, the minus sign and geometric shapes.
UNICODES = (
    "U+0020-007E,U+00A0-017F,U+2000-206F,U+2070-209F,U+20AC,"
    "U+2100-215F,U+2190-21FF,U+2212,U+2215,U+25A0-25FF"
)

# Alternates made the default glyph: character -> glyph name in Inter.
FROZEN = {"I": "I.1", "l": "l.ss02"}


def fetch(name: str) -> bytes:
    with urllib.request.urlopen(SOURCE + name, timeout=60) as response:
        return response.read()


def set_names(font: TTFont, family: str, style: str) -> None:
    """Name the face so that platforms group it as `family` with weight `style`."""
    names = font["name"]
    for record in list(names.names):
        if record.nameID in (1, 2, 3, 4, 6, 16, 17, 21, 22):
            names.removeNames(nameID=record.nameID)
    full = f"{family} {style}"
    postscript = f"{family}-{style}".replace(" ", "")
    # Legacy family/style (1, 2): Regular and Bold belong to the family itself, the
    # other weights are their own legacy family; 16/17 carry the real grouping.
    legacy_family = family if style in ("Regular", "Bold") else full
    legacy_style = style if style in ("Regular", "Bold") else "Regular"
    for name_id, value in (
        (1, legacy_family),
        (2, legacy_style),
        (3, f"{postscript};openlivedaw"),
        (4, full),
        (6, postscript),
        (16, family),
        (17, style),
    ):
        names.setName(value, name_id, 3, 1, 0x409)
    font["OS/2"].fsSelection &= ~0b1100001  # clear italic, bold, regular bits
    if style == "Regular":
        font["OS/2"].fsSelection |= 0b1000000
    elif style == "Bold":
        font["OS/2"].fsSelection |= 0b100000
    font["head"].macStyle = 0b1 if style == "Bold" else 0


def freeze_alternates(font: TTFont) -> None:
    glyphs = set(font.getGlyphOrder())
    for table in font["cmap"].tables:
        if not table.isUnicode():
            continue
        for char, glyph in FROZEN.items():
            if glyph not in glyphs:
                sys.exit(f"Inter no longer has glyph {glyph}; update FROZEN")
            if ord(char) in table.cmap:
                table.cmap[ord(char)] = glyph


def subset_font(font: TTFont) -> None:
    options = subset.Options()
    options.layout_features = ["*"]
    options.name_IDs = ["*"]
    options.name_languages = ["*"]
    options.notdef_outline = True
    options.glyph_names = False
    subsetter = subset.Subsetter(options)
    subsetter.populate(unicodes=subset.parse_unicodes(UNICODES))
    subsetter.subset(font)


def track(font: TTFont, em: float) -> None:
    """Add `em` of space to every glyph that has a width, half before it and half after.

    CSS letter-spacing puts all of it after each letter, which leaves a tracked word off
    center in its box by half the spacing. Here every outline moves right by half, so a
    word keeps equal space at both ends. Composite glyphs (accented letters) are built from
    the moved outlines and move with them; marks keep their zero width and move with the
    letters they attach to.
    """
    extra = round(em * font["head"].unitsPerEm)
    before = extra // 2
    glyf = font["glyf"]
    metrics = font["hmtx"].metrics
    for name in font.getGlyphOrder():
        glyph = glyf[name]
        if glyph.numberOfContours > 0:
            glyph.coordinates.translate((before, 0))
    for name in font.getGlyphOrder():
        glyph = glyf[name]
        advance, lsb = metrics[name]
        if glyph.numberOfContours != 0:
            glyph.recalcBounds(glyf)
            lsb = glyph.xMin
        metrics[name] = (advance + extra if advance > 0 else advance, lsb)
    font["hhea"].advanceWidthMax += extra


def cut(
    variable: bytes, opsz: int, weight: int, family: str, tracking: float = 0.0
) -> TTFont:
    font = TTFont(io.BytesIO(variable))
    font = instancer.instantiateVariableFont(font, {"opsz": opsz, "wght": weight})
    font["OS/2"].usWeightClass = weight
    freeze_alternates(font)
    subset_font(font)
    if tracking:
        track(font, tracking)
    set_names(font, family, STYLES[weight])
    # Keep the upstream dates, so that a rebuild of the same source gives the same bytes.
    font["head"].modified = font["head"].created
    font.recalcTimestamp = False
    return font


def main() -> None:
    variable = fetch(VARIABLE)
    digest = hashlib.sha256(variable).hexdigest()
    if digest != VARIABLE_SHA256:
        print(f"note: upstream Inter changed (sha256 {digest}); check the result in the app")
    if OUT.exists():
        shutil.rmtree(OUT)
    OUT.mkdir(parents=True)
    for weight in TEXT_WEIGHTS:
        path = OUT / f"Inter-{STYLES[weight]}.ttf"
        cut(variable, TEXT_OPSZ, weight, "Inter").save(path)
        print(f"{path.name}: {path.stat().st_size // 1024} KB")
    for weight in DISPLAY_WEIGHTS:
        path = OUT / f"InterDisplay-{STYLES[weight]}.ttf"
        cut(variable, DISPLAY_OPSZ, weight, "Inter Display").save(path)
        print(f"{path.name}: {path.stat().st_size // 1024} KB")
    for weight in CAPS_WEIGHTS:
        path = OUT / f"InterCaps-{STYLES[weight]}.ttf"
        cut(variable, TEXT_OPSZ, weight, "Inter Caps", CAPS_TRACKING).save(path)
        print(f"{path.name}: {path.stat().st_size // 1024} KB")
    (OUT / "OFL.txt").write_bytes(fetch(LICENSE))
    print(f"sha256 of the variable font: {digest}")


if __name__ == "__main__":
    main()
