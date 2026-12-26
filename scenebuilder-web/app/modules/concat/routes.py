"""Verified-owner adapters for the original VPS_1 Cloud Render implementation.

UI and API compatibility are kept while the separate Concat Web service stores
each owner's data in independent databases and directories.
"""
from __future__ import annotations

from contextlib import asynccontextmanager
import hmac
import re
import secrets
from pathlib import Path
from urllib.parse import urlsplit

from fastapi import APIRouter, Depends, HTTPException, Request
from fastapi.responses import FileResponse, RedirectResponse, StreamingResponse
from fastapi.templating import Jinja2Templates
from starlette.concurrency import run_in_threadpool

from app.auth import Principal, current_principal, admin_principal
from app.contracts.navigation import CONCAT, UPLOADER
from .engine.cloud_render import CHUNK_MAX
from .tenant import get_registry, owner_key
from .auto_sync import AutoSyncThread

_BASE = Path(__file__).resolve().parent
_TEMPLATES = Jinja2Templates(directory=str(_BASE / "templates"))
_CSRF = re.compile(r"[A-Za-z0-9_-]{43,128}\Z")


@asynccontextmanager
async def _lifespan(app):
    registry = get_registry(app)
    registry.start_existing()
    auto_sync = AutoSyncThread(registry)
    auto_sync.start()
    app.state.auto_drive_sync = auto_sync
    try:
        yield
    finally:
        auto_sync.stop()
        registry.close()


router = APIRouter(lifespan=_lifespan)


def _manager(request: Request, principal: Principal):
    # Verified current_principal is the *only* ownership source.
    registry = get_registry(request.app)
    from app.modules.admin.security import get_security
    if getattr(request.app.state, "identity_resolver", None) is not None:
        # Existing isolated offline fixtures do not configure production authentication.
        import os
        if not os.getenv("CONCAT_ADMIN_USERNAME"):
            return registry.for_principal(principal)
    return registry.for_key(owner_key(get_security(request).username))


def _owner(principal):
    return None if principal.is_admin else owner_key(principal.username)


def _media_manager(request, principal, job):
    manager = _manager(request, principal)
    manager.require_media_owner(job, _owner(principal))
    return manager


def _csrf(request: Request):
    actual = request.headers.get("X-Cloud-Render-CSRF", "")
    expected = request.cookies.get("concat_csrf", "")
    if not _CSRF.fullmatch(expected or "") or not hmac.compare_digest(actual, expected or ""):
        raise HTTPException(403, "Concat Studio CSRF token required")
    origin = request.app.state.settings.origin
    for header in ("origin", "referer"):
        supplied = request.headers.get(header)
        if supplied:
            parsed = urlsplit(supplied)
            test = parsed.scheme + "://" + parsed.netloc
            if test != origin:
                raise HTTPException(403, "Cross-origin request denied")


def _page(request: Request, principal: Principal, index: int):
    token = request.cookies.get("concat_csrf", "")
    if not _CSRF.fullmatch(token or ""):
        token = secrets.token_urlsafe(32)
    reply = _TEMPLATES.TemplateResponse(
        request=request, name="cloud_render.html",
        context={"principal": principal, "page": CONCAT[index],
                 "concat_pages": CONCAT, "uploader_pages": UPLOADER,
                 "csrf_token": token, "initial_tab": ("production", "media", "gpu")[index]},
        headers={"Cache-Control": "private,no-store", "X-Content-Type-Options": "nosniff"},
    )
    reply.set_cookie("concat_csrf", token, secure=True, httponly=True, samesite="strict", path="/")
    return reply


@router.get("/concat")
@router.get("/concat/")
@router.get("/cloud-render/")
async def index(_: Principal = Depends(current_principal)):
    return RedirectResponse("/concat/production", status_code=303)


@router.get("/concat/production")
async def production_page(request: Request, principal: Principal = Depends(current_principal)):
    return _page(request, principal, 0)


@router.get("/concat/media")
async def media_page(request: Request, principal: Principal = Depends(current_principal)):
    return _page(request, principal, 1)


@router.get("/concat/gpu-config")
async def gpu_page(request: Request, principal: Principal = Depends(admin_principal)):
    return _page(request, principal, 2)


@router.get("/concat/assets/cloud_render.js")
async def script(_: Principal = Depends(current_principal)):
    return FileResponse(_BASE / "assets" / "cloud_render.js", media_type="application/javascript",
                        headers={"Cache-Control": "private,no-store", "X-Content-Type-Options": "nosniff"})


