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
from app.modules.clip_extractor import batch as bt
from app.modules.clip_extractor import core as ce_core
from app.modules.clip_extractor.core import (ClipError, Store, extract_command,
                                            parse_payload)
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


class BatchParseTests(unittest.TestCase):
    def test_link_keyword_optional_and_dedupe(self):
        rows, warnings = bt.parse_link_keyword(
            "https://youtu.be/zx3_Jc9DfX0,Burrow passing\n"
            "youtube.com/watch?v=abcdefghijk\n"
            "https://www.youtube.com/watch?v=zx3_Jc9DfX0,again\n")
        self.assertEqual(len(rows), 2)
        self.assertEqual(rows[0]["keyword"], "Burrow passing")
        self.assertEqual(rows[1]["keyword"], "B-Roll")
        self.assertEqual(len(warnings), 1)

    def test_bad_link_and_limits(self):
        with self.assertRaisesRegex(bt.BatchError, "Line 2"):
            bt.parse_link_keyword(
                "https://youtu.be/zx3_Jc9DfX0,ok\nhttps://example.com/x,no")
        many = "\n".join(
            f"https://youtu.be/vid{i:08d},k" for i in range(31))
        with self.assertRaisesRegex(bt.BatchError, "max 30"):
            bt.parse_link_keyword(many)

    def test_settings_validation(self):
        settings = bt.validate_settings({})
        self.assertEqual((settings["total"], settings["min_seconds"],
                          settings["max_seconds"], settings["cut"],
                          settings["audio"], settings["clips"]),
                         (100, 2, 6, "smart", False, 90))
        with self.assertRaises(bt.BatchError):
            bt.validate_settings({"min_seconds": 7, "max_seconds": 6})
        with self.assertRaises(bt.BatchError):
            bt.validate_settings({"cut": "fast"})

    def _cand(self, source, start, score, category, keyword="Cook"):
        return {"source_index": source, "url": YT, "keyword": keyword,
                "start": start, "end": start + 4, "score": score,
                "category": category}

    def test_selection_quota_floor_max_per_source_no_overlap(self):
        cands = []
        for source in range(6):
            for i, category in enumerate(
                    ("face", "action", "bench", "crowd", "stadium", "face")):
                cands.append(self._cand(source, i * 10, 90 - i, category))
        cands.append(self._cand(0, 200, 43.9, "face"))       # below floor
        cands.append(self._cand(0, 1, 99, "action"))          # overlaps pick
        picked = bt.select_candidates(cands, 20)
        self.assertLessEqual(len(picked), 20)
        self.assertTrue(all(c["score"] >= bt.SCORE_FLOOR for c in picked))
        per_source = {}
        for cand in picked:
            per_source[cand["source_index"]] = \
                per_source.get(cand["source_index"], 0) + 1
            self.assertTrue(2 <= cand["end"] - cand["start"] <= 6)
            self.assertIn("Cook", cand["name"])
        self.assertTrue(all(v <= 4 for v in per_source.values()))
        stats = bt.selection_stats(picked, 20)
        self.assertEqual(stats["selected"], len(picked))
        self.assertGreaterEqual(stats["by_category"]["face"],
                                stats["by_category"]["stadium"])
        plan = bt.build_plan(picked)
        self.assertEqual(plan["version"], 1)
        self.assertEqual(sum(len(v["segments"]) for v in plan["videos"]),
                         len(picked))

    def test_selection_fewer_rather_than_weak_fill(self):
        picked = bt.select_candidates(
            [self._cand(0, 0, 80, "face"), self._cand(0, 10, 30, "action")], 90)
        self.assertEqual(len(picked), 1)

    def test_score_stats_categories(self):
        score, category = bt.score_stats(
            {"motion": 6, "sharpness": 900, "brightness": 120, "skin": 0.05,
             "skin_frames": 1, "colour": 35, "edge": 0.05, "graphics": 0})
        self.assertEqual(category, "face")
        self.assertGreaterEqual(score, bt.SCORE_FLOOR)
        dark, _ = bt.score_stats(
            {"motion": 0, "sharpness": 1, "brightness": 4, "skin": 0,
             "skin_frames": 0, "colour": 0, "edge": 0, "graphics": 1})
        self.assertLess(dark, bt.SCORE_FLOOR)

    def test_audio_flag_in_ffmpeg_command(self):
        clip = {"start": 0, "end": 4, "audio": False}
        muted = extract_command("ffmpeg", clip, Path("raw.mp4"), Path("p.part"))
        self.assertIn("-an", muted)
        self.assertNotIn("aac", muted)
        clip["audio"] = True
        audible = extract_command("ffmpeg", clip, Path("raw.mp4"), Path("p.part"))
        self.assertIn("aac", audible)
        self.assertNotIn("-an", audible)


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

    def test_youtube_batch_auto_select_then_extract(self):
        from unittest import mock
        selected = [{"source_index": 0, "url": YT, "keyword": "Cook",
                     "start": 10, "end": 14, "score": 80, "category": "face",
                     "name": "Cook Closeup 1", "thumb_second": 12,
                     "frames_key": "fake"}]
        fake = {"selected": selected, "plan": bt.build_plan(selected),
                "stats": bt.selection_stats(selected, 90),
                "failures": [], "candidates": 5}
        page = self.client.get("/clip-extractor")
        for marker in ("Batch Work", "JSON Work", "studio-tabs",
                       "YouTube Batch", "Auto Select", "Add to Queue",
                       "link,keyword", "Pause after batch" if False else "Extraction Queue",
                       'id="ce-total"', 'id="ce-clips"', 'id="ce-audio"'):
            self.assertIn(marker, page.text)
        with mock.patch.object(ce_core, "run_auto_select", return_value=fake), \
                mock.patch.object(ce_core, "write_contact_sheet",
                                  return_value=None):
            auto = self.post("/api/clip-extractor/batch/auto-select", {
                "text": f"{YT},Cook", "settings": {"clips": 90}})
            self.assertEqual(auto.status_code, 200, auto.text)
            auto_id = auto.json()["job"]["id"]
            for _ in range(100):
                jobs = self.client.get("/api/clip-extractor/jobs").json()["jobs"]
                job = next(j for j in jobs if j["id"] == auto_id)
                if job["state"] in ("done", "partial"):
                    break
                time.sleep(0.05)
            self.assertEqual(job["state"], "done")
            self.assertTrue(job["has_json"])
            plan = self.client.get(
                f"/api/clip-extractor/jobs/{auto_id}/json").json()
            self.assertEqual(plan["videos"][0]["segments"][0]["name"],
                             "Cook Closeup 1")
            started = self.post("/api/clip-extractor/batch/start", {
                "text": f"{YT},Cook", "settings": {"clips": 90},
                "auto_job_id": auto_id})
            self.assertEqual(started.status_code, 200, started.text)
            job_id = started.json()["job"]["id"]
            for _ in range(100):
                jobs = self.client.get("/api/clip-extractor/jobs").json()["jobs"]
                job = next(j for j in jobs if j["id"] == job_id)
                if job["state"] in ("done", "partial"):
                    break
                time.sleep(0.05)
            self.assertEqual(job["state"], "done")
            download = self.client.get(f"/api/clip-extractor/jobs/{job_id}/zip")
            with zipfile.ZipFile(io.BytesIO(download.content)) as archive:
                self.assertIn("B-Roll/Cook Closeup 1.mp4", archive.namelist())
                self.assertIn("selected-broll.json", archive.namelist())
        bad = self.post("/api/clip-extractor/batch/preview",
                        {"text": "https://example.com/x,no", "settings": {}})
        self.assertEqual(bad.status_code, 400)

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


