"""Deterministic font selection shared by native title validation and rendering.

The desktop's bundled faces are the portable contract. A Windows-only font
cannot be reproduced exactly on Linux; choose a documented bundled substitute,
never try a project-supplied filesystem path. Missing bundled assets are a
packaging error, not a reason to silently change the selected face.
"""
import logging
from functools import lru_cache
from math import isfinite
from pathlib import Path

LOG = logging.getLogger(__name__)
FACES = {
    "Hanken Grotesk": {400: "HankenGrotesk-Regular.ttf", 500: "HankenGrotesk-Medium.ttf", 600: "HankenGrotesk-SemiBold.ttf", 700: "HankenGrotesk-Bold.ttf"},
    "Inter": {400: "Inter-Regular.ttf", 600: "Inter-SemiBold.ttf", 700: "Inter-Bold.ttf", 900: "Inter-Black.ttf"},
    "Montserrat": {400: "Montserrat-Regular.ttf", 700: "Montserrat-Bold.ttf", 800: "Montserrat-ExtraBold.ttf", 900: "Montserrat-Black.ttf"},
    "Space Grotesk": {400: "SpaceGrotesk-Regular.ttf", 500: "SpaceGrotesk-Medium.ttf", 700: "SpaceGrotesk-Bold.ttf"},
    "Londrina Solid": {400: "LondrinaSolid-Regular.ttf", 900: "LondrinaSolid-Black.ttf"},
    "Archivo Black": {400: "ArchivoBlack-Regular.ttf"},
    "Anton": {400: "Anton-Regular.ttf"},
    "Abril Fatface": {400: "AbrilFatface-Regular.ttf"},
    "Atomic Age": {400: "AtomicAge-Regular.ttf"},
    "Bangers": {400: "Bangers-Regular.ttf"},
    "Bebas Neue": {400: "BebasNeue-Regular.ttf"},
    "Black Ops One": {400: "BlackOpsOne-Regular.ttf"},
    "Bungee Hairline": {400: "BungeeHairline-Regular.ttf"},
    "Caveat Brush": {400: "CaveatBrush-Regular.ttf"},
    "DM Serif Display": {400: "DMSerifDisplay-Regular.ttf"},
    "Emilys Candy": {400: "EmilysCandy-Regular.ttf"},
    "Frijole": {400: "Frijole-Regular.ttf"},
    "Germania One": {400: "GermaniaOne-Regular.ttf"},
    "Hammersmith One": {400: "HammersmithOne-Regular.ttf"},
    "Kosugi Maru": {400: "KosugiMaru-Regular.ttf"},
    "Lobster": {400: "Lobster-Regular.ttf"},
    "Mystery Quest": {400: "MysteryQuest-Regular.ttf"},
    "Pacifico": {400: "Pacifico-Regular.ttf"},
    "Permanent Marker": {400: "PermanentMarker-Regular.ttf"},
    "Rubik Scribble": {400: "RubikScribble-Regular.ttf"},
    "Secular One": {400: "SecularOne-Regular.ttf"},
    "Shadows Into Light Two": {400: "ShadowsIntoLightTwo-Regular.ttf"},
    "Staatliches": {400: "Staatliches-Regular.ttf"},
    "Zen Tokyo Zoo": {400: "ZenTokyoZoo-Regular.ttf"},
    "Google Sans Code": {400: "GoogleSansCode-Variable.ttf"},
    "Pixelify Sans": {400: "PixelifySans-Variable.ttf"},
    "Noto Sans Arabic UI": {400: "NotoSansArabicUI-Concat.ttf"},
    "Noto Sans Bengali": {400: "NotoSansBengali-Concat.ttf"},
    "Noto Sans CJK SC": {400: "NotoSansCJKsc-Concat.otf"},
    "Noto Sans Devanagari": {400: "NotoSansDevanagari-Concat.ttf"},
    "Noto Sans Hebrew": {400: "NotoSansHebrew-Concat.ttf"},
    "Noto Sans Thai": {400: "NotoSansThai-Concat.ttf"},
}
ITALIC_FACES = {
    "Hanken Grotesk": {400: "HankenGrotesk-Italic.ttf"},
    "Inter": {400: "Inter-Italic.ttf"},
    "DM Serif Display": {400: "DMSerifDisplay-Italic.ttf"},
}

