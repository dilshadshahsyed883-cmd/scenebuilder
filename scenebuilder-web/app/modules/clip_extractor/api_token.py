"""Muse Access API token for Clip Extractor only.

The full token is returned exactly once at generate time. The server
stores only its SHA-256 hash in <data root>/api_token.json (0600),
bound to the owner username that generated it. A bearer token can use
the Clip Extractor job/batch API as that owner; it can never reach
proxy settings, token management or the HTML page (routes enforce).
"""
from __future__ import annotations

import hashlib
import hmac
import json
import os
import secrets
import threading
from datetime import datetime, timezone
from pathlib import Path

from .core import data_root

_LOCK = threading.Lock()


def _path() -> Path:
    return data_root() / "api_token.json"


def _hash(token: str) -> str:
    return hashlib.sha256(token.encode("utf-8")).hexdigest()


def _load() -> dict | None:
    try:
        data = json.loads(_path().read_text(encoding="utf-8"))
    except (OSError, ValueError):
        return None
    if not isinstance(data, dict) or not data.get("hash") \
            or not data.get("owner"):
        return None
    return data


def token_status() -> dict:
    data = _load()
    if not data:
        return {"configured": False, "created": None}
    return {"configured": True, "created": data.get("created")}


def generate_token(owner: str) -> str:
    token = "ce_" + secrets.token_urlsafe(32)
    record = {"hash": _hash(token), "owner": owner,
              "created": datetime.now(timezone.utc).isoformat()}
    with _LOCK:
        path = _path()
        path.parent.mkdir(parents=True, exist_ok=True)
        tmp = path.with_suffix(".tmp")
        tmp.write_text(json.dumps(record), encoding="utf-8")
        os.chmod(tmp, 0o600)
        os.replace(tmp, path)
        os.chmod(path, 0o600)
    return token


def revoke_token() -> None:
    with _LOCK:
        try:
            _path().unlink()
        except FileNotFoundError:
            pass


def verify_token(token: str) -> str | None:
    """Return the bound owner username, or None. Never logs the token."""
    if not token or not token.startswith("ce_") or len(token) > 200:
        return None
    data = _load()
    if not data:
        return None
    if hmac.compare_digest(_hash(token), str(data["hash"])):
        return str(data["owner"])
    return None
