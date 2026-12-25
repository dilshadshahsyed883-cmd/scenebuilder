"""Focused owner/auth/receiver/Cloud Render integration tests. Offline only."""
import hashlib
import re
import tempfile
import unittest

from fastapi.testclient import TestClient
from unittest.mock import Mock, patch
from pathlib import Path

from app.modules.concat.engine.cloud_render import CloudRender

from app.auth import Principal
from app.main import create_app
from app.modules.concat.tenant import get_registry


class StudioTests(unittest.TestCase):
    def setUp(self):
        self.temp = tempfile.TemporaryDirectory()
        self.app = create_app()
        self.app.state.concat_data_root = self.temp.name
        self.owner = "alice"
        self.granted = True
        self.app.state.identity_resolver = lambda request: (
            Principal(self.owner, is_active=True, is_admin=True, concat_granted=self.granted)
            if self.owner is not None else None
        )
        self.client = TestClient(self.app, base_url="https://concat.scenebuilder.online")

    def tearDown(self):
        get_registry(self.app).close()
        self.client.close()
        self.temp.cleanup()

    def auth_csrf(self):
        reply = self.client.get("/concat/production")
        self.assertEqual(reply.status_code, 200, reply.text[:350])
        token = re.search(r'data-csrf="([^"]+)"', reply.text)
        self.assertIsNotNone(token)
        return {"X-Cloud-Render-CSRF": token.group(1)}

    def render_file(self, manager, job="video-alice"):
        mp4 = b"\x00\x00\x00\x10ftypisomtest-data"
        sha = hashlib.sha256(mp4).hexdigest()
        result = manager.receive(job, 0, mp4, name="verified.mp4", size=len(mp4), sha=sha)
        self.assertEqual(result["state"], "ready")
        return mp4, sha

    def test_unverified_and_revoked_access_is_closed(self):
        for path in ("/concat/production", "/concat/media", "/concat/gpu-config",
                     "/api/cloud-render/config", "/api/cloud-render/production",
                     "/api/cloud-render/media", "/concat/assets/cloud_render.js"):
            self.owner = None
            self.assertEqual(self.client.get(path, headers={"X-Auth-User": "admin"}).status_code, 401)
            self.owner = "alice"
            self.granted = False
            self.assertEqual(self.client.get(path).status_code, 403)
            self.granted = True

    def test_real_copied_ui_and_three_tabs(self):
        for tab, slug in (("production","production"), ("media","media"), ("gpu","gpu-config")):
            page = self.client.get("/concat/" + slug)
            self.assertEqual(page.status_code, 200)
            self.assertIn('data-initial-tab="' + tab + '"', page.text)
            self.assertIn("Scan &amp; Add to Queue", page.text)
            self.assertIn('id="cr-media-list"', page.text)
            self.assertIn("SaladCloud", page.text)
            self.assertEqual(page.text.count('class="nav-group"'), 4)
        self.assertIn("copyMediaLink", self.client.get("/concat/assets/cloud_render.js").text)
        self.assertEqual(self.client.get("/cloud-render/", follow_redirects=False).status_code, 303)

    def test_report_download_auth_range_and_owner_isolation(self):
        self.auth_csrf()
        alice = get_registry(self.app).for_principal(Principal('alice', is_active=True, concat_granted=True))
        alice.metrics.event('collector', {'event': 'alice-only'})
        reply = self.client.get('/api/cloud-render/metrics/report?hours=24')
        self.assertEqual(reply.status_code, 200)
        self.assertIn('attachment;', reply.headers['content-disposition'])
        self.assertIn('no-store', reply.headers['cache-control'])
        self.assertIn('alice-only', reply.text)
        self.assertEqual(self.client.get('/api/cloud-render/metrics/report?hours=999').status_code, 400)
        self.owner = 'bob'
        self.assertNotIn('alice-only', self.client.get('/api/cloud-render/metrics/report').text)
        self.owner = None
        self.assertEqual(self.client.get('/api/cloud-render/metrics/report').status_code, 401)
        self.owner = 'alice'
        self.granted = False
        self.assertEqual(self.client.get('/api/cloud-render/metrics/report').status_code, 403)

    def test_saved_drive_link_validation_csrf_and_owner_isolation(self):
        token = self.auth_csrf()
        url = '/api/cloud-render/production/drive-source'
        sync = '/api/cloud-render/production/sync-drive'
        link = 'https://drive.google.com/drive/folders/folder_1?resourcekey=key_1'
        self.assertEqual(self.client.get(url).json(), {'link': ''})
        self.assertEqual(self.client.post(url, json={'link': link}).status_code, 403)
        self.assertEqual(self.client.post(sync).status_code, 403)
        self.assertEqual(self.client.post(url, headers={**token, 'Origin': 'https://evil.test'}, json={'link': link}).status_code, 403)
        self.assertEqual(self.client.post(sync, headers=token).status_code, 400)
        for body in (None, [], {'link': 1}, {'link': ''}, {'link': 'https://evil.test/folder'},
                     {'link': 'https://drive.google.com.evil.test/drive/folders/a'},
                     {'link': link, 'owner': 'bob'}):
            self.assertEqual(self.client.post(url, headers=token, json=body).status_code, 400)
        self.assertEqual(self.client.post(url, headers={**token, 'Content-Type': 'application/json'}, content='{bad').status_code, 400)
        manager = get_registry(self.app).for_principal(Principal('alice'))
        with patch.object(manager.production.drive, 'discover') as discover:
            self.assertEqual(self.client.post(url, headers=token, json={'link': '  '+link+'  '}).json(), {'link': link})
            discover.assert_not_called()
        reply = self.client.get(url)
        self.assertEqual(reply.json(), {'link': link})
        self.assertIn('no-store', reply.headers['cache-control'])
        self.owner = 'bob'
        self.assertEqual(self.client.get(url).json(), {'link': ''})
        self.owner = None
        self.assertEqual(self.client.get(url).status_code, 401)
        self.owner = 'alice'
        self.granted = False
        self.assertEqual(self.client.get(url).status_code, 403)

    def test_saved_drive_sync_reuses_dedup_and_preserves_pause_and_manual_source(self):
        token = self.auth_csrf()
        manager = get_registry(self.app).for_principal(Principal('alice'))
        manager.production.close()
        source = 'https://drive.google.com/drive/folders/saved-folder'
        self.client.post('/api/cloud-render/production/drive-source', headers=token, json={'link': source})
        candidates = [('drive-one', 'one.zip', '', 0, '', 'saved-folder', 'one.zip'),
                      ('drive-two', 'two.zip', '', 0, '', 'saved-folder', 'two.zip')]
        manager.production.control('pause')
        with patch.object(manager.production.drive, 'discover', return_value=candidates) as discover:
            one = self.client.post('/api/cloud-render/production/sync-drive', headers=token).json()
            self.assertEqual(one, {'added': 2, 'duplicates': 0, 'failed': 0})
            with manager.connection() as con:
                con.execute("UPDATE production_jobs SET state='Completed' WHERE drive_id='drive-one'")
            two = self.client.post('/api/cloud-render/production/sync-drive', headers=token).json()
            self.assertEqual(two, {'added': 0, 'duplicates': 2, 'failed': 0})
            self.assertEqual(discover.call_args.args, (source,))
            manual = 'https://drive.google.com/file/d/manual-file/view'
            self.assertEqual(self.client.post('/api/cloud-render/production/scan', headers=token, json={'link': manual}).status_code, 200)
            self.assertEqual(discover.call_args.args, (manual,))
        self.assertEqual(manager.production.drive_source(), {'link': source})
        self.assertEqual(manager.production.snapshot()['state'], 'paused')
        restored = CloudRender(manager.root, manager.tenant_key)
        self.addCleanup(restored.pool.shutdown, wait=True)
        self.assertEqual(restored.production.drive_source(), {'link': source})

    def test_saved_sync_failure_and_overlap_release_lock(self):
        token = self.auth_csrf()
        manager = get_registry(self.app).for_principal(Principal('alice'))
        manager.production.close()
        manager.production.save_drive_source({'link': 'https://drive.google.com/drive/folders/saved-folder'})
        path = '/api/cloud-render/production/sync-drive'
        manager.production.source_sync_lock.acquire()
        try:
            self.assertEqual(self.client.post(path, headers=token).status_code, 409)
        finally:
            manager.production.source_sync_lock.release()
        with patch.object(manager.production.drive, 'discover', side_effect=RuntimeError('Drive source permission denied')):
            self.assertEqual(self.client.post(path, headers=token).status_code, 422)
        with patch.object(manager.production.drive, 'discover', return_value=[]):
            self.assertEqual(self.client.post(path, headers=token).json(), {'added': 0, 'duplicates': 0, 'failed': 0})

    def test_csrf_and_cross_origin_mutations(self):
        token = self.auth_csrf()
        self.assertEqual(self.client.post("/api/cloud-render/config", json={"auto_upload": True}).status_code, 403)
        self.assertEqual(self.client.post("/api/cloud-render/config",
            headers={**token, "Origin": "https://evil.example"}, json={"auto_upload": True}).status_code, 403)
        self.assertEqual(self.client.post("/api/cloud-render/config",
            headers=token, json={"auto_upload": True}).status_code, 200)

    def test_auto_worker_settings_validation_isolation_and_retry_csrf(self):
        token = self.auth_csrf()
        page = self.client.get("/concat/gpu-config").text
        self.assertIn('<details class="cr-card" id="cr-connection-setup">', page)
        self.assertIn('id="cr-pull-threshold"', page)
        self.assertIn('id="cr-pull-seconds"', page)
        path = "/api/cloud-render/config"
        saved = self.client.post(path, headers=token, json={"auto_start": True,
            "image_pull_threshold": 12, "image_pull_seconds": 35,
            "salad_organization": "owner-org", "salad_project": "owner-project",
            "salad_container_group": "owner-group"})
        self.assertEqual(saved.status_code, 200, saved.text)
        self.assertEqual(saved.json()["image_pull_threshold"], 12)
        self.assertEqual(saved.json()["image_pull_seconds"], 35)
        self.assertTrue(saved.json()["auto_start"])
        for bad in (0, 101, True, 8.5, "8"):
            self.assertEqual(self.client.post(path, headers=token,
                json={"image_pull_threshold": bad}).status_code, 400)
        retry = "/api/cloud-render/gpu/auto-retry"
        self.assertEqual(self.client.post(retry).status_code, 403)
        self.assertEqual(self.client.post(retry, headers=token).status_code, 200)
        self.assertEqual(self.client.post("/api/cloud-render/gpu/worker/start", headers=token).status_code, 409)
        self.client.post(path, headers=token, json={"auto_start": False})
        self.assertEqual(self.client.post("/api/cloud-render/gpu/worker/start").status_code, 403)
        # Direct control must fail closed without a configured provider.
        start = "/api/cloud-render/gpu/worker/start"
        self.assertEqual(self.client.post(start, headers=token).status_code, 409)
        group = {"replicas": 1, "autostart_policy": False,
                 "current_state": {"status": "stopped"}, "pending_change": False}
        with patch("app.modules.concat.engine.salad_worker.requests.request") as provider:
            provider.side_effect = lambda method, url, **kwargs: Mock(
                status_code=202 if method == "POST" else 200, json=lambda: group)
            configured = self.client.post(path, headers=token, json={
                "endpoint": "https://worker.salad.cloud", "salad_key": "test-salad",
                "worker_key": "test-worker"})
            self.assertEqual(configured.status_code, 200, configured.text)
            started = self.client.post(start, headers=token)
            self.assertEqual(started.status_code, 200, started.text)
            self.assertEqual(started.json()["status"], "starting")
            self.assertEqual(self.client.post(start, headers=token).status_code, 200)
            posts = [call for call in provider.call_args_list if call.args[0] == "POST"]
            self.assertEqual(len(posts), 1)
            self.assertTrue(posts[0].args[1].endswith("/owner-group/start"))
            self.assertEqual(self.client.get(path).json()["salad_manual_action"], "")
        self.owner = "bob"
        cfg = self.client.get(path).json()
        self.assertFalse(cfg["auto_start"])
        self.assertEqual(cfg["salad_container_group"], "")
        self.assertEqual(cfg["image_pull_threshold"], 8)
        self.owner = None
        self.assertEqual(self.client.post(retry, headers=token).status_code, 401)

    def test_salad_idle_controls_and_persistence(self):
        page = self.client.get("/concat/gpu-config")
        self.assertEqual(page.status_code, 200)
        for ident in ("cr-auto-start", "cr-pull-threshold", "cr-pull-seconds", "cr-save-automation"):
            self.assertIn('id="' + ident + '"', page.text)
        token = self.auth_csrf()
        for bad in (0, 61, True, 1.5, "5"):
            self.assertEqual(self.client.post("/api/cloud-render/config", headers=token,
                json={"idle_timeout_minutes": bad}).status_code, 400)
        self.assertEqual(self.client.post("/api/cloud-render/config", headers=token,
            json={"auto_shutdown": "true"}).status_code, 400)
        saved = self.client.post("/api/cloud-render/config", headers=token,
            json={"auto_shutdown": True, "idle_timeout_minutes": 7})
        self.assertEqual(saved.status_code, 200, saved.text)
        self.assertTrue(saved.json()["auto_shutdown"])
        self.assertEqual(saved.json()["idle_timeout_minutes"], 7)
        self.owner = "bob"
        self.assertFalse(self.client.get("/api/cloud-render/config").json()["auto_shutdown"])
        self.owner = "alice"
        self.assertEqual(self.client.get("/api/cloud-render/config").json()["idle_timeout_minutes"], 7)

    def test_salad_idle_stop_requires_real_idle_and_running_group(self):
        with tempfile.TemporaryDirectory() as folder:
            manager = CloudRender(Path(folder) / "owner", tenant_key="a" * 64)
            worker = Mock()
            worker.timeout = 60
            worker.request.return_value = {"active_renders": 0}
            group = Mock(status_code=200)
            group.json.return_value = {"current_state": {"status": "running"},
                                       "autostart_policy": False}
            stopped = Mock(status_code=202)
            env = {"CONCAT_SALAD_ORGANIZATION": "org-one",
                   "CONCAT_SALAD_PROJECT": "proj-one",
                   "CONCAT_SALAD_CONTAINER_GROUP": "render-one"}
            try:
                with manager.connection() as con:
                    for k, v in {"auto_shutdown":"1", "idle_timeout_minutes":"5",
                                 "enabled":"1", "endpoint":"https://render.salad.cloud",
                                 "worker_key":"example-worker-token",
                                 "salad_key":"example-management-key"}.items():
                        manager.put(con, k, v)
                with patch.dict("os.environ", env), patch.object(
                    manager, "production_worker", return_value=worker
                ), patch("app.modules.concat.engine.salad_idle.requests.get",
                         return_value=group) as get, patch(
                    "app.modules.concat.engine.salad_idle.requests.post",
                    return_value=stopped
                ) as post, patch("app.modules.concat.engine.salad_idle.time.time",
                                  return_value=1000) as clock:
                    manager.salad_idle.check()
                    clock.return_value = 1299
                    manager.salad_idle.check()
                    post.assert_not_called()
                    clock.return_value = 1300
                    manager.salad_idle.check()
                    self.assertEqual(post.call_count, 1)
                    self.assertTrue(post.call_args.args[0].endswith(
                        "/organizations/org-one/projects/proj-one/containers/render-one/stop"))
                    self.assertFalse(post.call_args.kwargs["allow_redirects"])
                    self.assertEqual(post.call_args.kwargs["headers"]["Salad-Api-Key"],
                                     "example-management-key")
                    self.assertEqual(manager.config()["salad_idle_status"], "stop_requested")
                    self.assertEqual(manager.config()["salad_idle_since"], 0)
                    self.assertTrue(get.called)
                    manager.salad_idle.check()
                    self.assertEqual(post.call_count, 1)
            finally:
                manager.production.close()
                manager.pool.shutdown(wait=False, cancel_futures=True)

    def test_salad_idle_never_stops_with_queued_job_or_unknown_worker(self):
        with tempfile.TemporaryDirectory() as folder:
            manager = CloudRender(Path(folder) / "owner", tenant_key="b" * 64)
            env = {"CONCAT_SALAD_ORGANIZATION": "org-one",
                   "CONCAT_SALAD_PROJECT": "proj-one",
                   "CONCAT_SALAD_CONTAINER_GROUP": "render-one"}
            worker = Mock()
            worker.timeout = 30
            worker.request.return_value = {"active_renders": 1}
            try:
                with manager.connection() as con:
                    for k, v in {"auto_shutdown":"1", "idle_timeout_minutes":"1",
                                 "enabled":"1", "endpoint":"https://render.salad.cloud",
                                 "worker_key":"worker-token", "salad_key":"api-key"}.items():
                        manager.put(con, k, v)
                    con.execute("""INSERT INTO production_jobs
                        (remote_id,drive_id,name,resource_keys,drive_size,drive_md5,
                         folder_id,drive_path,state) VALUES(?,?,?,?,?,?,?,?,?)""",
                        ("remote-1", "drive-1", "pending.zip", "", 1, "", "", "", "Queued"))
                with patch.dict("os.environ", env), patch.object(
                    manager, "production_worker", return_value=worker
                ), patch("app.modules.concat.engine.salad_idle.requests.post") as post, patch(
                    "app.modules.concat.engine.salad_idle.requests.get") as get, patch(
                    "app.modules.concat.engine.salad_idle.time.time", return_value=1000
                ) as clock:
                    manager.salad_idle.check()
                    self.assertEqual(manager.config()["salad_idle_status"], "busy")
                    post.assert_not_called()
                    with manager.connection() as con:
                        con.execute("UPDATE production_jobs SET state='Completed'")
                    manager.salad_idle.check()  # new full countdown
                    clock.return_value = 1061
                    manager.salad_idle.check()
                    self.assertEqual(manager.config()["salad_idle_status"], "worker_busy")
                    get.assert_not_called()
                    post.assert_not_called()
            finally:
                manager.production.close()
                manager.pool.shutdown(wait=False, cancel_futures=True)

    def test_salad_idle_fail_closed_without_group_or_credentials(self):
        with tempfile.TemporaryDirectory() as folder:
            manager = CloudRender(Path(folder) / "owner", tenant_key="c" * 64)
            try:
                manager.save({"auto_shutdown": True, "idle_timeout_minutes": 5})
                with patch.dict("os.environ", {
                    "CONCAT_SALAD_ORGANIZATION": "", "CONCAT_SALAD_PROJECT": "",
                    "CONCAT_SALAD_CONTAINER_GROUP": ""
                }), patch("app.modules.concat.engine.salad_idle.requests.post") as post:
                    manager.salad_idle.check()
                    post.assert_not_called()
                    self.assertFalse(manager.config()["auto_shutdown_ready"])
                    self.assertEqual(manager.config()["salad_idle_status"], "not_configured")
            finally:
                manager.production.close()
                manager.pool.shutdown(wait=False, cancel_futures=True)

    def test_owner_specific_gpu_and_media(self):
        token = self.auth_csrf()
        self.assertEqual(self.client.post("/api/cloud-render/config", headers=token,
            json={"endpoint": "https://alice-renderer.salad.cloud", "priority": "low"}).status_code, 200)
        alice = get_registry(self.app).for_principal(Principal("alice"))
        mp4, sha = self.render_file(alice)
        self.assertEqual(self.client.get("/api/cloud-render/media/video-alice/file").content, mp4)
        self.assertEqual(len(self.client.get("/api/cloud-render/media").json()["items"]), 1)
        self.owner = "bob"
        bob_token = self.auth_csrf()
        self.assertEqual(self.client.get("/api/cloud-render/config").json()["endpoint"], "")
        self.assertEqual(self.client.get("/api/cloud-render/media").json()["items"], [])
        self.assertEqual(self.client.get("/api/cloud-render/media/video-alice/file").status_code, 404)
        self.assertEqual(self.client.post("/api/cloud-render/media/video-alice/rename",
            headers=bob_token, json={"name": "stolen.mp4"}).status_code, 404)
        self.assertEqual(self.client.delete("/api/cloud-render/media/video-alice",
            headers=bob_token).status_code, 404)
        self.owner = "alice"
        self.assertEqual(self.client.get("/api/cloud-render/media/video-alice/file").content, mp4)
        self.assertEqual(self.client.get("/api/v1/concat/gpu-config").json()["priority"], "low")

    def test_job_and_queue_isolation(self):
        token = self.auth_csrf()
        alice = get_registry(self.app).for_principal(Principal("alice"))
        # This test asserts owner isolation, not asynchronous Drive intake.
        alice.production.close()
        with alice.connection() as db:
            db.execute("""INSERT INTO production_jobs
                        (remote_id, drive_id, name, resource_keys, drive_size,
                         drive_md5, folder_id, drive_path)
                        VALUES (?,?,?,?,?,?,?,?)""",
                       ("production-example", "drive-1", "one.zip", "", 2, "", "", ""))
        self.assertEqual(len(self.client.get("/api/cloud-render/production").json()["items"]), 1)
        self.owner = "bob"
        bob_token = self.auth_csrf()
        self.assertEqual(self.client.get("/api/cloud-render/production").json()["items"], [])
        self.assertEqual(self.client.post("/api/cloud-render/production/jobs/1/cancel",
            headers=bob_token).status_code, 404)
        self.owner = "alice"
        self.assertEqual(self.client.post("/api/cloud-render/production/jobs/1/cancel",
            headers=token).status_code, 200)
        self.assertEqual(self.client.get("/api/cloud-render/production").json()["items"][0]["state"], "Cancelled")

    def test_delivery_progress_from_push_and_pull(self):
        with tempfile.TemporaryDirectory() as folder:
            manager = CloudRender(Path(folder) / "owner", tenant_key="d" * 64)
            try:
                manager.production.close()
                queue = manager.production
                with manager.connection() as db:
                    db.execute("""INSERT INTO production_jobs
                        (remote_id,drive_id,name,resource_keys,drive_size,drive_md5,folder_id,drive_path,state)
                        VALUES(?,?,?,?,?,?,?,?,?)""",
                        ("production-progress", "drive-progress", "one.zip", "", 2, "", "", "", "Delivering"))
                    db.execute("""INSERT INTO files(id,name,size,received,sha256,state)
                        VALUES(?,?,?,?,?,?)""", ("production-progress", "one.mp4", 100, 20, "a"*64, "receiving"))
                item = queue.snapshot()["items"][0]
                self.assertEqual(item["delivery_progress"], {"source": "push", "received_bytes": 20, "total_bytes": 100})
                self.assertNotIn("remote_id", item)
                queue.output_part(item["id"]).write_bytes(b"x" * 40)
                queue.delivery_marker(item["id"]).write_text(
                    '{"remote_id":"production-progress","total_bytes":100}', encoding="utf-8")
                self.assertEqual(queue.snapshot()["items"][0]["delivery_progress"],
                                 {"source": "pull", "received_bytes": 40, "total_bytes": 100})
                queue.delivery_marker(item["id"]).unlink()
                self.assertEqual(queue.snapshot()["items"][0]["delivery_progress"]["source"], "push")
                with manager.connection() as db:
                    db.execute("UPDATE production_jobs SET output_sha=?,output_size=100", ("a"*64,))
                self.assertEqual(queue.snapshot()["items"][0]["delivery_progress"],
                                 {"source": "verified", "received_bytes": 100, "total_bytes": 100})
                with manager.connection() as db:
                    db.execute("UPDATE production_jobs SET state='Completed'")
                self.assertNotIn("delivery_progress", queue.snapshot()["items"][0])
            finally:
                manager.production.close()
                manager.pool.shutdown(wait=True)

    def test_pull_resume_and_legacy_replay(self):
        import json
        import threading
        from types import SimpleNamespace
        import requests
        from app.modules.concat.engine.cloud_render_production import ProductionQueue, WorkerWait

        data = b"\x00\x00\x00\x10ftypisom" + b"sample-video-output" * 10
        sha = hashlib.sha256(data).hexdigest()
        size = len(data)
        row = {"id": 43, "remote_id": "production-resume", "name": "dum.zip"}
        status = {"output_size": size, "output_sha256": sha}

        class Response:
            def __init__(self, code, body, start=0, interrupted=False):
                self.status_code = code
                self.body = body
                self.interrupted = interrupted
                self.headers = {"Content-Length": str(size - start)}
                if code == 206:
                    self.headers["Content-Range"] = f"bytes {start}-{size - 1}/{size}"

            def __enter__(self):
                return self

            def __exit__(self, *args):
                return False

            def iter_content(self, chunk_size):
                yield self.body
                if self.interrupted:
                    raise requests.ConnectionError("simulated interruption")

        for legacy in (False, True):
            with self.subTest(legacy=legacy), tempfile.TemporaryDirectory() as folder:
                part = Path(folder) / "43.output.part"
                marker = Path(folder) / "43.delivery-progress.json"
                media = Mock()
                queue = SimpleNamespace(stop=threading.Event(), media=media,
                    output_part=lambda job: part, delivery_marker=lambda job: marker)
                worker = Mock()
                worker.request.side_effect = [
                    Response(206, data[:40], interrupted=True),
                    Response(200, data) if legacy else Response(206, data[40:], start=40),
                ]
                with self.assertRaises(WorkerWait):
                    ProductionQueue.pull(queue, row, worker, status)
                self.assertEqual(part.read_bytes(), data[:40])
                self.assertEqual(json.loads(marker.read_text())["sha256"], sha)
                media.publish_production.assert_not_called()
                ProductionQueue.pull(queue, row, worker, status)
                self.assertEqual(worker.request.call_args_list[1].kwargs["headers"]["Range"],
                                 f"bytes=40-{size - 1}")
                self.assertEqual(part.read_bytes(), data)
                media.publish_production.assert_called_once_with(
                    row["remote_id"], "dum.mp4", part, size, sha,
                    hashlib.md5(data, usedforsecurity=False).hexdigest())
                self.assertFalse(marker.exists())

    def test_pull_rejects_wrong_range_and_unverified_output(self):
        import json
        import threading
        from types import SimpleNamespace
        from app.modules.concat.engine.cloud_render_production import ProductionQueue, JobError

        data = b"\x00\x00\x00\x10ftypisom" + b"x" * 40
        sha = hashlib.sha256(data).hexdigest()
        row = {"id": 43, "remote_id": "production-resume", "name": "dum.zip"}
        status = {"output_size": len(data), "output_sha256": sha}
        with tempfile.TemporaryDirectory() as folder:
            part = Path(folder) / "43.output.part"
            marker = Path(folder) / "43.delivery-progress.json"
            part.write_bytes(data[:20])
            marker.write_text(json.dumps({"remote_id": row["remote_id"],
                "total_bytes": len(data), "sha256": sha}))
            media = Mock()
            queue = SimpleNamespace(stop=threading.Event(), media=media,
                output_part=lambda job: part, delivery_marker=lambda job: marker)
            worker = Mock()
            from unittest.mock import MagicMock
            reply = MagicMock()
            reply.__enter__.return_value = reply
            reply.status_code = 206
            reply.headers = {"Content-Range": f"bytes 0-{len(data)-1}/{len(data)}"}
            worker.request.return_value = reply
            with self.assertRaisesRegex(JobError, "Content-Range"):
                ProductionQueue.pull(queue, row, worker, status)
            self.assertEqual(part.read_bytes(), data[:20])
            media.publish_production.assert_not_called()
            reply.headers = {"Content-Range": f"bytes 20-{len(data)-1}/{len(data)}"}
            reply.iter_content.return_value = iter([b"y" * (len(data) - 20)])
            with self.assertRaisesRegex(JobError, "SHA256"):
                ProductionQueue.pull(queue, row, worker, status)
            self.assertFalse(part.exists())
            self.assertFalse(marker.exists())
            media.publish_production.assert_not_called()

    def test_callback_token_is_scoped_and_rotates(self):
        token = self.auth_csrf()
        manager = get_registry(self.app).for_principal(Principal("alice"))
        with manager.connection() as db:
            secret = manager.get(db, "receiver_token")
        mp4 = b"\x00\x00\x00\x10ftypisomtest-data"
        params = {"index": 0, "name": "render.mp4", "size": len(mp4),
                  "sha256": hashlib.sha256(mp4).hexdigest()}
        path = "/api/cloud-render/ingest/render-alice/chunk"
        self.assertEqual(self.client.post(path, params=params, content=mp4,
            headers={"X-Cloud-Render-Token": "bad"}).status_code, 401)
        self.assertEqual(self.client.post(path, params=params, content=mp4,
            headers={"X-Cloud-Render-Token": secret}).status_code, 200)
        self.owner = "bob"
        self.assertEqual(self.client.get("/api/cloud-render/media/render-alice/file").status_code, 404)
        self.owner = "alice"
        new_token = self.client.post("/api/cloud-render/token/rotate", headers=token).json()["receiver_token"]
        self.assertNotEqual(secret, new_token)
        self.assertEqual(self.client.post("/api/cloud-render/ingest/another/chunk",
            params=params, content=mp4, headers={"X-Cloud-Render-Token": secret}).status_code, 401)

    def test_does_not_adopt_unattributed_legacy_rows(self):
        # Independent storage is deliberately not populated from ownerless VPS_1 DBs.
        self.auth_csrf()
        root = get_registry(self.app).root
        (root / "cloud_render.sqlite3").write_bytes(b"legacy ownerless data left untouched")
        self.assertEqual(self.client.get("/api/cloud-render/media").json()["items"], [])
        self.assertEqual((root / "cloud_render.sqlite3").read_bytes(),
                         b"legacy ownerless data left untouched")


if __name__ == "__main__":
    unittest.main()
