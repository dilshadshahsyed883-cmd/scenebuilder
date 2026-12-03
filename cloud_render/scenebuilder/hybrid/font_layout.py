"""Portable glyph fallback for native title and caption rasterization.

Keep the selected face for supported grapheme clusters, shape contiguous runs
with Pillow/RAQM, and use one shared layout for measurement and drawing.
Only shipped font paths can enter the fallback catalogue.
"""
from functools import lru_cache
import logging
import re
from math import ceil, floor
from pathlib import Path
import unicodedata

from .fonts import FACES, ITALIC_FACES, _font_path, _match_weight

LOG = logging.getLogger(__name__)
SCRIPT_FAMILIES = (
    "Noto Sans Arabic UI", "Noto Sans Bengali", "Noto Sans CJK SC",
    "Noto Sans Devanagari", "Noto Sans Hebrew", "Noto Sans Thai",
)


@lru_cache(maxsize=64)
def _cmap(path):
    from fontTools.ttLib import TTFont
    with TTFont(path, lazy=True) as font:
        return frozenset(code for code, glyph in (font.getBestCmap() or {}).items()
                         if glyph not in (".notdef", "notdef"))


def _ignorable(char):
    code = ord(char)
    return (unicodedata.category(char) in ("Cc", "Cf")
            or 0xFE00 <= code <= 0xFE0F
            or 0xE0100 <= code <= 0xE01EF)


def _fallback_paths(primary):
    filename = Path(primary).name
    weight, italic = 400, False
    for italic_flag, catalogue in ((False, FACES), (True, ITALIC_FACES)):
        for faces in catalogue.values():
            for w, face in faces.items():
                if face == filename:
                    weight, italic = w, italic_flag
    order = ("Inter", "Hanken Grotesk", *SCRIPT_FAMILIES,
             *(name for name in FACES if name not in
               ("Inter", "Hanken Grotesk", *SCRIPT_FAMILIES)))
    result = []
    for family in order:
        faces = ITALIC_FACES.get(family) if italic else None
        faces = faces or FACES[family]
        path = str(_font_path(faces[_match_weight(faces, weight)]))
        if path != primary and path not in result:
            result.append(path)
    return tuple(result)


