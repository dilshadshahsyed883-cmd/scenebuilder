"""Read-only preflight using the installed Concat GPU worker's own planner.

Run this script inside the selected worker image with its existing Python
environment, passing the exact staged candidate manifest on stdin. This
does not verify the container digest, read media, or perform a render.
"""
import hashlib
import json
import sys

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


def main():
    try:
        from concat.hybrid.project import validate_gpu_manifest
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
