"""Transcript auto-pull: YouTube caption tracks through the saved proxy.

One video per fresh yt-dlp connection. Saved proxies rotate per
video; a proxy-route failure tries the next saved proxy once
(single-try per proxy). A failed video lands in the failed list;
the batch always continues.
Proxy value follows the extractor pattern: private 0600 yt-dlp config
plus subprocess env, never argv, logs, errors or API responses.
Results cache per owner by video_id; force re-pulls.
"""
from __future__ import annotations

import html
import json
import os
import re
import secrets
import subprocess
import tempfile
import threading
import time
import zipfile
from pathlib import Path
from urllib.parse import parse_qs, urlsplit

from .core import data_root
from .webhook import emit as _webhook_emit
from .download import (CLIPCUTTER_RUNTIME, ERROR_MESSAGES,
                       PROXY_FAILOVER_KINDS, _attempt_config, deno_path,
                       failure_kind, rotated_proxies, yt_dlp_path)

MAX_URLS = 60
TIMEOUT = 180
_HOSTS = {"youtube.com", "www.youtube.com", "m.youtube.com",
          "music.youtube.com", "youtu.be", "www.youtu.be",
          "youtube-nocookie.com", "www.youtube-nocookie.com"}
_ID = re.compile(r"[A-Za-z0-9_-]{11}\Z")
_TAG = re.compile(r"<[^>]+>")
_CUE = re.compile(
    r"(\d+):(\d{2}):(\d{2})[.,]\d+\s*-->"
    r"|(\d+):(\d{2})[.,]\d+\s*-->")


class TranscriptError(ValueError):
    pass


def video_id(url) -> str:
    """YouTube video id from watch/shorts/live/embed/youtu.be URL."""
    if not isinstance(url, str) or not url.strip():
        raise TranscriptError("Empty URL")
    text = url.strip()
    if "://" not in text:
        text = "https://" + text
    parts = urlsplit(text)
    if parts.scheme not in ("http", "https") or \
            (parts.hostname or "").lower() not in _HOSTS:
        raise TranscriptError(f"Not a YouTube URL: {url.strip()[:80]}")
    candidate = ""
    path = [p for p in parts.path.split("/") if p]
    if (parts.hostname or "").lower().endswith("youtu.be"):
        candidate = path[0] if path else ""
    elif path and path[0] in ("shorts", "live", "embed", "v"):
        candidate = path[1] if len(path) > 1 else ""
    else:
        candidate = (parse_qs(parts.query).get("v") or [""])[0]
    if not _ID.fullmatch(candidate or ""):
        raise TranscriptError(f"No video id in URL: {url.strip()[:80]}")
    return candidate


def parse_urls(raw) -> list[dict]:
    """Accept {urls:[...]} list or newline text; dedupe by video id."""
    if isinstance(raw, str):
        items = [line.strip() for line in raw.splitlines() if line.strip()]
    elif isinstance(raw, list):
        items = raw
    else:
        raise TranscriptError("urls must be a list of YouTube URLs")
    if not items:
        raise TranscriptError("Paste at least one YouTube link")
    if len(items) > MAX_URLS:
        raise TranscriptError(f"Max {MAX_URLS} links per batch")
    seen, rows = set(), []
    for index, item in enumerate(items, 1):
        try:
            vid = video_id(item)
        except TranscriptError as exc:
            raise TranscriptError(f"Line {index}: {exc}") from None
        if vid in seen:
            continue
        seen.add(vid)
        rows.append({"url": f"https://www.youtube.com/watch?v={vid}",
                     "video_id": vid})
    return rows


def stamp(seconds: float) -> str:
    total = max(0, int(seconds))
    if total >= 3600:
        return f"[{total // 3600}:{total % 3600 // 60:02d}:{total % 60:02d}]"
    return f"[{total // 60:02d}:{total % 60:02d}]"


def _clean(pairs: list[tuple[float, str]]) -> str:
    lines, prev = [], ""
    for seconds, text in pairs:
        text = re.sub(r"\s+", " ", html.unescape(text)).strip()
        if not text or text == prev or prev.startswith(text):
            continue
        emit = text[len(prev) + 1:] if prev and \
            text.startswith(prev + " ") else text
        prev = text
        if emit:
            lines.append(f"{stamp(seconds)} {emit}")
    return "\n".join(lines)


