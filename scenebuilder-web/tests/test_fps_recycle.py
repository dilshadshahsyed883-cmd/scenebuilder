import json
import sqlite3
import unittest
from unittest.mock import patch

import requests
from app.modules.concat.engine.fps_recycle import before_dispatch, CANDIDATE_KEY, RECORD_KEY, idle_activity

PATH = "/organizations/example/projects/default/containers/concat"
OLD = {"id":"11111111-1111-4111-8111-111111111111",
       "machine_id":"22222222-2222-4222-8222-222222222222","version":38,
       "state":"running","ready":True,"update_time":"2026-11-29T04:00:00Z"}
NEW = {**OLD,"id":"33333333-3333-4333-8333-333333333333"}
IDENTITY = [OLD["id"],OLD["machine_id"],OLD["version"]]
IDLE = {"pipeline_version":1,"active_renders":0,"active_jobs":0,"queued_renders":0,"delivering":0}
JOB = [1,"production-a",100]


class FakeManager:
    def __init__(self, con):
        self.con=con
        self.metrics=self
        self.events=[]
        self.timeout=10
        self.activity=dict(IDLE)

    def get(self, con, key):
        row=con.execute("SELECT val FROM config WHERE key=?",(key,)).fetchone()
        return row[0] if row else ""

    def put(self, con, key, val):
        con.execute("INSERT OR REPLACE INTO config VALUES(?,?)",(key,str(val)))

    def salad_group_path(self, con):
        return PATH

    def event(self, kind, payload, con=None):
        self.events.append((kind,payload))

    def production_worker(self, endpoint):
        return self

    def request(self, method, path):
        return self.activity


class FakeController:
    def __init__(self, manager):
        self.manager=manager
        self.calls=[]
        self.instance=dict(OLD)
        self.fail_post=False
        self.committed_record=None

    def _request(self, con, method, path):
        self.calls.append((method,path))
        if method=="POST":
            self.committed_record=json.loads(self.manager.get(con,RECORD_KEY))
            if self.fail_post:
                raise requests.Timeout()
            return None
        if path==PATH:
            return {"current_state":{"status":"running"},"replicas":1,"autostart_policy":False}
        if path.endswith("/instances"):
            return {"instances":[self.instance]}
        return self.instance


class FPSRecycleTests(unittest.TestCase):
    def setUp(self):
        self.con=sqlite3.connect(":memory:")
        self.con.row_factory=sqlite3.Row
        self.con.executescript("""
        CREATE TABLE config(key TEXT PRIMARY KEY,val TEXT);
        CREATE TABLE production_jobs(id INTEGER PRIMARY KEY,remote_id TEXT,submitted_at INTEGER,
          state TEXT,cancel_requested INTEGER DEFAULT 0,output_sha TEXT DEFAULT '',rerender INTEGER DEFAULT 0);
        CREATE TABLE files(state TEXT);
        INSERT INTO production_jobs(id,remote_id,submitted_at,state) VALUES
          (1,'production-a',100,'Rendering'),(2,'production-b',0,'Ready for GPU');
        """)
        self.m=FakeManager(self.con)
        self.c=FakeController(self.m)
        for k,v in {"production_queue":"running","auto_start":"1","fps_health_enabled":"1"}.items():
            self.m.put(self.con,k,v)
        self.m.put(self.con,CANDIDATE_KEY,json.dumps({"group":PATH,"instance":IDENTITY,
            "jobs":[JOB],"thresholds":[35,60],"observed_at":1000}))
        self.env=patch.dict("os.environ",{"CONCAT_FPS_LOG_DIAGNOSTICS":"1","CONCAT_FPS_SAFE_RECYCLE":"1"})
        self.env.start()
        self.addCleanup(self.env.stop)
        self.addCleanup(self.con.close)

    def tick(self, now):
        return before_dispatch(self.c,self.con,now=now)

    def record(self):
        return json.loads(self.m.get(self.con,RECORD_KEY) or "{}")

    def complete(self):
        self.con.execute("UPDATE production_jobs SET state='Completed',output_sha='verified' WHERE id=1")

    def test_drains_no_active_interruption_then_reallocates_once(self):
        self.assertFalse(self.tick(1001))
        self.assertEqual(self.record()["phase"],"draining")
        self.assertFalse(self.tick(1050))
        self.assertEqual(self.c.calls,[])
        self.con.execute("UPDATE production_jobs SET state='Delivering' WHERE id=1")
        self.assertFalse(self.tick(1060))
        self.assertEqual(self.c.calls,[])
        self.complete()
        self.assertFalse(self.tick(1100))
        self.assertEqual(self.c.committed_record["phase"],"requested")
        self.assertEqual(self.record()["attempts"],1)
        self.assertFalse(self.tick(1101))
        self.assertFalse(self.tick(1131))
        self.assertEqual(sum(m=="POST" for m,p in self.c.calls),1)
        self.c.instance=NEW
        self.assertTrue(self.tick(1162))
        self.assertEqual(self.record()["phase"],"idle")

    def test_ambiguous_post_is_never_repeated(self):
        self.tick(1001)
        self.complete()
        self.c.fail_post=True
        self.assertFalse(self.tick(1100))
        self.assertFalse(self.tick(1131))
        self.assertFalse(self.tick(1162))
        self.assertEqual(sum(m=="POST" for m,p in self.c.calls),1)

    def test_verified_output_required(self):
        self.tick(1001)
        self.con.execute("UPDATE production_jobs SET state='Completed' WHERE id=1")
        self.assertTrue(self.tick(1100))
        self.assertEqual(self.c.calls,[])

    def test_delivery_and_unreachable_worker_block_mutation(self):
        self.tick(1001)
        self.complete()
        self.con.execute("INSERT INTO files VALUES('receiving')")
        self.assertFalse(self.tick(1100))
        self.assertEqual(self.c.calls,[])
        self.con.execute("DELETE FROM files")
        self.m.activity={**IDLE,"delivering":1}
        self.assertFalse(self.tick(1131))
        self.assertFalse(any(m=="POST" for m,p in self.c.calls))

    def test_stale_candidate_and_threshold_change(self):
        self.assertTrue(self.tick(1091))
        self.assertEqual(self.c.calls,[])
        self.m.put(self.con,CANDIDATE_KEY,json.dumps({"group":PATH,"instance":IDENTITY,
            "jobs":[JOB],"thresholds":[35,60],"observed_at":1092}))
        self.m.put(self.con,"fps_single_min","25")
        self.assertTrue(self.tick(1093))
        self.assertEqual(self.c.calls,[])

    def test_cooldown_does_not_interrupt_current_jobs(self):
        self.m.put(self.con,RECORD_KEY,json.dumps({"group":PATH,"phase":"idle","attempts":3,"cooldown_until":1300}))
        self.assertTrue(self.tick(1001))
        self.assertEqual(self.c.calls,[])

    def test_gate_off_is_noop(self):
        with patch.dict("os.environ",{"CONCAT_FPS_SAFE_RECYCLE":"0"}):
            self.assertTrue(self.tick(1001))
        self.assertEqual(self.c.calls,[])

    def test_activity_requires_all_exact_zero(self):
        self.assertTrue(idle_activity(IDLE))
        self.assertFalse(idle_activity({"active_renders":0}))
        self.assertFalse(idle_activity({**IDLE,"active_jobs":False}))


if __name__=="__main__":
    unittest.main()
