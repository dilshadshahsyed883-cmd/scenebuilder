"""Conservative native v1/v2 frame-count identity for the deployed GPU planner.

The source is the already validated and SHA-verified project manifest. This is
not a render validator. At PLANNER_SHA, Rust v2 expansion regenerates keys
without changing clip start/duration or adding clips. Caption generation may
alter the manifest and remains diagnostic-only.
"""
import json
import math

PLANNER_SHA = "6d34c6f37549b665223ffa5992980dba928f4de6"
# The later Range-capable worker has identical project planner, render loop,
# caption jobs and motion expansion; only HTTP output delivery changed.
VERIFIED_PLANNER_SHAS = frozenset({PLANNER_SHA, "aaab5035b4e89d739d547681fa8f55e35def5f99"})
FPS = 30
MAX_TIME = 14400


def expected_frames(manifest):
    try:
        document = json.loads(manifest)
        if not isinstance(document, dict) or type(document.get("version", 1)) is not int or document.get("version", 1) not in (1, 2):
            return None
        if document.get("version", 1) == 2 and "timelines" not in document:
            return None
        timelines = document.get("timelines", [document])
        if (not isinstance(timelines, list) or not 1 <= len(timelines) <= 128
                or not all(isinstance(t, dict) for t in timelines)):
            return None
        timeline = next((t for t in timelines if t.get("id") == document.get("activeTimelineId")), timelines[0])
        # Caption generation may modify the manifest before GPU planning.
        if any(t.get("gpuCaptionRequest") is not None and not (
                isinstance(t["gpuCaptionRequest"], dict) and t["gpuCaptionRequest"].get("enabled") is False)
               for t in (document, timeline)):
            return None
        video = timeline.get("video") or document.get("video") or {}
        if not isinstance(video, dict) or (video.get("width"), video.get("height"),
                video.get("rateNum"), video.get("rateDen"), video.get("colorSpace", "sdr")) != (1920, 1080, FPS, 1, "sdr"):
            return None
        clips = timeline.get("clips")
        if not isinstance(clips, list) or not 1 <= len(clips) <= 50000:
            return None
        last = 0
        for clip in clips:
            start, duration = clip["start"], clip["duration"]
            if any(type(v) not in (int, float) or not math.isfinite(v) or not 0 <= v <= MAX_TIME
                   for v in (start, duration)):
                return None
            first, end = round(start * FPS), round((start + duration) * FPS)
            if end <= first:
                return None
            last = max(last, end)
        return last or None
    except (ValueError, TypeError, KeyError, AttributeError, OverflowError, RecursionError):
        return None


def match_totals(expected, observed):
    """Require distinct positive independently known totals for every render."""
    return (isinstance(expected, (list, tuple)) and len(expected) in (1, 2)
            and all(type(t) is int and t > 0 for t in expected)
            and len(set(expected)) == len(expected)
            and set(expected) == set(observed))
