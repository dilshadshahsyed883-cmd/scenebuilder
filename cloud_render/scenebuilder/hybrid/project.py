"""Read the native Concat manifest without modifying it or its media."""
from __future__ import annotations

import json
import os
import shutil
import subprocess
from bisect import bisect_right
from dataclasses import dataclass, field, replace
from math import ceil, floor, isfinite
from pathlib import Path

from .animations import Transform
from .compositor import BLEND_MODES
from .canvas import CanvasBackground, parse_background
from .viewport import Viewport, parse_viewport
from .canvas_shapes import Rectangle, RectangleMask, parse_shape, parse_mask
from .particles import PARTICLE_IDS, ParticleEffect, parse_effect
from .captions import CaptionAccent, CaptionStyle, Cue, WordTiming
from .fonts import resolve_font, CANONICAL, ALIASES, DEFAULT_FAMILY
from .contract import FrameSpan
from .filters import FilterSettings, CINEMATIC_LUT_IDS, CINEMATIC_EFFECT_PARAMS
from .adjust import ADJUST, Adjust, parse_adjust
from .looks import FILTER_LOOKS
from .transitions import (NATIVE_TRANSITIONS, TRANSITION_TIMINGS, Transition,
                          split_transition_shutter_params)
from .transition_sfx import project_transition_audio, local_sfx_available

FPS = 30
WIDTH, HEIGHT = 1920, 1080
KEYS = {"scale": "scale", "offsetX": "pan_x", "offsetY": "pan_y",
        "rotation": "rotation_degrees", "opacity": "opacity"}
MASK_KEYS = {"maskX": "x", "maskY": "y", "maskWidth": "width",
             "maskHeight": "height", "maskRotation": "rotation",
             "maskRoundness": "roundness", "maskFeather": "feather",
             "maskExpansion": "expansion", "maskOpacity": "opacity"}
MASK_BOUNDS = {"maskX": (-2, 2), "maskY": (-2, 2), "maskWidth": (.01, 4),
               "maskHeight": (.01, 4), "maskRotation": (-36000, 36000),
               "maskRoundness": (0, 1), "maskFeather": (0, 1),
               "maskExpansion": (-1, 1), "maskOpacity": (0, 1)}
EASE = {"in": (.42, 0, 1, 1), "out": (0, 0, .58, 1), "inOut": (.42, 0, .58, 1)}
EXPOSURE = "concat.exposure"
CONTRAST = "concat.contrast"
SATURATION = "concat.saturation"
VIGNETTE = "concat.vignette"
MOTION_BLUR = "concat.motion-blur"
ANIMATION_BLUR = "concat.animation-motion-blur"
NATIVE_COLOR_PARAMS = {EXPOSURE: ("stops", -4, 4), CONTRAST: ("amount", -100, 100),
                       SATURATION: ("amount", -100, 100)}
TRANSITIONS = {"cross-fade": ("dissolve", "left"), "fade-black": ("fade", "left"),
               "fade-white": ("native-fade-white", "left"),
               "push": ("slide", "left"), "zoom": ("zoom", "left"),
               "wipe-left": ("wipe", "left"), "wipe-right": ("wipe", "right")}


def _expand_parameterized_motion(document):
    """Expand v2 using the same Rust motion generator as the desktop editor.

    Only the active timeline is rendered. Do not multiply memory by expanding
    the editor's redundant flat mirror or inactive timeline snapshots.
    """
    if not isinstance(document, dict) or document.get("version", 1) != 2:
        return document
    timelines = document.get("timelines")
    if (not isinstance(timelines, list) or not 1 <= len(timelines) <= 128
            or not all(isinstance(item, dict) for item in timelines)):
        raise ValueError("Invalid parameterized Concat timelines")
    active = next((item for item in timelines
                   if item.get("id") == document.get("activeTimelineId")), timelines[0])
    clips = active.get("clips")
    if not isinstance(clips, list) or len(clips) > 50000:
        raise ValueError("Invalid parameterized Concat clip count")
    binary = os.environ.get("CONCAT_MOTION_EXPAND") or shutil.which("concat-motion-expand")
    if not binary:
        raise ValueError("Worker lacks the parameterized motion generator; update the GPU image")
    payload = dict(document, timelines=[active])
    payload.pop("clips", None)
    try:
        result = subprocess.run(
            [binary], input=json.dumps(payload, ensure_ascii=False, separators=(",", ":"), allow_nan=False).encode(),
            stdout=subprocess.PIPE, stderr=subprocess.PIPE, timeout=60, check=True,
        )
        expanded = json.loads(result.stdout)
        if not isinstance(expanded, dict) or expanded.get("version") != 1:
            raise ValueError("Invalid expanded animation document")
        return expanded
    except (OSError, subprocess.SubprocessError, ValueError, RecursionError) as exc:
        raise ValueError("Invalid or unsupported parameterized animation; project not rendered") from exc


def validate_gpu_manifest(document):
    """Run the render planner without reading media from the desktop's paths."""
    document = project_transition_audio(document)
    document = _expand_parameterized_motion(document)
    timeline = _validated_timeline(document)
    _plan_project(document, timeline, _media_path)
    return timeline


def _validated_timeline(document):
    if not isinstance(document, dict) or document.get("version", 1) != 1:
        raise ValueError("Unsupported Concat project version")
    timelines = document.get("timelines", [document])
    if not isinstance(timelines, list) or not timelines or not all(
            isinstance(item, dict) for item in timelines):
        raise ValueError("Concat project has no valid timeline")
    timeline = next((item for item in timelines
                     if item.get("id") == document.get("activeTimelineId")), timelines[0])
    video = timeline.get("video") or document.get("video") or {}
    if not isinstance(video, dict) or (
            video.get("width"), video.get("height"), video.get("rateNum"),
            video.get("rateDen"), video.get("colorSpace", "sdr")) != (
            WIDTH, HEIGHT, FPS, 1, "sdr"):
        raise ValueError("GPU supports only 1920x1080 30fps SDR timelines")
    # Native Canvas accepts none, blur (0–100%) and solid color.
    # Image-backed Canvas is still fail-closed until the worker can match it.
    parse_background(timeline.get("background"))
    tracks, clips, media = (timeline.get("tracks"), timeline.get("clips"), document.get("media"))
    if not all(isinstance(value, list) for value in (tracks, clips, media)):
        raise ValueError("Invalid tracks, clips, or media table in Concat project")

    def index_by_id(items, label):
        result = {}
        for item in items:
            ident = item.get("id") if isinstance(item, dict) else None
            if not isinstance(ident, str) or not ident or ident in result:
                raise ValueError(f"Invalid or duplicate {label} ID in Concat project")
            result[ident] = item
        return result

    # Resource bounds allow thousands of edits without unbounded planner work.
    if len(timelines) > 128 or len(tracks) > 512 or len(clips) > 50000 or len(media) > 20000:
        raise ValueError("GPU project exceeds limits: 128 timelines, 512 tracks, 50000 clips or 20000 media records")
    track_ids = index_by_id(tracks, "track")
    media_items = index_by_id(media, "media")
    index_by_id(clips, "clip")
    unsupported_fields = ("cutout", "stabilize", "enhanced",
                          "transitionOut")
    if not clips:
        raise ValueError("Active timeline has no clips to render")
    for clip in clips:
        ident = clip["id"]
        kind = clip.get("kind")
        if kind not in ("image", "video", "audio", "text", "layer", "shape"):
            raise ValueError(f"Unsupported GPU clip kind {kind} on {ident}")
        track_id = clip.get("trackId")
        if not isinstance(track_id, str) or track_id not in track_ids:
            raise ValueError(f"Missing track for GPU clip {ident}")
        if kind in ("image", "video", "audio"):
            media_id = clip.get("mediaId")
            item = media_items.get(media_id) if isinstance(media_id, str) else None
            if not item or item.get("placeholder"):
                raise ValueError(f"Missing or placeholder media for GPU clip {ident}")
            if kind == "image" and _media_path(item).suffix.lower() not in (
                    ".jpg", ".jpeg", ".png"):
                raise ValueError(
                    f"GPU clip {ident} has an unsupported still-image type; use JPEG or PNG")
        if clip.get("background") is not None:
            background = parse_background(clip["background"])
            if background is not None and kind not in ("image", "video"):
                raise ValueError(f"Unsupported GPU Canvas background on clip {ident}")
        if "canvasViewportV1" in clip:
            if kind not in ("image","video"): raise ValueError(f"Unsupported Canvas viewport on clip {ident}")
            parse_viewport(clip["canvasViewportV1"])
        if clip.get("mask") is not None:
            if kind not in ("image", "video", "text", "shape"): raise ValueError(f"Unsupported GPU mask on clip {ident}")
            parse_mask(clip["mask"])
        if kind == "shape": parse_shape(clip.get("shape"))
        elif clip.get("shape") is not None: raise ValueError(f"Unsupported shape on clip {ident}")
        for field in unsupported_fields:
            if clip.get(field):
                raise ValueError(f"Unsupported GPU feature {field} on clip {ident}")
        blend = clip.get("blend", "") or "normal"
        if blend not in BLEND_MODES or (blend != "normal" and kind not in ("image", "video", "shape")):
            raise ValueError(f"Unsupported GPU blend mode on clip {ident}")
        crop = parse_crop(clip.get("crop"), ident)
        if crop is not None and kind not in ("image", "video"):
            raise ValueError(f"Unsupported GPU crop on clip {ident}")
        for field in ("stretchX", "stretchY"):
            value = number(clip.get(field, 1), f"{field} on {ident}")
            if not .1 <= value <= 10:
                raise ValueError(f"Invalid GPU {field} on clip {ident}: expected 0.1–10")
            if value != 1 and kind not in ("image", "video"):
                raise ValueError(f"Unsupported GPU {field} for {kind} on clip {ident}")
        if clip.get("filters"):
            if kind not in ("audio", "video"):
                raise ValueError(f"Unsupported audio filters on {kind} clip {ident}")
            audio_filter_chain(clip)
        if clip.get("speedCurve"):
            if kind not in ("audio", "video"):
                raise ValueError(f"Unsupported speed curve on {kind} clip {ident}")
            speed_points(clip)
        owner = clip.get("generatedMotionV1")
        if isinstance(owner, dict) and "parameterOnly" in owner:
            raise ValueError(f"Unexpanded parameterized motion on clip {ident}")
        keys = clip.get("keys") or []
        if not isinstance(keys, list):
            raise ValueError(f"Invalid GPU keyframes on clip {ident}")
        if len(keys) > 2048:
            raise ValueError(f"GPU clip {ident} has too many animation keyframes (2048 maximum)")
        for key in keys:
            prop = key.get("property") if isinstance(key, dict) else None
            if prop == "volume" and kind in ("audio", "video"):
                continue
            if isinstance(prop, str) and prop in MASK_KEYS and kind in ("image", "video", "text", "shape"):
                continue  # Validated as a native mask track below.
            if kind not in ("image", "video", "layer", "shape", "text") or not isinstance(prop, str) or prop not in KEYS:
                raise ValueError(f"Unsupported GPU keyframe {prop} on clip {ident}")
        _mask_tracks(clip, ident)
        if kind in ("audio", "video"):
            _volume_keys(clip)
        effects = clip.get("videoEffects") or []
        if not isinstance(effects, list):
            raise ValueError(f"Invalid GPU effects on clip {ident}")
        if len(effects) > 256:
            raise ValueError(f"GPU clip {ident} has too many effects (256 maximum)")
        for effect in effects:
            if not isinstance(effect, dict):
                raise ValueError(f"Invalid GPU effect on clip {ident}")
            if effect.get("enabled", True) is False:
                continue
            effect_id = effect.get("id")
            if (kind not in ("image", "video", "layer")
                    or not (effect_id in ("concat.box-blur", "concat.gaussian-blur", MOTION_BLUR)
                            or (effect_id == ANIMATION_BLUR and kind in ("image", "video"))
                            or effect_id == ADJUST
                            or (kind != "layer" and effect_id in NATIVE_COLOR_PARAMS)
                            or effect_id in CINEMATIC_LUT_IDS
                            or effect_id in CINEMATIC_EFFECT_PARAMS
                            or (kind == "layer" and effect_id in FILTER_LOOKS)
                            or effect_id in PARTICLE_IDS)):
                raise ValueError(f"Unsupported GPU effect {effect_id} on clip {ident}")
        transition = clip.get("transitionIn")
        if transition is not None:
            if not isinstance(transition, dict):
                raise ValueError(f"Unsupported GPU transition on clip {ident}")
            transition_id = transition.get("id")
            if (kind not in ("image", "video") or not isinstance(transition_id, str)
                    or (transition_id not in TRANSITIONS and transition_id not in NATIVE_TRANSITIONS)
                    or type(transition.get("timing", "linear")) is not str
                    or transition.get("timing", "linear") not in TRANSITION_TIMINGS
                    or set(transition) - {"id", "duration", "intensity", "params", "timing"}):
                raise ValueError(f"Unsupported GPU transition {transition_id} on clip {ident}")
        if kind == "text" and any(clip.get(field) for field in ("flipH", "flipV")):
            raise ValueError(f"Unsupported text mirroring on clip {ident}")
        if kind in ("audio", "video") and clip.get("preservePitch", True) is False:
            raise ValueError(f"GPU requires preserved audio pitch on clip {ident}")
    return timeline


