"""Remote HyperFrames source rendering and alpha compositing for GPU exports.

Only explicit scene-builder-bindings.json entries are rendered. Unsupported
blend/alpha/track placements fail closed rather than silently losing graphics.
"""
from __future__ import annotations

import base64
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


def _probe_base(path: Path):
    if path.is_symlink() or not path.is_file():
        raise RuntimeError("Native base render is missing or unsafe")
    result = subprocess.run(
        [
            "ffprobe", "-v", "error", "-show_entries",
            "format=duration:stream=codec_type,width,height,avg_frame_rate",
            "-of", "json", str(path),
        ],
        capture_output=True, text=True, timeout=30,
    )
    if result.returncode:
        raise RuntimeError("Could not inspect native base render: " + result.stderr[-2000:])
    try:
        document = json.loads(result.stdout)
        video = next(stream for stream in document.get("streams", []) if stream.get("codec_type") == "video")
        duration = float(document.get("format", {}).get("duration", 0))
        width, height = int(video["width"]), int(video["height"])
        rate = video.get("avg_frame_rate", "0/1")
        numerator, denominator = (int(part) for part in rate.split("/", 1))
        fps = numerator / denominator if denominator else 0
    except (ValueError, TypeError, KeyError, StopIteration):
        raise RuntimeError("Native base render has incomplete video metadata") from None
    if width != 1920 or height != 1080 or abs(fps - 30.0) > 0.01 or not math.isfinite(duration) or duration <= 0:
        raise RuntimeError(f"HyperFrames CUDA overlay requires 1920x1080 at 30fps; found {width}x{height} at {fps:g}fps")
    return {"duration": duration, "width": width, "height": height, "fps": fps}


def _node_runtime(cli: str):
    node = shutil.which("node")
    if not node:
        raise RuntimeError("Node.js 22.19.0 or newer is required for GPU HyperFrames frame capture")
    version = subprocess.run([node, "--version"], capture_output=True, text=True, timeout=10)
    match = re.search(r"v?(\\d+)\\.(\\d+)\\.(\\d+)", version.stdout or "")
    if version.returncode or not match or tuple(map(int, match.groups())) < (22, 19, 0):
        raise RuntimeError(f"HyperFrames GPU capture requires Node.js >=22.19.0; found {(version.stdout or '').strip() or 'unknown'}")
    entrypoint = Path(cli).resolve()
    if entrypoint.suffix.lower() not in (".mjs", ".js", ".cjs"):
        candidates = (
            Path("/opt/node/lib/node_modules/hyperframes/bin/hyperframes.mjs"),
            Path("/opt/node/lib/node_modules/hyperframes/dist/cli.js"),
            Path("/usr/local/lib/node_modules/hyperframes/bin/hyperframes.mjs"),
            Path("/usr/local/lib/node_modules/@hyperframes/cli/bin/hyperframes.mjs"),
        )
        entrypoint = next((item for item in candidates if item.is_file()), entrypoint)
    if entrypoint.suffix.lower() not in (".mjs", ".js", ".cjs") or not entrypoint.is_file():
        raise RuntimeError("Could not resolve the installed HyperFrames CLI entrypoint for puppeteer-core")
    return node, entrypoint


def _browser_executable() -> str:
    for name in ("google-chrome", "chromium", "chromium-browser", "microsoft-edge", "chrome"):
        candidate = shutil.which(name)
        if candidate:
            return candidate
    cache = Path(os.getenv("PUPPETEER_CACHE_DIR", "/worker/.cache/puppeteer"))
    if cache.is_dir() and not cache.is_symlink():
        for candidate in cache.rglob("chrome"):
            if candidate.is_file() and not candidate.is_symlink() and os.access(candidate, os.X_OK):
                return str(candidate)
    raise RuntimeError("HyperFrames GPU browser is unavailable after browser preparation; no Chrome executable was found")