class ApiTokenTests(unittest.TestCase):
    def setUp(self):
        import os
        self.tmp = tempfile.TemporaryDirectory(dir=Path.home())
        self._env = os.environ.get("CLIP_EXTRACTOR_DATA_ROOT")
        os.environ["CLIP_EXTRACTOR_DATA_ROOT"] = self.tmp.name
        self.app = create_app()
        self.store = Store(Path(self.tmp.name))
        self.store._extract = lambda clip, target, procs: target.write_bytes(b"ok")
        self.app.state.clip_extractor_store = self.store
        self.user = {"name": "alice", "admin": True}
        self.app.state.identity_resolver = lambda _: Principal(
            self.user["name"], is_admin=self.user["admin"],
            is_active=True, concat_granted=True)
        self.client = TestClient(self.app, base_url="https://testserver")
        page = self.client.get("/clip-extractor")
        self.assertEqual(page.status_code, 200)
        self.assertIn("Muse Access", page.text)
        self.csrf = page.cookies["clip_csrf"]

    def tearDown(self):
        import os
        self.client.close()
        self.store.pool.shutdown(wait=True)
        if self._env is None:
            os.environ.pop("CLIP_EXTRACTOR_DATA_ROOT", None)
        else:
            os.environ["CLIP_EXTRACTOR_DATA_ROOT"] = self._env
        self.tmp.cleanup()

    def post(self, path, body=None, headers=None):
        return self.client.post(path, json=body or {},
                                headers=headers or {"X-Clip-CSRF": self.csrf})

    def test_token_lifecycle_and_scope(self):
        import hashlib
        import stat
        status = self.client.get("/api/clip-extractor/api-token").json()
        self.assertFalse(status["configured"])
        self.assertNotIn("token", status)
        # generate needs CSRF
        self.assertEqual(self.client.post(
            "/api/clip-extractor/api-token/generate", json={}).status_code, 403)
        made = self.post("/api/clip-extractor/api-token/generate")
        self.assertEqual(made.status_code, 200)
        token = made.json()["token"]
        self.assertTrue(token.startswith("ce_"))
        # server stores hash only, 0600, never the full token
        record_path = Path(self.tmp.name) / "api_token.json"
        raw = record_path.read_text()
        self.assertNotIn(token, raw)
        record = json.loads(raw)
        self.assertEqual(record["hash"],
                         hashlib.sha256(token.encode()).hexdigest())
        self.assertEqual(record["owner"], "alice")
        self.assertEqual(stat.S_IMODE(record_path.stat().st_mode), 0o600)
        status = self.client.get("/api/clip-extractor/api-token").json()
        self.assertTrue(status["configured"])
        self.assertNotIn(token, json.dumps(status))
        bearer = {"Authorization": f"Bearer {token}"}
        # alice makes a job in session; bearer (owner alice) sees it even
        # when the session user is someone else
        created = self.post("/api/clip-extractor/jobs",
                            {"json_text": json.dumps(SUPPORTING),
                             "label": "TokenJob"})
        self.assertEqual(created.status_code, 200)
        self.user["name"] = "bob"
        jobs = self.client.get("/api/clip-extractor/jobs", headers=bearer)
        self.assertEqual(jobs.status_code, 200)
        self.assertEqual(len(jobs.json()["jobs"]), 1)
        # bearer POST without CSRF works (preview)
        preview = self.client.post(
            "/api/clip-extractor/preview",
            json={"json_text": json.dumps(SUPPORTING)}, headers=bearer)
        self.assertEqual(preview.status_code, 200)
        # wrong token 401
        bad = self.client.get("/api/clip-extractor/jobs",
                              headers={"Authorization": "Bearer ce_wrong"})
        self.assertEqual(bad.status_code, 401)
        # bearer never reaches proxy, page or token management
        self.assertEqual(self.client.get(
            "/api/clip-extractor/proxy", headers=bearer).status_code, 403)
        self.assertEqual(self.client.post(
            "/api/clip-extractor/proxy", json={}, headers=bearer).status_code, 403)
        self.assertEqual(self.client.get(
            "/clip-extractor", headers=bearer).status_code, 403)
        self.assertEqual(self.client.post(
            "/api/clip-extractor/api-token/generate", json={},
            headers=bearer).status_code, 403)
        # revoke (admin session) then bearer is dead
        self.user["name"] = "alice"
        revoked = self.post("/api/clip-extractor/api-token/revoke")
        self.assertFalse(revoked.json()["configured"])
        self.assertEqual(self.client.get(
            "/api/clip-extractor/jobs", headers=bearer).status_code, 401)

    def test_non_admin_cannot_manage_token(self):
        self.user["admin"] = False
        self.assertEqual(self.client.get(
            "/api/clip-extractor/api-token").status_code, 403)
        self.assertEqual(self.post(
            "/api/clip-extractor/api-token/generate").status_code, 403)