def parse_json3(raw: str) -> str:
    data = json.loads(raw)
    pairs = []
    for event in data.get("events") or []:
        text = "".join(seg.get("utf8", "")
                       for seg in event.get("segs") or [])
        if text.strip():
            pairs.append(((event.get("tStartMs") or 0) / 1000, text))
    return _clean(pairs)


def parse_vtt(raw: str) -> str:
    pairs, seconds, buf = [], None, []

    def flush():
        if seconds is not None and buf:
            pairs.append((seconds, " ".join(buf)))

    for line in raw.splitlines():
        match = _CUE.search(line)
        if match:
            flush()
            buf = []
            if match.group(1) is not None:
                seconds = (int(match.group(1)) * 3600
                           + int(match.group(2)) * 60 + int(match.group(3)))
            else:
                seconds = int(match.group(4)) * 60 + int(match.group(5))
        elif seconds is not None and line.strip() and \
                not line.startswith(("WEBVTT", "Kind:", "Language:")):
            buf.append(_TAG.sub("", line).strip())
        elif not line.strip():
            flush()
            seconds, buf = None, []
    flush()
    return _clean(pairs)


def _command(yt_dlp: str, url: str, work: Path, client: str,
             config: Path | None) -> list[str]:
    cmd = [yt_dlp, "--ignore-config"]
    if config is not None:
        cmd += ["--config-locations", str(config)]
    if client != "default":
        cmd += ["--extractor-args", "youtube:player_client=" + client]
    deno = deno_path()
    if deno:
        cmd += ["--js-runtimes", "deno:" + deno]
    cmd += ["--no-playlist", "--no-cache-dir", "--no-progress",
            "--no-warnings", "--no-mtime", "--no-remote-components",
            "--no-plugin-dirs", "--socket-timeout", "30",
            "--retries", "0", "--match-filter", "!is_live",
            "--skip-download", "--write-subs", "--write-auto-subs",
            "--sub-langs", "en.*,en", "--sub-format", "json3/vtt/best",
            "--write-info-json",
            "-o", str(work / "%(id)s.%(ext)s"), "--", url]
    return cmd


def _pick_caption(work: Path, vid: str, info: dict) -> tuple[Path, str, str] | None:
    manual = set((info.get("subtitles") or {}).keys())
    auto = set((info.get("automatic_captions") or {}).keys())
    found = []
    for path in work.glob(vid + ".*"):
        if path.suffix not in (".json3", ".vtt"):
            continue
        lang = path.name[len(vid) + 1:-len(path.suffix)]
        kind = "manual" if lang in manual else "auto"
        rank = (0 if kind == "manual" else 1,
                {"en": 0, "en-US": 1, "en-GB": 2, "en-orig": 3}.get(lang, 4),
                0 if path.suffix == ".json3" else 1, len(lang))
        found.append((rank, path, lang, kind))
    if not found:
        return None
    found.sort(key=lambda row: row[0])
    _, path, lang, kind = found[0]
    if lang not in manual and lang not in auto and not manual and not auto:
        kind = "auto"
    return path, lang, kind


