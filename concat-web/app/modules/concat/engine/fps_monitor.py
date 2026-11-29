"""Quota-bounded, read-only FPS evidence in the existing telemetry collector.

No lifecycle actions are performed here. Until the worker's unlabelled frame
streams can be tied to verified job attempts, all results are diagnostic only.
"""
from collections import defaultdict
from datetime import datetime, timezone
import json
import os
import re
import time
from uuid import UUID

import requests

from .fps_query_policy import reserve_query, record_rate_limit, log_query_bounds
from .fps_window_evaluator import evaluate
from .fps_job_identity import match_totals, VERIFIED_PLANNER_SHAS
from .fps_recycle import gate_enabled, CANDIDATE_KEY, RECORD_KEY, load as load_recycle, thresholds
from .salad_idle import SALAD_API

FRAME = re.compile(r"CUDA rendered (\d+)/(\d+) frames")
GROUP = re.compile(r"/organizations/([a-z][a-z0-9-]{0,61}[a-z0-9])/projects/([a-z][a-z0-9-]{0,61}[a-z0-9])/containers/([a-z][a-z0-9-]{0,61}[a-z0-9])")


def stamp(seconds):
    return datetime.fromtimestamp(seconds, timezone.utc).strftime("%Y-%m-%dT%H:%M:%SZ")


def epoch(value):
    parsed = datetime.fromisoformat(value.replace("Z", "+00:00"))
    if parsed.tzinfo is None:
        raise ValueError("missing timezone")
    return parsed.timestamp()


def labels_for(path, instance):
    match = GROUP.fullmatch(path)
    if not match or instance.get("ready") is not True or instance.get("state") != "running":
        raise ValueError("unconfirmed instance")
    org, project, group = match.groups()
    version = instance["version"]
    if type(version) is not int or version < 0:
        raise ValueError("invalid version")
    return org, {"organization_name": org, "project_name": project, "container_group_name": group,
                 "instance_id": str(UUID(instance["id"])),
                 "machine_id": str(UUID(instance["machine_id"])),
                 "container_group_version": str(version)}


def parse_batch(body, org, labels, query_bounds, now, render_count, *, single_min=35, dual_min=60, expected_totals=None):
    if not isinstance(body, dict) or ("organization_name" in body and body["organization_name"] != org):
        return {"decision": "unknown", "reason": "invalid_organization"}
    # The live API omits the top-level organization field; require the
    # organization label on every entry instead, in addition to instance scope.
    labels = {**labels, "organization_name": org}
    items = body.get("items")
    if not isinstance(items, list) or len(items) >= 100:
        return {"decision": "unknown", "reason": "incomplete_or_truncated_page"}
    streams = defaultdict(set)
    delays = []
    for item in items:
        try:
            resource = item["resource"]
            if resource["type"] != "container" or any(resource["labels"].get(k) != v for k,v in labels.items()):
                return {"decision": "unknown", "reason": "scope_mismatch"}
            match = FRAME.fullmatch(item["text_log"].strip())
            if not match:
                return {"decision": "unknown", "reason": "unexpected_log"}
            t, received = epoch(item["time"]), epoch(item["receive_time"])
            if not query_bounds[0]-1 <= t <= query_bounds[1] or not -2 <= received-t <= 15 or received > now+2:
                return {"decision": "unknown", "reason": "stale_or_clock_skew"}
            frame, total = map(int, match.groups())
            if not 0 < frame < total or frame % 300:
                return {"decision": "unknown", "reason": "invalid_frame_counter"}
            streams[total].add((t, frame))
            delays.append(received-t)
        except (ValueError, TypeError, AttributeError, KeyError, OverflowError):
            return {"decision": "unknown", "reason": "invalid_log"}
    if len(streams) != render_count:
        return {"decision": "unknown", "reason": "ambiguous_stream_count"}
    from .fps_query_policy import BRACKET_SECONDS
    start, end = query_bounds[0]+BRACKET_SECONDS, query_bounds[1]-BRACKET_SECONDS
    matched = match_totals(expected_totals, streams)
    if expected_totals is not None and not matched:
        return {"decision": "unknown", "reason": "verified_frame_count_mismatch"}
    result = evaluate(streams, expected_totals=list(streams), start=start, end=end,
                      complete=True, fresh=True, single_min=single_min, dual_min=dual_min)
    result["max_ingestion_delay_seconds"] = max(delays, default=None)
    result["streams"] = len(streams)
    result["verified_frame_count_match"] = matched
    # The totals are inferred from logs, NOT independently matched to jobs.
    # Never advertise an actionable slow-worker decision from this collector.
    result["diagnostic_decision"] = result.pop("decision")
    result["decision"] = "observe_only"
    return result


