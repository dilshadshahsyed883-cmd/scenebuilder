"""Persistent, sequential Drive-to-Concat dispatch using the existing worker API."""
from __future__ import annotations

import fcntl
from concurrent.futures import ThreadPoolExecutor
import hashlib
import json
import logging
import os
import re
import shutil
import stat
import threading
import time
import uuid
import zipfile
from pathlib import Path
from urllib.parse import parse_qs, urlsplit

import requests

from .fps_job_identity import expected_frames
from fastapi import HTTPException

LOG = logging.getLogger(__name__)
MAX_ZIP = 4 * 1024 ** 3  # Concat GPU resumable upload limit
MAX_MANIFEST = 128 * 1024 ** 2
MAX_HYPERFRAMES_FILES = 10_000
MAX_HYPERFRAMES_BYTES = 100 * 1024 ** 3
MAX_BUNDLE_ENTRIES = 20_000 + MAX_HYPERFRAMES_FILES + 2
LEGACY_MANIFEST_LIMIT = 2 * 1024 ** 2
MODE = "cuda-hybrid-v1"
CHUNK = 8 * 1024 ** 2
DRIVE_ID = re.compile(r"[A-Za-z0-9_-]{1,200}")
SHA256 = re.compile(r"[0-9a-f]{64}")
TERMINAL = ("Completed", "Failed", "Cancelled")
GPU_ACTIVE = ("Waiting for Worker", "Uploading to GPU", "GPU Ready", "Rendering", "Delivering")
# Bound pending output storage without coupling delivery to render concurrency.
MAX_DELIVERY_BACKLOG = 2
INTAKE_RETRIES = 5
INTAKE_RETRY_DELAY = 30


class JobError(RuntimeError):
    pass


class WorkerWait(JobError):
    pass


class Checkpoint(Exception):
    pass


def drive_link(value):
    if not isinstance(value, str) or len(value) > 4096:
        raise JobError("Enter a Google Drive folder or ZIP file link.")
    try:
        url = urlsplit(value.strip())
        query = parse_qs(url.query, max_num_fields=24)
    except ValueError:
        raise JobError("Invalid Google Drive link.") from None
    if url.scheme != "https" or url.netloc.lower() != "drive.google.com":
        raise JobError("Use an HTTPS link from drive.google.com.")
    folder = re.fullmatch(r"/drive/(?:u/\d+/)?folders/([\w-]+)/?", url.path)
    file = re.fullmatch(r"/file/(?:u/\d+/)?d/([\w-]+)(?:/(?:view|preview|edit))?/?", url.path)
    ids = query.get("id", [])
    item = (folder or file).group(1) if folder or file else (
        ids[0] if url.path in ("/open", "/uc") and len(ids) == 1 else "")
    keys = query.get("resourcekey", [""])
    if not DRIVE_ID.fullmatch(item) or len(keys) != 1 or (keys[0] and not DRIVE_ID.fullmatch(keys[0])):
        raise JobError("Invalid Drive file ID or resource key.")
    return item, keys[0], bool(folder)


class DriveIntake:
    def __init__(self, execute):
        self.execute = execute

    @staticmethod
    def remote():
        remote = os.getenv("CLOUD_RENDER_DRIVE_REMOTE", "gdrive")
        if not re.fullmatch(r"[A-Za-z0-9_-]{1,40}", remote):
            raise JobError("Invalid canonical Drive Bridge remote.")
        return remote + ":"

    @staticmethod
    def resource_header(keys):
        return ["--header", "X-Goog-Drive-Resource-Keys: " + keys] if keys else []

    def discover(self, link):
        item, key, folder = drive_link(link)
        keys = f"{item}/{key}" if key else ""
        if not folder:
            return [(item, item + ".zip", keys, 0, "", "", "")]
        cmd = ["rclone", "lsjson", self.remote(), "--drive-root-folder-id", item,
               "--recursive", "--files-only", "--drive-skip-shortcuts", "--hash"]
        if key:
            cmd.extend(["--drive-resource-key", key])
        try:
            entries = json.loads(self.execute(cmd, 60))
        except ValueError:
            raise JobError("Drive Bridge returned an invalid folder listing.") from None
        if not isinstance(entries, list):
            raise JobError("Drive Bridge returned an invalid folder listing.")
        files = []
        for entry in entries:
            if not isinstance(entry, dict):
                continue
            file_id, name = entry.get("ID"), entry.get("Name")
            if (not isinstance(file_id, str) or not DRIVE_ID.fullmatch(file_id)
                    or not isinstance(name, str) or not name.lower().endswith(".zip")):
                continue
            hashes = entry.get("Hashes") or {}
            md5 = (hashes.get("MD5") or hashes.get("md5") or "").lower()
            file_key = entry.get("ResourceKey") or ""
            header = ",".join(filter(None, (keys, f"{file_id}/{file_key}" if DRIVE_ID.fullmatch(file_key) else "")))
            size = entry.get("Size")
            path = entry.get("Path")
            safe_path = isinstance(path, str) and all(part not in ("", ".", "..") for part in path.split("/"))
            files.append((file_id, name[:240], header, size if type(size) is int else 0, md5,
                          item, path if safe_path else ""))
        return files

    def download(self, row, destination):
        if row["drive_size"] > MAX_ZIP:
            raise JobError("ZIP exceeds the Concat worker's 4 GiB upload limit.")
        limit = min(MAX_ZIP, shutil.disk_usage(destination.parent).free - 5_000_000_000)
        if limit < max(1, row["drive_size"]):
            raise JobError("Insufficient VPS disk reserve for the ZIP.")
        # The destination is local and private. copyid resolves the exact Drive
        # file even when two folder children have the same display name.
        flags = ["--max-transfer", f"{limit}B", "--cutoff-mode", "CAUTIOUS",
                 "--multi-thread-streams", "0", "--low-level-retries", "3"]
        remote = self.remote()
        folder = row["folder_id"]
        target = destination
        if not folder:
            # A direct Drive link has no metadata in its URL. Let rclone use
            # the remote display name in a private one-file directory.
            target = destination.with_suffix(".download")
            if target.exists():
                shutil.rmtree(target)
            target.mkdir(mode=0o700)
        cmd = ["rclone", "backend", "copyid", remote, row["drive_id"],
               str(target) + ("" if folder else "/")]
        try:
            self.execute(cmd + flags + self.resource_header(row["resource_keys"]), 3600)
        except RuntimeError as exc:
            # Listing a keyed parent lets rclone learn each child's resource
            # key. A fallback by name is allowed only when the scan provided a
            # content checksum, which the queue verifies before dispatch.
            category = getattr(exc, "category", "")
            if not folder or not row["drive_path"] or not row["drive_md5"] or not (
                    "permission" in category or category == "remote_file_absent"):
                raise
            root_key = next((pair.split("/", 1)[1] for pair in row["resource_keys"].split(",")
                             if pair.startswith(folder + "/")), "")
            root_flags = ["--drive-root-folder-id", folder, "--drive-skip-shortcuts"]
            if root_key:
                root_flags.extend(["--drive-resource-key", root_key])
            self.execute(["rclone", "copyto", remote + row["drive_path"], str(destination)]
                         + flags + root_flags, 3600)
        if folder:
            return row["name"]
        try:
            files = [entry for entry in target.iterdir() if not entry.is_symlink() and entry.is_file()]
            if len(files) != 1:
                raise JobError("Drive Bridge did not return a single ZIP file.")
            os.replace(files[0], destination)
            return files[0].name[:240]
        finally:
            shutil.rmtree(target)



def _safe_hyperframes_path(value):
    """Accept only canonical project-relative POSIX paths from the ZIP manifest."""
    if (not isinstance(value, str) or not value or "\\" in value
            or "\x00" in value or ":" in value or value.startswith("/")):
        raise JobError("Unsafe HyperFrames workspace path.")
    parts = value.split("/")
    if any(part in ("", ".", "..") for part in parts):
        raise JobError("Unsafe HyperFrames workspace path.")
    return value


