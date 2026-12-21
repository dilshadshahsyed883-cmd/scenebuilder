"""Admin-only Cloud Render receiver, Media management and isolated SaladCloud config.

Safe contract: authenticated admin manages media; a separate rotating receiver token
permits chunked Salad output ingress. Local MP4 removal only follows successful
peer-authenticated canonical Bridge transfer AND matching remote length+MD5.
No OAuth credentials are created or copied into the Concat Web service.
"""
from __future__ import annotations
import hashlib
import hmac
import json
import os
import re
import secrets
import shutil
import sqlite3
import subprocess
import threading
from concurrent.futures import ThreadPoolExecutor
from contextlib import contextmanager
from pathlib import Path
from urllib.parse import urlsplit

import requests
from fastapi import HTTPException, Request
from starlette.concurrency import run_in_threadpool

from .cloud_render_production import ProductionQueue, Worker, WorkerWait
from .salad_idle import SaladIdleStop, group_path, SLUG
from .salad_worker import SaladAutoWorker, DEFAULTS, LIMITS, GROUP_KEYS

FPS_SETTINGS = {"fps_single_min": (35, 1, 1000), "fps_dual_min": (60, 1, 2000),
                "fps_poll_seconds": (300, 300, 3600), "fps_daily_cap": (250, 0, 250)}

CHUNK_MAX = 8 * 1024 * 1024
MEDIA_MAX = 20 * 1024 * 1024 * 1024
ID_RE = re.compile(r"^[A-Za-z0-9_-]{1,80}$")
SHA_RE = re.compile(r"^[0-9a-f]{64}$")
# The established Scene production uploader runs with this private writable HOME.
# Cloud Render must use the same rclone lookup context, not ubuntu's protected
# home; neither renderer nor web service can traverse it (ProtectHome=yes).
# Never read/copy/chmod/rotate OAuth material or alter any other service.
SCENE_WORKER_HOME = Path("/var/lib/fresh-website/scene-builder/worker-home")


def scene_rclone_env():
    """Resolve a canonical rclone identity that this *service user* can read.

    VPS_1 runs as a different Linux identity (vps1scene / ubuntu). Its private
    worker HOME is not automatically accessible to the isolated concatweb user.
    Prefer an explicitly configured, approved RCLONE_CONFIG when readable.
    Never copy credentials, chmod Scene paths, switch Linux users or silently
    discard an inaccessible explicit config (which could change Drive identity).
    """
    environment = os.environ.copy()
    configured = environment.get("RCLONE_CONFIG", "").strip()
    if configured:
        if not Path(configured).is_file() or not os.access(configured, os.R_OK):
            raise RcloneFailure(
                "config", 1,
                "canonical Drive Bridge configuration inaccessible to Concat service")
        return environment

    # Compatibility with VPS_1: reuse its worker HOME *only* if the isolated
    # service has actually been granted access to that existing config.
    existing = SCENE_WORKER_HOME / ".config" / "rclone" / "rclone.conf"
    if not existing.is_file() or not os.access(existing, os.R_OK):
        raise RcloneFailure(
            "config", 1,
            "Scene worker Drive Bridge configuration inaccessible to Concat service; "
            "configure an approved, readable RCLONE_CONFIG for this service")
    environment["HOME"] = str(SCENE_WORKER_HOME)
    environment["XDG_CONFIG_HOME"] = str(SCENE_WORKER_HOME / ".config")
    return environment


# The native Linux Concat source lock in main is authoritative.
# Dockerfile exists, but registry availability and runtime acceptance are unverified.
IMAGE = os.getenv("CLOUD_RENDER_GPU_IMAGE_REF", "")
GPU = {"image": IMAGE, "image_ready": False,
       "image_status": "EXPERIMENTAL — image build, GPU render and HTTP API acceptance pending",
       "recipe": "cloud_render/scenebuilder/gpu/Dockerfile",
       "source_lock": "cloud_render/scenebuilder/source.lock.json",
       "engine": "Concat v0.2.8 native Rust concat-cli + FFmpeg",
       "architecture": "linux/amd64", "gpu": "RTX 3060 Ti", "vram_gb": 8, "cpu": 4,
       "ram_gb": 8, "storage_gb": 30, "replicas": 1, "port": 8080, "codec": "h264_nvenc",
       "concurrency": 1, "render": "1080p H.264"}


