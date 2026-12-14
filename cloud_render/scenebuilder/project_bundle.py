#!/usr/bin/env python3
"""Offline Concat project/media transfer. Never uploads or changes source files."""
from __future__ import annotations

import argparse
import hashlib
import json
import math
import os
import re
import shutil
import stat
import tempfile
import zipfile
from pathlib import Path, PurePosixPath
from html.parser import HTMLParser
from urllib.parse import unquote, urlsplit
import posixpath

# Works both as a Python module and when invoked directly as an offline CLI.
try:
    from cloud_render.scenebuilder.hybrid.contract import RENDER_CONTRACT_ID, RENDER_CONTRACT_VERSION, COMPOUND_BUNDLE_CONTRACT_VERSION, MASK_BUNDLE_CONTRACT_VERSION, COMPOUND_TIMING_BUNDLE_CONTRACT_VERSION
    from cloud_render.scenebuilder.hybrid.transition_sfx import project_transition_audio, local_sfx_available
except ModuleNotFoundError:
    from hybrid.contract import RENDER_CONTRACT_ID, RENDER_CONTRACT_VERSION, COMPOUND_BUNDLE_CONTRACT_VERSION, MASK_BUNDLE_CONTRACT_VERSION, COMPOUND_TIMING_BUNDLE_CONTRACT_VERSION
    from hybrid.transition_sfx import project_transition_audio, local_sfx_available

PROJECT_NAMES = ("concat.json", "wolfcut.json")
SAFE_MEDIA = re.compile(r"media/[a-f0-9]{32}(?:\.[a-z0-9]{1,12})?")
LIMIT = 500 * 1024 ** 3
# A bounded JSON budget permits large timelines without unbounded ZIP expansion.
MAX_PROJECT_MANIFEST_BYTES = 128 * 1024 * 1024
# Match the Windows offline verifier's bounded control manifest.
MAX_CONTROL_BYTES = 16 * 1024 * 1024
MAX_HYPERFRAMES_FILES = 10000
MAX_HYPERFRAMES_BYTES = 100 * 1024 ** 3
HYPERFRAMES_EXCLUDED_DIRS = {
    ".git", "node_modules", ".cache", "cache", "renders", "render",
    "tmp", "temp", ".browser", "browser", ".playwright", "playwright",
    "screenshots", "reports", "logs",
}
HYPERFRAMES_EXTENSIONS = {
    ".html", ".htm", ".css", ".js", ".mjs", ".cjs", ".json", ".webmanifest", ".xml", ".svg",
    ".png", ".jpg", ".jpeg", ".webp", ".gif", ".avif", ".bmp", ".tif", ".tiff", ".heic", ".ico",
    ".mp4", ".mov", ".webm", ".m4v", ".mkv", ".avi", ".mpg", ".mpeg", ".3gp",
    ".wav", ".mp3", ".ogg", ".flac", ".m4a", ".aac",
    ".ttf", ".otf", ".woff", ".woff2", ".eot",
    ".wasm", ".bin", ".gltf", ".glb", ".obj", ".mtl", ".hdr", ".exr", ".ktx2", ".basis",
    ".txt", ".csv", ".vtt", ".srt",
}
HYPERFRAMES_SECRET_SUFFIXES = {
    ".env", ".pem", ".key", ".p12", ".pfx", ".crt", ".log", ".tmp",
    ".bak", ".db", ".sqlite", ".zip", ".exe", ".dll", ".node",
}
HYPERFRAMES_SECRET_NAMES = {
    ".env", ".env.local", "credentials.json", "secrets.json",
    "token.json", "auth.json", "session.json",
}


class TransferError(ValueError):
    pass


def sha256(path: Path) -> str:
    h = hashlib.sha256()
    with path.open("rb") as stream:
        for part in iter(lambda: stream.read(1024 * 1024), b""):
            h.update(part)
    return h.hexdigest()


def _load_project(root: Path):
    for filename in PROJECT_NAMES:
        file = root / filename
        if file.is_file():
            # Read one bounded snapshot; the manifest may be saved again
            # while the bundle is being prepared.
            with file.open("rb") as stream:
                raw = stream.read(MAX_PROJECT_MANIFEST_BYTES + 1)
            size = len(raw)
            if not 0 < size <= MAX_PROJECT_MANIFEST_BYTES:
                raise TransferError(f"Concat project JSON must be 1-{MAX_PROJECT_MANIFEST_BYTES} bytes (got {size})")
            doc = json.loads(raw.decode("utf-8-sig"))
            if not isinstance(doc, dict) or not isinstance(doc.get("media", []), list):
                raise TransferError("Invalid Concat project media list")
            return filename, doc, raw
    raise TransferError("No concat.json or legacy wolfcut.json found")




def _project_timelines(project: dict):
    timelines = project.get("timelines")
    if isinstance(timelines, list) and timelines:
        usable = [item for item in timelines if isinstance(item, dict)]
        if not usable:
            raise TransferError("Invalid native project timelines")
        active_id = project.get("activeTimelineId")
        active = next((item for item in usable if item.get("id") == active_id), usable[0])
        return usable, active
    return [project], project


def _hyperframes_workspace_references(project: dict) -> list[str]:
    _, active_timeline = _project_timelines(project)
    references = []
    for timeline in [active_timeline]:
        clips = timeline.get("clips", [])
        if clips is None:
            continue
        if not isinstance(clips, list):
            raise TransferError("Invalid native timeline clip list")
        for clip in clips:
            if not isinstance(clip, dict):
                raise TransferError("Invalid native timeline clip")
            if str(clip.get("kind", "")).lower() != "layer":
                continue
            extra = clip.get("extra")
            if extra is not None and not isinstance(extra, dict):
                raise TransferError("Invalid native Layer metadata")

            has_top_level = "hyperframesWorkspace" in clip
            has_nested = isinstance(extra, dict) and "hyperframesWorkspace" in extra
            if not has_top_level and not has_nested:
                continue

            raw_values = []
            if has_top_level:
                raw_values.append(clip.get("hyperframesWorkspace"))
            if has_nested:
                raw_values.append(extra.get("hyperframesWorkspace"))

            normalized = []
            for raw in raw_values:
                if not isinstance(raw, str) or not raw.strip():
                    raise TransferError("Native HyperFrames Layer has an empty workspace reference")
                normalized.append(raw.strip())
            if len(set(normalized)) > 1:
                raise TransferError("Native HyperFrames Layer has conflicting workspace references")
            references.append(normalized[0])
    return references


