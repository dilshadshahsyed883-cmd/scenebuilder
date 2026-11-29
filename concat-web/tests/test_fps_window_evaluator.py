import unittest
from app.modules.concat.engine.fps_window_evaluator import evaluate


def stream(step, base=300):
    return [(t, base + i * 300) for i, t in enumerate(range(0, 121, step))]


class FPSWindowEvaluatorTests(unittest.TestCase):
    def run_batch(self, streams, **kwargs):
        args = dict(expected_totals=list(streams), start=30, end=120,
                    complete=True, fresh=True)
        args.update(kwargs)
        return evaluate(streams, **args)

    def test_slow_single(self):
        result = self.run_batch({30000: stream(15)})
        self.assertEqual(result["decision"], "slow_candidate")
        self.assertEqual([w["upper_fps"] for w in result["windows"]], [20]*3)

    def test_fast_dual(self):
        result = self.run_batch({30000: stream(6), 36000: stream(6)})
        self.assertEqual(result["decision"], "keep")

    def test_slow_dual(self):
        result = self.run_batch({30000: stream(30), 36000: stream(15)})
        self.assertEqual(result["decision"], "slow_candidate")

    def test_equal_totals_and_stale_data(self):
        self.assertEqual(self.run_batch({30000: stream(15)}, expected_totals=[30000, 30000])["decision"], "unknown")
        self.assertEqual(self.run_batch({30000: stream(15)}, fresh=False)["decision"], "unknown")

    def test_missing_log_and_missing_boundary(self):
        samples = stream(15)
        self.assertEqual(self.run_batch({30000: samples[:2]+samples[3:]})["decision"], "unknown")
        self.assertEqual(self.run_batch({30000: samples[:-1]})["decision"], "unknown")

    def test_near_completion(self):
        self.assertEqual(self.run_batch({3000: stream(15)})["reason"], "near_completion")

    def test_exact_threshold_not_failure(self):
        result = self.run_batch({30000: stream(10), 36000: stream(10)})
        self.assertEqual(result["decision"], "keep")


if __name__ == "__main__":
    unittest.main()
