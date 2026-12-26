"""VPS file inbox: Muse uploads ZIP/files, PC downloads via signed link.

Bearer Muse Access token (owner-scoped) for upload/list/delete.
Download accepts bearer or HMAC signed link expiring in 7 days so
HyperFame images_import can fetch by URL without a header.
Files auto-delete after 7 days. No token/secret is ever logged.
"""
from __future__ import annotations
import hashlib, hmac, json, os, re, secrets, threading, time
from pathlib import Path
from .core import data_root, owner_key

MAX_BYTES = 500 * 1024 * 1024
TTL_SECONDS = 7 * 24 * 3600
_LOCK = threading.Lock()
_ID = re.compile(r"[a-f0-9]{32}\Z")

def _root() -> Path:
    p = data_root() / "file_inbox"; p.mkdir(parents=True, exist_ok=True); return p

def _secret() -> bytes:
    p = _root() / ".signing_secret"
    with _LOCK:
        if not p.exists():
            p.write_text(secrets.token_hex(32), encoding="utf-8"); os.chmod(p, 0o600)
        return p.read_text(encoding="utf-8").strip().encode()

def sanitize_name(name: str) -> str:
    name = Path(str(name or "file")).name.strip()
    name = re.sub(r"[^A-Za-z0-9._ -]+", "_", name).strip(" .")
    return (name or "file")[:180]

def _meta_path(fid: str) -> Path: return _root() / f"{fid}.json"
def _file_path(fid: str) -> Path: return _root() / f"{fid}.bin"

def cleanup(now: float | None = None) -> int:
    now = time.time() if now is None else now; removed = 0
    for mp in _root().glob("*.json"):
        try: meta = json.loads(mp.read_text(encoding="utf-8"))
        except (OSError, ValueError): continue
        if float(meta.get("expires_at") or 0) <= now:
            _file_path(mp.stem).unlink(missing_ok=True); mp.unlink(missing_ok=True); removed += 1
    return removed

def save(owner: str, filename: str, data: bytes) -> dict:
    if len(data) > MAX_BYTES: raise ValueError("File exceeds 500 MB")
    cleanup()
    fid = secrets.token_hex(16); now = time.time()
    meta = {"id": fid, "owner": owner_key(owner), "filename": sanitize_name(filename),
            "size": len(data), "created_at": now, "expires_at": now + TTL_SECONDS,
            "sha256": hashlib.sha256(data).hexdigest()}
    tmp = _file_path(fid).with_suffix(".part"); tmp.write_bytes(data); os.replace(tmp, _file_path(fid))
    _meta_path(fid).write_text(json.dumps(meta), encoding="utf-8")
    try:
        from .master_log import log_event
        log_event("file-inbox", "info", f"upload {meta['filename']} {len(data)} bytes", owner)
    except Exception:
        pass
    return {**meta, "download_path": signed_path(fid)}

def signed_path(fid: str, expires: int | None = None) -> str:
    exp = int(time.time() + TTL_SECONDS) if expires is None else int(expires)
    sig = hmac.new(_secret(), f"{fid}.{exp}".encode(), hashlib.sha256).hexdigest()
    return f"/api/clip-extractor/files/{fid}/download?exp={exp}&sig={sig}"

def verify_signed(fid: str, exp: str, sig: str) -> bool:
    try: exp_i = int(exp)
    except (TypeError, ValueError): return False
    if exp_i < time.time(): return False
    expected = hmac.new(_secret(), f"{fid}.{exp_i}".encode(), hashlib.sha256).hexdigest()
    return hmac.compare_digest(expected, str(sig or ""))

def get(fid: str) -> dict | None:
    if not _ID.fullmatch(fid or ""): return None
    cleanup()
    try: meta = json.loads(_meta_path(fid).read_text(encoding="utf-8"))
    except (OSError, ValueError): return None
    return meta if _file_path(fid).exists() else None

def list_files(owner: str) -> list[dict]:
    cleanup(); out = []
    for mp in sorted(_root().glob("*.json")):
        try: meta = json.loads(mp.read_text(encoding="utf-8"))
        except (OSError, ValueError): continue
        if meta.get("owner") == owner_key(owner):
            out.append({**meta, "download_path": signed_path(meta["id"])})
    return out

def delete(owner: str, fid: str) -> bool:
    meta = get(fid)
    if not meta or meta.get("owner") != owner_key(owner): return False
    _file_path(fid).unlink(missing_ok=True); _meta_path(fid).unlink(missing_ok=True); return True

def file_path(fid: str) -> Path: return _file_path(fid)
