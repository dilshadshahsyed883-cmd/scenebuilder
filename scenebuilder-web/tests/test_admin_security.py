"""Standalone Concat admin security tests. Disposable state, no VPS/Scene IO."""
from contextlib import ExitStack
import os
from pathlib import Path
import re
import sqlite3
import tempfile
import time
import unittest
from unittest.mock import patch

from fastapi import HTTPException
from fastapi.testclient import TestClient
from app.auth import Principal, require_owned_resource
from app.main import create_app
from app.modules.admin.security import (
    COOKIE, LOGIN_CSRF_COOKIE, SecurityService, ensure_owner, owned_records,
    password_hash,
)

ORIGIN = "https://concat.scenebuilder.online"
PASSWORD = "Correct-Horse-Staple-Admin-Password-2026"


class LocalAdminSecurityTests(unittest.TestCase):
    def setUp(self):
        self.stack = ExitStack()
        self.addCleanup(self.stack.close)
        self.root = Path(self.stack.enter_context(tempfile.TemporaryDirectory()))
        self.db = self.root / "security.sqlite3"
        self.encoded = password_hash(PASSWORD)
        self.environment = {
            "CONCAT_AUTH_MODE": "local-admin",
            "CONCAT_WEB_PUBLIC_ORIGIN": ORIGIN,
            "CONCAT_WEB_SECURITY_DB": str(self.db),
            "CONCAT_WEB_DATA_ROOT": str(self.root),
            "CONCAT_ADMIN_USERNAME": "owner",
            "CONCAT_ADMIN_PASSWORD_HASH": self.encoded,
            "CONCAT_ADMIN_SESSION_SECRET": "local-admin-private-secret-length-over-32-TEST",
            "LUM_SESSION_SECRET": "different-uploader-private-secret-over-32-TEST",
            "CONCAT_UPLOADER_ENABLED": "0",
        }
        for unused in ("CONCAT_SCENE_SSO_SECRET", "CONCAT_SCENE_USERS_DB",
                       "CONCAT_SCENE_PUBLIC_ORIGIN"):
            self.environment[unused] = ""
        self.stack.enter_context(patch.dict(os.environ, self.environment))
        self.app = create_app()
        self.client = TestClient(self.app, base_url=ORIGIN, follow_redirects=False)
        self.addCleanup(self.client.close)

    def _form(self):
        response = self.client.get("/auth/login")
        self.assertEqual(response.status_code, 200, response.text[:300])
        self.assertIn("Secure", response.headers.get("set-cookie", ""))
        self.assertTrue(self.client.cookies.get(LOGIN_CSRF_COOKIE))
        match = re.search(r'name="csrf" value="([^"]+)"', response.text)
        self.assertIsNotNone(match)
        return match.group(1)

    def _login(self, username="owner", password=PASSWORD, *, csrf=None, origin=ORIGIN):
        if csrf is None:
            csrf = self._form()
        return self.client.post("/auth/login",
                                data={"username": username, "password": password, "csrf": csrf},
                                headers={"Origin": origin}, follow_redirects=False)

    def _signed_in(self):
        response = self._login()
        self.assertEqual(response.status_code, 303, response.text[:300])
        self.assertEqual(response.headers["location"], "/dashboard")
        cookie = response.headers["set-cookie"]
        for required in ("Secure", "HttpOnly", "SameSite=lax"):
            self.assertIn(required.lower(), cookie.lower())
        self.assertTrue(self.client.cookies.get(COOKIE))
        return self.client.get("/api/v1/auth/csrf").json()["csrf_token"]

    def _post(self, path, csrf, data=None, origin=ORIGIN):
        return self.client.post(path, json=data,
                                headers={"X-CSRF-Token": csrf, "Origin": origin})

    def test_six_character_password_can_sign_in(self):
        with patch.dict(os.environ, {"CONCAT_ADMIN_PASSWORD_HASH": password_hash("Ab3!xy")}):
            response = self._login(password="Ab3!xy")
            self.assertEqual(response.status_code, 303, response.text[:300])
            self.assertEqual(response.headers["location"], "/dashboard")
            self.assertEqual(self.client.get("/api/v1/session").status_code, 200)

    def test_password_policy_rejects_short_oversized_and_control_characters(self):
        for password in ("", "abcde", "a" * 1025, "abcde\n", "abcde\x00", None):
            with self.subTest(password=password):
                with self.assertRaisesRegex(ValueError, "at least 6"):
                    password_hash(password)

    def test_fail_closed_before_credentials_and_legacy_scene_endpoints_removed(self):
        with patch.dict(os.environ, {"CONCAT_AUTH_MODE": "", "CONCAT_ADMIN_PASSWORD_HASH": ""}):
            app = create_app()
            with TestClient(app, base_url=ORIGIN) as client:
                self.assertEqual(client.get("/auth/login").status_code, 503)
                self.assertEqual(client.get("/dashboard").status_code, 401)
        for path in ("/auth/scene/start", "/auth/scene/callback"):
            self.assertEqual(self.client.get(path).status_code, 404)
        self.assertEqual(self.client.get("/healthz").status_code, 200)

    def test_forged_headers_and_scene_cookie_cannot_authenticate(self):
        for path in ("/", "/admin", "/api/v1/admin/users", "/api/v1/session",
                     "/dashboard", "/concat/media", "/concat-uploader/queue"):
            with self.subTest(path=path):
                res = self.client.get(path, headers={
                    "X-Auth-User": "owner", "X-Is-Admin": "1",
                    "X-Forwarded-User": "owner", "X-App-Access": "all",
                })
                self.assertEqual(res.status_code, 303 if path == "/" else 401)
        self.client.cookies.set("session", "legacy-scene-session")
        self.assertEqual(self.client.get("/dashboard").status_code, 401)

    def test_local_login_dashboard_concat_uploader_and_admin(self):
        csrf = self._signed_in()
        for path in ("/dashboard", "/concat/production", "/concat/media",
                     "/concat/gpu-config", "/concat-uploader/sheets-sync",
                     "/concat-uploader/queue", "/admin", "/api/v1/session"):
            with self.subTest(path=path):
                response = self.client.get(path)
                self.assertEqual(response.status_code, 200, response.text[:250])
        user = self.client.get("/api/v1/session").json()
        self.assertEqual(user["username"], "owner")
        self.assertTrue(user["is_admin"])
        users = self.client.get("/api/v1/admin/users").json()["users"]
        self.assertEqual(len(users), 1)
        self.assertEqual(users[0]["username"], "owner")
        self.assertEqual(self.client.get("/api/v1/admin/config").json()["identity"],
                         "standalone-local-admin")
        self.assertEqual(self._post("/api/v1/admin/config", csrf,
                                    {"maintenance_mode": False}).status_code, 200)

    def test_managed_accounts_only_two_tabs_and_shared_queue(self):
        from app.modules.concat.tenant import get_registry, owner_key
        csrf = self._signed_in()
        for name in ("alice", "bob"):
            result = self._post("/api/v1/admin/users", csrf, {"username": name, "password": "Managed-test-password!"})
            self.assertEqual(result.status_code, 201, result.text)
        central = get_registry(self.app).for_key(owner_key("owner"))
        with central.connection() as con:
            for name in ("alice", "bob"):
                con.execute("""INSERT INTO production_jobs
                    (remote_id,drive_id,owner_key,name,resource_keys,drive_size,drive_md5,folder_id,drive_path,state)
                    VALUES(?,?,?,?,?,0,'','','','Completed')""",
                    ("test-"+name, "shared-drive-id", owner_key(name), name+".zip", ""))
                con.execute("""INSERT INTO files(id,name,size,sha256,state,owner_key)
                    VALUES(?,?,1,'test','ready',?)""", ("test-"+name, name+".mp4", owner_key(name)))
        self.assertEqual(len(self.client.get("/api/cloud-render/production").json()["items"]), 2)
        self.assertEqual(len(self.client.get("/api/cloud-render/media").json()["items"]), 2)
        with TestClient(self.app, base_url=ORIGIN, follow_redirects=False) as user:
            self.assertEqual(user.get("/").headers["location"], "/auth/login")
            login = user.get("/auth/login")
            nonce = re.search(r'name="csrf" value="([^"]+)"', login.text).group(1)
            response = user.post("/auth/login", data={"username":"ALICE","password":"Managed-test-password!","csrf":nonce},
                                 headers={"Origin":ORIGIN})
            self.assertEqual(response.status_code, 303)
            self.assertEqual(response.headers["location"], "/concat/production")
            self.assertEqual(user.get("/").headers["location"], "/concat/production")
            self.assertFalse(user.get("/api/v1/session").json()["is_admin"])
            page = user.get("/concat/production")
            self.assertEqual(page.status_code, 200)
            self.assertIn('data-tab="production"', page.text)
            self.assertIn('data-tab="media"', page.text)
            self.assertNotIn('data-tab="gpu"', page.text)
            self.assertNotIn('href="/admin"', page.text)
            self.assertNotIn('href="/dashboard"', page.text)
            self.assertNotIn('/concat-uploader/', page.text)
            for path in ("/dashboard","/admin","/concat/gpu-config","/concat-uploader/queue",
                         "/api/v1/dashboard/system","/api/cloud-render/config","/api/v1/admin/users"):
                self.assertEqual(user.get(path).status_code, 403, path)
            jobs = user.get("/api/cloud-render/production").json()["items"]
            self.assertEqual([j["name"] for j in jobs], ["alice.zip"])
            media = user.get("/api/cloud-render/media").json()["items"]
            self.assertEqual([m["name"] for m in media], ["alice.mp4"])
            cloud_csrf = re.search(r'data-csrf="([^"]+)"', page.text).group(1)
            headers = {"X-Cloud-Render-CSRF": cloud_csrf, "Origin": ORIGIN}
            self.assertEqual(user.delete("/api/cloud-render/media/test-bob", headers=headers).status_code, 404)
            self.assertEqual(user.post("/api/cloud-render/production/queue/pause", headers=headers).status_code, 403)
            self.assertEqual(self.client.patch("/api/v1/admin/users/alice", json={"active":False},
                             headers={"X-CSRF-Token":csrf,"Origin":ORIGIN}).status_code, 200)
            self.assertEqual(user.get("/api/v1/session").status_code, 401)

    def test_single_admin_queue_migration_preserves_jobs_media_and_sequence(self):
        from app.modules.concat.engine.cloud_render import CloudRender
        from app.modules.concat.tenant import owner_key
        home = self.root / "migration"
        home.mkdir()
        path = home / "cloud_render.sqlite3"
        with sqlite3.connect(path) as db:
            db.execute("""CREATE TABLE production_jobs(
                id INTEGER PRIMARY KEY AUTOINCREMENT, remote_id TEXT NOT NULL UNIQUE,
                drive_id TEXT NOT NULL UNIQUE, name TEXT NOT NULL, resource_keys TEXT NOT NULL,
                drive_size INTEGER NOT NULL, drive_md5 TEXT NOT NULL,
                folder_id TEXT NOT NULL, drive_path TEXT NOT NULL,
                state TEXT NOT NULL DEFAULT 'Queued', error TEXT NOT NULL DEFAULT '',
                digest TEXT NOT NULL DEFAULT '', endpoint TEXT NOT NULL DEFAULT '',
                submitted_at INTEGER NOT NULL DEFAULT 0, cancel_requested INTEGER NOT NULL DEFAULT 0,
                rerender INTEGER NOT NULL DEFAULT 0, output_sha TEXT NOT NULL DEFAULT '',
                output_size INTEGER NOT NULL DEFAULT 0)""")
            for remote in ("old-job", "deleted-job"):
                db.execute("""INSERT INTO production_jobs(remote_id,drive_id,name,resource_keys,drive_size,drive_md5,folder_id,drive_path,state)
                    VALUES(?,?,?,'',0,'','','','Completed')""", (remote,remote,remote+".zip"))
            db.execute("DELETE FROM production_jobs WHERE remote_id='deleted-job'")
            db.execute("""CREATE TABLE files(id TEXT PRIMARY KEY, name TEXT NOT NULL, size INTEGER NOT NULL,
                received INTEGER NOT NULL DEFAULT 0, chunks INTEGER NOT NULL DEFAULT 0,
                sha256 TEXT NOT NULL, md5 TEXT NOT NULL DEFAULT '', state TEXT NOT NULL,
                drive_path TEXT NOT NULL DEFAULT '', error TEXT NOT NULL DEFAULT '',
                created_at TEXT NOT NULL DEFAULT CURRENT_TIMESTAMP)""")
            db.execute("INSERT INTO files(id,name,size,sha256,state) VALUES('old-job','old-job.mp4',1,'test','ready')")
        key = owner_key("owner")
        manager = CloudRender(home, tenant_key=key)
        try:
            self.assertEqual(manager.production.snapshot()["items"][0]["id"], 1)
            self.assertEqual(manager.listing()["items"][0]["owner_key"], key)
            self.assertEqual(manager.listing(owner_key("alice"))["items"], [])
            with manager.connection() as db:
                db.execute("""INSERT INTO production_jobs(remote_id,drive_id,owner_key,name,resource_keys,drive_size,drive_md5,folder_id,drive_path,state)
                    VALUES('next-job','old-job',?,'next.zip','',0,'','','','Completed')""", (owner_key("alice"),))
                self.assertEqual(db.execute("SELECT id FROM production_jobs WHERE remote_id='next-job'").fetchone()[0], 3)
            self.assertEqual([i["name"] for i in manager.production.snapshot(owner_key("alice"))["items"]], ["next.zip"])
        finally:
            manager.pool.shutdown(wait=True, cancel_futures=True)

    def test_unlimited_session_and_removed_duration_setting(self):
        csrf = self._signed_in()
        config = self.client.get("/api/v1/admin/config").json()["config"]
        self.assertNotIn("session_max_minutes", config)
        self.assertEqual(self._post("/api/v1/admin/config", csrf,
                                   {"session_max_minutes": 60}).status_code, 422)
        page = self.client.get("/admin").text
        for removed in ("Session settings", "max-session", "save-config"):
            self.assertNotIn(removed, page)
        token = self.client.cookies.get(COOKIE)
        with sqlite3.connect(self.db) as db:
            self.assertEqual(db.execute("SELECT expires_at FROM sessions").fetchone()[0], 0)
        # Server lifetime has no timeout, even years later and after a restart.
        with patch("app.modules.admin.security.time.time", return_value=time.time() + 10 * 365 * 86400):
            with TestClient(create_app(), base_url=ORIGIN) as other:
                other.cookies.set(COOKIE, token)
                response = other.get("/api/v1/session")
                self.assertEqual(response.status_code, 200)
                self.assertIn("Max-Age=34560000", response.headers["set-cookie"])
                response = other.post("/api/v1/admin/sessions/revoke-all",
                                      headers={"X-CSRF-Token": csrf, "Origin": ORIGIN})
                self.assertEqual(response.status_code, 200)
                self.assertEqual(other.get("/api/v1/session").status_code, 401)

    def test_only_live_legacy_sessions_become_unlimited(self):
        self._signed_in()
        now = int(time.time())
        with sqlite3.connect(self.db) as db:
            db.execute("UPDATE sessions SET expires_at=?", (now + 3600,))
            row = db.execute("SELECT * FROM sessions").fetchone()
            db.execute("INSERT INTO sessions VALUES (?,?,?,?,?,?,?)",
                       ("expired", *row[1:5], now - 1, None))
            db.execute("INSERT INTO sessions VALUES (?,?,?,?,?,?,?)",
                       ("revoked", *row[1:5], now + 3600, now - 1))
            db.execute("INSERT INTO config VALUES ('session_max_minutes', '60')")
        with TestClient(create_app(), base_url=ORIGIN) as other:
            other.cookies.set(COOKIE, self.client.cookies.get(COOKIE))
            self.assertEqual(other.get("/api/v1/session").status_code, 200)
        with sqlite3.connect(self.db) as db:
            rows = dict(db.execute("SELECT token_hash,expires_at FROM sessions"))
            self.assertEqual(rows.pop("expired"), now - 1)
            self.assertEqual(rows.pop("revoked"), now + 3600)
            self.assertEqual(list(rows.values()), [0])
            self.assertEqual(db.execute("SELECT COUNT(*) FROM config WHERE key='session_max_minutes'").fetchone()[0], 0)

    def test_failed_login_csrf_cross_origin_and_bruteforce_limit(self):
        self.assertEqual(self._login(password="incorrect").status_code, 401)
        self.assertEqual(self._login(username="another").status_code, 401)
        self.assertEqual(self._login(csrf="forged").status_code, 403)
        self.assertEqual(self._login(origin="https://evil.example").status_code, 403)
        self.assertEqual(self._login().status_code, 303)
        self.client.cookies.clear()
        for _ in range(8):
            self.assertEqual(self._login(password="wrong").status_code, 401)
        self.assertEqual(self._login().status_code, 429)

    def test_csrf_logout_and_server_side_revocation(self):
        csrf = self._signed_in()
        self.assertEqual(self._post("/auth/logout", "forged").status_code, 403)
        self.assertEqual(self._post("/auth/logout", csrf,
                                    origin="https://evil.example").status_code, 403)
        self.assertEqual(self._post("/auth/logout", csrf).status_code, 303)
        self.assertEqual(self.client.get("/dashboard").status_code, 401)
        csrf = self._signed_in()
        self.assertEqual(self._post("/api/v1/admin/sessions/revoke-all", csrf).status_code, 200)
        self.assertEqual(self.client.get("/dashboard").status_code, 401)

    def test_session_survives_restart_and_password_rotation_invalidates_it(self):
        self._signed_in()
        token = self.client.cookies.get(COOKIE)
        newer_app = create_app()
        with TestClient(newer_app, base_url=ORIGIN) as other:
            other.cookies.set(COOKIE, token)
            self.assertEqual(other.get("/dashboard").status_code, 200)
        changed = password_hash("Different-Admin-Password-After-Rotation")
        with patch.dict(os.environ, {"CONCAT_ADMIN_PASSWORD_HASH": changed}):
            rotated = create_app()
            with TestClient(rotated, base_url=ORIGIN) as other:
                other.cookies.set(COOKIE, token)
                self.assertEqual(other.get("/dashboard").status_code, 401)

    def test_owner_protection_applies_to_admin_too(self):
        principal = Principal("owner", is_admin=True, is_active=True, concat_granted=True)
        valid = {"owner_username": "owner", "app": "concat", "id": 1}
        foreign = {"owner_username": "other", "app": "concat", "id": 2}
        legacy = {"app": "concat", "id": 3}
        cross_app = {"owner_username": "owner", "app": "concat-uploader", "id": 4}
        self.assertEqual(ensure_owner(principal, valid, "concat")["id"], 1)
        self.assertEqual(owned_records(principal, [valid, foreign, legacy, cross_app],
                                       "concat"), [valid])
        for record in (foreign, legacy, cross_app):
            with self.assertRaises(HTTPException) as caught:
                require_owned_resource(principal, record, "concat")
            self.assertEqual(caught.exception.status_code, 404)

    def test_private_database_and_config_no_secret_disclosure(self):
        self._signed_in()
        self.assertEqual(self.db.stat().st_mode & 0o777, 0o600)
        for marker in ("CONCAT_ADMIN_PASSWORD_HASH", "CONCAT_ADMIN_SESSION_SECRET",
                       self.encoded, "CONCAT_SCENE_SSO_SECRET"):
            self.assertNotIn(marker, self.client.get("/api/v1/admin/config").text)
        with sqlite3.connect(self.db) as con:
            cols = {row[1] for row in con.execute("PRAGMA table_info(sessions)")}
            self.assertIn("credential_tag", cols)
            self.assertNotIn("scene_sid_hash", cols)


if __name__ == "__main__":
    unittest.main()
