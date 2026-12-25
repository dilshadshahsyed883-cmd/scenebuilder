"""Clip Extractor Phase 1: owner-scoped JSON import, VPS worker, ZIP output.

Desktop rules kept: one JSON is either all Supporting (S#C# names) or all
B-Roll (descriptive names); mixed/invalid is rejected with a reason.
Defaults are permanent: 1080p, parallel 2, retries 1, B-Roll Smart,
Supporting Accurate. No cookies, no passwords, YouTube URLs only.
"""
from __future__ import annotations

import hashlib
import json
import os
import re
import shutil
import sys
import subprocess
import threading
import time
import uuid
import zipfile
from concurrent.futures import ThreadPoolExecutor
from pathlib import Path
from urllib.parse import urlsplit

from .download import (DownloadError, download_section, proxy_configured,
                       yt_dlp_path)

MAX_JSON_BYTES = 2 * 1024 * 1024
MAX_CLIPS = 200
MAX_CLIP_SECONDS = 180.0
USER_QUOTA_BYTES = 5 * 1024**3
MIN_FREE_BYTES = int(os.getenv("CLIP_EXTRACTOR_MIN_FREE_MB", "512")) * 1024**2
RETENTION_SECONDS = 7 * 24 * 3600
PARALLEL = 2
RETRIES = 1

_SUPPORTING = re.compile(r"S\d+C\d+\Z", re.IGNORECASE)
_YT_HOSTS = {"youtube.com", "www.youtube.com", "m.youtube.com",
             "music.youtube.com", "youtu.be", "www.youtu.be"}
_BAD_CHARS = re.compile(r'[<>:"/\\|?*\x00-\x1f]')


class ClipError(ValueError):
    pass


def parse_time(value) -> float:
    if isinstance(value, (int, float)) and not isinstance(value, bool):
        seconds = float(value)
    elif isinstance(value, str):
        text = value.strip()
        if re.fullmatch(r"\d+(?:\.\d+)?", text):
            seconds = float(text)
        else:
            parts = text.split(":")
            if len(parts) not in (2, 3) or not all(
                    re.fullmatch(r"\d+(?:\.\d+)?", p) for p in parts):
                raise ClipError(f"Invalid timestamp: {value!r}")
            nums = [float(p) for p in parts]
            if any(n >= 60 for n in nums[1:]):
                raise ClipError(f"Invalid timestamp: {value!r}")
            seconds = nums[-1] + 60 * nums[-2] + (3600 * nums[0] if len(nums) == 3 else 0)
    else:
        raise ClipError(f"Invalid timestamp: {value!r}")
    if seconds < 0 or seconds > 12 * 3600:
        raise ClipError(f"Timestamp out of range: {value!r}")
    return round(seconds, 3)


def sanitize_name(name: str) -> str:
    clean = _BAD_CHARS.sub(" ", str(name)).strip(" .")
    clean = re.sub(r"\s+", " ", clean)
    if clean.lower().endswith(".mp4"):
        clean = clean[:-4].strip(" .")
    clean = clean[:120].strip(" .")
    if not clean or clean in (".", ".."):
        raise ClipError(f"Invalid clip name: {name!r}")
    return clean


def _valid_url(url) -> str:
    if not isinstance(url, str):
        raise ClipError("Every segment needs a YouTube url")
    parsed = urlsplit(url.strip())
    if parsed.scheme not in ("http", "https") or (parsed.hostname or "").lower() not in _YT_HOSTS:
        raise ClipError(f"Only YouTube URLs are accepted: {url!r}")
    return url.strip()


def _segment(raw, url) -> dict:
    if not isinstance(raw, dict):
        raise ClipError("Each segment must be an object")
    name = raw.get("name") or raw.get("title") or raw.get("clip_name") or raw.get("clip")
    start = raw.get("start", raw.get("start_time", raw.get("from")))
    end = raw.get("end", raw.get("end_time", raw.get("to")))
    if name is None or start is None or end is None:
        raise ClipError("Each segment needs name, start and end")
    seg_url = _valid_url(raw.get("url") or raw.get("link") or raw.get("video_url") or url)
    start_s, end_s = parse_time(start), parse_time(end)
    if end_s <= start_s:
        raise ClipError(f"{name}: end must be after start")
    if end_s - start_s > MAX_CLIP_SECONDS:
        raise ClipError(f"{name}: clip longer than {int(MAX_CLIP_SECONDS)}s")
    clean = sanitize_name(name)
    return {"name": clean, "url": seg_url, "start": start_s, "end": end_s,
            "kind": "supporting" if _SUPPORTING.fullmatch(clean) else "broll"}