def _rewrite_hyperframes_workspace_references(project: dict) -> None:
    _, active_timeline = _project_timelines(project)
    for timeline in [active_timeline]:
        for clip in timeline.get("clips", []) or []:
            if not isinstance(clip, dict) or str(clip.get("kind", "")).lower() != "layer":
                continue
            if "hyperframesWorkspace" in clip:
                clip["hyperframesWorkspace"] = "HyperFrames"
            extra = clip.get("extra")
            if isinstance(extra, dict) and "hyperframesWorkspace" in extra:
                extra["hyperframesWorkspace"] = "HyperFrames"


def _resolve_hyperframes_workspace(root: Path, project: dict) -> Path | None:
    references = _hyperframes_workspace_references(project)
    if not references:
        return None
    canonical_root = Path(root).resolve(strict=True)
    resolved = set()
    for raw in references:
        if "://" in raw or "\x00" in raw:
            raise TransferError("Native HyperFrames workspace reference is not a local project path")
        normalized = raw.replace("\\", "/")
        if any(part == ".." for part in normalized.split("/")):
            raise TransferError("Native HyperFrames workspace path escapes the project")
        candidate = Path(raw).expanduser()
        if not candidate.is_absolute():
            candidate = canonical_root / candidate
        if candidate.is_symlink():
            raise TransferError("Native HyperFrames workspace must not be a symlink")
        try:
            workspace = candidate.resolve(strict=True)
        except OSError:
            raise TransferError("Native HyperFrames Layer references a missing workspace") from None
        if not workspace.is_dir() or not workspace.is_relative_to(canonical_root):
            raise TransferError("Native HyperFrames workspace must resolve inside the project folder")
        current = candidate
        while current != canonical_root and current != current.parent:
            if current.is_symlink():
                raise TransferError("Native HyperFrames workspace path contains a symlink")
            current = current.parent
        resolved.add(workspace)
    if len(resolved) != 1:
        raise TransferError("Active project layers reference multiple HyperFrames workspaces; one project-local workspace is supported")
    return next(iter(resolved))


class _HyperFramesMounts(HTMLParser):
    def __init__(self):
        super().__init__(convert_charrefs=True)
        self.mounts = {}

    def handle_starttag(self, tag, attrs):
        if tag.lower() != "div":
            return
        values = dict(attrs)
        composition_id = values.get("data-composition-id")
        if composition_id:
            self.mounts.setdefault(composition_id, []).append(values.get("data-composition-src"))


def _validate_hyperframes_mounts(workspace: Path, bindings: list) -> None:
    try:
        source = (workspace / "index.html").read_text(encoding="utf-8")
    except (OSError, UnicodeDecodeError):
        raise TransferError("HyperFrames index.html is not readable UTF-8") from None
    parser = _HyperFramesMounts()
    try:
        parser.feed(source)
    except Exception:
        raise TransferError("HyperFrames index.html has invalid composition markup") from None
    for binding in bindings:
        composition_id = binding["compositionId"]
        mounts = parser.mounts.get(composition_id, [])
        if len(mounts) != 1 or mounts[0] != binding["source"]:
            raise TransferError(
                f"HyperFrames composition mount does not match its native binding: {composition_id}"
            )


def _safe_workspace_relative(value: str) -> str:
    if (not isinstance(value, str) or not value or "\\" in value
            or "\x00" in value or ":" in value
            or value.startswith("/") or re.match(r"^[A-Za-z]:", value)):
        raise TransferError("Unsafe HyperFrames workspace path")
    path = PurePosixPath(value)
    if any(part in ("", ".", "..") for part in path.parts) or path.as_posix() != value:
        raise TransferError("Unsafe HyperFrames workspace path")
    return value


def _validate_hyperframes_bindings(workspace: Path, available_paths: set[str]) -> list:
    sidecar = workspace / "scene-builder-bindings.json"
    if not sidecar.exists():
        return []
    if sidecar.is_symlink() or not sidecar.is_file():
        raise TransferError("HyperFrames binding manifest must be a regular file")
    try:
        document = json.loads(sidecar.read_text(encoding="utf-8"))
    except (OSError, ValueError, UnicodeDecodeError):
        raise TransferError("Invalid HyperFrames binding manifest JSON") from None
    if (not isinstance(document, dict) or document.get("schemaVersion") != 1
            or document.get("engine") != "HyperFrames"):
        raise TransferError("Unsupported HyperFrames binding manifest version")
    bindings = document.get("bindings")
    if not isinstance(bindings, list) or len(bindings) > 5000:
        raise TransferError("Invalid HyperFrames binding list")
    seen = set()
    blends = {"normal", "multiply", "screen", "add", "lighten", "darken"}

    def number(record, key, low, high):
        value = record.get(key)
        if type(value) not in (int, float) or not math.isfinite(value) or not low <= value <= high:
            raise TransferError(f"Invalid HyperFrames binding value: {key}")
        return float(value)

    for binding in bindings:
        if not isinstance(binding, dict):
            raise TransferError("Invalid HyperFrames composition binding")
        ident = binding.get("compositionId")
        if not isinstance(ident, str) or not re.fullmatch(r"[a-z0-9][a-z0-9-]{0,63}", ident) or ident in seen:
            raise TransferError("Invalid or duplicate HyperFrames composition binding ID")
        seen.add(ident)
        source = _safe_workspace_relative(binding.get("source"))
        if source not in available_paths:
            raise TransferError(f"HyperFrames binding source is missing: {source}")
        timeline_id = binding.get("timelineId")
        if not isinstance(timeline_id, str) or not timeline_id or len(timeline_id) > 128:
            raise TransferError("Invalid native timeline ID in HyperFrames binding")
        number(binding, "timelineStart", 0, 86400)
        timeline_duration = number(binding, "timelineDuration", 0.000001, 86400)
        composition_duration = number(binding, "compositionDuration", 0.000001, 86400)
        source_offset = number(binding, "sourceOffset", 0, 86400)
        speed = number(binding, "speed", 0.1, 4)
        if source_offset + timeline_duration * speed > composition_duration + 1e-6:
            raise TransferError("HyperFrames binding source span exceeds its composition duration")
        number(binding, "opacity", 0, 1)
        number(binding, "scale", 0.01, 10)
        number(binding, "offsetX", -2, 2)
        number(binding, "offsetY", -2, 2)
        number(binding, "rotation", -360, 360)
        track_index = binding.get("trackIndex")
        if type(track_index) is not int or not 0 <= track_index <= 1024:
            raise TransferError("Invalid HyperFrames composition trackIndex")
        target_track = binding.get("targetTrackId")
        target_policy = binding.get("targetTrackPolicy")
        if target_track is not None and (not isinstance(target_track, str) or not target_track or len(target_track) > 128):
            raise TransferError("Invalid HyperFrames target track ID")
        expected_policy = "explicit" if target_track is not None else "topmost_visible_video"
        if target_policy != expected_policy:
            raise TransferError("HyperFrames target track policy does not match its binding")
        if binding.get("blend") not in blends or type(binding.get("alpha")) is not bool:
            raise TransferError("Unsupported HyperFrames alpha or blend settings")
        if type(binding.get("flipH")) is not bool or type(binding.get("flipV")) is not bool:
            raise TransferError("Invalid HyperFrames flip settings")
    return bindings


