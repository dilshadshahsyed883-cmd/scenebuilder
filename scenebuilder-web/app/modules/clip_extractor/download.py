"""YouTube section download worker, adapted from ClipCutterWeb's proven
VPS pattern (app/modules/studio/youtube.py + proxy.py in the clipcutter
repo): proxy-routed yt-dlp, private 0600 config file, proxy env for the
subprocess, default then tv,web_safari client attempts, and sanitized
failure messages. Proxy credentials come only from the server
environment and never appear in argv, logs, errors or API responses.

Multiple proxies may be saved from the popup (one per line); each
YouTube download request takes the next proxy in rotation, and a
proxy-route failure tries the next saved proxy once (single-try per
proxy, yt-dlp retries stay 0).

Proxy resolution order (first hit wins):
0. Saved popup config (enabled list governs; disabled = no proxy)
1. CLIP_EXTRACTOR_PROXY_URL          (set in the VPS service env file)
2. CLIP_EXTRACTOR_PROXY_DB + CLIP_EXTRACTOR_PROXY_OWNER
   read the active profile from ClipCutterWeb's requests.sqlite3
   (youtube_proxy_profiles / youtube_proxy_selection), read-only.
3. HTTPS_PROXY / https_proxy already present in the service env.
No proxy configured = direct download (local dev only; VPS needs proxy).
"""
from __future__ import annotations

import hashlib
import json
import os
import shlex
import shutil
import sqlite3
import subprocess
import sys
import tempfile
import threading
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


def resolve_proxies() -> list[str]:
    """All configured proxy URLs in saved order. Never log the values.

    A saved popup config governs: disabled means no proxy even if env
    vars exist; enabled uses the saved list (one or many)."""
    saved = load_proxy_config()
    if saved is not None:
        if not saved["enabled"]:
            return []
        urls = []
        for raw in saved["urls"]:
            try:
                urls.append(validate_proxy_url(raw))
            except DownloadError:
                continue
        if urls:
            return urls
        if saved["urls"]:
            return []
    direct = os.getenv("CLIP_EXTRACTOR_PROXY_URL", "").strip()
    if direct:
        try:
            return [validate_proxy_url(direct)]
        except DownloadError:
            pass
    from_db = _proxy_from_clipcutter_db()
    if from_db:
        return [from_db]
    for name in ("HTTPS_PROXY", "https_proxy", "HTTP_PROXY", "http_proxy"):
        value = os.getenv(name, "").strip()
        if value:
            try:
                return [validate_proxy_url(value)]
            except DownloadError:
                continue
    return []


_rotation_lock = threading.Lock()
_rotation_index = 0


def rotated_proxies() -> list[str]:
    """Configured proxies rotated so each download request starts at
    the next proxy; the rest follow as failover order."""
    global _rotation_index
    urls = resolve_proxies()
    if len(urls) < 2:
        return urls
    with _rotation_lock:
        start = _rotation_index % len(urls)
        _rotation_index += 1
    return urls[start:] + urls[:start]


def resolve_proxy() -> str | None:
    """Next proxy in rotation, or None. Never log the value."""
    urls = rotated_proxies()
    return urls[0] if urls else None


def proxy_configured() -> bool:
    return bool(resolve_proxies())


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


def _attempt_config(work: Path, proxy: str, suffix: str = "") -> Path:
    config = work / f"yt-dlp{suffix}.conf"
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
            "--retries", "0", "--fragment-retries", "0",
            "--match-filter", "!is_live",
            "-f", "bv[height<=1080]+ba/b[height<=1080][vcodec!=none]/b[vcodec!=none]",
            "--download-sections", f"*{clip['start']}-{clip['end']}",
            "--force-keyframes-at-cuts", "--merge-output-format", "mp4",
            "-o", str(raw), "--", clip["url"]]
    return cmd


def _analysis_command(yt_dlp: str, url: str, raw: Path, seconds: int,
                      client: str, config: Path | None) -> list[str]:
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
            "--retries", "0", "--fragment-retries", "0",
            "--match-filter", "!is_live",
            "-f", "bv[height<=360]/b[height<=360][vcodec!=none]/bv/b[vcodec!=none]",
            "--download-sections", f"*0-{int(seconds)}",
            "--force-keyframes-at-cuts", "--merge-output-format", "mp4",
            "-o", str(raw), "--", url]
    return cmd


def download_analysis(url: str, raw: Path, seconds: int, procs: set) -> None:
    """Low-res (360p, no audio) analysis copy via the same proxy route."""
    _download_with_clients(
        lambda yt, client, config: _analysis_command(
            yt, url, raw, seconds, client, config), raw, procs)


# Failure kinds where another proxy route may succeed. The clip is
# still single-try per proxy: yt-dlp retries stay 0 and no proxy is
# tried twice for the same clip.
PROXY_FAILOVER_KINDS = ("proxy_auth", "transport", "rate", "auth",
                        "denied")