from app.modules.clip_extractor import transcript as tr


def _record(vid, title="Title"):
    return {"video_id": vid, "title": title,
            "url": f"https://www.youtube.com/watch?v={vid}",
            "language": "en", "kind": "auto",
            "text": "[00:01] hello world", "fetched_at": 1}


def _wait_job(store, owner, job_id):
    for _ in range(200):
        job = store.get_job(owner, job_id)
        if job and job["state"] in ("done", "partial", "failed"):
            return job
        time.sleep(0.02)
    raise AssertionError("transcript job did not finish")


class TranscriptParseTests(unittest.TestCase):
    def test_json3_rolling_dedupe_and_hour_stamp(self):
        raw = json.dumps({"events": [
            {"tStartMs": 1000, "segs": [{"utf8": "hello"}]},
            {"tStartMs": 2000, "segs": [{"utf8": "hello world"}]},
            {"tStartMs": 3000, "segs": [{"utf8": "hello world"}]},
            {"tStartMs": 3723000, "segs": [{"utf8": "late &amp; great"}]},
        ]})
        self.assertEqual(
            tr.parse_json3(raw),
            "[00:01] hello\n[00:02] world\n[1:02:03] late & great")

    def test_vtt_tags_entities_and_dedupe(self):
        raw = ("WEBVTT\nKind: captions\nLanguage: en\n\n"
               "00:00:01.000 --> 00:00:03.000\n"
               "<c>hello</c> &amp; welcome\n\n"
               "00:00:03.000 --> 00:00:05.000\n"
               "hello &amp; welcome back\n\n"
               "01:02:03.000 --> 01:02:05.000\nfinal line\n")
        self.assertEqual(
            tr.parse_vtt(raw),
            "[00:01] hello & welcome\n[00:03] back\n[1:02:03] final line")

    def test_parse_urls_dedupe_forms_and_limits(self):
        rows = tr.parse_urls([
            "https://youtu.be/abcdefghijk?t=5",
            "https://www.youtube.com/shorts/12345678901",
            "youtube.com/watch?v=abcdefghijk",
        ])
        self.assertEqual([r["video_id"] for r in rows],
                         ["abcdefghijk", "12345678901"])
        for bad in ([], ["https://example.com/watch?v=abcdefghijk"],
                    ["https://www.youtube.com/watch?v=short"],
                    [f"https://youtu.be/vid{i:08d}" for i in range(61)]):
            with self.assertRaises(tr.TranscriptError):
                tr.parse_urls(bad)