def _project_hyperframes_references(project):
    """Match the Desktop packer's active-timeline workspace reference contract."""
    timelines = project.get("timelines") or [project]
    if (not isinstance(timelines, list) or not timelines
            or not all(isinstance(timeline, dict) for timeline in timelines)):
        raise JobError("Invalid Concat project timelines.")
    active = next(
        (timeline for timeline in timelines if timeline.get("id") == project.get("activeTimelineId")),
        timelines[0],
    )
    clips = active.get("clips", [])
    if clips is None:
        clips = []
    if not isinstance(clips, list):
        raise JobError("Invalid native timeline clip list.")
    references = []
    for clip in clips:
        if not isinstance(clip, dict):
            raise JobError("Invalid native timeline clip.")
        if str(clip.get("kind", "")).lower() != "layer":
            continue
        extra = clip.get("extra")
        if extra is not None and not isinstance(extra, dict):
            raise JobError("Invalid native Layer metadata.")
        has_extra_reference = isinstance(extra, dict) and "hyperframesWorkspace" in extra
        has_top_level_reference = "hyperframesWorkspace" in clip
        if not has_extra_reference and not has_top_level_reference:
            continue

        raw_values = []
        if has_top_level_reference:
            raw_values.append(clip.get("hyperframesWorkspace"))
        if has_extra_reference:
            raw_values.append(extra.get("hyperframesWorkspace"))

        normalized = []
        for raw in raw_values:
            if not isinstance(raw, str) or not raw.strip():
                raise JobError("Native HyperFrames Layer has an empty workspace reference.")
            normalized.append(raw.strip())
        if len(set(normalized)) > 1:
            raise JobError("Native HyperFrames Layer has conflicting workspace references.")
        references.append(normalized[0])
    return references


def bundle_manifest(path):
    """Validate a Desktop Concat ZIP, including its complete HyperFrames source package."""
    try:
        with path.open("rb") as stream:
            # ZipFile loads the full central directory. Bound it before allocation,
            # including ZIP64 bundles and the additional HyperFrames source inventory.
            end = zipfile._EndRecData(stream)
        if (not end or end[zipfile._ECD_ENTRIES_TOTAL] > MAX_BUNDLE_ENTRIES
                or end[zipfile._ECD_SIZE] > 32 * 1024 ** 2):
            raise JobError("Invalid ZIP or oversized ZIP directory.")
        with zipfile.ZipFile(path) as archive:
            entries = archive.infolist()
            members = {entry.filename: entry for entry in entries}
            if len(entries) != len(members) or any(
                stat.S_ISLNK(entry.external_attr >> 16) or entry.flag_bits & 1 for entry in entries
            ):
                raise JobError("ZIP contains duplicate, linked, or encrypted entries.")
            if sum(entry.file_size for entry in entries) > 500 * 1024 ** 3:
                raise JobError("Concat ZIP exceeds the worker's extraction limit.")
            control_info = members.get("bundle.json")
            if control_info is None or control_info.file_size > 16 * 1024 ** 2:
                raise JobError("Concat bundle metadata is missing or too large.")
            control = json.loads(archive.read(control_info))
            if not isinstance(control, dict):
                raise JobError("Invalid Concat bundle metadata.")
            project_name = control["project_file"]
            refs = control["references"]
            if (type(control["version"]) is not int or control["version"] != 1
                    or project_name not in ("concat.json", "wolfcut.json")):
                raise JobError("Unsupported Concat ZIP format. Use Prepare ZIP Only in Concat.")
            if not isinstance(refs, list) or len(refs) > 20_000:
                raise JobError("Invalid Concat media references.")
            project_member = "project/" + project_name
            info = members.get(project_member)
            if info is None or not 0 < info.file_size <= MAX_MANIFEST:
                raise JobError(
                    f"Concat project manifest exceeds the {MAX_MANIFEST // (1024 ** 2)} MiB worker limit."
                )
            manifest = archive.read(info).removeprefix(b"\xef\xbb\xbf")
            project = json.loads(manifest)
            if not isinstance(project, dict):
                raise JobError("Invalid Concat project document.")
            media = project.get("media", [])
            if not isinstance(media, list):
                raise JobError("Invalid Concat project media list.")

            expected = {"bundle.json", project_member}
            # Each archive member is verified once even when several project
            # records intentionally refer to the same packaged media file.
            verified = {}
            for ref in refs:
                if not isinstance(ref, dict):
                    raise JobError("Concat ZIP has invalid media references.")
                member, index, digest, size = (
                    ref.get(key) for key in ("member", "index", "sha256", "size")
                )
                if (not isinstance(member, str)
                        or not re.fullmatch(r"media/[a-f0-9]{32}(?:\.[a-z0-9]{1,12})?", member)
                        or type(index) is not int or not 0 <= index < len(media)
                        or not isinstance(media[index], dict)
                        or not isinstance(digest, str) or not SHA256.fullmatch(digest)
                        or type(size) is not int or size < 0
                        or member not in members or size != members[member].file_size
                        or members[member].is_dir()
                        or verified.get(member, (digest, size)) != (digest, size)):
                    raise JobError("Concat ZIP has invalid media references.")
                verified[member] = (digest, size)
                expected.add(member)

            hyperframes = control.get("hyperframes")
            hyperframes_checksums = {}
            hyperframes_paths = set()
            total_hyperframes = 0
            if hyperframes is not None:
                if (not isinstance(hyperframes, dict)
                        or type(hyperframes.get("version")) is not int
                        or hyperframes.get("version") != 1
                        or hyperframes.get("workspace") != "HyperFrames"
                        or hyperframes.get("dependency_closure") != "static-local-v2"):
                    raise JobError("Unsupported HyperFrames workspace package.")
                source_files = hyperframes.get("files")
                if (not isinstance(source_files, list)
                        or not 0 < len(source_files) <= MAX_HYPERFRAMES_FILES):
                    raise JobError("Invalid HyperFrames source file list.")
                binding_count = hyperframes.get("binding_count", 0)
                if type(binding_count) is not int or not 0 <= binding_count <= 5000:
                    raise JobError("Invalid HyperFrames binding count.")

                for item in source_files:
                    if not isinstance(item, dict):
                        raise JobError("Invalid HyperFrames source reference.")
                    relative = _safe_hyperframes_path(item.get("path"))
                    member = item.get("member")
                    digest = item.get("sha256")
                    size = item.get("size")
                    entry = members.get(member) if isinstance(member, str) else None
                    if (member != "hyperframes/" + relative
                            or relative in hyperframes_paths
                            or not isinstance(digest, str) or not SHA256.fullmatch(digest)
                            or type(size) is not int or size < 0
                            or entry is None or entry.is_dir() or entry.file_size != size):
                        raise JobError("Invalid HyperFrames source member, size or checksum.")
                    hyperframes_paths.add(relative)
                    hyperframes_checksums[member] = (digest, size)
                    total_hyperframes += size
                    if total_hyperframes > MAX_HYPERFRAMES_BYTES:
                        raise JobError("HyperFrames source package exceeds 100 GiB.")
                    expected.add(member)

                linked_files = hyperframes.get("linked_files", [])
                if not isinstance(linked_files, list) or len(linked_files) > MAX_HYPERFRAMES_FILES:
                    raise JobError("Invalid HyperFrames linked media reference list.")
                for item in linked_files:
                    if not isinstance(item, dict):
                        raise JobError("Invalid HyperFrames linked media reference.")
                    relative = _safe_hyperframes_path(item.get("path"))
                    member = item.get("member")
                    digest = item.get("sha256")
                    size = item.get("size")
                    if (relative in hyperframes_paths
                            or not isinstance(member, str)
                            or not re.fullmatch(r"media/[a-f0-9]{32}(?:\.[a-z0-9]{1,12})?", member)
                            or member not in verified
                            or not isinstance(digest, str) or not SHA256.fullmatch(digest)
                            or type(size) is not int or size < 0
                            or verified[member] != (digest, size)):
                        raise JobError(
                            "HyperFrames linked asset does not match a verified media member."
                        )
                    hyperframes_paths.add(relative)
                    total_hyperframes += size
                    if total_hyperframes > MAX_HYPERFRAMES_BYTES:
                        raise JobError("HyperFrames source package exceeds 100 GiB.")
                if "index.html" not in hyperframes_paths:
                    raise JobError("HyperFrames package is missing index.html.")

            workspace_references = _project_hyperframes_references(project)
            if workspace_references and hyperframes is None:
                raise JobError(
                    "Native HyperFrames Layer references a workspace, but the GPU ZIP is missing its HyperFrames package."
                )
            if hyperframes is not None and not workspace_references:
                raise JobError(
                    "GPU ZIP contains HyperFrames files but no native Layer references that workspace."
                )
            if any(reference != "HyperFrames" for reference in workspace_references):
                raise JobError(
                    "Packaged HyperFrames workspace references must use the bundle-relative path 'HyperFrames'."
                )

            if expected != members.keys():
                raise JobError("Concat ZIP contains missing or unexpected files.")

            # Verify bytes, not only central-directory metadata. Linked files are
            # already covered by their referenced media checksum.
            for member, (digest, _size) in {**verified, **hyperframes_checksums}.items():
                actual = hashlib.sha256()
                with archive.open(member) as stream:
                    while block := stream.read(CHUNK):
                        actual.update(block)
                if actual.hexdigest() != digest:
                    if member.startswith("hyperframes/"):
                        raise JobError("HyperFrames source checksum mismatch.")
                    raise JobError("Concat ZIP media checksum mismatch.")
            return manifest
    except (zipfile.BadZipFile, KeyError, TypeError, ValueError, OSError, RecursionError, NotImplementedError):
        raise JobError("Invalid Concat ZIP. Use a bundle made with Prepare ZIP Only.") from None

