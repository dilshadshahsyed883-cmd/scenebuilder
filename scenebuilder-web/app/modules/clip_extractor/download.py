"""YouTube section download worker, adapted from ClipCutterWeb's proven
VPS pattern (app/modules/studio/youtube.py + proxy.py in the clipcutter
repo): proxy-routed yt-dlp, private 0600 config file, proxy env for the
subprocess, default then tv,web_safari client attempts, and sanitized
failure messages. Proxy credentials come only from the server
environment and never appear in argv, logs, errors or API responses.

Proxy resolution order (first hit wins):
1. CLIP_EXTRACTOR_PROXY_URL          (set in the VPS service env file)
2. CLIP_EXTRACTOR_PROXY_DB + CLIP_EXTRACTOR_PROXY_OWNER
   read the active profile from ClipCutterWeb's requests.sqlite3
   (youtube_proxy_profiles / youtube_proxy_selection), read-only.
3. HTTPS_PROXY / https_proxy already present in the service env.
No proxy configured = direct download (local dev only; VPS needs proxy).
"""
from __future__ import annotations

import hashlib
import os
import shlex
import shutil
import sqlite3
import subprocess
import sys
import tempfile
from pathlib import Path
from urllib.parse import quote

CLIPCUTTER_RUNTIME = Path("/opt/clipcutter-ytdlp/bin")
TIMEOUT = 900


class DownloadError(RuntimeError):
    pass


def yt_dlp_path() -> str | None:
    candidate = CLIPCUTTER_RUNTIME / "yt-dlp"
    if candidate.is_file() and os.access(candidate, os.X_OK):
        return str(candidate)
    venv_bin = Path(sys.executable).parent / "yt-dlp"
    if venv_bin.is_file():
        return str(venv_bin)
    return shutil.which("yt-dlp")


def deno_path() -> str | None:
    candidate = CLIPCUTTER_RUNTIME / "deno"
    if candidate.is_file() and os.access(candidate, os.X_OK):
        return str(candidate)
    return shutil.which("deno")


def _proxy_from_clipcutter_db() -> str | None:
    db = os.getenv("CLIP_EXTRACTOR_PROXY_DB", "").strip()
    owner = os.getenv("CLIP_EXTRACTOR_PROXY_OWNER", "").strip()
    if not db:
        return None
    path = Path(db)
    if path.is_dir() and owner:  # data root given instead of db file
        path = (path / "studio"
                / hashlib.sha256(owner.encode()).hexdigest()
                / "requests.sqlite3")
    if not path.is_file():
        return None
    try:
        con = sqlite3.connect(f"file:{path}?mode=ro", uri=True, timeout=5)
        try:
            row = con.execute(
                "SELECT primary_id FROM youtube_proxy_selection WHERE id=1"
            ).fetchone()
            profile = None
            if row and row[0]:
                profile = con.execute(
                    "SELECT host,port,username,password FROM "
                    "youtube_proxy_profiles WHERE id=?", (row[0],)).fetchone()
            if profile is None:
                profile = con.execute(
                    "SELECT host,port,username,password FROM "
                    "youtube_proxy_profiles ORDER BY rowid LIMIT 1").fetchone()
        finally:
            con.close()
    except sqlite3.Error:
        return None
    if not profile:
        return None
    host, port, username, password = profile
    auth = (quote(username, safe="") + ":" + quote(password, safe="") + "@"
            if username else "")
    return f"http://{auth}{host}:{port}"


def resolve_proxy() -> str | None:
    """Return proxy URL from server env only. Never log the value."""
    direct = os.getenv("CLIP_EXTRACTOR_PROXY_URL", "").strip()
    if direct:
        return direct
    from_db = _proxy_from_clipcutter_db()
    if from_db:
        return from_db
    for name in ("HTTPS_PROXY", "https_proxy", "HTTP_PROXY", "http_proxy"):
        value = os.getenv(name, "").strip()
        if value:
            return value
    return None


def proxy_configured() -> bool:
    return resolve_proxy() is not None


