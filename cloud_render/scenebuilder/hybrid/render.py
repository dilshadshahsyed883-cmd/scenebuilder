"""Render a Concat timeline with CUDA video effects and CUDA audio mixing."""
from __future__ import annotations

import argparse
import json
import logging
import math
import os
import subprocess
import sys
import tempfile
from collections import OrderedDict
from dataclasses import replace
from fractions import Fraction
from itertools import groupby
from pathlib import Path

from .animations import apply_transform
from .viewport import clip_viewport
from .canvas import make_background
from .canvas_shapes import render_shape, apply_mask, shape_mask_box
from .particles import ParticleEffect, apply as apply_particles
from .cuda_audio import mux_cuda_audio
from .captions import CaptionRenderer
from .codec import Nvdec, Nvenc, nv12_from_rgba
from .scaling import fit_rgba_to_canvas
from .compositor import Layer, composite
from .contract import FrameRate, cuda
from .filters import (FilterSettings, apply as filter_picture, apply_contrast,
                      apply_exposure, apply_saturation, apply_vignette, CINEMATIC_LUT_IDS,
                      apply_cinematic_lut, CINEMATIC_EFFECT_PARAMS, apply_cinematic_effect)
from .adjust import Adjust, apply_adjust
from .project import CONTRAST, EXPOSURE, SATURATION, VIGNETTE, FPS, HEIGHT, WIDTH, NativeColorEffect, MotionBlur, AnimationBlur, GaussianBlur, NativeCut, Picture, load_project
from .motion_blur import apply_motion_blur, apply_animation_blur
from .performance import StageProfiler
from .transitions import render_transition, temporal_sample_weights, temporal_blend_frames

LOG = logging.getLogger(__name__)
RATE = FrameRate(FPS)


def invoke(args, timeout=3600):
    result = subprocess.run(args, check=False, capture_output=True, text=True, timeout=timeout)
    if result.returncode:
        raise RuntimeError(f"{Path(args[0]).name} failed: {result.stderr.strip()[-1800:]}")
    return result.stdout


STILL_IMAGE_EXTENSIONS = {".jpg": "JPEG", ".jpeg": "JPEG", ".png": "PNG"}
MAX_STILL_PIXELS = 100_000_000


def decode_still_rgba(path):
    """Validate and decode a source JPEG/PNG once; return straight RGBA uint8.

    CPU work is confined to still-image decompression. Video decode, fitting,
    compositing and final H.264 encoding remain CUDA/NVDEC/NVENC only.
    """
    from PIL import Image, ImageOps, UnidentifiedImageError
    import numpy as np

    path = Path(path)
    expected = STILL_IMAGE_EXTENSIONS.get(path.suffix.lower())
    if expected is None:
        raise ValueError(f"{path.name}: unsupported still image; expected JPEG or PNG")
    try:
        with Image.open(path) as source:
            if source.format != expected:
                raise ValueError(f"expected {expected} image data, got {source.format or 'unknown'}")
            if source.width < 1 or source.height < 1 or source.width * source.height > MAX_STILL_PIXELS:
                raise ValueError("image dimensions exceed supported limits")
            # RGB, RGBA, grayscale, palette+tRNS and CMYK JPEG are normalized
            # without flattening the image onto an opaque matte.
            oriented = ImageOps.exif_transpose(source)
            return np.array(oriented.convert("RGBA"), dtype=np.uint8)
    except (OSError, ValueError, UnidentifiedImageError, Image.DecompressionBombError) as error:
        raise ValueError(f"{path.name}: invalid {expected} still image ({error})") from error


