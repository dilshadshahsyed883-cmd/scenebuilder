"""CUDA/NVENC-only HTTP worker for native Concat Stage 1 project bundles.

Retired: native concat-cli/Vulkan/wgpu renderer and CPU Vulkan fallback.
Reuse existing authenticated uploads, job state and verified VPS delivery.
Unsupported edits fail closed; retained source bundles are never removed.
"""
from __future__ import annotations

import csv
import hashlib
import hmac
import io
import json
import math
import os
import re
import shutil
import signal
import socket
import subprocess
import sys
import tempfile
import threading
import time
import urllib.parse
import urllib.request
from concurrent.futures import ThreadPoolExecutor
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer
from pathlib import Path

from cloud_render.scenebuilder.hybrid.contract import (
    BUNDLE_VERSION, HYBRID_MODE, RENDER_MODES, WORKER_API_VERSION,
    RENDER_CONTRACT_ID, RENDER_CONTRACT_VERSION, COMPOUND_PARENT_VERSION,
    COMPOUND_PARENT_TRANSITION_VERSION, MASK_RENDER_VERSION,
)
from cloud_render.scenebuilder.project_bundle import restore, MAX_PROJECT_MANIFEST_BYTES
from cloud_render.scenebuilder.hybrid.naming import read_project_names, content_disposition, mp4_name
from cloud_render.scenebuilder.gpu.resumable import ResumableUpload, UploadError
from cloud_render.scenebuilder.gpu.caption_jobs import (CaptionEngine, CaptionCancelled,
    FasterWhisperCuda, GpuSpeechUnavailable, read_document, atomic_json, resolve_request)
from cloud_render.scenebuilder.gpu.hyperframes_remote import HyperFramesCancelled, render_and_composite

IDS = re.compile(r"^[A-Za-z0-9_-]{1,80}$")
DIGESTS = re.compile(r"^[a-f0-9]{64}$")
CHUNK = 8 * 1024 * 1024
MAX_BUNDLE = 4 * 1024 * 1024 * 1024
MAX_QUEUE = 20
MP4_SIGNATURE = b"ftyp"


class DirectReceiver(urllib.request.HTTPRedirectHandler):
    """VPS ingest must respond at the configured authenticated origin."""

    def redirect_request(self, req, fp, code, msg, headers, newurl):
        raise RuntimeError("VPS ingest redirected instead of verifying the upload")


class WorkerError(Exception):
    def __init__(self, status: int, message: str):
        super().__init__(message)
        self.status = status


def digest_file(path: Path) -> str:
    h = hashlib.sha256()
    with path.open("rb") as stream:
        for piece in iter(lambda: stream.read(CHUNK), b""):
            h.update(piece)
    return h.hexdigest()


def check_id(job: str) -> str:
    if not IDS.fullmatch(job):
        raise WorkerError(400, "Invalid job ID")
    return job



