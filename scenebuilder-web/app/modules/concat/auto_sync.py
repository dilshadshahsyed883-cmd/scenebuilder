"""Auto Drive sync every 10 minutes: ready ZIPs land in production queue.

scan() already inserts new ZIPs as Queued jobs (dedupe by owner+drive_id)
and never overrides a deliberate Pause. This thread only triggers it.
"""
from __future__ import annotations
import logging, os, threading
from fastapi import HTTPException

LOG = logging.getLogger(__name__)
INTERVAL = max(60, int(os.getenv("CONCAT_AUTO_SYNC_SECONDS", "600")))

def sync_once(registry) -> dict:
    results = {}
    for key in list(registry.managers.keys()):
        manager = registry.managers[key]
        try:
            with manager.connection() as con:
                row = con.execute(
                    "SELECT val FROM config WHERE key='auto_drive_sync_enabled'").fetchone()
            if row and row[0] == '0':
                results[key] = {"skipped": "auto sync off"}
                continue
        except Exception:
            pass
        owners = [None]
        try:
            with manager.connection() as con:
                rows = con.execute(
                    "SELECT key FROM config WHERE key LIKE 'production_drive_source:%'").fetchall()
            owners += [r[0].split(":", 1)[1] for r in rows]
        except Exception:
            pass
        for owner in owners:
            label = owner or key
            try:
                results[label] = manager.production.sync_drive_source(owner)
                try:
                    from app.modules.clip_extractor.master_log import log_event
                    log_event("sync-drive", "info",
                              f"drive sync added={results[label].get('added')} duplicates={results[label].get('duplicates')}", label)
                except Exception:
                    pass
            except HTTPException as exc:
                if exc.status_code not in (400, 409):  # no link / already running
                    LOG.warning("auto drive sync %s: %s", label[:8], exc.detail)
                results[label] = {"skipped": exc.status_code}
            except Exception as exc:  # one owner must not stop the rest
                LOG.warning("auto drive sync %s failed: %s", label[:8], exc)
                results[label] = {"error": str(exc)[:200]}
    return results

class AutoSyncThread(threading.Thread):
    def __init__(self, registry, interval: int = INTERVAL):
        super().__init__(name="concat-auto-drive-sync", daemon=True)
        self.registry, self.interval, self.stop_event = registry, interval, threading.Event()
    def run(self):
        if self.stop_event.wait(30):
            return
        while not self.stop_event.is_set():
            try:
                print("auto drive sync:", sync_once(self.registry), flush=True)
            except Exception as exc:
                LOG.warning("auto drive sync loop failed: %s", exc)
            self.stop_event.wait(self.interval)
    def stop(self):
        self.stop_event.set()
