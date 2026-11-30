"""Pure FPS log-query scheduling policy; no I/O or worker mutations.

Caller must persist the returned journal atomically under the dispatcher lock
before the API request. Scope the journal by Salad organization/account;
never reset its daily budget on job or instance changes.
"""
from datetime import datetime, timezone
import math

DAILY_CAP = 250
POLL_SECONDS = 300
WARMUP_SECONDS = 60
WINDOW_SECONDS = 30
FAILED_WINDOWS = 3
INGESTION_GRACE_SECONDS = 15
BRACKET_SECONDS = 40


def reserve_query(journal, *, now, active_since, rendering, enabled, paused=False,
                  delivering=False, daily_cap=DAILY_CAP, poll_seconds=POLL_SECONDS):
    """Return (new journal, reason, optional log time range).

    active_since is the start of a continuously observed unchanged render set,
    not merely job submission time. Never replay missed windows to catch up.
    Every attempt consumes quota, including errors and ambiguous responses.
    """
    state = dict(journal)
    if not math.isfinite(now):
        return state, "invalid_clock", None
    day = datetime.fromtimestamp(now, timezone.utc).date().isoformat()
    previous_day = state.get("day", day)
    if day < previous_day:
        return state, "clock_regressed", None
    if day != previous_day:
        state.update(day=day, count=0, blocked=False)
    state.setdefault("day", day)
    if not enabled or paused or delivering or rendering not in (1, 2):
        return state, "inactive", None
    if active_since is None or not math.isfinite(active_since) or active_since > now:
        return state, "unknown_render_start", None
    if type(daily_cap) is not int or not 0 <= daily_cap <= DAILY_CAP:
        return state, "invalid_budget", None
    if type(poll_seconds) is not int or poll_seconds < POLL_SECONDS:
        return state, "invalid_interval", None
    if state.get("blocked") or state.get("count", 0) >= daily_cap:
        return state, "daily_budget_exhausted", None
    end = now - INGESTION_GRACE_SECONDS - BRACKET_SECONDS
    start = end - WINDOW_SECONDS * FAILED_WINDOWS
    if start < active_since + WARMUP_SECONDS:
        return state, "warming_up", None
    if now < state.get("last_attempt", float("-inf")) + poll_seconds:
        return state, "poll_not_due", None
    state.update(last_attempt=now, count=state.get("count", 0) + 1)
    return state, "reserved", (start, end)


def record_rate_limit(journal):
    """HTTP 429: stop until next UTC day; preserve every attempt."""
    return {**journal, "blocked": True}


def log_query_bounds(evaluation_bounds):
    """Expand the single query to bracket each 30-second evaluation edge."""
    start, end = evaluation_bounds
    return start - BRACKET_SECONDS, end + BRACKET_SECONDS