def concat_stage1_plan(project: Path) -> Path:
    """Strict adapter for v0.2.8 Concat cuts+one narration track.

    Read the *restored* native concat.json; never mutate its original semantics.
    Reject unsupported effects, gaps, overlays or audio processing, rather than
    render something that differs from what the Windows editor shows.
    """
    root = project.resolve(strict=True)
    docpath = next((root / n for n in ("concat.json", "wolfcut.json")
                    if (root / n).is_file()), None)
    if not docpath:
        raise ValueError("CUDA Stage 1: Concat project manifest missing")
    document = json.loads(docpath.read_text(encoding="utf-8-sig"))
    if not isinstance(document, dict) or document.get("version", 1) != 1:
        raise ValueError("CUDA Stage 1: unsupported Concat project version")
    timelines = document.get("timelines")
    if isinstance(timelines, list) and timelines:
        active = document.get("activeTimelineId")
        matches = [x for x in timelines if isinstance(x, dict) and x.get("id") == active]
        timeline = matches[0] if len(matches) == 1 else timelines[0]
    else:
        timeline = document
    if not isinstance(timeline, dict):
        raise ValueError("CUDA Stage 1: invalid timeline")
    if timeline.get("concatCompoundStylesV1"):
        raise ValueError("CUDA Stage 1: styled compounds require cuda-hybrid-v1; refusing flattened output")
    video = timeline.get("video") or document.get("video") or {}
    if (not isinstance(video, dict) or video.get("width") != 1920 or
        video.get("height") != 1080 or video.get("rateNum") != 30 or
        video.get("rateDen") != 1 or video.get("colorSpace", "sdr") != "sdr"):
        raise ValueError("CUDA Stage 1 requires 1080p30 SDR Concat timeline")
    if (timeline.get("background") or {}).get("kind", "none") != "none":
        raise ValueError("CUDA Stage 1: timeline background effect unsupported")
    tracks = timeline.get("tracks")
    clips = timeline.get("clips")
    media = document.get("media")
    if not all(isinstance(x, list) for x in (tracks, clips, media)):
        raise ValueError("CUDA Stage 1: incomplete Concat document")
    track_map = {t["id"]: t for t in tracks if isinstance(t, dict) and isinstance(t.get("id"), str)}
    media_map = {m["id"]: m for m in media if isinstance(m, dict) and isinstance(m.get("id"), str)}
    if not track_map or not media_map or not clips:
        raise ValueError("CUDA Stage 1: timeline has no playable media")

    from math import isfinite
    def number(value, default=0.0):
        if value is None:
            return default
        if type(value) not in (int, float) or not isfinite(value):
            raise ValueError("CUDA Stage 1: invalid clip number")
        return float(value)

    visuals, sound = [], []
    visual_tracks = set()
    for clip in clips:
        if not isinstance(clip, dict):
            raise ValueError("CUDA Stage 1: invalid clip")
        kind = clip.get("kind")
        if kind not in ("image", "video", "audio"):
            raise ValueError("CUDA Stage 1: unsupported title/layer/shape clip")
        track = track_map.get(clip.get("trackId"))
        if track is None:
            raise ValueError("CUDA Stage 1: missing clip track")
        if kind in ("video", "image") and track.get("visible", True) is False:
            raise ValueError("CUDA Stage 1: hidden visual track unsupported")
        if kind == "audio" and (track.get("muted", False) or clip.get("muted", False)):
            raise ValueError("CUDA Stage 1: muted narration unsupported")
        media_item = media_map.get(clip.get("mediaId"))
        if not media_item:
            raise ValueError("CUDA Stage 1: missing media identity")
        path = Path(str(media_item.get("path", ""))).resolve(strict=True)
        if not path.is_relative_to(root) or not path.is_file():
            raise ValueError("CUDA Stage 1: media escapes restored project")
        if media_item.get("placeholder"):
            raise ValueError("CUDA Stage 1: unfilled placeholder")
        if kind == "video" and media_item.get("hasAudio") and clip.get("muted") is not True:
            raise ValueError("CUDA Stage 1: mute embedded video audio before using one narration track")

        # Features not represented by simple_timeline_v1 are hard rejected.
        for key in ("keys", "filters", "videoEffects", "speedCurve",
                    "transitionIn", "crop", "cutout", "mask", "stabilize",
                    "enhanced", "text", "shape", "background", "flipH", "flipV",
                    "canvasViewportV1", "transitionOut"):
            if clip.get(key):
                raise ValueError(f"CUDA Stage 1: unsupported Concat feature {key}")
        for key, default in (("speed", 1), ("scale", 1), ("stretchX", 1),
                             ("stretchY", 1), ("opacity", 1), ("volume", 1),
                             ("offsetX", 0), ("offsetY", 0),
                             ("rotation", 0), ("fadeIn", 0), ("fadeOut", 0)):
            if abs(number(clip.get(key), default) - default) > 1e-7:
                raise ValueError(f"CUDA Stage 1: unsupported Concat adjustment {key}")
        if clip.get("blend") not in (None, "", "normal"):
            raise ValueError("CUDA Stage 1: blend mode unsupported")
        start = number(clip.get("start"))
        duration = number(clip.get("duration"))
        source_start = number(clip.get("sourceStart"))
        if start < 0 or duration <= 0 or source_start < 0:
            raise ValueError("CUDA Stage 1: invalid clip timing")
        if any(abs(v * 30 - round(v * 30)) > .001 for v in (start, duration, source_start)):
            raise ValueError("CUDA Stage 1: clip timing must align to 30 fps")
        if clip.get("audioStream") not in (None, 0):
            raise ValueError("CUDA Stage 1: alternate audio stream unsupported")
        relative = path.relative_to(root).as_posix()
        if kind in ("image", "video"):
            visual_tracks.add(clip.get("trackId"))
            visuals.append((start, {"path": relative, "kind": kind, "duration": duration,
                                    **({"source_start": source_start} if kind == "video" else {})}))
            if kind == "image" and source_start != 0:
                raise ValueError("CUDA Stage 1: image in-point unsupported")
        else:
            if source_start:
                raise ValueError("CUDA Stage 1: narration trim unsupported")
            sound.append((start, duration, relative))
    if len(visual_tracks) != 1 or len(sound) != 1 or len(visuals) > 80:
        raise ValueError("CUDA Stage 1 supports one picture track and one narration clip")
    ordered = sorted(visuals, key=lambda x: x[0])
    expected = 0.0
    for start, clip in ordered:
        if abs(start - expected) > .001:
            raise ValueError("CUDA Stage 1: video gaps/overlaps unsupported")
        expected += clip["duration"]
    if sound[0][0] != 0 or sound[0][1] > expected + 1 / 30 + .001:
        raise ValueError("CUDA Stage 1: one narration clip must start at zero and fit the video")

    spec = {"version": 1, "width": 1920, "height": 1080, "fps": 30,
            "clips": [clip for _, clip in ordered], "voice": sound[0][2]}
    # Generated on the already-restored temporary project, never the PC project.
    output = root / ".gpu-stage1-timeline.json"
    if output.exists() or output.is_symlink():
        raise ValueError("CUDA Stage 1: generated plan path already occupied")
    output.write_text(json.dumps(spec, sort_keys=True), encoding="utf-8")
    return output