def number(value, name):
    if type(value) not in (float, int) or not isfinite(value):
        raise ValueError(f"Invalid {name} in Concat project")
    return float(value)


def parse_crop(spec, ident="?"):
    """Native crop fractions, in source coordinates before fitting."""
    if spec is None:
        return None
    fields = ("left", "top", "right", "bottom")
    if not isinstance(spec, dict) or set(spec) != set(fields):
        raise ValueError(f"Invalid GPU crop on clip {ident}")
    values = tuple(number(spec[key], f"crop {key} on {ident}") for key in fields)
    left, top, right, bottom = values
    if any(not 0 <= n <= .9 for n in values) or left + right > .9 + 1e-9 or top + bottom > .9 + 1e-9:
        raise ValueError(f"Invalid GPU crop bounds on clip {ident}")
    return values if any(values) else None


def positive_time(value, name):
    result = number(value, name)
    if not 0 <= result <= 14400:
        raise ValueError(f"{name} is outside the supported four-hour range")
    return result


def checked_easing(curve, context):
    """Validate native easing before accepting a render plan."""
    if curve is None or (isinstance(curve, str) and curve in ("linear", *EASE)):
        return curve
    if isinstance(curve, (list, tuple)) and len(curve) == 4:
        return tuple(number(value, context) for value in curve)
    raise ValueError(f"Invalid {context}")


def ease(fraction, curve):
    if isinstance(curve, str):
        curve = EASE.get(curve)
    if not isinstance(curve, (tuple, list)) or len(curve) != 4:
        return fraction
    x1, y1, x2, y2 = (number(point, "keyframe easing") for point in curve)
    # Match concat_core::animate::Ease::apply and its bounded Newton solve.
    x1, x2 = min(max(x1, 0), 1), min(max(x2, 0), 1)
    fraction = min(max(fraction, 0.0), 1.0)
    if fraction == 0 or fraction == 1 or (x1 == y1 and x2 == y2):
        return fraction

    def axis(t, p1, p2):
        inv = 1 - t
        return 3 * inv * inv * t * p1 + 3 * inv * t * t * p2 + t * t * t

    # Hermite-generated tracks have an identity time axis.
    if x1 == 1.0/3.0 and x2 == 2.0/3.0:
        return axis(fraction, y1, y2)

    t = fraction
    for _ in range(8):
        error = axis(t, x1, x2) - fraction
        if abs(error) < 1e-7:
            return axis(t, y1, y2)
        inv = 1 - t
        slope = 3 * inv * inv * x1 + 6 * inv * t * (x2 - x1) + 3 * t * t * (1 - x2)
        if abs(slope) < 1e-9:
            break
        next_t = t - error / slope
        if not 0 <= next_t <= 1:
            break
        t = next_t

    lo, hi = 0.0, 1.0
    t = fraction
    for _ in range(32):
        at = axis(t, x1, x2)
        if abs(at - fraction) < 1e-7:
            break
        if at > fraction:
            hi = t
        else:
            lo = t
        t = (lo + hi) / 2
    return axis(t, y1, y2)


@dataclass(frozen=True)
class NativeColorEffect:
    """A native color pass with one constant or animated catalogue parameter."""

    id: str
    value: float
    keys: tuple[tuple[float, float, tuple | str | None], ...]
    start: float
    duration: float
    bounds: tuple[float, float] | None = None

    def at_frame(self, index):
        if not self.keys:
            return self.value
        fraction = (index / FPS - self.start) / self.duration
        right = bisect_right(self.keys, fraction, key=lambda point: point[0])
        if right == 0:
            return self.keys[0][1]
        if right == len(self.keys):
            return self.keys[-1][1]
        left, after = self.keys[right - 1], self.keys[right]
        if fraction == left[0]:
            return left[1]
        weight = ease((fraction - left[0]) / (after[0] - left[0]), after[2])
        minimum, maximum = self.bounds if self.bounds is not None else NATIVE_COLOR_PARAMS[self.id][1:]
        return min(maximum, max(minimum, left[1] + (after[1] - left[1]) * weight))


@dataclass(frozen=True)
class MotionBlur:
    length: NativeColorEffect
    angle: NativeColorEffect

    def at_frame(self, index):
        return self.length.at_frame(index), self.angle.at_frame(index)


@dataclass(frozen=True)
class GaussianBlur:
    radius: NativeColorEffect


@dataclass(frozen=True)
class AnimationBlur:
    strength: NativeColorEffect


@dataclass
class Picture:
    id: str
    kind: str
    path: Path | None
    span: FrameSpan
    source_start: float
    speed: float
    constants: dict
    keys: dict = field(default_factory=dict)
    filters: tuple[FilterSettings | NativeColorEffect | Adjust | ParticleEffect | MotionBlur | AnimationBlur | GaussianBlur, ...] = ()
    transition: Transition | None = None
    outgoing: Picture | None = None
    flip_h: bool = False
    flip_v: bool = False
    background: CanvasBackground | None = None
    shape: Rectangle | None = None
    mask: RectangleMask | None = None
    canvas_backdrop: bool = False
    canvas_companion: bool = False
    viewport: Viewport | None = None
    crop: tuple[float, float, float, float] | None = None
    blend: str = "normal"
    speed_curve: tuple = ()
    compound_timing: tuple[float, float] | None = None
    mask_keys: dict = field(default_factory=dict)
    key_timing: tuple[float, float] | None = None

    def source_offset(self, frames):
        length = self.span.end - self.span.start
        if not self.speed_curve:
            return frames * self.speed / FPS
        return length / FPS * speed_consumed(self.speed_curve, frames / length)

    def progress(self, index):
        timing = self.key_timing if self.key_timing is not None else self.compound_timing
        if timing is not None:
            start, duration = timing
            fraction = min(max((index / FPS - start) / duration, 0), 1)
        else:
            fraction = min(max((index - self.span.start) / (self.span.end - self.span.start), 0), 1)
        return fraction

    @staticmethod
    def sample_keys(points, fraction):
        right = bisect_right(points, fraction, key=lambda point: point[0])
        if right in (0, len(points)):
            return points[0 if right == 0 else -1][1]
        left, after = points[right - 1], points[right]
        if fraction == left[0]:
            return left[1]
        weight = ease((fraction - left[0]) / (after[0] - left[0]), after[2])
        return left[1] + (after[1] - left[1]) * weight

    def mask_at(self, index):
        if self.mask is None or not self.mask_keys:
            return self.mask
        fraction = self.progress(index)
        values = {}
        for prop, points in self.mask_keys.items():
            low, high = MASK_BOUNDS[prop]
            values[MASK_KEYS[prop]] = min(high, max(low, self.sample_keys(points, fraction)))
        return replace(self.mask, **values)

    def transform(self, index):
        fraction = self.progress(index)
        values = self.constants.copy()
        for name, points in self.keys.items():
            values[name] = self.sample_keys(points, fraction)
        values["opacity"] = min(max(values["opacity"], 0), 1)
        values["scale"] = min(max(values["scale"], .0001), 1e4)
        content = Transform(**values)
        return self.viewport.compose(content) if self.viewport is not None else content


@dataclass(frozen=True)
class Sound:
    path: Path
    start: int
    source_start: float
    seconds: float
    speed: float
    stream: int | None
    volume: float
    fade_in: float
    fade_out: float
    volume_keys: tuple = ()
    key_start: float = 0.0
    key_duration: float = 0.0
    filter_chain: str = ""
    speed_curve: tuple = ()
    # Standalone audio is independent of the 30 fps picture clock.
    start_sample: int | None = None
    # Absolute half-open sample window of the activated parent ancestry.
    compound_window: tuple[int, int] | None = None


@dataclass(frozen=True)
class NativeCut:
    rank: int
    transition: Transition
    outgoing: Picture
    incoming: Picture
    hold_outgoing: bool
    # Legacy cuts use the same scheduling object in compound scopes,
    # but must not change their original audio or source-handle behavior.
    extend_audio: bool = True
    # Render-only connected chain, including any root clips touching it.
    compound: bool = False
    # Parent-owned cuts reference atomic clip or compound surfaces, not just leaves.
    parent_owned: bool = False
    scope_path: tuple[str, ...] = ()
    seam_frame: int | None = None

    def outgoing_frame(self, index):
        return min(index, self.outgoing.span.end - 1) if self.hold_outgoing else index


