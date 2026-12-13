"""Remote HyperFrames source rendering and alpha compositing for GPU exports.

Only explicit scene-builder-bindings.json entries are rendered. Unsupported
blend/alpha/track placements fail closed rather than silently losing graphics.
"""
from __future__ import annotations

import json
import math
import os
import re
import select
import shutil
import signal
import subprocess
import time
from pathlib import Path, PurePosixPath


class HyperFramesCancelled(RuntimeError):
    pass


def _status(callback, **fields):
    if callback:
        callback(**fields)


def _project_timeline(project: Path):
    manifest = next((project / name for name in ("concat.json", "wolfcut.json")
                     if (project / name).is_file()), None)
    if manifest is None or manifest.is_symlink():
        raise RuntimeError("HyperFrames export requires a regular Concat project manifest")
    document = json.loads(manifest.read_text(encoding="utf-8-sig"))
    timelines = document.get("timelines")
    if isinstance(timelines, list) and timelines:
        active_id = document.get("activeTimelineId")
        matches = [item for item in timelines if isinstance(item, dict) and item.get("id") == active_id]
        timeline = matches[0] if len(matches) == 1 else timelines[0]
    else:
        timeline = document
    if not isinstance(timeline, dict):
        raise RuntimeError("Invalid active native timeline")
    return document, timeline


def _number(binding, key, low, high):
    value = binding.get(key)
    if type(value) not in (int, float) or not math.isfinite(value) or not low <= value <= high:
        raise RuntimeError(f"Unsupported HyperFrames binding value: {key}")
    return float(value)


def _load_bindings(project: Path):
    workspace = project / "HyperFrames"
    if workspace.is_symlink() or not workspace.is_dir():
        raise RuntimeError("Bound HyperFrames workspace is missing or unsafe")
    root = workspace.resolve(strict=True)
    sidecar = workspace / "scene-builder-bindings.json"
    if sidecar.is_symlink() or not sidecar.is_file():
        raise RuntimeError("HyperFrames workspace is missing its explicit timeline binding manifest")
    document, timeline = _project_timeline(project)
    manifest = json.loads(sidecar.read_text(encoding="utf-8"))
    if (not isinstance(manifest, dict) or manifest.get("schemaVersion") != 1
            or manifest.get("engine") != "HyperFrames"):
        raise RuntimeError("Unsupported HyperFrames timeline binding manifest")
    bindings = manifest.get("bindings")
    if not isinstance(bindings, list) or not bindings or len(bindings) > 64:
        raise RuntimeError("HyperFrames GPU export requires 1–64 explicit composition bindings")
    timeline_id = timeline.get("id")
    tracks = timeline.get("tracks")
    clips = timeline.get("clips")
    if not isinstance(timeline_id, str) or not isinstance(tracks, list) or not isinstance(clips, list):
        raise RuntimeError("Active native timeline is missing track metadata")
    track_map = {track.get("id"): track for track in tracks if isinstance(track, dict)}
    visual_track_ids = {
        clip.get("trackId") for clip in clips
        if isinstance(clip, dict) and clip.get("kind") in ("video", "image")
    }
    visible_visual_tracks = [
        track.get("id") for track in tracks
        if isinstance(track, dict) and track.get("visible", True) is not False
        and track.get("id") in visual_track_ids
    ]
    if not visible_visual_tracks:
        raise RuntimeError("No visible native video track is available for HyperFrames overlays")
    # Timeline tracks are serialized top-to-bottom; the first visible visual lane is topmost.
    topmost_track = visible_visual_tracks[0]
    result = []
    seen = set()
    for binding in bindings:
        if not isinstance(binding, dict):
            raise RuntimeError("Invalid HyperFrames composition binding")
        composition_id = binding.get("compositionId")
        if (not isinstance(composition_id, str)
                or not re.fullmatch(r"[a-z0-9][a-z0-9-]{0,63}", composition_id)
                or composition_id in seen):
            raise RuntimeError("Invalid or duplicate HyperFrames composition ID")
        seen.add(composition_id)
        if binding.get("timelineId") != timeline_id:
            raise RuntimeError(f"HyperFrames composition {composition_id} is bound to a stale native timeline")
        source = binding.get("source")
        if not isinstance(source, str) or "\\" in source or source.startswith("/") or ".." in PurePosixPath(source).parts:
            raise RuntimeError(f"Unsafe HyperFrames composition source: {composition_id}")
        source_candidate = workspace / PurePosixPath(source)
        if source_candidate.is_symlink():
            raise RuntimeError(f"HyperFrames source must not be a symlink: {source}")
        source_path = source_candidate.resolve(strict=True)
        if not source_path.is_relative_to(root) or not source_path.is_file():
            raise RuntimeError(f"Missing or unsafe HyperFrames source: {source}")
        if not (workspace / "index.html").is_file():
            raise RuntimeError("HyperFrames index.html is missing")
        start = _number(binding, "timelineStart", 0, 86400)
        duration = _number(binding, "timelineDuration", 0.000001, 86400)
        composition_duration = _number(binding, "compositionDuration", 0.000001, 86400)
        source_offset = _number(binding, "sourceOffset", 0, 86400)
        speed = _number(binding, "speed", 0.1, 4)
        opacity = _number(binding, "opacity", 0, 1)
        scale = _number(binding, "scale", 0.01, 10)
        offset_x = _number(binding, "offsetX", -2, 2)
        offset_y = _number(binding, "offsetY", -2, 2)
        rotation = _number(binding, "rotation", -360, 360)
        source_span = duration * speed
        if source_offset + source_span > composition_duration + 1e-6:
            raise RuntimeError(f"HyperFrames source range exceeds composition {composition_id}")
        if binding.get("alpha") is not True:
            raise RuntimeError("Remote HyperFrames compositor currently requires transparent alpha output")
        if binding.get("blend") != "normal":
            raise RuntimeError(f"Remote HyperFrames compositor does not support blend mode {binding.get('blend')!r}")
        track_index = binding.get("trackIndex")
        if type(track_index) is not int or not 0 <= track_index <= 1024:
            raise RuntimeError("Invalid HyperFrames composition trackIndex")
        target_track = binding.get("targetTrackId")
        if target_track is not None and target_track not in track_map:
            raise RuntimeError(f"Unknown native target track {target_track!r}")
        target_track = target_track or topmost_track
        target = track_map.get(target_track)
        if target is None or target.get("visible", True) is False or target.get("locked") is True:
            raise RuntimeError(f"HyperFrames target track {target_track!r} is not visible and unlocked")
        if target_track != topmost_track:
            raise RuntimeError(
                "Remote compositor currently supports overlays on the topmost visible video track only; "
                f"{composition_id} targets {target_track!r}, topmost is {topmost_track!r}"
            )
        result.append({
            "compositionId": composition_id,
            "source": source,
            "sourcePath": source_path,
            "timelineStart": start,
            "timelineDuration": duration,
            "compositionDuration": composition_duration,
            "sourceOffset": source_offset,
            "speed": speed,
            "sourceSpan": source_span,
            "opacity": opacity,
            "scale": scale,
            "offsetX": offset_x,
            "offsetY": offset_y,
            "rotation": rotation,
            "flipH": binding.get("flipH") is True,
            "flipV": binding.get("flipV") is True,
            "trackIndex": track_index,
            "targetTrackId": target_track,
        })
    result.sort(key=lambda item: (item["timelineStart"], item["trackIndex"], item["compositionId"]))
    return workspace, result


