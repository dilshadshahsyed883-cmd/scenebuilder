"""Dispatcher-owned, conservative drain-and-reallocate fallback.

The deployed worker does not expose exact live per-job progress or an atomic
'cancel below 80%' operation. Never cancel an active render here. A verified
slow candidate fences NEW dispatch only; existing jobs and deliveries finish.
The separate staging gate must be explicitly enabled after API acceptance.
"""
import json
import os
import time
from uuid import UUID

import requests

CANDIDATE_KEY = "fps_recycle_candidate"
RECORD_KEY = "fps_recycle_record"
MAX_ATTEMPTS = 3
COOLDOWN = 300
POLL = 30
CANDIDATE_TTL = 90
DRAIN_TTL = 4 * 3600
ACTIVE_SQL = """SELECT id, remote_id, submitted_at, state, cancel_requested
    FROM production_jobs WHERE state IN
    ('Waiting for Worker','Uploading to GPU','GPU Ready','Rendering','Delivering')
    ORDER BY id"""


def gate_enabled():
    return (os.environ.get("CONCAT_FPS_LOG_DIAGNOSTICS") == "1"
            and os.environ.get("CONCAT_FPS_SAFE_RECYCLE") == "1")


def identity(instance):
    version = instance["version"]
    if type(version) is not int or version < 0:
        raise ValueError("invalid instance version")
    return [str(UUID(instance["id"])), str(UUID(instance["machine_id"])), version]


def idle_activity(data):
    return (data.get("pipeline_version") == 1 and all(
        type(data.get(k)) is int and data[k] == 0
        for k in ("active_renders", "active_jobs", "queued_renders", "delivering")))


def thresholds(manager, con):
    return [int(manager.get(con, "fps_single_min") or "35"),
            int(manager.get(con, "fps_dual_min") or "60")]


def load(manager, con, key):
    value = json.loads(manager.get(con, key) or "{}")
    if not isinstance(value, dict):
        raise ValueError("invalid FPS journal")
    return value


def save(manager, con, record):
    manager.put(con, RECORD_KEY, json.dumps(record, allow_nan=False))


def clear_candidate(manager, con):
    manager.put(con, CANDIDATE_KEY, "")


def emit(manager, con, reason, record):
    manager.metrics.event("fps_recycle", {
        "reason": reason, "phase": record.get("phase", "idle"),
        "instance": record.get("instance"),
        "attempts": record.get("attempts", 0),
        "cooldown_until": record.get("cooldown_until", 0),
    }, con=con)


def finish(manager, con, record, reason):
    record = {k: record[k] for k in ("group", "attempts", "cooldown_until") if k in record}
    record["phase"] = "idle"
    save(manager, con, record)
    clear_candidate(manager, con)
    emit(manager, con, reason, record)
    return True


