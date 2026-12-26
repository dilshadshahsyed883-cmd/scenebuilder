"""Clip Extractor page + owner-scoped API. Same auth/CSRF pattern as concat."""
from __future__ import annotations

import hmac
import json
import re
import secrets
from pathlib import Path
from urllib.parse import urlsplit

from fastapi import APIRouter, Depends, File, HTTPException, Request, UploadFile
from fastapi.responses import FileResponse, JSONResponse, Response
from fastapi.templating import Jinja2Templates
from starlette.concurrency import run_in_threadpool

from app.auth import Principal, current_principal
from app.contracts.navigation import CLIP_EXTRACTOR, MASTER_LOG
from .api_token import generate_token, revoke_token, token_status, verify_token
from .batch import BatchError, parse_link_keyword, validate_settings
from .core import (ClipError, MAX_JSON_BYTES, get_store, owner_key,
                   parse_payload, public_job, worker_health)
from .transcript import TranscriptError, get_transcript_store
from . import file_inbox
from .master_log import read_logs

_BASE = Path(__file__).resolve().parent
_TEMPLATES = Jinja2Templates(directory=str(_BASE / "templates"))
_CSRF = re.compile(r"[A-Za-z0-9_-]{43,128}\Z")

router = APIRouter()


def _bearer(request: Request) -> str | None:
    auth = request.headers.get("authorization", "")
    if auth.lower().startswith("bearer "):
        return auth[7:].strip()
    return None


async def clip_principal(request: Request) -> Principal:
    """Session principal, or Muse Access bearer token (owner-scoped).

    Bearer works only on the job/batch API routes that use this
    dependency. Proxy, token management and the page keep session-only
    dependencies and reject bearer outright via _no_bearer.
    """
    token = _bearer(request)
    if token is not None:
        owner = verify_token(token)
        if owner is None:
            raise HTTPException(401, "Invalid or revoked API token")
        request.state.clip_bearer = True
        return Principal(owner, is_admin=False, is_active=True,
                         concat_granted=True)
    return await current_principal(request)


def _no_bearer(request: Request):
    if _bearer(request) is not None:
        raise HTTPException(403, "API token cannot access this endpoint")


def _csrf(request: Request):
    if getattr(request.state, "clip_bearer", False):
        return
    actual = request.headers.get("X-Clip-CSRF", "")
    expected = request.cookies.get("clip_csrf", "")
    if not _CSRF.fullmatch(expected or "") or not hmac.compare_digest(actual, expected or ""):
        raise HTTPException(403, "Clip Extractor CSRF token required")
    origin = request.app.state.settings.origin
    for header in ("origin", "referer"):
        supplied = request.headers.get(header)
        if supplied:
            parsed = urlsplit(supplied)
            if parsed.scheme + "://" + parsed.netloc != origin:
                raise HTTPException(403, "Cross-origin request denied")


async def _body(request: Request) -> dict:
    if int(request.headers.get("content-length") or 0) > MAX_JSON_BYTES + 65536:
        raise HTTPException(413, "JSON larger than 2 MB")
    try:
        data = await request.json()
    except Exception:
        raise HTTPException(400, "Request body must be JSON") from None
    if not isinstance(data, dict):
        raise HTTPException(400, "Request body must be a JSON object")
    return data


def _parsed(data: dict) -> dict:
    text = data.get("json_text")
    if not isinstance(text, str) or not text.strip():
        raise HTTPException(400, "Paste or drop a clips JSON first")
    try:
        return parse_payload(text)
    except ClipError as exc:
        raise HTTPException(400, str(exc)) from None


@router.get("/clip-extractor")
async def page(request: Request, principal: Principal = Depends(current_principal)):
    _no_bearer(request)
    token = request.cookies.get("clip_csrf", "")
    if not _CSRF.fullmatch(token or ""):
        token = secrets.token_urlsafe(32)
    store = get_store(request.app)
    reply = _TEMPLATES.TemplateResponse(
        request=request, name="clip_extractor.html",
        context={"principal": principal, "page": CLIP_EXTRACTOR[0],
                 "csrf_token": token,
                 "health": worker_health(
                     store.parallel(owner_key(principal.username)))},
        headers={"Cache-Control": "private,no-store",
                 "X-Content-Type-Options": "nosniff"})
    reply.set_cookie("clip_csrf", token, secure=True, httponly=True,
                     samesite="strict", path="/")
    return reply