class Sources:
    def __init__(self, temporary, profiler=None):
        self.temporary = temporary
        self.profiler = profiler if profiler is not None else StageProfiler()
        self.decoders = OrderedDict()
        self.stills = OrderedDict()
        # Only two fitted 1080p RGBA GPU surfaces are retained (about 63 MiB).
        # Repeated 24/25fps frames and transition holds avoid NVDEC and resize.
        self.video_frames = OrderedDict()
        self.rates = {}
        self.checked_video_spans = set()
        self.sizes = {}
        self.backgrounds = OrderedDict()
        self.shapes = OrderedDict()

    def shape(self, spec):
        value = self.shapes.pop(spec, None)
        if value is None: value = render_shape(spec, WIDTH, HEIGHT)
        self.shapes[spec] = value
        while len(self.shapes) > 4: self.shapes.popitem(last=False)
        return value

    def backdrop(self, clip, pixels):
        """Reuse still-image Canvas textures across frames without a reblur."""
        cache_key = (("procedural", clip.background) if clip.background.kind == "procedural" and not clip.background.uses_source
                     else (clip.path, clip.flip_h, clip.flip_v, clip.background, getattr(clip, "crop", None)) if clip.kind == "image" else None)
        if cache_key is not None:
            cached = self.backgrounds.pop(cache_key, None)
            if cached is not None:
                self.backgrounds[cache_key] = cached
                return cached
        dims = (cropped_size(self.dimensions(clip.path), getattr(clip, "crop", None)) if clip.background.uses_source
                else (pixels.shape[1], pixels.shape[0]))
        backing = make_background(pixels, dims, clip.background)
        if cache_key is not None:
            if len(self.backgrounds) >= 3:
                self.backgrounds.popitem(last=False)
            self.backgrounds[cache_key] = backing
        return backing

    def dimensions(self, path):
        """Probe only once per media source; never download pixels to CPU."""
        if path not in self.sizes:
            stream = json.loads(invoke([
                "ffprobe", "-v", "error", "-select_streams", "v:0",
                "-show_entries", "stream=width,height", "-of", "json", str(path)
            ], timeout=30))["streams"][0]
            width, height = int(stream["width"]), int(stream["height"])
            if width < 1 or height < 1:
                raise ValueError(f"{path.name}: invalid source dimensions")
            self.sizes[path] = width, height
        return self.sizes[path]

    def decoder(self, path):
        decoder = self.decoders.pop(path, None)
        if decoder is None:
            if len(self.decoders) >= 4:
                self.decoders.popitem(last=False)
            decoder = Nvdec(path)
        self.decoders[path] = decoder
        return decoder

    def image(self, path, crop=None):
        key = path if crop is None else (path, crop)
        cached = self.stills.pop(key, None)
        if cached is not None:
            self.stills[key] = cached
            return cached
        # Still-image entropy decoding is CPU-side (Pillow); every transform,
        # alpha-aware resize, blend and output encode remains on CUDA/NVENC.
        # Unlike JPEG -> H.264 -> NVDEC, this retains PNG's original alpha.
        cp = cuda()
        pixels = crop_source(cp.asarray(decode_still_rgba(path), dtype=cp.float32) / 255.0, crop)
        # Work in premultiplied alpha during GPU interpolation to prevent RGB
        # from transparent texels bleeding into visible PNG edges.
        pixels[..., :3] *= pixels[..., 3:4]
        pixels = fitted(pixels)
        alpha = pixels[..., 3:4]
        pixels[..., :3] = cp.where(
            alpha > 1e-6, pixels[..., :3] / cp.maximum(alpha, 1e-6), 0.0)
        if len(self.stills) >= 6:
            self.stills.popitem(last=False)
        self.stills[key] = pixels
        return pixels

    def video(self, clip, index, tail=False):
        path = clip.path
        if path not in self.rates:
            stream = json.loads(invoke(["ffprobe", "-v", "error", "-select_streams", "v:0",
                                        "-show_entries", "stream=avg_frame_rate,r_frame_rate",
                                        "-of", "json", str(path)], timeout=30))["streams"][0]
            rate = Fraction(stream["avg_frame_rate"])
            if rate <= 0 or abs(rate - Fraction(stream["r_frame_rate"])) > Fraction(1, 100):
                raise ValueError(f"{path.name}: a constant frame rate is required")
            self.rates[path] = rate
        decoder = self.decoder(path)
        frame_count = len(decoder)
        if frame_count < 1:
            raise ValueError(f"{path.name}: video has no decodable frames")
        rate = self.rates[path]
        # Probe the planned clip extent once it is first used. Project media
        # duration can be stale; decoder length is the actual source limit.
        hold_key = (clip.id, path, clip.span.start, clip.span.end,
                    clip.source_start, clip.speed, clip.speed_curve)
        if not tail and hold_key not in self.checked_video_spans:
            self.checked_video_spans.add(hold_key)
            source_end = (clip.source_start
                          + clip.source_offset(clip.span.end - clip.span.start))
            last_offset = clip.source_offset(clip.span.end - clip.span.start - 1)
            last_source = int(max(clip.source_start + last_offset, 0) * rate + 1e-7)
            if last_source >= frame_count:
                available = frame_count / float(rate)
                LOG.warning(
                    "Holding last video frame: clip=%s source=%s "
                    "available_frames=%d source_fps=%s available_seconds=%.6f "
                    "required_source_end=%.6f hold_timeline_seconds=%.6f",
                    clip.id, path.name, frame_count, rate, available, source_end,
                    min((clip.span.end - clip.span.start) / FPS,
                        max(0.0, source_end - available) / clip.speed),
                )
        offset = clip.source_offset(index - clip.span.start)
        source = int(max(clip.source_start + offset, 0) * rate + 1e-7)
        # Preserve timeline length, audio and effects when the source runs out.
        # Reuse the last real GPU frame, including normal clips and transitions.
        source = min(source, frame_count - 1)

        crop = getattr(clip, "crop", None)
        key = (path, source) if crop is None else (path, source, crop)
        cached = self.video_frames.pop(key, None)
        if cached is not None:
            self.video_frames[key] = cached
            self.profiler.count("video_frame_cache_hit")
            return cached
        self.profiler.count("video_frame_cache_miss")
        with self.profiler.stage("nvdec_and_fit", index):
            try:
                decoded = decoder.frame(source)
            except Exception as error:
                raise RuntimeError(
                    f"NVDEC decode failed: clip={clip.id} source={path} "
                    f"timeline_frame={index} requested_source_frame={source} "
                    f"source_frames={frame_count}: {error}"
                ) from error
            # Native EOF recovery may have tightened the source boundary.
            # Cache the recovered actual frame, not the failed requested key.
            actual_source = min(source, len(decoder) - 1)
            if actual_source != source:
                LOG.warning("Holding recovered GPU frame: clip=%s source=%s "
                            "timeline_frame=%d requested=%d actual=%d",
                            clip.id, path.name, index, source, actual_source)
                key = (path, actual_source) if crop is None else (path, actual_source, crop)
            pixels = fitted(crop_source(decoded, crop))
        if len(self.video_frames) >= 2:
            self.video_frames.popitem(last=False)
        self.video_frames[key] = pixels
        return pixels


def crop_rect(width, height, crop):
    if crop is None:
        return 0, 0, width, height
    left, top, right, bottom = crop
    x0, y0 = min(width - 1, round(width * left)), min(height - 1, round(height * top))
    x1, y1 = max(x0 + 1, round(width * (1 - right))), max(y0 + 1, round(height * (1 - bottom)))
    return x0, y0, min(width, x1), min(height, y1)


def cropped_size(size, crop):
    x0, y0, x1, y1 = crop_rect(*size, crop)
    return x1 - x0, y1 - y0


def crop_source(pixels, crop):
    if crop is None:
        return pixels
    x0, y0, x1, y1 = crop_rect(pixels.shape[1], pixels.shape[0], crop)
    return pixels[y0:y1, x0:x1].copy()


def fitted(pixels):
    """Fit an RGBA source to the 1080p canvas using CUDA high-quality scaling."""
    return fit_rgba_to_canvas(pixels, WIDTH, HEIGHT)


NATIVE_COLOR_PASSES = {EXPOSURE: apply_exposure, CONTRAST: apply_contrast,
                       SATURATION: apply_saturation, VIGNETTE: apply_vignette}


def apply_native_color_effect(pixels, settings, index):
    if settings.id in CINEMATIC_LUT_IDS:
        return apply_cinematic_lut(pixels, settings.id, settings.at_frame(index))
    if settings.id in CINEMATIC_EFFECT_PARAMS:
        return apply_cinematic_effect(pixels, settings.id, settings.at_frame(index), index)
    return NATIVE_COLOR_PASSES[settings.id](pixels, settings.at_frame(index))


