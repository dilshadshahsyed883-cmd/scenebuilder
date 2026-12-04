"""SRT captions, karaoke timing, and cached CUDA subtitle composition.

Pillow rasterizes glyph textures; video frames and their blend stay on CUDA.
Cue and word boundaries are half-open intervals measured in milliseconds.
"""
from __future__ import annotations

from bisect import bisect_right
from collections import OrderedDict
from collections.abc import Mapping, Sequence
from dataclasses import dataclass, field
from fractions import Fraction
from math import ceil, floor, isfinite
import re
import unicodedata

from .contract import FrameRate, cuda, rgba


_TIMESTAMP = r"(\d{2,}):([0-5]\d):([0-5]\d)[,.](\d{3})"
_RANGE = re.compile(rf"{_TIMESTAMP}\s+-->\s+{_TIMESTAMP}")
_RGBA = tuple[int, int, int, int]


def _interval(start: int, end: int) -> None:
    if type(start) is not int or type(end) is not int or not 0 <= start < end:
        raise ValueError("Caption intervals need increasing nonnegative integer milliseconds")


@dataclass(frozen=True)
class WordTiming:
    text: str
    start_ms: int
    end_ms: int

    def __post_init__(self):
        _interval(self.start_ms, self.end_ms)
        if not isinstance(self.text, str) or not re.fullmatch(r"\S+", self.text):
            raise ValueError("A karaoke timing needs exactly one word")


@dataclass(frozen=True)
class Cue:
    number: int
    start_ms: int
    end_ms: int
    text: str
    words: tuple[WordTiming, ...] = ()
    _word_starts: tuple[int, ...] = field(init=False, repr=False)

    def __post_init__(self):
        _interval(self.start_ms, self.end_ms)
        if type(self.number) is not int or self.number < 1:
            raise ValueError("Caption cue needs a positive integer number")
        if not isinstance(self.text, str) or not self.text.strip():
            raise ValueError("Caption cue needs text")
        words = tuple(self.words)
        if any(not isinstance(word, WordTiming) for word in words):
            raise TypeError("Caption cue words must be WordTiming values")
        if words and tuple(re.findall(r"\S+", self.text)) != tuple(word.text for word in words):
            raise ValueError(f"Cue {self.number}: timings must match its words in order")
        previous = self.start_ms
        for word in words:
            if word.start_ms < previous or word.end_ms > self.end_ms:
                raise ValueError(f"Cue {self.number}: word timings overlap or exceed the cue")
            previous = word.end_ms
        object.__setattr__(self, "words", words)
        object.__setattr__(self, "_word_starts", tuple(word.start_ms for word in words))

    def active_word(self, time_ms: int | Fraction) -> int | None:
        index = bisect_right(self._word_starts, time_ms) - 1
        if index >= 0 and time_ms < self.words[index].end_ms:
            return index
        return None


def _milliseconds(values: tuple[str, ...]) -> int:
    hours, minutes, seconds, ms = map(int, values)
    return ((hours * 60 + minutes) * 60 + seconds) * 1000 + ms


def parse_srt(source: str, word_timings: Mapping[int, Sequence[WordTiming]] | None = None
              ) -> tuple[Cue, ...]:
    """Parse plain-text SRT, with optional word timings keyed by SRT cue number."""
    source = source.removeprefix("\ufeff").replace("\r\n", "\n").replace("\r", "\n").strip()
    if word_timings is None:
        word_timings = {}
    cues = []
    seen = set()
    for block in re.split(r"\n[^\S\n]*\n+", source) if source else ():
        lines = block.strip().split("\n")
        if len(lines) < 3 or not re.fullmatch(r"[0-9]+", lines[0].strip()):
            raise ValueError("Invalid SRT cue header or missing text")
        number = int(lines[0])
        if number in seen:
            raise ValueError(f"Duplicate SRT cue {number}")
        times = _RANGE.fullmatch(lines[1].strip())
        if times is None:
            raise ValueError(f"Cue {number}: invalid SRT timestamps")
        cues.append(Cue(number, _milliseconds(times.groups()[:4]),
                        _milliseconds(times.groups()[4:]), "\n".join(lines[2:]),
                        tuple(word_timings.get(number, ()))))
        seen.add(number)
    if set(word_timings) - seen:
        raise ValueError("Word timings reference an unknown SRT cue")
    return tuple(sorted(cues, key=lambda cue: (cue.start_ms, cue.number)))