@router.get("/clip-extractor/assets/clip_extractor.js")
async def script(_: Principal = Depends(current_principal)):
    return FileResponse(_BASE / "assets" / "clip_extractor.js",
                        media_type="application/javascript",
                        headers={"Cache-Control": "private,no-store",
                                 "X-Content-Type-Options": "nosniff"})


@router.get("/clip-extractor/assets/clip_extractor.css")
async def styles(_: Principal = Depends(current_principal)):
    return FileResponse(_BASE / "assets" / "clip_extractor.css",
                        media_type="text/css",
                        headers={"Cache-Control": "private,no-store",
                                 "X-Content-Type-Options": "nosniff"})


@router.post("/api/clip-extractor/preview")
async def preview(request: Request, _: Principal = Depends(clip_principal)):
    _csrf(request)
    parsed = _parsed(await _body(request))
    return {"kind": parsed["kind"], "count": parsed["count"],
            "supporting": parsed["supporting"], "broll": parsed["broll"],
            "names": [s["name"] for s in parsed["segments"][:10]]}


@router.get("/api/clip-extractor/jobs")
async def list_jobs(request: Request, principal: Principal = Depends(clip_principal)):
    store = get_store(request.app)
    owner = owner_key(principal.username)
    jobs = await run_in_threadpool(store.load, owner)
    return {"health": worker_health(store.parallel(owner)),
            "jobs": [public_job(j) for j in jobs]}


@router.post("/api/clip-extractor/settings")
async def save_settings(request: Request,
                        principal: Principal = Depends(clip_principal)):
    """Parallel workers 1/2/3. Chalti job par live apply hota hai."""
    _csrf(request)
    data = await _body(request)
    store = get_store(request.app)
    owner = owner_key(principal.username)
    try:
        value = await run_in_threadpool(
            store.set_parallel, owner, data.get("parallel"))
    except ClipError as exc:
        raise HTTPException(400, str(exc)) from None
    return {"parallel": value, "health": worker_health(value)}


@router.post("/api/clip-extractor/jobs")
async def create_job(request: Request, principal: Principal = Depends(clip_principal)):
    _csrf(request)
    data = await _body(request)
    parsed = _parsed(data)
    store = get_store(request.app)
    try:
        job = await run_in_threadpool(
            store.create_job, owner_key(principal.username), parsed,
            str(data.get("label") or "")[:120])
    except ClipError as exc:
        raise HTTPException(400, str(exc)) from None
    return {"job": public_job(job)}


@router.post("/api/clip-extractor/jobs/{job_id}/action")
async def job_action(job_id: str, request: Request,
                     principal: Principal = Depends(clip_principal)):
    _csrf(request)
    data = await _body(request)
    store = get_store(request.app)
    owner = owner_key(principal.username)
    action = str(data.get("action") or "")
    try:
        if action == "delete_job":
            if not await run_in_threadpool(store.delete_job, owner, job_id):
                raise HTTPException(404, "Job not found")
            return {"deleted": job_id}
        if action == "remove_completed":
            removed = await run_in_threadpool(store.remove_completed, owner)
            return {"removed": removed}
        clip_ids = data.get("clip_ids") if isinstance(data.get("clip_ids"), list) else []
        job = await run_in_threadpool(store.action, owner, job_id, action, clip_ids)
    except ClipError as exc:
        raise HTTPException(400, str(exc)) from None
    if job is None:
        raise HTTPException(404, "Job not found")
    return {"job": public_job(job)}


@router.get("/api/clip-extractor/jobs/{job_id}/zip")
async def download_zip(job_id: str, request: Request,
                       principal: Principal = Depends(clip_principal)):
    store = get_store(request.app)
    owner = owner_key(principal.username)
    try:
        path = await run_in_threadpool(store.build_zip, owner, job_id)
    except ClipError as exc:
        raise HTTPException(409, str(exc)) from None
    if path is None:
        raise HTTPException(404, "Job not found")
    job = store.get_job(owner, job_id)
    name = re.sub(r"[^A-Za-z0-9 _-]+", "", job["label"]).strip() or "clips"
    return FileResponse(path, media_type="application/zip",
                        filename=f"{name}.zip",
                        headers={"Cache-Control": "private,no-store",
                                 "X-Content-Type-Options": "nosniff"})