def _require_cuda_overlay():
    command = [
        "ffmpeg", "-hide_banner", "-v", "error",
        "-init_hw_device", "cuda=scene_builder_cuda:0",
        "-filter_hw_device", "scene_builder_cuda",
        "-f", "lavfi", "-i", "color=c=black:s=64x64:r=30:d=0.1,format=yuv420p",
        "-f", "lavfi", "-i", "color=c=red@0.5:s=64x64:r=30:d=0.1,format=yuva420p",
        "-filter_complex",
        "[0:v]hwupload_cuda[base];[1:v]hwupload_cuda[overlay];"
        "[base][overlay]overlay_cuda=eof_action=pass:shortest=0:repeatlast=0[out]",
        "-map", "[out]", "-frames:v", "1", "-f", "null", "-",
    ]
    result = subprocess.run(command, capture_output=True, text=True, timeout=60)
    if result.returncode:
        raise RuntimeError(
            "GPU worker lacks a verified CUDA alpha-overlay path (YUVA420P -> overlay_cuda). "
            "No CPU compositor fallback is permitted: " + (result.stderr or result.stdout)[-2400:]
        )


def _preview_server(cli: str, workspace: Path, cancel, status) -> str:
    wrapper_source = Path(__file__).with_name("scene-builder-preview.html")
    if not wrapper_source.is_file() or wrapper_source.is_symlink():
        raise RuntimeError("Bundled HyperFrames preview wrapper is missing or unsafe")
    wrapper = workspace / "scene-builder-preview.html"
    if wrapper.is_symlink():
        raise RuntimeError("HyperFrames preview wrapper must not be a symlink")
    wrapper.write_text(wrapper_source.read_text(encoding="utf-8"), encoding="utf-8")
    _status(status, hyperframes_state="starting_preview_server")
    output = _run(
        [cli, "preview", "--background", "--port", "3002", "--json", "--no-open"],
        workspace, 180, cancel, status, "preview server start",
    )
    response = None
    for line in reversed(output.splitlines()):
        try:
            candidate = json.loads(line)
        except ValueError:
            continue
        if isinstance(candidate, dict) and ("result" in candidate or "serverUrl" in candidate):
            response = candidate
            break
    if not isinstance(response, dict) or response.get("ok") is False:
        raise RuntimeError("HyperFrames preview server did not return a valid local URL: " + output[-2400:])
    result = response.get("result") if isinstance(response.get("result"), dict) else response
    url = result.get("serverUrl") or result.get("url")
    if not isinstance(url, str) or not url.startswith(("http://127.0.0.1:", "http://localhost:", "http://[::1]:")):
        port = result.get("port", 3002)
        if type(port) is not int or not 1 <= port <= 65535:
            port = 3002
        url = f"http://127.0.0.1:{port}"
    return url.rstrip("/") + "/scene-builder-preview.html"