def parse_payload(data) -> dict:
    """Accept desktop Version 1 grouped JSON and flat list variants."""
    if isinstance(data, (str, bytes)):
        if len(data) > MAX_JSON_BYTES:
            raise ClipError("JSON larger than 2 MB")
        try:
            data = json.loads(data)
        except (ValueError, UnicodeDecodeError):
            raise ClipError("File is not valid JSON") from None
    segments: list[dict] = []
    if isinstance(data, dict) and isinstance(data.get("videos"), list):
        for video in data["videos"]:
            if not isinstance(video, dict) or not isinstance(video.get("segments"), list):
                raise ClipError("Version 1 JSON needs videos[].segments[]")
            url = _valid_url(video.get("url") or video.get("link"))
            segments += [_segment(s, url) for s in video["segments"]]
    elif isinstance(data, list):
        segments = [_segment(s, None) for s in data]
    elif isinstance(data, dict) and isinstance(data.get("clips") or data.get("segments"), list):
        items = data.get("clips") or data.get("segments")
        top_url = data.get("url") or data.get("link")
        segments = [_segment(s, top_url) for s in items]
    else:
        raise ClipError("Unrecognised JSON shape: use Version 1 videos[] or a flat segment list")
    if not segments:
        raise ClipError("JSON contains no segments")
    if len(segments) > MAX_CLIPS:
        raise ClipError(f"Too many clips: {len(segments)} (max {MAX_CLIPS} per job)")
    names = [s["name"].casefold() for s in segments]
    dupes = sorted({n for n in names if names.count(n) > 1})
    if dupes:
        raise ClipError("Duplicate clip names: " + ", ".join(dupes[:5]))
    kinds = {s["kind"] for s in segments}
    if len(kinds) > 1:
        raise ClipError(
            "Mixed JSON rejected: Supporting S#C# clips and B-Roll descriptive "
            "clips must be imported as separate JSON files")
    kind = kinds.pop()
    for seg in segments:
        seg["mode"] = "Accurate" if kind == "supporting" else "Smart"
        seg["cache_key"] = hashlib.sha256(
            f"{seg['url']}|{seg['start']}|{seg['end']}|{seg['name']}".encode()).hexdigest()
    return {"kind": kind, "count": len(segments),
            "supporting": len(segments) if kind == "supporting" else 0,
            "broll": len(segments) if kind == "broll" else 0,
            "segments": segments}


def owner_key(username: str) -> str:
    return hashlib.sha256(username.encode("utf-8")).hexdigest()


def data_root() -> Path:
    raw = os.getenv("CLIP_EXTRACTOR_DATA_ROOT")
    if raw:
        return Path(raw)
    return Path(os.getenv("CONCAT_WEB_DATA_ROOT", "/var/lib/concat-web")) / "clip-extractor"


