import unittest
from app.modules.concat.engine.fps_monitor import parse_batch, labels_for
from app.modules.concat.engine.fps_query_policy import log_query_bounds

ORG = "example"
LABELS = {"organization_name": ORG, "instance_id": "i", "machine_id": "m", "container_group_version": "38",
          "project_name": "default", "container_group_name": "concat"}
BASE = 1795924800

def log(seconds, frames, total=30000, delay=1, labels=None):
    from app.modules.concat.engine.fps_monitor import stamp
    return {"resource": {"type": "container", "labels": LABELS if labels is None else labels},
            "text_log": f"CUDA rendered {frames}/{total} frames",
            "time": stamp(BASE+seconds), "receive_time": stamp(BASE+seconds+delay)}

class FPSMonitorTests(unittest.TestCase):
    def batch(self, items, count=1):
        return parse_batch({"items": items, "page_min_time": "", "page_max_time": ""}, ORG, LABELS,
                           log_query_bounds((BASE+60,BASE+150)), BASE+205,count)

    def test_slow_remains_observe_only(self):
        items = [log(t,300*(i+1)) for i,t in enumerate(range(30,181,15))]
        result = self.batch(items)
        self.assertEqual(result["decision"], "observe_only")
        self.assertEqual(result["diagnostic_decision"], "slow_candidate")
        self.assertEqual(len(result["windows"]),3)

    def test_scope_and_staleness(self):
        self.assertEqual(self.batch([log(30,300,labels={**LABELS,"instance_id":"other"})])["reason"],
                         "scope_mismatch")
        self.assertEqual(self.batch([log(30,300,delay=16)])["reason"], "stale_or_clock_skew")

    def test_organization_scope_required(self):
        self.assertEqual(self.batch([log(30,300,labels={**LABELS,"organization_name":"other"})])["reason"],
                         "scope_mismatch")
        missing = {k:v for k,v in LABELS.items() if k != "organization_name"}
        self.assertEqual(self.batch([log(30,300,labels=missing)])["reason"], "scope_mismatch")
        self.assertEqual(parse_batch({"organization_name":"other","items":[]}, ORG, LABELS,
                           log_query_bounds((BASE+60,BASE+150)), BASE+205,1)["reason"],
                         "invalid_organization")

    def test_ambiguity_and_truncation(self):
        self.assertEqual(self.batch([log(30,300)], count=2)["reason"],"ambiguous_stream_count")
        self.assertEqual(self.batch([log(30,300)]*100)["reason"],"incomplete_or_truncated_page")

    def test_requires_ready_instance(self):
        with self.assertRaises(ValueError):
            labels_for("/organizations/example/projects/default/containers/concat", {"ready": False})

if __name__ == "__main__":
    unittest.main()