class _HyperFramesHTMLRefs(HTMLParser):
    def __init__(self, *, root_index: bool, bound_sources: set[str]):
        super().__init__(convert_charrefs=True)
        self.root_index = root_index
        self.bound_sources = bound_sources
        self.references = []
        self.current = None

    def handle_starttag(self, tag, attrs):
        values = dict(attrs)
        if tag == "style":
            self.current = "style"
        elif tag == "script":
            script_type = (values.get("type") or "").lower()
            self.current = "script" if not script_type or "javascript" in script_type or script_type == "module" else None
        for key in ("src", "poster", "xlink:href"):
            if values.get(key):
                self.references.append(values[key])
        # SVG resource links and HTML object data are fetched by the browser,
        # but are not represented by the ordinary src attribute.
        if tag in {"image", "use", "feimage"} and values.get("href"):
            self.references.append(values["href"])
        if tag == "object" and values.get("data"):
            self.references.append(values["data"])
        if tag == "link" and values.get("href"):
            rel = set((values.get("rel") or "").lower().split())
            if rel.intersection({"stylesheet", "preload", "modulepreload", "icon", "manifest"}):
                self.references.append(values["href"])
        composition_source = values.get("data-composition-src")
        if composition_source and (not self.root_index or composition_source in self.bound_sources):
            self.references.append(composition_source)
        if values.get("srcset"):
            for candidate in values["srcset"].split(","):
                candidate = candidate.strip().split()
                if candidate:
                    self.references.append(candidate[0])
        if values.get("style"):
            self.references.extend(_css_references(values["style"]))

    def handle_endtag(self, tag):
        if tag in ("style", "script"):
            self.current = None

    def handle_data(self, data):
        if self.current == "style":
            self.references.extend(_css_references(data))
        elif self.current == "script":
            self.references.extend(_js_references(data))


def _css_references(source: str) -> list[str]:
    references = re.findall(r"url\(\s*['\"]?([^'\")]+)['\"]?\s*\)", source, flags=re.I)
    references.extend(re.findall(r"@import\s+(?:url\()?['\"]([^'\"]+)['\"]", source, flags=re.I))
    return references


def _js_references(source: str) -> list[str]:
    dynamic_patterns = (
        r"\bimport\s*\(\s*(?!['\"])",
        r"\bfetch\s*\(\s*(?!['\"]|new\s+URL\s*\()",
        r"\bnew\s+URL\s*\(\s*(?!['\"])",
        r"\bnew\s+(?:Audio|Worker|SharedWorker)\s*\(\s*(?!['\"]|new\s+URL\s*\(|\))",
        r"\.\s*(?:src|poster|srcset)\s*=\s*(?!['\"]|new\s+URL\s*\(|URL\.createObjectURL\s*\()",
        r"\bsetAttribute(?:NS)?\s*\(\s*['\"](?:src|poster|href|xlink:href|srcset)['\"]\s*,\s*(?!['\"]|new\s+URL\s*\(|URL\.createObjectURL\s*\()",
        r"\b(?:import|fetch)\s*\(\s*['\"][^'\"]+['\"]\s*\+",
        r"\bnew\s+URL\s*\(\s*['\"][^'\"]+['\"]\s*\+",
        r"\.\s*(?:src|poster|srcset)\s*=\s*['\"][^'\"]+['\"]\s*\+",
        r"\bsetAttribute(?:NS)?\s*\(\s*['\"](?:src|poster|href|xlink:href|srcset)['\"]\s*,\s*['\"][^'\"]+['\"]\s*\+",
    )
    if any(re.search(pattern, source) for pattern in dynamic_patterns):
        raise TransferError("HyperFrames source contains a dynamic dependency that cannot be packaged safely")
    patterns = (
        r"\bimport\s*(?:\(\s*)?['\"]([^'\"]+)['\"]",
        r"\bfrom\s*['\"]([^'\"]+)['\"]",
        r"\bnew\s+URL\s*\(\s*['\"]([^'\"]+)['\"]",
        r"\bfetch\s*\(\s*['\"]([^'\"]+)['\"]",
        r"\bnew\s+(?:Audio|Worker|SharedWorker)\s*\(\s*['\"]([^'\"]+)['\"]",
        r"\.\s*(?:src|poster|srcset)\s*=\s*['\"]([^'\"]+)['\"]",
        r"\bsetAttribute(?:NS)?\s*\(\s*['\"](?:src|poster|href|xlink:href|srcset)['\"]\s*,\s*['\"]([^'\"]+)['\"]",
    )
    references = [match for pattern in patterns for match in re.findall(pattern, source)]
    # Also pick up CSS url() values embedded in JS template/style strings.
    references.extend(_css_references(source))
    return references