@dataclass(frozen=True)
class Project:
    lanes: tuple[tuple[Picture, ...], ...]
    captions: tuple[tuple[Cue, CaptionStyle], ...]
    sounds: tuple[Sound, ...]
    frames: int
    native_cuts: tuple[NativeCut, ...] = ()
    background_rank: int | None = None
    # Only explicitly styled groups become render nodes. Legacy group metadata
    # remains an editor-only construct, exactly as in the native contract.
    compound_parents: dict = field(default_factory=dict)
    compound_paths: dict = field(default_factory=dict)
    caption_paths: dict = field(default_factory=dict)
    compound_surface_paths: dict = field(default_factory=dict)


def _parent_transition_records(timeline):
    """Read the canonical concatCompoundTransitionsV1 boundary descriptors."""
    raw = timeline.get("concatCompoundTransitionsV1", {})
    if raw is None:
        raw = {}
    if not isinstance(raw, dict) or len(raw) > 512:
        raise ValueError("Invalid compound parent transitions")
    records = []
    for incoming_id, record in raw.items():
        if (not isinstance(incoming_id, str) or not 1 <= len(incoming_id) <= 128
                or not isinstance(record, dict)
                or set(record) - {"scopeId", "outgoingId", "incomingId", "transition"}
                or not {"outgoingId", "incomingId", "transition"} <= set(record)):
            raise ValueError("Invalid compound parent transition record")
        outgoing_id = record["outgoingId"]
        recorded_incoming = record["incomingId"]
        scope_id = record.get("scopeId")
        if (not isinstance(outgoing_id, str) or not 1 <= len(outgoing_id) <= 128
                or recorded_incoming != incoming_id
                or (scope_id is not None
                    and (not isinstance(scope_id, str) or not 1 <= len(scope_id) <= 128))
                or outgoing_id == incoming_id):
            raise ValueError("Invalid compound parent transition identity")
        spec = record["transition"]
        if (not isinstance(spec, dict)
                or set(spec) - {"id", "duration", "intensity", "params"}
                or not isinstance(spec.get("id"), str)
                or not 1 <= len(spec["id"]) <= 128):
            raise ValueError("Invalid compound parent transition settings")
        duration = number(spec.get("duration", 1), "parent transition duration")
        if not .1 <= duration <= 360000:
            raise ValueError("Invalid compound parent transition duration")
        intensity = spec.get("intensity")
        if intensity is not None:
            intensity = number(intensity, "parent transition intensity")
            if not 0 <= intensity <= 1:
                raise ValueError("Invalid compound parent transition intensity")
        params = spec.get("params", {})
        if (not isinstance(params, dict) or len(params) > 64
                or any(not isinstance(key, str) or not 1 <= len(key) <= 128 for key in params)):
            raise ValueError("Invalid compound parent transition parameters")
        params, shutter_angle, shutter_samples = split_transition_shutter_params(params)
        params = {key: number(value, f"parent transition {key}") for key, value in params.items()}
        records.append({
            "scope_id": scope_id,
            "outgoing_id": outgoing_id,
            "incoming_id": incoming_id,
            "id": spec["id"],
            "duration": duration,
            "intensity": intensity,
            "params": params,
            "shutter_angle": shutter_angle,
            "shutter_samples": shutter_samples,
        })
    return tuple(records)


def _compound_plan(timeline, track_order, transition_groups=(), *, details=False):
    """Consume compound styles, geometry and explicitly transition-owned surfaces.

    Match concat-project::compound::render_specs: derive bounds from all
    members (including audio/hidden clips), rank from visual members, and
    activate explicitly styled parents and surfaces referenced by parent
    transitions. No source media is synthesized.
    """
    styles = timeline.get("concatCompoundStylesV1", {})
    geometries = timeline.get("concatCompoundGeometryV1", {})
    if not isinstance(styles, dict) or len(styles) > 512:
        raise ValueError("Invalid compound parent styles")
    if not isinstance(geometries, dict) or len(geometries) > 512:
        raise ValueError("Invalid compound parent geometries")
    if not styles and not geometries and not transition_groups:
        return ({}, {}, {}) if details else ({}, {})
    styles = dict(styles)
    nodes, paths, member_windows = {}, {}, {}
    for clip in timeline["clips"]:
        inner = clip.get("concatClipGroupAncestors", [])
        # Match strict native admission for explicit compound documents.
        # Malformed paths must not silently render as ungrouped children.
        if not isinstance(inner, list) or any(not isinstance(g, str) or not g for g in inner):
            raise ValueError(f"Invalid compound ancestor references on {clip['id']}")
        ids = list(inner)
        if "concatClipGroup" in clip:
            outer = clip["concatClipGroup"]
            if not isinstance(outer, str) or not outer:
                raise ValueError(f"Invalid compound parent ID on {clip['id']}")
            ids.append(outer)
        elif ids:
            raise ValueError(f"Missing outer compound parent on {clip['id']}")
        if len(ids) > 17 or any(len(g) > 128 for g in ids) or len(set(ids)) != len(ids):
            raise ValueError("Invalid or cyclic compound hierarchy")
        paths[clip["id"]] = ids
        start = positive_time(clip.get("start"), "compound child start")
        end = start + positive_time(clip.get("duration"), "compound child duration")
        for i, ident in enumerate(ids):
            parent = ids[i+1] if i+1 < len(ids) else None
            member_windows.setdefault(ident, []).append((start, end))
            if len(member_windows[ident]) > 512:
                raise ValueError("Compound exceeds 512 members")
            node = nodes.setdefault(ident, [parent, start, end, -1, -1])
            if node[0] != parent:
                raise ValueError("Compound node has multiple parents")
            node[1] = min(node[1], start)
            node[2] = max(node[2], end)
            rank = track_order[clip["trackId"]]
            node[4] = max(node[4], rank)
            if clip["kind"] in ("image", "video"):
                node[3] = max(node[3], rank)
    # A parent transition explicitly activates each referenced compound
    # surface and its ancestors; ordinary legacy groups remain grouping-only.
    for ident in transition_groups:
        current = ident
        while current in nodes:
            styles.setdefault(current, {})
            current = nodes[current][0]
    if len(styles) > 512:
        raise ValueError("Too many compound parent transition surfaces")
    # Validate the same persisted geometry records as the native model.
    # A geometry-only group gets a neutral render descriptor, not a saved style.
    for ident, geometry in geometries.items():
        if (not isinstance(ident, str) or not 1 <= len(ident) <= 128
                or not isinstance(geometry, dict) or set(geometry) != {"start", "duration"}):
            raise ValueError("Invalid compound parent geometry")
        start = number(geometry["start"], "compound parent start")
        duration = number(geometry["duration"], "compound parent duration")
        end = start + duration
        if start < 0 or duration < 1 / 60 or end > 360000:
            raise ValueError("Invalid compound parent time window")
        if ident not in nodes:
            continue
        if not any(a < end - 1e-9 and b > start + 1e-9
                   for a, b in member_windows[ident]):
            raise ValueError("Compound parent window does not intersect its contents")
        nodes[ident][1:3] = [start, end]
        styles.setdefault(ident, {})
    parents = {}
    bounds = {"scale": (.01, 100), "offsetX": (-10, 10), "offsetY": (-10, 10),
              "rotation": (-36000, 36000), "opacity": (0, 1),
              "stretchX": (.1, 10), "stretchY": (.1, 10)}
    allowed = {"concat.box-blur", "concat.gaussian-blur", MOTION_BLUR, ANIMATION_BLUR,
               ADJUST, *NATIVE_COLOR_PARAMS, *FILTER_LOOKS, *CINEMATIC_LUT_IDS, *CINEMATIC_EFFECT_PARAMS, *PARTICLE_IDS}
    for ident, style in styles.items():
        if not isinstance(ident, str) or not 1 <= len(ident) <= 128 or not isinstance(style, dict) or set(style) - {*bounds, "keys", "effects", "mask", "motion", "animationClock"}:
            raise ValueError(f"Invalid compound parent style {ident}")
        if ident not in nodes:
            continue
        _, start, end, rank, audio_rank = nodes[ident]
        if rank < 0:
            rank = audio_rank
        if rank < 0:
            continue
        def checked(key, value):
            value = number(value, f"compound {ident} {key}")
            lo, hi = bounds[key]
            if not lo <= value <= hi:
                raise ValueError(f"Invalid compound {ident} {key}")
            return value
        constants = {name: checked(key, style.get(key, getattr(Transform(), name)))
                     for key, name in KEYS.items()}
        constants.update(stretch_x=checked("stretchX", style.get("stretchX", 1)),
                         stretch_y=checked("stretchY", style.get("stretchY", 1)))
        raw_keys, effects = style.get("keys", []), style.get("effects", [])
        if (not isinstance(raw_keys, list) or len(raw_keys) > 2048
                or not isinstance(effects, list) or len(effects) > 128):
            raise ValueError(f"Invalid compound parent animation/effects {ident}")
        keys, mask_keys = {}, {}
        mask = parse_mask(style.get("mask"))
        if mask is not None and not -36000 <= mask.rotation <= 36000:
            raise ValueError("Invalid compound parent mask rotation")
        for key in raw_keys:
            prop = key.get("property") if isinstance(key, dict) else None
            if prop not in KEYS and (prop not in MASK_KEYS or mask is None):
                raise ValueError(f"Unsupported compound keyframe {prop}")
            at = number(key.get("at"), "compound key position")
            curve = key.get("ease", "linear")
            if not 0 <= at <= 1:
                raise ValueError("Invalid compound keyframe")
            curve = checked_easing(curve, "compound key easing")
            target = mask_keys if prop in MASK_KEYS else keys
            channel = prop if prop in MASK_KEYS else KEYS[prop]
            if at in target.setdefault(channel, {}):
                raise ValueError(f"Duplicate compound keyframe {prop} on {ident}")
            if prop in MASK_KEYS:
                lo, hi = MASK_BOUNDS[prop]
                value = number(key.get("value"), prop)
                if not lo <= value <= hi:
                    raise ValueError(f"Invalid compound mask key {prop}")
                mask_keys.setdefault(prop, {})[at] = (at, value, curve)
            else:
                keys.setdefault(KEYS[prop], {})[at] = (at, checked(prop, key.get("value")), curve)
        for effect in effects:
            if not isinstance(effect, dict) or not isinstance(effect.get("id"), str):
                raise ValueError("Invalid compound effect")
            if effect.get("enabled", True) and effect["id"] not in allowed:
                raise ValueError(f"Unsupported CUDA compound effect {effect['id']}")
        # Native visibility is half-open at the actual timeline sample time.
        # A sub-frame window can legitimately contain no 30 fps sample.
        clock = style.get("animationClock")
        animation_start, animation_duration = start, end-start
        if clock is not None:
            if not isinstance(clock, dict) or set(clock) != {"offset", "duration"}:
                raise ValueError("Invalid compound animation clock")
            offset = number(clock["offset"], "compound animation offset")
            animation_duration = number(clock["duration"], "compound animation duration")
            if abs(offset) > 360000 or not 1 / 60 <= animation_duration <= 360000:
                raise ValueError("Invalid compound animation clock")
            animation_start += offset
        span = FrameSpan(floor(start * FPS + .5), max(floor(start * FPS + .5) + 1, floor(end * FPS + .5)))
        parent = Picture(ident, "compound", None, span, 0, 1, constants,
                         {name: sorted(points.values()) for name, points in keys.items()},
                         filters_for({"id": ident, "videoEffects": effects}, animation_start, animation_duration),
                         compound_timing=(start, end-start), key_timing=(animation_start, animation_duration), mask=mask,
                         mask_keys={name: sorted(points.values()) for name, points in mask_keys.items()})
        parents[ident] = (rank, parent)
    paths = {ident: tuple(g for g in reversed(ids) if g in parents)
             for ident, ids in paths.items()}
    if any(len(ids) > 16 for ids in paths.values()):
        raise ValueError("CUDA compound render depth exceeds 16")
    active_paths = {ident: ids for ident, ids in paths.items() if ids}
    surface_paths = {}
    for ident in parents:
        lineage = []
        current = nodes[ident][0]
        while current is not None:
            if current in parents:
                lineage.append(current)
            current = nodes[current][0]
        surface_paths[ident] = tuple(reversed(lineage)) + (ident,)
    return (parents, active_paths, surface_paths) if details else (parents, active_paths)