@router.get("/api/clip-extractor/jobs/{job_id}/failed-json")
async def download_failed_json(job_id: str, request: Request,
                               principal: Principal = Depends(clip_principal)):
    """Sirf fail/pending clips ka JSON, PC HyperFame Import JSON ke liye."""
    store = get_store(request.app)
    job = await run_in_threadpool(
        store.get_job, owner_key(principal.username), job_id)
    if not job:
        raise HTTPException(404, "Job not found")
    grouped: dict[str, list[dict]] = {}
    for clip in job.get("clips") or []:
        if clip.get("state") not in ("failed", "pending"):
            continue
        grouped.setdefault(clip["url"], []).append(
            {"name": clip["name"], "start": clip["start"], "end": clip["end"]})
    payload = {"version": 1, "videos": [
        {"url": url, "segments": segs} for url, segs in grouped.items()]}
    name = re.sub(r"[^A-Za-z0-9 _-]+", "", job.get("label") or "").strip() or "clips"
    return Response(json.dumps(payload, indent=2),
                    media_type="application/json",
                    headers={"Content-Disposition":
                             f'attachment; filename="{name}-failed.json"',
                             "Cache-Control": "private,no-store",
                             "X-Content-Type-Options": "nosniff"})

# -- YouTube Batch + Auto Select ---------------------------------------
def _batch(data: dict):
    try:
        rows, warnings = parse_link_keyword(data.get("text") or "")
        settings = validate_settings(data.get("settings") or {})
    except BatchError as exc:
        raise HTTPException(400, str(exc)) from None
    return rows, warnings, settings


@router.post("/api/clip-extractor/batch/preview")
async def batch_preview(request: Request,
                        _: Principal = Depends(clip_principal)):
    _csrf(request)
    rows, warnings, settings = _batch(await _body(request))
    return {"sources": len(rows), "warnings": warnings, "settings": settings,
            "rows": [{"url": r["url"], "keyword": r["keyword"]} for r in rows]}


@router.post("/api/clip-extractor/batch/auto-select")
async def batch_auto_select(request: Request,
                            principal: Principal = Depends(clip_principal)):
    _csrf(request)
    rows, warnings, settings = _batch(await _body(request))
    store = get_store(request.app)
    try:
        job = await run_in_threadpool(
            store.create_batch_job, owner_key(principal.username),
            rows, settings, True)
    except ClipError as exc:
        raise HTTPException(400, str(exc)) from None
    return {"job": public_job(job), "warnings": warnings}


@router.post("/api/clip-extractor/batch/start")
async def batch_start(request: Request,
                      principal: Principal = Depends(clip_principal)):
    _csrf(request)
    data = await _body(request)
    rows, warnings, settings = _batch(data)
    store = get_store(request.app)
    owner = owner_key(principal.username)
    preset = None
    auto_job_id = str(data.get("auto_job_id") or "")
    if auto_job_id:
        preset = await run_in_threadpool(store.get_job, owner, auto_job_id)
        if not preset or not preset.get("selected_json"):
            raise HTTPException(400, "Auto Select result not ready; "
                                     "run Auto Select again")
    try:
        job = await run_in_threadpool(
            store.create_batch_job, owner, rows, settings, False, preset)
    except ClipError as exc:
        raise HTTPException(400, str(exc)) from None
    return {"job": public_job(job), "warnings": warnings}


@router.get("/api/clip-extractor/jobs/{job_id}/json")
async def download_json(job_id: str, request: Request,
                        principal: Principal = Depends(clip_principal)):
    store = get_store(request.app)
    job = await run_in_threadpool(
        store.get_job, owner_key(principal.username), job_id)
    if not job or not job.get("selected_json"):
        raise HTTPException(404, "Selected JSON not ready")
    import json as _json
    return Response(_json.dumps(job["selected_json"], indent=2),
                    media_type="application/json",
                    headers={"Content-Disposition":
                             'attachment; filename="selected-broll.json"',
                             "Cache-Control": "private,no-store",
                             "X-Content-Type-Options": "nosniff"})


