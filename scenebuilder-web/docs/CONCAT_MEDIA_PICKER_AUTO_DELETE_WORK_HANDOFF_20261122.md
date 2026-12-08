# Scene Builder Web — Media Picker, Queue Deduplication & Verified Auto-Delete

**Date:** 2026-11-22  
**Repository:** `dilshadshahsyed883-cmd/concat-web`  
**Feature branch:** `feature/concat-media-picker-upload-cleanup-20261122`  
**Base:** `main` (do not modify or merge main without separate user approval)  
**Status:** Existing implementation reviewed and finalized on the feature branch with passing maintained offline tests. Draft PR review required. Automated Chromium desktop/mobile validation and GitHub CI pass; live YouTube/VPS validation remains a separately authorized release check. No merge or deployment performed.

## 1. User-approved scope

The **Scene Builder Studio > Uploader > Upload Engine** page presently exposes a manual **Scene Builder Video Link** input. Add a **Scene Builder Media** dropdown beside it and automate local media cleanup when YouTube upload is independently verified.

1. Keep the **manual Scene Builder Video Link** input functional.
2. Add a **Scene Builder Media** video dropdown beside it (desktop); stack responsively on mobile.
3. Show **only verified, completed, locally available MP4s belonging to the authenticated current owner**.
4. **Hide** a video as soon as it is queued or scheduled, and during all pending/active upload states.
5. **Hide** already successfully uploaded videos, regardless of whether the queue entry was archived.
6. Retryable **failed or cancelled** items may be selectable again **only if no YouTube-side video was created/verified and safe retry/recovery cannot duplicate the upload**. If a remote video ID/verification exists, remain hidden.
7. Selecting a video fills the manual URL input automatically. Refresh must fetch current availability.
8. Add **server-side, race-safe, owner-wide deduplication**: the same Scene Builder video must not be queued twice via dropdown or manual link, even for different YouTube channels or concurrent browser requests.
9. On **independently verified successful YouTube upload**, **delete the original MP4 from that owner's Scene Builder Media local VPS storage**, not merely the uploader's staged copy. Leave YouTube video, queue history, YouTube ID/URL, channel metadata and logs intact.
10. Never delete original Scene Builder Media on pending, scheduled, uploading, unverified, failed, ambiguous or cancelled jobs.
11. If verified cleanup fails, persist the verified receipt and retry **cleanup only**; **never re-upload** to YouTube because of a cleanup error.
12. If any other active queue job still needs that same source, **defer deletion** and perform eventual cleanup when safe.
13. Do **not** delete Google Drive originals or copies, change render pipeline or GPU code, or alter the rest of Uploader / Sheets / Channels / Queue functionality. Preserve tenant isolation and existing access controls.

## 2. UX / event flow

```
Concat Media: completed + owned + verified + physically present
    -> filter queued, scheduled, uploading, uploaded / reserved sources
    -> choose video from dropdown
    -> auto-fill Concat Video Link (manual paste still possible)
    -> select group/channel and metadata
    -> Add Video to Queue (server rejects duplicates atomically)
    -> queued/scheduled video disappears from available dropdown
    -> independent YouTube upload and remote verification
    -> verified receipt saved
    -> staged copy cleanup
    -> original Concat Media MP4 cleanup after safety checks
    -> queue history stays, dropdown remains filtered
```

**State rules**

| State | Dropdown | Delete original |
| --- | --- | --- |
| Render complete; verified owner MP4; not claimed | Show | No |
| Queued, scheduled, waiting, claimed, uploading | Hide | No |
| YouTube remotely verified / cleanup pending | Hide | Yes, only when safe |
| Completed / uploaded | Hide | Should already be removed; retry if needed |
| Failed / cancelled, definitely no remote video | Show if source intact and safe | No |
| Failed / ambiguous with remote ID, verified receipt or possible duplicate | Hide pending safe recovery | No |
| Scene Builder file busy transferring to Drive | Hide unless ready | No |

## 3. Existing architecture traced on 2026-11-22