def apply_picture_filters(pixels, clip, index, *, placement_index=None, include_canvas_particles=False):
    """Reuse the native CUDA effect chain for leaf and compound surfaces."""
    for settings in clip.filters:
        if isinstance(settings, ParticleEffect):
            if include_canvas_particles or not settings.full_canvas:
                pixels = apply_particles(pixels, settings, index)
        elif isinstance(settings, Adjust):
            pixels = apply_adjust(pixels, settings, index)
        elif isinstance(settings, MotionBlur):
            pixels = apply_motion_blur(pixels, *settings.at_frame(index))
        elif isinstance(settings, AnimationBlur):
            at = index if placement_index is None else placement_index
            pixels = apply_animation_blur(pixels, clip.transform(at-.5), clip.transform(at+.5),
                clip.transform(at), settings.strength.at_frame(at)/100, WIDTH/HEIGHT)
        elif isinstance(settings, GaussianBlur):
            pixels = filter_picture(pixels, FilterSettings(gaussian_radius=settings.radius.at_frame(index)))
        elif isinstance(settings, NativeColorEffect):
            pixels = apply_native_color_effect(pixels, settings, index)
        else:
            pixels = filter_picture(pixels, settings)
    return pixels


def apply_layer_filters(pixels, clip, index):
    """Apply a full-canvas layer's effects to its isolated lower-stack surface."""
    for settings in clip.filters:
        if isinstance(settings, Adjust):
            pixels = apply_adjust(pixels, settings, index)
        elif isinstance(settings, ParticleEffect):
            pixels = apply_particles(pixels, settings, index)
        elif isinstance(settings, MotionBlur):
            pixels = apply_motion_blur(pixels, *settings.at_frame(index))
        elif isinstance(settings, GaussianBlur):
            pixels = filter_picture(pixels, FilterSettings(gaussian_radius=settings.radius.at_frame(index)))
        elif isinstance(settings, NativeColorEffect):
            pixels = apply_native_color_effect(pixels, settings, index)
        else:
            pixels = filter_picture(pixels, settings)
    return pixels


def picture(sources, clip, index, tail=False, *, force_opacity=False, placement_index=None,
            return_background=False):
    if clip.kind == "image":
        try:
            crop = getattr(clip, "crop", None)
            pixels = sources.image(clip.path, crop) if crop is not None else sources.image(clip.path)
        except (ValueError, OSError, RuntimeError) as error:
            raise ValueError(f"GPU clip {clip.id} image {clip.path}: {error}") from error
    else:
        pixels = sources.shape(clip.shape) if clip.kind == "shape" else sources.video(clip, index, tail)
    if clip.flip_h:
        pixels = pixels[:, ::-1]
    if clip.flip_v:
        pixels = pixels[::-1]
    # Canvas samples a separate untransformed copy of the clip. Its cover
    # remains centred while the foreground rotates, moves and animates.
    backing = (sources.backdrop(clip, pixels)
               if return_background and clip.background is not None else None)
    transform = clip.transform(index if placement_index is None else placement_index)
    if force_opacity:
        transform = replace(transform, opacity=1)
    if clip.mask is not None:
        mask_index = index if placement_index is None else placement_index
        mask = clip.mask_at(mask_index)
        if clip.kind == "shape":
            pixels = apply_mask(pixels, mask, (WIDTH, HEIGHT), transform.scale,
                                box_size=shape_mask_box(clip.shape, WIDTH, HEIGHT))
        else:
            dims = cropped_size(sources.dimensions(clip.path), getattr(clip, "crop", None))
            pixels = apply_mask(pixels, mask, dims, transform.scale)
    # Native packages run on the fitted picture before placement. Preserve
    # the old post-placement order for clips with only legacy filters.
    native_chain = any(isinstance(settings, (NativeColorEffect, Adjust, ParticleEffect, MotionBlur, AnimationBlur)) for settings in clip.filters)
    if not native_chain:
        pixels = apply_transform(pixels, transform)
    pixels = apply_picture_filters(pixels, clip, index, placement_index=placement_index)
    foreground = apply_transform(pixels, transform) if native_chain else pixels
    if getattr(clip,"viewport",None) is not None:
        foreground = clip_viewport(foreground,clip.viewport)
    return (foreground, backing) if return_background else foreground


def picture_layers(sources, clip, index, *, with_canvas=False, **kwargs):
    """Background first, sharp foreground last, using the same decoded frame."""
    if with_canvas:
        foreground, backdrop = picture(sources, clip, index, return_background=True, **kwargs)
        return ([Layer(backdrop)] if backdrop is not None else []) + [Layer(foreground, blend=getattr(clip, "blend", "normal"))]
    return [Layer(picture(sources, clip, index, **kwargs), blend=getattr(clip, "blend", "normal"))]


def native_transition_frame(sources, layers, cut, index, background_rank=None, *, background=(0,0,0,1)):
    outgoing_index = cut.outgoing_frame(index)
    held = outgoing_index != index
    # Explicit clip canvas backdrops belong to the endpoint, even when its
    # track is not the project's bottom/background track.
    outgoing_canvas = cut.rank == background_rank or cut.outgoing.canvas_backdrop
    incoming_canvas = cut.rank == background_rank or cut.incoming.canvas_backdrop
    outgoing_layers = [*layers, *picture_layers(
        sources, cut.outgoing, outgoing_index, with_canvas=outgoing_canvas, tail=True,
        placement_index=cut.outgoing.span.end if held else None)]
    isolated = background[3] == 0
    incoming_layers = picture_layers(sources, cut.incoming, index,
                                     with_canvas=incoming_canvas, force_opacity=not isolated)
    canvas = dict(width=WIDTH, height=HEIGHT, background=background)
    outgoing_stack = composite(outgoing_layers, **canvas)
    # A transparent child cut needs two independent alpha surfaces. Keeping
    # the outgoing clip below the incoming one would fill its transparent
    # pixels and then make them pop to transparency at the end of the cut.
    incoming_stack = composite([*(layers if isolated else outgoing_layers), *incoming_layers], **canvas)
    return render_transition(outgoing_stack, incoming_stack, cut.transition, index)