def _set_attr(tag: str, name: str, value: str) -> str:
    pattern = re.compile(r"(\b" + re.escape(name) + r"\s*=\s*)(['\"])(.*?)\2", re.I | re.S)
    if pattern.search(tag):
        return pattern.sub(lambda match: match.group(1) + match.group(2) + value + match.group(2), tag, count=1)
    return tag[:-1] + f' {name}="{value}">'


def _filtered_index(source: str, binding: dict) -> str:
    composition_id = binding["compositionId"]
    host_pattern = re.compile(
        r"(?is)<div\b(?=[^>]*\bdata-composition-id\s*=\s*['\"]([^'\"]+)['\"])[^>]*>\s*</div>"
    )
    matches = [match for match in host_pattern.finditer(source) if match.group(1) == composition_id]
    if len(matches) != 1:
        raise RuntimeError(f"HyperFrames root must contain exactly one mount for {composition_id}")
    target_tag = matches[0].group(0)
    if binding["source"] not in target_tag:
        raise RuntimeError(f"HyperFrames mount source does not match binding for {composition_id}")
    target_tag = _set_attr(target_tag, "data-start", "0")
    target_tag = _set_attr(target_tag, "data-duration", f"{binding['compositionDuration']:.6f}")
    target_tag = _set_attr(target_tag, "data-track-index", "0")
    filtered, _ = host_pattern.subn(
        lambda match: target_tag if match.group(1) == composition_id else "",
        source,
    )
    style = (
        '<style id="scene-builder-hyperframes-overlay-root">'
        'html,body,#root{background:transparent!important;background-color:transparent!important}'
        'html,body{margin:0;padding:0}</style>'
    )
    filtered = re.sub(
        r"(?is)<h1\b(?=[^>]*\bid\s*=\s*(['\"])title\1)[^>]*>\s*Title\s*</h1>",
        "", filtered, count=1,
    )
    if "scene-builder-hyperframes-overlay-root" not in filtered.lower():
        if re.search(r"</head>", filtered, flags=re.I):
            filtered = re.sub(r"</head>", style + "</head>", filtered, count=1, flags=re.I)
        else:
            filtered = style + filtered
    root_pattern = re.compile(r"(?is)<div\b(?=[^>]*\bid\s*=\s*['\"]root['\"])[^>]*>")
    root_match = root_pattern.search(filtered)
    if root_match:
        root_tag = _set_attr(root_match.group(0), "data-duration", f"{binding['compositionDuration']:.6f}")
        filtered = filtered[:root_match.start()] + root_tag + filtered[root_match.end():]
    return filtered