class Store:
    """Per-owner jobs.json + cache files. One lock, atomic writes."""

    def __init__(self, root: Path | None = None):
        self.root = Path(root) if root else data_root()
        self.lock = threading.RLock()
        self.pool = ThreadPoolExecutor(max_workers=PARALLEL, thread_name_prefix="clip-extract")
        self.procs: dict[str, set] = {}
        self._extract = extract_clip  # tests may replace

    # -- paths ---------------------------------------------------------
    def owner_dir(self, owner: str) -> Path:
        path = self.root / "owners" / owner
        (path / "cache").mkdir(parents=True, exist_ok=True, mode=0o700)
        return path

    def _jobs_file(self, owner: str) -> Path:
        return self.owner_dir(owner) / "jobs.json"

    def load(self, owner: str) -> list[dict]:
        try:
            data = json.loads(self._jobs_file(owner).read_text())
            return data if isinstance(data, list) else []
        except (OSError, ValueError):
            return []

    def save(self, owner: str, jobs: list[dict]) -> None:
        target = self._jobs_file(owner)
        tmp = target.with_suffix(".tmp")
        tmp.write_text(json.dumps(jobs))
        tmp.replace(target)

    def cache_file(self, owner: str, key: str) -> Path:
        return self.owner_dir(owner) / "cache" / f"{key}.mp4"

    # -- jobs ----------------------------------------------------------
    def create_job(self, owner: str, parsed: dict, label: str = "") -> dict:
        with self.lock:
            self.cleanup(owner)
            used = sum(p.stat().st_size for p in (self.owner_dir(owner) / "cache").glob("*.mp4"))
            if used > USER_QUOTA_BYTES:
                raise ClipError("Storage quota full (5 GB). Delete old jobs first.")
            if shutil.disk_usage(self.root).free < MIN_FREE_BYTES:
                raise ClipError("Server disk almost full. Try again later.")
            now = time.time()
            job = {
                "id": uuid.uuid4().hex[:16],
                "label": (label or f"{parsed['kind']} x{parsed['count']}")[:120],
                "kind": parsed["kind"], "state": "queued",
                "created": now, "updated": now, "paused": False, "cancelled": False,
                "clips": [dict(s, id=uuid.uuid4().hex[:12], state="pending",
                               progress=0, error="", cached=False, attempts=0)
                          for s in parsed["segments"]],
            }
            jobs = self.load(owner)
            jobs.insert(0, job)
            self.save(owner, jobs)
        self.pool.submit(self._run_job, owner, job["id"])
        return job

    def get_job(self, owner: str, job_id: str) -> dict | None:
        return next((j for j in self.load(owner) if j["id"] == job_id), None)

    def _mutate(self, owner: str, job_id: str, fn):
        with self.lock:
            jobs = self.load(owner)
            job = next((j for j in jobs if j["id"] == job_id), None)
            if job is None:
                return None
            result = fn(job)
            job["updated"] = time.time()
            self.save(owner, jobs)
            return result if result is not None else job

    def action(self, owner: str, job_id: str, action: str, clip_ids=None) -> dict | None:
        clip_ids = set(clip_ids or [])
        restart = False

        def apply(job):
            nonlocal restart
            if action == "pause":
                if job["state"] in ("queued", "running"):
                    job["paused"] = True
                    job["state"] = "paused"
            elif action == "resume" and job["state"] == "paused":
                job["paused"] = False
                job["state"] = "queued"
                restart = True
            elif action == "cancel":
                job["cancelled"] = True
                job["paused"] = False
                for clip in job["clips"]:
                    if clip["state"] in ("pending", "running"):
                        clip["state"] = "cancelled"
                        clip["progress"] = 0
                job["state"] = "cancelled"
            elif action == "resume":
                pass
            elif action == "retry":
                picked = [c for c in job["clips"]
                          if c["state"] in ("failed", "cancelled")
                          and (not clip_ids or c["id"] in clip_ids)]
                for clip in picked:
                    clip.update(state="pending", progress=0, error="", attempts=0)
                if picked:
                    job["cancelled"] = False
                    job["paused"] = False
                    job["state"] = "queued"
                    restart = True
            elif action == "delete_clips":
                job["clips"] = [c for c in job["clips"] if c["id"] not in clip_ids]
            else:
                raise ClipError(f"Unknown action: {action}")
            return job

        job = self._mutate(owner, job_id, apply)
        if job is None:
            return None
        if action == "cancel":
            for proc in list(self.procs.get(job_id, ())):
                try:
                    proc.terminate()
                except Exception:
                    pass
        if restart:
            self.pool.submit(self._run_job, owner, job_id)
        return self.get_job(owner, job_id)

    def delete_job(self, owner: str, job_id: str) -> bool:
        with self.lock:
            jobs = self.load(owner)
            kept = [j for j in jobs if j["id"] != job_id]
            if len(kept) == len(jobs):
                return False
            self.save(owner, kept)
        return True

    def remove_completed(self, owner: str) -> int:
        with self.lock:
            jobs = self.load(owner)
            kept = [j for j in jobs if j["state"] not in ("done", "partial", "cancelled")]
            self.save(owner, kept)
            return len(jobs) - len(kept)

    def cleanup(self, owner: str) -> None:
        """Drop jobs older than 7 days and cache files no job references."""
        cutoff = time.time() - RETENTION_SECONDS
        jobs = [j for j in self.load(owner) if j.get("updated", 0) >= cutoff]
        self.save(owner, jobs)
        referenced = {c["cache_key"] for j in jobs for c in j["clips"]}
        cache = self.owner_dir(owner) / "cache"
        for path in cache.iterdir():
            if path.suffix == ".part" or (path.suffix == ".mp4" and path.stem not in referenced):
                path.unlink(missing_ok=True)

    # -- worker --------------------------------------------------------
    def _run_job(self, owner: str, job_id: str) -> None:
        def begin(job):
            if job["cancelled"] or job["paused"]:
                return False
            job["state"] = "running"
            return True
        if self._mutate(owner, job_id, begin) is not True:
            return
        while True:
            job = self.get_job(owner, job_id)
            if job is None or job["cancelled"] or job["paused"]:
                return
            clip = next((c for c in job["clips"] if c["state"] == "pending"), None)
            if clip is None:
                break
            self._run_clip(owner, job_id, clip)
        def finish(job):
            if job["cancelled"]:
                job["state"] = "cancelled"
            elif job["paused"]:
                job["state"] = "paused"
            else:
                done = sum(c["state"] == "done" for c in job["clips"])
                job["state"] = "done" if done == len(job["clips"]) else "partial"
            return job
        self._mutate(owner, job_id, finish)

    def _set_clip(self, owner, job_id, clip_id, **fields):
        def apply(job):
            for clip in job["clips"]:
                if clip["id"] == clip_id:
                    clip.update(fields)
            return job
        self._mutate(owner, job_id, apply)

    def _run_clip(self, owner: str, job_id: str, clip: dict) -> None:
        target = self.cache_file(owner, clip["cache_key"])
        if target.is_file() and target.stat().st_size > 0:
            self._set_clip(owner, job_id, clip["id"], state="done", progress=100,
                           cached=True, error="")
            return
        self._set_clip(owner, job_id, clip["id"], state="running", progress=10)
        error = ""
        for attempt in range(RETRIES + 1):
            job = self.get_job(owner, job_id)
            if job is None or job["cancelled"]:
                return
            self._set_clip(owner, job_id, clip["id"], attempts=attempt + 1,
                           progress=10 + attempt * 40)
            try:
                self._extract(clip, target, self.procs.setdefault(job_id, set()))
                self._set_clip(owner, job_id, clip["id"], state="done",
                               progress=100, cached=False, error="")
                return
            except Exception as exc:  # per-clip failure, queue continues
                error = str(exc)[:300]
                target.with_suffix(".part").unlink(missing_ok=True)
        self._set_clip(owner, job_id, clip["id"], state="failed", progress=0, error=error)

    # -- output --------------------------------------------------------
    def build_zip(self, owner: str, job_id: str) -> Path | None:
        job = self.get_job(owner, job_id)
        if job is None:
            return None
        folder = "Supporting" if job["kind"] == "supporting" else "B-Roll"
        done = [c for c in job["clips"] if c["state"] == "done"
                and self.cache_file(owner, c["cache_key"]).is_file()]
        if not done:
            raise ClipError("No finished clips yet to download")
        report = {
            "job": job["label"], "kind": job["kind"], "state": job["state"],
            "total": len(job["clips"]), "done": len(done),
            "failed": [{"name": c["name"], "error": c["error"]}
                       for c in job["clips"] if c["state"] == "failed"],
            "cached": [c["name"] for c in done if c.get("cached")],
            "settings": {"height": 1080, "fps": 30, "parallel": PARALLEL,
                         "retries": RETRIES,
                         "mode": "Accurate" if job["kind"] == "supporting" else "Smart"},
        }
        out = self.owner_dir(owner) / f"{job_id}.zip"
        tmp = out.with_suffix(".zip.part")
        with zipfile.ZipFile(tmp, "w", zipfile.ZIP_STORED) as archive:
            for clip in done:
                archive.write(self.cache_file(owner, clip["cache_key"]),
                              f"{folder}/{clip['name']}.mp4")
            archive.writestr("extraction-report.json", json.dumps(report, indent=2))
        tmp.replace(out)
        return out


