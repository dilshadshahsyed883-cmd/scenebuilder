import unittest
from fastapi import HTTPException
from app.modules.concat.auto_sync import sync_once, INTERVAL

class FakeProduction:
    def __init__(self, fail=False):
        self.fail, self.calls, self.queue = fail, [], []
    def sync_drive_source(self, owner=None):
        self.calls.append(owner)
        if self.fail: raise RuntimeError("boom")
        self.queue.append("ready.zip")  # scan() queues ready ZIPs
        return {"added": 1, "duplicates": 0}
class FakeManager:
    def __init__(self, fail=False): self.production = FakeProduction(fail)
    def connection(self): raise RuntimeError("no config")
class FakeRegistry:
    def __init__(self): self.managers = {"a"*64: FakeManager(fail=True), "b"*64: FakeManager()}

class AutoSyncTests(unittest.TestCase):
    def test_interval_10_min(self): self.assertEqual(INTERVAL, 600)
    def test_error_isolation_and_queue_add(self):
        reg = FakeRegistry(); out = sync_once(reg)
        self.assertIn("error", out["a"*64])
        self.assertEqual(out["b"*64]["added"], 1)
        self.assertEqual(reg.managers["b"*64].production.queue, ["ready.zip"])
if __name__ == "__main__":
    unittest.main()