def _download_with_clients(build_cmd, raw: Path, procs: set) -> None:
    """Download one clip section to `raw` through the VPS proxy route.

    Each request starts at the next saved proxy (rotation). Attempts
    mirror ClipCutter: default client, then tv,web_safari. A
    proxy-route failure moves to the next saved proxy once.
    Subprocess output is captured privately and only a sanitized
    failure message escapes.
    """
    yt_dlp = yt_dlp_path()
    if not yt_dlp:
        raise DownloadError("yt-dlp is not installed on the server")
    candidates: list[str | None] = rotated_proxies() or [None]
    last_kind = "other"
    with tempfile.TemporaryDirectory(prefix="clip-extract-",
                                     dir=raw.parent) as td:
        work = Path(td)
        for index, proxy in enumerate(candidates):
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
            for client in ("default", "tv,web_safari"):
                raw.unlink(missing_ok=True)
                proc = subprocess.Popen(
                    build_cmd(yt_dlp, client, config),
                    stdin=subprocess.DEVNULL, stdout=subprocess.DEVNULL,
                    stderr=subprocess.PIPE, env=env)
                procs.add(proc)
                try:
                    _, stderr = proc.communicate(timeout=TIMEOUT)
                except subprocess.TimeoutExpired:
                    proc.kill()
                    raise DownloadError(
                        "YouTube download timed out; retry this clip"
                    ) from None
                finally:
                    procs.discard(proc)
                if proc.returncode == 0 and raw.is_file() \
                        and raw.stat().st_size:
                    return
                last_kind = failure_kind((stderr or b"")[-65536:].lower())
                if last_kind in ("proxy_auth", "transport", "rate"):
                    break  # route problem: second client will not help
            if last_kind not in PROXY_FAILOVER_KINDS:
                break  # unavailable/format: another proxy will not help
    raise DownloadError(ERROR_MESSAGES[last_kind])


def download_section(clip: dict, raw: Path, procs: set) -> None:
    """Proxy-routed exact section download (ClipCutter pattern)."""
    _download_with_clients(
        lambda yt, client, config: _command(yt, clip, raw, client, config),
        raw, procs)


# -- Proxy settings popup storage ---------------------------------------
# Saved by an admin from the Clip Extractor page into the server data
# root (never git): {"enabled": bool, "urls": [...]} mode 0600.
# Old single {"url": "..."} files still load as a one-proxy list.
# The saved value is write-only over HTTP: status responses carry only
# enabled/configured/source and a masked host:port.

def proxy_config_path() -> Path:
    raw = os.getenv("CLIP_EXTRACTOR_PROXY_CONFIG", "").strip()
    if raw:
        return Path(raw)
    root = os.getenv("CLIP_EXTRACTOR_DATA_ROOT", "").strip()
    base = Path(root) if root else Path(
        os.getenv("CONCAT_WEB_DATA_ROOT", "/var/lib/concat-web")) / "clip-extractor"
    return base / "proxy.json"


MAX_PROXIES = 50


def load_proxy_config() -> dict | None:
    try:
        data = json.loads(proxy_config_path().read_text())
    except (OSError, ValueError):
        return None
    if not isinstance(data, dict):
        return None
    urls = data.get("urls")
    if not isinstance(urls, list):
        urls = [data["url"]] if data.get("url") else []
    urls = [str(u).strip() for u in urls if str(u).strip()]
    return {"enabled": bool(data.get("enabled")),
            "url": urls[0] if urls else "", "urls": urls}


def save_proxy_config(enabled: bool, url) -> None:
    """Save one proxy (str) or many (list). Mode 0600, never shown."""
    urls = [url] if isinstance(url, str) and url.strip() else \
        [str(u).strip() for u in url if str(u).strip()] \
        if isinstance(url, (list, tuple)) else []
    path = proxy_config_path()
    path.parent.mkdir(parents=True, exist_ok=True, mode=0o700)
    fd = os.open(path, os.O_WRONLY | os.O_CREAT | os.O_TRUNC, 0o600)
    with os.fdopen(fd, "w") as handle:
        json.dump({"enabled": bool(enabled),
                   "url": urls[0] if urls else "", "urls": urls}, handle)
    path.chmod(0o600)


def parse_proxy_lines(raw) -> list[str]:
    """Validate popup input: list, or text with one proxy per line.

    Returns validated URLs, duplicates removed, order kept. Error
    names the line number only, never the value."""
    if isinstance(raw, (list, tuple)):
        lines = [str(x).strip() for x in raw]
    else:
        lines = [x.strip() for x in str(raw or "").splitlines()]
    urls: list[str] = []
    for number, line in enumerate(lines, 1):
        if not line:
            continue
        try:
            url = validate_proxy_url(line)
        except DownloadError as exc:
            raise DownloadError(f"Proxy line {number}: {exc}") from None
        if url not in urls:
            urls.append(url)
    if len(urls) > MAX_PROXIES:
        raise DownloadError(f"Maximum {MAX_PROXIES} proxies")
    return urls