- Scene Builder UI iframe: `app/modules/uploader/templates/workspace.html` loads `/concat-uploader/app?tab=add_video`.
- Uploader form: `reused/uploader/part01/templates/app.html` (Concat-specific source section).
- Page and add-video action: `reused/uploader/part01/lum_engine/standalone_app.py`.
- Scene Builder link parser / verified local copy: `reused/uploader/part01/lum_engine/concat_source.py`.
- Queue DB & owner handling: `reused/uploader/part01/lum_engine/project_store.py`.
- Upload worker, YouTube verification and staged cleanup: `reused/uploader/part01/lum_engine/worker.py`.
- Owner-specific canonical media DB/file: `app/modules/concat/engine/cloud_render.py`, under `CONCAT_CLOUD_RENDER_ROOT/owners/<sha256(username)>/{cloud_render.sqlite3,media/<job>.mp4}`.
- Owner auth / gateway allowlist: `app/modules/uploader/gateway.py`.
- Existing owner route: `GET /api/cloud-render/media`, `GET /api/cloud-render/media/{job}/file`, `DELETE /api/cloud-render/media/{job}` in `app/modules/concat/routes.py`.
- Current source handoff is a **verified private copy**; deleting that staged copy does *not* remove Scene Builder Media original.
- Existing `uq_copyright_source_channel` fingerprint index prevents some duplicates **per channel**, not reliably across all channels.

## 4. Code already written on the separate branch (review and finish)

**Initial branch changes reviewed during completion; final corrections and validation are recorded in section 8. Human release sign-off remains outstanding:**

1. `project_store.py`: new `concat_job_id` column, owner/source reservation helpers and atomic SQLite trigger for cross-channel duplicate admission.
2. `concat_source.py`: owner-safe media listing and checksum-verified deletion helper for canonical Scene Builder Media.
3. `standalone_app.py`: new owner-scoped `GET /concat-uploader/api/concat/available-media`, selection list based on stored reservations, and explicit `concat_job_id` on queue admission.
4. `worker.py`: cleanup invocation after independent YouTube verification, deferring when another active project depends on the original.
5. `app/modules/uploader/gateway.py`: allowlist the new authenticated GET API.
6. `templates/app.html`: Scene Builder Media dropdown beside link field.
7. `static/concat_media_picker.js`: refresh, dropdown population, auto-fill URL, and manual-link coexistence.
8. `static/copyright_workspace.css`: responsive desktop/mobile picker layout.
9. `templates/base.html`: load picker JavaScript for Scene Builder instance only.

**Important:** No full end-to-end validation, migration verification, deployment, PR merge or production rollout has been completed. The feature is a draft, not a confirmed working release.

## 5. Required completion and review tasks for Work mode

1. **Inspect feature branch versus current main**, read the entire relevant module paths, and check all changes for correctness/security. Do not assume the draft code is perfect.
2. Ensure `concat_job_id` schema migration and trigger are safe on existing persistent SQLite, including multiple historical records, upgrades and concurrent insertions. Avoid breaking Copyright/other uploaders.
3. Verify filtering across `QUEUED`, `WAITING_SLOT`, `SCHEDULED`, `UPLOADING`, `VERIFYING_REMOTE`, `CLEANING`, `FAILED`, `PAUSED`, `CANCELLED`, `COMPLETED`, **archived history**, and YouTube remote-ID/receipt corner cases.
4. Verify that manual Scene Builder URLs and dropdown selections invoke identical **authoritative server-side** duplicate checks; different channel selection must not bypass checks.
5. Review whether existing historical uploads without `concat_job_id` can still duplicate; use matching verified fingerprints/receipts as applicable while never inferring an unsafe filesystem path from a title.
6. Verify original cleanup is idempotent and refuses symlinks, path traversal, cross-owner paths, checksum/size changes, and active Drive transfers; make the DB and filesystem cleanup crash-safe or recoverable.
7. **Fix deferred-cleanup eventuality:** if original deletion is deferred because another active job uses it, it must later be retried when no active users remain; don't mark cleanup fully complete without an eventual cleanup path.
8. Check the post-verification `_finish_verified` route after worker crash or cleanup error. Ensure it cannot create a second YouTube upload, even after restart.
9. Check `delete_staged_after_verified` setting interactions: user wants canonical Scene Builder original auto-deletion **after verified success**, while never deleting on unverified/failed results.
10. Confirm `CONCAT_PUBLIC_ORIGIN` consistency, authenticated same-origin API usage, no unsafe outbound URL fetches, owner-scoped storage, per-instance uploader data, and gateway/SSO restrictions.
11. Confirm dropdown refresh on navigation/history/queue changes, empty state, API failure state, name escaping and **manual URL still usable**. Preserve existing selected title, metadata, group/channel and schedule fields.
12. Verify responsive two-column layout above mobile breakpoint and one-column at mobile width; no overlap or clipped controls.
13. Run targeted Python tests and any available UI, static, lint, release security, and deployment-preflight tests. Add regression tests in `tests/` for owner isolation, all states, duplicates, race, cleanup gating, retries, failure and legacy state.
14. Document deployment/rollback and key operational logs, and ensure code compiles and tests pass.
15. Commit final fixes **only to the feature branch**; open a **draft PR to main** with test results and remaining risks for explicit human approval. **Do not merge, deploy, restart services, delete production media or modify live production data.**

