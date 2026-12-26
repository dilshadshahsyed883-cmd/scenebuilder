"""Clip Extractor Phase 1: owner-scoped JSON import, VPS worker, ZIP output.

Desktop rules kept: one JSON is either all Supporting (S#C# names) or all
B-Roll (descriptive names); mixed/invalid is rejected with a reason.
Defaults: 1080p, parallel 1 (user 1/2/3 change kar sakta hai, chalti job par live apply), 5-10s gap download requests ke darmiyan, retries 0 (single try), JSON clips Accurate (exact timestamps),
Smart only for Auto Select analysis. No cookies, no passwords, YouTube URLs only.
"""
from __future__ import annotations

import hashlib
import json
import os
import random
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

from .batch import BatchError, run_auto_select, write_contact_sheet
from .download import (DownloadError, download_section, proxy_configured,
                       yt_dlp_path)
from .webhook import emit as _webhook_emit

MAX_JSON_BYTES = 2 * 1024 * 1024
MAX_CLIPS = 200
MAX_CLIP_SECONDS = 180.0
USER_QUOTA_BYTES = 5 * 1024**3
MIN_FREE_BYTES = int(os.getenv("CLIP_EXTRACTOR_MIN_FREE_MB", "512")) * 1024**2
RETENTION_SECONDS = 7 * 24 * 3600
PARALLEL_DEFAULT = 1  # user control 1/2/3, default 1 (2026-12-26)
PARALLEL_MAX = 3
CLIP_GAP_SECONDS = (5, 10)  # download request starts ke darmiyan gap
RETRIES = 0  # single try, user decision 2026-12-26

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
        seg["mode"] = "Accurate"  # JSON timestamps exact hain, Smart sirf Auto Select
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
        self.pool = ThreadPoolExecutor(max_workers=1, thread_name_prefix="clip-extract")
        self.procs: dict[str, set] = {}
        self._extract = extract_clip  # tests may replace
        self.gap_seconds = CLIP_GAP_SECONDS
        self._gate_lock = threading.Lock()
        self._next_download_at = 0.0
        self._encode_cond = threading.Condition()
        self._encode_active = 0

    # -- parallel setting (live resize) --------------------------------
    def parallel(self, owner: str) -> int:
        try:
            value = json.loads(
                (self.owner_dir(owner) / "settings.json").read_text()
            ).get("parallel", PARALLEL_DEFAULT)
            value = int(value)
        except (OSError, ValueError, AttributeError):
            return PARALLEL_DEFAULT
        return value if 1 <= value <= PARALLEL_MAX else PARALLEL_DEFAULT

    def set_parallel(self, owner: str, value) -> int:
        if isinstance(value, bool) or not isinstance(value, int) \
                or not 1 <= value <= PARALLEL_MAX:
            raise ClipError("Parallel 1, 2 ya 3 ho sakta hai")
        target = self.owner_dir(owner) / "settings.json"
        tmp = target.with_suffix(".tmp")
        tmp.write_text(json.dumps({"parallel": value}))
        tmp.replace(target)
        try:
            from .master_log import log_event
            log_event("clip", "info",
                      f"Parallel workers {value} set (chalti job par live apply)",
                      owner)
        except Exception:
            pass
        return value

    def recover_jobs(self) -> int:
        """Restart ke baad queued/running jobs dobara chalao.

        Deploy restart chalti job ko orphan na kare: running clips pending
        ho jate hain, bane hue cache se skip, baqi wahin se aage.
        """
        recovered = 0
        owners = self.root / "owners"
        if not owners.is_dir():
            return 0
        for owner_dir in owners.iterdir():
            if not owner_dir.is_dir():
                continue
            owner = owner_dir.name
            with self.lock:
                jobs = self.load(owner)
                changed = False
                for job in jobs:
                    if job.get("state") in ("queued", "running") \
                            and not job.get("paused") \
                            and not job.get("cancelled"):
                        for clip in job.get("clips", []):
                            if clip.get("state") == "running":
                                clip.update(state="pending", progress=0)
                        job["state"] = "queued"
                        changed = True
                        recovered += 1
                        self.pool.submit(self._run_job, owner, job["id"])
                if changed:
                    self.save(owner, jobs)
        return recovered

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
                "source_type": "json", "stage": "Extracting", "settings": {},
                "sources": len({seg["url"] for seg in parsed["segments"]}),
                "selected_json": None, "selection": None, "failures": [],
                "contact_sheet": "", "error": "", "analysis_done": True,
                "auto_only": False, "analysis_progress": 100,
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

    def _check_quota(self, owner: str) -> None:
        self.cleanup(owner)
        used = sum(p.stat().st_size
                   for p in (self.owner_dir(owner) / "cache").glob("*.mp4"))
        if used > USER_QUOTA_BYTES:
            raise ClipError("Storage quota full (5 GB). Delete old jobs first.")
        if shutil.disk_usage(self.root).free < MIN_FREE_BYTES:
            raise ClipError("Server disk almost full. Try again later.")

    def create_batch_job(self, owner: str, rows: list, settings: dict,
                         auto_only: bool, preset: dict | None = None) -> dict:
        """YouTube Batch job. preset = finished Auto Select job to reuse."""
        with self.lock:
            self._check_quota(owner)
            now = time.time()
            label = (f"{rows[0]['keyword']} · {len(rows)} sources · "
                     f"{settings['clips']} clips")[:120]
            job = {
                "id": uuid.uuid4().hex[:16], "label": label,
                "kind": "broll", "state": "queued", "source_type": "batch",
                "stage": "Analyzing" if not preset else "Extracting",
                "settings": settings, "batch_rows": rows,
                "sources": len(rows), "created": now, "updated": now,
                "paused": False, "cancelled": False, "clips": [],
                "selected_json": None, "selection": None, "failures": [],
                "contact_sheet": "", "error": "",
                "analysis_done": bool(preset), "auto_only": auto_only,
                "analysis_progress": 100 if preset else 0,
            }
            if preset:
                job["selected_json"] = preset.get("selected_json")
                job["selection"] = preset.get("selection")
                job["failures"] = preset.get("failures", [])
                job["clips"] = [dict(c, id=uuid.uuid4().hex[:12],
                                     state="pending", progress=0, error="",
                                     cached=False, attempts=0)
                                for c in preset.get("clips", [])
                                if c.get("state") in ("selected", "done",
                                                      "pending", "failed")]
                for clip in job["clips"]:
                    clip["audio"] = settings["audio"]
                    clip["mode"] = settings["cut"].title()
                if preset.get("contact_sheet"):
                    src = self.owner_dir(owner) / preset["contact_sheet"]
                    if src.is_file():
                        name = f"{job['id']}-contact.jpg"
                        shutil.copyfile(src, self.owner_dir(owner) / name)
                        job["contact_sheet"] = name
            jobs = self.load(owner)
            jobs.insert(0, job)
            self.save(owner, jobs)
        self.pool.submit(self._run_job, owner, job["id"])
        return job

    def analysis_dir(self, owner: str) -> Path:
        path = self.owner_dir(owner) / "analysis"
        path.mkdir(parents=True, exist_ok=True, mode=0o700)
        return path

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
                if not picked and job.get("source_type") == "batch" \
                        and (not job.get("analysis_done") or not job["clips"]):
                    job["error"] = ""
                    job["analysis_done"] = False
                    picked = [1]  # rerun analysis stage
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
        referenced = {c.get("cache_key") for j in jobs for c in j["clips"]}
        analysis = self.owner_dir(owner) / "analysis"
        if analysis.is_dir():
            for path in analysis.iterdir():
                try:
                    if path.stat().st_mtime < cutoff:
                        shutil.rmtree(path, ignore_errors=True) \
                            if path.is_dir() else path.unlink(missing_ok=True)
                except OSError:
                    pass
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
        job = self.get_job(owner, job_id)
        if job and job.get("source_type") == "batch" \
                and not job.get("analysis_done"):
            if not self._run_analysis(owner, job_id):
                failed = self.get_job(owner, job_id)
                if failed and not failed.get("auto_only"):
                    self._emit_webhook(owner, failed)
                return
            job = self.get_job(owner, job_id)
            if job and job.get("auto_only"):
                return
        # Pipeline: parallel workers live resize hote hain. Setting har
        # poll par dobara parhi jati hai: increase par naye download
        # workers foran shuru, decrease par naye clips ruk jate hain aur
        # chal rahe workers khatam hokar kam ho jate hain. Gap sirf
        # download request starts ke darmiyan hai (gate), re-encode
        # parallel chalta hai aur gap mein count nahi hota.
        encode_pool = ThreadPoolExecutor(max_workers=PARALLEL_MAX,
                                         thread_name_prefix="clip-encode")
        download_pool = ThreadPoolExecutor(max_workers=PARALLEL_MAX,
                                           thread_name_prefix="clip-download")
        encode_futures = []
        download_futures = {}  # future -> clip
        claimed = set()
        try:
            while True:
                for future in [f for f in download_futures if f.done()]:
                    clip = download_futures.pop(future)
                    raw = future.result()
                    if raw is not None:
                        encode_futures.append(encode_pool.submit(
                            self._encode_clip, owner, job_id, clip, raw))
                job = self.get_job(owner, job_id)
                if job is None:
                    break
                stopped = job["cancelled"] or job["paused"]
                pending = [c for c in job["clips"]
                           if c["state"] == "pending"
                           and c["id"] not in claimed]
                if not stopped:
                    for clip in list(pending):
                        target = self.cache_file(owner, clip["cache_key"])
                        if target.is_file() and target.stat().st_size > 0 and _has_video_stream(target):
                            self._set_clip(owner, job_id, clip["id"],
                                           state="done", progress=100,
                                           cached=True, error="")
                            pending.remove(clip)
                    want = self.parallel(owner)
                    while pending and len(download_futures) < want:
                        clip = pending.pop(0)
                        claimed.add(clip["id"])
                        download_futures[download_pool.submit(
                            self._download_gated, owner, job_id, clip)] = clip
                if not download_futures and (stopped or not pending):
                    break
                time.sleep(0.3)
        finally:
            for future, clip in list(download_futures.items()):
                raw = future.result()
                if raw is not None:
                    encode_futures.append(encode_pool.submit(
                        self._encode_clip, owner, job_id, clip, raw))
            download_pool.shutdown(wait=True)
            for future in encode_futures:
                future.result()
            encode_pool.shutdown(wait=True)
        job = self.get_job(owner, job_id)
        if job is None or job["cancelled"] or job["paused"]:
            def settle(current):
                current["state"] = ("cancelled" if current["cancelled"]
                                    else "paused")
                return current
            self._mutate(owner, job_id, settle)
            return
        def finish(job):
            if job["cancelled"]:
                job["state"] = "cancelled"
            elif job["paused"]:
                job["state"] = "paused"
            else:
                done = sum(c["state"] == "done" for c in job["clips"])
                job["state"] = "done" if done == len(job["clips"]) and done else "partial"
                job["stage"] = "Completed" if job["state"] == "done" else "Partial"
            return job
        finished = self._mutate(owner, job_id, finish)
        if finished:
            self._emit_webhook(owner, finished)

    def _emit_webhook(self, owner: str, job: dict) -> None:
        if job.get("state") not in ("done", "partial"):
            return
        clips = job.get("clips", [])
        done = sum(c["state"] == "done" for c in clips)
        failed = sum(c["state"] == "failed" for c in clips)
        from datetime import datetime, timezone
        created = job.get("created")
        _webhook_emit(
            owner,
            "clip_extraction.completed" if done
            else "clip_extraction.failed",
            job["id"], job["state"],
            {"total": len(clips), "succeeded": done, "failed": failed},
            created_at=datetime.fromtimestamp(
                created, timezone.utc).isoformat() if created else None,
            download_path=(f"/api/clip-extractor/jobs/{job['id']}/zip"
                           if done else None))

    def _run_analysis(self, owner: str, job_id: str) -> bool:
        job = self.get_job(owner, job_id)
        settings = job["settings"]
        cache_dir = self.analysis_dir(owner)

        def progress(done, total, stage):
            def apply(current):
                current["stage"] = stage
                current["analysis_progress"] = (
                    round(100 * done / total) if total else 100)
                return current
            self._mutate(owner, job_id, apply)

        def should_stop():
            current = self.get_job(owner, job_id)
            return bool(not current or current["cancelled"] or current["paused"])

        try:
            result = run_auto_select(
                job["batch_rows"], settings, cache_dir,
                self.procs.setdefault(job_id, set()),
                progress=progress, should_stop=should_stop)
        except (BatchError, ClipError) as exc:
            def fail(current):
                if current["cancelled"]:
                    current["state"] = "cancelled"
                elif current["paused"]:
                    current["state"] = "paused"
                else:
                    current["state"] = "partial"
                    current["stage"] = "Analyzing"
                    current["error"] = str(exc)[:300]
                return current
            self._mutate(owner, job_id, fail)
            return False
        selected = result["selected"]
        contact_name = ""
        if selected:
            contact_name = f"{job_id}-contact.jpg"
            written = write_contact_sheet(
                selected, cache_dir, self.owner_dir(owner) / contact_name)
            if not written:
                contact_name = ""
        auto_only = bool(job.get("auto_only"))

        def finish(current):
            current["analysis_done"] = True
            current["analysis_progress"] = 100
            current["selected_json"] = result["plan"]
            current["selection"] = result["stats"]
            current["failures"] = result["failures"]
            current["contact_sheet"] = contact_name
            current["clips"] = [{
                "id": uuid.uuid4().hex[:12], "name": c["name"],
                "url": c["url"], "start": round(c["start"], 2),
                "end": round(c["end"], 2), "kind": "broll",
                "mode": settings["cut"].title(),
                "audio": settings["audio"],
                "category": c["category"], "score": c["score"],
                "cache_key": hashlib.sha256(
                    f"{c['url']}|{round(c['start'], 2)}|{round(c['end'], 2)}|"
                    f"{c['name']}|audio={settings['audio']}".encode()
                ).hexdigest(),
                "state": "selected" if auto_only else "pending",
                "progress": 100 if auto_only else 0, "error": "",
                "cached": False, "attempts": 0} for c in selected]
            if auto_only:
                current["stage"] = "Selected"
                current["state"] = "done" if selected else "partial"
                if not selected:
                    current["error"] = (
                        "Auto Select: no segment above the score floor — "
                        "add more sources or raise Total seconds")
            else:
                current["stage"] = "Extracting"
                if not selected:
                    current["state"] = "partial"
                    current["error"] = (
                        "Auto Select found no segment above the score floor")
            return current
        self._mutate(owner, job_id, finish)
        return bool(selected) or auto_only

    def _set_clip(self, owner, job_id, clip_id, **fields):
        if fields.get("state") in ("done", "failed", "running"):
            try:
                from .master_log import log_event
                job = self.get_job(owner, job_id) or {}
                clip = next((c for c in job.get("clips", []) if c["id"] == clip_id), {})
                log_event("clip", "error" if fields["state"] == "failed" else "info",
                          f"{job.get('label','job')} · {clip.get('name', clip_id)} {fields['state']}"
                          + (f" · {fields.get('error','')}" if fields.get("error") else "")
                          + (" · cache" if fields.get("cached") else ""), owner)
            except Exception:
                pass
        def apply(job):
            for clip in job["clips"]:
                if clip["id"] == clip_id:
                    clip.update(fields)
            return job
        self._mutate(owner, job_id, apply)

    def _download_gated(self, owner: str, job_id: str, clip: dict):
        """Gap sirf download request starts ke darmiyan 5-10s.

        Workers parallel download kar sakte hain, lekin har nayi request
        pichli request ke start se gap ke baad hi jati hai. Re-encode is
        gate se bahar hai, gap mein count nahi hota.
        """
        if self._extract is extract_clip:  # asal download; tests stub skip
            with self._gate_lock:
                wait = self._next_download_at - time.time()
                if wait > 0:
                    time.sleep(wait)
                self._next_download_at = time.time() + random.uniform(
                    *self.gap_seconds)
        return self._download_clip(owner, job_id, clip)

    def _download_clip(self, owner: str, job_id: str, clip: dict):
        """YouTube section download only. Returns raw path for the encode
        thread, or None when cached/failed/cancelled/test-stubbed."""
        target = self.cache_file(owner, clip["cache_key"])
        if target.is_file() and target.stat().st_size > 0 and _has_video_stream(target):
            self._set_clip(owner, job_id, clip["id"], state="done", progress=100,
                           cached=True, error="")
            return None
        self._set_clip(owner, job_id, clip["id"], state="running", progress=10)
        if self._extract is not extract_clip:  # tests stub _extract
            try:
                self._extract(clip, target, self.procs.setdefault(job_id, set()))
                self._set_clip(owner, job_id, clip["id"], state="done",
                               progress=100, cached=False, error="")
            except Exception as exc:
                self._set_clip(owner, job_id, clip["id"], state="failed",
                               progress=0, error=str(exc)[:300])
            return None
        raw = target.with_suffix(".raw.mp4")
        raw.unlink(missing_ok=True)
        started = time.time()
        try:
            job = self.get_job(owner, job_id)
            if job is None or job["cancelled"]:
                return None
            self._set_clip(owner, job_id, clip["id"], attempts=1, progress=10)
            download_section(clip, raw, self.procs.setdefault(job_id, set()))
        except Exception as exc:  # per-clip failure, queue continues
            raw.unlink(missing_ok=True)
            self._set_clip(owner, job_id, clip["id"], state="failed",
                           progress=0, error=str(exc)[:300],
                           download_seconds=round(time.time() - started, 1))
            return None
        self._set_clip(owner, job_id, clip["id"], progress=60,
                       download_seconds=round(time.time() - started, 1))
        return raw

    def _encode_clip(self, owner: str, job_id: str, clip: dict, raw: Path) -> None:
        """1080p30 re-encode, download/gap ke parallel thread mein.

        Encode concurrency bhi parallel setting se bandhi hai taake
        decrease par workers asal mein kam hon.
        """
        with self._encode_cond:
            while self._encode_active >= self.parallel(owner):
                self._encode_cond.wait(timeout=0.5)
            self._encode_active += 1
        target = self.cache_file(owner, clip["cache_key"])
        started = time.time()
        try:
            self._set_clip(owner, job_id, clip["id"], progress=80)
            encode_clip_file(clip, raw, target,
                             self.procs.setdefault(job_id, set()))
            self._set_clip(owner, job_id, clip["id"], state="done",
                           progress=100, cached=False, error="",
                           encode_seconds=round(time.time() - started, 1))
        except Exception as exc:
            target.with_suffix(".part").unlink(missing_ok=True)
            self._set_clip(owner, job_id, clip["id"], state="failed",
                           progress=0, error=str(exc)[:300],
                           encode_seconds=round(time.time() - started, 1))
        finally:
            raw.unlink(missing_ok=True)
            with self._encode_cond:
                self._encode_active -= 1
                self._encode_cond.notify_all()

    def _run_clip(self, owner: str, job_id: str, clip: dict) -> None:
        raw = self._download_clip(owner, job_id, clip)
        if raw is not None:
            self._encode_clip(owner, job_id, clip, raw)

    # -- output --------------------------------------------------------
    def build_zip(self, owner: str, job_id: str) -> Path | None:
        job = self.get_job(owner, job_id)
        if job is None:
            return None
        folder = "Supporting" if job["kind"] == "supporting" else "B-Roll"
        done = [c for c in job["clips"] if c["state"] == "done"
                and self.cache_file(owner, c["cache_key"]).is_file()]
        if not done and not job.get("selected_json"):
            raise ClipError("No finished clips yet to download")
        report = {
            "job": job["label"], "kind": job["kind"], "state": job["state"],
            "total": len(job["clips"]), "done": len(done),
            "failed": [{"name": c["name"], "error": c["error"]}
                       for c in job["clips"] if c["state"] == "failed"],
            "cached": [c["name"] for c in done if c.get("cached")],
            "settings": {"height": 1080, "fps": 30, "parallel": self.parallel(owner), "clip_gap_seconds": list(CLIP_GAP_SECONDS),
                         "retries": RETRIES,
                         "mode": "Accurate" if job.get("source_type") == "json" else str((job.get("settings") or {}).get("cut") or "smart").title(),
                         **(job.get("settings") or {})},
            "selection": job.get("selection"),
            "source_failures": job.get("failures", []),
        }
        out = self.owner_dir(owner) / f"{job_id}.zip"
        tmp = out.with_suffix(".zip.part")
        with zipfile.ZipFile(tmp, "w", zipfile.ZIP_STORED) as archive:
            for clip in done:
                archive.write(self.cache_file(owner, clip["cache_key"]),
                              f"{folder}/{clip['name']}.mp4")
            if job.get("selected_json"):
                archive.writestr("selected-broll.json",
                                 json.dumps(job["selected_json"], indent=2))
            contact = job.get("contact_sheet")
            if contact and (self.owner_dir(owner) / contact).is_file():
                archive.write(self.owner_dir(owner) / contact,
                              "contact-sheet.jpg")
            archive.writestr("extraction-report.json", json.dumps(report, indent=2))
        tmp.replace(out)
        return out


