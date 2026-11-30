#!/usr/bin/env python3
"""Read-only Salad FPS preflight. No worker mutation or automatic polling."""
import argparse
from collections import defaultdict
from datetime import datetime, timedelta, timezone
import getpass
import json
import os
import re
from uuid import UUID

import requests

BASE = "https://api.salad.com/api/public"
FRAME = re.compile(r"CUDA rendered (\d+)/(\d+) frames")
SLUG = re.compile(r"[a-z][a-z0-9-]{0,61}[a-z0-9]")


def timestamp(value):
    stamp = datetime.fromisoformat(value.replace("Z", "+00:00"))
    if stamp.tzinfo is None:
        raise ValueError("missing timezone")
    return stamp.timestamp()


def summarize(items, labels, start, end):
    """Only report interval estimates, never infer zero from absent logs."""
    if not isinstance(items, list) or len(items) >= 100:
        return {"status": "invalid_or_possibly_truncated", "streams": []}
    streams = defaultdict(set)
    delays = []
    for item in items:
        if not isinstance(item, dict):
            continue
        resource = item.get("resource")
        if not isinstance(resource, dict) or resource.get("type") != "container":
            continue
        actual = resource.get("labels")
        if not isinstance(actual, dict) or any(str(actual.get(k)) != v for k, v in labels.items()):
            continue
        match = FRAME.fullmatch(str(item.get("text_log", "")).strip())
        if not match:
            continue
        try:
            stamp = timestamp(item["time"])
            received = timestamp(item["receive_time"])
            frames, total = map(int, match.groups())
        except (KeyError, TypeError, ValueError, AttributeError, OverflowError):
            continue
        if not start <= stamp <= end or not 0 < frames < total or frames % 300:
            continue
        streams[total].add((stamp, frames))
        delays.append(received - stamp)
    estimates = []
    for total, samples in sorted(streams.items()):
        series = sorted(samples)
        # Regressions or equal timestamps can indicate overlapping jobs with
        # the same total, or a restart. Do not guess the job identity.
        valid = len(series) >= 2 and all(
            t2 > t1 and f2 > f1
            for (t1, f1), (t2, f2) in zip(series, series[1:])
        )
        span = series[-1][0] - series[0][0]
        estimates.append({
            "total_frames": total,
            "samples": len(series),
            "last_frame": series[-1][1],
            "sample_span_seconds": round(span, 3),
            "latest_sample_age_seconds": round(end - series[-1][0], 3),
            "interval_fps": round((series[-1][1] - series[0][1]) / span, 2) if valid else None,
        })
    return {"status": "diagnostic_only", "streams": estimates,
            "max_receive_delay_seconds": round(max(delays), 3) if delays else None,
            "min_receive_delay_seconds": round(min(delays), 3) if delays else None,
            "identity_warning": "Total frame counts are not unique job IDs. Never authorize reallocation from this probe."}


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("organization")
    parser.add_argument("project")
    parser.add_argument("group")
    parser.add_argument("--seconds", type=int, default=90, choices=range(30, 181), metavar="30..180")
    args = parser.parse_args()
    if not all(SLUG.fullmatch(v) for v in (args.organization, args.project, args.group)):
        parser.error("invalid Salad slug")
    key = os.environ.get("SALAD_API_KEY") or getpass.getpass("Salad API key (hidden): ")
    if not key:
        parser.error("API key required")
    headers = {"Salad-Api-Key": key}
    group = f"/organizations/{args.organization}/projects/{args.project}/containers/{args.group}"
    try:
        response = requests.get(BASE + group + "/instances", headers=headers,
                                timeout=10, allow_redirects=False)
        if response.status_code != 200:
            print("INSTANCE_HTTP_STATUS=" + str(response.status_code))
            return 1
        instances = response.json().get("instances")
        if not isinstance(instances, list) or len(instances) != 1:
            print("Requires exactly one instance")
            return 1
        instance = instances[0]
        if instance.get("state") != "running" or instance.get("ready") is not True:
            print("Instance is not ready")
            return 1
        labels = {"organization_name": args.organization, "project_name": args.project, "container_group_name": args.group,
                  "instance_id": str(UUID(instance["id"])),
                  "machine_id": str(UUID(instance["machine_id"])),
                  "container_group_version": str(int(instance["version"]))}
        end = datetime.now(timezone.utc).replace(microsecond=0)
        start = end - timedelta(seconds=args.seconds)
        query = 'resource.type = "container" and ' + " and ".join(
            "resource.labels." + k + " = " + json.dumps(v) for k, v in labels.items()
        ) + ' and text_log startswith "CUDA rendered "'
        response = requests.post(BASE + f"/organizations/{args.organization}/log-entries",
                                 headers=headers, timeout=15, allow_redirects=False,
                                 json={"query": query, "start_time": start.isoformat(),
                                       "end_time": end.isoformat(), "page_size": 100,
                                       "sort_order": "desc"})
        print("LOG_HTTP_STATUS=" + str(response.status_code))
        if response.status_code == 429:
            print("Log query quota or rate limit reached; no retry.")
            return 1
        if response.status_code != 200:
            return 1
        result = response.json()
        if (not isinstance(result, dict) or ("organization_name" in result
                and result["organization_name"] != args.organization)):
            print("Unexpected organization")
            return 1
        # Check the exact instance again so a replacement is not reported as live.
        fresh = requests.get(BASE + group + "/instances/" + labels["instance_id"],
                             headers=headers, timeout=10, allow_redirects=False)
        if fresh.status_code != 200:
            print("Instance confirmation unavailable")
            return 1
        check = fresh.json()
        if (check.get("id") != instance["id"] or check.get("machine_id") != instance["machine_id"]
                or check.get("version") != instance["version"] or check.get("state") != "running"
                or check.get("ready") is not True):
            print("Instance changed; discard log sample")
            return 1
        summary = summarize(result.get("items"), labels, start.timestamp(), end.timestamp())
        print(json.dumps(summary, indent=2))
        if not any(s["interval_fps"] is not None for s in summary["streams"]):
            print("No valid scoped FPS estimate; keep activation gates off.")
            return 1
        return 0
    except (requests.RequestException, ValueError, TypeError, KeyError, AttributeError):
        print("Probe unavailable: request or response validation failed")
        return 1


if __name__ == "__main__":
    raise SystemExit(main())