def fetch_transcript(url: str, attempt: int = 0) -> dict:
    """One fresh connection per proxy. Saved proxies rotate per video;
    a proxy-route failure tries the next saved proxy once."""
    vid = video_id(url)
    yt_dlp = yt_dlp_path()
    if not yt_dlp:
        raise TranscriptError("yt-dlp is not installed on the server")
    candidates: list[str | None] = rotated_proxies() or [None]
    client = "default" if attempt == 0 else "tv,web_safari"
    last_error = "Transcript pull failed"
    for index, proxy in enumerate(candidates):
        with tempfile.TemporaryDirectory(prefix="transcript-") as td:
            work = Path(td)
            config = (_attempt_config(work, proxy, f"-{index}")
                      if proxy else None)
            env = {"PATH": f"{CLIPCUTTER_RUNTIME}:/usr/bin:/bin",
                   "HOME": td, "XDG_CONFIG_HOME": td, "XDG_CACHE_HOME": td,
                   "LANG": "C.UTF-8"}
            if proxy:
                env.update({k: proxy for k in
                            ("HTTP_PROXY", "HTTPS_PROXY", "ALL_PROXY",
                             "http_proxy", "https_proxy", "all_proxy")})
                env["NO_PROXY"] = env["no_proxy"] = ""
            try:
                proc = subprocess.run(
                    _command(yt_dlp, url, work, client, config),
                    stdin=subprocess.DEVNULL, stdout=subprocess.DEVNULL,
                    stderr=subprocess.PIPE, env=env, timeout=TIMEOUT)
            except subprocess.TimeoutExpired:
                raise TranscriptError(
                    "Transcript pull timed out; retry this video") from None
            info = {}
            info_path = work / f"{vid}.info.json"
            if info_path.is_file():
                try:
                    info = json.loads(info_path.read_text(errors="replace"))
                except ValueError:
                    info = {}
            picked = _pick_caption(work, vid, info)
            if picked is None:
                stderr = (proc.stderr or b"")[-65536:].lower()
                if proc.returncode == 0 or b"no subtitles" in stderr or \
                        b"no automatic captions" in stderr:
                    raise TranscriptError(
                        "No English captions available for this video")
                kind = failure_kind(stderr)
                last_error = ERROR_MESSAGES[kind]
                if kind in PROXY_FAILOVER_KINDS and \
                        index + 1 < len(candidates):
                    continue  # next saved proxy, once
                raise TranscriptError(last_error)
            path, lang, kind = picked
            raw = path.read_text(errors="replace")
            try:
                text = parse_json3(raw) if path.suffix == ".json3" \
                    else parse_vtt(raw)
            except ValueError:
                raise TranscriptError(
                    "Caption file could not be parsed") from None
            if not text.strip():
                raise TranscriptError(
                    "No English captions available for this video")
            return {"video_id": vid, "title": str(info.get("title") or vid),
                    "url": f"https://www.youtube.com/watch?v={vid}",
                    "language": lang, "kind": kind, "text": text,
                    "fetched_at": int(time.time())}
    raise TranscriptError(last_error)