def public_job(job: dict) -> dict:
    clips = job["clips"]
    done = sum(c["state"] == "done" for c in clips)
    selected = sum(c["state"] == "selected" for c in clips)
    if job.get("source_type") == "batch" and not job.get("analysis_done"):
        progress = job.get("analysis_progress", 0)
    elif clips:
        progress = round(100 * (done + selected) / len(clips))
    else:
        progress = 100 if job["state"] in ("done", "partial") else 0
    return {
        "id": job["id"], "label": job["label"], "kind": job["kind"],
        "state": job["state"], "created": job["created"], "updated": job["updated"],
        "source_type": job.get("source_type", "json"),
        "stage": job.get("stage", "Extracting"),
        "settings": job.get("settings", {}),
        "sources": job.get("sources", len({c["url"] for c in clips})),
        "selection": job.get("selection"),
        "failures": job.get("failures", []),
        "error": job.get("error", ""),
        "has_json": bool(job.get("selected_json")),
        "has_contact": bool(job.get("contact_sheet")),
        "auto_only": bool(job.get("auto_only")),
        "total": len(clips), "done": done,
        "failed": sum(c["state"] == "failed" for c in clips),
        "progress": progress,
        "clips": [{"id": c["id"], "name": c["name"], "url": c["url"],
                   "start": c["start"], "end": c["end"], "mode": c["mode"],
                   "state": c["state"], "progress": c["progress"],
                   "error": c["error"], "cached": c.get("cached", False),
                   "category": c.get("category", ""), "score": c.get("score")}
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


def extract_command(ffmpeg: str, clip: dict, raw: Path, part: Path) -> list[str]:
    """1080p30 CFR encode; Audio off = no audio track at all."""
    duration = clip["end"] - clip["start"]
    cmd = [ffmpeg, "-y", "-v", "error", "-i", str(raw),
           "-map", "0:v:0", "-t", f"{duration:.3f}",
           "-vf", "scale=1920:1080:force_original_aspect_ratio=decrease,"
                  "pad=1920:1080:(ow-iw)/2:(oh-ih)/2,fps=30,format=yuv420p",
           "-c:v", "libx264", "-preset", "veryfast", "-crf", "18"]
    if clip.get("audio", True):
        cmd += ["-map", "0:a?", "-c:a", "aac", "-b:a", "160k"]
    else:
        cmd += ["-an"]
    cmd += ["-movflags", "+faststart", "-f", "mp4", str(part)]
    return cmd


def _has_video_stream(path: Path) -> bool:
    """True sirf jab file mein asal video stream ho (audio-only reject)."""
    ffprobe = shutil.which("ffprobe") or ("/usr/bin/ffprobe"
                                           if Path("/usr/bin/ffprobe").is_file() else None)
    if not ffprobe:
        return False
    try:
        out = subprocess.run(
            [ffprobe, "-v", "error", "-select_streams", "v:0",
             "-show_entries", "stream=codec_type", "-of", "csv=p=0", str(path)],
            capture_output=True, text=True, timeout=60)
    except (OSError, subprocess.TimeoutExpired):
        return False
    return "video" in out.stdout


def encode_clip_file(clip: dict, raw: Path, target: Path, procs: set) -> None:
    """Exact 1080p30 CFR H.264/AAC re-encode of a downloaded section."""
    ffmpeg = shutil.which("ffmpeg") or ("/usr/bin/ffmpeg"
                                         if Path("/usr/bin/ffmpeg").is_file() else None)
    if not ffmpeg:
        raise ClipError("ffmpeg is not installed on the server")
    if not _has_video_stream(raw):
        raise ClipError("Downloaded section has no video stream (audio-only); clip failed")
    part = target.with_suffix(".part")
    part.unlink(missing_ok=True)
    try:
        _run(extract_command(ffmpeg, clip, raw, part), procs)
        if not part.is_file() or part.stat().st_size == 0:
            raise ClipError("Encode produced no file")
        if not _has_video_stream(part):
            raise ClipError("Encoded clip has no video stream; clip failed")
        part.replace(target)
    finally:
        part.unlink(missing_ok=True)


def extract_clip(clip: dict, target: Path, procs: set) -> None:
    """Proxy-routed section download, then re-encode. JSON clips Accurate
    (exact timestamps); Smart sirf Auto Select analysis ke liye hai."""
    raw = target.with_suffix(".raw.mp4")
    raw.unlink(missing_ok=True)
    try:
        try:
            download_section(clip, raw, procs)
        except DownloadError as exc:
            raise ClipError(str(exc)) from None
        encode_clip_file(clip, raw, target, procs)
    finally:
        raw.unlink(missing_ok=True)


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
            _STORE.recover_jobs()  # restart/deploy ke baad chalti jobs resume
        app.state.clip_extractor_store = _STORE
        return _STORE


def worker_health(parallel: int = PARALLEL_DEFAULT) -> dict:
    return {"yt_dlp": bool(yt_dlp_path()),
            "ffmpeg": bool(shutil.which("ffmpeg")
                           or Path("/usr/bin/ffmpeg").is_file()),
            "proxy": proxy_configured(),
            "parallel": parallel, "parallel_max": PARALLEL_MAX,
            "clip_gap_seconds": list(CLIP_GAP_SECONDS), "retries": RETRIES,
            "height": 1080}