def timeline_frames(plan, temporary, log, profiler=None, hyperframes=None):
    profiler = profiler if profiler is not None else StageProfiler()
    sources = Sources(temporary, profiler=profiler)
    captions = {}
    for cue, style in plan.captions:
        path = plan.caption_paths.get(cue.number, ())
        captions.setdefault((path, style), []).append(cue)
    captions_by_scope = {}
    for (path, style), cues in captions.items():
        captions_by_scope.setdefault(path, {}).setdefault(style.track_rank, []).append(CaptionRenderer(cues, style))

    def draw_caption_rank(layers, renderers, index, background):
        # Preserve the lower stack and only rasterize active cue batches.
        active_renderers = [r for r in renderers if r.active(index, RATE)]
        if not active_renderers:
            return layers
        with profiler.stage("captions", index):
            canvas = composite(layers, width=WIDTH, height=HEIGHT, background=background)
            for renderer in active_renderers:
                canvas = renderer.apply(canvas, index, RATE)
        return [Layer(canvas)]
    # This plan is fixed for the export. Keep only immutable path metadata,
    # never a rendered surface or a frame-dependent transition parameter.
    boundary_paths = {}
    def boundary_scope(cut):
        key = id(cut)
        cached = boundary_paths.get(key)
        if cached is not None:
            return cached
        if cut.parent_owned:
            old = plan.compound_surface_paths.get(
                cut.outgoing.id, plan.compound_paths.get(cut.outgoing.id, ()))
            new = plan.compound_surface_paths.get(
                cut.incoming.id, plan.compound_paths.get(cut.incoming.id, ()))
            result = cut.scope_path, old, new
        else:
            old = plan.compound_paths.get(cut.outgoing.id, ())
            new = plan.compound_paths.get(cut.incoming.id, ())
            common = 0
            while common < min(len(old), len(new)) and old[common] == new[common]:
                common += 1
            result = old[:common], old, new
        boundary_paths[key] = result
        return result

    def render_scope(scope, index, active_cuts, entries_by_scope, boundaries,
                     *, selected_entries=None, overrides=None, initial_layers=(),
                     selected_captions=None, selected_boundaries=None,
                     effect_endpoint=None, budget=None,
                     excluded_ids=frozenset(), excluded_cuts=frozenset(),
                     parent_surface_overrides=None, temporal_enabled=True, hyperframes=None,
                     overlay_rank_min=None, overlay_rank_limit=None):
        # Bound recursive per-frame variant work without retiming cuts.
        if budget is None:
            budget = [4096]
        budget[0] -= 1
        if budget[0] < 0:
            raise ValueError("CUDA compound transition planning budget exceeded")
        background = (0,0,0,0) if scope else (0,0,0,1)
        captions_by_rank = (captions_by_scope.get(scope, {}) if selected_captions is None
                            else selected_captions)
        overlay_ranks_for_scope = tuple(
            rank for rank in (hyperframes.target_track_ranks if hyperframes is not None and not scope else ())
            if (overlay_rank_min is None or rank >= overlay_rank_min)
            and (overlay_rank_limit is None or rank <= overlay_rank_limit)
        )
        overrides = {} if overrides is None else overrides
        parent_surface_overrides = ({} if parent_surface_overrides is None
                                    else parent_surface_overrides)
        # The scope's rows are read-only. Boundary variants build a new
        # prefix/suffix list below, so no per-scope defensive copy is needed.
        entries = entries_by_scope.get(scope, ()) if selected_entries is None else selected_entries
        if excluded_ids:
            entries = [row for row in entries
                       if (row[2] is None or isinstance(row[2], NativeCut)
                           or row[2].id not in excluded_ids)
                       and (row[3] is None or row[3][-1] not in excluded_ids)]
        # Retain the original rows for scope-wide particle passes.
        full_canvas_entries = entries
        segments = {}
        active_boundaries = tuple(c for c in
            (boundaries.get(scope, ()) if selected_boundaries is None else selected_boundaries)
            if id(c) not in excluded_cuts)
        cut_endpoint_ids = {clip.id for c in active_boundaries for clip in (c.outgoing,c.incoming)}
        if active_boundaries:
            # Resolve the highest atomic branch first. Lower independent cuts
            # are recursively evaluated in both variants, rather than rejected
            # when their compound lane ranges intersect.
            def top_rank(cut):
                _, old, new = boundary_scope(cut)
                branches = (p[:len(scope)+1] for p in (old,new) if len(p)>len(scope))
                return max([cut.rank, *(plan.compound_parents[p[-1]][0] for p in branches)])
            cut = max(active_boundaries, key=lambda c: (top_rank(c), c.rank,
                      c.transition.span.start, c.incoming.id))
            high = top_rank(cut)
            remaining = tuple(c for c in active_boundaries if c is not cut)
            rows = [row for row in entries if row[0] <= high]
            entries = [row for row in entries if row[0] > high]
            # The prefix includes captions and treatments below the cut.
            low = min([cut.rank, *(row[0] for row in rows),
                       *(rank for rank in captions_by_rank if rank <= high),
                       *(rank for rank in overlay_ranks_for_scope if rank <= high)])
            segments[id(cut)] = (high,rows,remaining)
            entries.insert(0,(low,cut.incoming.span.start,cut,None))
        with profiler.stage("scene_build", index):
            layers = list(initial_layers)
            caption_ranks = iter(sorted(captions_by_rank))
            caption_rank = next(caption_ranks, None)
            overlay_ranks = iter(overlay_ranks_for_scope)
            overlay_rank = next(overlay_ranks, None)

            def flush_rank_layers(current_layers, limit_rank, *, inclusive):
                nonlocal caption_rank, overlay_rank
                while caption_rank is not None or overlay_rank is not None:
                    candidates = [rank for rank in (caption_rank, overlay_rank) if rank is not None]
                    next_rank = min(candidates)
                    if next_rank > limit_rank or (next_rank == limit_rank and not inclusive):
                        break
                    if caption_rank == next_rank:
                        current_layers = draw_caption_rank(
                            current_layers, captions_by_rank[caption_rank], index, background
                        )
                        caption_rank = next(caption_ranks, None)
                    if overlay_rank == next_rank:
                        with profiler.stage("hyperframes_capture_cuda_composite", index):
                            current_layers = hyperframes.composite_track(
                                current_layers, index, overlay_rank, background
                            )
                        overlay_rank = next(overlay_ranks, None)
                return current_layers

            for rank, _, clip, child_path in entries:
                layers = flush_rank_layers(layers, rank, inclusive=False)
                if isinstance(clip, NativeCut):
                    # Render both sides at their lowest common compound scope.
                    # Other children of either atomic branch remain editable
                    # and visible in both variants; no parent is applied to a
                    # child in isolation or to a sibling outside its branch.
                    cut = clip
                    high, segment_rows, remaining = segments[id(cut)]
                    segment_captions = {r: rs for r,rs in captions_by_rank.items() if rank <= r <= high}
                    # This segment includes all captions through its top lane.
                    while caption_rank is not None and caption_rank <= high:
                        caption_rank = next(caption_ranks, None)
                    while overlay_rank is not None and overlay_rank <= high:
                        overlay_rank = next(overlay_ranks, None)
                    def variant(endpoint, outgoing):
                        # Keep predecessor cuts on the outgoing side and
                        # successor cuts on the incoming side through nesting.
                        removed = set(excluded_ids)
                        removed.add(cut.incoming.id if outgoing else cut.outgoing.id)
                        consumed = set(excluded_cuts)
                        consumed.add(id(cut))
                        changed = True
                        while changed:
                            changed = False
                            for links in boundaries.values():
                                for link in links:
                                    if id(link) in consumed:
                                        continue
                                    near, far = ((link.outgoing, link.incoming) if outgoing
                                                 else (link.incoming, link.outgoing))
                                    if near.id in removed:
                                        consumed.add(id(link))
                                        removed.add(far.id)
                                        changed = True
                        surface_overrides = {}
                        if (cut.parent_owned and endpoint.id in plan.compound_parents
                                and endpoint.id not in removed):
                            seam = cut.seam_frame
                            sample_index = min(index, seam - 1) if outgoing else max(index, seam)
                            placement_index = seam if outgoing and sample_index != index else sample_index
                            surface_overrides[endpoint.id] = render_parent_surface(
                                endpoint.id, sample_index, placement_index,
                                frozenset(removed), frozenset(consumed), budget,
                                temporal_enabled=temporal_enabled)
                        return render_scope(scope,index,active_cuts,entries_by_scope,boundaries,
                                            selected_entries=segment_rows,
                                            overrides=overrides, initial_layers=layers,
                                            selected_captions=segment_captions,
                                            selected_boundaries=remaining,
                                            effect_endpoint=endpoint.id, budget=budget,
                                            excluded_ids=frozenset(removed),
                                            excluded_cuts=frozenset(consumed),
                                            parent_surface_overrides=surface_overrides,
                                            temporal_enabled=temporal_enabled,
                                            hyperframes=hyperframes,
                                            overlay_rank_min=low,
                                            overlay_rank_limit=high)
                    outgoing_stack = variant(cut.outgoing,True)
                    incoming_stack = variant(cut.incoming,False)
                    layers = [Layer(render_transition(outgoing_stack,incoming_stack,cut.transition,index))]
                    del outgoing_stack,incoming_stack
                    continue
                if child_path is not None:
                    group_id = child_path[-1]
                    if group_id in excluded_ids:
                        continue
                    if group_id in parent_surface_overrides:
                        # Parent-transition variants inject a fully evaluated
                        # endpoint surface, sampled at its own visible edge.
                        pixels = parent_surface_overrides[group_id]
                    else:
                        # An excluded endpoint may have been the only active
                        # child of its branch. Do not render empty parent effects
                        # (especially full-canvas particles) on the opposite side.
                        if excluded_ids:
                            def has_content(path):
                                if any(r.active(index, RATE)
                                       for rs in captions_by_scope.get(path, {}).values() for r in rs):
                                    return True
                                for _, _, item, child in entries_by_scope.get(path, ()):
                                    if child is not None:
                                        if child[-1] not in excluded_ids and has_content(child):
                                            return True
                                    elif item is not None and item.id not in excluded_ids:
                                        return True
                                return False
                            if not has_content(child_path):
                                continue
                        parent = plan.compound_parents[group_id][1]
                        start, duration = parent.compound_timing
                        if not start <= index / FPS < start + duration:
                            continue
                        transform = parent.transform(index)
                        if transform.opacity <= 0:
                            continue
                        pixels = render_scope(child_path, index, active_cuts, entries_by_scope, boundaries,
                                              overrides=overrides, budget=budget,
                                              excluded_ids=excluded_ids, excluded_cuts=excluded_cuts,
                                              parent_surface_overrides=parent_surface_overrides,
                                              temporal_enabled=temporal_enabled)
                        mask = parent.mask_at(index)
                        if mask is not None:
                            pixels = apply_mask(pixels, mask, (WIDTH, HEIGHT), transform.scale)
                        pixels = apply_picture_filters(pixels, parent, index, include_canvas_particles=True)
                        pixels = apply_transform(pixels, transform)
                    # Resolve the lower stack immediately so sibling compounds
                    # don't retain separate full-resolution surfaces.
                    layers = [Layer(composite([*layers, Layer(pixels)], width=WIDTH,
                                              height=HEIGHT, background=background))]
                    del pixels
                    continue
                cut = None if clip.id in overrides else active_cuts.get(clip.id)
                # The incoming clip owns the cut. Never composite it twice
                # if the outgoing clip is also present in the active stack.
                if cut and clip is cut.outgoing:
                    continue
                if cut and clip is cut.incoming:
                    layers = [Layer(native_transition_frame(
                        sources, layers, cut, index, plan.background_rank, background=background))]
                    continue
                if clip.kind == "layer":
                    if clip.filters and layers:
                        below = composite(layers, width=WIDTH, height=HEIGHT, background=background)
                        opacity = clip.transform(index).opacity
                        # A fully transparent treatment cannot alter an
                        # isolated stack. Keep the same resolved lower canvas
                        # without allocating or launching its effect chain.
                        if background[3] == 0 and opacity <= 0:
                            layers = [Layer(below)]
                            continue
                        effect = apply_layer_filters(below, clip, index)
                        if background[3] == 0:
                            # A treatment replaces/mixes the isolated stack;
                            # source-over of the same translucent content
                            # would incorrectly increase its alpha.
                            if opacity <= 0 or effect is below:
                                layers = [Layer(below)]
                            elif opacity >= 1:
                                layers = [Layer(effect)]
                            else:
                                cp = cuda()
                                wa = below[...,3:4] * cp.float32(1-opacity)
                                wb = effect[...,3:4] * cp.float32(opacity)
                                alpha = wa + wb
                                mixed = cp.empty_like(below)
                                mixed[...,:3] = (below[...,:3]*wa + effect[...,:3]*wb) / cp.where(alpha > 0, alpha, 1)
                                mixed[...,3:4] = alpha
                                layers = [Layer(mixed)]
                        else:
                            layers = [Layer(below), Layer(effect, opacity=opacity)]
                    continue
                sample, tail, placement = overrides.get(clip.id, (index,False,None))
                clip_layers = picture_layers(
                    sources, clip, sample, tail=tail, placement_index=placement,
                    with_canvas=((rank == plan.background_rank or clip.canvas_backdrop) and clip.kind in ("image", "video")))
                if clip.id not in overrides and clip.transition and clip.transition.span.contains(index):
                    outgoing = picture(sources, clip.outgoing, index, tail=True)
                    if (getattr(clip, "blend", "normal") != "normal"
                            or getattr(clip.outgoing, "blend", "normal") != "normal"):
                        # Resolve each clip's blend against the same lower stack
                        # before transitioning, rather than dropping either mode.
                        canvas = dict(width=WIDTH, height=HEIGHT, background=background)
                        base = [*layers, *clip_layers[:-1]]
                        old = composite([*base, Layer(outgoing, blend=clip.outgoing.blend)], **canvas)
                        new = composite([*base, clip_layers[-1]], **canvas)
                        layers = [Layer(render_transition(old, new, clip.transition, index))]
                        continue
                    pixels = render_transition(outgoing, clip_layers[-1].texture,
                                               clip.transition, index)
                    clip_layers[-1] = Layer(pixels)
                layers.extend(clip_layers)
                if background[3] == 0 and len(layers) > 2:
                    layers = [Layer(composite(layers, width=WIDTH, height=HEIGHT,
                                              background=background))]
            layers = flush_rank_layers(layers, 1 << 30, inclusive=True)
        with profiler.stage("composite", index):
            # A previously resolved full-frame stack already has the correct
            # background; do not allocate/copy it again on every nested level.
            if (scope and len(layers) == 1 and layers[0].blend == "normal"
                    and layers[0].opacity == 1 and layers[0].x == 0 and layers[0].y == 0
                    and layers[0].texture.shape == (HEIGHT, WIDTH, 4)):
                canvas = layers[0].texture
            else:
                canvas = composite(layers, width=WIDTH, height=HEIGHT, background=background)
        # Full-canvas effects on children are restricted to their own scope.
        for _, _, clip, child_path in full_canvas_entries:
            if child_path is not None or isinstance(clip, NativeCut) or clip.kind not in ("image", "video") or clip.transform(index).opacity <= 0:
                continue
            if clip.id in cut_endpoint_ids:
                continue
            if selected_entries is not None and clip.id != effect_endpoint:
                continue
            for settings in clip.filters:
                if isinstance(settings, ParticleEffect) and settings.full_canvas:
                    canvas = apply_particles(canvas, settings, index)
        if temporal_enabled and selected_entries is None and selected_boundaries is None:
            shutter = scope_shutter_transition(
                index, active_cuts, full_canvas_entries, active_boundaries)
            if shutter is not None:
                canvas = temporal_blur_scope(
                    scope, index, canvas, shutter, excluded_ids, excluded_cuts,
                    hyperframes=hyperframes)
        return canvas

    # The hierarchy and ranks are immutable for this export invocation.
    # Cache only lightweight rows, lazily for paths actually encountered.
    # Active membership and the per-frame node bound remain frame-local.
    ancestor_rows = {}
    def ancestors(path):
        cached = ancestor_rows.get(path)
        if cached is not None:
            return cached
        if len(path) > 16:
            raise ValueError("CUDA compound render hierarchy exceeds supported bounds")
        rows = []
        for depth, ident in enumerate(path):
            child = path[:depth+1]
            rank, parent = plan.compound_parents[ident]
            rows.append((child[:-1], (rank, parent.span.start, None, child)))
        result = tuple(rows)
        ancestor_rows[path] = result
        return result

    def frame_entries(active, index, active_cuts):
        entries, boundaries, overrides = {}, {}, {}
        seen = set()
        def activate(path):
            for owner, row in ancestors(path):
                child = row[3]
                if child in seen:
                    continue
                seen.add(child)
                if len(seen) > 512:
                    raise ValueError("CUDA compound render hierarchy exceeds supported bounds")
                entries.setdefault(owner, []).append(row)
        # Centered native cuts may begin before the incoming nominal clip.
        # Schedule the cut owner through pre-roll, suppressing both endpoints.
        endpoints = {clip.id for cut in active_cuts.values()
                     for clip in (cut.outgoing, cut.incoming)}
        for rank, clip in active:
            if clip.id in endpoints:
                continue
            path = plan.compound_paths.get(clip.id, ())
            activate(path)
            entries.setdefault(path, []).append((rank, clip.span.start, clip, None))
        for cut in active_cuts.values():
            scope, old_path, new_path = boundary_scope(cut)
            if cut.compound or old_path or new_path:
                boundaries.setdefault(scope, []).append(cut)
                for clip, path, outgoing in ((cut.outgoing,old_path,True),(cut.incoming,new_path,False)):
                    activate(path)
                    group_surface = cut.parent_owned and clip.id in plan.compound_parents
                    if group_surface:
                        continue
                    if clip.id not in overrides:
                        entries.setdefault(path, []).append((cut.rank, clip.span.start, clip, None))
                    if clip.id not in overrides or (outgoing and index >= clip.span.end):
                        if cut.parent_owned:
                            seam = cut.seam_frame
                            sample = min(index, seam - 1) if outgoing else max(index, seam)
                            placement = seam if outgoing and sample != index else None
                        else:
                            sample = cut.outgoing_frame(index) if outgoing else index
                            placement = clip.span.end if outgoing and sample != index else None
                        overrides[clip.id] = (sample, outgoing, placement)
            else:
                clip = cut.incoming
                activate(new_path)
                entries.setdefault(new_path, []).append((cut.rank, clip.span.start, clip, None))
        for path, ranks in captions_by_scope.items():
            if path and any(r.active(index, RATE) for rs in ranks.values() for r in rs):
                activate(path)
        for values in entries.values():
            values.sort(key=lambda row: (row[0], row[1]))
        return entries, boundaries, overrides

    all_clips = tuple((rank, clip) for rank, lane in enumerate(plan.lanes) for clip in lane)

    def active_clips_at(frame):
        return [(rank, clip) for rank, clip in all_clips
                if clip.span.start <= frame < clip.span.end]

    def active_cuts_at(frame, excluded):
        return {cut.incoming.id: cut for cut in plan.native_cuts
                if id(cut) not in excluded and cut.transition.span.contains(frame)}

    parent_surface_cache = {}

    def scope_shutter_transition(index, active_cuts, entries, boundaries):
        candidates = []
        seen = set()
        for cut in boundaries:
            transition = cut.transition
            if id(transition) not in seen:
                candidates.append(transition)
                seen.add(id(transition))
        for _, _, item, _ in entries:
            if not isinstance(item, Picture):
                continue
            cut = active_cuts.get(item.id)
            transition = cut.transition if cut is not None else item.transition
            if transition is not None and id(transition) not in seen:
                candidates.append(transition)
                seen.add(id(transition))
        active = [transition for transition in candidates
                  if transition.shutter_angle > 0
                  and 0.0 < transition.progress(index) < 1.0]
        # A render scope is one camera exposure. If multiple cuts overlap in
        # that scope, use the strongest configured shutter once, not stacked blurs.
        return max(active, key=lambda item: (item.shutter_angle, item.shutter_samples),
                   default=None)


    def temporal_blur_scope(scope, index, canvas, transition, excluded_ids, excluded_cuts, hyperframes):
        weights = temporal_sample_weights(
            index, transition.shutter_angle, transition.shutter_samples, plan.frames)
        if len(weights) == 1:
            return canvas
        sampled_frames = []
        with profiler.stage("transition_temporal_blur", index):
            for sample_frame, weight in weights:
                if sample_frame == index:
                    sample = canvas
                else:
                    parent_surface_cache.clear()
                    sample_cuts = active_cuts_at(sample_frame, excluded_cuts)
                    sample_entries, sample_boundaries, sample_overrides = frame_entries(
                        active_clips_at(sample_frame), sample_frame, sample_cuts)
                    sample = render_scope(
                        scope, sample_frame, sample_cuts, sample_entries, sample_boundaries,
                        overrides=sample_overrides, budget=[4096],
                        excluded_ids=excluded_ids, excluded_cuts=excluded_cuts,
                        temporal_enabled=False, hyperframes=hyperframes)
                sampled_frames.append((sample, weight))
            return temporal_blend_frames(sampled_frames)


    def render_parent_surface(group_id, sample_index, placement_index, excluded_ids,
                              excluded_cuts, budget, temporal_enabled=True):
        cache_key = (group_id, sample_index, placement_index,
                     tuple(sorted(excluded_ids)), tuple(sorted(excluded_cuts)),
                     temporal_enabled)
        cached = parent_surface_cache.get(cache_key)
        if cached is not None:
            return cached
        path = plan.compound_surface_paths[group_id]
        sample_cuts = active_cuts_at(sample_index, excluded_cuts)
        entries, boundaries, overrides = frame_entries(
            active_clips_at(sample_index), sample_index, sample_cuts)
        pixels = render_scope(
            path, sample_index, sample_cuts, entries, boundaries,
            overrides=overrides, budget=budget, excluded_ids=excluded_ids,
            excluded_cuts=excluded_cuts, temporal_enabled=temporal_enabled)
        parent = plan.compound_parents[group_id][1]
        transform = parent.transform(placement_index)
        if transform.opacity <= 0:
            cp = cuda()
            pixels = cp.zeros((HEIGHT, WIDTH, 4), dtype=cp.float32)
        else:
            mask = parent.mask_at(placement_index)
            if mask is not None:
                pixels = apply_mask(pixels, mask, (WIDTH, HEIGHT), transform.scale)
            pixels = apply_picture_filters(
                pixels, parent, placement_index, include_canvas_particles=True)
            pixels = apply_transform(pixels, transform)
        parent_surface_cache[cache_key] = pixels
        return pixels

    starts = sorted(((clip.span.start, rank, clip) for rank, lane in enumerate(plan.lanes)
                     for clip in lane), key=lambda row: (row[0], row[1]))
    events = iter(groupby(starts, key=lambda row: row[0]))
    event = next(events, None)
    active = []
    # Keep each active cut by its incoming identity, not its track.
    cuts = iter(plan.native_cuts)
    upcoming = next(cuts, None)
    active_cuts = {}
    for index in range(plan.frames):
        active_cuts = {rank: cut for rank, cut in active_cuts.items()
                       if index < cut.transition.span.end}
        while upcoming is not None and upcoming.transition.span.start <= index:
            if upcoming.transition.span.contains(index):
                active_cuts[upcoming.incoming.id] = upcoming
            upcoming = next(cuts, None)
        active = [item for item in active if item[1].span.end > index]
        if event is not None and event[0] == index:
            active.extend((rank, clip) for _, rank, clip in event[1])
            active.sort(key=lambda row: (row[0], row[1].span.start))
            event = next(events, None)
        entries, boundaries, overrides = frame_entries(active, index, active_cuts)
        parent_surface_cache.clear()
        canvas = render_scope(
            (), index, active_cuts, entries, boundaries,
            overrides=overrides, hyperframes=hyperframes,
        )
        if index and index % 300 == 0:
            log(f"CUDA rendered {index}/{plan.frames} frames")
        yield canvas