@router.get("/api/clip-extractor/jobs/{job_id}/contact-sheet")
async def download_contact(job_id: str, request: Request,
                           principal: Principal = Depends(clip_principal)):
    store = get_store(request.app)
    owner = owner_key(principal.username)
    job = await run_in_threadpool(store.get_job, owner, job_id)
    if not job or not job.get("contact_sheet"):
        raise HTTPException(404, "Contact sheet not ready")
    path = store.owner_dir(owner) / job["contact_sheet"]
    if not path.is_file():
        raise HTTPException(404, "Contact sheet not ready")
    return FileResponse(path, media_type="image/jpeg",
                        filename="contact-sheet.jpg",
                        headers={"Cache-Control": "private,no-store",
                                 "X-Content-Type-Options": "nosniff"})




@router.get("/master-log")
async def master_log_page(request: Request, principal: Principal = Depends(current_principal)):
    _no_bearer(request)
    return _TEMPLATES.TemplateResponse(
        request=request, name="master_log.html",
        context={"principal": principal, "page": MASTER_LOG[0]},
        headers={"Cache-Control": "private,no-store", "X-Content-Type-Options": "nosniff"})


@router.get("/api/clip-extractor/logs")
async def master_logs(request: Request, principal: Principal = Depends(clip_principal)):
    q = request.query_params
    logs = await run_in_threadpool(
        read_logs, principal.username, source=q.get("source", ""),
        level=q.get("level", ""), search=q.get("search", ""),
        limit=int(q.get("limit") or 300),
        admin=bool(principal.is_admin and not getattr(request.state, "clip_bearer", False)))
    return {"logs": logs}

# -- VPS file inbox (Muse uploads, PC downloads signed link) ----------
@router.post("/api/clip-extractor/files")
async def inbox_upload(request: Request, file: UploadFile = File(...),
                       principal: Principal = Depends(clip_principal)):
    _csrf(request)
    data = await file.read(file_inbox.MAX_BYTES + 1)
    if len(data) > file_inbox.MAX_BYTES:
        raise HTTPException(413, "File exceeds 500 MB")
    meta = await run_in_threadpool(file_inbox.save, principal.username,
                                   file.filename or "file", data)
    origin = request.app.state.settings.origin.rstrip("/")
    return {**meta, "download_url": origin + meta["download_path"]}


@router.get("/api/clip-extractor/files")
async def inbox_list(principal: Principal = Depends(clip_principal)):
    return {"files": await run_in_threadpool(file_inbox.list_files, principal.username)}


@router.get("/api/clip-extractor/files/{file_id}/download")
async def inbox_download(file_id: str, request: Request):
    meta = await run_in_threadpool(file_inbox.get, file_id)
    if not meta:
        raise HTTPException(404, "File not found or expired")
    token = _bearer(request)
    if token is not None:
        owner = verify_token(token)
        if owner is None or owner_key(owner) != meta.get("owner"):
            raise HTTPException(401, "Invalid or revoked API token")
    elif not file_inbox.verify_signed(file_id, request.query_params.get("exp", ""),
                                      request.query_params.get("sig", "")):
        raise HTTPException(401, "Signed download link required")
    return FileResponse(file_inbox.file_path(file_id),
                        filename=meta.get("filename") or "file",
                        media_type="application/octet-stream")


@router.delete("/api/clip-extractor/files/{file_id}")
async def inbox_delete(file_id: str, request: Request,
                       principal: Principal = Depends(clip_principal)):
    _csrf(request)
    ok = await run_in_threadpool(file_inbox.delete, principal.username, file_id)
    if not ok:
        raise HTTPException(404, "File not found")
    return {"deleted": True, "id": file_id}

# -- Transcript auto-pull (session UI + Muse Access bearer) ----------
@router.post("/api/clip-extractor/transcripts")
async def create_transcripts(request: Request,
                             principal: Principal = Depends(clip_principal)):
    _csrf(request)
    data = await _body(request)
    store = get_transcript_store(request.app)
    try:
        job = await run_in_threadpool(
            store.create_job, owner_key(principal.username),
            data.get("urls"), bool(data.get("force")))
    except TranscriptError as exc:
        raise HTTPException(400, str(exc)) from None
    return {"job": job}


@router.get("/api/clip-extractor/transcripts/{job_id}")
async def transcript_status(job_id: str, request: Request,
                            principal: Principal = Depends(clip_principal)):
    store = get_transcript_store(request.app)
    job = await run_in_threadpool(
        store.get_job, owner_key(principal.username), job_id)
    if not job:
        raise HTTPException(404, "Transcript job not found")
    return {"job": job}