class TranscriptStoreTests(unittest.TestCase):
    def test_batch_retry_fail_continue_cache_force_isolation_zip(self):
        with tempfile.TemporaryDirectory(dir=Path.home()) as tmp:
            store = tr.TranscriptStore(Path(tmp))
            calls = []

            def fake_fetch(url, attempt=0):
                vid = tr.video_id(url)
                calls.append((vid, attempt))
                if vid == "12345678901" and attempt == 0:
                    raise tr.TranscriptError("YouTube proxy connection failed")
                if vid == "ABCDEFGHIJK":
                    raise tr.TranscriptError(
                        "No English captions available for this video")
                return _record(vid)

            store._fetch = fake_fetch
            urls = [f"https://youtu.be/{v}" for v in
                    ("abcdefghijk", "12345678901", "ABCDEFGHIJK")]
            job = _wait_job(store, "owner-a",
                            store.create_job("owner-a", urls)["id"])
            self.assertEqual(job["state"], "partial")
            self.assertEqual((job["done"], job["failed"]), (2, 1))
            # failed video retried once on a fresh attempt, batch continued
            self.assertIn(("12345678901", 1), calls)
            self.assertEqual(
                [c for c in calls if c[0] == "ABCDEFGHIJK"],
                [("ABCDEFGHIJK", 0), ("ABCDEFGHIJK", 1)])
            result = store.result("owner-a", job["id"])
            self.assertEqual(len(result["transcripts"]), 2)
            self.assertEqual(len(result["failed_items"]), 1)
            # owner isolation
            self.assertIsNone(store.get_job("owner-b", job["id"]))
            self.assertIsNone(store.result("owner-b", job["id"]))
            # ZIP holds txt per video + index.json
            archive = zipfile.ZipFile(store.build_zip("owner-a", job["id"]))
            self.assertEqual(sorted(archive.namelist()),
                             ["12345678901.txt", "abcdefghijk.txt",
                              "index.json"])
            self.assertIn("[00:01] hello world",
                          archive.read("abcdefghijk.txt").decode())
            # cache: same owner re-pull does not fetch the cached video
            before = len(calls)
            job2 = _wait_job(store, "owner-a", store.create_job(
                "owner-a", ["https://youtu.be/abcdefghijk"])["id"])
            self.assertEqual(len(calls), before)
            self.assertTrue(job2["items"][0]["cached"])
            # force bypasses cache
            _wait_job(store, "owner-a", store.create_job(
                "owner-a", ["https://youtu.be/abcdefghijk"],
                force=True)["id"])
            self.assertEqual(len(calls), before + 1)
            # other owner has its own cache
            _wait_job(store, "owner-b", store.create_job(
                "owner-b", ["https://youtu.be/abcdefghijk"])["id"])
            self.assertEqual(len(calls), before + 2)

    def test_proxy_never_in_argv_or_errors(self):
        import subprocess
        from unittest import mock
        secret_proxy = "http://user:SECRETVALUE@proxy.example:8080"
        seen = {}

        def fake_run(cmd, **kwargs):
            seen["cmd"] = cmd
            work = Path(cmd[cmd.index("-o") + 1]).parent
            (work / "abcdefghijk.en.json3").write_text(json.dumps(
                {"events": [{"tStartMs": 0,
                             "segs": [{"utf8": "hello"}]}]}))
            (work / "abcdefghijk.info.json").write_text(json.dumps(
                {"title": "T", "automatic_captions": {"en": []}}))
            return subprocess.CompletedProcess(cmd, 0, b"", b"")

        with mock.patch.object(tr, "resolve_proxy",
                               return_value=secret_proxy), \
                mock.patch.object(tr, "yt_dlp_path",
                                  return_value="yt-dlp"), \
                mock.patch.object(tr.subprocess, "run", fake_run):
            record = tr.fetch_transcript("https://youtu.be/abcdefghijk")
        self.assertNotIn("SECRETVALUE", " ".join(seen["cmd"]))
        self.assertNotIn("SECRETVALUE", json.dumps(record))
        self.assertIn("--skip-download", seen["cmd"])

        def fail_run(cmd, **kwargs):
            return subprocess.CompletedProcess(
                cmd, 1, b"",
                b"407 proxy authentication required " +
                secret_proxy.encode())

        with mock.patch.object(tr, "resolve_proxy",
                               return_value=secret_proxy), \
                mock.patch.object(tr, "yt_dlp_path",
                                  return_value="yt-dlp"), \
                mock.patch.object(tr.subprocess, "run", fail_run):
            with self.assertRaises(tr.TranscriptError) as caught:
                tr.fetch_transcript("https://youtu.be/abcdefghijk")
        self.assertNotIn("SECRETVALUE", str(caught.exception))