def public_job(job: dict) -> dict:
    clips = job["clips"]
    done = sum(c["state"] == "done" for c in clips)
    return {
        "id": job["id"], "label": job["label"], "kind": job["kind"],
        "state": job["state"], "created": job["created"], "updated": job["updated"],
        "total": len(clips), "done": done,
        "failed": sum(c["state"] == "failed" for c in clips),
        "progress": round(100 * done / len(clips)) if clips else 100,
        "clips": [{"id": c["id"], "name": c["name"], "url": c["url"],
                   "start": c["start"], "end": c["end"], "mode": c["mode"],
                   "state": c["state"], "progress": c["progress"],
                   "error": c["error"], "cached": c.get("cached", False)}
                  for c in clips],
    }


def _run(cmd: list[str], procs: set, timeout: int = 900) -> None:
    proc = subprocess.Popen(cmd, stdout=subprocess.PIPE, stderr=subprocess.STDOUT,
                            text=True)
    procs.add(proc)
    try:
        out, _ = proc.communicate(timeout=timeout)
    except subprocess.TimeoutExpired:
        proc.kill()
        raise ClipError("Download timed out") from None
    finally:
        procs.discard(proc)
    if proc.returncode != 0:
        tail = " ".join((out or "").splitlines()[-3:])[:280]
        raise ClipError(tail or f"{cmd[0]} failed")