@router.get("/concat/assets/cloud_render.css")
async def styles(_: Principal = Depends(current_principal)):
    return FileResponse(_BASE / "assets" / "cloud_render.css", media_type="text/css",
                        headers={"Cache-Control": "private,no-store", "X-Content-Type-Options": "nosniff"})


@router.get("/api/v1/concat/gpu-config")
@router.get("/api/cloud-render/config")
async def read_config(request: Request, principal: Principal = Depends(admin_principal)):
    return _manager(request, principal).config()


@router.post("/api/cloud-render/config")
async def save_config(request: Request, principal: Principal = Depends(admin_principal)):
    _csrf(request)
    return _manager(request, principal).save(await request.json())


@router.post("/api/cloud-render/token/rotate")
async def rotate_token(request: Request, principal: Principal = Depends(admin_principal)):
    _csrf(request)
    return _manager(request, principal).rotate_token()


@router.post("/api/cloud-render/gpu/test")
async def test_worker(request: Request, principal: Principal = Depends(admin_principal)):
    _csrf(request)
    return await run_in_threadpool(_manager(request, principal).probe)


@router.post("/api/cloud-render/gpu/connect")
async def connect_worker(request: Request, principal: Principal = Depends(admin_principal)):
    _csrf(request)
    return await run_in_threadpool(_manager(request, principal).probe, True)


@router.post("/api/cloud-render/gpu/worker/{action}")
async def manual_worker(action: str, request: Request, principal: Principal = Depends(admin_principal)):
    _csrf(request)
    return await run_in_threadpool(_manager(request, principal).salad_worker.manual, action)


@router.post("/api/cloud-render/gpu/auto-retry")
async def retry_auto_worker(request: Request, principal: Principal = Depends(admin_principal)):
    _csrf(request)
    return _manager(request, principal).salad_worker.retry()


@router.post("/api/cloud-render/gpu/disconnect")
async def disconnect_worker(request: Request, principal: Principal = Depends(admin_principal)):
    _csrf(request)
    return _manager(request, principal).disconnect()


@router.get("/api/v1/concat/production")
@router.get("/api/cloud-render/production")
async def read_production(request: Request, principal: Principal = Depends(current_principal)):
    result = _manager(request, principal).production.snapshot(_owner(principal))
    if principal.is_admin:
        from app.modules.admin.security import get_security
        # Test-only injected identities may not have a real account database.
        if getattr(request.app.state, "identity_resolver", None) is None:
            names = {owner_key(u["username"]): u["username"] for u in get_security(request).users()}
            for item in result["items"]:
                item["owner"] = names.get(item["owner_key"], "Administrator")
    for item in result["items"]:
        item.pop("owner_key", None)
    return result


@router.get('/api/cloud-render/metrics/report')
async def metrics_report(request: Request, hours: int = 24,
                         principal: Principal = Depends(admin_principal)):
    if hours not in (1, 24, 168):
        raise HTTPException(400, 'Choose 1, 24 or 168 hours')
    report = await run_in_threadpool(_manager(request, principal).metrics.report, hours)
    return StreamingResponse((report[i:i+65536] for i in range(0, len(report), 65536)),
        media_type='text/plain; charset=utf-8',
        headers={'Content-Disposition': 'attachment; filename="concat-performance.txt"',
                 'Cache-Control': 'private,no-store', 'X-Content-Type-Options': 'nosniff'})


@router.post("/api/cloud-render/production/scan")
async def scan_production(request: Request, principal: Principal = Depends(current_principal)):
    _csrf(request)
    body = await request.json()
    if not isinstance(body, dict):
        raise HTTPException(400, "Drive link body must be an object")
    return await run_in_threadpool(_manager(request, principal).production.scan, body.get("link"), _owner(principal))


@router.get('/api/cloud-render/production/drive-source')
async def read_drive_source(request: Request, principal: Principal = Depends(current_principal)):
    from fastapi.responses import JSONResponse
    result = await run_in_threadpool(_manager(request, principal).production.drive_source, _owner(principal))
    return JSONResponse(result, headers={'Cache-Control': 'private,no-store'})


@router.post('/api/cloud-render/production/drive-source')
async def save_drive_source(request: Request, principal: Principal = Depends(current_principal)):
    _csrf(request)
    try:
        body = await request.json()
    except ValueError:
        raise HTTPException(400, 'Provide a JSON Drive link object') from None
    return await run_in_threadpool(_manager(request, principal).production.save_drive_source,
                                  body, _owner(principal))