## 6. Acceptance criteria

- Dropdown contains only owner's available completed MP4s, no queued/scheduled/uploaded.
- Manual link works and is protected by same duplicate checks.
- Concurrent attempts across two channels produce at most **one** queued upload.
- Failed/unverified jobs retain original; ambiguous remote cases never silently re-submit.
- Independently YouTube-verified success eventually deletes the exact Scene Builder Media original while retaining upload history and verified receipt.
- Cleanup failure can safely retry without another YouTube upload.
- No cross-tenant disclosure, arbitrary file deletion, Drive original deletion or regression in existing uploader tabs.
- CI/tests pass; no main merge or production deploy before explicit approval.

## 7. Work mode continuation instructions

Use the GitHub repository and exact feature branch above. Compare with main, inspect/repair already committed code, add tests, execute verification, and provide branch/commit/PR links. Keep all work in this feature branch; do not create another branch unless necessary and explained. If a live secret or privileged production operation would be needed, skip it and report the blocker. If a test cannot be run, report exactly which test and why. Never report 'completed' until the acceptance criteria are met.


## 8. Completion review and validation — 2026-11-22

### Final behavior and fixes

- Reviewed all nine initial code changes against `main`; continued the existing implementation.
- Picker uses the template's actual base path, preserving both standalone and nested mounts. Refresh, navigation, restored pages, visibility changes and a visible-page 30-second poll refresh availability without overwriting manual URLs, titles, metadata, groups, channels or schedules. Names are inserted as text. Empty/error states leave manual entry available. Updated JS/CSS asset versions avoid stale cached controls.
- Listing trusts owner-specific Cloud Render `ready` records with valid verified SHA metadata, canonical MP4 presence, matching size and MP4 header. Full SHA verification remains mandatory when staging and before deletion; polling does not hash every multi-GB file. Concurrently disappearing/malformed entries are skipped. API errors reveal no storage paths and responses disable caching.
- Admission is protected by an atomic SQLite insert trigger across all channels of the owner, matching canonical job ID or case-insensitive verified fingerprint. Archived records and old records lacking IDs still reserve known fingerprints. An update trigger also rejects retrying a released old row after another request has claimed that source.
- Rebuilt the existing fingerprint/channel index to exclude Scene Builder sources; its prior predicate is retained for every other uploader source. Safe pre-upload failed/cancelled Scene Builder submissions can now be admitted again to the same channel.
- Added durable `concat_upload_started` before core insertion. Core-linked, remotely identified, verified, or upload-attempted failures remain reserved even if wrapper linkage/remote synchronization was interrupted. Pre-upgrade Scene Builder rows conservatively receive this marker: an old failure cannot prove there was no remote attempt. Retry/review uses the existing wrapper/core recovery instead of a new queue item.
- Added `concat_cleanup_pending` and `concat_cleanup_retry_at`. Verification persists cleanup intent together with the receipt. Cleanup failures and active-source deferrals retain pending work with a persisted 60-second minimum backoff. The serial worker retries cleanup independently of manual upload pause; a long running upload can delay the next attempt. No core upload methods run on this retry path.
- Deferred uploads can show `COMPLETED` with an explanatory pending-cleanup message, while `cleanup_verified_at` remains NULL. They retain their receipt and retry obligation even if archived. Other independently verified entries no longer block each other's cleanup.
- Transactional, repeatable migration preserves existing projects, history, events and receipts, including pre-existing duplicate rows. On first upgrade, known-ID verified draft-era completions are reconsidered because draft code could incorrectly mark deferred cleanup complete. Startup also adopts known-ID verified records interrupted before cleanup. Unknown legacy IDs are never guessed from titles/filenames: their original is retained and a warning is logged.
- Scene Builder's independent YouTube lookup requires the returned video ID, expected owner channel and successful `uploaded`/`processed` API status. Failed/rejected/deleted/unknown responses retain the original and no verified receipt is written. The stricter option is Concat-only; other uploaders keep their prior verifier behavior. A remote ID with uncertain core state pauses for recovery instead of uploading again.
- Canonical cleanup is independent of `delete_staged_after_verified`; the setting still governs private staged files. Verified cleanup retries do not requeue or mutate a core upload. Cleanup validates owner-keyed storage, rejects symlink ancestors/leaves, traversal, mismatched checksum/size and in-flight Drive states; it checks inode/device/size/mtime after hashing. It deletes only the local canonical MP4 and its Media row, never any Drive object. Missing files after an unlink/DB-commit crash reconcile idempotently; missing metadata with an existing file is retained for review.
- Rendering, GPU/Salad code, production services, production data and Drive objects were not changed or exercised.