def _plan_parent_transitions(timeline, track_order, lanes, compound_parents, records):
    if not records:
        return ()
    raw_clips = {clip["id"]: clip for clip in timeline["clips"]}
    tracks = {track["id"]: track for track in timeline["tracks"]}
    pictures = {clip.id: clip for lane in lanes for clip in lane}

    def locked(track):
        extra = track.get("extra")
        return (track.get("locked") is True
                or isinstance(extra, dict) and extra.get("locked") is True)

    def group_ids(clip):
        ancestors = clip.get("concatClipGroupAncestors", ())
        return (*ancestors, *((clip["concatClipGroup"],) if "concatClipGroup" in clip else ()))

    members_by_group = {}
    group_parents = {}
    for member in raw_clips.values():
        ids = group_ids(member)
        for index, group_id in enumerate(ids):
            parent_id = ids[index + 1] if index + 1 < len(ids) else None
            if group_id in group_parents and group_parents[group_id] != parent_id:
                raise ValueError("Compound node has multiple parents")
            group_parents[group_id] = parent_id
            members_by_group.setdefault(group_id, []).append(member)

    def surface(ident):
        if ident in compound_parents:
            rank, picture = compound_parents[ident]
            start, duration = picture.compound_timing
            members = [clip for clip in members_by_group.get(ident, ())
                       if clip["kind"] != "audio"]
            if not members:
                raise ValueError(f"Parent transition surface {ident} has no visual members")
            visual_members = [member for member in members if member["kind"] in ("image", "video")]
            if not visual_members:
                raise ValueError(f"Parent transition surface {ident} has no image/video members")
            # Native parent transitions inspect visibility/locks on picture
            # members only; hidden text/shape decorations do not invalidate
            # an otherwise valid image/video surface.
            for member in visual_members:
                track = tracks.get(member["trackId"])
                if track is None or not track.get("visible", True) or locked(track):
                    raise ValueError(f"Parent transition surface {ident} contains a hidden or locked track")
            return picture, rank, start, duration, True
        raw = raw_clips.get(ident)
        if raw is None:
            raise ValueError(f"Parent transition surface {ident} no longer exists")
        kind = raw.get("kind")
        if kind not in ("image", "video"):
            raise ValueError(f"Unsupported CUDA parent transition surface {ident} ({kind})")
        track = tracks.get(raw.get("trackId"))
        if track is None or not track.get("visible", True) or locked(track):
            raise ValueError(f"Parent transition surface {ident} is on a hidden or locked track")
        picture = pictures.get(ident)
        if picture is None:
            raise ValueError(f"Parent transition surface {ident} is not renderable by the CUDA worker")
        start = positive_time(raw.get("start"), f"parent surface {ident} start")
        duration = positive_time(raw.get("duration"), f"parent surface {ident} duration")
        return picture, track_order[raw["trackId"]], start, duration, False

    def parent_path(ident, is_group):
        if is_group:
            lineage = []
            current = group_parents.get(ident)
            while current is not None:
                lineage.append(current)
                current = group_parents.get(current)
            return tuple(reversed(lineage))
        return tuple(reversed(group_ids(raw_clips[ident])))

    cuts = []
    for record in records:
        outgoing_id, incoming_id = record["outgoing_id"], record["incoming_id"]
        outgoing, out_rank, out_start, out_duration, out_group = surface(outgoing_id)
        incoming, in_rank, in_start, in_duration, in_group = surface(incoming_id)
        if out_rank != in_rank:
            raise ValueError("Parent transition surfaces must occupy the same track")
        scope_path = parent_path(outgoing_id, out_group)
        if scope_path != parent_path(incoming_id, in_group):
            raise ValueError("Parent transition surfaces must share one timeline scope")
        expected_scope = scope_path[-1] if scope_path else None
        if record["scope_id"] != expected_scope:
            raise ValueError("Parent transition scope does not match its surface boundary")
        seam = out_start + out_duration
        tolerance = .5 / FPS + 1e-9
        if abs(seam - in_start) > tolerance:
            raise ValueError("Parent transition surfaces do not meet at one boundary")
        duration = record["duration"]
        if duration > min(out_duration, in_duration) + 1e-6:
            raise ValueError("Parent transition exceeds one of its surfaces")
        half = duration / 2
        for parent_id in scope_path:
            parent = compound_parents[parent_id][1]
            start, length = parent.compound_timing
            if seam - half < start - tolerance or seam + half > start + length + tolerance:
                raise ValueError("Parent transition exceeds its visible parent window")
        start_frame = floor((seam - half) * FPS + .5)
        end_frame = floor((seam + half) * FPS + .5)
        seam_frame = floor(seam * FPS + .5)
        if start_frame < 0 or end_frame <= start_frame:
            raise ValueError(f"Parent transition {record['id']} has an invalid frame span")
        ident = record["id"]
        if ident in NATIVE_TRANSITIONS:
            kind, direction = NATIVE_TRANSITIONS[ident], "left"
        elif ident in TRANSITIONS:
            kind, direction = TRANSITIONS[ident]
        else:
            raise ValueError(f"Unsupported CUDA parent transition {ident} on {incoming_id}")
        try:
            transition = Transition(
                kind, FrameSpan(start_frame, end_frame), direction,
                record["intensity"], tuple(sorted(record["params"].items())),
                record.get("timing", "linear"),
                shutter_angle=record["shutter_angle"],
                shutter_samples=record["shutter_samples"])
        except (TypeError, ValueError) as exc:
            raise ValueError(f"Unsupported CUDA parent transition {ident} on {incoming_id}: {exc}") from exc
        cuts.append(NativeCut(
            in_rank, transition, outgoing, incoming, True,
            extend_audio=False, compound=True, parent_owned=True,
            scope_path=scope_path, seam_frame=seam_frame))
    return tuple(cuts)


def _transition_boundary_matches(previous: Picture, incoming: Picture) -> bool:
    """Match the desktop's half-frame adjacency test before frame rounding.

    The desktop compares authored seconds. Independently rounding the outgoing
    end and incoming start can put a valid boundary on opposite sides of a
    frame midpoint, making their integer frame indices differ by one.
    """
    if previous.key_timing is None or incoming.key_timing is None:
        return previous.span.end == incoming.span.start
    previous_start, previous_duration = previous.key_timing
    incoming_start, _ = incoming.key_timing
    return abs((previous_start + previous_duration) - incoming_start) < 0.5 / FPS


def _native_cut(rank, previous, incoming, ident, duration, media_duration, intensity=None, timing="linear"):
    length = min(duration, (previous.span.end - previous.span.start) / FPS,
                 (incoming.span.end - incoming.span.start) / FPS)
    frames = floor(length * FPS + .5)
    if frames < 2:
        raise ValueError(f"GPU transition {ident} on {incoming.id} needs at least two frames")
    cut = incoming.span.start
    head = length / 2
    if incoming.kind == "video":
        # Native export gives a curved source clock no pre-roll handles.
        head = 0 if incoming.speed_curve else min(head, incoming.source_start / incoming.speed)
    if head < .5 / FPS:
        head = 0
    start = floor(cut - head * FPS + .5)
    end = start + frames
    tail = max(0, end - cut)
    previous_frames = previous.span.end - previous.span.start
    available = ((media_duration - previous.source_start) / previous.speed
                 if type(media_duration) in (float, int) and isfinite(media_duration) else 0)
    # Native export holds the outgoing last frame rather than extending a curve.
    hold = previous.kind == "video" and (bool(previous.speed_curve) or
                                            (available * FPS - previous_frames - 1) < tail - .5)
    return NativeCut(rank, Transition(NATIVE_TRANSITIONS[ident], FrameSpan(start, end),
                                      intensity=intensity, timing=timing),
                     previous, incoming, hold)


def _native_cut_audio(sounds, cut):
    """Extend audio into the same source handles as video without moving the cut."""
    span = cut.transition.span
    seconds = (span.end - span.start) / FPS
    if (incoming := sounds.get(cut.incoming.id)) is not None:
        lead = max(incoming.start - span.start, 0)
        sounds[cut.incoming.id] = replace(
            incoming, start=incoming.start - lead,
            source_start=max(incoming.source_start - lead * incoming.speed / FPS, 0),
            seconds=incoming.seconds + lead / FPS, fade_in=max(incoming.fade_in, seconds))
    if not cut.hold_outgoing and (outgoing := sounds.get(cut.outgoing.id)) is not None:
        tail = max(span.end - cut.outgoing.span.end, 0)
        sounds[cut.outgoing.id] = replace(
            outgoing, seconds=outgoing.seconds + tail / FPS,
            fade_out=max(outgoing.fade_out, seconds))


def _native_color_effect(effect, params, start, duration, *, parameter_range=None, default=0):
    effect_id = effect["id"]
    parameter, minimum, maximum = parameter_range or NATIVE_COLOR_PARAMS[effect_id]
    if set(params) - {parameter}:
        raise ValueError("unknown effect parameter")
    value = number(params.get(parameter, default), parameter)
    if not minimum <= value <= maximum:
        raise ValueError(f"{parameter} must be within {minimum} to {maximum}")
    keys = effect.get("keys", {})
    if not isinstance(keys, dict) or set(keys) - {parameter}:
        raise ValueError("invalid effect keyframe parameters")
    points = keys.get(parameter, [])
    if not isinstance(points, list):
        raise ValueError("invalid effect keyframes")
    parsed = {}
    for point in points:
        if not isinstance(point, dict):
            raise ValueError("invalid effect keyframe")
        at = number(point.get("at"), "effect key position")
        key_value = number(point.get("value"), f"effect key {parameter}")
        if not 0 <= at <= 1 or not minimum <= key_value <= maximum or at in parsed:
            raise ValueError("invalid or duplicate effect keyframe")
        curve = point.get("ease")
        if isinstance(curve, list) and len(curve) == 4:
            curve = tuple(number(part, "effect key easing") for part in curve)
            if curve == (0, 0, 1, 1):
                curve = None
        elif curve is not None and curve not in ("linear", *EASE):
            raise ValueError("invalid effect key easing")
        parsed[at] = at, key_value, curve
    return NativeColorEffect(effect_id, value, tuple(sorted(parsed.values())), start, duration, (minimum, maximum))