class Worker:
    def __init__(self, endpoint, token, salad_key, health, timeout):
        self.endpoint, self.health, self.timeout = endpoint, health, timeout
        self.headers = {"Authorization": "Bearer " + token}
        if salad_key:
            self.headers["Salad-Api-Key"] = salad_key

    def request(self, method, path, *, missing=False, stream=False, headers=None, **kwargs):
        try:
            response = requests.request(method, self.endpoint + path,
                                        headers={**self.headers, **(headers or {})},
                                        allow_redirects=False, timeout=(10, self.timeout),
                                        stream=stream, **kwargs)
            if 200 <= response.status_code < 300 and stream:
                return response
            with response:
                code = response.status_code
                if code == 404 and missing:
                    return None
                if code in (401, 403, 408, 409, 425, 429) or code >= 500:
                    raise WorkerWait(f"Worker unavailable or busy (HTTP {code}).")
                if not 200 <= code < 300:
                    raise JobError(f"Worker rejected the request (HTTP {code}).")
                payload = response.json()
                if not isinstance(payload, dict):
                    raise JobError("Worker returned an invalid API response.")
                return payload
        except requests.exceptions.JSONDecodeError:
            raise JobError("Worker returned an invalid API response.") from None
        except requests.RequestException:
            raise WorkerWait("Worker connection interrupted. Retrying when available.") from None

    def configure_concurrency(self, value):
        """Configure render slots on the connected worker; no GPU-memory gating."""
        try:
            response = self.request("POST", "/api/config/concurrency",
                                    json={"concurrency": value})
        except JobError as exc:
            # Earlier workers are single-render only; preserve 1-job support.
            if value == 1 and "HTTP 404" in str(exc):
                return
            raise WorkerWait("Worker image does not support render concurrency 2; deploy the updated Concat worker.") from None
        if response.get("concurrency") != value:
            raise WorkerWait("Worker did not confirm the requested render concurrency.")
        return response

    def upload(self, job, path, size, digest, manifest, checkpoint, uploading, submit):
        checkpoint()
        self.request("GET", self.health)
        caps = self.request("GET", "/api/capabilities")
        # Earlier compatible CUDA workers validate manifests but do not
        # advertise their fixed 2 MiB validation limit.
        limit = caps.get("max_project_manifest_bytes", LEGACY_MANIFEST_LIMIT)
        if (caps.get("api_version") != 1 or caps.get("validation_version") != 1
                or 1 not in (caps.get("bundle_versions") or [])
                or MODE not in (caps.get("render_modes") or []) or type(limit) is not int or limit <= 0):
            raise JobError("Configured worker lacks the Concat CUDA hybrid upload and validation API.")
        if len(manifest) > limit:
            raise JobError(f"Project JSON exceeds this worker's {limit:,}-byte validation limit.")
        validation = self.request("POST", "/api/validate", data=manifest,
                                  headers={"Content-Type": "application/json"})
        if validation.get("ok") is not True:
            details = validation.get("errors") or ["Project is not CUDA compatible."]
            raise JobError(f"GPU compatibility check failed. {str(details[0])[:300]}")
        checkpoint()
        uploading()
        root = "/api/uploads/" + job
        session = self.request("POST", root, json={"size": size, "sha256": digest, "render_mode": MODE})
        chunk = session.get("chunk_size")
        count = (size + CHUNK - 1) // CHUNK
        uploaded = session.get("uploaded")
        if (session.get("render_mode") != MODE or session.get("size") != size
                or session.get("sha256") != digest or chunk != CHUNK
                or session.get("total_chunks") != count or not isinstance(uploaded, list)
                or any(type(index) is not int or not 0 <= index < count for index in uploaded)):
            raise JobError("Invalid worker upload session or chunk layout.")
        present = set(uploaded)
        with path.open("rb") as source:
            for index in range(count):
                checkpoint()
                if index in present:
                    continue
                source.seek(index * CHUNK)
                data = source.read(CHUNK)
                self.request("PUT", f"{root}/chunks/{index}", data=data, headers={
                    "Content-Type": "application/octet-stream",
                    "X-Content-SHA256": hashlib.sha256(data).hexdigest(),
                })
        submit()
        self.request("POST", root + "/complete")