@dataclass(frozen=True)
class CaptionAccent:
    kind: int
    color: _RGBA
    width: float
    height: float
    spacing: float
    offset_x: float
    offset_y: float
    opacity: float
    feather: float

    def __post_init__(self):
        if type(self.kind) is not int or not 0 <= self.kind <= 3:
            raise ValueError("Invalid native text accent kind")
        if len(self.color) != 4 or any(type(v) is not int or not 0 <= v <= 255 for v in self.color):
            raise ValueError("Invalid native text accent color")
        for value, lo, hi in ((self.width,.01,1),(self.height,.002,1),(self.spacing,0,.2),
                              (self.offset_x,-.5,.5),(self.offset_y,-.5,.5),
                              (self.opacity,0,1),(self.feather,0,1)):
            if type(value) not in (int,float) or not isfinite(value) or not lo <= value <= hi:
                raise ValueError("Invalid native text accent bounds")


@dataclass(frozen=True)
class CaptionStyle:
    font: str | None = None
    font_size: int = 48
    fill: _RGBA = (255, 255, 255, 255)
    highlight: _RGBA = (255, 218, 51, 255)
    word_background: _RGBA = (0, 0, 0, 0)
    max_width: int = 0
    max_height: int = 0
    outline: _RGBA = (0, 0, 0, 255)
    background: _RGBA = (0, 0, 0, 170)
    outline_width: int = 2
    padding: int = 10
    padding_x: int | None = None
    padding_y: int | None = None
    margin: int = 24
    plate_radius: int = 0
    placement: str = "bottom"
    # Native Concat captions are placed by the center of their text block.
    # An unset anchor preserves the SRT renderer's edge placement/stacking.
    anchor: tuple[float, float] | None = None
    shadow: bool = False
    opacity: float = 1.0
    # Keep equal styles on different tracks in separate renderer batches.
    track_rank: int = 0
    align: str = "center"
    line_height: float = 1.2
    word_spacing: float = 0.0
    max_lines: int = 0
    # Hashable (constants, keyed tracks, first frame, end frame).
    motion: tuple | None = None
    background_fit: bool = False
    decoration: CaptionAccent | None = None
    backdrop: CaptionAccent | None = None
    mask: object | None = None
    mask_motion: tuple | None = None
    # Hashable normalized style for authored text requiring native tracking.
    # Ordinary SRT, karaoke and zero-tracking titles retain the existing path.
    native_title: str | None = None

    def __post_init__(self):
        if self.native_title is not None and (self.anchor is None or not isinstance(self.native_title,str)):
            raise ValueError("Native title rasterization requires a normalized title style and anchor")
        if type(self.background_fit) is not bool:
            raise ValueError("Invalid caption background fit flag")
        if type(self.max_lines) is not int or not 0 <= self.max_lines <= 3 or not isfinite(self.word_spacing) or not 0 <= self.word_spacing <= 16384:
            raise ValueError("Invalid caption line limit or word spacing")
        if self.align not in ("left","center","right") or not .5 <= self.line_height <= 10:
            raise ValueError("Invalid text alignment or line height")
        for color in (self.fill, self.highlight, self.outline, self.background, self.word_background):
            if (not isinstance(color, tuple) or len(color) != 4
                    or any(type(c) is not int or not 0 <= c <= 255 for c in color)):
                raise ValueError("Caption colors must be 8-bit RGBA tuples")
        if any(value is not None and (type(value) is not int or not 0 <= value <= 512)
               for value in (self.padding_x, self.padding_y)):
            raise ValueError("Caption padding must be 0–512 pixels")
        sizes = (self.font_size, self.outline_width, self.padding, self.margin, self.plate_radius)
        limits = ((8, 540 if self.anchor is not None else 512),
                  (0, 32), (0, 128), (0, 512), (0, 512))
        if any(type(size) is not int or not low <= size <= high
               for size, (low, high) in zip(sizes, limits)):
            raise ValueError("Caption font size, outline, padding, or margin is out of range")
        if any(type(value) is not int or not 0 <= value <= 16384 for value in (self.max_width, self.max_height)):
            raise ValueError("Invalid native caption box size")
        if self.placement not in ("top", "bottom"):
            raise ValueError("Caption placement must be top or bottom")
        if self.anchor is not None and (not isinstance(self.anchor, tuple) or len(self.anchor) != 2
                                        or any(type(value) not in (int, float) or not 0 <= value <= 1
                                               for value in self.anchor)):
            raise ValueError("Caption anchor must be a pair of fractions in the frame")
        if type(self.shadow) is not bool or not isfinite(self.opacity) or not 0 <= self.opacity <= 1:
            raise ValueError("Invalid caption shadow or opacity")