def extract_clip(clip: dict, target: Path, procs: set) -> None:
    """Proxy-routed section download (ClipCutter pattern), then exact
    1080p30 CFR H.264/AAC re-encode. Smart and Accurate share the precise
    seek; both preserve exact names/timing."""
    ffmpeg = shutil.which("ffmpeg") or ("/usr/bin/ffmpeg"
                                         if Path("/usr/bin/ffmpeg").is_file() else None)
    if not ffmpeg:
        raise ClipError("ffmpeg is not installed on the server")
    raw = target.with_suffix(".raw.mp4")
    part = target.with_suffix(".part")
    for stale in (raw, part):
        stale.unlink(missing_ok=True)
    duration = clip["end"] - clip["start"]
    try:
        try:
            download_section(clip, raw, procs)
        except DownloadError as exc:
            raise ClipError(str(exc)) from None
        _run([ffmpeg, "-y", "-v", "error", "-i", str(raw), "-t", f"{duration:.3f}",
              "-vf", "scale=1920:1080:force_original_aspect_ratio=decrease,"
                     "pad=1920:1080:(ow-iw)/2:(oh-ih)/2,fps=30,format=yuv420p",
              "-c:v", "libx264", "-preset", "veryfast", "-crf", "18",
              "-c:a", "aac", "-b:a", "160k", "-movflags", "+faststart",
              "-f", "mp4", str(part)], procs)
        if not part.is_file() or part.stat().st_size == 0:
            raise ClipError("Encode produced no file")
        part.replace(target)
    finally:
        raw.unlink(missing_ok=True)
        part.unlink(missing_ok=True)


_STORE: Store | None = None
_STORE_LOCK = threading.Lock()


def get_store(app) -> Store:
    global _STORE
    existing = getattr(app.state, "clip_extractor_store", None)
    if existing is not None:
        return existing
    with _STORE_LOCK:
        if _STORE is None:
            _STORE = Store()
        app.state.clip_extractor_store = _STORE
        return _STORE


def worker_health() -> dict:
    return {"yt_dlp": bool(yt_dlp_path()),
            "ffmpeg": bool(shutil.which("ffmpeg")
                           or Path("/usr/bin/ffmpeg").is_file()),
            "proxy": proxy_configured(),
            "parallel": PARALLEL, "retries": RETRIES, "height": 1080}
