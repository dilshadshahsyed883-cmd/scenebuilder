"""Master Log: har system log ek jagah, instant.

Append-only JSONL in clip data root. Owner-scoped reads (admin sees all
via session flag handled in routes). Secrets scrubbed before write.
"""
from __future__ import annotations
import json, re, threading, time
from datetime import datetime, timezone
from zoneinfo import ZoneInfo
from .core import data_root, owner_key

_LOCK = threading.Lock()
_SECRET = re.compile(r"(ce_[A-Za-z0-9_-]{8,}|Bearer\s+\S+|https?://[^/@\s]+:[^/@\s]+@|sig=[a-f0-9]{16,})", re.I)
MAX_LINES = 20000

def _path():
    p = data_root() / "master_log.jsonl"; p.parent.mkdir(parents=True, exist_ok=True); return p

def scrub(text) -> str:
    return _SECRET.sub("***", str(text or ""))[:500]

def log_event(source: str, level: str, message: str, owner: str = "") -> dict:
    entry = {"ts": time.time(),
             "time_pkt": datetime.now(ZoneInfo("Asia/Karachi")).strftime("%Y-%m-%d %H:%M:%S PKT"),
             "source": scrub(source)[:40], "level": (level or "info").lower(),
             "message": scrub(message),
             "owner": owner_key(owner) if owner and len(owner) != 64 else (owner or "")}
    try:
        with _LOCK:
            with _path().open("a", encoding="utf-8") as fh:
                fh.write(json.dumps(entry) + "\n")
    except OSError:
        pass
    return entry

def read_logs(owner: str = "", *, source: str = "", level: str = "",
              search: str = "", limit: int = 300, admin: bool = False) -> list[dict]:
    try:
        lines = _path().read_text(encoding="utf-8").splitlines()[-MAX_LINES:]
    except OSError:
        return []
    out = []
    for line in reversed(lines):
        try: e = json.loads(line)
        except ValueError: continue
        if not admin and owner and e.get("owner") not in ("", owner_key(owner) if len(owner) != 64 else owner):
            continue
        if source and e.get("source") != source: continue
        if level and e.get("level") != level: continue
        if search and search.lower() not in (e.get("message", "") + e.get("source", "")).lower(): continue
        out.append(e)
        if len(out) >= max(1, min(limit, 1000)): break
    return out