class _BrowserCapture:
    def __init__(self, workspace: Path, preview_url: str, cli: str, cancel, status):
        node, entrypoint = _node_runtime(cli)
        browser = _browser_executable()
        helper = Path(__file__).with_name("preview_capture.mjs")
        if not helper.is_file() or helper.is_symlink():
            raise RuntimeError("Bundled HyperFrames frame-capture helper is missing or unsafe")
        env = os.environ.copy()
        env.update({
            "HYPERFRAMES_ENTRYPOINT": str(entrypoint),
            "HYPERFRAMES_BROWSER_PATH": browser,
            "HYPERFRAMES_PREVIEW_URL": preview_url,
            "HYPERFRAMES_REQUIRE_GPU": "1",
            "HYPERFRAMES_REQUIRE_NVIDIA": "1",
            "PRODUCER_BROWSER_GPU_MODE": "hardware",
            "HYPERFRAMES_NO_TELEMETRY": "1",
            "DO_NOT_TRACK": "1",
            "NO_COLOR": "1",
        })
        self.process = subprocess.Popen(
            [node, str(helper)], cwd=workspace, env=env,
            stdin=subprocess.PIPE, stdout=subprocess.PIPE, stderr=subprocess.DEVNULL,
            text=True, bufsize=1, start_new_session=True,
        )
        self.next_id = 1
        try:
            ready = self._read_response(90, cancel)
            if ready.get("ready") is not True:
                raise RuntimeError("HyperFrames browser GPU capture failed: " + str(ready.get("error", "unknown startup error")))
            renderer = str(ready.get("gpuRenderer") or "")
            vendor = str(ready.get("gpuVendor") or "")
            if not re.search(r"nvidia", renderer + " " + vendor, re.I) or re.search(r"swiftshader|llvmpipe|softpipe|software rasterizer", renderer, re.I):
                raise RuntimeError(f"HyperFrames browser did not activate an NVIDIA GPU renderer: {renderer or 'unknown'}")
            _status(status, hyperframes_state="browser_gpu_ready", hyperframes_gpu_renderer=renderer[:300])
        except Exception:
            self.close()
            raise

    def _read_response(self, timeout: float, cancel=None, expected_id=None):
        deadline = time.monotonic() + timeout
        while time.monotonic() < deadline:
            if cancel is not None and cancel.is_set():
                raise HyperFramesCancelled("HyperFrames GPU frame capture cancelled; source bundle retained")
            if self.process.poll() is not None:
                raise RuntimeError("HyperFrames GPU browser exited unexpectedly")
            ready, _, _ = select.select([self.process.stdout], [], [], min(0.25, max(0.0, deadline - time.monotonic())))
            if not ready:
                continue
            line = self.process.stdout.readline()
            if not line:
                raise RuntimeError("HyperFrames GPU browser closed its response stream")
            try:
                response = json.loads(line)
            except ValueError:
                continue
            if expected_id is None or response.get("id") == expected_id:
                return response
        raise RuntimeError("Timed out waiting for a HyperFrames GPU browser frame")

    def _send(self, request: dict, timeout: float, cancel=None):
        request_id = self.next_id
        self.next_id += 1
        request["id"] = request_id
        self.process.stdin.write(json.dumps(request, separators=(",", ":")) + "\\n")
        self.process.stdin.flush()
        response = self._read_response(timeout, cancel, request_id)
        if response.get("ok") is not True:
            raise RuntimeError(str(response.get("error", "HyperFrames browser capture request failed")))
        return response

    def reload(self, cancel=None):
        self._send({"cmd": "reload"}, 60, cancel)

    def frame(self, time_seconds: float, transform: dict, cancel=None) -> bytes:
        response = self._send({
            "cmd": "frame", "time": time_seconds, "width": 1920, "height": 1080,
            "transform": transform,
        }, 15, cancel)
        encoded = response.get("png")
        if not isinstance(encoded, str):
            raise RuntimeError("HyperFrames browser returned no PNG frame data")
        try:
            return base64.b64decode(encoded, validate=True)
        except (ValueError, base64.binascii.Error):
            raise RuntimeError("HyperFrames browser returned invalid PNG frame data") from None

    def close(self):
        process = getattr(self, "process", None)
        if process is None or process.poll() is not None:
            return
        try:
            process.stdin.write(json.dumps({"cmd": "stop"}) + "\\n")
            process.stdin.flush()
            self._read_response(5)
            process.wait(timeout=5)
        except Exception:
            _terminate(process)