@router.get("/api/clip-extractor/transcripts/{job_id}/json")
async def transcript_json(job_id: str, request: Request,
                          principal: Principal = Depends(clip_principal)):
    store = get_transcript_store(request.app)
    result = await run_in_threadpool(
        store.result, owner_key(principal.username), job_id)
    if not result:
        raise HTTPException(404, "Transcript job not found")
    return Response(json.dumps(result, indent=2),
                    media_type="application/json",
                    headers={"Content-Disposition":
                             'attachment; filename="transcripts.json"',
                             "Cache-Control": "private,no-store",
                             "X-Content-Type-Options": "nosniff"})


@router.get("/api/clip-extractor/transcripts/{job_id}/zip")
async def transcript_zip(job_id: str, request: Request,
                         principal: Principal = Depends(clip_principal)):
    store = get_transcript_store(request.app)
    path = await run_in_threadpool(
        store.build_zip, owner_key(principal.username), job_id)
    if not path:
        raise HTTPException(404, "Transcript ZIP not ready")
    return FileResponse(path, media_type="application/zip",
                        filename="transcripts.zip",
                        headers={"Cache-Control": "private,no-store",
                                 "X-Content-Type-Options": "nosniff"})


# -- Proxy settings popup (admin edits, everyone sees status) -----------
from app.auth import admin_principal
from .download import (DownloadError, clear_proxy_config, load_proxy_config,
                       masked_proxy, parse_proxy_lines, proxy_status,
                       resolve_proxies, save_proxy_config, test_proxy)


@router.get("/api/clip-extractor/proxy")
async def get_proxy(request: Request,
                    principal: Principal = Depends(current_principal)):
    _no_bearer(request)
    return {**proxy_status(), "is_admin": principal.is_admin}


@router.post("/api/clip-extractor/proxy")
async def save_proxy(request: Request,
                     principal: Principal = Depends(admin_principal)):
    _no_bearer(request)
    _csrf(request)
    data = await _body(request)
    enabled = bool(data.get("enabled"))
    raw = data.get("urls")
    if raw is None:
        raw = data.get("url") or ""
    try:
        urls = parse_proxy_lines(raw)
    except DownloadError as exc:
        raise HTTPException(400, str(exc)) from None
    if not urls:  # blank keeps the saved list
        saved = load_proxy_config()
        urls = saved["urls"] if saved else []
    if enabled and not urls and not resolve_proxies():
        raise HTTPException(
            400, "Enter at least one proxy first, or keep proxy off")
    await run_in_threadpool(save_proxy_config, enabled, urls)
    return {**proxy_status(), "is_admin": True}


@router.post("/api/clip-extractor/proxy/test")
async def test_proxy_route(request: Request,
                           principal: Principal = Depends(admin_principal)):
    _no_bearer(request)
    _csrf(request)
    data = await _body(request)
    raw = data.get("urls")
    if raw is None:
        raw = data.get("url") or ""
    try:
        urls = parse_proxy_lines(raw) or resolve_proxies()
    except DownloadError as exc:
        raise HTTPException(400, str(exc)) from None
    if not urls:
        raise HTTPException(400, "No proxy configured to test")

    def run_tests():
        results = []
        for url in urls:
            try:
                results.append({"masked": masked_proxy(url), "ok": True,
                                "exit_ip": test_proxy(url)})
            except DownloadError as exc:
                results.append({"masked": masked_proxy(url), "ok": False,
                                "error": str(exc)})
        return results

    results = await run_in_threadpool(run_tests)
    first_ok = next((r for r in results if r["ok"]), None)
    if first_ok is None:
        raise HTTPException(502, results[0]["error"])
    return {"ok": True, "exit_ip": first_ok["exit_ip"],
            "results": results}


@router.post("/api/clip-extractor/proxy/clear")
async def clear_proxy(request: Request,
                      principal: Principal = Depends(admin_principal)):
    _no_bearer(request)
    _csrf(request)
    await run_in_threadpool(clear_proxy_config)
    return {**proxy_status(), "is_admin": True}


# -- Muse Access API token (admin session only, never bearer) ----------
@router.get("/api/clip-extractor/api-token")
async def get_api_token(request: Request,
                        principal: Principal = Depends(admin_principal)):
    _no_bearer(request)
    return {**token_status(), "is_admin": True}