def mux(bitstream, output, sounds, frames):
    # Raw H.264 requires input -r for exact CFR PTS; -framerate drifts.
    if sounds:
        # NVENC cannot encode audio. FFmpeg decodes/retimes PCM, CUDA sums
        # the audio stems, and FFmpeg encodes the final AAC soundtrack.
        return mux_cuda_audio(bitstream, output, sounds, frames)
    command = ["ffmpeg", "-hide_banner", "-nostdin", "-v", "error",
               "-f", "h264", "-r", str(FPS), "-i", str(bitstream),
               "-map", "0:v:0", "-c:v", "copy",
               "-video_track_timescale", "90000", "-movflags", "+faststart",
               "-n", str(output)]
    invoke(command)


def verify(output, frames, has_audio):
    # Count demuxed packets without CPU video decoding. MP4 metadata can omit
    # nb_frames or express an exact 30 fps rate as an equivalent fraction.
    streams = json.loads(invoke(["ffprobe", "-v", "error", "-count_packets",
                                 "-show_streams", "-of", "json", str(output)],
                                timeout=60))["streams"]
    video = next((stream for stream in streams if stream.get("codec_type") == "video"), {})

    def frame_count(field):
        value = video.get(field)
        try:
            return int(value)
        except (ValueError, TypeError):
            return None

    counts = {name: frame_count(name) for name in ("nb_frames", "nb_read_packets")
              if frame_count(name) is not None}
    try:
        actual_rate = Fraction(str(video.get("avg_frame_rate", "0/0")))
    except (ValueError, ZeroDivisionError):
        actual_rate = None

    expected = {"codec_name": "h264", "width": WIDTH, "height": HEIGHT,
                "fps": str(FPS), "frames": frames}
    actual = {"codec_name": video.get("codec_name"),
              "width": video.get("width"), "height": video.get("height"),
              "avg_frame_rate": video.get("avg_frame_rate"),
              "r_frame_rate": video.get("r_frame_rate"),
              "nb_frames": video.get("nb_frames"),
              "nb_read_packets": video.get("nb_read_packets"),
              "duration": video.get("duration")}
    correct = (video.get("codec_name") == "h264"
               and video.get("width") == WIDTH
               and video.get("height") == HEIGHT
               and actual_rate == FPS
               and bool(counts)
               and all(value == frames for value in counts.values()))
    if not correct:
        raise RuntimeError("Rendered MP4 video verification failed: expected "
                           + json.dumps(expected, sort_keys=True)
                           + "; actual " + json.dumps(actual, sort_keys=True))
    def timing(stream, field):
        try:
            value = float(stream.get(field))
        except (TypeError, ValueError, OverflowError):
            return math.inf
        return value if math.isfinite(value) else math.inf

    if abs(timing(video, "duration") - frames/FPS) > 1/FPS:
        raise RuntimeError("Rendered MP4 duration verification failed: expected "
                           + str(frames/FPS) + " seconds; actual "
                           + str(video.get("duration")))
    if has_audio:
        audio = next((stream for stream in streams if stream.get("codec_type") == "audio"), {})
        if (audio.get("codec_name") != "aac"
                or abs(timing(audio, "duration") - frames/FPS) > 1/FPS
                or not math.isfinite(timing(audio, "start_time"))
                or not math.isfinite(timing(video, "start_time"))
                or abs(timing(audio, "start_time") - timing(video, "start_time")) > 1/FPS):
            raise RuntimeError("Rendered MP4 audio verification failed: "
                               + json.dumps({"codec_name": audio.get("codec_name"),
                                             "start_time": audio.get("start_time"),
                                             "duration": audio.get("duration")},
                                            sort_keys=True))


