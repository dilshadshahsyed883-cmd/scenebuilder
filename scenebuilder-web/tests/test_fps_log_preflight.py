"""Regression coverage for the read-only FPS preflight."""
import importlib.util
from pathlib import Path
import unittest

spec = importlib.util.spec_from_file_location(
    "fps_log_preflight", Path(__file__).resolve().parents[1] / "deploy" / "fps-log-preflight.py")
probe = importlib.util.module_from_spec(spec)
spec.loader.exec_module(probe)

LABELS = {"organization_name": "example", "project_name": "default", "container_group_name": "concat",
          "instance_id": "instance", "machine_id": "machine", "container_group_version": "38"}
START = probe.timestamp("2026-11-29T04:00:00Z")


def row(seconds, frames, total=3000, labels=None):
    return {"resource": {"type": "container", "labels": LABELS if labels is None else labels},
            "text_log": f"CUDA rendered {frames}/{total} frames",
            "time": f"2026-11-29T04:00:{seconds:02d}Z",
            "receive_time": f"2026-11-29T04:00:{seconds+1:02d}Z"}


class FpsLogPreflightTest(unittest.TestCase):
    def summary(self, rows):
        return probe.summarize(rows, LABELS, START, START + 50)

    def test_interval_estimate_deduplicated_and_sorted(self):
        first = row(10, 300)
        second = row(20, 600)
        result = self.summary([second, first, first])
        self.assertEqual(result["streams"][0]["interval_fps"], 30)
        self.assertEqual(result["streams"][0]["samples"], 2)
        self.assertEqual(result["max_receive_delay_seconds"], 1)

    def test_other_instance_ignored(self):
        result = self.summary([row(10, 300), row(20, 900, labels={**LABELS, "instance_id": "other"})])
        self.assertIsNone(result["streams"][0]["interval_fps"])

    def test_other_organization_ignored(self):
        result = self.summary([row(10,300), row(20,600,labels={**LABELS,"organization_name":"other"})])
        self.assertIsNone(result["streams"][0]["interval_fps"])
        missing = {k:v for k,v in LABELS.items() if k != "organization_name"}
        self.assertEqual(self.summary([row(10,300,labels=missing)])["streams"], [])

    def test_regressing_counter_unavailable(self):
        result = self.summary([row(10, 600), row(20, 300)])
        self.assertIsNone(result["streams"][0]["interval_fps"])

    def test_separate_total_frame_streams(self):
        result = self.summary([row(10, 300), row(20, 600),
                               row(10, 900, 6000), row(20, 1500, 6000)])
        self.assertEqual([s["interval_fps"] for s in result["streams"]], [30, 60])

    def test_missing_and_truncated_not_zero(self):
        self.assertEqual(self.summary([])["streams"], [])
        self.assertEqual(self.summary([row(10, 300)] * 100)["status"],
                         "invalid_or_possibly_truncated")


if __name__ == "__main__":
    unittest.main()
