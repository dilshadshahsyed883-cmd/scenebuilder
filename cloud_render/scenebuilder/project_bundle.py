#!/usr/bin/env python3
"""Offline Concat project/media transfer. Never uploads or changes source files."""
from __future__ import annotations

import argparse
import hashlib
import json
import re
import shutil
import stat
import tempfile
import zipfile
from pathlib import Path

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
    control = {"version": 1, "project_file": manifest_name, "references": references,
               "render_contract": {"id": RENDER_CONTRACT_ID, "version": COMPOUND_TIMING_BUNDLE_CONTRACT_VERSION if requires_compound_timing_renderer(project) else MASK_BUNDLE_CONTRACT_VERSION if requires_mask_renderer(project) else COMPOUND_BUNDLE_CONTRACT_VERSION if requires_compound_renderer(project) else RENDER_CONTRACT_VERSION}}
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
    except BaseException:
        destination.unlink(missing_ok=True)
        raise
    return {"files": len(seen), "references": len(references), "bytes": total}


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
            original_entry = "project/" + project_name
            if set(names) != {"bundle.json", original_entry, *members}:
                raise TransferError("Archive has missing or unexpected files")
            project_bytes = bundle.getinfo(original_entry).file_size
            if not 0 < project_bytes <= MAX_PROJECT_MANIFEST_BYTES:
                raise TransferError(f"Packaged Concat project JSON is {project_bytes} bytes; maximum {MAX_PROJECT_MANIFEST_BYTES} bytes")
            original = bundle.read(original_entry)
            project = json.loads(original.decode("utf-8-sig"))
            if not isinstance(project, dict) or not isinstance(project.get("media", []), list):
                raise TransferError("Invalid project document")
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
            (staging / (project_name + ".original")).write_bytes(original)
            (staging / project_name).write_text(json.dumps(project, ensure_ascii=False, indent=2), encoding="utf-8")
        staging.rename(destination)
        return {"files": len(members), "references": len(refs), "project": str(destination / project_name)}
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