def filename(name):
    result = re.sub(r"[^A-Za-z0-9_.() -]", "_", str(name or "").replace("\\", "/").split("/")[-1]).strip(" .")
    if not result.lower().endswith(".mp4") or len(result) > 150 or len(result) < 5:
        raise HTTPException(400, "Only a valid .mp4 filename is allowed")
    return result


def endpoint_url(value):
    value = str(value or "").strip().rstrip("/")
    if not value:
        return ""
    p = urlsplit(value)
    host = (p.hostname or "").lower()
    if (p.scheme != "https" or not host.endswith(".salad.cloud") or p.username or p.password
            or p.port not in (None, 443) or p.query or p.fragment or p.path not in ("", "/")):
        raise HTTPException(400, "Use the HTTPS SaladCloud gateway hostname only")
    return value


def worker_path(raw):
    value = str(raw or "")
    if not re.fullmatch(r"/[A-Za-z0-9/_-]{1,100}", value) or "//" in value or ".." in value:
        raise HTTPException(400, "Invalid worker path")
    return value


class RcloneFailure(RuntimeError):
    """Sanitized rclone error; raw stderr may contain sensitive URLs or tokens."""

    def __init__(self, operation, code, category):
        self.operation, self.code, self.category = operation, code, category
        super().__init__(f"Drive Bridge {operation} failed (exit {code}): {category}")


def classify_rclone_error(operation, returncode, stderr):
    msg = str(stderr or "").lower()[-8000:]
    # In the original VPS_1 module, every "permission denied" is labelled a
    # Google Drive *destination* error. Folder scans are reads, and local
    # rclone.conf permissions are a separate fault (issue #16).
    if ("permission denied" in msg or "access denied" in msg) and any(
            marker in msg for marker in (
                "rclone.conf", "config file", "configuration file",
                "failed to load config", "failed to read config")):
        cause = "local Drive Bridge configuration access denied to Concat service"
    elif any(x in msg for x in (
            "didn't find section in config file", "config file not found",
            "configuration file not found", "not found in config file", "unknown remote")):
        cause = "remote configuration unavailable to Concat service"
    elif any(x in msg for x in ("invalid_grant", "token has been expired",
            "token has been revoked", "failed to refresh token",
            "invalid credentials", "401 unauthorized")):
        cause = "Drive authentication expired or unauthorized"
    elif any(x in msg for x in ("insufficientpermissions", "insufficient permission",
            "permission denied", "access denied", "403 forbidden")):
        if operation in ("lsjson", "backend", "lsl", "lsf", "lsd"):
            cause = "Google Drive source item permission denied; check configured account access"
        else:
            cause = "Google Drive destination permission denied"
    elif any(x in msg for x in ("quota exceeded", "rate limit exceeded", "storage quota")):
        cause = "Google Drive quota or rate limit reached"
    elif any(x in msg for x in ("immutable", "file already exists", "destination already exists")):
        cause = "immutable destination already exists or conflicts"
    elif any(x in msg for x in ("connection timed out", "i/o timeout", "no such host",
            "network is unreachable", "connection refused", "tls handshake timeout")):
        cause = "network or DNS connectivity failure"
    elif operation in ("lsjson", "backend") and (returncode in (3, 4) or any(x in msg for x in
            ("directory not found", "object not found", "file not found",
             "doesn't exist", "404 not found", "error 404"))):
        cause = "remote_file_absent"
    elif returncode == 5:
        cause = "temporary remote failure"
    elif returncode == 7:
        cause = "fatal remote error"
    else:
        cause = "unclassified remote failure; check service-side rclone logs"
    return RcloneFailure(operation, returncode, cause)