def _motion_blur_effect(effect, params, start, duration):
    keys = effect.get("keys", {})
    if set(params) - {"length", "angle"} or not isinstance(keys, dict) or set(keys) - {"length", "angle"}:
        raise ValueError("unknown motion blur parameter")
    def track(name, low, high, default):
        return _native_color_effect(
            {**effect, "keys": {name: keys[name]} if name in keys else {}},
            {name: params[name]} if name in params else {}, start, duration,
            parameter_range=(name, low, high), default=default)
    return MotionBlur(track("length", 2, 60, 18), track("angle", -90, 90, 0))


def filters_for(clip, start, duration):
    filters = []
    for effect in clip.get("videoEffects") or ():
        if effect.get("enabled", True) is False:
            continue
        ident, params = effect.get("id"), effect.get("params", {})
        try:
            if not isinstance(params, dict):
                raise ValueError("invalid effect parameters")
            if ident in PARTICLE_IDS:
                settings = parse_effect(effect, start, duration)
            elif ident == ADJUST:
                settings = parse_adjust(effect, start, duration)
            elif ident == MOTION_BLUR:
                settings = _motion_blur_effect(effect, params, start, duration)
            elif ident == ANIMATION_BLUR:
                settings = AnimationBlur(_native_color_effect(effect, params, start, duration,
                    parameter_range=("strength", 0, 100), default=50))
            elif ident == "concat.gaussian-blur":
                radius = _native_color_effect(effect, params, start, duration,
                    parameter_range=("radius", 1, 50), default=10)
                settings = (GaussianBlur(radius) if radius.keys else
                            FilterSettings(gaussian_radius=radius.value))
            elif ident in CINEMATIC_EFFECT_PARAMS:
                parameter, minimum, maximum, default = CINEMATIC_EFFECT_PARAMS[ident]
                settings = _native_color_effect(effect, params, start, duration,
                    parameter_range=(parameter, minimum, maximum), default=default)
            elif ident in NATIVE_COLOR_PARAMS:
                settings = _native_color_effect(effect, params, start, duration)
            elif ident in CINEMATIC_LUT_IDS:
                if effect.get("keys"):
                    raise ValueError("Cinematic LUT intensity is not keyframed")
                settings = _native_color_effect(effect, params, start, duration,
                    parameter_range=("intensity", 0, 100), default=100)
            elif ident in FILTER_LOOKS:
                if params or effect.get("keys"):
                    raise ValueError("timeline look accepts only the layer intensity slider")
                settings = FILTER_LOOKS[ident]
            else:
                if effect.get("keys"):
                    raise ValueError("animated parameters")
                if set(params) - {"radius"}:
                    raise ValueError("unknown effect parameters")
                settings = FilterSettings(blur_radius=round(number(params.get("radius", 4), "radius")))
        except (TypeError, ValueError) as exc:
            raise ValueError(f"Unsupported GPU effect {ident} on {clip.get('id', '?')} ({exc})") from exc
        else:
            filters.append(settings)
    return tuple(filters)


def audio_filter_chain(clip):
    """Compile only known native catalogue filters; never accept raw FFmpeg syntax."""
    filters = clip.get("filters") or []
    if not isinstance(filters, list) or len(filters) > 64:
        raise ValueError("Invalid GPU audio filter list")
    specs = {
        "echo": {"delay": (.05, 1, .25), "decay": (.1, .9, .4)},
        "denoise": {"strength": (0, 100, 50)},
        "bass": {"gain": (0, 12, 5)},
        "treble": {"gain": (0, 12, 4)},
        "telephone": {"drive": (0, 10, 3)},
        "pitch": {"semitones": (-12, 12, 0)},
        "robot": {"depth": (1, 10, 5)},
        "radio": {"noise": (0, 100, 30)},
        "chipmunk": {"pitch": (3, 12, 7)},
        "deep": {"pitch": (-8, -1, -3), "body": (0, 8, 3)},
        "room": {"size": (0, 100, 40)},
        "hall": {"size": (0, 100, 50)},
        "loudness": {"target": (-30, -12, -23)},
        "cathedral": {"size": (0, 100, 55)},
        "plate": {"size": (0, 100, 40)},
        "stadium": {"size": (1, 10, 6)},
        "enhance-voice": {"amount": (0, 100, 60)},
        "lofi": {"bits": (4, 12, 8)},
        "megaphone": {"drive": (1, 10, 5)},
        "underwater": {"depth": (1, 10, 5)},
        "vinyl": {"warmth": (0, 10, 5)},
        "whisper": {"air": (1, 10, 5)},
        "distorted": {"drive": (0, 100, 50)},
    }
    result = []
    for effect in filters:
        if not isinstance(effect, dict):
            raise ValueError("Invalid audio filter")
        if effect.get("enabled", True) is False:
            continue
        ident = effect.get("id")
        name = ident.removeprefix("concat.") if isinstance(ident, str) else None
        name = {"bullhorn":"megaphone","loudspeaker":"megaphone","arena":"stadium","submerged":"underwater","record":"vinyl","gramophone":"vinyl","breathy":"whisper","intimate":"whisper"}.get(name,name)
        if name not in specs or effect.get("keys"):
            raise ValueError(f"Unsupported GPU audio filter or animated parameter: {ident}")
        params = effect.get("params", {})
        if not isinstance(params, dict) or set(params) - specs[name].keys():
            raise ValueError(f"Invalid audio filter parameters: {ident}")
        p = {key: number(params.get(key, default), key)
             for key, (low, high, default) in specs[name].items()}
        if any(not low <= p[key] <= high for key, (low, high, _) in specs[name].items()):
            raise ValueError(f"Audio filter parameter outside native range: {ident}")
        if name == "echo":
            chain = f"aecho=0.8:0.85:{floor(p['delay'] * 1000 + .5)}:{p['decay']:.2f}"
        elif name == "denoise":
            strength = p["strength"] / 100
            chain = f"afftdn=nf={-20 - strength * 30:.1f}:nr={6 + strength * 30:.1f}"
        elif name in ("bass", "treble"):
            freq, width = (110, .6) if name == "bass" else (9000, .7)
            chain = f"{name}=g={p['gain']:.2f}:f={freq}:w={width},alimiter=limit=0.95"
        elif name == "telephone":
            chain = f"highpass=f=400,lowpass=f=3400,equalizer=f=1600:t=q:w=1.4:g={3+p['drive']/2:.2f},alimiter=limit=0.92"
        elif name in ("pitch", "chipmunk", "deep"):
            ratio = 2 ** (p.get("semitones", p.get("pitch", 0)) / 12)
            chain = f"aresample=48000,asetrate={48000*ratio:.6f},aresample=48000,atempo={1/ratio:.8f}"
            if name == "chipmunk":
                chain += ",highpass=f=120,alimiter=limit=0.94"
            if name == "deep":
                chain += f",highpass=f=55,equalizer=f=140:t=q:w=1.0:g={p['body']:.2f},equalizer=f=2600:t=q:w=0.9:g=-1.2,alimiter=limit=0.94:attack=5:release=60"
        elif name == "robot":
            chain = f"aphaser=type=t:speed={.4+p['depth']/10*1.6:.2f}:decay=0.6,flanger=delay=2:depth=4:speed=0.8,equalizer=f=1800:t=q:w=1.2:g=3,alimiter=limit=0.94"
        elif name == "radio":
            bits = floor(16-p["noise"]/100*12+.5)
            chain = f"highpass=f=300,lowpass=f=3400,acrusher=bits={bits}:mode=log:mix=0.6,alimiter=limit=0.9"
        elif name in ("room", "hall"):
            scale = (.4 + p["size"]/100*1.6) if name == "room" else (.5 + p["size"]/100*1.5)
            delays, decays, out = ((23,41,67,97), "0.320|0.240|0.170|0.110", "0.88") if name == "room" else ((60,110,180,270), "0.5|0.4|0.3|0.2", "0.85")
            chain = "aecho=0.8:" + out + ":" + "|".join(str(floor(d*scale+.5)) for d in delays) + ":" + decays
        elif name in ("cathedral", "plate"):
            scale = .5 + p["size"]/100*1.5
            delays, decays = ((120,230,390,600), "0.6|0.5|0.4|0.3") if name == "cathedral" else ((8,17,29,43), "0.45|0.35|0.25|0.15")
            chain = "aecho=0.8:0.9:" + "|".join(str(floor(d*scale+.5)) for d in delays) + ":" + decays
        elif name == "stadium":
            chain = f"aecho=0.8:0.88:{floor(120+p['size']*18+.5)}|{floor(240+p['size']*36+.5)}:0.45|0.28,lowpass=f=6500"
        elif name == "enhance-voice":
            a = p["amount"]/100
            chain = f"highpass=f=80,afftdn=nf={-25-a*20:.1f}:nr={6+a*18:.1f},deesser=i={a*.5:.2f},acompressor=threshold={.5-a*.3:.2f}:ratio={2+a*2:.1f}:attack=15:release=120,alimiter=limit=0.95"
        elif name == "lofi":
            chain = f"lowpass=f=3200,acrusher=bits={floor(p['bits']+.5)}:mode=log:mix=0.8,alimiter=limit=0.9"
        elif name == "megaphone":
            chain = f"highpass=f=550,lowpass=f=2800,equalizer=f=1600:t=q:w=2.0:g={3+p['drive']*.8:.2f},alimiter=limit=0.88"
        elif name == "underwater":
            chain = f"lowpass=f={800-p['depth']*40:.1f},equalizer=f=200:t=q:w=2.0:g={2+p['depth']*.3:.2f},alimiter=limit=0.92"
        elif name == "vinyl":
            chain = f"highpass=f=250,lowpass=f=5000,equalizer=f=1200:t=q:w=1.5:g={2+p['warmth']*.4:.2f},alimiter=limit=0.95"
        elif name == "whisper":
            chain = f"highpass=f=500,equalizer=f=3200:t=q:w=1.4:g={2+p['air']*.6:.2f},equalizer=f=7500:t=q:w=1.2:g={1+p['air']*.5:.2f},alimiter=limit=0.92"
        elif name == "distorted":
            d = p["drive"]/100
            chain = f"volume={1+d*7:.2f},acrusher=bits=6:mode=lin:mix={d*.7:.2f},alimiter=limit=0.85:level=false"
        else:
            chain = f"loudnorm=I={p['target']:.1f}:TP=-1.5:LRA=11"
        result.append(chain)
    return ",".join(result)