def failure_kind(error: bytes) -> str:
    if any(x in error for x in (b"429", b"too many requests")):
        return "rate"
    if any(x in error for x in (b"407", b"proxy authentication")):
        return "proxy_auth"
    if b"403" in error:
        return "denied"
    if any(x in error for x in (b"tunnel connection failed",
                                b"unable to connect to proxy", b"proxyerror")):
        return "transport"
    if any(x in error for x in (b"sign in", b"not a bot", b"login")):
        return "auth"
    if any(x in error for x in (b"this video is unavailable",
                                b"video unavailable", b"private video")):
        return "unavailable"
    return "other"


ERROR_MESSAGES = {
    "rate": "YouTube rate limited this route; retry later",
    "proxy_auth": "YouTube proxy authentication rejected",
    "denied": "YouTube access denied; check source permissions",
    "transport": "YouTube proxy connection failed",
    "auth": "YouTube authentication required; this video cannot be "
            "downloaded without account access",
    "unavailable": "YouTube video unavailable; check source permissions",
    "other": "YouTube download failed or requested media format unavailable",
}


def _attempt_config(work: Path, proxy: str) -> Path:
    config = work / "yt-dlp.conf"
    fd = os.open(config, os.O_WRONLY | os.O_CREAT | os.O_EXCL, 0o600)
    with os.fdopen(fd, "w") as handle:
        handle.write("--proxy " + shlex.quote(proxy) + "\n")
    return config


def _command(yt_dlp: str, clip: dict, raw: Path, client: str,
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
            "--retries", "2", "--fragment-retries", "2",
            "--match-filter", "!is_live",
            "-f", "bv*[height<=1080]+ba/b[height<=1080]/b",
            "--download-sections", f"*{clip['start']}-{clip['end']}",
            "--force-keyframes-at-cuts", "--merge-output-format", "mp4",
            "-o", str(raw), "--", clip["url"]]
    return cmd


def download_section(clip: dict, raw: Path, procs: set) -> None:
    """Download one clip section to `raw` through the VPS proxy route.

    Attempts mirror ClipCutter: default client, then tv,web_safari.
    Subprocess output is captured privately and only a sanitized
    failure message escapes.
    """
    yt_dlp = yt_dlp_path()
    if not yt_dlp:
        raise DownloadError("yt-dlp is not installed on the server")
    proxy = resolve_proxy()
    last_kind = "other"
    with tempfile.TemporaryDirectory(prefix="clip-extract-",
                                     dir=raw.parent) as td:
        work = Path(td)
        config = _attempt_config(work, proxy) if proxy else None
        env = {"PATH": f"{CLIPCUTTER_RUNTIME}:/usr/bin:/bin",
               "HOME": td, "XDG_CONFIG_HOME": td, "XDG_CACHE_HOME": td,
               "LANG": "C.UTF-8"}
        if proxy:
            env.update({k: proxy for k in
                        ("HTTP_PROXY", "HTTPS_PROXY", "ALL_PROXY",
                         "http_proxy", "https_proxy", "all_proxy")})
            env["NO_PROXY"] = env["no_proxy"] = ""
        for client in ("default", "tv,web_safari"):
            raw.unlink(missing_ok=True)
            proc = subprocess.Popen(
                _command(yt_dlp, clip, raw, client, config),
                stdin=subprocess.DEVNULL, stdout=subprocess.DEVNULL,
                stderr=subprocess.PIPE, env=env)
            procs.add(proc)
            try:
                _, stderr = proc.communicate(timeout=TIMEOUT)
            except subprocess.TimeoutExpired:
                proc.kill()
                raise DownloadError(
                    "YouTube download timed out; retry this clip") from None
            finally:
                procs.discard(proc)
            if proc.returncode == 0 and raw.is_file() and raw.stat().st_size:
                return
            last_kind = failure_kind((stderr or b"")[-65536:].lower())
            if last_kind in ("proxy_auth", "transport", "rate"):
                break  # route problem: second client will not help
    raise DownloadError(ERROR_MESSAGES[last_kind])
