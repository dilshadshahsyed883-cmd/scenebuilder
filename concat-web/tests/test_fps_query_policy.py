import unittest
from datetime import datetime, timezone
from app.modules.concat.engine.fps_query_policy import reserve_query, record_rate_limit, log_query_bounds

NOW = datetime(2026, 11, 29, 12, tzinfo=timezone.utc).timestamp()

class FPSQueryPolicyTests(unittest.TestCase):
    def reserve(self, journal=None, **kwargs):
        args = dict(now=NOW, active_since=NOW-250, rendering=2, enabled=True)
        args.update(kwargs)
        return reserve_query(journal or {}, **args)

    def test_warmup_and_three_windows(self):
        self.assertEqual(self.reserve(active_since=NOW-204)[1], "warming_up")
        state, reason, bounds = self.reserve(active_since=NOW-205)
        self.assertEqual(reason, "reserved")
        self.assertEqual(bounds, (NOW-145, NOW-55)
        )
        self.assertEqual(log_query_bounds(bounds), (NOW-185, NOW-15))
        self.assertEqual(state["count"], 1)

    def test_skip_inactive(self):
        for params in ({"enabled": False}, {"paused": True}, {"delivering": True}, {"rendering": 0}):
            self.assertIsNone(self.reserve(**params)[2])

    def test_no_extra_queries_before_interval_even_after_new_job(self):
        state, _, _ = self.reserve()
        self.assertEqual(self.reserve(state, now=NOW+250, active_since=NOW+1)[1], "poll_not_due")
        self.assertEqual(self.reserve(state, now=NOW+300)[0]["count"], 2)

    def test_budget_counts_reservation(self):
        state, _, _ = self.reserve(daily_cap=1)
        self.assertEqual(self.reserve(state, now=NOW+300, daily_cap=1)[1], "daily_budget_exhausted")

    def test_rate_limit_resets_at_utc_midnight(self):
        state, _, _ = self.reserve()
        state = record_rate_limit(state)
        self.assertEqual(self.reserve(state, now=NOW+3600)[1], "daily_budget_exhausted")
        result, reason, _ = self.reserve(state, now=NOW+43200)
        self.assertEqual(reason, "reserved")
        self.assertEqual(result["count"], 1)

    def test_invalid_interval(self):
        self.assertEqual(self.reserve(poll_seconds=5)[1], "invalid_interval")

if __name__ == "__main__":
    unittest.main()