class FPSMonitor:
    def __init__(self, manager, event):
        self.manager, self.event = manager, event
        self.reset()

    def reset(self):
        self.identity = None
        self.active_since = None
        self.last_seen = None

    def snapshot(self, con):
        m = self.manager
        if (m.get(con, "fps_health_enabled") == "0"
                or m.get(con, "production_queue") != "running"
                or m.get(con, "auto_start") != "1"
                or m.get(con, "salad_manual_action")):
            return None
        rows = con.execute("""SELECT id,remote_id,submitted_at,state,cancel_requested,fps_expected_frames,digest
            FROM production_jobs WHERE state IN
            ('Waiting for Worker','Uploading to GPU','GPU Ready','Rendering','Delivering')
            ORDER BY id""").fetchall()
        if not 1 <= len(rows) <= 2 or any(
                r["state"] != "Rendering" or not r["submitted_at"] or r["cancel_requested"] for r in rows):
            return None
        return tuple((r["id"], r["remote_id"], r["submitted_at"], r["fps_expected_frames"], r["digest"]) for r in rows)

    def observe(self, path, key, instance, activity):
        # Explicit read-only staging gate: no additional log calls on existing
        # installations until API permission and freshness are accepted.
        if os.environ.get("CONCAT_FPS_LOG_DIAGNOSTICS") != "1":
            self.reset()
            return
        m, now = self.manager, time.time()
        try:
            org, labels = labels_for(path, instance)
            with m.lock, m.connection() as con:
                jobs = self.snapshot(con)
                if (not jobs or activity.get("active_renders") != len(jobs)
                        or activity.get("active_jobs") != len(jobs)
                        or activity.get("delivering") != 0
                        or activity.get("queued_renders") != 0
                        or path != m.salad_group_path(con)
                        or key != m.get(con, "salad_key")):
                    self.reset()
                    return
                identity = (path, tuple(labels.items()), jobs)
                if (identity != self.identity or self.last_seen is None
                        or not 0 <= now-self.last_seen <= 45):
                    self.identity, self.active_since = identity, now
                self.last_seen = now
                # Single administrator, budget scoped by organization, not
                # by job or instance. Reserve before sending even on errors.
                journal_key = "fps_log_budget:" + org
                journal = json.loads(m.get(con, journal_key) or "{}")
                single_min = int(m.get(con, "fps_single_min") or "35")
                dual_min = int(m.get(con, "fps_dual_min") or "60")
                poll_seconds = int(m.get(con, "fps_poll_seconds") or "300")
                daily_cap = int(m.get(con, "fps_daily_cap") or "250")
                new, reason, bounds = reserve_query(journal, now=now, active_since=self.active_since,
                                                    rendering=len(jobs), enabled=True,
                                                    poll_seconds=poll_seconds, daily_cap=daily_cap)
                if new != journal:
                    m.put(con, journal_key, json.dumps(new))
                con.commit()
                if bounds is None:
                    return
            expected = [r[3] for r in jobs]
            if (activity.get("source_sha") not in VERIFIED_PLANNER_SHAS or not all(expected)):
                expected = None
            qbounds = log_query_bounds(bounds)
            query = 'resource.type = "container" and ' + " and ".join(
                "resource.labels." + k + " = " + json.dumps(v) for k,v in labels.items()
            ) + ' and text_log startswith "CUDA rendered "'
            response = requests.post(SALAD_API + "/organizations/" + org + "/log-entries",
                headers={"Salad-Api-Key": key, "Accept": "application/json", "Cache-Control": "no-cache"},
                json={"query": query, "start_time": stamp(qbounds[0]), "end_time": stamp(qbounds[1]),
                      "page_size": 100, "sort_order": "desc"},
                timeout=(3, 8), allow_redirects=False)
            if response.status_code == 429:
                with m.lock, m.connection() as con:
                    current = json.loads(m.get(con, journal_key) or "{}")
                    m.put(con, journal_key, json.dumps(record_rate_limit(current)))
                result = {"decision": "unknown", "reason": "rate_limit"}
            elif response.status_code != 200:
                result = {"decision": "unknown", "reason": "http_error",
                          "http_status": response.status_code}
            else:
                m.salad_worker.check_freshness(response, time.time())
                result = parse_batch(response.json(), org, labels, qbounds, time.time(), len(jobs),
                                     single_min=single_min, dual_min=dual_min, expected_totals=expected)
            with m.lock, m.connection() as con:
                if (self.snapshot(con) != jobs or m.salad_group_path(con) != path
                        or key != m.get(con, "salad_key")):
                    self.reset()
                    result = {"decision": "unknown", "reason": "render_set_changed"}
                result.update(instance=labels["instance_id"], rendering_jobs=[r[0] for r in jobs],
                              daily_queries=new["count"], source="Salad logs", mode="diagnostic_only")
                self.event("fps_health", result, con=con)
                # Only the single dispatcher may arm and reconcile a recycle.
                if (gate_enabled() and result.get("verified_frame_count_match") is True
                        and result.get("diagnostic_decision") == "slow_candidate"
                        and thresholds(m, con) == [single_min, dual_min]
                        and load_recycle(m, con, RECORD_KEY).get("phase", "idle") == "idle"):
                    candidate = {"group": path, "instance": [labels["instance_id"],
                        labels["machine_id"], int(labels["container_group_version"])],
                        "jobs": [list(r[:3]) for r in jobs], "thresholds": [single_min, dual_min],
                        "observed_at": time.time()}
                    m.put(con, CANDIDATE_KEY, json.dumps(candidate, allow_nan=False))
        except (requests.RequestException, ValueError, TypeError, AttributeError, KeyError, OverflowError):
            self.reset()
            self.event("fps_health", {"decision": "unknown", "reason": "collection_unavailable",
                                      "mode": "diagnostic_only"})
