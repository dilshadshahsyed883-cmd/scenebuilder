# Web-only FPS health check — staged safe replacement

This branch adds a quota-bounded Salad log collector, conservative FPS evaluation,
verified project frame-count matching, GPU Config modal, and a dispatcher-owned
**drain-and-reallocate** path. No GPU worker, Docker image, EXE, or renderer
protocol changes.

## Configuration and query budget

- Defaults: enabled preference, 35 FPS for one render and 60 FPS combined for
  two. 60-second warm-up, three consecutive non-overlapping 30-second windows.
- One log query per eligible check, no extra pagination/retry. 40-second
  boundary context and 15-second ingestion allowance; earliest check 205
  seconds plus collector cadence. Minimum interval 300 seconds.
- Maximum 250 application query attempts per organization per UTC day.
  HTTP 429 blocks further queries until midnight UTC. This is not a statement
  of the upstream account's actual quota.
- Only stable one/two-job rendering sets in Automatic mode; no queued
  render, transfer, delivery or ambiguous counter sequence.
- Source ZIP manifest is already verified by intake/submission. Native v1
  and v2 expected frame counts use the pinned 30fps renderer's active timeline
  max rounded clip end. At the approved worker SHA
  `6d34c6f37549b665223ffa5992980dba928f4de6`, v2 key expansion preserves
  clip spans. Active GPU-caption requests, old jobs without captured totals,
  equal parallel totals, and unknown worker SHAs are not actionable.
- The report contains `fps_health` and `fps_recycle` entries, no live FPS
  displayed on the dashboard.

## Activation and live preflight

Both gates default off; existing installations issue no extra log queries.
After offline CI, verify the current instance and API permission:

```bash
python -m unittest discover -s tests -p 'test_fps*.py' -v
python deploy/fps-log-preflight.py ORGANIZATION PROJECT GROUP
```

Run from the concat-web directory, in its Python environment. The probe prompts
for the Salad key without echoing it (or reads a private SALAD_API_KEY
environment value). It performs no lifecycle mutations. Do not send the key
or raw secrets in chat.

`CONCAT_FPS_LOG_DIAGNOSTICS=1` enables read-only monitoring. Only after live
acceptance, `CONCAT_FPS_SAFE_RECYCLE=1` additionally permits the dispatcher
to fence new dispatch when a verified slow candidate appears.

## Safe replacement behavior

The unchanged worker's job status does not include current live frame progress.
Its cancel endpoint requests cancellation but does not stop the running render
subprocess immediately. Logs may be delayed and cannot guarantee the exact
instantaneous 80% completion cutoff. Therefore this implementation deliberately
does **not** interrupt or requeue active renders.

Instead, when another verified job is ready, the dispatcher arms a fresh slow
candidate, blocks new admissions and continues existing work. It waits for the
original jobs' verified completion, no active or queued worker jobs, no
unverified output, no transfers or ZIP intake. The dedicated single-replica
group must be running with autostart disabled. It rechecks the exact instance,
then persists the request before one reallocation POST. Ambiguous requests
are reconciled with bounded 30-second GET polling and are never automatically
repeated. Changed instance identity returns control to existing readiness and
image-download checks. New dispatch resumes through those checks.

The persistent FPS budget permits at most three replacements per cycle,
followed by a five-minute cooldown, separate from the existing image-download
budget. No replacement is necessary when there is no next job. Changed
settings or invalid evidence cancel an uncommitted drain. A committed request
must be reconciled or explicitly reviewed and cleared by Retry Worker Action.
A drain is bounded to four hours.

This is a non-destructive alternative, not the requested early-abort/requeue
behavior. Exact active progress and atomic cancellation or another explicitly
approved safety policy are still required for early replacement.

## Release gates

Verify Web essential/security CI on the final head, actual log schema and
freshness, and controlled live acceptance before enabling either gate.
Do not claim live API access or production deployment based on unit tests.
Do not deploy an unreviewed feature branch.

References:
- https://docs.salad.com/reference/saladcloud-api/logs/query-log-entries
- https://docs.salad.com/container-engine/reference/log-queries