def clear_proxy_config() -> None:
    proxy_config_path().unlink(missing_ok=True)


def validate_proxy_url(url: str) -> str:
    """Accept the formats proxy providers hand out, return a URL.

    http://user:pass@host:port  (also https/socks5)
    host:port:user:pass         (Decodo-style, password may contain ':')
    user:pass@host:port         (scheme assumed http)
    host:port                   (no auth)
    """
    from urllib.parse import quote, urlsplit
    import ipaddress
    url = (url or "").strip()
    error = DownloadError(
        "Proxy must look like host:port:user:pass or "
        "http://user:pass@host:port")
    if "://" not in url:
        if "@" in url:
            url = "http://" + url
        else:
            parts = url.split(":", 3)
            if len(parts) == 4 and parts[1].isdigit():
                host, port, user, password = parts
                if not host or not user or not password:
                    raise error
                url = (f"http://{quote(user, safe='')}:"
                       f"{quote(password, safe='')}@{host}:{port}")
            elif len(parts) == 2 and parts[1].isdigit() and parts[0]:
                url = f"http://{parts[0]}:{parts[1]}"
            else:
                raise error
    parsed = urlsplit(url)
    try:
        port = parsed.port
    except ValueError:
        raise error from None
    if parsed.scheme not in ("http", "https", "socks5") or not parsed.hostname \
            or not port or not (1 <= port <= 65535):
        raise error
    host = parsed.hostname.lower()
    if host in ("localhost",) or host.endswith((".local", ".internal", ".lan")):
        raise DownloadError("Use a public proxy host")
    try:
        address = ipaddress.ip_address(host)
    except ValueError:
        pass
    else:
        if not address.is_global:
            raise DownloadError("Use a public proxy host")
    return url


def masked_proxy(url: str | None) -> str:
    if not url:
        return ""
    from urllib.parse import urlsplit
    parsed = urlsplit(url)
    if not parsed.hostname:
        return "configured"
    return f"{parsed.scheme}://{parsed.hostname}:{parsed.port or ''}".rstrip(":")


def proxy_status() -> dict:
    """Safe status for the popup: never includes credentials."""
    saved = load_proxy_config()
    if saved is not None:
        hosts = [masked_proxy(u) for u in saved["urls"]] \
            if saved["enabled"] else []
        return {"enabled": saved["enabled"],
                "configured": bool(saved["enabled"] and saved["urls"]),
                "source": "popup" if saved["urls"] else "popup-empty",
                "count": len(hosts), "hosts": hosts,
                "masked": hosts[0] if hosts else ""}
    env_url = os.getenv("CLIP_EXTRACTOR_PROXY_URL", "").strip()
    if env_url:
        return {"enabled": True, "configured": True, "source": "env",
                "count": 1, "hosts": [masked_proxy(env_url)],
                "masked": masked_proxy(env_url)}
    if _proxy_from_clipcutter_db():
        return {"enabled": True, "configured": True, "count": 1,
                "hosts": ["ClipCutter profile"],
                "source": "clipcutter-db", "masked": "ClipCutter profile"}
    for name in ("HTTPS_PROXY", "https_proxy", "HTTP_PROXY", "http_proxy"):
        if os.getenv(name, "").strip():
            return {"enabled": True, "configured": True, "source": "env",
                    "count": 1, "hosts": [masked_proxy(os.environ[name])],
                    "masked": masked_proxy(os.environ[name])}
    return {"enabled": False, "configured": False, "source": "none",
            "count": 0, "hosts": [], "masked": ""}


def test_proxy(url: str) -> str:
    """ClipCutter-style proxy test: exit IP via ipify, 10s timeout."""
    import ipaddress
    import urllib.request
    url = validate_proxy_url(url)
    opener = urllib.request.build_opener(
        urllib.request.ProxyHandler({"http": url, "https": url}))
    try:
        with opener.open("https://api.ipify.org", timeout=10) as response:
            data = response.read(129)
    except Exception:
        raise DownloadError(
            "Proxy test failed; verify proxy connectivity and credentials"
        ) from None
    if len(data) > 128:
        raise DownloadError("Proxy test failed; invalid response")
    try:
        address = ipaddress.ip_address(data.decode("ascii").strip())
    except (ValueError, UnicodeError):
        raise DownloadError("Proxy test failed; invalid response") from None
    if not address.is_global:
        raise DownloadError("Proxy test failed; invalid response")
    return str(address)