### Executed validation

| Check | Result |
| --- | --- |
| `python -m unittest discover -s tests -v` | PASS: 125 maintained top-level tests, including the isolated media regression runner |
| Isolated media regression suite inside that runner | PASS: 20 cases covering owner/API isolation, real gateway+CSRF, manual admission, queue states/history, 8 concurrent cross-channel submissions, safe retry, migrations, worker upload/API verification, failed verification, exact deletion, staging failures, deferred cleanup, restart/backoff, legacy retention and remote ambiguity |
| `python -m unittest app.modules.concat.test_routes -v` | PASS: 11 tests |
| `python -m unittest discover -s app/modules/uploader/tests -v` | PASS: 8 tests |
| `python -m compileall -q app reused run.py` | PASS |
| `node --check app/static/app.js` and picker syntax check | PASS |
| `node tests/js/{channel_picker,thumbnail_limits,concat_media_picker}.test.js` (each separately) | PASS: all three scripts; picker exercises lifecycle, URL autofill, manual preservation, API failures, stale response races, text escaping and periodic refresh |
| Shell syntax for guarded release, Nginx cutover and manual integration release scripts | PASS; syntax only, no script executed |
| `git diff --check` | PASS |
| Clean production-only venv install plus `python -I tests/smoke_uploader_production.py` | PASS: `PRODUCTION_ONLY_UPLOADER_IMPORT=PASS` |
| `pip wheel --no-deps` | PASS |
| Real Chromium desktop/mobile layout | PASS in GitHub Actions: actual Upload Engine HTML/scripts/styles at 1440, 1024, 760, 390 and 320px; control bounds, desktop columns/mobile stacking, autofill and manual-entry preservation after refresh. The local executor denied Chromium socket creation, so the same offline test runs in CI with installed Chromium. All browser requests are fulfilled locally. |
| GitHub essential checks | PASS on code commit `538bc0a42d0f5ef502fa2570958ced370df243af`: [run 205](https://github.com/dilshadshahsyed883-cmd/concat-web/actions/runs/45031706692). Includes the Chromium layout test, Python/JS regressions, release-security/routing checks and production-wheel smoke. |
| Original `reused/reference_tests/uploader` and `/security` corpus, exploratory invocation | Not runnable directly: original upstream `apps/copyright-uploader/part01`, `lum_engine`, `desktop_core` and `cloud_render` paths are absent. `docs/REUSE_MANIFEST.md` explicitly labels these reference-only tests for adaptation. Maintained adapted suites above pass; no reference-corpus success is claimed. |

No authenticated live YouTube upload, VPS production deletion, real Drive transfer, GPU operation or deployment was attempted. YouTube responses and failures in regression tests are mocks; queue, owner storage, SQLite migrations, staging, canonical deletion, HTTP gateway and CSRF checks run against real disposable local components.

### Review and operations

- CI runs the maintained Python suites, media/channel picker JavaScript regressions and the offline Chromium test in `tests/browser/concat_media_picker_layout.py` (Playwright 1.62.0 is CI-only). [Draft PR #43](https://github.com/dilshadshahsyed883-cmd/concat-web/pull/43) targets `main`; review the final head checks before approval.
- Operational events distinguish `Concat Media cleanup deferred`, `Verified Concat cleanup retry failed`, original-deleted/already-absent results, missing legacy identity and duplicate/remote-recovery blocks. Inspect `concat_cleanup_pending`, `concat_cleanup_retry_at`, `remote_verified_at`, `cleanup_verified_at`, `youtube_video_id` and the project's events when diagnosing cleanup.
- Release only after human PR approval, merge approval and the existing exact-main-SHA terminal gates in `deploy/RELEASE_GATES.md`. This work does not authorize those actions. Back up uploader SQLite (including a consistent WAL snapshot) and owner Cloud Render storage before any later approved rollout. Confirm the service account can write the configured owner databases/media directories.
- Rollback requires pausing the uploader worker, reverting to an approved prior main release and preserving all receipts/history. Do not run older worker code against pending cleanup blindly. Additive columns are safe to retain, but preserve the new Scene Builder reservation triggers/index rules while reconciling work; never clear receipts or recreate upload jobs to resolve cleanup errors. Deleted MP4s require backup recovery; reverting code cannot restore them.
- Remaining release validation: disposable authorized live YouTube/VPS smoke after separate release authorization; unknown-ID legacy originals intentionally retained; ambiguous historical failures conservatively held for existing recovery/review.