@router.post("/api/clip-extractor/api-token/generate")
async def generate_api_token(request: Request,
                             principal: Principal = Depends(admin_principal)):
    _no_bearer(request)
    _csrf(request)
    token = await run_in_threadpool(generate_token, principal.username)
    # Full token shown exactly once, in this response only.
    return {"token": token, **token_status()}


@router.post("/api/clip-extractor/api-token/revoke")
async def revoke_api_token(request: Request,
                           principal: Principal = Depends(admin_principal)):
    _no_bearer(request)
    _csrf(request)
    await run_in_threadpool(revoke_token)
    return token_status()


# -- Outbound webhook (admin session only, never bearer) ---------------
from .webhook import (WebhookError, ack_event, clear_webhook,
                      list_events, receive_inbox, save_webhook,
                      test_ping, webhook_status)


@router.get("/api/clip-extractor/webhook")
async def get_webhook(request: Request,
                      principal: Principal = Depends(admin_principal)):
    _no_bearer(request)
    return {**webhook_status(), "is_admin": True}


@router.post("/api/clip-extractor/webhook")
async def save_webhook_route(request: Request,
                             principal: Principal = Depends(admin_principal)):
    _no_bearer(request)
    _csrf(request)
    data = await _body(request)
    try:
        status = await run_in_threadpool(
            save_webhook, owner_key(principal.username),
            str(data.get("url") or ""), bool(data.get("enabled", True)))
    except WebhookError as exc:
        raise HTTPException(400, str(exc)) from None
    # "secret" is present only on first save, shown exactly once.
    return {**status, "is_admin": True}


@router.post("/api/clip-extractor/webhook/test")
async def test_webhook_route(request: Request,
                             principal: Principal = Depends(admin_principal)):
    _no_bearer(request)
    _csrf(request)
    try:
        record = await run_in_threadpool(test_ping)
    except WebhookError as exc:
        raise HTTPException(400, str(exc)) from None
    if not record.get("ok"):
        raise HTTPException(
            502, f"Webhook test failed (host {record.get('host')}, "
                 f"status {record.get('status')}, "
                 f"{record.get('attempts')} attempts)")
    return {"ok": True, "host": record.get("host"),
            "status": record.get("status")}


@router.post("/api/clip-extractor/webhook/clear")
async def clear_webhook_route(request: Request,
                              principal: Principal = Depends(admin_principal)):
    _no_bearer(request)
    _csrf(request)
    status = await run_in_threadpool(clear_webhook)
    return {**status, "is_admin": True}


@router.post("/api/clip-extractor/webhook-inbox")
async def webhook_inbox(request: Request):
    """External signed events (e.g. HyperFame on the PC). No session,
    no bearer: X-HyperFame-Signature with the shared secret is the
    auth, plus payload cap and replay window in receive_inbox."""
    if int(request.headers.get("content-length") or 0) > 64 * 1024:
        raise HTTPException(413, "Event larger than 64 KB")
    raw = await request.body()
    try:
        return await run_in_threadpool(
            receive_inbox, raw,
            request.headers.get("X-HyperFame-Signature", ""))
    except WebhookError as exc:
        status = 401 if "signature" in str(exc) else 400
        raise HTTPException(status, str(exc)) from None


@router.get("/api/clip-extractor/events")
async def get_events(request: Request,
                     principal: Principal = Depends(clip_principal)):
    """Muse reads here with its bearer token: ?since=<received_at or
    last event_id>&unacked=1. Owner-scoped like jobs."""
    since = request.query_params.get("since") or None
    unacked = request.query_params.get("unacked") in ("1", "true", "yes")
    events = await run_in_threadpool(
        list_events, owner_key(principal.username), since, unacked)
    return {"events": events,
            "cursor": events[-1]["received_at"] if events else since}


@router.post("/api/clip-extractor/events/{event_id}/ack")
async def ack_event_route(event_id: str, request: Request,
                          principal: Principal = Depends(clip_principal)):
    _csrf(request)  # bearer exempt, session needs CSRF
    found = await run_in_threadpool(
        ack_event, owner_key(principal.username), event_id)
    if not found:
        raise HTTPException(404, "Event not found")
    return {"acked": event_id}