@router.get('/api/cloud-render/production/auto-sync')
async def read_auto_sync(request: Request, principal: Principal = Depends(current_principal)):
    manager = _manager(request, principal)
    def _read():
        with manager.connection() as con:
            row = con.execute(
                "SELECT val FROM config WHERE key='auto_drive_sync_enabled'").fetchone()
        return {"enabled": not row or row[0] != '0'}
    return await run_in_threadpool(_read)


@router.post('/api/cloud-render/production/auto-sync')
async def save_auto_sync(request: Request, principal: Principal = Depends(current_principal)):
    _csrf(request)
    body = await request.json()
    enabled = bool(body.get("enabled")) if isinstance(body, dict) else True
    manager = _manager(request, principal)
    def _save():
        with manager.connection() as con:
            con.execute("INSERT INTO config(key,val) VALUES('auto_drive_sync_enabled',?) "
                        "ON CONFLICT(key) DO UPDATE SET val=excluded.val",
                        ('1' if enabled else '0',))
            con.commit()
        return {"enabled": enabled}
    return await run_in_threadpool(_save)


@router.post('/api/cloud-render/production/sync-drive')
async def sync_drive_source(request: Request, principal: Principal = Depends(current_principal)):
    _csrf(request)
    return await run_in_threadpool(_manager(request, principal).production.sync_drive_source, _owner(principal))


@router.post("/api/cloud-render/production/queue/{action}")
async def control_queue(action: str, request: Request, principal: Principal = Depends(admin_principal)):
    _csrf(request)
    return _manager(request, principal).production.control(action)


@router.post("/api/cloud-render/production/jobs/{job}/{action}")
async def update_job(job: int, action: str, request: Request, principal: Principal = Depends(current_principal)):
    _csrf(request)
    return _manager(request, principal).production.action(job, action, _owner(principal))


@router.get("/api/v1/concat/media")
@router.get("/api/cloud-render/media")
async def read_media(request: Request, principal: Principal = Depends(current_principal)):
    result = _manager(request, principal).listing(_owner(principal))
    if principal.is_admin and getattr(request.app.state, "identity_resolver", None) is None:
        from app.modules.admin.security import get_security
        names = {owner_key(u["username"]): u["username"] for u in get_security(request).users()}
        for item in result["items"]:
            item["owner"] = names.get(item["owner_key"], "Administrator")
    for item in result["items"]:
        item.pop("owner_key", None)
    return result


@router.post("/api/cloud-render/media/{job}/rename")
async def rename(job: str, request: Request, principal: Principal = Depends(current_principal)):
    _csrf(request)
    body = await request.json()
    if not isinstance(body, dict):
        raise HTTPException(400, "Rename body must be an object")
    return _media_manager(request, principal, job).rename(job, body.get("name", ""))


@router.post("/api/cloud-render/media/{job}/drive")
async def upload_to_drive(job: str, request: Request, principal: Principal = Depends(current_principal)):
    _csrf(request)
    return _media_manager(request, principal, job).queue(job)


@router.delete("/api/cloud-render/media/{job}")
async def delete_media(job: str, request: Request, principal: Principal = Depends(current_principal)):
    _csrf(request)
    return _media_manager(request, principal, job).delete(job)


@router.get("/api/cloud-render/media/{job}/file")
async def media_file(job: str, request: Request, principal: Principal = Depends(current_principal)):
    owner = _media_manager(request, principal, job)
    local = owner.local(job)
    with owner.connection() as con:
        row = con.execute("SELECT name,state FROM files WHERE id=?", (job,)).fetchone()
    if not row or row["state"] not in ("ready", "failed", "queued") or not local.is_file() or local.is_symlink():
        raise HTTPException(404, "Local MP4 unavailable")
    return FileResponse(
        local, media_type="video/mp4", filename=row["name"],
        content_disposition_type=("attachment" if request.query_params.get("download") == "1" else "inline"),
        headers={"Cache-Control": "private,no-store", "X-Content-Type-Options": "nosniff"})


@router.post("/api/cloud-render/ingest/{job}/chunk")
async def ingest(job: str, request: Request, index: int, name: str, size: int, sha256: str):
    # The Salad worker uses a rotating per-owner token; not a browser cookie.
    manager = get_registry(request.app).by_receiver_token(
        request.headers.get("X-Cloud-Render-Token", ""))
    data = bytearray()
    async for chunk in request.stream():
        if len(data) + len(chunk) > CHUNK_MAX:
            raise HTTPException(413, "Chunk too large")
        data.extend(chunk)
    return await run_in_threadpool(
        manager.receive, job, index, bytes(data), name=name, size=size, sha=sha256)