def _direction(text: str) -> str | None:
    for char in text:
        bidi = unicodedata.bidirectional(char)
        if bidi == "L":
            return "ltr"
        if bidi in ("R", "AL"):
            return "rtl"
    return None


def _text_width(font, text):
    """Account for shaped advances and glyph overhangs before wrapping."""
    left, _, right, _ = font.getbbox(text, anchor="ls")
    return max(font.getlength(text), right - left)


def _wrapped_lines(text, font, available, native=False):
    """Wrap at word boundaries and retain each line's first logical word."""
    index = 0
    lines = []
    for paragraph in text.splitlines():
        if native and _text_width(font, paragraph) <= available:
            # Retain empty native lines and spacing between their words.
            count = len(paragraph.split())
            lines.append((paragraph.strip(), index, count))
            index += count
            continue
        line = []
        first = index
        for word in paragraph.split():
            if _text_width(font, word) > available:
                raise ValueError("Caption word exceeds the available width")
            if line and _text_width(font, " ".join((*line, word))) > available:
                lines.append((" ".join(line), first, len(line)))
                line = []
                first = index
            line.append(word)
            index += 1
        if line:
            lines.append((" ".join(line), first, len(line)))
    return lines


def _accent_layer(size, a, frame_width, frame_height, cx, cy, bottom, backdrop):
    """Same normalized mask contract as concat-text; glyphs still use Pillow."""
    import numpy as np
    from PIL import Image
    w, h = max(1, a.width*frame_width), max(1, a.height*frame_height)
    gap = a.spacing*frame_height
    x0 = cx+a.offset_x*frame_width
    y0 = cy+a.offset_y*frame_height if backdrop else bottom+gap+h/2+a.offset_y*frame_height
    extra = h+gap if not backdrop and a.kind == 2 else 0
    x1,x2=max(0,int(np.floor(x0-w/2-2))),min(size[0],int(np.ceil(x0+w/2+2)))
    y1,y2=max(0,int(np.floor(y0-h*.8-2))),min(size[1],int(np.ceil(y0+h*.8+extra+2)))
    if x2<=x1 or y2<=y1:
        return None
    u=(np.arange(x1,x2,dtype=np.float32)[None,:]+.5-x0)/(w/2)
    v=(np.arange(y1,y2,dtype=np.float32)[:,None]+.5-y0)/(h/2)
    def smooth(z):
        t=np.clip(z,0,1)
        return t*t*(3-2*t)
    if backdrop:
        radius=np.sqrt(u*u+v*v)
        f=max(a.feather,.02)
        if a.kind==1:
            mask=np.clip(1-radius,0,1)**(.5+2*f)
        else:
            mask=smooth((1-radius)/f)
            if a.kind==3:
                mask*=1-.35*np.minimum(radius,1)
    else:
        rough=(np.sin(u*47)*.10+np.sin(u*113)*.06)*(2.5 if a.kind==3 else 1)
        def line(z):
            return smooth(np.minimum(1-np.abs(u),1-np.abs(z-rough))/(.04+a.feather*.35))
        mask=line(v)
        if a.kind==2:
            mask=np.maximum(mask,line(v-2*(1+gap/h)))
        if a.kind in (1,2):
            mask*=.75+.25*np.abs(np.sin(u*197+v*11))
    rgba=np.empty((y2-y1,x2-x1,4),dtype=np.uint8)
    rgba[:,:,:3]=a.color[:3]
    rgba[:,:,3]=np.rint(np.clip(mask*a.opacity*a.color[3],0,255)).astype(np.uint8)
    return Image.fromarray(rgba), (x1,y1)