class TranscriptApiTests(unittest.TestCase):
    def setUp(self):
        import os
        self.tmp = tempfile.TemporaryDirectory(dir=Path.home())
        self._env = os.environ.get("CLIP_EXTRACTOR_DATA_ROOT")
        os.environ["CLIP_EXTRACTOR_DATA_ROOT"] = self.tmp.name
        self.app = create_app()
        self.store = Store(Path(self.tmp.name))
        self.store._extract = lambda clip, target, procs: \
            target.write_bytes(b"ok")
        self.app.state.clip_extractor_store = self.store
        self.tr_store = tr.TranscriptStore(Path(self.tmp.name))
        self.tr_store._fetch = lambda url, attempt=0: _record(
            tr.video_id(url))
        self.app.state.transcript_store = self.tr_store
        self.user = {"name": "alice", "admin": True}
        self.app.state.identity_resolver = lambda _: Principal(
            self.user["name"], is_admin=self.user["admin"],
            is_active=True, concat_granted=True)
        self.client = TestClient(self.app, base_url="https://testserver")
        page = self.client.get("/clip-extractor")
        self.assertEqual(page.status_code, 200)
        self.assertIn("Transcript Pull", page.text)
        self.csrf = page.cookies["clip_csrf"]

    def tearDown(self):
        import os
        self.client.close()
        self.store.pool.shutdown(wait=True)
        if self._env is None:
            os.environ.pop("CLIP_EXTRACTOR_DATA_ROOT", None)
        else:
            os.environ["CLIP_EXTRACTOR_DATA_ROOT"] = self._env
        self.tmp.cleanup()

    def test_session_csrf_bearer_scope_and_owner_isolation(self):
        # session POST needs CSRF
        self.assertEqual(self.client.post(
            "/api/clip-extractor/transcripts",
            json={"urls": ["https://youtu.be/abcdefghijk"]}
        ).status_code, 403)
        # invalid URL rejected with CSRF
        bad = self.client.post(
            "/api/clip-extractor/transcripts",
            json={"urls": ["https://example.com/x"]},
            headers={"X-Clip-CSRF": self.csrf})
        self.assertEqual(bad.status_code, 400)
        # generate Muse Access token (admin session + CSRF)
        made = self.client.post(
            "/api/clip-extractor/api-token/generate", json={},
            headers={"X-Clip-CSRF": self.csrf})
        self.assertEqual(made.status_code, 200)
        bearer = {"Authorization": "Bearer " + made.json()["token"]}
        # bearer creates without CSRF, polls, downloads ZIP + JSON
        created = self.client.post(
            "/api/clip-extractor/transcripts",
            json={"urls": ["https://youtu.be/abcdefghijk",
                           "https://www.youtube.com/watch?v=abcdefghijk"]},
            headers=bearer)
        self.assertEqual(created.status_code, 200)
        job_id = created.json()["job"]["id"]
        self.assertEqual(created.json()["job"]["total"], 1)  # dedupe
        for _ in range(200):
            status = self.client.get(
                f"/api/clip-extractor/transcripts/{job_id}",
                headers=bearer)
            if status.json()["job"]["state"] == "done":
                break
            time.sleep(0.02)
        self.assertEqual(status.json()["job"]["done"], 1)
        archive = zipfile.ZipFile(io.BytesIO(self.client.get(
            f"/api/clip-extractor/transcripts/{job_id}/zip",
            headers=bearer).content))
        self.assertIn("abcdefghijk.txt", archive.namelist())
        payload = self.client.get(
            f"/api/clip-extractor/transcripts/{job_id}/json",
            headers=bearer).json()
        self.assertEqual(payload["transcripts"][0]["video_id"],
                         "abcdefghijk")
        # bearer still cannot reach proxy/token management
        self.assertEqual(self.client.get(
            "/api/clip-extractor/proxy", headers=bearer).status_code, 403)
        self.assertEqual(self.client.post(
            "/api/clip-extractor/api-token/revoke", json={},
            headers=bearer).status_code, 403)
        # another session user cannot see alice's transcript job
        self.user["name"] = "bob"
        self.assertEqual(self.client.get(
            f"/api/clip-extractor/transcripts/{job_id}"
        ).status_code, 404)