def before_dispatch(controller, con, *, manual=False, now=None):
    """Return permission for new dispatch. Called under existing dispatcher lock.

    No additional calls during rendering/draining. A request is durably
    committed before POST; accepted/ambiguous requests are never repeated.
    A changed instance is handed back to the existing readiness/image gate.
    """
    m = controller.manager
    now = time.time() if now is None else now
    record = load(m, con, RECORD_KEY)
    phase = record.get("phase", "idle")
    if phase == "idle" and not gate_enabled():
        return True
    path = m.salad_group_path(con)
    # A committed POST must be reconciled even after settings are disabled.
    if phase == "requested":
        if path != record.get("group") or not path:
            return False
        if now < record.get("next_poll", 0):
            return False
        record["next_poll"] = now + POLL
        save(m, con, record)
        try:
            instances = controller._request(con, "GET", path + "/instances").get("instances")
            if isinstance(instances, list) and len(instances) == 1:
                current = identity(instances[0])
                if current != record.get("instance"):
                    return finish(m, con, record, "replacement_observed")
        except (requests.RequestException, ValueError, KeyError, TypeError, AttributeError):
            pass
        return False
    enabled = (gate_enabled() and not manual and m.get(con, "fps_health_enabled") != "0"
               and m.get(con, "auto_start") == "1"
               and m.get(con, "production_queue") == "running"
               and not m.get(con, "salad_manual_action"))
    if not enabled:
        if phase == "draining":
            return finish(m, con, record, "drain_cancelled_by_settings")
        return True
    if not path:
        return True
    if record.get("group") != path:
        record = {"group": path, "phase": "idle", "attempts": 0}
        save(m, con, record)
        phase = "idle"
    if phase == "idle":
        candidate = load(m, con, CANDIDATE_KEY)
        if not candidate:
            return True
        age = now - candidate.get("observed_at", 0)
        if (candidate.get("group") != path or not 0 <= age <= CANDIDATE_TTL
                or candidate.get("thresholds") != thresholds(m, con)):
            clear_candidate(m, con)
            return True
        if record.get("attempts", 0) >= MAX_ATTEMPTS:
            if now < record.get("cooldown_until", 0):
                clear_candidate(m, con)
                return True
            record.update(attempts=0, cooldown_until=0)
        rows = con.execute(ACTIVE_SQL).fetchall()
        actual = [[r["id"], r["remote_id"], r["submitted_at"]] for r in rows]
        if (not rows or actual != candidate.get("jobs") or any(
                r["state"] != "Rendering" or r["cancel_requested"] for r in rows)):
            clear_candidate(m, con)
            return True
        record.update(phase="draining", group=path, instance=candidate["instance"],
                      jobs=candidate["jobs"], thresholds=candidate["thresholds"], started=now, next_poll=0)
        save(m, con, record)
        clear_candidate(m, con)
        emit(m, con, "slow_worker_draining", record)
        return False
    if phase != "draining":
        return False
    if record.get("thresholds") != thresholds(m, con):
        return finish(m, con, record, "thresholds_changed")
    if now - record.get("started", 0) > DRAIN_TTL:
        return finish(m, con, record, "drain_expired")
    if con.execute(ACTIVE_SQL).fetchone():
        return False
    # Only replace after all originally observed jobs have verified delivery.
    # Failed, cancelled, removed or replaced jobs cancel this optional action.
    for job, remote, submitted in record["jobs"]:
        row = con.execute("SELECT remote_id,submitted_at,state,output_sha FROM production_jobs WHERE id=?",
                          (job,)).fetchone()
        if (row is None or row["remote_id"] != remote or row["submitted_at"] != submitted
                or row["state"] != "Completed" or not row["output_sha"]):
            return finish(m, con, record, "drained_job_not_verified")
    if con.execute("""SELECT 1 FROM production_jobs WHERE
            (state='Failed' AND submitted_at>0 AND rerender=0 AND output_sha='')
            OR state IN ('Queued','Downloading','Verifying ZIP','Retrying Drive') LIMIT 1""").fetchone():
        return False
    if con.execute("SELECT 1 FROM files WHERE state IN ('receiving','queued','uploading') LIMIT 1").fetchone():
        return False
    if not con.execute("SELECT 1 FROM production_jobs WHERE state='Ready for GPU' LIMIT 1").fetchone():
        return finish(m, con, record, "no_next_job")
    if now < record.get("next_poll", 0):
        return False
    record["next_poll"] = now + POLL
    save(m, con, record)
    from .cloud_render_production import WorkerWait, JobError
    try:
        group = controller._request(con, "GET", path)
        if (group.get("current_state", {}).get("status") != "running"
                or group.get("pending_change") or type(group.get("replicas")) is not int
                or group["replicas"] != 1 or group.get("autostart_policy") is not False):
            return False
        instances = controller._request(con, "GET", path + "/instances").get("instances")
        if not isinstance(instances, list) or len(instances) != 1:
            return False
        current = instances[0]
        if identity(current) != record["instance"]:
            return finish(m, con, record, "instance_already_changed")
        if current.get("state") != "running" or current.get("ready") is not True:
            return False
        worker = m.production_worker("")
        worker.timeout = min(worker.timeout, 7)
        if not idle_activity(worker.request("GET", "/api/config/concurrency")):
            return False
        instance_path = path + "/instances/" + record["instance"][0]
        fresh = controller._request(con, "GET", instance_path)
        if (identity(fresh) != record["instance"] or fresh.get("state") != "running"
                or fresh.get("ready") is not True or fresh.get("update_time") != current.get("update_time")):
            return False
        # Existing manager/dispatcher lock protects against Web dispatch and
        # receiver DB updates. The unchanged worker is confirmed idle.
        record.update(phase="requested", attempts=record.get("attempts", 0)+1,
                      next_poll=now+POLL)
        if record["attempts"] >= MAX_ATTEMPTS:
            record["cooldown_until"] = now + COOLDOWN
        save(m, con, record)
        emit(m, con, "fps_reallocate_requested", record)
        con.commit()
        controller._request(con, "POST", instance_path + "/reallocate")
        return False
    except (requests.RequestException, ValueError, KeyError, TypeError, AttributeError, WorkerWait, JobError):
        # If POST failed or timed out, retain requested phase for reconciliation.
        return False