class FontLayout:
    """Per-cue font/layout cache; no mutable FreeType face shared by threads."""

    def __init__(self, primary, size, word_spacing=0.0):
        from PIL import ImageFont
        self.primary = str(primary)
        self.size = size
        self.word_spacing = word_spacing
        self._fonts = {self.primary: ImageFont.truetype(self.primary, size)}
        self._fallback = None
        self._choices = {}
        self._layouts = {}
        self._used = {self.primary}
        self._warned = set()

    def _font(self, path):
        from PIL import ImageFont
        if path not in self._fonts:
            self._fonts[path] = ImageFont.truetype(path, self.size)
        return self._fonts[path]

    def _supports(self, path, cluster):
        needed = [ord(c) for c in cluster if not _ignorable(c)]
        if not needed:
            return True
        cmap = _cmap(path)
        if not all(c in cmap for c in needed):
            return False
        # Some deliberately subsetted fonts retain cmap entries for empty
        # glyphs. Whitespace is intentionally blank; visible clusters aren't.
        if any(not c.isspace() and not _ignorable(c) for c in cluster):
            return self._font(path).getmask(cluster).getbbox() is not None
        return True

    def _choose(self, cluster):
        if cluster in self._choices:
            return self._choices[cluster]
        if cluster.isspace() or all(_ignorable(c) for c in cluster):
            answer = self.primary, cluster
        elif self._supports(self.primary, cluster):
            answer = self.primary, cluster
        else:
            if self._fallback is None:
                self._fallback = _fallback_paths(self.primary)
            answer = next(((path, cluster) for path in self._fallback
                           if self._supports(path, cluster)), None)
            if answer is None:
                # No bundled glyph exists. A visible replacement is safer
                # than blank titles, and the original project is unchanged.
                path = next((p for p in (self.primary, *self._fallback)
                             if self._supports(p, "\uFFFD")), None)
                if path is None:
                    path = str(_font_path(FACES["Inter"][400]))
                    answer = path, "?"
                else:
                    answer = path, "\uFFFD"
                if len(self._warned) < 32 and cluster not in self._warned:
                    LOG.warning("No bundled glyph for %r; using visible replacement", cluster)
                    self._warned.add(cluster)
        if len(self._choices) < 4096:
            self._choices[cluster] = answer
        return answer

    def runs(self, text):
        """Visual-order runs of (font path, logical text, shaping direction)."""
        import regex
        if text in self._layouts:
            return self._layouts[text]
        clusters = []
        # Preserve combining sequences, joiners and emoji sequences as units.
        for match in regex.finditer(r"\X", text):
            path, value = self._choose(match.group())
            clusters.append((match.start(), match.end(), path, value))
        # Preserve the existing full-line RAQM shaping when no fallback is
        # necessary, including ligatures, kerning and bidi text.
        if not clusters or all(path == self.primary and value == text[a:b]
                               for a, b, path, value in clusters):
            result = ((self.primary, text, None),)
        else:
            result = self._visual_runs(text, clusters)
        self._used.update(path for path, _, _ in result)
        if len(self._layouts) < 128:
            self._layouts[text] = result
        return result

    def _visual_runs(self, text, clusters):
        from bidi import algorithm as bidi
        storage = bidi.get_empty_storage()
        base = bidi.get_base_level(text)
        storage["base_level"] = base
        storage["base_dir"] = "R" if base else "L"
        bidi.get_embedding_levels(text, storage)
        for index, char in enumerate(storage["chars"]):
            char["original_index"] = index
        try:
            bidi.explicit_embed_and_overrides(storage)
            bidi.resolve_weak_types(storage)
            bidi.resolve_neutral_types(storage, False)
            bidi.resolve_implicit_levels(storage, False)
            bidi.reorder_resolved_levels(storage, False)
            owners = {}
            for index, (start, end, _, _) in enumerate(clusters):
                owners.update((i, index) for i in range(start, end))
            visual = []
            seen = set()
            for char in storage["chars"]:
                index = owners[char["original_index"]]
                if index not in seen:
                    visual.append((index, char["level"] % 2))
                    seen.add(index)
        except (AssertionError, KeyError, ValueError):
            # The Python bidi engine does not handle every isolate/control.
            # Keep graphemes intact and use their strong direction; complex
            # isolate layout remains an approximation, never a render crash.
            LOG.warning("Complex bidi controls in fallback text; using directional runs")
            visual = [(i, next((1 if unicodedata.bidirectional(c) in ("R", "AL") else 0
                                for c in value if unicodedata.bidirectional(c) in ("L", "R", "AL")), base))
                      for i, (_, _, _, value) in enumerate(clusters)]
            if base:
                visual.reverse()
        groups = []
        for index, direction in visual:
            _, _, path, value = clusters[index]
            if all(_ignorable(c) for c in value):
                continue
            step = -1 if direction else 1
            if (groups and groups[-1][0] == path and groups[-1][1] == direction
                    and index == groups[-1][2][-1][0] + step):
                groups[-1][2].append((index, value))
            else:
                groups.append((path, direction, [(index, value)]))
        return tuple((path, "".join(value for _, value in sorted(parts)),
                      "rtl" if direction else "ltr")
                     for path, direction, parts in groups) or ((self.primary, "", None),)

    def _positioned(self, text):
        x = 0.0
        for path, value, direction in self.runs(text):
            font = self._font(path)
            kwargs = {"direction": direction} if direction is not None else {}
            if not self.word_spacing:
                yield x, font, value, kwargs
                x += font.getlength(value, **kwargs)
                continue
            parts = re.findall(r"\s+|\S+", value)
            if direction == "rtl":
                parts.reverse()
            for part in parts:
                yield x, font, part, kwargs
                x += font.getlength(part, **kwargs)
                if part.isspace():
                    x += self.word_spacing * len(part)

    def getlength(self, text):
        return max((x + font.getlength(value, **kwargs) + (self.word_spacing * len(value) if value.isspace() else 0)
                    for x, font, value, kwargs in self._positioned(text)), default=0.0)

    def getbbox(self, text, anchor="ls", stroke_width=0):
        boxes = []
        for x, font, value, kwargs in self._positioned(text):
            left, top, right, bottom = font.getbbox(value, anchor=anchor,
                                                     stroke_width=stroke_width, **kwargs)
            boxes.append((floor(x + left), top, ceil(x + right), bottom))
        if not boxes:
            return 0, 0, 0, 0
        return (min(b[0] for b in boxes), min(b[1] for b in boxes),
                max(b[2] for b in boxes), max(b[3] for b in boxes))

    def getmetrics(self):
        metrics = [self._font(path).getmetrics() for path in self._used]
        return max(m[0] for m in metrics), max(m[1] for m in metrics)

    def draw(self, draw, xy, text, **kwargs):
        for x, font, value, direction in self._positioned(text):
            draw.text((xy[0] + x, xy[1]), value, font=font, **kwargs, **direction)