class TranscriptStore:
    """Per-owner transcript jobs + video_id cache under the data root."""

    def __init__(self, root: Path | None = None):
        self.root = Path(root) if root else data_root()
        self.lock = threading.RLock()
        self._fetch = fetch_transcript  # tests may replace

    def _dir(self, owner: str) -> Path:
        path = self.root / "owners" / owner / "transcripts"
        (path / "cache").mkdir(parents=True, exist_ok=True, mode=0o700)
        return path

    def _load_jobs(self, owner: str) -> list[dict]:
        try:
            data = json.loads((self._dir(owner) / "jobs.json").read_text())
            return data if isinstance(data, list) else []
        except (OSError, ValueError):
            return []

    def _save_jobs(self, owner: str, jobs: list[dict]) -> None:
        target = self._dir(owner) / "jobs.json"
        tmp = target.with_suffix(".tmp")
        tmp.write_text(json.dumps(jobs))
        tmp.replace(target)

    def _cache_path(self, owner: str, vid: str) -> Path:
        return self._dir(owner) / "cache" / f"{vid}.json"

    def _read_cache(self, owner: str, vid: str) -> dict | None:
        try:
            data = json.loads(self._cache_path(owner, vid).read_text())
            return data if data.get("text") else None
        except (OSError, ValueError):
            return None

    def _write_cache(self, owner: str, record: dict) -> None:
        target = self._cache_path(owner, record["video_id"])
        tmp = target.with_suffix(".tmp")
        tmp.write_text(json.dumps(record))
        tmp.replace(target)

    def create_job(self, owner: str, raw_urls, force: bool = False) -> dict:
        rows = parse_urls(raw_urls)
        job = {"id": secrets.token_hex(6), "state": "queued",
               "created_at": int(time.time()), "force": bool(force),
               "total": len(rows), "done": 0, "failed": 0,
               "items": [{**row, "status": "queued", "title": "",
                          "language": "", "kind": "", "error": "",
                          "cached": False} for row in rows]}
        with self.lock:
            jobs = self._load_jobs(owner)
            jobs.insert(0, job)
            self._save_jobs(owner, jobs[:50])
        threading.Thread(target=self._run, args=(owner, job["id"]),
                         daemon=True, name="transcript-pull").start()
        return job

    def get_job(self, owner: str, job_id: str) -> dict | None:
        if not re.fullmatch(r"[a-f0-9]{12}", job_id or ""):
            return None
        with self.lock:
            return next((j for j in self._load_jobs(owner)
                         if j["id"] == job_id), None)

    def _mutate(self, owner: str, job_id: str, fn) -> None:
        with self.lock:
            jobs = self._load_jobs(owner)
            for job in jobs:
                if job["id"] == job_id:
                    fn(job)
                    job["done"] = sum(1 for i in job["items"]
                                       if i["status"] == "done")
                    job["failed"] = sum(1 for i in job["items"]
                                         if i["status"] == "failed")
                    break
            self._save_jobs(owner, jobs)

    def _run(self, owner: str, job_id: str) -> None:
        job = self.get_job(owner, job_id)
        if not job:
            return
        self._mutate(owner, job_id,
                     lambda j: j.update(state="running"))
        for item in job["items"]:
            record, error = None, ""
            if not job["force"]:
                record = self._read_cache(owner, item["video_id"])
                if record:
                    record = {**record, "cached": True}
            if record is None:
                for attempt in (0,):  # single try, no retry
                    try:
                        record = self._fetch(item["url"], attempt)
                        error = ""
                        break
                    except Exception as exc:  # batch continues
                        error = str(exc)[:200] or "Transcript pull failed"
                if record is not None:
                    self._write_cache(owner, record)
                    record = {**record, "cached": False}

            def apply(j, vid=item["video_id"], record=record, error=error):
                for row in j["items"]:
                    if row["video_id"] != vid:
                        continue
                    if record:
                        row.update(status="done", title=record["title"],
                                   language=record["language"],
                                   kind=record["kind"], error="",
                                   cached=bool(record.get("cached")))
                    else:
                        row.update(status="failed", error=error)
            self._mutate(owner, job_id, apply)

        def finish(j):
            j["state"] = ("done" if j["failed"] == 0 else
                          "partial" if j["done"] else "failed")
        self._mutate(owner, job_id, finish)
        job = self.get_job(owner, job_id)
        if job:
            from datetime import datetime, timezone
            _webhook_emit(
                owner,
                "transcript.completed" if job["done"]
                else "transcript.failed",
                job_id, job["state"],
                {"total": job["total"], "succeeded": job["done"],
                 "failed": job["failed"]},
                created_at=datetime.fromtimestamp(
                    job["created_at"], timezone.utc).isoformat(),
                download_path=(
                    f"/api/clip-extractor/transcripts/{job_id}/zip"
                    if job["done"] else None))

    def result(self, owner: str, job_id: str) -> dict | None:
        job = self.get_job(owner, job_id)
        if not job:
            return None
        transcripts, failed = [], []
        for item in job["items"]:
            record = self._read_cache(owner, item["video_id"]) \
                if item["status"] == "done" else None
            if record:
                transcripts.append({**record, "cached": item["cached"]})
            elif item["status"] == "failed":
                failed.append({"video_id": item["video_id"],
                               "url": item["url"], "error": item["error"]})
        return {"job_id": job_id, "state": job["state"],
                "total": job["total"], "done": job["done"],
                "failed": job["failed"], "transcripts": transcripts,
                "failed_items": failed}

    def build_zip(self, owner: str, job_id: str) -> Path | None:
        result = self.result(owner, job_id)
        if not result or result["state"] in ("queued", "running"):
            return None
        out = self._dir(owner) / f"transcripts-{job_id}.zip"
        index = {k: v for k, v in result.items() if k != "transcripts"}
        index["transcripts"] = [
            {k: t[k] for k in ("video_id", "title", "url", "language",
                               "kind", "cached", "fetched_at")}
            for t in result["transcripts"]]
        with zipfile.ZipFile(out, "w", zipfile.ZIP_DEFLATED) as archive:
            for record in result["transcripts"]:
                header = (f"{record['title']}\n{record['url']}\n"
                          f"Language: {record['language']} "
                          f"({record['kind']})\n\n")
                archive.writestr(f"{record['video_id']}.txt",
                                 header + record["text"] + "\n")
            archive.writestr("index.json", json.dumps(index, indent=2))
        return out


def get_transcript_store(app) -> TranscriptStore:
    store = getattr(app.state, "transcript_store", None)
    if store is None:
        store = TranscriptStore()
        app.state.transcript_store = store
    return store