def _with_accents(texture, style, frame_width, frame_height, words_height):
    from PIL import Image
    active=[(a,b) for a,b in ((style.backdrop,True),(style.decoration,False)) if a is not None and a.kind and a.opacity]
    if not active:
        return texture
    # Keep the existing title anchor fixed; symmetric room for local effects.
    half_w=texture.width/2
    half_h=texture.height/2
    for a,b in active:
        half_w=max(half_w,abs(a.offset_x*frame_width)+a.width*frame_width/2+2)
        y=a.offset_y*frame_height if b else words_height/2+a.spacing*frame_height+a.height*frame_height/2+a.offset_y*frame_height
        extra=(a.height+a.spacing)*frame_height if not b and a.kind==2 else 0
        half_h=max(half_h,abs(y)+a.height*frame_height*.8+extra+2)
    # Bounded to a frame and clipped naturally by the compositor.
    w=max(texture.width,min(frame_width,2*int(half_w+1)))
    h=max(texture.height,min(frame_height,2*int(half_h+1)))
    out=Image.new("RGBA",(w,h))
    for a,b in active:
        layer=_accent_layer(out.size,a,frame_width,frame_height,w/2,h/2,h/2+words_height/2,b)
        if layer is not None:
            out.alpha_composite(layer[0],layer[1])
    out.alpha_composite(texture,((w-texture.width)//2,(h-texture.height)//2))
    return out


def _native_title_texture(cue, active, style, frame_width, frame_height):
    """Render the authored title with the exact shared native glyph layout.

    The frame-sized transparent surface preserves the native alignment anchor
    and mask coordinate space. The existing CUDA compositor owns motion and
    blending. A missing/failing painter is an explicit error, never fallback.
    """
    import io
    import json
    import subprocess
    from PIL import Image

    if active is not None or cue.words:
        raise ValueError("Native tracked title does not support timed karaoke")
    authored=json.loads(style.native_title)
    authored["content"]=cue.text
    request=json.dumps({"width":frame_width,"height":frame_height,"style":authored},
                       allow_nan=False).encode("utf-8")
    try:
        result=subprocess.run(["concat-title-raster"],input=request,capture_output=True,
                              check=True,timeout=30)
        with Image.open(io.BytesIO(result.stdout)) as image:
            if image.size!=(frame_width,frame_height):
                raise ValueError("Native title rasterizer returned incorrect dimensions")
            texture=image.convert("RGBA")
    except (OSError, subprocess.SubprocessError, ValueError) as exc:
        raise ValueError(f"Native title rasterization failed for cue {cue.number}") from exc
    if style.opacity != 1:
        texture.putalpha(texture.getchannel("A").point(lambda value: round(value*style.opacity)))
    return texture


def _glyph_texture(cue: Cue, active: int | None, style: CaptionStyle,
                   frame_width: int, frame_height: int):
    from PIL import Image, ImageDraw, ImageFilter, ImageFont

    if style.native_title is not None:
        return _native_title_texture(cue,active,style,frame_width,frame_height)
    from .font_layout import FontLayout
    px = style.padding if style.padding_x is None else style.padding_x
    py = style.padding if style.padding_y is None else style.padding_y
    native = style.anchor is not None
    safe_width = frame_width - 2 * style.margin
    safe_height = frame_height - 2 * style.margin
    if style.max_width > safe_width or style.max_height > safe_height:
        raise ValueError(
            f"Cue {cue.number} at {cue.start_ms} ms: Caption box exceeds safe frame bounds "
            f"(width={style.max_width}, height={style.max_height}, frame={frame_width}x{frame_height}, "
            f"margin={style.margin}, anchor={style.anchor})")
    reserve = 2 * (px + style.outline_width)
    box_limit = style.max_width or safe_width
    # Native titles treat the authored wrap box as a preference, as the
    # desktop shaper does: a word may grow it up to the safe frame width.
    # Placement is a separate transform; do not change layout when it moves.
    # SRT keeps its explicit wrap width and frame-margin policy.
    relaxed_limit = safe_width if native else box_limit
    if relaxed_limit - reserve < 1:
        raise ValueError("Frame too narrow for the caption style")

    words = cue.text.split()
    font_size = style.font_size
    while True:
        font = (FontLayout(style.font, font_size, style.word_spacing * font_size / style.font_size) if style.font
                else ImageFont.load_default(size=font_size))
        longest = max(_text_width(font, word) for word in words)
        effective_limit = min(relaxed_limit, max(box_limit, ceil(longest) + reserve, reserve + 1))
        available = effective_limit - reserve
        if longest > available:
            if font_size == 1:
                raise ValueError(f"Cue {cue.number} at {cue.start_ms} ms: text cannot fit even at minimum glyph size")
            font_size = max(1, min(font_size - 1, floor(font_size * available / longest)))
            continue

        lines = _wrapped_lines(cue.text, font, available, native=native)
        boxes = [font.getbbox(line, anchor="ls", stroke_width=style.outline_width)
                 for line, _, _ in lines]
        shadow_radius = max(1, round(font_size * .04)) if style.shadow else 0
        shadow_offset = (round(font_size * .05), round(font_size * .07))
        # Symmetric padding keeps the text center fixed when the shadow is enabled.
        extra = max(shadow_offset) + 3 * shadow_radius if style.shadow else 0
        pad_x, pad_y = px + extra, py + extra
        width = max(right - left for left, _, right, _ in boxes) + 2 * pad_x
        if not native:
            ascent = max(-top for _, top, _, _ in boxes)
            descent = max(bottom for _, _, _, bottom in boxes)
            line_height = ascent + descent + max(1, font_size // 6)
        else:
            ascent, descent = font.getmetrics()
            ascent = max(ascent, *(-top for _, top, _, _ in boxes))
            descent = max(descent, *(bottom for _, _, _, bottom in boxes))
            line_height = max(1, round(font_size * style.line_height))
        natural_height = (len(lines) - 1) * line_height + ascent + descent + 2 * pad_y
        width = max(1, width, effective_limit if style.max_width else 0)
        height = max(1, natural_height, style.max_height)
        vertical_extra = (height - natural_height) // 2
        line_limit_ok = not style.max_lines or len(lines) <= style.max_lines
        if width - 2 * extra <= safe_width and height - 2 * extra <= safe_height and (line_limit_ok or font_size == 1):
            break
        if font_size == 1:
            raise ValueError(f"Cue {cue.number} at {cue.start_ms} ms: caption cannot fit the available frame area")
        # Retry smaller glyphs before allocating a texture. Keep timing,
        # explicit lines, logical word identities, anchor and style intact.
        font_size = max(1, min(font_size - 1, floor(font_size * .9)))

    texture = Image.new("RGBA", (width, height), (0, 0, 0, 0))
    if style.background[3]:
        plate_box=(0,0,width-1,height-1)
        if style.background_fit:
            natural_w=max(right-left for left,_,right,_ in boxes)
            text_x=pad_x if style.align=="left" else width-pad_x-natural_w if style.align=="right" else (width-natural_w)//2
            text_y=pad_y+vertical_extra
            plate_box=(max(0,text_x-px),max(0,text_y-py),
                       min(width-1,text_x+natural_w+px-1),
                       min(height-1,text_y+(len(lines)-1)*line_height+ascent+descent+py-1))
        ImageDraw.Draw(texture).rounded_rectangle(
            plate_box,
            radius=min(style.plate_radius, width // 2, height // 2),
            fill=style.background,
        )
    fill_mask = Image.new("L", texture.size)
    outline_mask = Image.new("L", texture.size)
    highlight_box = None
    outline_draw, fill_draw = ImageDraw.Draw(outline_mask), ImageDraw.Draw(fill_mask)
    for row, ((line, first, count), (left, _, right, _)) in enumerate(zip(lines, boxes)):
        x = ((pad_x if style.align=="left" else width-pad_x-(right-left) if style.align=="right"
              else (width-(right-left))//2)-left)
        y = pad_y + ascent + row * line_height + vertical_extra
        if isinstance(font, FontLayout):
            font.draw(outline_draw, (x, y), line, fill=255, stroke_fill=255,
                      stroke_width=style.outline_width, anchor="ls")
            font.draw(fill_draw, (x, y), line, fill=255, anchor="ls")
        else:
            outline_draw.text((x, y), line, fill=255, stroke_fill=255,
                              stroke_width=style.outline_width, font=font, anchor="ls")
            fill_draw.text((x, y), line, fill=255, font=font, anchor="ls")
        if active is not None and first <= active < first + count:
            words = tuple(re.finditer(r"\S+", line))
            word = words[active - first]
            directions = {_direction(token.group()) for token in words} - {None}
            if len(directions) > 1:
                raise ValueError("Karaoke requires a single writing direction per line")
            start, end = font.getlength(line[:word.start()]), font.getlength(line[:word.end()])
            if directions == {"rtl"}:
                advance = font.getlength(line)
                start, end = advance - end, advance - start
            gap = font.getlength(" ") / 2
            highlight_box = (max(0, round(x + start - gap)),
                             max(0, y - ascent), min(width, round(x + end + gap)),
                             min(height, y + descent))

    def color_layer(color, mask):
        layer = Image.new("RGBA", texture.size, color)
        layer.putalpha(mask.point(lambda value: value * color[3] // 255))
        return layer

    if highlight_box is not None and style.word_background[3]:
        ImageDraw.Draw(texture).rounded_rectangle(highlight_box,
            radius=min(max(2, style.plate_radius), (highlight_box[2]-highlight_box[0])//2,
                       (highlight_box[3]-highlight_box[1])//2), fill=style.word_background)
    if style.shadow:
        shade = Image.new("L", texture.size)
        shade.paste(fill_mask, shadow_offset)
        shade = shade.filter(ImageFilter.GaussianBlur(radius=shadow_radius))
        texture.alpha_composite(color_layer((0, 0, 0, 150), shade))
    if style.outline_width:
        texture.alpha_composite(color_layer(style.outline, outline_mask))
    if highlight_box is not None:
        accent_mask = Image.new("L", texture.size)
        accent_mask.paste(fill_mask.crop(highlight_box), highlight_box)
        fill_mask.paste(0, highlight_box)
        texture.alpha_composite(color_layer(style.highlight, accent_mask))
    texture.alpha_composite(color_layer(style.fill, fill_mask))
    texture=_with_accents(texture,style,frame_width,frame_height,(len(lines)-1)*line_height+ascent+descent)
    if style.opacity != 1:
        texture.putalpha(texture.getchannel("A").point(lambda value: round(value * style.opacity)))
    return texture


def _tile_region(frame_shape, tile_shape, style, offset):
    height, width = frame_shape[:2]
    rows, cols = tile_shape[:2]
    if style.anchor is None:
        top = height - offset - rows if style.placement == "bottom" else offset
        left = (width - cols) // 2
    else:
        x, y = style.anchor
        top = round(height * y - rows / 2)
        left = round(width * x - cols / 2)
    return top, left, max(0, top), min(height, top + rows), max(0, left), min(width, left + cols)


class CaptionRenderer:
    """Render caption cues onto a CUDA surface, caching bounded RGBA glyph tiles."""

    def __init__(self, cues: Sequence[Cue], style: CaptionStyle = CaptionStyle(),
                 texture_cache_bytes: int = 32 * 1024 * 1024):
        if type(texture_cache_bytes) is not int or texture_cache_bytes < 0:
            raise ValueError("Caption texture cache size must be a nonnegative integer")
        self.style = style
        self.cues = tuple(sorted(cues, key=lambda cue: (cue.start_ms, cue.number)))
        self._starts = tuple(cue.start_ms for cue in self.cues)
        self._latest_ends = []
        latest = 0
        for cue in self.cues:
            latest = max(latest, cue.end_ms)
            self._latest_ends.append(latest)
        self._cache_limit = texture_cache_bytes
        self._cache_bytes = 0
        self._textures = OrderedDict()

    def active(self, frame_index: int, rate: FrameRate) -> tuple[tuple[Cue, int | None], ...]:
        """Return visible cues and active words for the exact frame presentation time."""
        time_ms = rate.seconds(frame_index) * 1000
        matches = []
        for index in range(bisect_right(self._starts, time_ms) - 1, -1, -1):
            if self._latest_ends[index] <= time_ms:
                break
            cue = self.cues[index]
            if time_ms < cue.end_ms:
                matches.append((cue, cue.active_word(time_ms)))
        return tuple(reversed(matches))

    def _texture(self, cp, cue, word, width, height):
        key = (cp.cuda.Device().id, cue, word, self.style, width, height)
        existing = self._textures.get(key)
        if existing is not None:
            self._textures.move_to_end(key)
            return existing

        import numpy as np

        glyphs = np.asarray(_glyph_texture(cue, word, self.style, width, height))
        tile = cp.asarray(glyphs, blocking=True)
        if tile.nbytes <= self._cache_limit:
            while self._cache_bytes + tile.nbytes > self._cache_limit:
                _, oldest = self._textures.popitem(last=False)
                self._cache_bytes -= oldest.nbytes
            self._textures[key] = tile
            self._cache_bytes += tile.nbytes
        return tile

    def _motion_transform(self, index):
        from .animations import Transform
        from .project import ease
        constants, tracks, first, end=self.style.motion
        values=dict(constants)
        fraction=min(1,max(0,(index-first)/(end-first)))
        for name,points in tracks:
            right=bisect_right(points,fraction,key=lambda p:p[0])
            if right in (0,len(points)):
                values[name]=points[0 if right==0 else -1][1]
            else:
                a,b=points[right-1],points[right]
                weight=ease((fraction-a[0])/(b[0]-a[0]),b[2])
                values[name]=a[1]+(b[1]-a[1])*weight
        values["opacity"]=min(1,max(0,values["opacity"]))
        values["scale"]=min(8,max(.05,values["scale"]))
        return Transform(**values)

    def _mask_at(self, index):
        spec = self.style.mask
        if spec is None or self.style.mask_motion is None:
            return spec
        from dataclasses import replace
        from .project import Picture, MASK_KEYS, MASK_BOUNDS
        tracks, first, end = self.style.mask_motion
        fraction = min(1, max(0, (index-first)/(end-first)))
        values = {}
        for prop, points in tracks:
            low, high = MASK_BOUNDS[prop]
            values[MASK_KEYS[prop]] = min(high, max(low, Picture.sample_keys(points, fraction)))
        return replace(spec, **values)

    def apply(self, frame, frame_index: int, rate: FrameRate):
        frame = rgba(frame)
        active = self.active(frame_index, rate)
        if not active:
            return frame

        cp = cuda()
        result = frame.copy()
        height, width = result.shape[:2]
        offset = self.style.margin
        stacked_bottom = self.style.anchor is None and self.style.placement == "bottom"
        for cue, word in reversed(active) if stacked_bottom else active:
            tile = self._texture(cp, cue, word, width, height)
            top, left, visible_top, visible_bottom, visible_left, visible_right = _tile_region(
                result.shape, tile.shape, self.style, offset)
            offset += tile.shape[0] + self.style.padding
            tile_pixels = tile.astype(cp.float32)/255
            mask = self._mask_at(frame_index)
            if mask is not None:
                from .canvas_shapes import apply_mask
                scale = self._motion_transform(frame_index).scale if self.style.motion is not None else 1
                tile_pixels = apply_mask(tile_pixels, mask, (tile.shape[1], tile.shape[0]), scale)
            if self.style.motion is not None:
                from .animations import apply_transform
                # Render once at the native centered anchor, then use the
                # existing alpha-aware CUDA transform, never CPU frame copies.
                layer=cp.zeros_like(result)
                if visible_top<visible_bottom and visible_left<visible_right:
                    layer[visible_top:visible_bottom,visible_left:visible_right]=tile_pixels[
                        visible_top-top:visible_bottom-top,visible_left-left:visible_right-left]
                foreground=apply_transform(layer,self._motion_transform(frame_index))
                src_alpha=foreground[...,3:4]
                dst_alpha=result[...,3:4]*(1-src_alpha)
                alpha=src_alpha+dst_alpha
                result[...,:3]=(foreground[...,:3]*src_alpha+result[...,:3]*dst_alpha)/cp.where(alpha>0,alpha,1)
                result[...,3:4]=alpha
                continue
            if visible_top >= visible_bottom or visible_left >= visible_right:
                continue
            foreground = tile_pixels[visible_top - top:visible_bottom - top,
                              visible_left - left:visible_right - left]
            target = result[visible_top:visible_bottom, visible_left:visible_right]
            src_alpha = foreground[..., 3:4]
            dst_alpha = target[..., 3:4] * (1 - src_alpha)
            alpha = src_alpha + dst_alpha
            rgb = foreground[..., :3] * src_alpha + target[..., :3] * dst_alpha
            target[..., :3] = rgb / cp.where(alpha > 0, alpha, 1)
            target[..., 3:4] = alpha
        return result