def _json_references(source: str, current: str) -> list[str]:
    try:
        document = json.loads(source.lstrip("\ufeff"))
    except (ValueError, TypeError):
        raise TransferError(f"Referenced HyperFrames JSON dependency is invalid: {current}") from None

    path_keys = {
        "src", "srcset", "href", "url", "path", "file", "asset", "assets", "poster",
        "image", "images", "font", "fonts", "texture", "textures",
        "model", "models", "video", "videos", "audio", "audios",
        "script", "scripts", "stylesheet", "stylesheets", "module", "modules",
        "wasm", "files",
    }
    references = []

    def visit(value, key=None):
        if isinstance(value, dict):
            for child_key, child in value.items():
                visit(child, child_key.lower() if isinstance(child_key, str) else None)
        elif isinstance(value, list):
            for child in value:
                visit(child, key)
        elif isinstance(value, str) and key in path_keys:
            references.append(value)

    visit(document)
    return references


def _resolve_hyperframes_reference(current: str, reference: str, available: set[str]) -> str | None:
    reference = reference.strip()
    if not reference or reference.startswith("#"):
        return None
    parsed = urlsplit(reference)
    if parsed.scheme:
        scheme = parsed.scheme.lower()
        if scheme in {"data", "mailto", "tel", "about"}:
            return None
        if scheme == "blob":
            raise TransferError(f"Non-portable blob URL in HyperFrames dependency {current}: {reference}")
        raise TransferError(f"Unsupported external HyperFrames dependency in {current}: {reference}")
    if parsed.netloc:
        raise TransferError(f"Unsupported external HyperFrames dependency in {current}: {reference}")
    raw_path = unquote(parsed.path)
    if not raw_path:
        return None
    if raw_path.startswith("/"):
        candidate = raw_path.lstrip("/")
    else:
        candidate = posixpath.join(posixpath.dirname(current), raw_path)
    normalized = posixpath.normpath(candidate)
    if normalized in ("", ".", "..") or normalized.startswith("../") or normalized.startswith("/"):
        raise TransferError(f"HyperFrames dependency escapes its workspace: {reference}")
    if normalized not in available:
        raise TransferError(
            f"Missing local HyperFrames dependency referenced by {current}: {reference}. "
            "External URLs and unbundled npm packages are not supported in GPU jobs."
        )
    return normalized


def _hyperframes_sources(root: Path, workspace_path: Path | None = None):
    workspace = Path(workspace_path) if workspace_path is not None else root / "HyperFrames"
    if workspace.is_symlink():
        raise TransferError("HyperFrames workspace must not be a symlink")
    if not workspace.exists():
        return [], None
    if not workspace.is_dir():
        raise TransferError("HyperFrames workspace must be a real project-local directory")
    canonical_workspace = workspace.resolve(strict=True)
    if not canonical_workspace.is_relative_to(root):
        raise TransferError("HyperFrames workspace resolves outside the project")
    binding_manifest = workspace / "scene-builder-bindings.json"
    if binding_manifest.is_symlink():
        raise TransferError("HyperFrames binding manifest must not be a symlink")
    if not binding_manifest.is_file():
        return [], None
    try:
        binding_document = json.loads(binding_manifest.read_text(encoding="utf-8"))
    except (OSError, ValueError, UnicodeDecodeError):
        raise TransferError("Invalid HyperFrames binding manifest JSON") from None
    if (not isinstance(binding_document, dict)
            or binding_document.get("schemaVersion") != 1
            or binding_document.get("engine") != "HyperFrames"
            or not isinstance(binding_document.get("bindings"), list)):
        raise TransferError("Unsupported HyperFrames binding manifest")
    if not binding_document["bindings"]:
        return [], None
    bound_sources = {
        _safe_workspace_relative(item.get("source"))
        for item in binding_document["bindings"] if isinstance(item, dict)
    }
    available_files = {}
    for directory, subdirs, filenames in os.walk(workspace, followlinks=False):
        current = Path(directory)
        for name in list(subdirs):
            candidate = current / name
            if candidate.is_symlink():
                raise TransferError("HyperFrames workspace contains a symlink")
            if name.lower() in HYPERFRAMES_EXCLUDED_DIRS:
                subdirs.remove(name)
        for name in filenames:
            source = current / name
            if source.is_symlink():
                raise TransferError("HyperFrames workspace contains a symlink")
            suffix = source.suffix.lower()
            if (name.lower() in HYPERFRAMES_SECRET_NAMES or name.startswith(".")
                    or suffix in HYPERFRAMES_SECRET_SUFFIXES or suffix not in HYPERFRAMES_EXTENSIONS):
                continue
            relative = _safe_workspace_relative(source.relative_to(workspace).as_posix())
            resolved = source.resolve(strict=True)
            if not resolved.is_relative_to(canonical_workspace) or not resolved.is_file():
                raise TransferError("HyperFrames source resolves outside its workspace")
            available_files[relative] = (resolved, sha256(resolved), resolved.stat().st_size)
            if len(available_files) > MAX_HYPERFRAMES_FILES:
                raise TransferError("HyperFrames workspace exceeds 10000 source files")
    required_roots = {"index.html", "scene-builder-bindings.json", *bound_sources}
    missing_roots = required_roots - set(available_files)
    if missing_roots:
        raise TransferError("HyperFrames workspace is missing bound source files: " + ", ".join(sorted(missing_roots)))
    if available_files["index.html"][2] == 0:
        raise TransferError("HyperFrames index.html is empty")
    _validate_hyperframes_bindings(workspace, set(available_files))

    # Package only the dependency closure of the root page and explicitly bound
    # compositions. Unbound composition hosts in index.html are deliberately
    # ignored; nested composition references inside a bound source are included.
    pending = list(sorted(required_roots))
    included = set()
    while pending:
        relative = pending.pop()
        if relative in included:
            continue
        included.add(relative)
        source_path, _, _ = available_files[relative]
        suffix = source_path.suffix.lower()
        if suffix not in {
            ".html", ".htm", ".svg", ".xml", ".css", ".js", ".mjs", ".cjs",
            ".json", ".webmanifest",
        }:
            continue
        try:
            source_text = source_path.read_text(encoding="utf-8")
        except (OSError, UnicodeDecodeError):
            raise TransferError(f"HyperFrames source is not readable UTF-8: {relative}") from None
        if suffix in {".html", ".htm", ".svg", ".xml"}:
            parser = _HyperFramesHTMLRefs(root_index=relative == "index.html", bound_sources=bound_sources)
            parser.feed(source_text)
            references = parser.references
        elif suffix == ".css":
            references = _css_references(source_text)
        elif suffix in {".json", ".webmanifest"}:
            references = _json_references(source_text, relative)
        else:
            references = _js_references(source_text)
        for reference in references:
            resolved = _resolve_hyperframes_reference(relative, reference, set(available_files))
            if resolved is not None and resolved not in included:
                pending.append(resolved)
    files = []
    total = 0
    for relative in sorted(included):
        source, digest, size = available_files[relative]
        total += size
        if total > MAX_HYPERFRAMES_BYTES:
            raise TransferError("HyperFrames dependency package exceeds 100 GiB")
        files.append(("hyperframes/" + relative, source, digest, size))
    metadata = {
        "version": 1,
        "workspace": "HyperFrames",
        "dependency_closure": "static-local-v2",
        "files": [
            {"path": member.removeprefix("hyperframes/"), "member": member,
             "sha256": digest, "size": size}
            for member, _, digest, size in files
        ],
    }
    bindings = _validate_hyperframes_bindings(workspace, included)
    _validate_hyperframes_mounts(workspace, bindings)
    metadata["binding_count"] = len(bindings)
    return files, metadata