def _capture_one(capture: _BrowserCapture, workspace: Path, binding: dict, output: Path, cancel, status):
    index = workspace / "index.html"
    if index.is_symlink() or not index.is_file():
        raise RuntimeError("HyperFrames index.html is missing or unsafe")
    original = index.read_text(encoding="utf-8")
    frame_rate = 30
    frame_count = max(1, math.ceil(binding["timelineDuration"] * frame_rate - 1e-9))
    transform = {
        "scale": binding["scale"],
        "offsetX": binding["offsetX"],
        "offsetY": binding["offsetY"],
        "rotation": binding["rotation"],
        "opacity": binding["opacity"],
        "flipH": binding["flipH"],
        "flipV": binding["flipV"],
    }
    try:
        index.write_text(_filtered_index(original, binding), encoding="utf-8")
        capture.reload(cancel)
        with output.open("wb") as stream:
            for frame_index in range(frame_count):
                if cancel is not None and cancel.is_set():
                    raise HyperFramesCancelled("HyperFrames frame capture cancelled; source bundle retained")
                local_time = binding["sourceOffset"] + (frame_index / frame_rate) * binding["speed"]
                stream.write(capture.frame(local_time, transform, cancel))
                if frame_index % frame_rate == 0 or frame_index + 1 == frame_count:
                    _status(
                        status,
                        hyperframes_state="capturing_frames",
                        hyperframes_composition_id=binding["compositionId"],
                        hyperframes_compositions_completed=frame_index + 1,
                        hyperframes_compositions_total=frame_count,
                        hyperframes_progress={
                            "stage": "capturing_frames",
                            "framesCompleted": frame_index + 1,
                            "framesTotal": frame_count,
                            "percent": min(100, (frame_index + 1) * 100 // frame_count),
                        },
                    )
        if not output.is_file() or output.is_symlink() or output.stat().st_size < 1024:
            raise RuntimeError(f"HyperFrames produced no usable transparent frame stream for {binding['compositionId']}")
    finally:
        index.write_text(original, encoding="utf-8")
    return output


def _composite_cuda(base: Path, overlays: list[tuple[Path, dict]], output: Path, cancel, status):
    filters = ["[0:v]scale_cuda=format=yuv420p[base]"]
    current = "[base]"
    command = [
        "ffmpeg", "-hide_banner", "-y",
        "-init_hw_device", "cuda=scene_builder_cuda:0",
        "-filter_hw_device", "scene_builder_cuda",
        "-filter_complex_threads", "1",
        "-hwaccel", "cuda", "-hwaccel_output_format", "cuda",
        "-i", str(base),
    ]
    for index, (stream, binding) in enumerate(overlays):
        if cancel is not None and cancel.is_set():
            raise HyperFramesCancelled("HyperFrames CUDA compositing cancelled; source bundle retained")
        command.extend([
            "-f", "image2pipe", "-vcodec", "png", "-framerate", "30",
            "-i", str(stream),
        ])
        input_index = index + 1
        overlay_label = f"[hfov{index}]"
        filters.append(
            f"[{input_index}:v]setpts=PTS+{binding['timelineStart']:.6f}/TB,"
            f"format=yuva420p,hwupload_cuda{overlay_label}"
        )
        next_label = f"[hfout{index}]"
        filters.append(
            f"{current}{overlay_label}overlay_cuda=eof_action=pass:shortest=0:repeatlast=0{next_label}"
        )
        current = next_label
        _status(
            status,
            hyperframes_state="compositing",
            hyperframes_compositions_completed=index,
            hyperframes_compositions_total=len(overlays),
            hyperframes_composition_id=binding["compositionId"],
        )
    command.extend([
        "-filter_complex", ";".join(filters),
        "-map", current, "-map", "0:a?", "-map_metadata", "0",
        "-c:v", "h264_nvenc", "-preset", "p5", "-cq", "19",
        "-pix_fmt", "yuv420p", "-r", "30", "-fps_mode", "cfr",
        "-c:a", "copy", "-movflags", "+faststart",
        "-color_primaries", "bt709", "-color_trc", "bt709", "-colorspace", "bt709",
        str(output),
    ])
    _status(status, hyperframes_state="compositing_cuda", hyperframes_progress=None)
    _run(command, base.parent, 7200, cancel, status, "CUDA timeline compositing")
    if not output.is_file() or output.is_symlink() or output.stat().st_size < 12:
        raise RuntimeError("HyperFrames CUDA compositor did not produce a final MP4")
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

    _status(status, hyperframes_state="checking_gpu_pipeline", hyperframes_bindings=len(bindings))
    _require_cuda_overlay()
    _run(
        [cli, "check", "--json", "--browser-gpu"],
        workspace, 1800, cancel, status, "browser GPU preparation",
    )
    preview_url = _preview_server(cli, workspace, cancel, status)
    capture = None
    overlays = []
    try:
        capture = _BrowserCapture(workspace, preview_url, cli, cancel, status)
        for index, binding in enumerate(bindings):
            if cancel is not None and cancel.is_set():
                raise HyperFramesCancelled("HyperFrames render cancelled; source bundle retained")
            stream = attempt_dir / f"hyperframes-{index:03d}-{binding['compositionId']}.pngstream"
            _status(
                status,
                hyperframes_state="capturing_frames",
                hyperframes_compositions_completed=index,
                hyperframes_compositions_total=len(bindings),
                hyperframes_composition_id=binding["compositionId"],
            )
            _capture_one(capture, workspace, binding, stream, cancel, status)
            overlays.append((stream, binding))
        composite = attempt_dir / (base_video.stem + ".hyperframes.mp4")
        _composite_cuda(base_video, overlays, composite, cancel, status)
        return composite, {
            "hyperframes_compositions": len(bindings),
            "hyperframes_frame_transport": "browser-png-rgba-to-yuva420p",
            "hyperframes_compositor": "overlay_cuda",
            "hyperframes_encoder": "h264_nvenc",
            "hyperframes_intermediate_video_encodes": 0,
            "hyperframes_browser_gpu": "nvidia-hardware-required",
        }
    finally:
        if capture is not None:
            capture.close()
        try:
            _run(
                [cli, "preview", "--stop", "--json"],
                workspace, 120, None, None, "preview server shutdown",
            )
        except Exception:
            pass

