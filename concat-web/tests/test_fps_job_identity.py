import json
import unittest
from app.modules.concat.engine.fps_job_identity import expected_frames, match_totals, VERIFIED_PLANNER_SHAS

VIDEO = {"width":1920,"height":1080,"rateNum":30,"rateDen":1}

def project(**extra):
    return json.dumps({"version":1,"video":VIDEO,"clips":[{"start":0,"duration":10},
                    {"start":9.5,"duration":3}],**extra}).encode()

class FPSJobIdentityTest(unittest.TestCase):
    def test_reviewed_worker_versions(self):
        self.assertIn("aaab5035b4e89d739d547681fa8f55e35def5f99", VERIFIED_PLANNER_SHAS)
        self.assertIn("6d34c6f37549b665223ffa5992980dba928f4de6", VERIFIED_PLANNER_SHAS)
        self.assertNotIn("unknown", VERIFIED_PLANNER_SHAS)

    def test_exact_end_frame_not_sum(self):
        self.assertEqual(expected_frames(project()),375)

    def test_active_timeline_not_flat_mirror(self):
        self.assertEqual(expected_frames(project(timelines=[
            {"id":"inactive","clips":[{"start":0,"duration":1000}]},
            {"id":"active","clips":[{"start":0,"duration":4.5}]}
        ],activeTimelineId="active")),135)

    def test_native_v2_keeps_clip_span(self):
        self.assertEqual(expected_frames(project(version=2,timelines=[{"clips":[{"start":1,"duration":4}]}])),150)
        self.assertEqual(expected_frames(project(gpuCaptionRequest={"enabled":False})),375)

    def test_unknown_project_variants(self):
        self.assertIsNone(expected_frames(project(version=2)))
        self.assertIsNone(expected_frames(project(gpuCaptionRequest={"version":1})))
        self.assertIsNone(expected_frames(project(video={"rateNum":60})))
        self.assertIsNone(expected_frames(project(clips=[{"start":0,"duration":0}])))
        self.assertIsNone(expected_frames(b"invalid"))
        self.assertIsNone(expected_frames(project(clips=[{"start":True,"duration":3}])))

    def test_match_only_distinct_counts(self):
        self.assertTrue(match_totals([26566,34629],{26566:[],34629:[]}))
        self.assertFalse(match_totals([26566,26566],{26566:[]}))
        self.assertFalse(match_totals([26566,34629],{26566:[],34630:[]}))
        self.assertFalse(match_totals([0],{0:[]}))
        self.assertFalse(match_totals(None,{}))

if __name__=="__main__":
    unittest.main()