class CloudRender:
    def __init__(self, root, tenant_key):
        if not re.fullmatch(r'[0-9a-f]{64}', tenant_key):
            raise ValueError('Invalid verified owner storage key')
        self.tenant_key = tenant_key
        self.root = Path(root)
        self.media = self.root / "media"
        self.staging = self.root / "incoming"
        for folder in (self.root, self.media, self.staging):
            if folder.is_symlink():
                raise RuntimeError("Cloud Render root cannot be a symlink")
            folder.mkdir(parents=True, exist_ok=True, mode=0o700)
            folder.chmod(0o700)
        self.path = self.root / "cloud_render.sqlite3"
        self.lock = threading.RLock()
        self.pool = ThreadPoolExecutor(max_workers=1, thread_name_prefix="cloud-render-drive")
        with self.connection() as con:
            con.execute("""CREATE TABLE IF NOT EXISTS files(
                id TEXT PRIMARY KEY, name TEXT NOT NULL, size INTEGER NOT NULL,
                received INTEGER NOT NULL DEFAULT 0, chunks INTEGER NOT NULL DEFAULT 0,
                sha256 TEXT NOT NULL, md5 TEXT NOT NULL DEFAULT '',
                state TEXT NOT NULL, drive_path TEXT NOT NULL DEFAULT '',
                error TEXT NOT NULL DEFAULT '', created_at TEXT NOT NULL DEFAULT CURRENT_TIMESTAMP
            )""")
            if "owner_key" not in {r[1] for r in con.execute("PRAGMA table_info(files)")}:
                con.execute("ALTER TABLE files ADD COLUMN owner_key TEXT NOT NULL DEFAULT ''")
            con.execute("UPDATE files SET owner_key=? WHERE owner_key=''", (self.tenant_key,))
            con.execute("CREATE TABLE IF NOT EXISTS config(key TEXT PRIMARY KEY, val TEXT NOT NULL)")
            con.execute("INSERT OR IGNORE INTO config(key,val) VALUES('auto_upload','0')")
            con.execute("INSERT OR IGNORE INTO config(key,val) VALUES('priority','high')")
            con.execute("INSERT OR IGNORE INTO config(key,val) VALUES('render_concurrency','1')")
            con.execute("INSERT OR IGNORE INTO config(key,val) VALUES('health_path','/health/ready')")
            con.execute("INSERT OR IGNORE INTO config(key,val) VALUES('timeout','300')")
            con.execute("INSERT OR IGNORE INTO config(key,val) VALUES('auto_shutdown','0')")
            con.execute("INSERT OR IGNORE INTO config(key,val) VALUES('idle_timeout_minutes','5')")
            con.execute("INSERT OR IGNORE INTO config(key,val) VALUES('salad_idle_since','0')")
            con.execute("INSERT OR IGNORE INTO config(key,val) VALUES('salad_idle_status','disabled')")
            con.execute("INSERT OR IGNORE INTO config(key,val) VALUES('salad_idle_attempt','0')")
            # A restarted web service must observe a fresh full idle timeout.
            self.put(con, "salad_idle_since", 0)
            if self.get(con, "salad_observed_status"):
                self.put(con, "salad_observed_status", "disconnected")
                self.put(con, "salad_idle_status", "waiting_for_worker")
            self.put(con, "salad_observed_poll_after", 0)
            con.execute("INSERT OR IGNORE INTO config(key,val) VALUES('receiver_token',?)",
                        (secrets.token_urlsafe(48),))
            con.execute("UPDATE files SET state='failed',error='Interrupted Drive transfer; retry' WHERE state='uploading'")
            pending = [r["id"] for r in con.execute("SELECT id FROM files WHERE state='queued'")]
        self.path.chmod(0o600)
        from .telemetry import Telemetry
        self.metrics = Telemetry(self)
        self.production = ProductionQueue(self, self.production_worker)
        self.salad_idle = SaladIdleStop(self)
        self.salad_worker = SaladAutoWorker(self)
        for job in pending:
            self.pool.submit(self._upload, job)

    @contextmanager
    def connection(self):
        con = sqlite3.connect(self.path, timeout=30)
        con.row_factory = sqlite3.Row
        try:
            yield con
            con.commit()
        except BaseException:
            con.rollback()
            raise
        finally:
            con.close()

    def get(self, con, key):
        row = con.execute("SELECT val FROM config WHERE key=?", (key,)).fetchone()
        return row["val"] if row else ""

    def put(self, con, key, val):
        con.execute("INSERT INTO config(key,val) VALUES(?,?) ON CONFLICT(key) DO UPDATE SET val=excluded.val",
                    (key, str(val)))

    def token_required(self, received):
        with self.connection() as con:
            expected = self.get(con, "receiver_token")
        if not received or not hmac.compare_digest(str(received), expected):
            raise HTTPException(401, "Invalid receiver token")

    def rotate_token(self):
        new = secrets.token_urlsafe(48)
        with self.lock, self.connection() as con:
            self.put(con, "receiver_token", new)
        return {"receiver_token": new, "warning": "Shown once; replace RENDER_OUTPUT_TOKEN in the Salad worker securely."}

    def salad_group_path(self, con):
        return group_path({key: self.get(con, key) for key in GROUP_KEYS})

    def config(self):
        with self.connection() as con:
            cfg = {k: self.get(con, k) for k in ("auto_upload","endpoint","priority","health_path","timeout","salad_key","worker_key","enabled","render_concurrency","auto_shutdown",
                "idle_timeout_minutes","salad_idle_status","salad_idle_since", *GROUP_KEYS)}
            lifecycle = self.salad_worker.snapshot(con)
            fps = {k: int(self.get(con, k) or default) for k, (default, _, _) in FPS_SETTINGS.items()}
            fps['fps_health_enabled'] = self.get(con, 'fps_health_enabled') != '0'
            fps['fps_diagnostics_allowed'] = os.environ.get('CONCAT_FPS_LOG_DIAGNOSTICS') == '1'
            fps['fps_recycle_allowed'] = fps['fps_diagnostics_allowed'] and os.environ.get('CONCAT_FPS_SAFE_RECYCLE') == '1'
        return {**GPU, **lifecycle, **fps, "concurrency": int(cfg["render_concurrency"] or "1"),
                "auto_upload": cfg["auto_upload"] == "1",
                "endpoint": cfg["endpoint"], "priority": cfg["priority"] or "high",
                "health_path": cfg["health_path"] or "/health/ready",
                "timeout": int(cfg["timeout"] or 300),
                "enabled": cfg["enabled"] == "1",
                "salad_key_saved": bool(cfg["salad_key"]),
                "worker_key_saved": bool(cfg["worker_key"]),
                "auto_shutdown": cfg["auto_shutdown"] == "1",
                "idle_timeout_minutes": int(cfg["idle_timeout_minutes"] or 5),
                "auto_shutdown_ready": bool(self.salad_idle.ready_config(cfg)),
                "salad_idle_status": cfg["salad_idle_status"] or "disabled",
                "salad_idle_since": int(cfg["salad_idle_since"] or 0),
                "drive_bridge_available": self.production.drive.available()}

    def save(self, obj):
        accepted = {"auto_upload","endpoint","priority","health_path","timeout","salad_key","worker_key","concurrency","auto_shutdown","idle_timeout_minutes", *DEFAULTS, *GROUP_KEYS, *FPS_SETTINGS, "fps_health_enabled"}
        if not isinstance(obj, dict) or set(obj) - accepted:
            raise HTTPException(400, "Unknown GPU configuration field")
        if "auto_shutdown" in obj and type(obj["auto_shutdown"]) is not bool:
            raise HTTPException(400, "Auto shutdown must be enabled or disabled")
        if "idle_timeout_minutes" in obj and (type(obj["idle_timeout_minutes"]) is not int
                or not 1 <= obj["idle_timeout_minutes"] <= 60):
            raise HTTPException(400, "Idle timeout must be a whole number from 1 to 60 minutes")
        if "auto_start" in obj and type(obj["auto_start"]) is not bool:
            raise HTTPException(400, "Auto worker must be enabled or disabled")
        if "fps_health_enabled" in obj and type(obj["fps_health_enabled"]) is not bool:
            raise HTTPException(400, "FPS health monitoring must be enabled or disabled")
        for key, (_, minimum, maximum) in FPS_SETTINGS.items():
            if key in obj and (type(obj[key]) is not int or not minimum <= obj[key] <= maximum):
                raise HTTPException(400, f"{key} must be a whole number from {minimum} to {maximum}")
        for key, (minimum, maximum) in LIMITS.items():
            if key in obj and (type(obj[key]) is not int or not minimum <= obj[key] <= maximum):
                raise HTTPException(400, f"{key} must be a whole number from {minimum} to {maximum}")
        for key in GROUP_KEYS:
            if key in obj and (not isinstance(obj[key], str) or
                               (obj[key] and not SLUG.fullmatch(obj[key]))):
                raise HTTPException(400, "Use valid Salad organization, project and group slugs")
        with self.lock, self.connection() as con:
            if 'auto_start' in obj:
                self.put(con, 'salad_manual_action', '')
                self.put(con, 'salad_mode_explicit', '1')
                self.put(con, 'salad_observed_poll_after', 0)
            for key in FPS_SETTINGS:
                if key in obj:
                    self.put(con, key, obj[key])
            if 'fps_health_enabled' in obj:
                self.put(con, 'fps_health_enabled', int(obj['fps_health_enabled']))
            for key in (*DEFAULTS, *GROUP_KEYS):
                if key in obj:
                    value = int(obj[key]) if key == "auto_start" else obj[key]
                    self.put(con, key, value)
            if "auto_shutdown" in obj:
                self.put(con, "auto_shutdown", int(obj["auto_shutdown"]))
            if "auto_start" in obj:
                if not obj['auto_start']:
                    self.put(con, 'auto_shutdown', 0)
                self.put(con, 'salad_idle_since', 0)
                self.put(con, 'salad_idle_attempt', 0)
            if "idle_timeout_minutes" in obj:
                self.put(con, "idle_timeout_minutes", obj["idle_timeout_minutes"])
            if "auto_shutdown" in obj or "idle_timeout_minutes" in obj:
                self.put(con, "salad_idle_since", 0)
                self.put(con, "salad_idle_attempt", 0)
                self.put(con, "salad_idle_status", "waiting_for_worker" if self.get(con, "auto_shutdown") == "1" or self.get(con, "auto_start") == "1" else "disabled")
            if "concurrency" in obj:
                if type(obj["concurrency"]) is not int or obj["concurrency"] not in (1, 2):
                    raise HTTPException(400, "Render concurrency must be exactly 1 or 2")
                self.put(con, "render_concurrency", obj["concurrency"])
            if "auto_upload" in obj:
                if type(obj["auto_upload"]) is not bool:
                    raise HTTPException(400, "auto_upload must be boolean")
                self.put(con, "auto_upload", int(obj["auto_upload"]))
            if "endpoint" in obj:
                endpoint = endpoint_url(obj["endpoint"])
                # Re-saving an unchanged endpoint (e.g. only concurrency
                # changed in GPU Config) must not disconnect a live worker.
                if endpoint != self.get(con, "endpoint"):
                    self.put(con, "endpoint", endpoint)
                    self.put(con, "enabled", "0")
            if "priority" in obj:
                if obj["priority"] not in ("low","medium","high"):
                    raise HTTPException(400, "Unsupported priority")
                self.put(con, "priority", obj["priority"])
            if "health_path" in obj:
                self.put(con, "health_path", worker_path(obj["health_path"]))
            if "timeout" in obj:
                try: timeout = int(obj["timeout"])
                except (TypeError, ValueError): raise HTTPException(400, "Invalid timeout") from None
                if not 10 <= timeout <= 1800:
                    raise HTTPException(400, "Timeout outside 10–1800 seconds")
                self.put(con, "timeout", timeout)
            for k in ("salad_key", "worker_key"):
                if obj.get(k):
                    value = str(obj[k])
                    if len(value) > 1024 or "\n" in value or "\r" in value:
                        raise HTTPException(400, "Invalid key")
                    self.put(con, k, value)
        if set(obj) & {"auto_shutdown", "idle_timeout_minutes", *DEFAULTS, *GROUP_KEYS}:
            self.production.wake.set()
        if "concurrency" in obj:
            # Apply immediately when the Salad worker is connected. If it is
            # offline, the persisted setting is synchronized at next dispatch.
            self.production.wake.set()
            sync = "pending"
            try:
                worker = self.production.worker_factory("")
                worker.timeout = min(worker.timeout, 10)
                worker.configure_concurrency(obj["concurrency"])
                sync = "applied"
            except WorkerWait:
                pass
            return {**self.config(), "concurrency_sync": sync}
        return self.config()

    def probe(self, connect=False):
        with self.connection() as con:
            url = endpoint_url(self.get(con, "endpoint"))
            path = self.get(con, "health_path") or "/health/ready"
            gateway = self.get(con, "salad_key")
            api = self.get(con, "worker_key")
        if not url:
            raise HTTPException(409, "SaladCloud endpoint is missing")
        headers = {"Accept": "application/json"}
        if gateway:
            headers["Salad-Api-Key"] = gateway
        if api:
            headers["Authorization"] = "Bearer " + api
        try:
            result = requests.get(url + path, headers=headers, timeout=15, allow_redirects=False)
            healthy = result.status_code == 200
            status = "online" if healthy else "http_" + str(result.status_code)
        except requests.RequestException:
            healthy, status = False, "unreachable"
        if connect:
            with self.connection() as con:
                self.put(con, "enabled", int(healthy))
        return {"ok": healthy, "status": status, "connected": healthy if connect else self.config()["enabled"]}

    def production_worker(self, pinned, *, require_enabled=True):
        with self.connection() as con:
            url = endpoint_url(self.get(con, "endpoint"))
            enabled = self.get(con, "enabled") == "1"
            token = self.get(con, "worker_key")
            gateway = self.get(con, "salad_key")
            health = worker_path(self.get(con, "health_path") or "/health/ready")
            timeout = int(self.get(con, "timeout") or 300)
        if pinned and url != pinned:
            raise WorkerWait("Restore the original GPU endpoint to recover or cancel this project.")
        if (require_enabled and not enabled) or not url or not token:
            raise WorkerWait("Enable a worker with its endpoint and renderer token in GPU Config.")
        return Worker(url, token, gateway, health, timeout)

    def production_received(self, job):
        with self.connection() as con:
            row = con.execute("SELECT output_sha FROM production_jobs WHERE remote_id=?", (job,)).fetchone()
            return bool(row and row["output_sha"])

    def publish_production(self, job, name, source, size, sha, md5):
        """Commit a verified pull to Media, including a racing push or restart."""
        name = filename(name)
        final = self.local(job)
        with self.lock, self.connection() as con:
            row = con.execute("SELECT state,size,sha256 FROM files WHERE id=?", (job,)).fetchone()
            if row and (row["size"] != size or row["sha256"] != sha):
                raise HTTPException(409, "Production MP4 disagrees with the existing Media record.")
            verified = con.execute("SELECT output_sha,owner_key FROM production_jobs WHERE remote_id=?", (job,)).fetchone()
            if verified and verified["output_sha"] == sha:
                return
            if row and row["state"] != "receiving":
                raise HTTPException(409, "Existing Media entry is not awaiting Production delivery.")
            if final.is_symlink():
                raise HTTPException(409, "Unsafe Production MP4 path.")
            if final.exists():
                # A process can stop after publishing the file and before
                # committing SQLite. Verify the existing file before adoption.
                with final.open("rb") as stream:
                    if final.stat().st_size != size or hashlib.file_digest(stream, "sha256").hexdigest() != sha:
                        raise HTTPException(409, "Production MP4 path is occupied.")
            else:
                os.replace(source, final)
            con.execute("""INSERT INTO files(id,name,size,received,sha256,md5,state,owner_key)
                           VALUES(?,?,?,?,?,?,'ready',?)
                           ON CONFLICT(id) DO UPDATE SET name=excluded.name,received=excluded.received,
                               md5=excluded.md5,state='ready',error='',owner_key=excluded.owner_key""",
                        (job,name,size,size,sha,md5,(verified["owner_key"] or self.tenant_key) if verified else self.tenant_key))
            con.execute("UPDATE production_jobs SET output_sha=?,output_size=? WHERE remote_id=?", (sha, size, job))
            (self.staging / (job + ".part")).unlink(missing_ok=True)
            auto = self.get(con, "auto_upload") == "1"
            if auto:
                con.execute("UPDATE files SET state='queued' WHERE id=?", (job,))
        if auto:
            self.pool.submit(self._upload, job)

    def disconnect(self):
        with self.lock, self.connection() as con:
            self.put(con, "enabled", "0")
            self.put(con, "production_queue", "paused")
        return {"ok": True}

    def local(self, job):
        if not ID_RE.fullmatch(str(job)):
            raise HTTPException(400, "Invalid job ID")
        return self.media / (job + ".mp4")

    def listing(self, owner=None):
        with self.connection() as con:
            rows = con.execute("SELECT id,name,size,received,state,drive_path,error,created_at,owner_key FROM files WHERE (? IS NULL OR owner_key=?) ORDER BY created_at DESC,id DESC LIMIT 500", (owner, owner)).fetchall()
            auto = self.get(con, "auto_upload") == "1"
        return {"items": [dict(r) for r in rows], "auto_upload": auto if owner is None else False}

    def require_media_owner(self, job, owner):
        if owner is not None:
            with self.connection() as con:
                if not con.execute("SELECT 1 FROM files WHERE id=? AND owner_key=?", (job, owner)).fetchone():
                    raise HTTPException(404, "File not found")

    def receive(self, job, index, data, *, name, size, sha):
        final = self.local(job)
        try: size, index = int(size), int(index)
        except (TypeError, ValueError): raise HTTPException(400, "Invalid chunk index or size") from None
        if not 0 < size <= MEDIA_MAX or index < 0 or index > 100000 or not SHA_RE.fullmatch(str(sha)):
            raise HTTPException(400, "Invalid size, index or SHA256")
        if not data or len(data) > CHUNK_MAX:
            raise HTTPException(413, "Chunk must be between 1 byte and 8 MiB")
        name = filename(name)
        part = self.staging / (job + ".part")
        auto = False
        with self.lock, self.connection() as con:
            production = con.execute("SELECT name,output_sha,output_size,owner_key FROM production_jobs WHERE remote_id=?",
                                     (job,)).fetchone()
            if production and production["output_sha"]:
                if production["output_sha"] != sha or production["output_size"] != size:
                    raise HTTPException(409, "Job upload metadata mismatch")
                return {"ok": True, "state": "ready", "received": size}
            if production:
                name = filename(Path(production["name"]).stem[:135] + ".mp4")
            row = con.execute("SELECT * FROM files WHERE id=?", (job,)).fetchone()
            if row is None:
                if index != 0:
                    raise HTTPException(409, "Start with chunk zero")
                con.execute("INSERT INTO files(id,name,size,sha256,state,owner_key) VALUES(?,?,?,?,?,?)",
                            (job,name,size,sha,"receiving",(production["owner_key"] or self.tenant_key) if production else self.tenant_key))
                row = con.execute("SELECT * FROM files WHERE id=?", (job,)).fetchone()
            if row["name"] != name or row["size"] != size or row["sha256"] != sha:
                raise HTTPException(409, "Job upload metadata mismatch")
            if row["state"] != "receiving":
                raise HTTPException(409, "Job is not receiving")
            if production and final.is_file() and not final.is_symlink():
                # Recover a final rename that reached disk before SQLite commit.
                md5 = self.verify_received_mp4(final, size, sha)
            else:
                if index < row["chunks"]:
                    return {"ok": True, "duplicate": True, "next_chunk": row["chunks"], "received": row["received"]}
                if index != row["chunks"] or part.is_symlink():
                    raise HTTPException(409, "Out-of-order or unsafe chunk")
                actual = part.stat().st_size if part.exists() else 0
                if production and actual > row["received"]:
                    # Discard a chunk written before an interrupted SQLite commit.
                    with part.open("r+b") as handle:
                        handle.truncate(row["received"])
                    actual = row["received"]
                if actual != row["received"] or actual + len(data) > size:
                    raise HTTPException(409, "Unexpected staged file length")
                with part.open("ab") as handle:
                    handle.write(data)
                    handle.flush()
                    os.fsync(handle.fileno())
                received = actual + len(data)
                con.execute("UPDATE files SET received=?,chunks=? WHERE id=?", (received,index+1,job))
                if received != size:
                    return {"ok": True, "state": "receiving", "received": received, "next_chunk": index+1}
                md5 = self.verify_received_mp4(part, size, sha)
                if final.exists() or final.is_symlink():
                    raise HTTPException(409, "Final media path is occupied")
                os.replace(part, final)
            con.execute("UPDATE files SET state='ready',received=?,md5=? WHERE id=?", (size,md5,job))
            auto = self.get(con, "auto_upload") == "1"
            if production:
                con.execute("UPDATE production_jobs SET output_sha=?,output_size=? WHERE remote_id=?", (sha, size, job))
                if auto:
                    con.execute("UPDATE files SET state='queued' WHERE id=?", (job,))
        if auto:
            if production:
                self.pool.submit(self._upload, job)
            else:
                self.queue(job)
        return {"ok": True, "state": "ready", "received": size, "auto_queued": auto}

    @staticmethod
    def verify_received_mp4(path, size, sha):
        digest, md5 = hashlib.sha256(), hashlib.md5(usedforsecurity=False)
        with path.open("rb") as handle:
            header = handle.read(12)
            if len(header) < 12 or header[4:8] != b"ftyp":
                raise HTTPException(422, "MP4 container signature invalid")
            handle.seek(0)
            for block in iter(lambda: handle.read(4 * 1024 ** 2), b""):
                digest.update(block)
                md5.update(block)
        if path.stat().st_size != size or digest.hexdigest() != sha:
            raise HTTPException(422, "MP4 size or SHA256 mismatch; staged copy retained")
        return md5.hexdigest()

    def rename(self, job, new_name):
        self.local(job)
        new_name = filename(new_name)
        with self.lock, self.connection() as con:
            row = con.execute("SELECT state,size FROM files WHERE id=?", (job,)).fetchone()
            if not row: raise HTTPException(404, "File not found")
            if row["state"] not in ("ready","failed"):
                raise HTTPException(409, "File busy or already delivered")
            con.execute("UPDATE files SET name=? WHERE id=?", (new_name,job))
        return {"ok": True}

    def delete(self, job):
        local = self.local(job)
        with self.lock, self.connection() as con:
            row = con.execute("SELECT state FROM files WHERE id=?", (job,)).fetchone()
            if not row: raise HTTPException(404, "File not found")
            if row["state"] in ("uploading","queued"):
                raise HTTPException(409, "Cannot delete during Drive transfer")
            source = self.staging / (job+".part") if row["state"] == "receiving" else local
            if source.is_symlink(): raise HTTPException(409, "Unsafe file path")
            source.unlink(missing_ok=True)
            con.execute("DELETE FROM files WHERE id=?", (job,))
        return {"ok": True}

    def queue(self, job):
        local = self.local(job)
        with self.lock, self.connection() as con:
            row = con.execute("SELECT state,size FROM files WHERE id=?", (job,)).fetchone()
            if not row: raise HTTPException(404, "File not found")
            if row["state"] not in ("ready","failed"):
                raise HTTPException(409, "File is not ready for upload")
            if local.is_symlink() or not local.is_file() or local.stat().st_size != row["size"]:
                raise HTTPException(409, "Local MP4 missing or changed")
            con.execute("UPDATE files SET state='queued',error='' WHERE id=?", (job,))
        self.pool.submit(self._upload, job)
        return {"ok": True, "state": "queued"}

    @staticmethod
    def execute(cmd, timeout=1200):
        operation = cmd[1] if len(cmd) > 1 else "command"
        # Same XDG/HOME config lookup as Scene's production worker.
        # Preserve rclone's command and checked transfer semantics.
        try:
            res = subprocess.run(cmd, capture_output=True, text=True, timeout=timeout,
                                 check=False, env=scene_rclone_env())
        except subprocess.TimeoutExpired:
            raise RuntimeError(f"Drive Bridge {operation} timed out; VPS original retained") from None
        except OSError:
            raise RuntimeError(f"Drive Bridge {operation} unavailable; VPS original retained") from None
        if res.returncode:
            raise classify_rclone_error(operation, res.returncode, res.stderr)
        return res.stdout

    def remote_stat(self, remote):
        try:
            return json.loads(self.execute(["rclone","lsjson",remote,"--stat","--hash"],60))
        except RcloneFailure as exc:
            if exc.operation == "lsjson" and exc.category == "remote_file_absent":
                return None
            raise
        except ValueError:
            raise RuntimeError("Drive Bridge lsjson returned invalid JSON; VPS original retained") from None

    def _upload(self, job):
        local = self.local(job)
        with self.lock, self.connection() as con:
            row = con.execute("SELECT * FROM files WHERE id=?", (job,)).fetchone()
            if not row or row["state"] != "queued":
                return
            con.execute("UPDATE files SET state='uploading' WHERE id=?", (job,))
        try:
            # Output delivery uses the existing canonical Scene identity over
            # the peer-authenticated Unix Bridge; never read or copy Scene
            # rclone credentials into this isolated Concat process.
            from .drive_socket import DriveSocket
            remote = DriveSocket(row["owner_key"] or self.tenant_key).upload_mp4(
                local, job=job, name=filename(row["name"]),
                size=row["size"], sha=row["sha256"], md5=row["md5"],
            )
            # Record the verified remote before attempting deletion, for crash recovery.
            with self.lock, self.connection() as con:
                con.execute("UPDATE files SET state='verified',drive_path=?,error='' WHERE id=?", (remote,job))
            if local.is_symlink():
                raise RuntimeError("Unsafe media path; cleanup refused")
            local.unlink()
            with self.lock, self.connection() as con:
                con.execute("UPDATE files SET state='delivered' WHERE id=?", (job,))
        except Exception as exc:
            with self.lock, self.connection() as con:
                con.execute("UPDATE files SET state='failed',error=? WHERE id=?",
                            (str(exc)[:250],job))