def speed_points(clip):
    raw = clip.get("speedCurve") or []
    if not isinstance(raw, list) or len(raw) > 2048:
        raise ValueError("Invalid GPU speed curve")
    points = []
    for row in raw:
        if not isinstance(row, dict):
            raise ValueError("Invalid GPU speed point")
        at, speed = number(row.get("at"), "speed position"), number(row.get("speed"), "speed")
        if not 0 <= at <= 1 or not .0625 <= speed <= 16:
            raise ValueError("Speed curve outside native bounds")
        points.append((at, speed))
    points.sort(key=lambda row: row[0])
    if any(a[0] == b[0] for a,b in zip(points,points[1:])):
        raise ValueError("Duplicate speed curve position")
    if points and points[0][0] > 0:
        points.insert(0, (0., points[0][1]))
    if points and points[-1][0] < 1:
        points.append((1., points[-1][1]))
    return tuple(points)


def speed_consumed(points, fraction):
    """Area under the native piecewise-linear speed curve."""
    if fraction < 0:
        return fraction * points[0][1]
    area = 0.
    for (x0,v0),(x1,v1) in zip(points,points[1:]):
        if fraction <= x0:
            break
        end = min(x1, fraction)
        v = v0 + (v1-v0)*(end-x0)/(x1-x0)
        area += (end-x0)*(v0+v)/2
        if fraction <= x1:
            return area
    return area + max(0.,fraction-1)*points[-1][1]


def _volume_keys(clip):
    """Native volume keys replace the constant gain; ease belongs to the next key."""
    points = {}
    for key in clip.get("keys") or ():
        if key.get("property") != "volume":
            continue
        at = number(key.get("at"), "volume key position")
        value = number(key.get("value"), "volume key gain")
        if not 0 <= at <= 1 or value < 0 or at in points:
            raise ValueError("Invalid or duplicate volume key")
        curve = key.get("ease")
        if isinstance(curve, str):
            if curve not in ("linear", *EASE):
                raise ValueError("Invalid volume key easing")
            curve = EASE.get(curve)
        elif curve is not None:
            if not isinstance(curve, (tuple, list)) or len(curve) != 4:
                raise ValueError("Invalid volume key easing")
            curve = tuple(number(p, "volume key easing") for p in curve)
        points[at] = (at, value, curve or (0, 0, 1, 1))
    return tuple(sorted(points.values()))


def _media_path(item):
    # Preflight sees the desktop's path (including Windows separators).
    name = item.get("path")
    if not isinstance(name, str) or not name.strip() or "\0" in name:
        raise ValueError(f"Missing or invalid GPU path for media {item.get('id', '?')}")
    return Path(name)


def safe_media(root, item):
    path = (root / _media_path(item)).resolve(strict=True)
    if not path.is_relative_to(root) or not path.is_file():
        raise ValueError("A timeline media path escapes the project bundle")
    return path


def _caption_color(value, field, ident):
    if isinstance(value, str) and len(value) in (7, 9) and value.startswith("#"):
        try:
            raw = bytes.fromhex(value[1:])
            if len(raw) in (3, 4):
                return tuple(raw) if len(raw) == 4 else (*raw, 255)
        except ValueError:
            pass
    raise ValueError(f"Unsupported caption styling {field} on clip {ident}")


def _hanken_font():
    packaged = Path(__file__).with_name("HankenGrotesk-SemiBold.ttf")
    return packaged if packaged.is_file() else (
        Path(__file__).resolve().parents[3]
        / "upstream/src/crates/concat-text/fonts/HankenGrotesk-SemiBold.ttf"
    )


def _mask_tracks(clip, ident):
    """Validate native mask channels once; retain dormant keys when a mask is removed."""
    tracks = {}
    for key in clip.get("keys") or ():
        prop = key.get("property")
        if prop not in MASK_KEYS:
            continue
        at = number(key.get("at"), f"mask key position on {ident}")
        value = number(key.get("value"), f"mask key value on {ident}")
        low, high = MASK_BOUNDS[prop]
        if not 0 <= at <= 1 or not low <= value <= high:
            raise ValueError(f"Invalid mask key {prop} on {ident}")
        curve = key.get("ease")
        if isinstance(curve, list):
            if len(curve) != 4:
                raise ValueError(f"Invalid mask key ease on {ident}")
            curve = tuple(number(v, "mask key easing") for v in curve)
        elif curve not in (None, "linear", "in", "out", "inOut"):
            raise ValueError(f"Invalid mask key ease on {ident}")
        if at in tracks.setdefault(prop, {}):
            raise ValueError(f"Duplicate mask key {prop} on {ident}")
        tracks[prop][at] = (at, value, curve)
    return {prop: tuple(sorted(points.values())) for prop, points in tracks.items()}