def render_project(project, output, log=lambda message: print(message, file=sys.stderr, flush=True)):
    # Explicit opt-in only. Synchronized sample stages are diagnostics, not FPS benchmarks.
    profiler = StageProfiler.from_environment(
        synchronize=lambda: cuda().cuda.get_current_stream().synchronize())
    with profiler.stage("project_validation"):
        plan = load_project(Path(project), log)
    output = Path(output)
    if output.suffix.lower() != ".mp4" or os.path.lexists(output):
        raise ValueError("The output must be a new MP4 path")
    cuda()
    log("Using NVDEC, CUDA effects and NVENC H.264. No software video fallback.")
    if plan.sounds:
        log("Audio: CUDA PCM mixing; FFmpeg decodes, retimes, limits and encodes AAC.")
    with tempfile.TemporaryDirectory(prefix=".concat-hybrid-", dir=output.parent) as temporary:
        temporary = Path(temporary)
        raw, result = temporary/"video.h264", temporary/"video.mp4"
        written = 0
        hyperframes_capture = None
        hyperframes_report = None
        bindings_manifest = Path(project) / "HyperFrames" / "scene-builder-bindings.json"
        if bindings_manifest.is_symlink():
            raise RuntimeError("HyperFrames binding manifest must not be a symlink")
        if bindings_manifest.is_file():
            binding_document = json.loads(bindings_manifest.read_text(encoding="utf-8"))
            if isinstance(binding_document, dict) and binding_document.get("bindings"):
                from ..gpu.hyperframes_remote import HyperFramesCapture, write_inline_receipt
                hyperframes_capture = HyperFramesCapture(Path(project), frame_count=plan.frames, log=log)
        try:
            encoder = Nvenc(WIDTH, HEIGHT, RATE)
            settings = encoder.settings
            log(
                "NVENC H.264 quality: "
                f"{settings['preset']} {settings['tuning_info']} VBR, "
                f"{settings['target_bitrate'] / 1_000_000:.1f} Mbps target / "
                f"{settings['max_bitrate'] / 1_000_000:.1f} Mbps peak, "
                f"{settings['multipass']} multipass; B-frames disabled for ordered CFR output."
            )
            with raw.open("wb") as handle:
                for index, frame in enumerate(timeline_frames(plan, temporary, log, profiler, hyperframes_capture)):
                    with profiler.stage("nv12_pack", index):
                        packed = nv12_from_rgba(frame)
                    with profiler.stage("nvenc", index):
                        packets = encoder.encode(packed, index)
                    for packet in packets:
                        if packet.frame_index != written:
                            raise RuntimeError("NVENC returned a missing or reordered frame")
                        handle.write(packet.data)
                        written += 1
                for packet in encoder.finish():
                    if packet.frame_index != written:
                        raise RuntimeError("NVENC returned a missing or reordered frame")
                    handle.write(packet.data)
                    written += 1
        finally:
            if hyperframes_capture is not None:
                try:
                    hyperframes_report = hyperframes_capture.report()
                finally:
                    hyperframes_capture.close()
        if written != plan.frames:
            raise RuntimeError(f"NVENC returned {written} frames for a {plan.frames}-frame timeline")
        with profiler.stage("audio_mix_and_mux" if plan.sounds else "mux"):
            mux(raw, result, plan.sounds, plan.frames)
        with profiler.stage("output_verification"):
            verify(result, plan.frames, bool(plan.sounds))
        os.link(result, output)
        if hyperframes_report is not None:
            write_inline_receipt(Path(project), output, hyperframes_report)
    if profiler.enabled:
        log("CUDA stage diagnostics: " + json.dumps(profiler.summary(), sort_keys=True))
    return {"frames": plan.frames, "seconds": plan.frames/FPS,
            "encoder": "nvenc-h264", "encoder_settings": settings}


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("project", type=Path)
    parser.add_argument("output", type=Path)
    parser.add_argument("--error-file", type=Path)
    args = parser.parse_args()
    try:
        print(json.dumps(render_project(args.project, args.output)))
    except Exception as error:
        message = f"CUDA hybrid render failed: {error}"
        if args.error_file is not None:
            try:
                args.error_file.write_text(message, encoding="utf-8")
            except OSError as write_error:
                print(f"Could not persist renderer error: {write_error}", file=sys.stderr, flush=True)
        if isinstance(error, (ValueError, RuntimeError, OSError, KeyError, subprocess.SubprocessError)):
            parser.exit(1, message + "\n")
        raise
