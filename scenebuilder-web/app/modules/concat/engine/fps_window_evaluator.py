"""Conservative, side-effect-free FPS decision from one scoped log batch.

The caller must independently confirm the current instance, active render
attempts, expected total frame counts and complete/fresh log query response.
These estimates never authorize a Salad mutation on their own.
"""
from bisect import bisect_left, bisect_right
import math

WINDOW = 30
WINDOWS = 3
FRAME_STEP = 300


def evaluate(streams, *, expected_totals, start, end, complete, fresh,
             single_min=35, dual_min=60, max_bracket_gap=40):
    """Return three conservative upper/lower bounds, or unknown.

    streams maps total-frame-count to iterable of (UTC epoch seconds, frames).
    A batch must contain samples immediately before and after window edges;
    fetch padding in the same request, rather than make separate API queries.
    Only distinct independently verified totals identify parallel jobs.
    A low decision requires the upper bound below the threshold in all windows.
    Missing logs, duplicate totals, resets and near-completion are fail-closed.
    """
    unknown = {"decision": "unknown", "windows": []}
    if complete is not True or fresh is not True:
        return {**unknown, "reason": "incomplete_or_stale_batch"}
    if (not isinstance(expected_totals, (tuple, list)) or len(expected_totals) not in (1, 2)
            or any(type(t) is not int or t <= 0 for t in expected_totals)
            or len(set(expected_totals)) != len(expected_totals)):
        return {**unknown, "reason": "ambiguous_job_identity"}
    if (not isinstance(streams, dict) or set(streams) != set(expected_totals)
            or not all(isinstance(n, (int, float)) and not isinstance(n, bool) and math.isfinite(n)
                       for n in (start, end, single_min, dual_min, max_bracket_gap))
            or end - start != WINDOW * WINDOWS or min(single_min, dual_min, max_bracket_gap) <= 0):
        return {**unknown, "reason": "invalid_batch"}
    prepared = {}
    try:
        for total in expected_totals:
            samples = sorted(set(tuple(s) for s in streams[total]))
            if len(samples) < 2:
                return {**unknown, "reason": "missing_samples"}
            if any(not isinstance(t, (int, float)) or not math.isfinite(t)
                   or type(f) is not int or not 0 < f < total or f % FRAME_STEP
                   for t, f in samples):
                return {**unknown, "reason": "invalid_samples"}
            if any(t2 <= t1 or f2 - f1 != FRAME_STEP
                   for (t1, f1), (t2, f2) in zip(samples, samples[1:])):
                return {**unknown, "reason": "counter_reset_or_missing_logs"}
            times = [t for t, _ in samples]
            frames = [f for _, f in samples]
            # The 80% protection is conservative and must also be rechecked
            # immediately before any mutation against fresh worker information.
            if frames[-1] + FRAME_STEP >= total * .8:
                return {**unknown, "reason": "near_completion"}
            prepared[total] = times, frames
    except (TypeError, ValueError, OverflowError):
        return {**unknown, "reason": "invalid_samples"}
    threshold = single_min if len(expected_totals) == 1 else dual_min
    results = []
    for index in range(WINDOWS):
        a = start + index * WINDOW
        b = a + WINDOW
        lower = upper = 0
        for times, frames in prepared.values():
            before = bisect_right(times, a) - 1
            after = bisect_left(times, b)
            first_inside = bisect_left(times, a)
            last_inside = bisect_right(times, b) - 1
            if (before < 0 or after >= len(times)
                    or a - times[before] > max_bracket_gap
                    or times[after] - b > max_bracket_gap):
                return {**unknown, "reason": "unbracketed_window"}
            upper += frames[after] - frames[before]
            if first_inside <= last_inside:
                lower += frames[last_inside] - frames[first_inside]
        lo, hi = lower / WINDOW, upper / WINDOW
        results.append({"start": a, "end": b, "lower_fps": lo, "upper_fps": hi,
                        "status": "low" if hi < threshold else "healthy" if lo >= threshold else "uncertain"})
    decision = ("slow_candidate" if all(w["status"] == "low" for w in results)
                else "keep" if any(w["status"] == "healthy" for w in results)
                else "unknown")
    return {"decision": decision, "threshold": threshold, "windows": results}