def requires_compound_renderer(project: dict) -> bool:
    timelines = project.get("timelines") or [project]
    if not isinstance(timelines, list) or not all(isinstance(t, dict) for t in timelines):
        raise TransferError("Invalid project timelines")
    active = next((t for t in timelines if t.get("id") == project.get("activeTimelineId")), timelines[0])
    styles = active.get("concatCompoundStylesV1", {})
    if not isinstance(styles, dict):
        raise TransferError("Invalid compound parent styles")
    geometries = active.get("concatCompoundGeometryV1", {})
    if not isinstance(geometries, dict):
        raise TransferError("Invalid compound parent geometries")
    return bool(styles or geometries)


def requires_compound_timing_renderer(project: dict) -> bool:
    timelines = project.get("timelines") or [project]
    if not isinstance(timelines, list) or not all(isinstance(t, dict) for t in timelines):
        raise TransferError("Invalid project timelines")
    active = next((t for t in timelines if t.get("id") == project.get("activeTimelineId")), timelines[0])
    styles = active.get("concatCompoundStylesV1", {})
    geometry = active.get("concatCompoundGeometryV1", {})
    if not isinstance(styles, dict) or not isinstance(geometry, dict):
        raise TransferError("Invalid compound timing metadata")
    if any(not isinstance(style, dict) for style in styles.values()):
        raise TransferError("Invalid compound style")
    return bool(geometry or any("animationClock" in style for style in styles.values()))


def requires_mask_renderer(project: dict) -> bool:
    timelines = project.get("timelines") or [project]
    if not isinstance(timelines, list) or not timelines or not all(isinstance(t, dict) for t in timelines):
        raise TransferError("Invalid project timelines")
    active = next((t for t in timelines if t.get("id") == project.get("activeTimelineId")), timelines[0])
    styles = active.get("concatCompoundStylesV1") or {}
    if not isinstance(styles, dict):
        raise TransferError("Invalid compound styles")
    for clip in [*(active.get("clips") or []), *styles.values()]:
        if not isinstance(clip, dict):
            raise TransferError("Invalid mask owner")
        mask = clip.get("mask")
        if mask is not None and (clip.get("kind") in ("text", "shape") or
                not isinstance(mask, dict) or "expansion" in mask or "opacity" in mask):
            return True
        if any(isinstance(key, dict) and isinstance(key.get("property"), str)
               and key["property"].startswith("mask") for key in clip.get("keys") or []):
            return True
    return False


