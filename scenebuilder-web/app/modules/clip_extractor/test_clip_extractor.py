import io
import json
import tempfile
import time
import unittest
import zipfile
from pathlib import Path

from fastapi.testclient import TestClient

from app.auth import Principal
from app.main import create_app
from app.modules.clip_extractor.core import ClipError, Store, parse_payload
from app.modules.clip_extractor import download as dl

YT = "https://www.youtube.com/watch?v=zx3_Jc9DfX0"
SUPPORTING = {"version": 1, "videos": [{"url": YT, "segments": [
    {"name": "S1C1", "start": "00:28", "end": "00:34"},
    {"name": "S1C2", "start": "01:15", "end": "01:21"}]}]}
BROLL = [{"url": YT, "name": "Cook Breaks Through", "start": 10, "end": 14}]


class ParseTests(unittest.TestCase):
    def test_supporting_grouped(self):
        parsed = parse_payload(json.dumps(SUPPORTING))
        self.assertEqual((parsed["kind"], parsed["count"]), ("supporting", 2))
        self.assertEqual(parsed["segments"][0]["mode"], "Accurate")

    def test_broll_flat(self):
        parsed = parse_payload(BROLL)
        self.assertEqual((parsed["kind"], parsed["broll"]), ("broll", 1))
        self.assertEqual(parsed["segments"][0]["mode"], "Smart")

    def test_mixed_rejected(self):
        mixed = {"version": 1, "videos": [{"url": YT, "segments": [
            {"name": "S1C1", "start": 0, "end": 6},
            {"name": "Nice Play", "start": 7, "end": 11}]}]}
        with self.assertRaisesRegex(ClipError, "Mixed JSON rejected"):
            parse_payload(mixed)

    def test_invalid_rejected(self):
        for bad in ({"videos": []},
                    [{"url": "https://example.com/x", "name": "A", "start": 0, "end": 4}],
                    [{"url": YT, "name": "../evil", "start": 5, "end": 4}],
                    [{"url": YT, "name": "A", "start": "99:99", "end": "100:00"}]):
            with self.assertRaises(ClipError):
                parse_payload(bad)

    def test_traversal_name_sanitized(self):
        parsed = parse_payload([{"url": YT, "name": "..\\..\\Cook Play", "start": 0, "end": 4}])
        self.assertNotIn("/", parsed["segments"][0]["name"])
        self.assertNotIn("\\", parsed["segments"][0]["name"])


class StoreTests(unittest.TestCase):
    def setUp(self):
        self.tmp = tempfile.TemporaryDirectory(dir=Path.home())
        self.store = Store(Path(self.tmp.name))
        self.calls = []

        def fake_extract(clip, target, procs):
            self.calls.append(clip["name"])
            target.write_bytes(b"fake-mp4-" + clip["name"].encode())
        self.store._extract = fake_extract

    def tearDown(self):
        self.store.pool.shutdown(wait=True)
        self.tmp.cleanup()

    def wait_done(self, owner, job_id):
        for _ in range(100):
            job = self.store.get_job(owner, job_id)
            if job["state"] in ("done", "partial", "cancelled"):
                return job
            time.sleep(0.05)
        self.fail("job did not finish")

    def test_queue_zip_and_cache_skip(self):
        job = self.store.create_job("owner-a", parse_payload(SUPPORTING), "Bills")
        done = self.wait_done("owner-a", job["id"])
        self.assertEqual(done["state"], "done")
        self.assertEqual(sorted(self.calls), ["S1C1", "S1C2"])
        path = self.store.build_zip("owner-a", job["id"])
        with zipfile.ZipFile(path) as archive:
            self.assertEqual(sorted(archive.namelist()),
                             ["Supporting/S1C1.mp4", "Supporting/S1C2.mp4",
                              "extraction-report.json"])
            report = json.loads(archive.read("extraction-report.json"))
        self.assertEqual((report["done"], report["total"]), (2, 2))
        # Re-import same JSON: cache skip, extractor not called again.
        job2 = self.store.create_job("owner-a", parse_payload(SUPPORTING), "Bills again")
        done2 = self.wait_done("owner-a", job2["id"])
        self.assertEqual(len(self.calls), 2)
        self.assertTrue(all(c["cached"] for c in done2["clips"]))

    def test_failure_retry_and_isolation(self):
        def boom(clip, target, procs):
            raise ClipError("YouTube blocked this clip")
        self.store._extract = boom
        job = self.store.create_job("owner-a", parse_payload(BROLL), "x")
        done = self.wait_done("owner-a", job["id"])
        self.assertEqual(done["state"], "partial")
        self.assertIn("blocked", done["clips"][0]["error"])
        self.assertIsNone(self.store.get_job("owner-b", job["id"]))
        self.store._extract = lambda clip, target, procs: target.write_bytes(b"ok")
        self.store.action("owner-a", job["id"], "retry", [])
        self.assertEqual(self.wait_done("owner-a", job["id"])["state"], "done")

    def test_pause_resume_cancel_states(self):
        job = self.store.create_job("owner-a", parse_payload(SUPPORTING), "x")
        self.wait_done("owner-a", job["id"])
        paused = self.store.action("owner-a", job["id"], "pause")
        self.assertEqual(paused["state"], "done")  # finished job cannot pause
        cancelled = self.store.action("owner-a", job["id"], "cancel")
        self.assertEqual(cancelled["state"], "cancelled")
        self.assertEqual(self.store.remove_completed("owner-a"), 1)


