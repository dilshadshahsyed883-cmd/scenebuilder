"""Remote HyperFrames source rendering and alpha compositing for GPU exports.

Only explicit scene-builder-bindings.json entries are rendered. Unsupported
blend/alpha/track placements fail closed rather than silently losing graphics.
"""
from __future__ import annotations

import hashlib
import io
import json
import math
import os
import re
import select
import tempfile
import threading
import urllib.parse
import shutil
import signal
import socket
import subprocess
import time
from collections import OrderedDict
from functools import cache, partial
from http.server import SimpleHTTPRequestHandler, ThreadingHTTPServer
from pathlib import Path, PurePosixPath

from ..hybrid.compositor import BLEND_MODES, Layer, composite
from ..hybrid.contract import cuda, rgba
from ..hybrid.project import FPS, HEIGHT, WIDTH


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


def _number(binding, key, low, high, *, default=None):
    value = binding.get(key, default)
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
    # Native rendering composites track ranks in ascending order, so the last
    # visible visual lane is drawn above every earlier lane.
    track_order = {track.get("id"): index for index, track in enumerate(tracks) if isinstance(track, dict)}
    topmost_track = visible_visual_tracks[-1]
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
        start_frame = math.floor(start * FPS + 0.5)
        end_frame = math.floor((start + duration) * FPS + 0.5)
        if end_frame <= start_frame:
            raise RuntimeError(f"HyperFrames binding {composition_id} is shorter than one native timeline frame")
        composition_duration = _number(binding, "compositionDuration", 0.000001, 86400)
        source_offset = _number(binding, "sourceOffset", 0, 86400)
        speed = _number(binding, "speed", 0.1, 4)
        opacity = _number(binding, "opacity", 0, 1)
        scale = _number(binding, "scale", 0.01, 10)
        stretch_x = _number(binding, "stretchX", 0.01, 10, default=1)
        stretch_y = _number(binding, "stretchY", 0.01, 10, default=1)
        offset_x = _number(binding, "offsetX", -2, 2)
        offset_y = _number(binding, "offsetY", -2, 2)
        rotation = _number(binding, "rotation", -360, 360)
        source_span = duration * speed
        if source_offset + source_span > composition_duration + 1e-6:
            raise RuntimeError(f"HyperFrames source range exceeds composition {composition_id}")
        if binding.get("alpha") is not True:
            raise RuntimeError("Remote HyperFrames compositor currently requires transparent alpha output")
        blend = binding.get("blend", "normal")
        if not isinstance(blend, str) or blend not in BLEND_MODES:
            raise RuntimeError(
                f"Unsupported HyperFrames blend mode {blend!r}; supported modes: {', '.join(BLEND_MODES)}"
            )
        flip_h = binding.get("flipH", False)
        flip_v = binding.get("flipV", False)
        if type(flip_h) is not bool or type(flip_v) is not bool:
            raise RuntimeError("HyperFrames flipH and flipV values must be booleans")
        track_index = binding.get("trackIndex")
        if type(track_index) is not int or not 0 <= track_index <= 1024:
            raise RuntimeError("Invalid HyperFrames composition trackIndex")
        target_track = binding.get("targetTrackId")
        if target_track is not None and (
                not isinstance(target_track, str) or target_track not in track_map):
            raise RuntimeError(f"Unknown or invalid native target track {target_track!r}")
        target_track = target_track or topmost_track
        target = track_map.get(target_track)
        if (target is None or target.get("visible", True) is False or target.get("locked") is True
                or target_track not in visible_visual_tracks):
            raise RuntimeError(
                f"HyperFrames target track {target_track!r} must be a visible, unlocked visual track"
            )
        target_track_rank = track_order[target_track]
        result.append({
            "compositionId": composition_id,
            "source": source,
            "sourcePath": source_path,
            "timelineStart": start,
            "timelineDuration": duration,
            "timelineStartFrame": start_frame,
            "timelineEndFrame": end_frame,
            "compositionDuration": composition_duration,
            "sourceOffset": source_offset,
            "speed": speed,
            "sourceSpan": source_span,
            "opacity": opacity,
            "blend": blend,
            "scale": scale,
            "stretchX": stretch_x,
            "stretchY": stretch_y,
            "offsetX": offset_x,
            "offsetY": offset_y,
            "rotation": rotation,
            "flipH": flip_h,
            "flipV": flip_v,
            "trackIndex": track_index,
            "targetTrackId": target_track,
            "targetTrackRank": target_track_rank,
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



FRAME_TRANSFER_CONTRACT_VERSION = 2
MAX_FRAME_BYTES = 64 * 1024 * 1024
MAX_CAPTURE_LINE = 64 * 1024
MAX_CACHED_FRAMES = 4
MAX_BROWSER_PAGES = 4
MAX_WORKSPACE_FILES = 10000
MAX_WORKSPACE_BYTES = 4 * 1024 * 1024 * 1024
CAPTURE_TIMEOUT_SECONDS = 120


class _PreviewHandler(SimpleHTTPRequestHandler):
    def __init__(self, *args, workspace, bindings, index_source, wrapper_source, **kwargs):
        self.workspace = workspace.resolve(strict=True)
        self.bindings = bindings
        self.index_source = index_source
        self.wrapper_source = wrapper_source
        super().__init__(*args, directory=str(self.workspace), **kwargs)

    def translate_path(self, path):
        translated = Path(super().translate_path(path))
        try:
            relative = translated.relative_to(self.workspace)
        except ValueError:
            return str(self.workspace / "__blocked__")
        current = self.workspace
        for part in relative.parts:
            current = current / part
            if current.is_symlink():
                return str(self.workspace / "__blocked__")
        if not translated.resolve(strict=False).is_relative_to(self.workspace):
            return str(self.workspace / "__blocked__")
        return str(translated)

    def _send_html(self, source):
        payload = source.encode("utf-8")
        self.send_response(200)
        self.send_header("Content-Type", "text/html; charset=utf-8")
        self.send_header("Content-Length", str(len(payload)))
        self.send_header("Cache-Control", "no-store")
        self.send_header("X-Content-Type-Options", "nosniff")
        self.end_headers()
        self.wfile.write(payload)

    def do_GET(self):
        parsed = urllib.parse.urlsplit(self.path)
        if parsed.path == "/__scene_builder_preview.html":
            return self._send_html(self.wrapper_source)
        if parsed.path == "/index.html":
            composition_id = urllib.parse.parse_qs(parsed.query).get("compositionId", [""])[0]
            binding = self.bindings.get(composition_id)
            if binding is None:
                return self.send_error(404, "Unknown composition")
            return self._send_html(_filtered_index(self.index_source, binding))
        return super().do_GET()

    def list_directory(self, path):
        self.send_error(404, "Directory listing is disabled")
        return None

    def log_message(self, format, *args):
        return


def _normalized(value: str) -> str:
    return re.sub(r"[^a-z0-9]", "", value.lower())


def _workspace_fingerprint(workspace: Path) -> str:
    digest = hashlib.sha256()
    total_files = 0
    total_bytes = 0
    for root, directories, files in os.walk(workspace, followlinks=False):
        root_path = Path(root)
        for name in list(directories):
            if (root_path / name).is_symlink():
                raise RuntimeError("HyperFrames dependency tree must not contain directory symlinks")
        directories.sort()
        for name in sorted(files):
            path = root_path / name
            if path.is_symlink() or not path.is_file():
                raise RuntimeError("HyperFrames dependency tree contains an unsafe file")
            total_files += 1
            total_bytes += path.stat().st_size
            if total_files > MAX_WORKSPACE_FILES or total_bytes > MAX_WORKSPACE_BYTES:
                raise RuntimeError("HyperFrames dependency tree exceeds bounded file/size limits")
            relative = path.relative_to(workspace).as_posix().encode("utf-8")
            digest.update(len(relative).to_bytes(4, "big"))
            digest.update(relative)
            digest.update(path.stat().st_size.to_bytes(8, "big"))
            with path.open("rb") as stream:
                for block in iter(lambda: stream.read(1024 * 1024), b""):
                    digest.update(block)
    return digest.hexdigest()


def _visible_nvidia_device(device_name: str, cuda_properties: dict) -> dict:
    try:
        result = subprocess.run(
            ["nvidia-smi", "--query-gpu=uuid,name,pci.bus_id,pci.device_id", "--format=csv,noheader"],
            capture_output=True, text=True, timeout=10, check=False,
        )
    except (OSError, subprocess.SubprocessError) as error:
        raise RuntimeError("Cannot verify NVIDIA device visibility: " + str(error)) from error
    if result.returncode:
        raise RuntimeError("nvidia-smi could not verify the active GPU: " + (result.stderr or result.stdout)[-1000:])
    devices = [line.strip() for line in result.stdout.splitlines() if line.strip()]
    if len(devices) != 1:
        raise RuntimeError("HyperFrames GPU capture requires exactly one NVIDIA GPU visible to the worker")
    fields = [field.strip() for field in devices[0].split(",", 3)]
    if len(fields) != 4 or not fields[0] or _normalized(fields[1]) != _normalized(device_name):
        raise RuntimeError("nvidia-smi device does not match the active CUDA device: " + devices[0])
    try:
        pci_match = re.fullmatch(r"([0-9a-fA-F]{4,8}):([0-9a-fA-F]{2}):([0-9a-fA-F]{2})\.([0-7])", fields[2])
        encoded_device_id = int(fields[3], 0)
        if not pci_match or encoded_device_id <= 0:
            raise ValueError("invalid PCI identity")
        domain, bus, slot, function = (int(value, 16) for value in pci_match.groups())
        cuda_domain = int(cuda_properties["pciDomainID"])
        cuda_bus = int(cuda_properties["pciBusID"])
        cuda_slot = int(cuda_properties["pciDeviceID"])
        pci_vendor_id = encoded_device_id & 0xFFFF
        pci_device_id = (encoded_device_id >> 16) & 0xFFFF
    except (KeyError, TypeError, ValueError, OverflowError):
        raise RuntimeError("Could not establish the NVIDIA PCI identity across nvidia-smi and CUDA") from None
    if (pci_vendor_id != 0x10DE or pci_device_id <= 0
            or (domain, bus, slot) != (cuda_domain, cuda_bus, cuda_slot)):
        raise RuntimeError(
            "nvidia-smi and CUDA do not identify the same NVIDIA PCI device: "
            f"nvidia-smi={fields[2]} {fields[3]}, CUDA={cuda_domain:04x}:{cuda_bus:02x}:{cuda_slot:02x}"
        )
    return {
        "uuid": fields[0],
        "name": fields[1],
        "pciBusId": fields[2],
        "pciDeviceIdRaw": fields[3],
        "pciVendorId": pci_vendor_id,
        "pciDeviceId": pci_device_id,
        "pciDomainId": domain,
        "pciBus": bus,
        "pciSlot": slot,
        "pciFunction": function,
    }


def _find_browser() -> Path:
    configured = (
        os.environ.get("HYPERFRAMES_BROWSER_PATH")
        or os.environ.get("HYPERFRAMES_CHROME_PATH")
        or os.environ.get("PUPPETEER_EXECUTABLE_PATH")
    )
    candidates = [configured] if configured else []
    for name in ("google-chrome-stable", "google-chrome", "chromium", "chromium-browser", "chrome"):
        found = shutil.which(name)
        if found:
            candidates.append(found)
    roots = (
        Path(os.environ.get("HYPERFRAMES_CACHE_DIR", str(Path.home() / ".cache" / "hyperframes"))),
        Path(os.environ.get("PUPPETEER_CACHE_DIR", str(Path.home() / ".cache" / "puppeteer"))),
        Path(os.environ.get("PLAYWRIGHT_BROWSERS_PATH", str(Path.home() / ".cache" / "ms-playwright"))),
    )
    patterns = (
        "chrome/chrome-headless-shell/linux-*/chrome-headless-shell-linux64/chrome-headless-shell",
        "chrome/linux-*/chrome-linux64/chrome",
        "chrome-headless-shell/linux-*/chrome-headless-shell-linux64/chrome-headless-shell",
        "chrome/linux-*/chrome-linux/chrome",
        "chromium-*/chrome-linux/chrome",
        "chromium-*/chrome-linux64/chrome",
    )
    for root in roots:
        for pattern in patterns:
            candidates.extend(str(path) for path in sorted(root.glob(pattern)))
    for candidate in candidates:
        if candidate:
            path = Path(candidate).expanduser().resolve()
            if path.is_file() and os.access(path, os.X_OK):
                return path
    raise RuntimeError("Pinned Chrome Headless Shell is not installed; first-job browser downloads are disabled")


def _package_version(entrypoint: Path) -> str:
    for parent in entrypoint.parents:
        package = parent / "package.json"
        if package.is_file() and not package.is_symlink():
            try:
                document = json.loads(package.read_text(encoding="utf-8"))
                if document.get("name") == "hyperframes":
                    return str(document.get("version", "unknown"))
            except (OSError, ValueError, TypeError):
                pass
    return "unknown"


def _command_version(command) -> str:
    try:
        result = subprocess.run(command, capture_output=True, text=True, timeout=5, check=False)
        return (result.stdout or result.stderr or "unknown").strip()[:200]
    except (OSError, subprocess.SubprocessError):
        return "unknown"


@cache
def _rgba8_srgb_to_bt709_kernel():
    source = r"""
    extern "C" __global__ void rgba8_srgb_to_bt709(
        const unsigned char* source, float* destination, long long count
    ) {
        const long long i = (long long)blockIdx.x * blockDim.x + threadIdx.x;
        if (i >= count) return;
        for (int c = 0; c < 3; ++c) {
            const float value = ((float)source[i * 4 + c]) * (1.0f / 255.0f);
            const float linear = value <= 0.04045f
                ? value * (1.0f / 12.92f)
                : powf((value + 0.055f) * (1.0f / 1.055f), 2.4f);
            destination[i * 4 + c] = linear < 0.018f
                ? 4.5f * linear
                : 1.099f * powf(linear, 0.45f) - 0.099f;
        }
        destination[i * 4 + 3] = ((float)source[i * 4 + 3]) * (1.0f / 255.0f);
    }
    """
    return cuda().RawKernel(source, "rgba8_srgb_to_bt709")


class HyperFramesCapture:
    """One job-scoped NVIDIA browser session feeding bounded CUDA RGBA surfaces."""

    def __init__(self, project: Path, *, frame_count: int, log=print):
        self.project = Path(project).resolve(strict=True)
        self.workspace, bindings = _load_bindings(self.project)
        self.bindings = sorted(
            bindings,
            key=lambda item: (item["targetTrackRank"], item["trackIndex"],
                              item["timelineStart"], item["compositionId"]),
        )
        self.target_track_ranks = sorted({item["targetTrackRank"] for item in self.bindings})
        if type(frame_count) is not int or frame_count < 1:
            raise RuntimeError("HyperFrames capture requires a valid native timeline frame count")
        for binding in self.bindings:
            if binding["timelineEndFrame"] > frame_count:
                raise RuntimeError("HyperFrames binding exceeds the active native timeline: " + binding["compositionId"])
        self.binding_map = {binding["compositionId"]: binding for binding in self.bindings}
        self.log = log
        self.cache = OrderedDict()
        self.stdout_buffer = bytearray()
        self.uploaded_frames = 0
        self.browser_renderer = ""
        self.browser_vendor = ""
        self.browser_features = {}
        self.request_id = 0
        self.process = None
        self.server = None
        self.server_thread = None
        self.profile = None
        self.stderr_tail = []
        self.stderr_thread = None
        self.closed = False
        self.cp = cuda()
        self.cuda_device_count = int(self.cp.cuda.runtime.getDeviceCount())
        if self.cuda_device_count != 1:
            raise RuntimeError(
                "HyperFrames requires exactly one CUDA-visible NVIDIA device; "
                f"found {self.cuda_device_count}"
            )
        self.device_id = self.cp.cuda.Device().id
        if self.device_id != 0:
            raise RuntimeError("The sole CUDA-visible NVIDIA device must be selected as device ordinal zero")
        properties = self.cp.cuda.runtime.getDeviceProperties(self.device_id)
        self.cuda_properties = properties
        name = properties.get("name", "")
        if isinstance(name, bytes):
            name = name.decode("utf-8", errors="replace")
        self.device_name = str(name).strip()
        if not self.device_name:
            raise RuntimeError("CUDA did not report an active NVIDIA device")
        self.logged_compositions = set()
        try:
            self.workspace_hash = _workspace_fingerprint(self.workspace)
            self.visible_gpu = _visible_nvidia_device(self.device_name, self.cuda_properties)
            self._start_server()
            self._start_browser()
        except Exception:
            self.close()
            raise

    def _start_server(self):
        index_path = self.workspace / "index.html"
        wrapper_path = Path(__file__).with_name("scene-builder-preview.html")
        if index_path.is_symlink() or not index_path.is_file() or wrapper_path.is_symlink() or not wrapper_path.is_file():
            raise RuntimeError("HyperFrames preview root or packaged capture wrapper is missing or unsafe")
        handler = partial(
            _PreviewHandler,
            workspace=self.workspace,
            bindings=self.binding_map,
            index_source=index_path.read_text(encoding="utf-8-sig"),
            wrapper_source=wrapper_path.read_text(encoding="utf-8"),
        )
        self.server = ThreadingHTTPServer(("127.0.0.1", 0), handler)
        self.server.daemon_threads = True
        port = self.server.server_address[1]
        self.preview_url = f"http://127.0.0.1:{port}/__scene_builder_preview.html"
        self.server_thread = threading.Thread(target=self.server.serve_forever, kwargs={"poll_interval": 0.1}, daemon=True)
        self.server_thread.start()

    def _start_browser(self):
        node = os.environ.get("SCENEBUILDER_NODE") or shutil.which("node")
        entrypoint = os.environ.get("HYPERFRAMES_ENTRYPOINT") or shutil.which("hyperframes")
        if not node or not entrypoint:
            raise RuntimeError("Pinned Node.js and HyperFrames entrypoint are required")
        entrypoint = Path(entrypoint).expanduser().resolve(strict=True)
        browser = _find_browser()
        script = Path(__file__).with_name("preview_capture.mjs")
        if script.is_symlink() or not script.is_file():
            raise RuntimeError("Packaged HyperFrames capture script is missing or unsafe")
        self.profile = Path(tempfile.mkdtemp(prefix="hyperframes-browser-"))
        env = {
            "PATH": os.environ.get("PATH", ""),
            "HOME": os.environ.get("HOME", str(Path.home())),
            "TMPDIR": str(self.profile),
            "PUPPETEER_CACHE_DIR": os.environ.get("PUPPETEER_CACHE_DIR", "/worker/.cache/puppeteer"),
            "PLAYWRIGHT_BROWSERS_PATH": os.environ.get("PLAYWRIGHT_BROWSERS_PATH", "/worker/.cache/ms-playwright"),
            "XDG_CONFIG_HOME": os.environ.get("XDG_CONFIG_HOME", ""),
            "XDG_DATA_HOME": os.environ.get("XDG_DATA_HOME", ""),
            "LANG": os.environ.get("LANG", "C.UTF-8"),
            "LD_LIBRARY_PATH": os.environ.get("LD_LIBRARY_PATH", ""),
            "CUDA_VISIBLE_DEVICES": os.environ.get("CUDA_VISIBLE_DEVICES", ""),
            "NVIDIA_VISIBLE_DEVICES": os.environ.get("NVIDIA_VISIBLE_DEVICES", "all"),
            "NVIDIA_DRIVER_CAPABILITIES": os.environ.get("NVIDIA_DRIVER_CAPABILITIES", "compute,utility,video,graphics"),
            "HYPERFRAMES_ENTRYPOINT": str(entrypoint),
            "HYPERFRAMES_BROWSER_PATH": str(browser),
            "HYPERFRAMES_PREVIEW_URL": self.preview_url,
            "HYPERFRAMES_USER_DATA_DIR": str(self.profile / "profile"),
            "HYPERFRAMES_MAX_PAGES": str(MAX_BROWSER_PAGES),
            "HYPERFRAMES_REQUIRE_GPU": "1",
            "HYPERFRAMES_REQUIRE_NVIDIA": "1",
            "HYPERFRAMES_NO_TELEMETRY": "1",
            "DO_NOT_TRACK": "1",
            "NO_COLOR": "1",
        }
        self.process = subprocess.Popen(
            [node, str(script)], cwd=self.workspace, env=env,
            stdin=subprocess.PIPE, stdout=subprocess.PIPE, stderr=subprocess.PIPE,
            bufsize=0,
            start_new_session=True,
        )
        self.stderr_thread = threading.Thread(target=self._drain_stderr, daemon=True)
        self.stderr_thread.start()
        ready = self._read_message(CAPTURE_TIMEOUT_SECONDS)
        if ready.get("ready") is not True:
            raise RuntimeError("Hardware HyperFrames browser did not become ready: " + str(ready.get("error", self._stderr())))
        if ready.get("protocolVersion") != FRAME_TRANSFER_CONTRACT_VERSION:
            raise RuntimeError("Browser frame protocol version does not match the CUDA worker contract")
        renderer = str(ready.get("gpuRenderer", ""))
        vendor = str(ready.get("gpuVendor", ""))
        features = ready.get("gpuFeatures")
        browser_device = ready.get("gpuDevice")
        if (not isinstance(features, dict) or features.get("gpuCompositing") is not True
                or features.get("webglEnabled") is not True or "nvidia" not in vendor.lower()
                or re.search(r"swiftshader|llvmpipe|softpipe|software rasterizer", renderer, re.I)):
            raise RuntimeError("Browser did not verify NVIDIA hardware compositing and WebGL: " + renderer[:300])
        if not isinstance(browser_device, dict) or ready.get("activeGpuDeviceCount") != 1:
            raise RuntimeError("Browser did not report exactly one active physical GPU with PCI identity")
        try:
            browser_vendor_id = int(browser_device["vendorId"])
            browser_device_id = int(browser_device["deviceId"])
        except (KeyError, TypeError, ValueError):
            raise RuntimeError("Browser active GPU PCI identity is invalid") from None
        if (browser_vendor_id != self.visible_gpu["pciVendorId"]
                or browser_device_id != self.visible_gpu["pciDeviceId"]
                or _normalized(self.device_name) not in _normalized(renderer)):
            raise RuntimeError(
                "Browser, nvidia-smi and CUDA do not identify the same NVIDIA PCI device: "
                f"browser={browser_vendor_id:04x}:{browser_device_id:04x}, "
                f"worker={self.visible_gpu['pciVendorId']:04x}:{self.visible_gpu['pciDeviceId']:04x}"
            )
        self.browser_renderer = renderer
        self.browser_vendor = vendor
        self.browser_features = dict(features)
        self.browser_gpu_device = dict(browser_device)
        self.cache_namespace = hashlib.sha256(json.dumps({
            "workspace": self.workspace_hash, "visible_gpu": self.visible_gpu,
            "node": _command_version([node, "--version"]), "hyperframes": _package_version(entrypoint),
            "browser": _command_version([str(browser), "--version"]), "gpu": renderer,
            "cuda_device": self.device_name, "width": WIDTH, "height": HEIGHT, "fps": FPS,
            "color_space": "srgb-to-bt709", "alpha": "straight", "transfer": "png-host-staging",
        }, sort_keys=True, separators=(",", ":")).encode("utf-8")).hexdigest()
        self.log(
            "HyperFrames browser GPU ready: " + renderer + "; CUDA device: " + self.device_name
            + "; RGBA8 straight-alpha sRGB -> CUDA BT.709 host staging verified; zero-copy is not claimed."
        )

    def _drain_stderr(self):
        try:
            for line in self.process.stderr:
                if isinstance(line, bytes):
                    line = line.decode("utf-8", errors="replace")
                self.stderr_tail.append(line.rstrip()[-1000:])
                if len(self.stderr_tail) > 20:
                    del self.stderr_tail[:-20]
        except (OSError, ValueError):
            pass

    def _stderr(self):
        return "\n".join(self.stderr_tail)[-4000:]

    def _read_stdout(self, count, deadline):
        if count < 0 or count > MAX_FRAME_BYTES:
            raise RuntimeError("HyperFrames browser response exceeded the bounded frame contract")
        while len(self.stdout_buffer) < count:
            remaining = deadline - time.monotonic()
            if remaining <= 0:
                raise RuntimeError("Timed out receiving HyperFrames browser frame data: " + self._stderr())
            ready, _, _ = select.select([self.process.stdout], [], [], min(0.25, remaining))
            if not ready:
                if self.process.poll() is not None:
                    raise RuntimeError("HyperFrames browser exited during binary frame transfer: " + self._stderr())
                continue
            chunk = os.read(self.process.stdout.fileno(), min(65536, max(1, count - len(self.stdout_buffer))))
            if not chunk:
                raise RuntimeError("HyperFrames browser closed its binary frame stream: " + self._stderr())
            self.stdout_buffer.extend(chunk)
        result = bytes(self.stdout_buffer[:count])
        del self.stdout_buffer[:count]
        return result

    def _read_stdout_line(self, deadline):
        while True:
            newline = self.stdout_buffer.find(b"\n")
            if newline >= 0:
                if newline > MAX_CAPTURE_LINE:
                    raise RuntimeError("HyperFrames browser response header exceeded its limit")
                line = bytes(self.stdout_buffer[:newline])
                del self.stdout_buffer[:newline + 1]
                return line
            if len(self.stdout_buffer) > MAX_CAPTURE_LINE:
                raise RuntimeError("HyperFrames browser response header exceeded its limit")
            remaining = deadline - time.monotonic()
            if remaining <= 0:
                raise RuntimeError("Timed out waiting for HyperFrames browser response: " + self._stderr())
            ready, _, _ = select.select([self.process.stdout], [], [], min(0.25, remaining))
            if not ready:
                if self.process.poll() is not None:
                    raise RuntimeError("HyperFrames browser exited before completing a response: " + self._stderr())
                continue
            chunk = os.read(self.process.stdout.fileno(), 65536)
            if not chunk:
                raise RuntimeError("HyperFrames browser closed its response stream: " + self._stderr())
            self.stdout_buffer.extend(chunk)

    def _read_message(self, timeout):
        deadline = time.monotonic() + timeout
        line = self._read_stdout_line(deadline)
        try:
            reply = json.loads(line.decode("utf-8"))
        except (UnicodeDecodeError, ValueError, TypeError):
            raise RuntimeError("HyperFrames browser returned invalid JSON") from None
        if not isinstance(reply, dict):
            raise RuntimeError("HyperFrames browser returned an invalid message shape")
        frame_bytes = reply.get("pngBytes")
        if frame_bytes is not None:
            if type(frame_bytes) is not int or not 33 <= frame_bytes <= MAX_FRAME_BYTES:
                raise RuntimeError("HyperFrames browser PNG payload exceeds the bounded frame contract")
            reply["_png"] = self._read_stdout(frame_bytes, deadline)
            if self._read_stdout(1, deadline) != b"\n":
                raise RuntimeError("HyperFrames browser binary frame terminator is invalid")
        return reply

    def _request(self, payload):
        if self.process is None or self.process.poll() is not None:
            raise RuntimeError("HyperFrames browser capture process is no longer running")
        self.request_id += 1
        payload = dict(payload, id=self.request_id)
        try:
            self.process.stdin.write(json.dumps(payload, separators=(",", ":"), allow_nan=False).encode("utf-8") + b"\n")
            self.process.stdin.flush()
        except (BrokenPipeError, OSError, ValueError):
            raise RuntimeError("Could not send a frame request to HyperFrames browser: " + self._stderr()) from None
        reply = self._read_message(CAPTURE_TIMEOUT_SECONDS)
        if reply.get("id") != self.request_id or reply.get("ok") is not True:
            raise RuntimeError("HyperFrames frame capture failed: " + str(reply.get("error", "stale response"))[:1000])
        return reply

    def _capture_texture(self, binding, source_time, source_frame):
        transform = {
            "scale": binding["scale"],
            "stretchX": binding["stretchX"], "stretchY": binding["stretchY"],
            "offsetX": binding["offsetX"], "offsetY": binding["offsetY"],
            "rotation": binding["rotation"], "opacity": binding["opacity"],
            "flipH": binding["flipH"], "flipV": binding["flipV"],
        }
        transform_key = tuple((key, transform[key]) for key in sorted(transform))
        key = (self.cache_namespace, binding["compositionId"], source_frame, transform_key, self.device_id)
        cached = self.cache.pop(key, None)
        if cached is not None:
            self.cache[key] = cached
            return cached
        reply = self._request({
            "cmd": "frame", "compositionId": binding["compositionId"],
            "timeSeconds": source_time, "frameIndex": source_frame, "frameRate": FPS,
            "width": WIDTH, "height": HEIGHT, "transform": transform,
        })
        if (reply.get("protocolVersion") != FRAME_TRANSFER_CONTRACT_VERSION
                or reply.get("compositionId") != binding["compositionId"]
                or reply.get("frameIndex") != source_frame or reply.get("frameRate") != FPS
                or reply.get("timeSeconds") != source_time
                or reply.get("width") != WIDTH or reply.get("height") != HEIGHT
                or reply.get("format") != "png" or reply.get("bitDepth") != 8 or reply.get("colorType") != 6
                or reply.get("alphaMode") != "straight" or reply.get("colorSpace") != "srgb"
                or reply.get("transferMode") != "png-host-staging"):
            raise RuntimeError("HyperFrames frame metadata violates the RGBA8 transfer contract")
        renderer = str(reply.get("webglRenderer", ""))
        if ("nvidia" not in str(reply.get("webglVendor", "")).lower()
                or _normalized(self.device_name) not in _normalized(renderer)):
            raise RuntimeError("Captured frame renderer no longer matches the CUDA device")
        png = reply.pop("_png", None)
        if (not isinstance(png, bytes) or reply.get("pngBytes") != len(png)
                or not isinstance(reply.get("pngSha256"), str)
                or hashlib.sha256(png).hexdigest() != reply.get("pngSha256")):
            raise RuntimeError("HyperFrames binary PNG payload failed its length or SHA-256 contract")
        if len(png) > MAX_FRAME_BYTES or len(png) < 26 or png[:8] != b"\x89PNG\r\n\x1a\n" or png[12:16] != b"IHDR":
            raise RuntimeError("HyperFrames frame is not a valid bounded PNG")
        if (int.from_bytes(png[16:20], "big"), int.from_bytes(png[20:24], "big"), png[24], png[25]) != (WIDTH, HEIGHT, 8, 6):
            raise RuntimeError("HyperFrames frame must be 1920x1080 RGBA8 with straight alpha")
        try:
            import numpy as np
            from PIL import Image
            with Image.open(io.BytesIO(png)) as image:
                if image.format != "PNG" or image.mode != "RGBA" or image.size != (WIDTH, HEIGHT):
                    raise RuntimeError("Decoded frame lost its RGBA8 alpha contract")
                host_rgba = np.asarray(image, dtype=np.uint8)
                if not host_rgba.flags.c_contiguous:
                    host_rgba = np.ascontiguousarray(host_rgba)
        except (OSError, ValueError) as error:
            raise RuntimeError("Could not decode verified HyperFrames PNG: " + str(error)) from error
        if self.cp.cuda.Device().id != self.device_id:
            raise RuntimeError("CUDA current device changed during HyperFrames frame transfer")
        device_u8 = self.cp.asarray(host_rgba)
        if device_u8.device.id != self.device_id or not device_u8.data.ptr:
            raise RuntimeError("Captured RGBA frame was not transferred into the verified CUDA device")
        texture = self.cp.empty((HEIGHT, WIDTH, 4), dtype=self.cp.float32)
        pixel_count = WIDTH * HEIGHT
        block_size = 256
        _rgba8_srgb_to_bt709_kernel()(
            ((pixel_count + block_size - 1) // block_size,),
            (block_size,),
            (device_u8, texture, self.cp.int64(pixel_count)),
        )
        self.cp.cuda.get_current_stream().synchronize()
        if texture.device.id != self.device_id or not texture.data.ptr:
            raise RuntimeError("CUDA color conversion did not produce a device-resident RGBA surface")
        self.uploaded_frames += 1
        del device_u8, host_rgba
        texture = rgba(texture)
        self.cache[key] = texture
        while len(self.cache) > MAX_CACHED_FRAMES:
            self.cache.popitem(last=False)
        return texture

    def composite_track(self, lower_layers, frame_index, track_rank, background):
        if type(frame_index) is not int or frame_index < 0 or type(track_rank) is not int:
            raise RuntimeError("HyperFrames composition requires valid native frame and track ranks")
        overlays = []
        for binding in self.bindings:
            if (binding["targetTrackRank"] != track_rank or binding["opacity"] <= 0
                    or not binding["timelineStartFrame"] <= frame_index < binding["timelineEndFrame"]):
                continue
            composition_id = binding["compositionId"]
            if composition_id not in self.logged_compositions:
                self.logged_compositions.add(composition_id)
                self.log("HyperFrames composition capture started: " + composition_id)
            source_time = binding["sourceOffset"] + (
                (frame_index - binding["timelineStartFrame"]) / FPS
            ) * binding["speed"]
            source_frame = math.floor(source_time * FPS + 0.5)
            source_frame = min(max(0, source_frame), max(0, math.ceil(binding["compositionDuration"] * FPS) - 1))
            source_time = source_frame / FPS
            overlays.append(Layer(
                self._capture_texture(binding, source_time, source_frame),
                blend=binding["blend"],
            ))
        if not overlays:
            return lower_layers
        canvas = composite([*lower_layers, *overlays], width=WIDTH, height=HEIGHT, background=background)
        return [Layer(canvas)]

    def composite_frame(self, canvas, frame_index):
        layers = [Layer(canvas)]
        for track_rank in self.target_track_ranks:
            layers = self.composite_track(layers, frame_index, track_rank, (0.0, 0.0, 0.0, 1.0))
        return layers[0].texture

    def report(self):
        return {
            "hyperframes_compositions": len(self.bindings),
            "hyperframes_frames": sum(
                item["timelineEndFrame"] - item["timelineStartFrame"] for item in self.bindings
            ),
            "hyperframes_transfer_contract_version": FRAME_TRANSFER_CONTRACT_VERSION,
            "hyperframes_frame_transport": "browser-gpu-png-host-staging-cuda-h2d",
            "hyperframes_frame_transfer_verified": self.uploaded_frames > 0,
            "hyperframes_zero_copy": False,
            "hyperframes_frames_uploaded": self.uploaded_frames,
            "hyperframes_compositor": "existing-cupy-cuda-rgba-blend",
            "hyperframes_blend_modes": sorted({item["blend"] for item in self.bindings}),
            "hyperframes_target_tracks": [
                {"trackId": track_id, "rank": track_rank}
                for track_rank in self.target_track_ranks
                for track_id in sorted({
                    item["targetTrackId"] for item in self.bindings
                    if item["targetTrackRank"] == track_rank
                })
            ],
            "hyperframes_encoder": "nvenc-h264-final-only",
            "hyperframes_intermediate_video_encodes": 0,
            "hyperframes_final_video_encodes": 1,
            "hyperframes_browser_gpu": "nvidia-hardware-required",
            "hyperframes_browser_gpu_renderer": self.browser_renderer,
            "hyperframes_browser_gpu_vendor": self.browser_vendor,
            "hyperframes_browser_gpu_features": self.browser_features,
            "hyperframes_browser_gpu_device": self.browser_gpu_device,
            "hyperframes_visible_nvidia_gpu": self.visible_gpu,
            "hyperframes_cuda_device": self.device_name,
            "hyperframes_cuda_device_ordinal": self.device_id,
            "hyperframes_cuda_visible_device_count": self.cuda_device_count,
        }

    def close(self):
        if self.closed:
            return
        self.closed = True
        if self.process is not None:
            if self.process.poll() is None:
                try:
                    self.process.stdin.write(b'{"cmd":"stop"}\n')
                    self.process.stdin.flush()
                except (BrokenPipeError, OSError, ValueError):
                    pass
            try:
                self.process.wait(timeout=10)
            except subprocess.TimeoutExpired:
                _terminate(self.process)
            for stream in (self.process.stdin, self.process.stdout, self.process.stderr):
                if stream is not None:
                    try:
                        stream.close()
                    except OSError:
                        pass
        if self.stderr_thread is not None:
            self.stderr_thread.join(timeout=1)
        if self.server is not None:
            self.server.shutdown()
            self.server.server_close()
        if self.server_thread is not None:
            self.server_thread.join(timeout=2)
        if self.profile is not None:
            shutil.rmtree(self.profile, ignore_errors=True)
        self.cache.clear()


def write_inline_receipt(project: Path, output: Path, report: dict):
    output = Path(output)
    if not output.is_file() or output.is_symlink():
        raise RuntimeError("Cannot receipt an invalid inline HyperFrames output")
    digest = hashlib.sha256()
    with output.open("rb") as stream:
        for block in iter(lambda: stream.read(1024 * 1024), b""):
            digest.update(block)
    receipt = output.parent / ".hyperframes-inline.json"
    if receipt.is_symlink():
        raise RuntimeError("Inline HyperFrames receipt path must not be a symlink")
    temporary = receipt.with_suffix(".tmp")
    document = {
        "schemaVersion": 1,
        "mode": "inline-cuda-before-nvenc",
        "project": str(Path(project).resolve()),
        "output": output.name,
        "size": output.stat().st_size,
        "sha256": digest.hexdigest(),
        "report": report,
    }
    temporary.write_text(json.dumps(document, sort_keys=True), encoding="utf-8")
    os.replace(temporary, receipt)


def render_and_composite(project: Path, candidate: Path, attempt_dir: Path, *, status=None, cancel=None):
    """Compatibility verifier: inline CUDA composition is already in the NVENC output."""
    if cancel is not None and cancel.is_set():
        raise HyperFramesCancelled("HyperFrames render cancelled; source bundle retained")
    candidate = Path(candidate)
    attempt_dir = Path(attempt_dir)
    receipt = attempt_dir / ".hyperframes-inline.json"
    if receipt.is_symlink() or not receipt.is_file():
        raise RuntimeError("Native CUDA render did not produce its inline HyperFrames receipt; refusing a second encode")
    document = json.loads(receipt.read_text(encoding="utf-8"))
    if (document.get("schemaVersion") != 1 or document.get("mode") != "inline-cuda-before-nvenc"
            or document.get("project") != str(Path(project).resolve())
            or document.get("output") != candidate.name
            or candidate.parent.resolve() != attempt_dir.resolve()
            or not candidate.is_file() or candidate.is_symlink()):
        raise RuntimeError("Inline HyperFrames receipt does not match the current render attempt")
    digest = hashlib.sha256()
    with candidate.open("rb") as stream:
        for block in iter(lambda: stream.read(1024 * 1024), b""):
            digest.update(block)
    if document.get("size") != candidate.stat().st_size or document.get("sha256") != digest.hexdigest():
        raise RuntimeError("Inline HyperFrames output receipt checksum mismatch")
    report = document.get("report")
    if (not isinstance(report, dict)
            or report.get("hyperframes_transfer_contract_version") != FRAME_TRANSFER_CONTRACT_VERSION
            or report.get("hyperframes_frame_transfer_verified") is not True
            or report.get("hyperframes_intermediate_video_encodes") != 0
            or report.get("hyperframes_final_video_encodes") != 1):
        raise RuntimeError("Inline HyperFrames receipt is missing the verified CUDA-transfer/single-NVENC contract")
    _status(
        status,
        hyperframes_state="rendered",
        hyperframes_compositions_completed=report.get("hyperframes_compositions", 0),
        hyperframes_compositions_total=report.get("hyperframes_compositions", 0),
        hyperframes_intermediate_video_encodes=0,
        hyperframes_final_video_encodes=1,
        hyperframes_transfer_contract_version=report.get("hyperframes_transfer_contract_version"),
        hyperframes_frame_transfer_verified=True,
        hyperframes_frame_transport=report.get("hyperframes_frame_transport"),
        hyperframes_zero_copy=report.get("hyperframes_zero_copy"),
        hyperframes_frames_uploaded=report.get("hyperframes_frames_uploaded"),
        hyperframes_blend_modes=report.get("hyperframes_blend_modes"),
        hyperframes_target_tracks=report.get("hyperframes_target_tracks"),
        hyperframes_browser_gpu_renderer=report.get("hyperframes_browser_gpu_renderer"),
        hyperframes_browser_gpu_vendor=report.get("hyperframes_browser_gpu_vendor"),
        hyperframes_visible_nvidia_gpu=report.get("hyperframes_visible_nvidia_gpu"),
        hyperframes_cuda_device=report.get("hyperframes_cuda_device"),
        hyperframes_message="HyperFrames overlays were composited in CUDA before the final NVENC encode; no second encode.",
    )
    return candidate, report