def pack(root: Path, destination: Path) -> dict:
    root = root.expanduser().resolve(strict=True)
    destination = destination.expanduser().absolute()
    if not root.is_dir() or destination.exists():
        raise TransferError("Source must be a directory; destination ZIP must be new")
    manifest_name, project, manifest_bytes = _load_project(root)
    has_projection = "transitionSfxRender" in project
    project = project_transition_audio(project, available=lambda item: local_sfx_available(root, item))
    hyperframes_workspace = _resolve_hyperframes_workspace(root, project)
    if hyperframes_workspace is None:
        hyperframes_files, hyperframes_manifest = [], None
    else:
        hyperframes_files, hyperframes_manifest = _hyperframes_sources(root, hyperframes_workspace)
        if hyperframes_manifest is None:
            raise TransferError("A native HyperFrames Layer references a workspace without a valid binding manifest")
        _rewrite_hyperframes_workspace_references(project)
        manifest_bytes = json.dumps(project, ensure_ascii=False, separators=(",", ":")).encode("utf-8")
        if not 0 < len(manifest_bytes) <= MAX_PROJECT_MANIFEST_BYTES:
            raise TransferError("Packaged project with HyperFrames references exceeds the 128 MiB manifest limit")
    media = project.get("media", [])
    if len(media) > 20000:
        raise TransferError("Too many media entries")
    seen = {}
    references = []
    total = 0
    for index, entry in enumerate(media):
        if not isinstance(entry, dict):
            raise TransferError("Invalid media record")
        raw = entry.get("path", "")
        if raw is None or raw == "":
            continue  # Empty placeholders can be filled later.
        if not isinstance(raw, str):
            raise TransferError("Invalid media path")
        source = Path(raw).expanduser()
        source = (source if source.is_absolute() else root / source).resolve(strict=True)
        if not source.is_file():
            raise TransferError("Missing media file")
        identity = str(source)
        if identity not in seen:
            suffix = source.suffix.lower().lstrip(".")
            suffix = "." + suffix if re.fullmatch(r"[a-z0-9]{1,12}", suffix) else ""
            member = "media/" + hashlib.sha256(identity.encode("utf-8")).hexdigest()[:32] + suffix
            size = source.stat().st_size
            total += size
            if total > LIMIT:
                raise TransferError("Too many media bytes for one archive")
            seen[identity] = (member, source, sha256(source), size)
        member, _, digest, size = seen[identity]
        references.append({"index": index, "member": member, "sha256": digest, "size": size})
    # HyperFrames assets created by hyperframes_prepare_sources are hard
    # links to project media whenever possible. Store a reference to the already
    # packaged media member instead of archiving the same bytes a second time.
    linked_hyperframes = []
    if hyperframes_manifest is not None:
        packaged_hyperframes = []
        media_files = list(seen.values())
        for member, source, digest, size in hyperframes_files:
            linked = None
            for media_member, media_source, media_digest, media_size in media_files:
                if digest != media_digest or size != media_size:
                    continue
                try:
                    if os.path.samefile(source, media_source):
                        linked = media_member
                        break
                except OSError:
                    continue
            if linked is None:
                packaged_hyperframes.append((member, source, digest, size))
            else:
                linked_hyperframes.append({
                    "path": member.removeprefix("hyperframes/"),
                    "member": linked, "sha256": digest, "size": size,
                })
        hyperframes_files = packaged_hyperframes
        hyperframes_manifest["files"] = [
            {"path": member.removeprefix("hyperframes/"), "member": member,
             "sha256": digest, "size": size}
            for member, _, digest, size in hyperframes_files
        ]
        if linked_hyperframes:
            hyperframes_manifest["linked_files"] = linked_hyperframes
    control = {"version": 1, "project_file": manifest_name, "references": references,
               "render_contract": {"id": RENDER_CONTRACT_ID, "version": COMPOUND_TIMING_BUNDLE_CONTRACT_VERSION if requires_compound_timing_renderer(project) else MASK_BUNDLE_CONTRACT_VERSION if requires_mask_renderer(project) else COMPOUND_BUNDLE_CONTRACT_VERSION if requires_compound_renderer(project) else RENDER_CONTRACT_VERSION}}
    if hyperframes_manifest is not None:
        control["hyperframes"] = hyperframes_manifest
    destination.parent.mkdir(parents=True, exist_ok=True)
    # Acquire exclusive ownership before the cleanup handler. If another
    # writer already created the destination, never unlink its archive.
    archive_file = destination.open("xb")
    try:
        with archive_file, zipfile.ZipFile(archive_file, "w", allowZip64=True) as bundle:
            control_bytes = json.dumps(control, sort_keys=True).encode("utf-8")
            if len(control_bytes) > MAX_CONTROL_BYTES:
                raise TransferError("Bundle control manifest exceeds 16 MiB")
            bundle.writestr("bundle.json", control_bytes)
            if has_projection:
                manifest_bytes = json.dumps(project, ensure_ascii=False, separators=(",", ":")).encode("utf-8")
                if len(manifest_bytes) > MAX_PROJECT_MANIFEST_BYTES:
                    raise TransferError("GPU project with transition SFX exceeds 128 MiB")
            bundle.writestr("project/" + manifest_name, manifest_bytes, compress_type=zipfile.ZIP_DEFLATED)
            # Verify the actual archived bytes against the reference, not
            # just the source file as it looked before writing the ZIP.
            for member, source, digest, size in seen.values():
                written = 0
                checksum = hashlib.sha256()
                with source.open("rb") as reader, bundle.open(member, "w", force_zip64=True) as writer:
                    for part in iter(lambda: reader.read(1024 * 1024), b""):
                        written += len(part)
                        if written > size:
                            raise TransferError("Media changed while preparing bundle")
                        checksum.update(part)
                        writer.write(part)
                if written != size or checksum.hexdigest() != digest:
                    raise TransferError("Media changed while preparing bundle")
            # Editable HyperFrames source and local assets travel with the native
            # project. Verify the archived bytes again so a concurrent edit cannot
            # silently produce a partial or internally inconsistent source package.
            for member, source, digest, size in hyperframes_files:
                written = 0
                checksum = hashlib.sha256()
                with source.open("rb") as reader, bundle.open(member, "w", force_zip64=True) as writer:
                    for part in iter(lambda: reader.read(1024 * 1024), b""):
                        written += len(part)
                        if written > size:
                            raise TransferError("HyperFrames source changed while preparing bundle")
                        checksum.update(part)
                        writer.write(part)
                if written != size or checksum.hexdigest() != digest:
                    raise TransferError("HyperFrames source changed while preparing bundle")
    except BaseException:
        destination.unlink(missing_ok=True)
        raise
    return {
        "files": len(seen), "references": len(references), "bytes": total,
        "hyperframes_files": len(hyperframes_files) + len(linked_hyperframes),
        "hyperframes_bytes": sum(item[3] for item in hyperframes_files),
        "hyperframes_linked_files": len(linked_hyperframes),
        "hyperframes_linked_bytes": sum(item["size"] for item in linked_hyperframes),
    }