# These are portable substitutes, not claims that different typefaces are
# pixel-identical. Retired desktop faces follow concat-text's bundled default.
ALIASES = {
    "arial": "Inter", "arial black": "Inter", "helvetica": "Inter",
    "helvetica neue": "Hanken Grotesk", "synonym": "Hanken Grotesk",
    "calibri": "Hanken Grotesk", "aptos": "Hanken Grotesk",
    "segoe ui": "Inter", "verdana": "Inter", "tahoma": "Inter",
    "sans-serif": "Hanken Grotesk", "sans serif": "Hanken Grotesk",
    "times new roman": "DM Serif Display", "times": "DM Serif Display",
    "georgia": "DM Serif Display", "serif": "DM Serif Display",
    "courier new": "Google Sans Code", "courier": "Google Sans Code",
    "consolas": "Google Sans Code", "monospace": "Google Sans Code",
}
DEFAULT_FAMILY = "Hanken Grotesk"
CANONICAL = {family.casefold(): family for family in FACES}


def font_roots():
    """Use the same bundled files in a checkout and the installed worker."""
    return (Path(__file__).with_name("fonts"),
            Path(__file__).resolve().parents[3] / "upstream/src/crates/concat-text/fonts")


def _font_path(filename):
    for root in font_roots():
        path = root / filename
        if path.is_file():
            return path
    old = Path(__file__).with_name(filename)
    if old.is_file():
        return old
    raise ValueError(f"Caption font is missing from this worker: {filename}; rebuild the worker")


def _match_weight(weights, requested):
    # CSS/fontdb-style weight matching, including arbitrary native slider
    # values, preferring the appropriate direction around 400 and 500.
    weights = sorted(weights)
    if 400 <= requested <= 500:
        order = ([w for w in weights if requested <= w <= 500]
                 + [w for w in reversed(weights) if w < requested]
                 + [w for w in weights if w > 500])
    elif requested < 400:
        order = ([w for w in reversed(weights) if w <= requested]
                 + [w for w in weights if w > requested])
    else:
        order = ([w for w in weights if w >= requested]
                 + [w for w in reversed(weights) if w < requested])
    return order[0]


@lru_cache(maxsize=1024)
def _resolve_font(family, weight, italic):
    normalized = family.casefold()
    selected = CANONICAL.get(normalized, ALIASES.get(normalized, DEFAULT_FAMILY))
    faces = ITALIC_FACES.get(selected) if italic else None
    if faces is None:
        faces = FACES[selected]
    # Preserve the historical single-face Archivo Black normalization.
    matched = _match_weight(faces, weight)
    if normalized != selected.casefold() or matched != weight or (italic and selected not in ITALIC_FACES):
        LOG.warning("Portable title font substitution: %r weight=%s italic=%s -> %s (%s)",
                    family, weight, italic, selected, faces[matched])
    return _font_path(faces[matched])


def resolve_font(family, weight, italic=False):
    if (not isinstance(family, str) or len(family) > 256
            or type(weight) not in (int, float) or not isfinite(weight)
            or not 100 <= weight <= 900 or type(italic) is not bool):
        raise ValueError("Invalid caption styling fontFamily or fontWeight or italic")
    family = family.strip().strip('"').strip("'").strip()
    # The manifest accepts family names, never filesystem paths or URI-like
    # values. Unknown *names* may use the documented portable substitute.
    if (not family or family in (".", "..") or any(c in family for c in ("/", "\\", ":"))
            or any(ord(c) < 32 or ord(c) == 127 for c in family)):
        raise ValueError("Invalid caption font family: expected a family name, not a path")
    return _resolve_font(family, float(weight), italic)


def font_capabilities():
    return {
        "policy": "bundled-nearest-face-with-logged-portable-substitution",
        "weight_range": [100, 900],
        "families": {name: {"weights": sorted(faces),
                            "italic_weights": sorted(ITALIC_FACES.get(name, {}))}
                     for name, faces in FACES.items()},
        "aliases": dict(ALIASES),
        "unknown_family_fallback": DEFAULT_FAMILY,
        "custom_font_files_supported": False,
        "glyph_fallback": "bundled-grapheme-runs",
        "missing_glyph_policy": "visible-replacement-with-warning",
    }
