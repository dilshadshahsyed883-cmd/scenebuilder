"""Concat Uploader: verified identity boundary and copied working ASGI backend."""
from contextlib import asynccontextmanager
from pathlib import Path

from fastapi.templating import Jinja2Templates
import os
import sys
import threading

from fastapi import APIRouter, Depends, Request
from fastapi.responses import RedirectResponse

from app.auth import Principal, admin_principal
from app.contracts.navigation import CONCAT, UPLOADER
from app.ui import render_page
from .gateway import backend_for, backend_for_app, resource_response, shutdown_backend


def _sheet_sync_once():
    """Sheet sync + ready-job queue, every 10 minutes (see thread below)."""
    mod = sys.modules.get("lum_engine.standalone_app")
    if mod is None:
        return {"skipped": "backend not loaded"}
    if mod.store.setting("auto_sheet_sync_enabled", "1") == "0":
        return {"skipped": "auto sheet sync off"}
    out = {}
    try:
        if mod.store.setting("sheets_sync_enabled", "0") == "1":
            out["sheets"] = mod.web_sync_all_sheet_sources(mod.db)
    except Exception as exc:
        out["sheets_error"] = str(exc)[:200]
    try:
        out["auto_queue"] = mod.auto_queue_ready_concat()
    except Exception as exc:
        out["auto_queue_error"] = str(exc)[:200]
    return out


class _SheetSyncThread(threading.Thread):
    def __init__(self, interval=600):
        super().__init__(name="concat-auto-sheet-sync", daemon=True)
        self.interval, self.stop_event = interval, threading.Event()
    def run(self):
        if self.stop_event.wait(45):
            return
        while not self.stop_event.is_set():
            try:
                result = _sheet_sync_once()
                print("auto sheet sync:", result, flush=True)
                try:
                    from app.modules.clip_extractor.master_log import log_event
                    log_event("sync-sheet", "info", f"sheet sync {result}")
                except Exception:
                    pass
            except Exception as exc:
                print("auto sheet sync failed:", exc, flush=True)
            self.stop_event.wait(self.interval)
    def stop(self):
        self.stop_event.set()


@asynccontextmanager
async def _lifecycle(app):
    # Readiness must include the REAL uploader, not just the outer Concat
    # web shell. A broken backend now fails service startup and the guarded
    # release health gate rolls back instead of publishing a live 503 page.
    try:
        sheet_thread = None
        if os.environ.get("CONCAT_UPLOADER_ENABLED") == "1":
            await backend_for_app(app)
            sheet_thread = _SheetSyncThread()
            sheet_thread.start()
            app.state.auto_sheet_sync = sheet_thread
        yield
    finally:
        if sheet_thread is not None:
            sheet_thread.stop()
        await shutdown_backend(app)


router = APIRouter(prefix="/concat-uploader", lifespan=_lifecycle)
templates = Jinja2Templates(directory=str(Path(__file__).parent / "templates"))


@router.get("")
@router.get("/")
async def index(_: Principal = Depends(admin_principal)):
    return RedirectResponse("/concat-uploader/upload-engine", status_code=303)


async def _page(request: Request, principal: Principal, slug: str, idx: int):
    # Preserve the foundation shell while the owner-specific backend is OFF.
    # Once explicitly enabled, errors fail closed instead of serving a mock UI.
    if os.environ.get("CONCAT_UPLOADER_ENABLED") != "1":
        return render_page(request, principal, UPLOADER[idx])
    # Never show a supposedly live workspace when the private backend fails closed.
    await backend_for(request)
    return templates.TemplateResponse(
        request=request, name="workspace.html",
        context={"principal": principal, "page": UPLOADER[idx],
                 "concat_pages": CONCAT, "uploader_pages": UPLOADER,
                 "tab": {"sheets-sync": "sheets", "channels": "channels",
                         "upload-engine": "add_video", "queue": "queue"}[slug]},
        headers={"Cache-Control": "no-store", "X-Content-Type-Options": "nosniff"},
    )


@router.get("/sheets-sync")
async def sheets(request: Request, principal: Principal = Depends(admin_principal)):
    return await _page(request, principal, "sheets-sync", 0)


@router.get("/channels")
async def channels(request: Request, principal: Principal = Depends(admin_principal)):
    return await _page(request, principal, "channels", 1)


@router.get("/upload-engine")
async def upload_engine(request: Request, principal: Principal = Depends(admin_principal)):
    return await _page(request, principal, "upload-engine", 2)


@router.get("/queue")
async def queue(request: Request, principal: Principal = Depends(admin_principal)):
    return await _page(request, principal, "queue", 3)


@router.api_route("/{path:path}", methods=["GET", "HEAD", "POST"],
                  include_in_schema=False)
async def reused_uploader(request: Request, path: str,
                          principal: Principal = Depends(admin_principal)):
    return await resource_response(request, principal, path)