def restore(archive: Path, destination: Path) -> dict:
    destination = destination.expanduser().absolute()
    if destination.exists():
        raise TransferError("Destination already exists; will not overwrite")
    destination.parent.mkdir(parents=True, exist_ok=True)
    staging = Path(tempfile.mkdtemp(prefix=".concat-transfer-", dir=destination.parent))
    try:
        with zipfile.ZipFile(archive, "r") as bundle:
            infos = bundle.infolist()
            names = [info.filename for info in infos]
            if len(names) != len(set(names)) or "bundle.json" not in names:
                raise TransferError("Duplicate or missing archive entry")
            if sum(info.file_size for info in infos) > LIMIT:
                raise TransferError("Archive is too large to extract")
            if any(stat.S_ISLNK(info.external_attr >> 16) for info in infos):
                raise TransferError("Archive contains a symlink")
            control_size = bundle.getinfo("bundle.json").file_size
            if not 0 < control_size <= MAX_CONTROL_BYTES:
                raise TransferError("Invalid bundle control manifest size")
            control = json.loads(bundle.read("bundle.json"))
            if (not isinstance(control, dict) or control.get("version") != 1
                    or control.get("project_file") not in PROJECT_NAMES):
                raise TransferError("Unsupported bundle format")
            # Older stored v1 ZIPs had no contract field: retain recovery/retry support.
            # v2 adds fixed Canvas viewports; this worker also reads stored v1 ZIPs.
            declared = control.get("render_contract")
            if "render_contract" in control and (not isinstance(declared, dict)
                    or declared.get("id") != RENDER_CONTRACT_ID
                    or type(declared.get("version")) is not int
                    or declared["version"] not in (1, RENDER_CONTRACT_VERSION, COMPOUND_BUNDLE_CONTRACT_VERSION, MASK_BUNDLE_CONTRACT_VERSION, COMPOUND_TIMING_BUNDLE_CONTRACT_VERSION)):
                raise TransferError("Concat ZIP render contract does not match this Salad worker image")
            project_name = control["project_file"]
            refs = control.get("references")
            if not isinstance(refs, list) or len(refs) > 20000:
                raise TransferError("Invalid references")
            members = {}
            for item in refs:
                if not isinstance(item, dict):
                    raise TransferError("Invalid reference")
                member = item.get("member")
                if not isinstance(member, str) or not SAFE_MEDIA.fullmatch(member):
                    raise TransferError("Unsafe media path")
                if type(item.get("index")) is not int or type(item.get("size")) is not int:
                    raise TransferError("Invalid reference index or size")
                digest = item.get("sha256")
                if not isinstance(digest, str) or not re.fullmatch(r"[a-f0-9]{64}", digest):
                    raise TransferError("Invalid checksum")
                if item["size"] < 0 or (member in members and members[member] != (digest, item["size"])):
                    raise TransferError("Conflicting media reference")
                members[member] = (digest, item["size"])
            hyperframes = control.get("hyperframes")
            hyperframes_members = {}
            hyperframes_links = {}
            if hyperframes is not None:
                if (not isinstance(hyperframes, dict) or hyperframes.get("version") != 1
                        or hyperframes.get("workspace") != "HyperFrames"
                        or hyperframes.get("dependency_closure") != "static-local-v2"):
                    raise TransferError("Unsupported HyperFrames workspace package")
                source_files = hyperframes.get("files")
                if not isinstance(source_files, list) or not 0 < len(source_files) <= MAX_HYPERFRAMES_FILES:
                    raise TransferError("Invalid HyperFrames source file list")
                binding_count = hyperframes.get("binding_count", 0)
                if type(binding_count) is not int or not 0 <= binding_count <= 5000:
                    raise TransferError("Invalid HyperFrames binding count")
                total_hyperframes = 0
                for item in source_files:
                    if not isinstance(item, dict):
                        raise TransferError("Invalid HyperFrames source reference")
                    relative = _safe_workspace_relative(item.get("path"))
                    member = item.get("member")
                    if member != "hyperframes/" + relative or member in hyperframes_members:
                        raise TransferError("Invalid or duplicate HyperFrames archive member")
                    digest = item.get("sha256")
                    size = item.get("size")
                    if (not isinstance(digest, str) or not re.fullmatch(r"[a-f0-9]{64}", digest)
                            or type(size) is not int or size < 0):
                        raise TransferError("Invalid HyperFrames source checksum or size")
                    total_hyperframes += size
                    if total_hyperframes > MAX_HYPERFRAMES_BYTES:
                        raise TransferError("HyperFrames source package exceeds 100 GiB")
                    hyperframes_members[member] = (relative, digest, size)
                hyperframes_relative_paths = {
                    relative for relative, _, _ in hyperframes_members.values()
                }
                linked_files = hyperframes.get("linked_files", [])
                if not isinstance(linked_files, list) or len(linked_files) > MAX_HYPERFRAMES_FILES:
                    raise TransferError("Invalid HyperFrames linked media reference list")
                for item in linked_files:
                    if not isinstance(item, dict):
                        raise TransferError("Invalid HyperFrames linked media reference")
                    relative = _safe_workspace_relative(item.get("path"))
                    member = item.get("member")
                    digest = item.get("sha256")
                    size = item.get("size")
                    if (relative in hyperframes_relative_paths
                            or not isinstance(member, str) or not SAFE_MEDIA.fullmatch(member)
                            or member not in members
                            or not isinstance(digest, str) or not re.fullmatch(r"[a-f0-9]{64}", digest)
                            or type(size) is not int or size < 0
                            or members[member] != (digest, size)):
                        raise TransferError("HyperFrames linked asset does not match a verified media member")
                    hyperframes_relative_paths.add(relative)
                    total_hyperframes += size
                    if total_hyperframes > MAX_HYPERFRAMES_BYTES:
                        raise TransferError("HyperFrames source package exceeds 100 GiB")
                    hyperframes_links[relative] = (member, digest, size)
                if "index.html" not in hyperframes_relative_paths:
                    raise TransferError("HyperFrames package is missing index.html")
            original_entry = "project/" + project_name
            if set(names) != {"bundle.json", original_entry, *members, *hyperframes_members}:
                raise TransferError("Archive has missing or unexpected files")
            project_bytes = bundle.getinfo(original_entry).file_size
            if not 0 < project_bytes <= MAX_PROJECT_MANIFEST_BYTES:
                raise TransferError(f"Packaged Concat project JSON is {project_bytes} bytes; maximum {MAX_PROJECT_MANIFEST_BYTES} bytes")
            original = bundle.read(original_entry)
            project = json.loads(original.decode("utf-8-sig"))
            if not isinstance(project, dict) or not isinstance(project.get("media", []), list):
                raise TransferError("Invalid project document")
            workspace_references = _hyperframes_workspace_references(project)
            if workspace_references and hyperframes is None:
                raise TransferError(
                    "Native HyperFrames Layer references a workspace, but the GPU ZIP is missing its HyperFrames package"
                )
            if hyperframes is not None and not workspace_references:
                raise TransferError("GPU ZIP contains HyperFrames files but no native Layer references that workspace")
            if any(reference != "HyperFrames" for reference in workspace_references):
                raise TransferError("Packaged HyperFrames workspace references must use the bundle-relative path 'HyperFrames'")
            if requires_compound_timing_renderer(project) and (
                    not declared or declared.get("version") != COMPOUND_TIMING_BUNDLE_CONTRACT_VERSION):
                raise TransferError("Independent compound timing requires render contract version 5")
            # Every non-placeholder media record must resolve to exactly one
            # verified archive member. Otherwise a compound's leaf can silently
            # retain its original desktop path or be relinked to the wrong file.
            # Multiple media records may still share the same archive member.
            expected_indices = set()
            for index, entry in enumerate(project.get("media", [])):
                if not isinstance(entry, dict):
                    raise TransferError("Invalid media record")
                raw = entry.get("path")
                if raw is None or raw == "":
                    continue
                if not isinstance(raw, str):
                    raise TransferError("Invalid media path")
                expected_indices.add(index)
            restored_indices = set()
            for ref in refs:
                index = ref["index"]
                if index not in expected_indices or index in restored_indices:
                    raise TransferError("Unexpected or duplicate media index")
                restored_indices.add(index)
                project["media"][index]["path"] = str(destination / ref["member"])
            if restored_indices != expected_indices:
                raise TransferError("Missing bundled media reference")
            for member, (digest, size) in members.items():
                if bundle.getinfo(member).file_size != size:
                    raise TransferError("Archive media size differs from its reference")
                target = staging / member
                target.parent.mkdir(parents=True, exist_ok=True)
                with bundle.open(member) as reader, target.open("xb") as writer:
                    shutil.copyfileobj(reader, writer)
                if target.stat().st_size != size or sha256(target) != digest:
                    raise TransferError("Media checksum mismatch")
            for member, (relative, digest, size) in hyperframes_members.items():
                if bundle.getinfo(member).file_size != size:
                    raise TransferError("HyperFrames archive size differs from its reference")
                target = staging / "HyperFrames" / PurePosixPath(relative)
                target.parent.mkdir(parents=True, exist_ok=True)
                with bundle.open(member) as reader, target.open("xb") as writer:
                    shutil.copyfileobj(reader, writer)
                if target.stat().st_size != size or sha256(target) != digest:
                    raise TransferError("HyperFrames source checksum mismatch")
            for relative, (media_member, digest, size) in hyperframes_links.items():
                source = staging / media_member
                target = staging / "HyperFrames" / PurePosixPath(relative)
                target.parent.mkdir(parents=True, exist_ok=True)
                if target.exists() or target.is_symlink():
                    raise TransferError("HyperFrames linked asset target already exists")
                try:
                    os.link(source, target)
                except OSError:
                    shutil.copyfile(source, target)
                if target.is_symlink() or target.stat().st_size != size or sha256(target) != digest:
                    raise TransferError("HyperFrames linked media checksum mismatch")
            hyperframes_bindings = []
            if hyperframes_members or hyperframes_links:
                available_hyperframes = {
                    relative for relative, _, _ in hyperframes_members.values()
                } | set(hyperframes_links)
                hyperframes_bindings = _validate_hyperframes_bindings(
                    staging / "HyperFrames", available_hyperframes
                )
                if len(hyperframes_bindings) != binding_count:
                    raise TransferError("HyperFrames binding count differs from its verified manifest")
                _, active_timeline = _project_timelines(project)
                active_timeline_id = active_timeline.get("id")
                if not isinstance(active_timeline_id, str) or not active_timeline_id:
                    raise TransferError("Native active timeline is missing its stable ID for HyperFrames bindings")
                if any(binding.get("timelineId") != active_timeline_id for binding in hyperframes_bindings):
                    raise TransferError("HyperFrames composition bindings do not match the active native timeline")
                _validate_hyperframes_mounts(staging / "HyperFrames", hyperframes_bindings)
                # Re-run the same static-local dependency audit on the extracted
                # workspace. A manifest cannot claim completeness while omitting
                # an HTML/CSS/JS/JSON dependency or escaping the workspace root.
                _hyperframes_sources(staging, staging / "HyperFrames")
            (staging / (project_name + ".original")).write_bytes(original)
            (staging / project_name).write_text(json.dumps(project, ensure_ascii=False, indent=2), encoding="utf-8")
        staging.rename(destination)
        return {
            "files": len(members), "references": len(refs),
            "hyperframes_files": len(hyperframes_members) + len(hyperframes_links),
            "hyperframes_linked_files": len(hyperframes_links),
            "hyperframes_bindings": len(hyperframes_bindings) if (hyperframes_members or hyperframes_links) else 0,
            "project": str(destination / project_name),
        }
    finally:
        if staging.exists():
            shutil.rmtree(staging)


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    sub = parser.add_subparsers(dest="command", required=True)
    pack_cmd = sub.add_parser("pack", help="Archive PC project and media")
    pack_cmd.add_argument("source", type=Path)
    pack_cmd.add_argument("destination", type=Path)
    restore_cmd = sub.add_parser("restore", help="Extract on Linux and relink media")
    restore_cmd.add_argument("archive", type=Path)
    restore_cmd.add_argument("destination", type=Path)
    args = parser.parse_args()
    result = pack(args.source, args.destination) if args.command == "pack" else restore(args.archive, args.destination)
    print(json.dumps(result, indent=2))


if __name__ == "__main__":
    main()