class RenderWorker:
    def __init__(self, root: Path, *, token: str,
                 receiver: str = "", receiver_token: str = "", renderer=None,
                 deliver=None, caption_engine=None):
        if len(token) < 32:
            raise RuntimeError("RENDERER_API_TOKEN must have at least 32 characters")
        self.root = root.resolve()
        self.token = token
        self.receiver = receiver.rstrip("/")
        self.receiver_token = receiver_token
        # The optional renderer override is for offline tests only.
        self.renderer = renderer
        self.deliver = deliver or self._deliver
        self.lock = threading.RLock()
        # Two executor slots; the runtime setting controls how many renders start.
        self.pool = ThreadPoolExecutor(max_workers=2, thread_name_prefix="concat-export")
        # Output transfers must never occupy either render executor thread.
        self.delivery_pool = ThreadPoolExecutor(max_workers=1, thread_name_prefix="concat-delivery")
        self.slots = threading.Condition(self.lock)
        self.active_renders = 0
        self.concurrency = 1
        self.concurrency_path = self.root / "render-concurrency.json"
        self.state = self.root / "state"
        self.inputs = self.root / "jobs"
        self.outputs = self.root / "outputs"
        for folder in (self.root, self.state, self.inputs, self.outputs):
            if folder.is_symlink():
                raise RuntimeError("Worker folders must not be symlinks")
            folder.mkdir(parents=True, exist_ok=True)
            folder.chmod(0o700)
        if self.concurrency_path.is_file() and not self.concurrency_path.is_symlink():
            try:
                saved = json.loads(self.concurrency_path.read_text(encoding="utf-8"))
                if type(saved.get("concurrency")) is int and saved["concurrency"] in (1, 2):
                    self.concurrency = saved["concurrency"]
            except (OSError, ValueError, AttributeError):
                pass
        self.spool = ResumableUpload(self)
        self.caption_engine = caption_engine or CaptionEngine(self.root / "caption-cache")
        self.cancellations = {}
        # Do not pretend a stopped or interrupted render succeeded.
        for path in self.state.glob("*.json"):
            if not IDS.fullmatch(path.stem) or path.is_symlink():
                continue
            try:
                item = json.loads(path.read_text())
                if item.get("state") in ("queued", "running", "delivering", "cancellation_requested"):
                    recovered = "delivery_failed" if item["state"] == "delivering" and item.get("output_sha256") else "failed"
                    self._save(path.stem, {**item, "state": recovered,
                        "error": "Interrupted by worker restart; source bundle retained"})
            except (OSError, ValueError):
                continue

    def shutdown(self, *, cancel_active=False):
        # Normal callers may use shutdown as a join after queued work. The
        # service's process-exit path opts into cancellation explicitly.
        if cancel_active:
            with self.lock:
                for cancel in self.cancellations.values():
                    cancel.set()
        self.pool.shutdown(wait=True)
        self.delivery_pool.shutdown(wait=True)

    @staticmethod
    def _stop_renderer_process(process):
        """Stop one renderer process group, allowing graceful cleanup first."""
        if process.poll() is not None:
            return
        if os.name == "nt":
            try:
                process.send_signal(getattr(signal, "CTRL_BREAK_EVENT", signal.SIGTERM))
            except OSError:
                try:
                    process.terminate()
                except OSError:
                    pass
            try:
                process.wait(timeout=5)
            except subprocess.TimeoutExpired:
                process.kill()
                process.wait(timeout=5)
            return

        # Renderers run in their own session. SIGINT gives Python a chance to
        # execute finally blocks (including HyperFramesCapture.close); only
        # escalate when the process does not cooperate.
        for signum, grace in ((signal.SIGINT, 15), (signal.SIGTERM, 3), (signal.SIGKILL, 5)):
            try:
                os.killpg(process.pid, signum)
            except ProcessLookupError:
                break
            try:
                process.wait(timeout=grace)
                break
            except subprocess.TimeoutExpired:
                continue
        if process.poll() is None:
            try:
                os.killpg(process.pid, signal.SIGKILL)
            except ProcessLookupError:
                pass
            process.wait(timeout=5)
        else:
            # Remove surviving descendants that inherited the renderer group.
            try:
                os.killpg(process.pid, 0)
            except ProcessLookupError:
                pass
            else:
                try:
                    os.killpg(process.pid, signal.SIGKILL)
                except ProcessLookupError:
                    pass

    def _run_cancellable(self, call, *, cancel=None, timeout, stdout=None,
                         stderr=None, env=None, capture_output=False):
        """Run a renderer with bounded timeout and prompt process-tree cancellation."""
        if cancel is not None and cancel.is_set():
            raise CaptionCancelled("GPU render cancelled before renderer startup; source bundle retained")
        kwargs = {"env": env}
        if os.name != "nt":
            kwargs["start_new_session"] = True
        else:
            kwargs["creationflags"] = getattr(subprocess, "CREATE_NEW_PROCESS_GROUP", 0)
        if capture_output:
            kwargs.update(stdout=subprocess.PIPE, stderr=subprocess.PIPE, text=True)
        else:
            kwargs.update(stdout=stdout, stderr=stderr)
        process = subprocess.Popen(call, **kwargs)
        deadline = time.monotonic() + timeout
        try:
            while True:
                if cancel is not None and cancel.is_set():
                    self._stop_renderer_process(process)
                    if capture_output:
                        process.communicate()
                    raise CaptionCancelled("GPU render cancelled; source bundle retained")
                remaining = deadline - time.monotonic()
                if remaining <= 0:
                    self._stop_renderer_process(process)
                    captured = process.communicate() if capture_output else (None, None)
                    raise subprocess.TimeoutExpired(
                        call, timeout, output=captured[0], stderr=captured[1]
                    )
                try:
                    if capture_output:
                        out, err = process.communicate(timeout=min(0.25, remaining))
                        return subprocess.CompletedProcess(call, process.returncode, out, err)
                    returncode = process.wait(timeout=min(0.25, remaining))
                    return subprocess.CompletedProcess(call, returncode)
                except subprocess.TimeoutExpired:
                    continue
        except BaseException:
            if process.poll() is None:
                self._stop_renderer_process(process)
            raise

    @staticmethod
    def hardware_metrics() -> dict:
        """Read only the local GPU; unavailable readings are omitted."""
        fields = ("gpu_utilization_percent", "vram_used_mb", "vram_total_mb",
                  "gpu_temperature_c", "encoder_utilization_percent")
        try:
            result = subprocess.run(
                ["nvidia-smi", "--query-gpu=name,utilization.gpu,memory.used,memory.total,temperature.gpu,utilization.encoder",
                 "--format=csv,noheader,nounits"],
                capture_output=True, text=True, timeout=3, check=True)
            rows = list(csv.reader(result.stdout.splitlines()))
            if len(rows) != 1 or len(rows[0]) != 6:
                return {}
            name, *values = (value.strip() for value in rows[0])
            metrics = {}
            if name and len(name) <= 120 and name.isprintable() and name != "N/A":
                metrics["gpu_model"] = name
            for key, raw in zip(fields, values):
                try:
                    value = float(raw)
                except ValueError:
                    continue
                limit = 100 if key.endswith("_percent") else 200 if key == "gpu_temperature_c" else 1e9
                if math.isfinite(value) and 0 <= value <= limit:
                    metrics[key] = value
            return metrics
        except (OSError, subprocess.SubprocessError, ValueError, csv.Error):
            return {}

    def concurrency_status(self) -> dict:
        with self.slots:
            states = [self._read_state(path) for path in self.state.glob("*.json")
                      if IDS.fullmatch(path.stem)]
            return {"concurrency": self.concurrency, "max_concurrency": 2,
                    "active_renders": self.active_renders,
                    "pipeline_version": 1,
                    "hardware_metrics_version": 1,
                    "source_sha": os.environ.get("CONCAT_SOURCE_SHA", "unknown"),
                    "active_jobs": max(self.active_renders, sum(state in
                        ("queued", "running", "delivering", "cancellation_requested") for state in states)),
                    "queued_renders": states.count("queued"),
                    "delivering": states.count("delivering")}

    def set_concurrency(self, value: int) -> dict:
        if type(value) is not int or value not in (1, 2):
            raise WorkerError(400, "Render concurrency must be exactly 1 or 2")
        with self.slots:
            temp = self.concurrency_path.with_suffix(".tmp")
            temp.write_text(json.dumps({"concurrency": value}), encoding="utf-8")
            os.replace(temp, self.concurrency_path)
            self.concurrency = value
            self.slots.notify_all()
            return self.concurrency_status()

    def _path(self, job: str) -> Path:
        return self.state / (check_id(job) + ".json")

    def _save(self, job: str, record: dict):
        path = self._path(job)
        temp = path.with_suffix(".tmp")
        temp.write_text(json.dumps(record, sort_keys=True), encoding="utf-8")
        os.replace(temp, path)

    def status(self, job: str) -> dict:
        path = self._path(job)
        if not path.is_file() or path.is_symlink():
            raise WorkerError(404, "Unknown job")
        try:
            return json.loads(path.read_text(encoding="utf-8"))
        except (OSError, ValueError):
            raise WorkerError(500, "Corrupted job state") from None

    def _change(self, job: str, **fields):
        with self.lock:
            item = self.status(job)
            item.update(fields)
            self._save(job, item)

    def ready(self) -> bool:
        # Actual NVIDIA hardware capability is verified during the render.
        # The worker image also pins the HyperFrames CLI for bound overlays.
        return bool(
            shutil.which("ffmpeg") and shutil.which("ffprobe")
            and shutil.which("hyperframes") and shutil.which("node")
            and self.state.is_dir()
        )

    def accept(self, job: str, stream, length: int, checksum: str,
               render_mode: str = "cuda-stage1") -> dict:
        job = check_id(job)
        if render_mode not in RENDER_MODES:
            raise WorkerError(400, "Native Vulkan engine retired; use cuda-stage1 or cuda-hybrid-v1")
        if not 0 < length <= MAX_BUNDLE or not DIGESTS.fullmatch(checksum):
            raise WorkerError(400, "Invalid bundle size or SHA256")
        with self.lock:
            if self._path(job).exists() or (self.inputs / job).exists():
                raise WorkerError(409, "Job ID already exists")
            busy = sum(1 for path in self.state.glob("*.json")
                       if self._read_state(path) in ("queued", "running", "delivering", "cancellation_requested"))
            if busy >= MAX_QUEUE:
                raise WorkerError(429, "Worker queue is full")
            directory = self.inputs / job
            directory.mkdir(mode=0o700)
            target = directory / "project.zip"
            try:
                h = hashlib.sha256()
                remaining = length
                with target.open("xb") as output:
                    while remaining:
                        part = stream.read(min(CHUNK, remaining))
                        if not part:
                            raise WorkerError(400, "Incomplete project upload")
                        output.write(part)
                        h.update(part)
                        remaining -= len(part)
                    output.flush()
                    os.fsync(output.fileno())
                if not hmac.compare_digest(h.hexdigest(), checksum):
                    raise WorkerError(422, "Bundle SHA256 mismatch")
                self._save(job, {"job": job, "state": "queued", "size": length,
                                 "sha256": checksum, "created": int(time.time()), "error": "",
                                 "render_mode": render_mode})
            except BaseException:
                shutil.rmtree(directory)
                raise
            self.pool.submit(self._process, job)
            return self.status(job)

    @staticmethod
    def _read_state(path: Path) -> str:
        try:
            return json.loads(path.read_text()).get("state", "")
        except (OSError, ValueError):
            return ""

    @staticmethod
    def _performance_metrics(report, elapsed):
        """Persist actual rendering time without including upload or VPS delivery.

        Frame count and video seconds come from the renderer's verified output
        report. Older/mocked renderers without a report keep elapsed time only.
        """
        elapsed = max(float(elapsed), 0.001)
        metrics = {"render_time_seconds": round(elapsed, 3)}
        if not isinstance(report, dict):
            return metrics
        frames = report.get("frames")
        seconds = report.get("seconds", report.get("duration"))
        if (type(frames) is not int or frames <= 0 or
                type(seconds) not in (int, float) or
                not math.isfinite(seconds) or seconds <= 0):
            return metrics
        return {
            **metrics,
            "rendered_frames": frames,
            "video_duration_seconds": round(seconds, 3),
            "average_fps": round(frames / elapsed, 2),
            "speed_multiplier": round(seconds / elapsed, 2),
        }

    def cancel(self, job):
        # Serialize cancellation with publishing a completed result. Otherwise
        # a late request can overwrite rendered/captions_ready after the worker
        # has already committed success, leaving a permanently pending cancel.
        with self.lock:
            item = self.status(job)
            if item["state"] in ("rendered", "delivering", "delivered", "delivery_failed", "failed", "cancelled", "captions_ready"):
                return item
            self.cancellations.setdefault(job, threading.Event()).set()
            self._change(job, state="cancellation_requested")
            return self.status(job)

    def retry(self, job, *, render=False):
        with self.lock:
            item = self.status(job)
            allowed = ("captions_ready",) if render else ("failed", "cancelled", "waiting_for_gpu")
            if item["state"] not in allowed:
                raise WorkerError(409, "Job is not ready for this operation")
            busy = sum(1 for path in self.state.glob("*.json")
                       if self._read_state(path) in ("queued", "running", "delivering", "cancellation_requested"))
            if busy >= MAX_QUEUE:
                raise WorkerError(429, "Worker queue is full")
            if render:
                path, document = read_document(self.inputs/job/"project")
                request = resolve_request(document)
                if request is None:
                    raise WorkerError(409, "Project has no active GPU caption generation request")
                document["gpuCaptionRequest"] = {**request, "renderAfter": True}
                atomic_json(path, document)
            self.cancellations[job] = threading.Event()
            self._change(job, state="queued", error="")
            self.pool.submit(self._process, job, render)
            return self.status(job)

    def caption_artifact(self, job, extension):
        self.status(job)  # validates identity and existence
        if extension not in ("json", "srt", "vtt"):
            raise WorkerError(404, "Unknown caption artifact")
        path = self.outputs/"captions"/check_id(job)/("captions."+extension)
        if not path.is_file() or path.is_symlink():
            raise WorkerError(404, "Caption artifact unavailable")
        return path

    def _process(self, job: str, reuse_project=False):
        # A queued task may occupy a thread, but cannot enter the renderer
        # until a slot is available. Lowering 2 -> 1 never kills an active job.
        with self.slots:
            while self.active_renders >= self.concurrency:
                self.slots.wait()
            self.active_renders += 1
        try:
            self._process_active(job, reuse_project)
        finally:
            with self.slots:
                self.active_renders -= 1
                self.slots.notify_all()

    def _process_active(self, job: str, reuse_project=False):
        directory = self.inputs / job
        output = self.outputs / (job + ".mp4")
        attempt_dir = None
        try:
            self._change(job, state="running", output_size=0, output_sha256="")
            extracted = directory / "project"
            restore_report = {"hyperframes_files": 0, "hyperframes_bindings": 0}
            cancel = self.cancellations.setdefault(job, threading.Event())
            if cancel.is_set():
                raise CaptionCancelled("Job cancelled before processing; source bundle retained")
            mode = self.status(job).get("render_mode", "native")
            if mode not in RENDER_MODES:
                raise RuntimeError("Legacy native Vulkan jobs are retired. Source bundle retained")
            if not reuse_project:
                archive = directory / "project.zip"
                accepted = self.status(job)
                if (archive.is_symlink() or not archive.is_file()
                        or archive.stat().st_size != accepted.get("size")
                        or digest_file(archive) != accepted.get("sha256")):
                    raise ValueError("Retained project ZIP does not match accepted size and SHA256")
                if extracted.exists():
                    if extracted.is_symlink():
                        raise ValueError("Restored project must not be a symlink")
                    shutil.rmtree(extracted)
                restore_report = restore(archive, extracted)
            else:
                bindings_file = extracted / "HyperFrames" / "scene-builder-bindings.json"
                if bindings_file.is_file() and not bindings_file.is_symlink():
                    try:
                        binding_doc = json.loads(bindings_file.read_text(encoding="utf-8"))
                        restore_report["hyperframes_bindings"] = len(binding_doc.get("bindings", []))
                        restore_report["hyperframes_files"] = 1 if restore_report["hyperframes_bindings"] else 0
                    except (OSError, ValueError, TypeError):
                        raise ValueError("Retained HyperFrames binding manifest is invalid") from None
            if restore_report.get("hyperframes_files", 0):
                self._change(
                    job,
                    hyperframes_state="source_packaged",
                    hyperframes_files=restore_report["hyperframes_files"],
                    hyperframes_bindings=restore_report.get("hyperframes_bindings", 0),
                )
            # Friendly names are metadata only; retained ZIP/output paths remain job-ID based.
            self._change(job, **read_project_names(extracted, fallback=job))
            caption_result = self.caption_engine.run(extracted,
                self.outputs/"captions"/job,
                status=lambda **fields: self._change(job, **fields), cancel=cancel)
            if caption_result is not None:
                caption_files = {extension: self.outputs/"captions"/job/("captions."+extension)
                                 for extension in ("json", "srt", "vtt")}
                self._change(job, caption_artifacts={extension: {"size": path.stat().st_size,
                    "sha256": digest_file(path)} for extension, path in caption_files.items()})
                if not caption_result["render_after"]:
                    with self.lock:
                        if cancel.is_set():
                            raise CaptionCancelled("Job cancelled before publishing captions; source bundle retained")
                        self._change(job, state="captions_ready", error="")
                    return
                mode = HYBRID_MODE
                self._change(job, caption_state="rendering")
            if restore_report.get("hyperframes_files", 0) and mode != HYBRID_MODE:
                raise RuntimeError(
                    "Bound HyperFrames overlays require cuda-hybrid-v1; refusing to silently omit graphics from a Stage 1 export."
                )
            if cancel.is_set():
                raise CaptionCancelled("Job cancelled before rendering; source bundle retained")
            # A fresh, private attempt path prevents a failed retry from
            # publishing a stale MP4 left by an earlier render.
            attempt_dir = Path(tempfile.mkdtemp(prefix=".render-attempt-", dir=self.outputs))
            candidate = attempt_dir / output.name
            render_started = time.perf_counter()
            if self.renderer is not None:
                report = self.renderer(extracted, candidate)
            elif mode == HYBRID_MODE:
                report = self._hybrid_render(job, extracted, candidate, cancel=cancel)
            else:
                report = self._cuda_render(extracted, candidate, cancel=cancel)
            if cancel.is_set():
                raise CaptionCancelled("Job cancelled during rendering; source bundle retained")
            if restore_report.get("hyperframes_bindings", 0):
                self._change(
                    job,
                    hyperframes_state="capturing_and_compositing",
                    hyperframes_compositions_completed=0,
                    hyperframes_compositions_total=restore_report["hyperframes_bindings"],
                )
                try:
                    composite, hyperframes_report = render_and_composite(
                        extracted,
                        candidate,
                        attempt_dir,
                        status=lambda **fields: self._change(job, **fields),
                        cancel=cancel,
                    )
                except HyperFramesCancelled as exc:
                    self._change(job, hyperframes_state="cancelled")
                    raise CaptionCancelled(str(exc)) from exc
                if composite != candidate:
                    os.replace(composite, candidate)
                report = ({**report, **hyperframes_report}
                          if isinstance(report, dict) else hyperframes_report)
                self._change(
                    job,
                    hyperframes_state="rendered",
                    hyperframes_compositions_completed=restore_report["hyperframes_bindings"],
                    hyperframes_compositions_total=restore_report["hyperframes_bindings"],
                )
            elapsed = time.perf_counter() - render_started
            if cancel.is_set():
                raise CaptionCancelled("Job cancelled during rendering; source bundle retained")
            if not candidate.is_file() or candidate.is_symlink() or candidate.stat().st_size < 12:
                raise RuntimeError("Concat did not produce an MP4 for this render attempt")
            with candidate.open("rb") as handle:
                header = handle.read(12)
            if header[4:8] != MP4_SIGNATURE:
                raise RuntimeError("Concat output MP4 signature invalid")
            checksum = digest_file(candidate)
            with self.lock:
                if cancel.is_set():
                    raise CaptionCancelled("Job cancelled before publishing render; source bundle retained")
                # Publish only the verified current attempt, on the same
                # filesystem. Never expose partial output as a final file.
                os.replace(candidate, output)
                self._change(job, state="delivering" if self.receiver else "rendered", output_size=output.stat().st_size,
                             output_sha256=checksum,
                             **({"caption_state": "rendered"} if caption_result is not None else {}),
                             **self._performance_metrics(report, elapsed))
                if self.receiver:
                    self.delivery_pool.submit(self._retry, job, output, time.monotonic())
        except CaptionCancelled as exc:
            self._change(job, state="cancelled", error=str(exc))
        except GpuSpeechUnavailable as exc:
            self._change(job, state="waiting_for_gpu", caption_state="unsupported_gpu_asr", error=str(exc))
        except Exception as exc:
            # Source bundle and output, if any, remain for diagnosis/retry.
            prior = self.status(job)
            self._change(job, state="delivery_failed" if prior["state"] == "delivering" else "failed",
                         error=(str(exc) or type(exc).__name__)[:500])
        finally:
            if attempt_dir is not None:
                shutil.rmtree(attempt_dir, ignore_errors=True)

    def _hybrid_render(self, job: str, project: Path, output: Path, *, cancel=None):
        job_id = check_id(job)
        error_file = self.state / f"{job_id}.render.error"
        error_file.unlink(missing_ok=True)
        call = [sys.executable, "-m", "cloud_render.scenebuilder.hybrid.render", str(project), str(output),
                "--error-file", str(error_file)]
        # Keep progress on container stderr and the JSON report on stdout.
        log_file = self.state / f"{job_id}.render.log"
        with log_file.open("w", encoding="utf-8") as log:
            outcome = self._run_cancellable(
                call, cancel=cancel, timeout=int(os.getenv("CONCAT_RENDER_TIMEOUT", "7200")),
                stdout=log, stderr=None,
            )
        if outcome.returncode:
            try:
                detail = error_file.read_text(encoding="utf-8").strip()
            except OSError:
                detail = ""
            if detail:
                raise RuntimeError(detail)
            raise RuntimeError(f"CUDA hybrid renderer exited with code {outcome.returncode}. Check the Salad worker logs.")
        report = log_file.read_text(encoding="utf-8").strip()
        if report:
            print(f"GPU job {job}: {report}", flush=True)
            try:
                return json.loads(report)
            except ValueError:
                # A valid MP4 must not be lost solely because old renderers
                # did not return a machine-readable performance summary.
                return None
        return None

    def _cuda_render(self, project: Path, output: Path, *, cancel=None):
        plan = concat_stage1_plan(project)
        # The native Concat FFmpeg shared libraries are intentionally incompatible
        # with system FFmpeg CUDA. Clear ONLY in this subprocess, not globally.
        env = os.environ.copy()
        env.pop("LD_LIBRARY_PATH", None)
        call = ["python3", "-m", "cloud_render.scenebuilder.gpu.simple_timeline_v1",
                str(project), str(plan), str(output)]
        outcome = self._run_cancellable(
            call, cancel=cancel, timeout=int(os.getenv("CONCAT_RENDER_TIMEOUT", "7200")),
            env=env, capture_output=True,
        )
        if outcome.returncode:
            raise RuntimeError("CUDA Stage 1 failed: " + outcome.stderr[-700:])
        try:
            result = json.loads(outcome.stdout)
        except ValueError:
            return None
        # Stage 1 is strictly 30 FPS and verifies the produced MP4.
        duration = result.get("duration") if isinstance(result, dict) else None
        if (type(duration) in (int, float) and math.isfinite(duration)
                and duration > 0):
            return {"frames": round(duration * 30), "seconds": duration}
        return None

    def _deliver(self, job: str, output: Path):
        if not self.receiver.startswith("https://") or not self.receiver_token:
            raise RuntimeError("HTTPS VPS receiver and RENDER_OUTPUT_TOKEN required")
        host = urllib.parse.urlsplit(self.receiver)
        if host.username or host.password or host.query or host.fragment or host.path not in ("", "/"):
            raise RuntimeError("VPS receiver must be an HTTPS origin, not a URL path")
        length = output.stat().st_size
        checksum = digest_file(output)
        base = self.receiver + "/api/cloud-render/ingest/" + job + "/chunk"
        opener = urllib.request.build_opener(DirectReceiver())
        with output.open("rb") as stream:
            for index in range((length + CHUNK - 1) // CHUNK):
                chunk = stream.read(CHUNK)
                url = base + "?" + urllib.parse.urlencode({
                    "index": index, "name": mp4_name(self.status(job).get("output_filename", job)), "size": length, "sha256": checksum})
                request = urllib.request.Request(url, data=chunk, method="POST",
                    headers={"X-Cloud-Render-Token": self.receiver_token,
                             "Content-Type": "application/octet-stream"})
                with opener.open(request, timeout=120) as response:
                    payload = json.load(response)
                if not payload.get("ok"):
                    raise RuntimeError("VPS chunk receiver rejected upload")
                if index == (length + CHUNK - 1) // CHUNK - 1 and payload.get("state") != "ready":
                    raise RuntimeError("VPS did not verify finished MP4")

    def retry_delivery(self, job: str) -> dict:
        with self.lock:
            entry = self.status(job)
            if entry["state"] not in ("rendered", "delivery_failed") or not self.receiver:
                raise WorkerError(409, "Job is not awaiting delivery")
            target = self.outputs / (job + ".mp4")
            if not target.is_file() or target.is_symlink():
                raise WorkerError(409, "Output missing")
            self._change(job, state="delivering", error="")
            self.delivery_pool.submit(self._retry, job, target, time.monotonic())
            return self.status(job)

    def _retry(self, job: str, output: Path, queued_at=None):
        try:
            started = time.monotonic()
            size = output.stat().st_size
            self.deliver(job, output)
            elapsed = max(time.monotonic() - started, 0.001)
            metrics = {"delivery_bytes": size, "delivery_seconds": round(elapsed, 3),
                       "delivery_bytes_per_second": round(size / elapsed, 2)}
            if queued_at is not None:
                metrics["delivery_queue_seconds"] = round(max(0, started - queued_at), 3)
            self._change(job, state="delivered", **metrics)
        except Exception as exc:
            self._change(job, state="delivery_failed", error=str(exc)[:500])
            return
        # Cleanup failure cannot undo an already acknowledged delivery.
        try:
            output.unlink(missing_ok=True)
        except OSError:
            pass
        shutil.rmtree(self.inputs / job, ignore_errors=True)


class SaladDualStackHTTPServer(ThreadingHTTPServer):
    """Listen on IPv6 for Salad Gateway and IPv4 for local/CI clients.

    Salad Gateway forwards requests over IPv6 to the container. Explicitly
    clear IPV6_V6ONLY so the existing IPv4 health checks still work.
    Fail startup instead of silently exposing a broken IPv4-only gateway.
    """
    address_family = socket.AF_INET6

    def server_bind(self):
        self.socket.setsockopt(socket.IPPROTO_IPV6, socket.IPV6_V6ONLY, 0)
        super().server_bind()


class Handler(BaseHTTPRequestHandler):
    server_version = "ConcatGPU/1"
    protocol_version = "HTTP/1.1"

    @property
    def worker(self) -> RenderWorker:
        return self.server.worker

    def _json(self, code: int, data: dict):
        body = json.dumps(data).encode("utf-8")
        self.send_response(code)
        self.send_header("Content-Type", "application/json")
        self.send_header("Content-Length", str(len(body)))
        self.send_header("Cache-Control", "no-store")
        self.send_header("X-Content-Type-Options", "nosniff")
        self.end_headers()
        self.wfile.write(body)

    def _authorize(self):
        expected = "Bearer " + self.worker.token
        actual = self.headers.get("Authorization", "")
        if not hmac.compare_digest(actual, expected):
            raise WorkerError(401, "Bearer token required")

    def _route(self, action: str):
        path = urllib.parse.urlsplit(self.path).path
        if action == "GET" and path == "/health/live":
            return self._json(200, {"ok": True})
        if action == "GET" and path == "/health/ready":
            ok = self.worker.ready()
            return self._json(200 if ok else 503, {"ok": ok, "engine": "cuda-nvenc-stage1", "cuda_stage1": True, "native_vulkan": False})
        self._authorize()
        if action == "GET" and path == "/api/capabilities":
            from cloud_render.scenebuilder.hybrid.fonts import font_capabilities
            return self._json(200, {"api_version": WORKER_API_VERSION,
                                    "bundle_versions": [BUNDLE_VERSION],
                                    "render_modes": list(RENDER_MODES),
                                    "validation_version": 1,
                                    "compound_parent_version": COMPOUND_PARENT_VERSION,
                                     "compound_parent_transition_version": COMPOUND_PARENT_TRANSITION_VERSION,
                                    "mask_render_version": MASK_RENDER_VERSION,
                                    "source_sha": os.environ.get("CONCAT_SOURCE_SHA", "unknown"),
                                    "render_contract": {"id": RENDER_CONTRACT_ID, "version": RENDER_CONTRACT_VERSION},
                                    "gpu_captions": {"request_version": 1, **FasterWhisperCuda.capability()},
                                    "font_compatibility": font_capabilities(),
                                    "max_project_manifest_bytes": MAX_PROJECT_MANIFEST_BYTES})
        if action == "GET" and path == "/api/metrics/hardware":
            return self._json(200, self.worker.hardware_metrics())
        if path == "/api/config/concurrency":
            if action == "GET":
                return self._json(200, self.worker.concurrency_status())
            if action != "POST":
                raise WorkerError(405, "Method not allowed")
            if self.headers.get("Content-Type", "").split(";")[0] != "application/json":
                raise WorkerError(415, "Concurrency setting requires JSON")
            try:
                length = int(self.headers.get("Content-Length", "0"))
            except ValueError:
                raise WorkerError(400, "Invalid concurrency Content-Length") from None
            if not 0 < length <= 100:
                raise WorkerError(400, "Invalid concurrency request")
            try:
                data = json.loads(self.rfile.read(length))
            except (ValueError, UnicodeDecodeError):
                raise WorkerError(400, "Invalid concurrency JSON") from None
            if not isinstance(data, dict) or set(data) != {"concurrency"}:
                raise WorkerError(400, "Concurrency requires exactly one setting")
            return self._json(200, self.worker.set_concurrency(data["concurrency"]))
        if action == "POST" and path == "/api/validate":
            # Read only the manifest, never accept media before validation.
            if self.headers.get("Content-Type", "").split(";")[0] != "application/json":
                raise WorkerError(415, "GPU validation requires JSON")
            try:
                length = int(self.headers.get("Content-Length", "0"))
            except ValueError:
                raise WorkerError(400, "Invalid GPU validation Content-Length") from None
            if length <= 0:
                raise WorkerError(400, "GPU project JSON is empty")
            if length > MAX_PROJECT_MANIFEST_BYTES:
                raise WorkerError(413, f"GPU project JSON is {length} bytes; maximum is {MAX_PROJECT_MANIFEST_BYTES} bytes ({MAX_PROJECT_MANIFEST_BYTES // (1024 * 1024)} MiB)")
            payload = self.rfile.read(length)
            if len(payload) != length:
                raise WorkerError(400, "Incomplete GPU project JSON")
            try:
                manifest = json.loads(payload)
            except (ValueError, UnicodeDecodeError, RecursionError):
                raise WorkerError(400, "Invalid Concat project JSON (syntax, UTF-8 or nesting depth)") from None
            from cloud_render.scenebuilder.hybrid.project import validate_gpu_manifest
            try:
                validate_gpu_manifest(manifest)
            except (ValueError, KeyError, TypeError) as exc:
                return self._json(200, {"ok": False, "errors": [str(exc)]})
            return self._json(200, {"ok": True, "profile": "cuda-hybrid-v1",
                                    "project_bytes": length})

        if action == "GET" and path == "/api/diagnostics/gpu":
            return self._json(200, {"engine": "cuda-nvenc-stage1",
                                    "cuda_stage1": True, "native_vulkan": False,
                                    "ffmpeg_available": bool(shutil.which("ffmpeg")),
                                    "ffprobe_available": bool(shutil.which("ffprobe"))})
        upload = re.fullmatch(
            r"/api/uploads/([A-Za-z0-9_-]{1,80})(?:/chunks/([0-9]{1,4})|/(complete))?", path)
        if upload:
            job, part, complete = upload.groups()
            if action == "GET" and part is None and complete is None:
                return self._json(200, self.worker.spool.status(job))
            if action == "POST" and part is None and complete is None:
                if self.headers.get("Content-Type", "").split(";")[0] != "application/json":
                    raise WorkerError(415, "Start upload must be application/json")
                try:
                    length = int(self.headers.get("Content-Length", "0"))
                except ValueError:
                    raise WorkerError(400, "Invalid Content-Length") from None
                if not 0 < length <= 1024:
                    raise WorkerError(400, "Invalid upload manifest length")
                try:
                    manifest = json.loads(self.rfile.read(length))
                except (ValueError, UnicodeDecodeError):
                    raise WorkerError(400, "Invalid upload manifest JSON") from None
                if not isinstance(manifest, dict):
                    raise WorkerError(400, "Upload manifest must be an object")
                return self._json(200, self.worker.spool.begin(
                    job, manifest.get("size"), manifest.get("sha256"),
                    manifest.get("render_mode", "cuda-stage1")))
            if action == "PUT" and part is not None:
                if self.headers.get("Content-Type", "").split(";")[0] != "application/octet-stream":
                    raise WorkerError(415, "Chunk must be application/octet-stream")
                try:
                    length = int(self.headers.get("Content-Length", "0"))
                except ValueError:
                    raise WorkerError(400, "Invalid Content-Length") from None
                return self._json(200, self.worker.spool.put_chunk(
                    job, int(part), self.rfile, length,
                    self.headers.get("X-Content-SHA256", "")))
            if action == "POST" and complete is not None:
                return self._json(202, self.worker.spool.complete(job))
            raise WorkerError(405, "Method not allowed")
        caption = re.fullmatch(r"/api/jobs/([A-Za-z0-9_-]{1,80})/captions/(json|srt|vtt)", path)
        if action == "GET" and caption:
            job, extension = caption.groups()
            artifact = self.worker.caption_artifact(job, extension)
            self.send_response(200)
            self.send_header("Content-Type", "application/json" if extension == "json" else "text/vtt" if extension == "vtt" else "application/x-subrip")
            self.send_header("Content-Length", str(artifact.stat().st_size))
            self.send_header("Cache-Control", "private, no-store")
            self.send_header("X-Content-Type-Options", "nosniff")
            self.end_headers()
            with artifact.open("rb") as handle:
                shutil.copyfileobj(handle, self.wfile, CHUNK)
            return
        m = re.fullmatch(r"/api/jobs/([A-Za-z0-9_-]{1,80})(/output|/retry-delivery|/retry|/render|/cancel)?", path)
        if not m:
            raise WorkerError(404, "Unknown route")
        job, suffix = m.groups()
        if action == "GET" and not suffix:
            return self._json(200, self.worker.status(job))
        if action == "POST" and not suffix:
            if self.headers.get("Content-Type", "").split(";")[0] != "application/zip":
                raise WorkerError(415, "Upload must be application/zip")
            try:
                length = int(self.headers.get("Content-Length", "0"))
            except ValueError:
                raise WorkerError(400, "Invalid Content-Length") from None
            entry = self.worker.accept(job, self.rfile, length,
                                       self.headers.get("X-Content-SHA256", ""),
                                       self.headers.get("X-Render-Mode", "cuda-stage1"))
            return self._json(202, entry)
        if action == "POST" and suffix == "/cancel":
            return self._json(202, self.worker.cancel(job))
        if action == "POST" and suffix in ("/retry", "/render"):
            return self._json(202, self.worker.retry(job, render=suffix == "/render"))
        if action == "POST" and suffix == "/retry-delivery":
            return self._json(202, self.worker.retry_delivery(job))
        if action == "GET" and suffix == "/output":
            item = self.worker.status(job)
            output = self.worker.outputs / (job + ".mp4")
            if item["state"] not in ("rendered", "delivery_failed") or not output.is_file() or output.is_symlink():
                raise WorkerError(404, "Output unavailable")
            with output.open("rb") as handle:
                size = os.fstat(handle.fileno()).st_size
                requested = self.headers.get("Range")
                start, end = 0, size - 1
                if requested is not None:
                    # Single closed/open-ended byte range; no multipart response.
                    match = re.fullmatch(r"bytes=([0-9]{1,20})-([0-9]{0,20})", requested)
                    if match:
                        start = int(match.group(1))
                        end = min(int(match.group(2)), size - 1) if match.group(2) else size - 1
                    if not match or not 0 <= start <= end < size:
                        self.send_response(416)
                        self.send_header("Content-Range", f"bytes */{size}")
                        self.send_header("Content-Length", "0")
                        self.send_header("Cache-Control", "private, no-store")
                        self.end_headers()
                        return
                count = end - start + 1
                self.send_response(206 if requested is not None else 200)
                self.send_header("Content-Type", "video/mp4")
                self.send_header("Content-Length", str(count))
                self.send_header("Accept-Ranges", "bytes")
                if requested is not None:
                    self.send_header("Content-Range", f"bytes {start}-{end}/{size}")
                self.send_header("Content-Disposition", content_disposition(item.get("output_filename",job)))
                self.send_header("Cache-Control", "private, no-store")
                self.send_header("X-Content-Type-Options", "nosniff")
                self.end_headers()
                handle.seek(start)
                remaining = count
                try:
                    while remaining:
                        block = handle.read(min(CHUNK, remaining))
                        if not block:
                            self.close_connection = True
                            break
                        self.wfile.write(block)
                        remaining -= len(block)
                except (BrokenPipeError, ConnectionResetError, TimeoutError):
                    # Headers already sent; never append a second HTTP response.
                    self.close_connection = True
            return
        raise WorkerError(405, "Method not allowed")

    def do_GET(self):
        self._handle("GET")

    def do_POST(self):
        self._handle("POST")

    def do_PUT(self):
        self._handle("PUT")

    def _handle(self, action):
        self.connection.settimeout(180)
        try:
            self._route(action)
        except (WorkerError, UploadError) as exc:
            self.close_connection = True
            self._json(exc.status, {"ok": False, "error": str(exc)})
        except Exception:
            self.close_connection = True
            self._json(500, {"ok": False, "error": "Internal worker failure"})

    def log_message(self, format, *args):
        # Do not log Authorization headers, receiver tokens or URLs with secrets.
        super().log_message(format, *args)


def main():
    token = os.getenv("RENDERER_API_TOKEN", "")
    worker = RenderWorker(Path(os.getenv("CONCAT_WORK_ROOT", "/worker")),
                          token=token,
                          receiver=os.getenv("CLOUD_RENDER_VPS_BASE_URL", ""),
                          receiver_token=os.getenv("RENDER_OUTPUT_TOKEN", ""))
    port = int(os.getenv("PORT", "8080"))
    server = SaladDualStackHTTPServer(("::", port), Handler)
    server.worker = worker
    def request_shutdown(signum, frame):
        raise KeyboardInterrupt(f"GPU worker received signal {signum}")

    signal.signal(signal.SIGTERM, request_shutdown)
    try:
        server.serve_forever(poll_interval=0.5)
    except KeyboardInterrupt:
        pass
    finally:
        server.server_close()
        worker.shutdown(cancel_active=True)


if __name__ == "__main__":
    main()
