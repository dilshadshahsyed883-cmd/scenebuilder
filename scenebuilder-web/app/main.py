"""Independent ASGI entrypoint. No source imports from the VPS_1 repository."""
from contextlib import asynccontextmanager
from fastapi import Depends, FastAPI, Request, HTTPException
from fastapi.responses import RedirectResponse, JSONResponse
from fastapi.staticfiles import StaticFiles
from pathlib import Path
from app.auth import Principal, current_principal
from app.config import load_settings
from app.modules.admin.security import COOKIE, SESSION_COOKIE_MAX_AGE
from app.modules.dashboard.routes import router as dashboard_router
from app.modules.dashboard.providers import ConcatDashboardProvider, UploaderDashboardProvider
from app.modules.concat.routes import router as concat_router
from app.modules.uploader.routes import router as uploader_router
from app.modules.admin.routes import router as admin_router
from app.modules.clip_extractor.routes import router as clip_extractor_router

def create_app():
    settings = load_settings()
    app = FastAPI(title=settings.app_name, version="0.1.0", docs_url=None, redoc_url=None, openapi_url=None)
    app.state.settings = settings
    app.state.identity_resolver = None  # Production resolves only revocable Scene SSO; tests may inject fixtures.
    app.state.concat_dashboard_provider = ConcatDashboardProvider(app)
    app.state.uploader_dashboard_provider = UploaderDashboardProvider(app)
    app.mount("/static", StaticFiles(directory=str(Path(__file__).parent / "static")), name="static")
    app.include_router(dashboard_router)
    app.include_router(concat_router)
    app.include_router(uploader_router)
    app.include_router(admin_router)
    app.include_router(clip_extractor_router)

    @app.middleware("http")
    async def renew_admin_cookie(request: Request, call_next):
        response = await call_next(request)
        token = getattr(request.state, "concat_authenticated_token", None)
        # Never overwrite login rotation or logout's cookie deletion.
        has_session_cookie = any(
            value.startswith(COOKIE + "=")
            for value in response.headers.getlist("set-cookie")
        )
        if token and response.status_code < 400 and not has_session_cookie:
            response.set_cookie(COOKIE, token, max_age=SESSION_COOKIE_MAX_AGE,
                                secure=True, httponly=True, samesite="lax", path="/")
        return response

    @app.get("/healthz")
    async def health():
        return {"ok": True, "service": "concat-web"}

    @app.exception_handler(HTTPException)
    async def auth_redirect(request: Request, exc: HTTPException):
        # Browser navigation redirects; APIs and service probes remain fail closed.
        path = request.url.path
        page = path in {"/", "/dashboard", "/admin", "/concat", "/concat/", "/cloud-render/",
                        "/concat/production", "/concat/media", "/concat/gpu-config",
                        "/concat-uploader", "/concat-uploader/", "/concat-uploader/sheets-sync",
                        "/concat-uploader/channels", "/concat-uploader/upload-engine", "/concat-uploader/queue",
                        "/clip-extractor", "/master-log"}
        if exc.status_code == 401 and request.method == "GET" and page and (path == "/" or "text/html" in request.headers.get("accept", "")):
            return RedirectResponse("/auth/login", status_code=303, headers={"Cache-Control": "no-store"})
        return JSONResponse({"detail": exc.detail}, status_code=exc.status_code, headers=exc.headers)

    @app.get("/", include_in_schema=False)
    async def home(principal: Principal = Depends(current_principal)):
        return RedirectResponse("/dashboard" if principal.is_admin else "/concat/production", status_code=303)

    @app.get("/api/v1/session")
    async def session(principal: Principal = Depends(current_principal)):
        return {"username": principal.username, "is_admin": principal.is_admin, "concat_granted": True}

    return app

app = create_app()
