# Web-only FPS health check — diagnostic staging

This branch is not a complete automatic reallocation implementation. It adds
a read-only collector in the existing telemetry thread, a persisted query
budget, conservative evaluation and a GPU Config modal. No worker, image,
EXE, production dispatcher or Salad mutation code is modified.

- Thresholds: 35 FPS for one render and 60 FPS combined for two.
- Warm-up: 60 seconds. Three consecutive, non-overlapping 30-second windows.
- One log query per check, no pagination/retry. Extra 40-second boundary
  context and 15-second ingestion grace; earliest theoretical check is 205
  seconds from the continuously observed render set, plus collector cadence.
- Minimum interval: 300 seconds. Maximum configurable UTC-day budget: 250
  attempts per organization in this single-admin deployment. HTTP 429 blocks
  additional log queries until the next UTC day. This is an application
  budget, not a claim about the provider's actual quota.
- Uses the existing confirmed instance and worker-activity telemetry reads;
  no additional instance polling. Only Automatic mode, running Production,
  one or two submitted rendering rows, matching worker activity, no queued
  render or delivery. Skips changed render sets, stale/invalid data,
  unbracketed intervals, possible truncation and near-completion.
- Enabled preference defaults true, but the read-only collector also requires
  explicit staging environment `CONCAT_FPS_LOG_DIAGNOSTICS=1`. Do not enable
  that gate until the preflight succeeds. FPS evidence is recorded in the TXT
  report as `fps_health`, not on the main dashboard.
- The log endpoint returns at most 100 entries/page. High-throughput results
  may fill the page and are treated as unavailable, not as slow. No extra
  pagination queries are made to stay within the budget.
- The existing worker emits unlabelled frame counts. Inferred distinct total
  frame counts are not verified job IDs; the evaluator's result is diagnostic,
  never authority to reallocate.

Run from concat-web:
```bash
python -m unittest discover -s tests -p 'test_fps*.py' -v
python deploy/fps-log-preflight.py ORGANIZATION PROJECT GROUP
```

The one-shot preflight asks for the secret without echoing it (or reads
SALAD_API_KEY from a private environment). It performs no mutation.

Remaining merge gates: verify exact current log schema and permission on
VPS, prove job/attempt identity from independently verified metadata, and
implement durable cancellation/requeue/instance replacement under the
dispatcher lock with delivery/verified-output protection and bounded retry
journals. The UI must not imply automatic replacement until that is complete.
Verify Web essential/security CI on final head and do not deploy an unreviewed
feature branch. No live test or deployment is claimed by this document.

References:
- https://docs.salad.com/reference/saladcloud-api/logs/query-log-entries
- https://docs.salad.com/container-engine/reference/log-queries