class ProductionQueue:
    def __init__(self, manager, worker_factory):
        self.media = manager
        from .drive_socket import DriveSocket
        self.drive = DriveSocket(manager.tenant_key)
        self.worker_factory = worker_factory
        self.spool = manager.root / "production"
        if self.spool.is_symlink():
            raise RuntimeError("Cloud Render Production directory cannot be a symlink.")
        self.spool.mkdir(mode=0o700, exist_ok=True)
        self.wake = threading.Event()
        self.intake_wake = threading.Event()
        self.stop = threading.Event()
        self.thread = None
        self.intake_thread = None
        self.observation_cursor = 0
        self.pipeline_enabled = False
        self.transfer_pools = {}
        self.transfers = {}
        self.source_sync_lock = threading.Lock()
        with manager.connection() as con:
            con.execute("""CREATE TABLE IF NOT EXISTS production_jobs(
                id INTEGER PRIMARY KEY AUTOINCREMENT, remote_id TEXT NOT NULL UNIQUE,
                drive_id TEXT NOT NULL UNIQUE, name TEXT NOT NULL, resource_keys TEXT NOT NULL,
                drive_size INTEGER NOT NULL, drive_md5 TEXT NOT NULL,
                folder_id TEXT NOT NULL, drive_path TEXT NOT NULL,
                state TEXT NOT NULL DEFAULT 'Queued', error TEXT NOT NULL DEFAULT '',
                digest TEXT NOT NULL DEFAULT '', endpoint TEXT NOT NULL DEFAULT '',
                submitted_at INTEGER NOT NULL DEFAULT 0, cancel_requested INTEGER NOT NULL DEFAULT 0,
                rerender INTEGER NOT NULL DEFAULT 0, output_sha TEXT NOT NULL DEFAULT '',
                output_size INTEGER NOT NULL DEFAULT 0
            )""")
            columns = {row[1] for row in con.execute("PRAGMA table_info(production_jobs)")}
            for column in ("intake_retries", "intake_retry_at", "fps_expected_frames"):
                if column not in columns:
                    con.execute(f"ALTER TABLE production_jobs ADD COLUMN {column} INTEGER NOT NULL DEFAULT 0")
            con.execute("INSERT OR IGNORE INTO config VALUES('production_queue', 'stopped')")
            # Pre-split releases could wait for a worker BEFORE Drive download.
            # Revalidate their local ZIP (if present), otherwise fetch it.
            con.execute("""UPDATE production_jobs SET state='Queued'
                           WHERE state='Waiting for Worker' AND submitted_at=0""")
            # Older releases let later jobs start while an earlier retry was
            # cooling down. Keep the oldest in-progress job as the sole head,
            # retaining other jobs' retry budgets and original deadlines.
            con.execute("""UPDATE production_jobs SET state='Queued'
                WHERE state IN ('Downloading','Verifying ZIP','Retrying Drive')
                  AND id <> (SELECT id FROM production_jobs
                    WHERE state IN ('Downloading','Verifying ZIP','Retrying Drive')
                    ORDER BY id LIMIT 1)""")

    def start(self):
        self.stop.clear()
        self.media.metrics.start()
        self.thread = threading.Thread(target=self.run, name="cloud-render-production", daemon=True)
        self.intake_thread = threading.Thread(target=self.run_intake, name="cloud-render-drive-intake", daemon=True)
        self.intake_thread.start()
        self.thread.start()

    def close(self):
        self.stop.set()
        self.media.metrics.close()
        self.wake.set()
        self.intake_wake.set()
        if self.thread:
            self.thread.join(timeout=2)
        if self.intake_thread:
            self.intake_thread.join(timeout=2)

    def run(self):
        # The Scene web service normally runs one process. An OS lock also
        # prevents duplicate dispatch during overlapping process lifetimes.
        with (self.spool / ".dispatcher.lock").open("a") as lock:
            while not self.stop.is_set():
                try:
                    fcntl.flock(lock, fcntl.LOCK_EX | fcntl.LOCK_NB)
                    break
                except BlockingIOError:
                    self.stop.wait(2)
            # Keep the dispatcher flock until both transfer lanes have stopped.
            # No second process may resume the same upload or output pull.
            with ThreadPoolExecutor(max_workers=1, thread_name_prefix="concat-upload") as upload, \
                 ThreadPoolExecutor(max_workers=1, thread_name_prefix="concat-pull") as delivery:
                self.transfer_pools = {"upload": upload, "delivery": delivery}
                try:
                    while not self.stop.is_set():
                        try:
                            self.media.salad_worker.observe()
                            self.recover_stopped_reservations()
                            delay = self.tick()
                        except Exception:
                            LOG.exception("Cloud Render Production scheduler failed")
                            delay = 8
                        self.wake.wait(delay)
                        self.wake.clear()
                finally:
                    # Upload tasks never enqueue delivery work themselves.
                    upload.shutdown(wait=True)
                    delivery.shutdown(wait=True)
                    self.transfers.clear()
                    self.transfer_pools = {}

    def run_intake(self):
        # Separate lock/thread: a slow rclone download never consumes a GPU
        # render slot or blocks worker status polling, even across restarts.
        with (self.spool / ".intake.lock").open("a") as lock:
            while not self.stop.is_set():
                try:
                    fcntl.flock(lock, fcntl.LOCK_EX | fcntl.LOCK_NB)
                    break
                except BlockingIOError:
                    self.stop.wait(2)
            while not self.stop.is_set():
                try:
                    delay = self.tick_intake()
                except Exception:
                    LOG.exception("Cloud Render Drive intake failed")
                    delay = 8
                self.intake_wake.wait(delay)
                self.intake_wake.clear()

    def drive_source(self):
        with self.media.connection() as con:
            return {'link': self.media.get(con, 'production_drive_source')}

    def save_drive_source(self, obj):
        if not isinstance(obj, dict) or set(obj) != {'link'} or not isinstance(obj['link'], str):
            raise HTTPException(400, 'Provide a Google Drive folder or ZIP link')
        link = obj['link'].strip()
        try:
            drive_link(link)
        except JobError as exc:
            raise HTTPException(400, str(exc)) from None
        with self.media.lock, self.media.connection() as con:
            self.media.put(con, 'production_drive_source', link)
        return {'link': link}

    def sync_drive_source(self):
        if not self.source_sync_lock.acquire(blocking=False):
            raise HTTPException(409, 'Drive sync is already running')
        try:
            link = self.drive_source()['link']
            if not link:
                raise HTTPException(400, 'Save a Drive link before syncing')
            return {**self.scan(link), 'failed': 0}
        finally:
            self.source_sync_lock.release()

    def scan(self, link):
        try:
            candidates = self.drive.discover(link)
        except RuntimeError as exc:
            raise HTTPException(422, str(exc)) from None
        added = 0
        with self.media.lock, self.media.connection() as con:
            for drive_id, name, keys, size, md5, folder, path in candidates:
                row = con.execute("SELECT resource_keys FROM production_jobs WHERE drive_id=?", (drive_id,)).fetchone()
                if row:
                    # A rescanned direct link can supply a resource key that a
                    # folder listing did not expose, without creating a new job.
                    if keys and keys != row["resource_keys"]:
                        pairs = filter(None, (row["resource_keys"] + "," + keys).split(","))
                        merged = {pair.split("/", 1)[0]: pair for pair in pairs}
                        con.execute("UPDATE production_jobs SET resource_keys=? WHERE drive_id=?",
                                    (",".join(merged.values()), drive_id))
                    continue
                con.execute("""INSERT INTO production_jobs(
                    remote_id,drive_id,name,resource_keys,drive_size,drive_md5,folder_id,drive_path)
                    VALUES(?,?,?,?,?,?,?,?)""", (self.new_remote_id(), drive_id, name, keys, size, md5, folder, path))
                job_id = con.execute('SELECT last_insert_rowid()').fetchone()[0]
                self.media.metrics.state(con, job_id, 'Queued')
                added += 1
            # Scanning arms dispatch automatically, but never overrides a
            # deliberate Pause. Intake runs even while GPU is paused/stopped.
            if candidates and self.media.get(con, "production_queue") == "stopped":
                self.media.put(con, "production_queue", "running")
        self.intake_wake.set()
        self.wake.set()
        return {"added": added, "duplicates": len(candidates) - added}

    @staticmethod
    def new_remote_id():
        return "production-" + uuid.uuid4().hex

    def snapshot(self):
        with self.media.connection() as con:
            items = [dict(row) for row in con.execute(
                """SELECT p.id,p.name,p.state,p.error,p.cancel_requested,p.intake_retries,p.intake_retry_at,
                          p.remote_id,p.output_sha,p.output_size,
                          f.state AS media_state,f.size AS media_size,f.received AS media_received
                   FROM production_jobs p LEFT JOIN files f ON f.id=p.remote_id ORDER BY p.id""")]
            # Deferred legacy retries are queued, not active countdowns.
            for item in items:
                if item["state"] == "Delivering":
                    item["delivery_progress"] = self.delivery_progress(item)
                for field in ("remote_id", "output_sha", "output_size", "media_state", "media_size", "media_received"):
                    item.pop(field)
                if item["state"] == "Queued":
                    item["intake_retry_at"] = 0
                    item["error"] = ""
            concurrency = int(self.media.get(con, "render_concurrency") or "1")
            active = sum(item["state"] in GPU_ACTIVE for item in items)
            counts = {state: sum(item["state"] == state for item in items) for state in GPU_ACTIVE}
            intake = sum(item["state"] in ("Downloading", "Verifying ZIP") for item in items)
            ready = sum(item["state"] == "Ready for GPU" for item in items)
            return {"state": self.media.get(con, "production_queue"),
                    "concurrency": concurrency, "active": active,
                    "worker": self.media.salad_worker.snapshot(con),
                    "intake_active": intake, "ready_for_gpu": ready,
                    "rendering": counts["Rendering"], "gpu_ready": counts["GPU Ready"],
                    "uploading": counts["Uploading to GPU"] + counts["Waiting for Worker"],
                    "delivering": counts["Delivering"], "items": items}

    def control(self, action):
        state = {"start": "running", "pause": "paused", "resume": "running"}.get(action)
        if state is None:
            raise HTTPException(404, "Unknown queue action.")
        with self.media.lock, self.media.connection() as con:
            self.media.put(con, "production_queue", state)
            if state == "running" and self.media.get(con, "endpoint") and self.media.get(con, "worker_key"):
                self.media.put(con, "enabled", "1")
        self.wake.set()
        return {"state": state}

    def action(self, job, action):
        with self.media.lock, self.media.connection() as con:
            row = con.execute("SELECT * FROM production_jobs WHERE id=?", (job,)).fetchone()
            if row is None:
                raise HTTPException(404, "Project not found.")
            if action == "cancel" and row["state"] not in TERMINAL:
                if row["state"] in ("Queued", "Retrying Drive"):
                    self.clean_input(job)
                    con.execute("UPDATE production_jobs SET state='Cancelled',error='',intake_retry_at=0 WHERE id=?", (job,))
                else:
                    con.execute("UPDATE production_jobs SET cancel_requested=1,error='' WHERE id=?", (job,))
            elif action == "retry" and row["state"] == "Failed":
                if row["rerender"]:
                    con.execute("""UPDATE production_jobs SET remote_id=?,endpoint='',submitted_at=0,rerender=0
                                   WHERE id=?""", (self.new_remote_id(), job))
                con.execute("""UPDATE production_jobs SET state='Queued',error='',cancel_requested=0,
                               intake_retries=0,intake_retry_at=0 WHERE id=?""", (job,))
            elif action == "delete" and row["state"] in (*TERMINAL, "Queued"):
                self.clean_input(job)
                self.output_part(job).unlink(missing_ok=True)
                self.delivery_marker(job).unlink(missing_ok=True)
                con.execute("DELETE FROM production_jobs WHERE id=?", (job,))
            else:
                raise HTTPException(409, "This action is unavailable in the current project state.")
            saved = con.execute('SELECT state FROM production_jobs WHERE id=?', (job,)).fetchone()
            if saved:
                self.media.metrics.state(con, job, saved['state'])
        self.wake.set()
        self.intake_wake.set()
        return {"ok": True}

    def update(self, job, *, state, error="", **values):
        fields = {"state": state, "error": error, **values}
        assignment = ",".join(key + "=?" for key in fields)
        with self.media.lock, self.media.connection() as con:
            changed = con.execute("UPDATE production_jobs SET " + assignment + " WHERE id=?", (*fields.values(), job))
            if changed.rowcount:
                self.media.metrics.state(con, job, state)

    def archive(self, job):
        return self.spool / f"{job}.zip"

    def output_part(self, job):
        return self.spool / f"{job}.output.part"

    def delivery_marker(self, job):
        return self.spool / f"{job}.delivery-progress.json"

    def delivery_progress(self, item):
        """Read actual VPS bytes only. Push and pull are never added together."""
        def progress(source, received, total):
            if type(total) is not int or type(received) is not int or not 0 <= received <= total or total <= 0:
                return None
            return {"source": source, "received_bytes": received, "total_bytes": total}
        if item["output_sha"]:
            return progress("verified", item["output_size"], item["output_size"])
        try:
            marker = json.loads(self.delivery_marker(item["id"]).read_text(encoding="utf-8"))
            part = self.output_part(item["id"])
            if marker["remote_id"] == item["remote_id"] and not part.is_symlink():
                result = progress("pull", part.stat().st_size, marker["total_bytes"])
                if result is not None:
                    return result
        except (OSError, ValueError, KeyError, TypeError):
            pass
        if item["media_state"] == "receiving":
            return progress("push", item["media_received"], item["media_size"])
        return None

    def clean_input(self, job):
        self.archive(job).unlink(missing_ok=True)
        self.archive(job).with_suffix(".part").unlink(missing_ok=True)
        directory = self.archive(job).with_suffix(".download")
        if directory.exists():
            shutil.rmtree(directory)

    def recover_stopped_reservations(self):
        """A settled external stop invalidates only unsent GPU reservations."""
        with self.media.lock, self.media.connection() as con:
            if (self.transfers or self.media.get(con, 'salad_observed_status') != 'stopped'
                    or self.media.get(con, 'production_queue') != 'running'):
                return
            if con.execute("""SELECT 1 FROM production_jobs WHERE submitted_at>0
                    AND state IN ('Waiting for Worker','Uploading to GPU','GPU Ready','Rendering','Delivering') LIMIT 1""").fetchone():
                return  # Never reset a possibly submitted render or its output.
            for row in con.execute("""SELECT id FROM production_jobs WHERE submitted_at=0
                    AND cancel_requested=0 AND state IN ('Waiting for Worker','Uploading to GPU')""").fetchall():
                con.execute("UPDATE production_jobs SET state='Ready for GPU',error='' WHERE id=?", (row['id'],))
                self.media.metrics.state(con, row['id'], 'Ready for GPU')

    def tick(self):
        if self.pipeline_enabled or self.transfers:
            return self.tick_pipeline()
        with self.media.lock, self.media.connection() as con:
            # A cancellation must not power on an otherwise unused GPU.
            con.execute("""UPDATE production_jobs SET state='Cancelled',error=''
                WHERE cancel_requested=1 AND submitted_at=0
                  AND state IN ('Ready for GPU','Waiting for Worker')""")
            # GPU slots count only dispatched/waiting jobs, never Drive intake.
            active = con.execute("""SELECT * FROM production_jobs
                WHERE state IN ('Waiting for Worker','Uploading to GPU','GPU Ready','Rendering','Delivering')
                ORDER BY id""").fetchall()
            limit = int(self.media.get(con, "render_concurrency") or "1")
            if con.execute("SELECT 1 FROM production_jobs WHERE state NOT IN ('Completed','Failed','Cancelled') LIMIT 1").fetchone():
                self.media.put(con, "salad_idle_since", 0)
            row = None
            pending_intake = con.execute("""SELECT 1 FROM production_jobs
                WHERE state IN ('Queued','Downloading','Verifying ZIP','Retrying Drive') LIMIT 1""").fetchone()
            intake_blocks = bool(pending_intake and not self.media.salad_worker.can_dispatch_during_intake(con))
            if (not intake_blocks and len(active) < limit
                    and self.media.get(con, "production_queue") == "running"):
                ready = con.execute("SELECT 1 FROM production_jobs WHERE state='Ready for GPU' LIMIT 1").fetchone()
                permitted = not ready or self.media.salad_worker.ensure_ready(con)
            else:
                permitted = False
                if intake_blocks and self.media.get(con, "auto_start") == "1":
                    self.media.put(con, "salad_worker_status", "waiting_for_drive")
            if permitted and len(active) < limit and self.media.get(con, "production_queue") == "running":
                row = con.execute("SELECT * FROM production_jobs WHERE state='Ready for GPU' ORDER BY id LIMIT 1").fetchone()
                if row is not None:
                    con.execute("UPDATE production_jobs SET state='Waiting for Worker' WHERE id=?", (row["id"],))
                    self.media.metrics.state(con, row['id'], 'Waiting for Worker')
            if row is None and active:
                observable = [r for r in active if r["submitted_at"] or self.media.salad_worker.manual_dispatch_ready(con)]
                row = observable[self.observation_cursor % len(observable)] if observable else None
                self.observation_cursor += 1
            if con.execute("SELECT 1 FROM production_jobs WHERE state='Ready for GPU' LIMIT 1").fetchone():
                reason = ('drive_intake' if intake_blocks else
                          'render_capacity' if len(active) >= limit else
                          'queue_paused' if self.media.get(con, 'production_queue') != 'running' else
                          'worker_not_ready' if row is None else 'dispatch_or_observe')
                self.media.metrics.dispatch_reason(con, reason, pipeline=False)
        if row is None:
            # Delete only completed private copies, never Drive originals.
            for path in self.spool.glob("*.zip"):
                if path.stem.isascii() and path.stem.isdigit():
                    with self.media.connection() as con:
                        done = con.execute("SELECT 1 FROM production_jobs WHERE id=? AND state='Completed'",
                                           (int(path.stem),)).fetchone()
                    if done:
                        self.clean_input(int(path.stem))
            self.media.salad_idle.check()
            return 3
        return self.process_safe(row)

    def process_safe(self, row, *, observe_only=False, require_pipeline=False, delivery=None):
        try:
            if delivery is not None:
                worker, status = delivery
                self.pull(row, worker, status)
                self.finish(row["id"])
            else:
                self.process(row, observe_only=observe_only, require_pipeline=require_pipeline)
        except Checkpoint:
            if require_pipeline:
                with self.media.connection() as con:
                    saved = con.execute("SELECT submitted_at,cancel_requested FROM production_jobs WHERE id=?",
                                        (row["id"],)).fetchone()
                if saved and not saved["submitted_at"]:
                    self.update(row["id"], state="Cancelled" if saved["cancel_requested"] else "Ready for GPU")
            return 2
        except WorkerWait as exc:
            # An offline GPU must not hold a render slot before submission.
            # Already-submitted jobs keep their slot for status/delivery recovery.
            with self.media.connection() as con:
                saved = con.execute("SELECT submitted_at FROM production_jobs WHERE id=?", (row["id"],)).fetchone()
            pending = bool(saved and saved["submitted_at"])
            # Unknown remote state must keep its capacity reservation.
            state = ("Delivering" if delivery is not None or row["state"] == "Delivering" else row["state"] if observe_only
                     else "Waiting for Worker" if pending else "Ready for GPU")
            self.update(row["id"], state=state, error=str(exc)[:350])
        except (JobError, RuntimeError, HTTPException) as exc:
            self.update(row["id"], state="Failed", error=str(getattr(exc, "detail", str(exc)))[:350])
            return 0
        except OSError:
            LOG.exception("Cloud Render Production GPU operation failed")
            self.update(row["id"], state="Failed", error="VPS file operation failed. Check storage and retry.")
            return 0
        return 5

    def launch_transfer(self, lane, row, **kwargs):
        if lane in self.transfers:
            return False
        pool = self.transfer_pools.get(lane)
        if pool is None:
            # Deterministic offline scheduler tests do not start background threads.
            self.process_safe(row, **kwargs)
        else:
            future = pool.submit(self.process_safe, row, **kwargs)
            self.transfers[lane] = (row["id"], future)
            future.add_done_callback(lambda _: self.wake.set())
        return True

    def tick_pipeline(self):
        for lane, (_, future) in list(self.transfers.items()):
            if future.done():
                del self.transfers[lane]
                future.result()
        if not self.pipeline_enabled:
            return 1 if self.transfers else self.tick()
        in_flight = {job for job, _ in self.transfers.values()}
        with self.media.lock, self.media.connection() as con:
            # Do not publish cancellation while a transfer may still be writing.
            for row in con.execute("""SELECT id FROM production_jobs WHERE cancel_requested=1
                AND submitted_at=0 AND state IN ('Ready for GPU','Waiting for Worker','Uploading to GPU')"""):
                if row["id"] not in in_flight:
                    con.execute("UPDATE production_jobs SET state='Cancelled',error='' WHERE id=?", (row["id"],))
                    self.media.metrics.state(con, row["id"], "Cancelled")
            active = con.execute("""SELECT * FROM production_jobs WHERE state IN
                ('Waiting for Worker','Uploading to GPU','GPU Ready','Rendering','Delivering')
                ORDER BY id""").fetchall()
            if con.execute("SELECT 1 FROM production_jobs WHERE state NOT IN ('Completed','Failed','Cancelled') LIMIT 1").fetchone():
                self.media.put(con, "salad_idle_since", 0)
        # A slow upload or output pull never owns the status polling loop.
        # Poll already-submitted recovery rows too, including while paused.
        observed = [r for r in active if r["id"] not in in_flight and r["submitted_at"]]
        if observed:
            row = observed[self.observation_cursor % len(observed)]
            self.observation_cursor += 1
            self.process_safe(row, observe_only=True)
        if "upload" in self.transfers or self.stop.is_set():
            return 1
        with self.media.lock, self.media.connection() as con:
            running = self.media.get(con, "production_queue") == "running"
            active = con.execute("""SELECT * FROM production_jobs WHERE state IN
                ('Waiting for Worker','Uploading to GPU','GPU Ready','Rendering','Delivering')
                ORDER BY id""").fetchall()
        if not running:
            if not active and not self.transfers:
                self.media.salad_idle.check()
                return 3
            return 1
        with self.media.lock, self.media.connection() as con:
            # Pause/stop can race with the observer; recheck before reservation.
            if self.media.get(con, "production_queue") != "running":
                return 1
            active = con.execute("""SELECT * FROM production_jobs WHERE state IN
                ('Waiting for Worker','Uploading to GPU','GPU Ready','Rendering','Delivering')
                ORDER BY id""").fetchall()
            limit = int(self.media.get(con, "render_concurrency") or "1")
            # Recover a reserved upload before admitting another. A newly
            # uploaded ZIP counts as GPU Ready until remote running is observed.
            row = next((r for r in active if r["state"] in ("Waiting for Worker", "Uploading to GPU")
                        and r["id"] not in {job for job, _ in self.transfers.values()}), None)
            if row is not None and not self.media.salad_worker.manual_dispatch_ready(con):
                return 1
            if row is None:
                pending_intake = con.execute("""SELECT 1 FROM production_jobs WHERE state IN
                    ('Queued','Downloading','Verifying ZIP','Retrying Drive') LIMIT 1""").fetchone()
                outstanding = [r for r in active if r["state"] != "Delivering"]
                deliveries = sum(r["state"] == "Delivering" for r in active)
                # At most one extra queued/transfer job beyond render slots.
                # One preloaded job is sufficient; do not fill GPU storage.
                intake_blocks = bool(pending_intake and not self.media.salad_worker.can_dispatch_during_intake(con))
                if (not intake_blocks and len(outstanding) < limit + 1
                        and not any(r["state"] == "GPU Ready" for r in active)
                        and deliveries < MAX_DELIVERY_BACKLOG):
                    candidate = con.execute("SELECT * FROM production_jobs WHERE state='Ready for GPU' ORDER BY id LIMIT 1").fetchone()
                    if candidate is not None and self.media.salad_worker.ensure_ready(con):
                        row = candidate
                        con.execute("UPDATE production_jobs SET state='Waiting for Worker' WHERE id=?", (row["id"],))
                        self.media.metrics.state(con, row["id"], "Waiting for Worker")
                ready_exists = con.execute("SELECT 1 FROM production_jobs WHERE state='Ready for GPU' LIMIT 1").fetchone()
                if ready_exists:
                    reason = ('drive_intake' if intake_blocks else
                              'delivery_backlog' if deliveries >= MAX_DELIVERY_BACKLOG else
                              'preload_reserved' if any(r["state"] == "GPU Ready" for r in active) else
                              'render_capacity' if len(outstanding) >= limit + 1 else
                              'worker_not_ready' if row is None else 'dispatching')
                    self.media.metrics.dispatch_reason(con, reason, pipeline=True)
        if row is not None:
            self.launch_transfer("upload", row, require_pipeline=True)
        elif not active and not self.transfers:
            self.media.salad_idle.check()
            return 3
        return 1

    def tick_intake(self):
        from .drive_socket import RetryableDriveError
        with self.media.lock, self.media.connection() as con:
            # Do not skip a cooling-down head. Keep an already-started job
            # ahead of newly queued work (including manual retries).
            row = con.execute("""SELECT * FROM production_jobs
                WHERE state IN ('Queued','Downloading','Verifying ZIP','Retrying Drive')
                ORDER BY CASE WHEN state='Queued' THEN 1 ELSE 0 END, id LIMIT 1""").fetchone()
            if row is None:
                return 3
            remaining = row["intake_retry_at"] - time.time()
            if remaining > 0 and not row["cancel_requested"]:
                # A deferred retry from an older release becomes visible only
                # once it owns the intake lane. Its deadline is not reset.
                if row["state"] == "Queued":
                    con.execute("UPDATE production_jobs SET state='Retrying Drive' WHERE id=?", (row["id"],))
                    self.media.metrics.state(con, row["id"], "Retrying Drive")
                return min(3, remaining)
        try:
            self.prepare(row)
        except Checkpoint:
            with self.media.connection() as con:
                cancelled = con.execute("SELECT cancel_requested FROM production_jobs WHERE id=?", (row["id"],)).fetchone()
            if cancelled and cancelled["cancel_requested"]:
                self.clean_input(row["id"])
                self.update(row["id"], state="Cancelled")
            return 2
        except RetryableDriveError as exc:
            if row["intake_retries"] < INTAKE_RETRIES:
                self.update(row["id"], state="Retrying Drive", error=str(exc)[:350],
                            intake_retries=row["intake_retries"] + 1,
                            intake_retry_at=time.time() + INTAKE_RETRY_DELAY)
            else:
                self.update(row["id"], state="Failed",
                            error=f"Drive intake failed after {INTAKE_RETRIES} retries. {exc}"[:350],
                            intake_retry_at=0)
        except (JobError, RuntimeError, HTTPException) as exc:
            self.update(row["id"], state="Failed", error=str(getattr(exc, "detail", str(exc)))[:350])
        except OSError:
            LOG.exception("Cloud Render Drive intake I/O failed")
            self.update(row["id"], state="Failed", error="VPS Drive ZIP operation failed. Check storage and retry.")
        return 0

    def intake_checkpoint(self, job):
        # Intake is independent of GPU Pause and never requires a Salad worker.
        if self.stop.is_set():
            raise Checkpoint()
        with self.media.connection() as con:
            row = con.execute("SELECT cancel_requested,state FROM production_jobs WHERE id=?", (job,)).fetchone()
        if row is None or row["cancel_requested"] or row["state"] == "Cancelled":
            raise Checkpoint()

    def prepare(self, row):
        job = row["id"]
        self.intake_checkpoint(job)
        path = self.archive(job)
        if path.is_symlink():
            raise JobError("Unsafe local Concat ZIP path.")
        if not path.is_file():
            self.update(job, state="Downloading")
            part = path.with_suffix(".part")
            if part.is_symlink():
                raise JobError("Unsafe partial Concat ZIP path.")
            part.unlink(missing_ok=True)
            name = self.drive.download(row, part)
            self.intake_checkpoint(job)
            if not part.is_file() or not 0 < part.stat().st_size <= MAX_ZIP:
                raise JobError("Drive download is empty or exceeds the Concat ZIP size limit.")
            if row["drive_size"] > 0 and part.stat().st_size != row["drive_size"]:
                raise JobError("Drive ZIP size changed after the scan. Delete the job and scan again.")
            if row["drive_md5"]:
                with part.open("rb") as stream:
                    if hashlib.file_digest(stream, "md5").hexdigest() != row["drive_md5"]:
                        raise JobError("Drive ZIP content changed after the scan. Delete the job and scan again.")
            self.update(job, state="Verifying ZIP", name=name)
            frame_total = expected_frames(bundle_manifest(part)) or 0
            with part.open("rb") as stream:
                digest = hashlib.file_digest(stream, "sha256").hexdigest()
            if row["digest"] and digest != row["digest"]:
                raise JobError("Cached Concat ZIP SHA256 mismatch.")
            self.intake_checkpoint(job)
            os.replace(part, path)
        else:
            self.update(job, state="Verifying ZIP")
            if not 0 < path.stat().st_size <= MAX_ZIP:
                raise JobError("Cached Concat ZIP exceeds size limit.")
            frame_total = expected_frames(bundle_manifest(path)) or 0
            with path.open("rb") as stream:
                digest = hashlib.file_digest(stream, "sha256").hexdigest()
            if row["digest"] and digest != row["digest"]:
                raise JobError("Cached Concat ZIP SHA256 mismatch.")
        self.intake_checkpoint(job)
        with self.media.lock, self.media.connection() as con:
            current = con.execute("SELECT cancel_requested FROM production_jobs WHERE id=?", (job,)).fetchone()
            if current is None or current["cancel_requested"]:
                raise Checkpoint()
            same = con.execute("""SELECT 1 FROM production_jobs WHERE digest=? AND id<>?
                AND state NOT IN ('Failed','Cancelled')""", (digest, job)).fetchone()
            if same:
                raise JobError("An identical Concat ZIP is already in Production.")
            con.execute("UPDATE production_jobs SET state='Ready for GPU',digest=?,error='',intake_retry_at=0,fps_expected_frames=? WHERE id=?",
                        (digest, frame_total, job))
        self.wake.set()

    def checkpoint(self, job, *, submit=False):
        if self.stop.is_set():
            raise Checkpoint()
        with self.media.lock, self.media.connection() as con:
            row = con.execute("SELECT cancel_requested FROM production_jobs WHERE id=?", (job,)).fetchone()
            if row["cancel_requested"] or self.media.get(con, "production_queue") != "running":
                raise Checkpoint()
            if submit:
                con.execute("UPDATE production_jobs SET submitted_at=? WHERE id=?", (int(time.time()), job))

    def process(self, row, *, observe_only=False, require_pipeline=False):
        job, remote_id = row["id"], row["remote_id"]
        if row["cancel_requested"] and not row["submitted_at"]:
            self.update(job, state="Cancelled")
            return
        if self.media.production_received(remote_id):
            self.finish(job)
            return
        if not row["submitted_at"]:
            self.checkpoint(job)

        worker = self.worker_factory(row["endpoint"])
        with self.media.connection() as con:
            concurrency = int(self.media.get(con, "render_concurrency") or "1")
        if observe_only:
            worker.timeout = min(worker.timeout, 7)
        else:
            response = worker.configure_concurrency(concurrency)
            self.pipeline_enabled = isinstance(response, dict) and response.get("pipeline_version") == 1
        # Check before uploading or re-uploading. The same worker ID and
        # content checksum survive web restarts and ambiguous POST responses.
        if row["endpoint"]:
            status = worker.request("GET", "/api/jobs/" + remote_id, missing=True)
            if status is not None:
                if status.get("sha256") != row["digest"] or status.get("render_mode") != MODE:
                    raise JobError("Worker job identity does not match the saved Concat ZIP.")
                self.observe(row, worker, status, schedule_delivery=observe_only)
                return
        if row["cancel_requested"]:
            if time.time() - row["submitted_at"] >= max(30, worker.timeout):
                self.update(job, state="Cancelled")
            return

        if observe_only:
            # Reserve the existing job for the upload lane to reconcile later.
            self.update(job, state="Waiting for Worker")
            return
        if require_pipeline and not self.pipeline_enabled:
            raise WorkerWait("Worker image uses legacy scheduling. Retrying with its original concurrency limit.")
        # Drive intake already downloaded and SHA-verified this archive.
        # Never contact Drive or occupy a GPU slot to perform a download.
        self.checkpoint(job)
        path = self.archive(job)
        if not path.is_file() or path.is_symlink():
            raise JobError("Verified ZIP missing from VPS. Retry the job to recover it.")
        digest = row["digest"]
        if not digest:
            raise JobError("Verified ZIP SHA256 missing. Retry the job to verify again.")
        with path.open("rb") as stream:
            if hashlib.file_digest(stream, "sha256").hexdigest() != digest:
                raise JobError("Verified ZIP changed on VPS. Retry after restoring the source.")
        manifest = bundle_manifest(path)
        self.update(job, state="Waiting for Worker", digest=digest, fps_expected_frames=expected_frames(manifest) or 0)
        worker.upload(remote_id, path, path.stat().st_size, digest, manifest,
                      lambda: self.checkpoint(job),
                      lambda: self.update(job, state="Uploading to GPU", endpoint=worker.endpoint),
                      lambda: self.checkpoint(job, submit=True))
        self.update(job, state="GPU Ready" if self.pipeline_enabled else "Rendering")

    def observe(self, row, worker, status, *, schedule_delivery=False):
        job, remote_id = row["id"], row["remote_id"]
        self.media.metrics.observe(job, status)
        state = status.get("state")
        if state in ("queued", "running", "delivering"):
            visible = "Delivering" if state == "delivering" else (
                "GPU Ready" if state == "queued" and self.pipeline_enabled else "Rendering")
            self.update(job, state=visible)
            return
        if row["cancel_requested"]:
            self.update(job, state="Cancelled")
            return
        if state == "failed":
            error = str(status.get("error") or "GPU render failed. Check the Salad worker logs.")
            self.update(job, state="Failed", error=error[:350], rerender=1)
        elif state in ("rendered", "delivery_failed"):
            self.update(job, state="Delivering")
            if self.pipeline_enabled:
                if schedule_delivery:
                    self.launch_transfer("delivery", row, delivery=(worker, status))
            else:
                self.pull(row, worker, status)
                self.finish(job)
        elif state == "delivered":
            if not self.media.production_received(remote_id):
                raise JobError("Worker reports delivery, but the verified MP4 is missing from Cloud Render Media.")
            self.finish(job)
        else:
            raise JobError("Worker returned an unknown render state.")

    def pull(self, row, worker, status):
        remote_id, job = row["remote_id"], row["id"]
        size, sha = status.get("output_size"), status.get("output_sha256")
        if type(size) is not int or not 12 <= size <= 20 * 1024 ** 3 or not SHA256.fullmatch(str(sha)):
            raise JobError("Worker did not return a valid MP4 size and checksum.")
        path, marker = self.output_part(job), self.delivery_marker(job)
        if path.is_symlink() or marker.is_symlink():
            raise JobError("Unsafe production delivery staging file.")
        identity = {"remote_id": remote_id, "total_bytes": size, "sha256": sha}
        try:
            previous = json.loads(marker.read_text(encoding="utf-8"))
            if not isinstance(previous, dict):
                previous = {}
        except (OSError, ValueError):
            previous = {}
        # Only reuse bytes belonging to this exact immutable output.
        if not all(previous.get(k) == v for k, v in identity.items()) or (
                path.exists() and (not path.is_file() or path.stat().st_size > size)):
            path.unlink(missing_ok=True)
            marker.unlink(missing_ok=True)
            previous = {}
        offset = path.stat().st_size if path.exists() else 0
        if shutil.disk_usage(path.parent).free < size - offset + 5_000_000_000:
            raise JobError("Insufficient VPS disk reserve for the rendered MP4.")
        attempt = previous.get("attempt", 0)
        attempt = attempt + 1 if type(attempt) is int and attempt >= 0 else 1
        started = previous.get("started_at")
        if type(started) not in (int, float) or not 0 < started <= time.time():
            started = time.time()
        temporary = marker.with_suffix(".tmp")
        temporary.unlink(missing_ok=True)
        temporary.write_text(json.dumps({**identity, "attempt": attempt, "started_at": started}), encoding="utf-8")
        os.replace(temporary, marker)
        LOG.info("Production delivery job=%s attempt=%s resume_offset=%s total=%s", job, attempt, offset, size)
        def invalidate(message):
            path.unlink(missing_ok=True)
            marker.unlink(missing_ok=True)
            raise JobError(message)
        try:
            while offset < size:
                if self.stop.is_set():
                    raise Checkpoint()
                # Bounded responses avoid restarting a huge stream at the gateway.
                end = min(size, offset + 32 * 1024 ** 2) - 1
                response = worker.request("GET", "/api/jobs/" + remote_id + "/output",
                    stream=True, missing=True,
                    headers={"Range": f"bytes={offset}-{end}", "Accept-Encoding": "identity"})
                if response is None:
                    raise WorkerWait("Waiting for the worker to make the MP4 available.")
                with response:
                    code = response.status_code
                    if response.headers.get("Content-Encoding", "identity").lower() != "identity":
                        raise JobError("Worker returned an encoded MP4 response.")
                    if code == 206:
                        if response.headers.get("Content-Range") != f"bytes {offset}-{end}/{size}":
                            raise JobError("Worker returned an invalid MP4 Content-Range.")
                        position, expected = offset, end + 1
                    elif code == 200:
                        # Legacy worker or gateway ignores Range. Compare replayed
                        # prefix before appending, never truncate on a transient error.
                        position, expected = 0, size
                    else:
                        raise JobError("Worker returned an unexpected MP4 response.")
                    if "Content-Length" in response.headers and response.headers["Content-Length"] != str(expected - position):
                        raise JobError("Worker returned an invalid MP4 Content-Length.")
                    mismatch = False
                    with path.open("r+b" if path.exists() else "xb") as stream:
                        stream.seek(position)
                        for chunk in response.iter_content(CHUNK):
                            if self.stop.is_set():
                                raise Checkpoint()
                            if not chunk:
                                continue
                            if position + len(chunk) > expected:
                                raise JobError("Worker MP4 exceeded its declared response size.")
                            prefix = min(len(chunk), max(0, offset - position))
                            if prefix and stream.read(prefix) != chunk[:prefix]:
                                mismatch = True
                                break
                            if prefix < len(chunk):
                                stream.write(chunk[prefix:])
                            position += len(chunk)
                        stream.flush()
                        os.fsync(stream.fileno())
                    if mismatch:
                        invalidate("Worker MP4 replay differs from saved partial output.")
                    if position != expected:
                        raise WorkerWait("Worker MP4 response ended early. Retrying from saved bytes.")
                    offset = path.stat().st_size
        except requests.RequestException as exc:
            LOG.warning("Production delivery interrupted job=%s attempt=%s saved_bytes=%s reason=%s",
                        job, attempt, path.stat().st_size if path.exists() else 0, type(exc).__name__)
            raise WorkerWait("Worker MP4 transfer interrupted. Retrying from saved bytes.") from None
        except WorkerWait as exc:
            LOG.warning("Production delivery retry job=%s attempt=%s saved_bytes=%s reason=%s",
                        job, attempt, path.stat().st_size if path.exists() else 0, str(exc))
            raise
        # Rehash the complete staged file, including bytes from earlier attempts.
        digest, md5 = hashlib.sha256(), hashlib.md5(usedforsecurity=False)
        with path.open("rb") as stream:
            signature = stream.read(12)[4:8]
            stream.seek(0)
            while chunk := stream.read(CHUNK):
                digest.update(chunk)
                md5.update(chunk)
        if path.stat().st_size != size or digest.hexdigest() != sha:
            invalidate("Worker MP4 size or SHA256 verification failed.")
        if signature != b"ftyp":
            invalidate("Worker output does not have a valid MP4 signature.")
        elapsed = max(time.time() - started, 0.001)
        self.media.publish_production(remote_id, Path(row["name"]).stem[:135] + ".mp4",
                                      path, size, sha, md5.hexdigest())
        marker.unlink(missing_ok=True)
        try:
            self.media.metrics.event('delivery', {'source': 'VPS pull', 'delivery_bytes': size,
                'delivery_seconds': round(elapsed, 3), 'delivery_attempts': attempt,
                'delivery_bytes_per_second': round(size / elapsed, 2)}, job=job)
        except Exception:
            LOG.exception("Could not record verified delivery metrics")

    def finish(self, job):
        with self.media.lock, self.media.connection() as con:
            row = con.execute("SELECT cancel_requested,output_sha FROM production_jobs WHERE id=?", (job,)).fetchone()
            if not row["output_sha"]:
                raise JobError("Verified MP4 delivery was not recorded.")
            state = "Cancelled" if row["cancel_requested"] else "Completed"
            con.execute("UPDATE production_jobs SET state=?,error='' WHERE id=?", (state, job))
            self.media.metrics.state(con, job, state)
        if state == "Completed":
            self.clean_input(job)
        self.output_part(job).unlink(missing_ok=True)
        self.delivery_marker(job).unlink(missing_ok=True)