class RouteTests(unittest.TestCase):
    def setUp(self):
        self.tmp = tempfile.TemporaryDirectory(dir=Path.home())
        self.app = create_app()
        self.store = Store(Path(self.tmp.name))
        self.store._extract = lambda clip, target, procs: target.write_bytes(b"ok")
        self.app.state.clip_extractor_store = self.store
        self.user = {"name": "alice"}
        self.app.state.identity_resolver = lambda _: Principal(
            self.user["name"], is_active=True, concat_granted=True)
        self.client = TestClient(self.app, base_url="https://testserver")
        page = self.client.get("/clip-extractor")
        self.assertEqual(page.status_code, 200)
        self.assertIn("Clip Extractor", page.text)
        self.csrf = page.cookies["clip_csrf"]

    def tearDown(self):
        self.client.close()
        self.store.pool.shutdown(wait=True)
        self.tmp.cleanup()

    def post(self, path, body):
        return self.client.post(path, json=body, headers={"X-Clip-CSRF": self.csrf})

    def test_preview_create_zip_and_owner_isolation(self):
        preview = self.post("/api/clip-extractor/preview",
                            {"json_text": json.dumps(SUPPORTING)})
        self.assertEqual(preview.json()["supporting"], 2)
        created = self.post("/api/clip-extractor/jobs",
                            {"json_text": json.dumps(SUPPORTING), "label": "Bills"})
        job_id = created.json()["job"]["id"]
        for _ in range(100):
            jobs = self.client.get("/api/clip-extractor/jobs").json()["jobs"]
            if jobs and jobs[0]["state"] == "done":
                break
            time.sleep(0.05)
        download = self.client.get(f"/api/clip-extractor/jobs/{job_id}/zip")
        self.assertEqual(download.status_code, 200)
        with zipfile.ZipFile(io.BytesIO(download.content)) as archive:
            self.assertIn("Supporting/S1C1.mp4", archive.namelist())
        # Another owner sees nothing and cannot download.
        self.user["name"] = "bob"
        self.assertEqual(self.client.get("/api/clip-extractor/jobs").json()["jobs"], [])
        self.assertEqual(
            self.client.get(f"/api/clip-extractor/jobs/{job_id}/zip").status_code, 404)

    def test_proxy_parser_accepts_provider_formats(self):
        from app.modules.clip_extractor import download as dl
        self.assertEqual(
            dl.validate_proxy_url("proxy.example:10004:user-name:p_a:ss"),
            "http://user-name:p_a%3Ass@proxy.example:10004")
        self.assertEqual(
            dl.validate_proxy_url("user:pass@proxy.example:8080"),
            "http://user:pass@proxy.example:8080")
        self.assertEqual(
            dl.validate_proxy_url("proxy.example:8080"),
            "http://proxy.example:8080")
        self.assertEqual(
            dl.validate_proxy_url("http://u:p@proxy.example:8080"),
            "http://u:p@proxy.example:8080")
        for bad in ("", "proxy.example", "proxy.example:abc:u:p",
                    "127.0.0.1:8080:u:p", "proxy.example:99999:u:p"):
            with self.assertRaises(dl.DownloadError):
                dl.validate_proxy_url(bad)

    def test_proxy_popup_admin_masked_and_non_admin_locked(self):
        import os
        from unittest import mock
        config = Path(self.tmp.name) / "proxy.json"
        with mock.patch.dict(os.environ,
                             {"CLIP_EXTRACTOR_PROXY_CONFIG": str(config)}):
            # Non-admin: status visible, save forbidden.
            status = self.client.get("/api/clip-extractor/proxy").json()
            self.assertFalse(status["is_admin"])
            denied = self.post("/api/clip-extractor/proxy",
                               {"enabled": True,
                                "url": "http://u:secret@proxy.example:8080"})
            self.assertEqual(denied.status_code, 403)
            # Admin saves; response is masked, secret never returned.
            self.user["name"] = "admin-one"
            self.app.state.identity_resolver = lambda _: Principal(
                "admin-one", is_admin=True, is_active=True, concat_granted=True)
            saved = self.post("/api/clip-extractor/proxy",
                              {"enabled": True,
                               "url": "http://u:secret@proxy.example:8080"})
            self.assertEqual(saved.status_code, 200, saved.text)
            self.assertNotIn("secret", saved.text)
            self.assertEqual(saved.json()["masked"],
                             "http://proxy.example:8080")
            self.assertEqual(dl.resolve_proxy(),
                             "http://u:secret@proxy.example:8080")
            import stat
            self.assertEqual(stat.S_IMODE(config.stat().st_mode), 0o600)
            # Test button (mocked network) and disable overrides env.
            from app.modules.clip_extractor import routes as ce_routes
            with mock.patch.object(ce_routes, "test_proxy",
                                   return_value="203.0.113.9"):
                tested = self.post("/api/clip-extractor/proxy/test", {})
            self.assertEqual(tested.json()["exit_ip"], "203.0.113.9")
            self.post("/api/clip-extractor/proxy", {"enabled": False, "url": ""})
            with mock.patch.dict(os.environ,
                                 {"HTTPS_PROXY": "http://env.example:1"}):
                self.assertIsNone(dl.resolve_proxy())
            cleared = self.post("/api/clip-extractor/proxy/clear", {})
            self.assertEqual(cleared.status_code, 200)

    def test_csrf_and_mixed_rejected(self):
        no_csrf = self.client.post("/api/clip-extractor/preview",
                                   json={"json_text": json.dumps(BROLL)})
        self.assertEqual(no_csrf.status_code, 403)
        mixed = {"version": 1, "videos": [{"url": YT, "segments": [
            {"name": "S1C1", "start": 0, "end": 6},
            {"name": "Nice Play", "start": 7, "end": 11}]}]}
        reply = self.post("/api/clip-extractor/preview", {"json_text": json.dumps(mixed)})
        self.assertEqual(reply.status_code, 400)
        self.assertIn("Mixed", reply.json()["detail"])


