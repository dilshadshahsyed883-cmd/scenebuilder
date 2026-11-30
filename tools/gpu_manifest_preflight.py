"""Read-only preflight using the installed Concat GPU worker's own planner.

Run this script inside the selected worker image with its existing Python
environment, passing the exact staged candidate manifest on stdin. This
does not read media or perform a render. With --image, it validates a
locally installed immutable registry digest using Docker; remote deployment
identity still needs independent verification.
"""
import argparse
import hashlib
import io
import json
import re
import subprocess
import sys
from pathlib import Path

MAX_BYTES = 8 * 1024 * 1024


def unique_object(pairs):
    result = {}
    for key, value in pairs:
        if key in result:
            raise ValueError("Duplicate JSON object key")
        result[key] = value
    return result


def preflight(stream, validator):
    raw = stream.read(MAX_BYTES + 1)
    if len(raw) > MAX_BYTES:
        raise ValueError("Candidate manifest exceeds the 8 MiB preflight limit")
    document = json.loads(raw, object_pairs_hook=unique_object)
    if not isinstance(document, dict):
        raise ValueError("Expected the candidate manifest JSON object")
    # Canonicalize only for the receipt, never change the document passed to
    # the native planner. Strict JSON prevents non-finite payloads.
    canonical = json.dumps(document, sort_keys=True, separators=(",", ":"),
                           ensure_ascii=False, allow_nan=False).encode("utf-8")
    validator(document)
    return {"manifestAccepted": True,
            "manifestSha256": hashlib.sha256(canonical).hexdigest(),
            "inputSha256": hashlib.sha256(raw).hexdigest(),
            "imageDigestVerified": False, "renderVerified": False,
            "scope": "installed_worker_manifest_planner"}


def pinned_image_preflight(stream, image, runner=subprocess.run, script=None):
    """Inspect and use an immutable local copy of the selected registry digest.

    No pulls, network, GPU access, credentials, host mounts, media or builds.
    This verifies the local pinned image's planner, not a remote deployment.
    """
    if not re.fullmatch(r"[a-z0-9][a-z0-9._:/-]*@sha256:[0-9a-f]{64}", image):
        raise ValueError("Use the exact registry repository@sha256:digest, not a tag")
    raw = stream.read(MAX_BYTES + 1)
    if len(raw) > MAX_BYTES:
        raise ValueError("Candidate manifest exceeds the 8 MiB preflight limit")
    expected = preflight(io.BytesIO(raw), lambda _: None)
    result = runner(["docker", "image", "inspect", image], capture_output=True,
                    timeout=15, check=True)
    images = json.loads(result.stdout)
    if not isinstance(images, list) or len(images) != 1:
        raise ValueError("Expected exactly one installed pinned image")
    record = images[0]
    image_id = record.get("Id", "")
    if image not in (record.get("RepoDigests") or []) or not re.fullmatch(
            r"sha256:[0-9a-f]{64}", image_id):
        raise ValueError("Installed image does not match the selected registry digest")
    if script is None:
        script = Path(__file__).read_text(encoding="utf-8")
    # Use the inspected immutable image ID to prevent a mutable-tag race.
    result = runner([
        "docker", "run", "--rm", "-i", "--pull=never",
        "--network=none", "--read-only", "--tmpfs", "/tmp:rw,nosuid,nodev,size=64m",
        "--cap-drop=ALL", "--security-opt=no-new-privileges",
        "--entrypoint", "/opt/venv/bin/python", image_id, "-c", script
    ], input=raw, capture_output=True, timeout=120, check=False)
    if result.returncode:
        raise ValueError("Pinned image planner refused the candidate or failed to run")
    if len(result.stdout) > 8192:
        raise ValueError("Invalid oversized planner receipt")
    receipt = json.loads(result.stdout)
    if (not isinstance(receipt, dict) or receipt.get("manifestAccepted") is not True
            or receipt.get("inputSha256") != expected["inputSha256"]
            or receipt.get("manifestSha256") != expected["manifestSha256"]):
        raise ValueError("Planner receipt did not match the exact candidate")
    return {
        "manifestAccepted": True, "inputSha256": expected["inputSha256"],
        "manifestSha256": expected["manifestSha256"], "imageDigestVerified": True,
        "imageReference": image, "imageId": image_id, "renderVerified": False,
        "deployedWorkerVerified": False, "scope": "local_pinned_worker_manifest_planner"
    }


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--image", help="Exact locally installed registry repository@sha256:digest")
    args = parser.parse_args()
    try:
        if args.image:
            receipt = pinned_image_preflight(sys.stdin.buffer, args.image)
        else:
            # Previously approved immutable worker images retain their old module path.
            try:
                from cloud_render.scenebuilder.hybrid.project import validate_gpu_manifest
            except ModuleNotFoundError as exc:
                if exc.name not in ("cloud_render", "cloud_render.scenebuilder"):
                    raise
                from cloud_render.concat.hybrid.project import validate_gpu_manifest
            receipt = preflight(sys.stdin.buffer, validate_gpu_manifest)
    except Exception as exc:
        # Do not print a false pass on missing worker modules, invalid input,
        # unsupported features or planner failures.
        print(json.dumps({"manifestAccepted": False, "imageDigestVerified": False,
                          "renderVerified": False, "error": str(exc)[:1000]}))
        return 1
    print(json.dumps(receipt, sort_keys=True))
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