def _caption(clip, first, end, index, track_rank):
    ident = clip["id"]
    style = clip.get("text")
    if not isinstance(style, dict) or not isinstance(style.get("content"), str):
        raise ValueError(f"Invalid caption text on clip {ident}")
    # All static native text uses the desktop's shared glyph shaper, including
    # ordinary unlinked titles and zero tracking. Timed captions and Canvas
    # retain their existing dedicated renderer.
    supported = {"content", "fontFamily", "fontSize", "fontWeight", "italic", "color",
                 "opacity", "strokeWidth", "strokeColor", "shadow", "align",
                 "background", "backgroundRadius", "backgroundPaddingX", "backgroundPaddingY", "karaoke", "karaokeColor", "karaokeBackground", "karaokeWords", "maxWidth", "maxHeight", "lineHeight", "wordSpacing", "maxLines", "decoration", "backdrop", "backgroundFit", "tracking"}
    for name in style:
        if name not in supported:
            raise ValueError(f"Unsupported caption styling {name} on clip {ident}")
    family = style.get("fontFamily", "Hanken Grotesk")
    try:
        font = resolve_font(family, style.get("fontWeight", 600), style.get("italic", False))
    except ValueError as exc:
        raise ValueError(f"{exc} on clip {ident}") from exc
    align=style.get("align","center")
    if align not in ("left","center","right"):
        raise ValueError(f"Unsupported text alignment on clip {ident}")
    line_height=number(style.get("lineHeight",1.2),"text lineHeight")
    if not .5 <= line_height <= 10:
        raise ValueError(f"Invalid text line height on {ident}")
    word_spacing=number(style.get("wordSpacing",0),"text wordSpacing")
    max_lines=style.get("maxLines",0)
    if not 0 <= word_spacing <= .1 or type(max_lines) is not int or not 0 <= max_lines <= 3:
        raise ValueError(f"Invalid caption wrapping settings on {ident}")
    karaoke = style.get("karaoke", False)
    if type(karaoke) is not bool:
        raise ValueError(f"Invalid caption karaoke on clip {ident}")
    tracking=number(style.get("tracking",0),"text tracking")
    if not -1 <= tracking <= 1:
        raise ValueError(f"Unsupported caption styling tracking on clip {ident}")
    timed_or_canvas = (karaoke or style.get("karaokeWords") or clip.get("captionWords")
                       or "gpuCaptionSource" in clip or "canvasOwner" in clip
                       or bool(style.get("karaokeBackground")))
    if tracking and timed_or_canvas:
        raise ValueError(f"Unsupported caption styling tracking on timed or Canvas text {ident}")
    shared_title = not timed_or_canvas
    if shared_title and not shutil.which("concat-title-raster"):
        raise ValueError(f"Shared title rasterizer is not installed for clip {ident}")
    shadow = style.get("shadow", True)
    if type(shadow) is not bool:
        raise ValueError(f"Invalid caption shadow on clip {ident}")
    size = round(number(style.get("fontSize", .045), f"caption fontSize on {ident}") * HEIGHT)
    stroke = round(number(style.get("strokeWidth", 0), f"caption strokeWidth on {ident}") * HEIGHT)
    fill = _caption_color(style.get("color", "#ffffff"), "color", ident)
    outline = _caption_color(style.get("strokeColor", "#000000"), "strokeColor", ident)
    background = (_caption_color(style["background"], "background", ident)
                  if style.get("background") else (0, 0, 0, 0))
    highlight = (_caption_color(style["karaokeColor"], "karaokeColor", ident)
                 if style.get("karaokeColor") else (255, 225, 60, 255))
    word_background = (_caption_color(style["karaokeBackground"], "karaokeBackground", ident)
                       if style.get("karaokeBackground") else (0, 0, 0, 0))
    radius = number(style.get("backgroundRadius", .0135),
                    f"caption backgroundRadius on {ident}")
    if radius < 0 or radius > .2:
        raise ValueError(f"Unsupported caption styling backgroundRadius on clip {ident}")
    anchor_x = .5 + number(clip.get("offsetX", 0), f"caption offsetX on {ident}")
    anchor_y = .5 + number(clip.get("offsetY", 0), f"caption offsetY on {ident}")
    opacity = number(style.get("opacity", 1), f"caption opacity on {ident}")
    clip_opacity = number(clip.get("opacity", 1), f"clip opacity on {ident}")
    if not 8 <= size <= 540 or not 0 <= stroke <= 32:
        raise ValueError(f"Unsupported caption size or outline on clip {ident}")
    if not 0 <= opacity <= 1 or not 0 <= clip_opacity <= 1:
        raise ValueError(f"Unsupported caption opacity on clip {ident}")
    # Existing static captions keep their original tile placement. Moving,
    # scaling, rotating or keyed text uses a centered transparent layer.
    transform_values={name:number(clip.get(key,getattr(Transform(),name)),key) for key,name in KEYS.items()}
    motion_keys={}
    for key in clip.get("keys") or []:
        if key["property"] in MASK_KEYS:
            continue
        prop=KEYS[key["property"]]
        at=number(key.get("at"),"text key position")
        val=number(key.get("value"),"text key value")
        bounds={"scale":(.05,8),"pan_x":(-3,3),"pan_y":(-3,3),"rotation_degrees":(-180,180),"opacity":(0,1)}
        lo,hi=bounds[prop]
        if not 0<=at<=1 or not lo<=val<=hi:
            raise ValueError(f"Unsupported text keyframe bounds on {ident}")
        easing=key.get("ease")
        if isinstance(easing,list):
            if len(easing)!=4 or any(type(v) not in (int,float) or not isfinite(v) for v in easing):
                raise ValueError(f"Invalid text keyframe ease on {ident}")
            easing=tuple(easing)
        elif easing not in (None,"linear","in","out","inOut"):
            raise ValueError(f"Invalid text keyframe ease on {ident}")
        if at in motion_keys.setdefault(prop,{}):
            raise ValueError(f"Duplicate text keyframe on {ident}")
        motion_keys[prop][at]=(at,val,easing)
    animated=bool(motion_keys) or transform_values["scale"]!=1 or transform_values["rotation_degrees"]!=0 or not all(0<=a<=1 for a in (anchor_x,anchor_y))
    if not .05<=transform_values["scale"]<=8 or not all(-3<=transform_values[a]<=3 for a in ("pan_x","pan_y")):
        raise ValueError(f"Text transform out of native bounds on {ident}")
    motion=(tuple(sorted(transform_values.items())),
            tuple((k,tuple(sorted(v.values()))) for k,v in sorted(motion_keys.items())),
            first,end) if animated else None
    if animated:
        anchor_x=anchor_y=.5
        clip_opacity=1
    content = style["content"]
    if not content.strip():
        return None
    # Floor the cue boundary to keep its quantized start/end on exact 30fps
    # frames rather than dropping a frame when rounding 66.667ms to 67ms.
    words = ()
    cue_start, cue_end = first * 1000 // FPS, end * 1000 // FPS
    exact = style.get("karaokeWords") or clip.get("captionWords")
    if exact:
        if not isinstance(exact, list) or len(exact) > 10000:
            raise ValueError(f"Invalid exact caption word timings on {ident}")
        cue_start = round(number(clip.get("start"), "caption start")*1000)
        cue_end = round((number(clip.get("start"), "caption start")+number(clip.get("duration"), "caption duration"))*1000)
        try:
            words = tuple(WordTiming(w["text"], cue_start+w["startMs"], cue_start+w["endMs"])
                          for w in exact)
        except (KeyError, TypeError, ValueError) as exc:
            raise ValueError(f"Invalid exact caption word timings on {ident}: {exc}") from exc
    elif word_background[3]:
        raise ValueError(f"Caption {ident} needs real word timestamps for active-word backing; generate or import timed captions")
    elif karaoke:
        # Without ASR word timestamps, the native caption's exact clip
        # frames are apportioned by word length. This is approximate
        # pacing, not claimed to be speech-aligned transcription.
        tokens = content.split()
        frames = end - first
        if len(tokens) > frames:
            raise ValueError(f"Caption karaoke on {ident} needs at least one frame per word")
        remaining = frames
        weight_left = sum(max(1, len(token)) for token in tokens)
        start_frame = first
        built = []
        for index_word, token in enumerate(tokens):
            weight = max(1, len(token))
            left = len(tokens) - index_word - 1
            allot = (remaining if not left else
                     max(1, min(remaining - left, round(remaining * weight / weight_left))))
            stop_frame = start_frame + allot
            built.append(WordTiming(token, start_frame * 1000 // FPS,
                                    stop_frame * 1000 // FPS))
            start_frame = stop_frame
            remaining -= allot
            weight_left -= weight
        words = tuple(built)
    cue = Cue(index, cue_start, cue_end, content, words)
    px = round(number(style.get("backgroundPaddingX", .0315), f"caption backgroundPaddingX on {ident}")*HEIGHT)
    py = round(number(style.get("backgroundPaddingY", .018), f"caption backgroundPaddingY on {ident}")*HEIGHT)
    if not 0 <= px <= 512 or not 0 <= py <= 512:
        raise ValueError(f"Unsupported caption styling backgroundPadding on clip {ident}")
    max_width = number(style.get("maxWidth", 0), f"caption maxWidth on {ident}")
    max_height = number(style.get("maxHeight", 0), f"caption maxHeight on {ident}")
    if not 0 <= max_width <= 1 or not 0 <= max_height <= 1:
        raise ValueError(f"Unsupported caption styling maxWidth/maxHeight on clip {ident}")
    def accent(field):
        value=style.get(field)
        if value is None:
            return None
        if not isinstance(value,dict) or set(value)-{"kind","color","width","height","spacing","offsetX","offsetY","opacity","feather"}:
            raise ValueError(f"Unsupported native text accent {field} on {ident}")
        return CaptionAccent(value.get("kind",0), _caption_color(value.get("color","#F6C648"),field,ident),
                             value.get("width",.3),value.get("height",.018),value.get("spacing",.012),
                             value.get("offsetX",0),value.get("offsetY",0),value.get("opacity",.9),value.get("feather",.25))
    decoration,backdrop=accent("decoration"),accent("backdrop")
    native_title=None
    if shared_title:
        def hex_color(rgba):
            return "#"+bytes(rgba).hex()
        def native_accent(value):
            if value is None:
                return None
            return {"kind":value.kind,"color":hex_color(value.color),"width":value.width,
                    "height":value.height,"spacing":value.spacing,"offsetX":value.offset_x,
                    "offsetY":value.offset_y,"opacity":value.opacity,"feather":value.feather}
        normalized=family.strip().strip('"').strip("'").strip().casefold()
        portable_family=CANONICAL.get(normalized,ALIASES.get(normalized,DEFAULT_FAMILY))
        # Keep normalized authoring units, not rounded Pillow pixel sizes.
        # The compositor continues to own opacity, placement and animation.
        native_title=json.dumps({
            "fontFamily":portable_family,"fontSize":style.get("fontSize",.045),
            "fontWeight":style.get("fontWeight",600),"italic":style.get("italic",False),
            "color":hex_color(fill),"align":align,"strokeWidth":style.get("strokeWidth",0),
            "strokeColor":hex_color(outline),"shadow":shadow,"background":style.get("background",""),
            "backgroundRadius":radius,"backgroundPaddingX":style.get("backgroundPaddingX",.0315),
            "backgroundPaddingY":style.get("backgroundPaddingY",.018),
            "backgroundFit":style.get("backgroundFit",True),"lineHeight":line_height,
            "tracking":tracking,"wordSpacing":word_spacing,"maxLines":max_lines,
            "maxWidth":max_width,"maxHeight":max_height,
            "decoration":native_accent(decoration),"backdrop":native_accent(backdrop),
        },sort_keys=True,allow_nan=False)
    caption_style = CaptionStyle(font=str(font), font_size=size, fill=fill,
                                 outline=outline, background=background,
                                 highlight=highlight, word_background=word_background,
                                 max_width=round(max_width*WIDTH), max_height=round(max_height*HEIGHT),
                                 outline_width=stroke,
                                 padding=0, padding_x=px if background[3] else 0, padding_y=py if background[3] else 0, margin=0,
                                 plate_radius=(round(radius * HEIGHT) if background[3] or word_background[3] else 0),
                                 anchor=(anchor_x, anchor_y), shadow=shadow,
                                 opacity=opacity * clip_opacity, track_rank=track_rank,
                                 align=align, line_height=line_height, word_spacing=word_spacing*HEIGHT, max_lines=max_lines, motion=motion,
                                 decoration=decoration,backdrop=backdrop,
                                 background_fit=style.get("backgroundFit",True),native_title=native_title,
                                 mask=parse_mask(clip.get("mask")),
                                 mask_motion=(tuple(sorted(_mask_tracks(clip, ident).items())), first, end)
                                     if clip.get("mask") is not None else None)
    return cue, caption_style


def load_project(root: Path, warn) -> Project:
    root = root.resolve(strict=True)
    manifest = next((root / name for name in ("concat.json", "wolfcut.json")
                     if (root / name).is_file()), None)
    if manifest is None:
        raise ValueError("Missing native Concat project")
    document = project_transition_audio(
        json.loads(manifest.read_text(encoding="utf-8-sig")),
        available=lambda item: local_sfx_available(root, item),
    )
    document = _expand_parameterized_motion(document)
    timeline = _validated_timeline(document)
    return _plan_project(document, timeline, lambda item: safe_media(root, item))


def _plan_project(document, timeline, resolve_media):
    tracks = {track["id"]: track for track in timeline["tracks"]}
    media = {item["id"]: item for item in document["media"]}
    timeline_background = parse_background(timeline.get("background"))
    lanes = {track: [] for track in tracks}
    sounds, captions, pending = {}, [], {}
    media_durations, native_cuts = {}, []
    track_order = {track: rank for rank, track in enumerate(tracks)}
    parent_transition_records = _parent_transition_records(timeline)
    transition_groups = {
        ident for record in parent_transition_records
        for ident in (record["scope_id"], record["outgoing_id"], record["incoming_id"])
        if ident is not None
    }
    compound_parents, compound_paths, compound_surface_paths = _compound_plan(
        timeline, track_order, transition_groups, details=True)
    caption_paths = {}
    end_frame = 0
    for clip in timeline["clips"]:
        ident, kind = clip["id"], clip["kind"]
        track = tracks[clip["trackId"]]
        start = positive_time(clip.get("start"), f"clip start on {ident}")
        duration = positive_time(clip.get("duration"), f"clip duration on {ident}")
        # Match native half-up frame rounding at both absolute boundaries.
        first, end = floor(start * FPS + .5), floor((start + duration) * FPS + .5)
        if kind == "audio":
            audio_first = floor(start * 48_000 + .5)
            audio_end = floor((start + duration) * 48_000 + .5)
            if audio_end <= audio_first:
                raise ValueError(f"GPU audio clip {ident} has a sub-sample duration")
            # The output still has whole picture frames; do not truncate a tail.
            end_frame = max(end_frame, ceil(audio_end / (48_000 // FPS)))
        else:
            if end <= first:
                raise ValueError(f"GPU clip {ident} has a sub-frame duration")
            end_frame = max(end_frame, end)
            span = FrameSpan(first, end)
        visible = (kind != "audio" and track.get("visible", True)
                   and not (kind == "text" and clip.get("captionPresetHidden") is True))
        media_id = clip.get("mediaId")
        item = media.get(media_id, {}) if isinstance(media_id, str) else {}
        audible = (kind == "audio" or kind == "video" and item.get("hasAudio"))
        audible = audible and not (track.get("muted") or clip.get("muted"))
        if not visible and not audible:
            continue
        speed = number(clip.get("speed", 1), "speed")
        if not .01 <= speed <= 100:
            raise ValueError(f"Clip {ident} has unsupported playback speed")
        source = positive_time(clip.get("sourceStart", 0), "source start")
        if audible:
            seconds = (audio_end-audio_first)/48_000 if kind == "audio" else (end-first)/FPS
            sounds[ident] = Sound(resolve_media(item), first, source, seconds, speed,
                                  clip.get("audioStream"), number(clip.get("volume", 1), "volume"),
                                  positive_time(clip.get("fadeIn", 0), "fade in"),
                                  positive_time(clip.get("fadeOut", 0), "fade out"),
                                  _volume_keys(clip), start, duration,
                                  audio_filter_chain(clip), speed_points(clip),
                                  start_sample=audio_first if kind == "audio" else None)
        if not visible:
            continue
        if kind == "text":
            rank = track_order[clip["trackId"]]
            caption = _caption(clip, first, end, len(captions) + 1, rank)
            if caption:
                captions.append((rank, span, ident, caption))
                if ident in compound_paths:
                    caption_paths[caption[0].number] = compound_paths[ident]
            continue
        defaults = Transform()
        constants = {name: number(clip.get(key, getattr(defaults, name)), key) for key, name in KEYS.items()}
        constants["stretch_x"] = number(clip.get("stretchX", 1), "stretchX")
        constants["stretch_y"] = number(clip.get("stretchY", 1), "stretchY")
        keys = {}
        for key in clip.get("keys") or ():
            if kind == "video" and key.get("property") == "volume":
                continue
            if key.get("property") in MASK_KEYS:
                continue
            name = KEYS.get(key.get("property"))
            if name is None:
                raise ValueError(f"Unsupported GPU key {key.get('property')} on {ident}")
            at = number(key.get("at"), f"key position on {ident}")
            if not 0 <= at <= 1:
                raise ValueError(f"Clip {ident} has a key outside its duration")
            if at in keys.setdefault(name, {}):
                raise ValueError(f"Duplicate GPU keyframe {key['property']} on {ident}")
            keys[name][at] = (at, number(key.get("value"), f"key value on {ident}"),
                              checked_easing(key.get("ease"), f"key easing on {ident}"))
        picture = Picture(ident, kind, None if kind in ("layer", "shape") else resolve_media(item),
                          span, source, speed, constants,
                          {key: sorted(points.values()) for key, points in keys.items()},
                          filters_for(clip, start, duration), flip_h=bool(clip.get("flipH")),
                          flip_v=bool(clip.get("flipV")),
                          background=(timeline_background if clip.get("background") is None
                                      else parse_background(clip["background"])),
                          shape=parse_shape(clip.get("shape")) if kind == "shape" else None,
                          mask=parse_mask(clip.get("mask")),
                          canvas_backdrop=clip.get("canvasRole") == "backdrop",
                          canvas_companion="canvasOwner" in clip,
                          viewport=parse_viewport(clip["canvasViewportV1"]) if "canvasViewportV1" in clip else None,
                          crop=parse_crop(clip.get("crop"), ident), blend=clip.get("blend", "") or "normal",
                          speed_curve=speed_points(clip), mask_keys=_mask_tracks(clip, ident),
                          key_timing=(start, duration))
        lanes[clip["trackId"]].append(picture)
        media_durations[ident] = item.get("duration")
        if clip.get("transitionIn"):
            pending[ident] = clip["transitionIn"]

    sorted_lanes = []
    # Native track index zero is the bottom of the picture stack.
    for rank, lane in enumerate(lanes.values()):
        # Match the desktop's start-time ordering, including clips whose
        # distinct authored starts round to the same output frame.
        lane.sort(key=lambda clip: (
            clip.key_timing[0] if clip.key_timing is not None else clip.span.start / FPS,
            clip.id))
        # Propagate explicit compound membership through adjacent cuts.
        connected = {clip.id for clip in lane if compound_paths.get(clip.id)}
        for pairs in (zip(lane, lane[1:]), zip(reversed(lane[:-1]), reversed(lane[1:]))):
            for previous, incoming in pairs:
                if (incoming.id in pending and _transition_boundary_matches(previous, incoming)
                        and (previous.id in connected or incoming.id in connected)):
                    connected.update((previous.id, incoming.id))
        for previous, incoming in zip(lane, lane[1:]):
            spec = pending.pop(incoming.id, None)
            if not spec:
                continue
            ident = spec["id"]
            compound_cut = previous.id in connected or incoming.id in connected
            # Use the same exact native package equivalents as desktop for
            # explicitly styled compounds, including handle-aware timing.
            legacy_ident = ident
            if compound_cut:
                ident = {"cross-fade": "concat.cross-dissolve",
                         "fade-black": "concat.fade-black",
                         "fade-white": "concat.fade-white",
                         "push": "concat.push", "zoom": "concat.smooth-zoom",
                         "wipe-left": "concat.linear-wipe",
                         "wipe-right": "concat.linear-wipe"}.get(ident, ident)
            span = incoming.span
            duration = positive_time(spec.get("duration", 1), "transition")
            old_path = compound_paths.get(previous.id, ())
            new_path = compound_paths.get(incoming.id, ())
            common = 0
            for a, b in zip(old_path, new_path):
                if a != b:
                    break
                common += 1
            seam = span.start / FPS
            valid = True
            for parent in old_path[common:]:
                start, length = compound_parents[parent][1].compound_timing
                valid &= abs(start + length - seam) <= .5 / FPS + 1e-9
                duration = min(duration, length)
            for parent in new_path[common:]:
                start, length = compound_parents[parent][1].compound_timing
                valid &= abs(start - seam) <= .5 / FPS + 1e-9
                duration = min(duration, length)
            if not valid or duration <= 0:
                # The leaf cut is orphaned by an independent parent window,
                # matching native cut and derived SFX admission.
                continue
            intensity = (None if "intensity" not in spec else
                         number(spec["intensity"], f"GPU transition intensity on {incoming.id}"))
            if intensity is not None and not 0 <= intensity <= 1:
                raise ValueError(f"GPU transition intensity on {incoming.id} must be 0..1")
            if intensity is not None and ident not in NATIVE_TRANSITIONS:
                raise ValueError(f"GPU transition intensity is unsupported for {ident}")
            if previous.kind not in ("image", "video") or incoming.kind not in ("image", "video"):
                raise ValueError(
                    f"Unsupported GPU transition {ident} on {incoming.id}: "
                    "transitions require adjacent image/video clips")
            if not _transition_boundary_matches(previous, incoming):
                raise ValueError(f"Unsupported or unaligned GPU transition {ident} on {incoming.id}")
            if ident in NATIVE_TRANSITIONS:
                cut=_native_cut(rank, previous, incoming, ident, duration, media_durations[previous.id],
                                 intensity, spec.get("timing", "linear"))
                parameters, shutter_angle, shutter_samples = split_transition_shutter_params(
                    spec.get("params", {}))
                if compound_cut and legacy_ident in ("wipe-left", "wipe-right"):
                    parameters = {"direction": 1 if legacy_ident == "wipe-left" else 0,
                                  "softness": 0, **parameters}
                cut = replace(cut, transition=replace(
                    cut.transition, params=tuple(sorted(parameters.items())),
                    shutter_angle=shutter_angle, shutter_samples=shutter_samples))
                native_cuts.append(replace(cut, compound=compound_cut))
                continue
            mode = TRANSITIONS[ident]
            length = floor(duration * FPS + .5)
            if not 2 <= length <= span.end - span.start:
                raise ValueError(f"Unsupported or unaligned GPU transition {ident} on {incoming.id}")
            parameters, shutter_angle, shutter_samples = split_transition_shutter_params(
                spec.get("params", {}))
            if parameters:
                raise ValueError(f"Unsupported transition parameters for {ident} on {incoming.id}")
            transition = Transition(mode[0], FrameSpan(span.start, span.start+length), mode[1],
                                    timing=spec.get("timing", "linear"),
                                    shutter_angle=shutter_angle,
                                    shutter_samples=shutter_samples)
            if compound_cut:
                # All compound cuts, even legacy cuts between siblings, must
                # blend two independently composed scope surfaces. Keep the
                # legacy timing and audio contract, not the leaf-only shortcut.
                native_cuts.append(NativeCut(rank, transition, previous, incoming, False, False, True))
            else:
                incoming.transition = transition
                incoming.outgoing = previous
        sorted_lanes.append(tuple(lane))
    for ident, spec in pending.items():
        raise ValueError(f"GPU transition {spec.get('id')} lacks an adjacent clip on {ident}")
    parent_cuts = _plan_parent_transitions(
        timeline, track_order, sorted_lanes, compound_parents, parent_transition_records)
    raw_clips_by_id = {clip["id"]: clip for clip in timeline["clips"]}

    def clip_group_path(clip):
        ancestors = clip.get("concatClipGroupAncestors", ())
        return (*ancestors, *((clip["concatClipGroup"],) if "concatClipGroup" in clip else ()))

    leaf_boundaries = set()
    for cut in native_cuts:
        outgoing = raw_clips_by_id.get(cut.outgoing.id)
        incoming = raw_clips_by_id.get(cut.incoming.id)
        if outgoing is None or incoming is None:
            continue
        old_path, new_path = clip_group_path(outgoing), clip_group_path(incoming)
        common = 0
        while common < min(len(old_path), len(new_path)) and old_path[-common-1] == new_path[-common-1]:
            common += 1
        scope = old_path[len(old_path)-common] if common else None
        old_surface = old_path[len(old_path)-common-1] if len(old_path) > common else cut.outgoing.id
        new_surface = new_path[len(new_path)-common-1] if len(new_path) > common else cut.incoming.id
        leaf_boundaries.add((scope, old_surface, new_surface))

    for parent_cut in parent_cuts:
        boundary = (parent_cut.scope_path[-1] if parent_cut.scope_path else None,
                    parent_cut.outgoing.id, parent_cut.incoming.id)
        if boundary in leaf_boundaries:
            raise ValueError(f"Duplicate leaf and parent transition on {parent_cut.incoming.id}")
    native_cuts.extend(parent_cuts)
    native_cuts.sort(key=lambda cut: cut.transition.span.start)
    last_by_rank = {}
    for cut in native_cuts:
        previous_cut = last_by_rank.get(cut.rank)
        if (previous_cut and previous_cut.transition.span.end > cut.transition.span.start
                and not (previous_cut.compound and cut.compound)):
            raise ValueError(f"GPU transition on {cut.incoming.id} overlaps another transition on its track")
        last_by_rank[cut.rank] = cut
    for cut in native_cuts:
        previous = cut.outgoing.transition
        if previous and previous.span.end > cut.transition.span.start:
            raise ValueError(f"GPU transition on {cut.incoming.id} overlaps another transition")
        if cut.extend_audio:
            _native_cut_audio(sounds, cut)
    # Apply after transition audio extensions, preserving the authored
    # source clock and gain/fade envelope.
    for ident, sound in list(sounds.items()):
        ancestry = compound_paths.get(ident, ())
        if not ancestry:
            continue
        windows = [compound_parents[parent][1].compound_timing for parent in ancestry]
        first = ceil(max(start for start, _ in windows) * 48_000)
        last = ceil(min(start + duration for start, duration in windows) * 48_000)
        if last <= first:
            del sounds[ident]
        else:
            sounds[ident] = replace(sound, compound_window=(first, last))
    if not captions and not any(clip.kind in ("image", "video", "shape")
                                for lane in sorted_lanes for clip in lane):
        raise ValueError("The active timeline contains no visible video, images, shapes or text")
    # Captions are composited at their actual track rank. Same-track overlaps
    # with pictures remain ambiguous and are explicitly rejected.
    for rank, span, ident, _ in captions:
        if any(clip.span.start < span.end and span.start < clip.span.end for clip in sorted_lanes[rank]):
            raise ValueError(f"GPU caption {ident} overlaps video or effects on its track; "
                             "move the caption to a separate track")
    # Concat draws Canvas only under the lowest track containing pictures,
    # never under additional video layers or captions. Generated canvas
    # companion pictures must not claim the main lane for the whole timeline;
    # their owned backdrops are still drawn through canvas_backdrop.
    background_rank = next((rank for rank, lane in enumerate(sorted_lanes)
                            if any(clip.kind in ("image", "video") and not clip.canvas_companion
                                   for clip in lane)), None)
    return Project(tuple(sorted_lanes), tuple(caption for _, _, _, caption in sorted(
        captions, key=lambda entry: (entry[0], entry[1].start))), tuple(sounds.values()), end_frame,
        tuple(native_cuts), background_rank, compound_parents, compound_paths, caption_paths,
        compound_surface_paths)