class ProxyTests(unittest.TestCase):
    """ClipCutter proxy pattern: env/DB resolution, private config,
    no secret in argv or error messages. Fake values only."""

    def test_env_resolution_order(self):
        import os
        from unittest import mock
        with mock.patch.dict(os.environ, {"CLIP_EXTRACTOR_PROXY_URL": "http://u:p@proxy.example:8080",
                                          "HTTPS_PROXY": "http://other.example:1"}, clear=False):
            self.assertIn("proxy.example", dl.resolve_proxy())
        with mock.patch.dict(os.environ, {"HTTPS_PROXY": "http://env.example:3128"}, clear=True):
            self.assertIn("env.example", dl.resolve_proxy())
        with mock.patch.dict(os.environ, {}, clear=True):
            self.assertIsNone(dl.resolve_proxy())

    def test_clipcutter_db_profile(self):
        import hashlib, os, sqlite3
        from unittest import mock
        with tempfile.TemporaryDirectory(dir=Path.home()) as tmp:
            owner_dir = Path(tmp) / "studio" / hashlib.sha256(b"alice").hexdigest()
            owner_dir.mkdir(parents=True)
            con = sqlite3.connect(owner_dir / "requests.sqlite3")
            con.execute("CREATE TABLE youtube_proxy_profiles (id TEXT PRIMARY KEY, name TEXT, host TEXT, port INTEGER, username TEXT, password TEXT)")
            con.execute("CREATE TABLE youtube_proxy_selection (id INTEGER PRIMARY KEY, enabled INTEGER, primary_id TEXT, fallback_id TEXT)")
            con.execute("INSERT INTO youtube_proxy_profiles VALUES ('a','main','proxy.example',8080,'user name','p@ss')")
            con.execute("INSERT INTO youtube_proxy_selection VALUES (1,1,'a','')")
            con.commit(); con.close()
            with mock.patch.dict(os.environ, {"CLIP_EXTRACTOR_PROXY_DB": tmp,
                                              "CLIP_EXTRACTOR_PROXY_OWNER": "alice"}, clear=True):
                url = dl.resolve_proxy()
            self.assertTrue(url.startswith("http://user%20name:p%40ss@proxy.example:8080"))

    def test_private_config_and_clean_argv(self):
        import stat
        with tempfile.TemporaryDirectory(dir=Path.home()) as tmp:
            config = dl._attempt_config(Path(tmp), "http://u:secret@proxy.example:8080")
            self.assertEqual(stat.S_IMODE(config.stat().st_mode), 0o600)
            cmd = dl._command("yt-dlp", {"url": YT, "start": 0, "end": 4},
                              Path(tmp) / "raw.mp4", "default", config)
            self.assertNotIn("secret", " ".join(cmd))
            self.assertIn("--ignore-config", cmd)

    def test_sanitized_failure_messages(self):
        self.assertEqual(dl.failure_kind(b"407 proxy authentication required"), "proxy_auth")
        self.assertEqual(dl.failure_kind(b"tunnel connection failed"), "transport")
        for message in dl.ERROR_MESSAGES.values():
            self.assertNotIn("http", message)


if __name__ == "__main__":
    unittest.main()