def _terminate(process: subprocess.Popen):
    try:
        os.killpg(process.pid, signal.SIGTERM)
    except ProcessLookupError:
        return
    try:
        process.wait(timeout=5)
    except subprocess.TimeoutExpired:
        try:
            os.killpg(process.pid, signal.SIGKILL)
        except ProcessLookupError:
            pass
        process.wait(timeout=5)


def _run(command, cwd: Path, timeout: int, cancel, status, stage: str, composition_id: str | None = None):
    env = os.environ.copy()
    env.update({
        "HYPERFRAMES_NO_TELEMETRY": "1",
        "DO_NOT_TRACK": "1",
        "NO_COLOR": "1",
        "PUPPETEER_CACHE_DIR": os.getenv("PUPPETEER_CACHE_DIR", "/worker/.cache/puppeteer"),
        "PLAYWRIGHT_BROWSERS_PATH": os.getenv("PLAYWRIGHT_BROWSERS_PATH", "/worker/.cache/ms-playwright"),
    })
    process = subprocess.Popen(
        command, cwd=cwd, env=env, stdout=subprocess.PIPE, stderr=subprocess.STDOUT,
        text=True, bufsize=1, start_new_session=True,
    )
    deadline = time.monotonic() + timeout
    logs = []
    current_stage = stage
    try:
        while process.poll() is None:
            if cancel is not None and cancel.is_set():
                _terminate(process)
                raise HyperFramesCancelled("HyperFrames render cancelled; source bundle retained")
            if time.monotonic() >= deadline:
                _terminate(process)
                raise RuntimeError(f"HyperFrames {stage} timed out after {timeout} seconds")
            ready, _, _ = select.select([process.stdout], [], [], 0.25)
            if ready:
                line = process.stdout.readline()
                if line:
                    clean = line.rstrip()
                    logs.append(clean)
                    if len(logs) > 100:
                        logs = logs[-100:]
                    lower = clean.lower()
                    progress = None
                    frame_match = re.search(r"(\d+)\s*/\s*(\d+)\s*frames?", clean, re.I)
                    if any(token in lower for token in ("downloading chrome", "checking browser", "preparing browser", "installing browser")):
                        current_stage = "preparing_browser"
                    elif "encoding" in lower or "muxing" in lower:
                        current_stage = "encoding"
                    elif frame_match:
                        current_stage = "capturing_frames"
                        done, total = int(frame_match.group(1)), int(frame_match.group(2))
                        if total > 0 and done <= total:
                            progress = {"stage":"capturing_frames","framesCompleted":done,
                                        "framesTotal":total,"percent":min(100, done * 100 // total)}
                    _status(
                        status,
                        hyperframes_state=current_stage,
                        hyperframes_composition_id=composition_id,
                        hyperframes_progress=progress,
                        hyperframes_message=clean[:300],
                        hyperframes_logs="\n".join(logs)[-12000:],
                    )
        if process.stdout:
            for line in process.stdout:
                clean = line.rstrip()
                logs.append(clean)
                if len(logs) > 100:
                    logs = logs[-100:]
        code = process.wait()
    finally:
        if process.poll() is None:
            _terminate(process)
    if code != 0:
        raise RuntimeError(
            f"HyperFrames {stage} exited with code {code}: " + "\n".join(logs)[-4000:]
        )
    return "\n".join(logs)


def _probe(path: Path):
    command = [
        "ffprobe", "-v", "error", "-select_streams", "v:0",
        "-show_entries", "stream=codec_name,width,height,pix_fmt,r_frame_rate",
        "-show_entries", "format=duration", "-of", "json", str(path),
    ]
    result = subprocess.run(command, capture_output=True, text=True, timeout=30)
    if result.returncode:
        raise RuntimeError("Could not inspect HyperFrames render: " + result.stderr[-1200:])
    document = json.loads(result.stdout)
    streams = document.get("streams") or []
    if not streams:
        raise RuntimeError("HyperFrames render has no video stream")
    stream = streams[0]
    pix_fmt = str(stream.get("pix_fmt", ""))
    duration = float((document.get("format") or {}).get("duration") or 0)
    rate = str(stream.get("r_frame_rate", ""))
    if (stream.get("codec_name") != "prores" or stream.get("width") != 1920
            or stream.get("height") != 1080 or rate != "30/1"
            or not any(token in pix_fmt for token in ("yuva", "rgba", "gbrap"))
            or duration <= 0):
        raise RuntimeError(
            "HyperFrames render must be 1920x1080 30fps transparent ProRes MOV; "
            f"got codec={stream.get('codec_name')} pix_fmt={pix_fmt} size={stream.get('width')}x{stream.get('height')} rate={rate}"
        )
    return {"duration": duration, "pix_fmt": pix_fmt, "codec": stream.get("codec_name")}


def _render_one(cli: str, workspace: Path, binding: dict, output: Path, cancel, status):
    index = workspace / "index.html"
    original = index.read_text(encoding="utf-8")
    renders = workspace / "renders"
    if renders.is_symlink():
        raise RuntimeError("HyperFrames renders directory must not be a symlink")
    renders.mkdir(parents=True, exist_ok=True)
    cli_output = renders / f"scene-builder-remote-{binding['compositionId']}.mov"
    if cli_output.is_symlink():
        raise RuntimeError("HyperFrames remote render output must not be a symlink")
    cli_output.unlink(missing_ok=True)
    try:
        index.write_text(_filtered_index(original, binding), encoding="utf-8")
        _status(
            status,
            hyperframes_state="preparing_browser",
            hyperframes_composition_id=binding["compositionId"],
            hyperframes_progress=None,
        )
        _run(
            [cli, "check", "--json", "--browser-gpu"],
            workspace, 1800, cancel, status, "browser preparation", binding["compositionId"],
        )
        _status(
            status,
            hyperframes_state="capturing_frames",
            hyperframes_composition_id=binding["compositionId"],
            hyperframes_progress={"stage": "capturing_frames", "percent": None},
        )
        _run(
            [
                cli, "render", "--browser-gpu", "--format", "mov",
                "--quality", "delivery", "--fps", "30",
                "--output", str(cli_output), "--sdr",
            ],
            workspace, 7200, cancel, status, "render", binding["compositionId"],
        )
    finally:
        index.write_text(original, encoding="utf-8")
    if not cli_output.is_file() or cli_output.is_symlink() or cli_output.stat().st_size < 1024:
        raise RuntimeError(f"HyperFrames produced no usable MOV for {binding['compositionId']}")
    _probe(cli_output)
    shutil.move(str(cli_output), str(output))
    return _probe(output)


def _composite(base: Path, overlays: list[tuple[Path, dict]], output: Path, cancel, status):
    filters = []
    inputs = ["-i", str(base)]
    current = "[0:v]"
    for index, (overlay, binding) in enumerate(overlays):
        if cancel is not None and cancel.is_set():
            raise HyperFramesCancelled("HyperFrames composition cancelled; source bundle retained")
        input_index = index + 1
        inputs.extend(["-i", str(overlay)])
        source_offset = binding["sourceOffset"]
        source_span = binding["sourceSpan"]
        speed = binding["speed"]
        start = binding["timelineStart"]
        end = start + binding["timelineDuration"]
        transforms = [
            f"trim=start={source_offset:.6f}:duration={source_span:.6f}",
            f"setpts=(PTS-STARTPTS)/{speed:.8f}+{start:.6f}/TB",
            f"scale=trunc(iw*{binding['scale']:.6f}/2)*2:trunc(ih*{binding['scale']:.6f}/2)*2:flags=lanczos",
        ]
        if binding["flipH"]:
            transforms.append("hflip")
        if binding["flipV"]:
            transforms.append("vflip")
        if abs(binding["rotation"]) > 0.0001:
            radians = math.radians(binding["rotation"])
            transforms.append(f"rotate={radians:.8f}:ow=rotw(iw):oh=roth(ih):c=black@0")
        if abs(binding["opacity"] - 1.0) > 0.0001:
            transforms.append(f"colorchannelmixer=aa={binding['opacity']:.6f}")
        transforms.append("format=rgba")
        overlay_label = f"[hfov{index}]"
        filters.append(f"[{input_index}:v]" + ",".join(transforms) + overlay_label)
        next_label = f"[hfout{index}]"
        x = f"(W-w)/2+({binding['offsetX']:.6f})*W"
        y = f"(H-h)/2+({binding['offsetY']:.6f})*H"
        filters.append(
            f"{current}{overlay_label}overlay=x='{x}':y='{y}':eof_action=pass:"
            f"shortest=0:repeatlast=0:format=auto:enable='between(t,{start:.6f},{end:.6f})'{next_label}"
        )
        current = next_label
        _status(
            status,
            hyperframes_state="compositing",
            hyperframes_compositions_completed=index,
            hyperframes_compositions_total=len(overlays),
            hyperframes_composition_id=binding["compositionId"],
        )
    filters.append(f"{current}format=yuv420p[outv]")
    command = [
        "ffmpeg", "-hide_banner", "-y", "-filter_complex_threads", "1",
        *inputs, "-filter_complex", ";".join(filters),
        "-map", "[outv]", "-map", "0:a?", "-map_metadata", "0",
        "-c:v", "h264_nvenc", "-preset", "p5", "-cq", "19",
        "-pix_fmt", "yuv420p", "-r", "30", "-fps_mode", "cfr",
        "-c:a", "copy", "-movflags", "+faststart",
        "-color_primaries", "bt709", "-color_trc", "bt709", "-colorspace", "bt709",
        str(output),
    ]
    _status(status, hyperframes_state="compositing", hyperframes_progress=None)
    _run(command, base.parent, 7200, cancel, status, "native timeline compositing")
    if not output.is_file() or output.is_symlink() or output.stat().st_size < 12:
        raise RuntimeError("HyperFrames composite did not produce a final MP4")
    return output


def render_and_composite(project: Path, base_video: Path, attempt_dir: Path, *, status=None, cancel=None):
    cli = shutil.which("hyperframes")
    if not cli:
        raise RuntimeError("HyperFrames CLI is missing from the GPU worker image")
    workspace, bindings = _load_bindings(project)
    base_info = _probe_base(base_video)
    frame_tolerance = 1.0 / 30.0
    for binding in bindings:
        if binding["timelineStart"] + binding["timelineDuration"] > base_info["duration"] + frame_tolerance:
            raise RuntimeError(f"HyperFrames binding {binding['compositionId']} exceeds native timeline duration")
    _status(status, hyperframes_state="preparing_browser", hyperframes_bindings=len(bindings))
    overlays = []
    for index, binding in enumerate(bindings):
        if cancel is not None and cancel.is_set():
            raise HyperFramesCancelled("HyperFrames render cancelled; source bundle retained")
        output = attempt_dir / f"hyperframes-{index:03d}-{binding['compositionId']}.mov"
        _status(
            status,
            hyperframes_state="rendering_composition",
            hyperframes_compositions_completed=index,
            hyperframes_compositions_total=len(bindings),
            hyperframes_composition_id=binding["compositionId"],
        )
        info = _render_one(cli, workspace, binding, output, cancel, status)
        if info["duration"] + frame_tolerance < binding["sourceOffset"] + binding["sourceSpan"]:
            raise RuntimeError(f"HyperFrames output is too short for binding {binding['compositionId']}")
        overlays.append((output, binding))
    composite = attempt_dir / (base_video.stem + ".hyperframes.mp4")
    _composite(base_video, overlays, composite, cancel, status)
    return composite, {
        "hyperframes_compositions": len(bindings),
        "hyperframes_alpha_codec": "prores_4444",
        "hyperframes_composite": "h264_nvenc",
    }


def _probe_base(path: Path):
    command = [
        "ffprobe", "-v", "error", "-select_streams", "v:0",
        "-show_entries", "stream=width,height,r_frame_rate",
        "-show_entries", "format=duration", "-of", "json", str(path),
    ]
    result = subprocess.run(command, capture_output=True, text=True, timeout=30)
    if result.returncode:
        raise RuntimeError("Could not inspect native GPU render: " + result.stderr[-1200:])
    document = json.loads(result.stdout)
    streams = document.get("streams") or []
    if not streams:
        raise RuntimeError("Native GPU render has no video stream")
    stream = streams[0]
    duration = float((document.get("format") or {}).get("duration") or 0)
    if stream.get("width") != 1920 or stream.get("height") != 1080 or stream.get("r_frame_rate") != "30/1" or duration <= 0:
        raise RuntimeError("Native GPU render must be 1920x1080 30fps with a positive duration")
    return {"duration": duration}
