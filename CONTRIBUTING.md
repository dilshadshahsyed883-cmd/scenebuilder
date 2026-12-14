# Contributing to Scene Builder desktop and GPU worker

Start with [README.md](README.md) and the [repository guide](docs/REPOSITORY_GUIDE.md). Describe the user problem and acceptance criteria before changing behavior. Follow the permanent main-first development policy below.

## Permanent development policy — main-first direct commits (owner instruction, 2026-12-14)

1. **Default to direct commits on `main`.** Unless the user explicitly asks for a branch or pull-request workflow, agents must work on the current `main` branch and commit approved changes directly to `main`.
2. **Do not create branches or PRs by default.** Do not create a new branch or PR per agent, per task, or per small/large change. Multiple agents do not justify creating branches.
3. Before editing or committing, inspect the latest `main` revision and working state. Preserve all existing/unrelated work, coordinate shared files and interfaces, and use scoped, reviewable commits. Never force-push, reset, or overwrite another agent's changes.
4. If direct commits are blocked by branch protection, required checks, or repository permissions, stop and explain the exact blocker. Do not silently switch to a branch/PR workflow to bypass it; ask the user how to proceed.
5. Use a branch and PR only when the user explicitly requests that workflow. When requested, maintain one shared integration branch for the approved development cycle, not a branch/PR per agent or per small change. Keep commits scoped and reviewable.
6. When using an explicitly requested PR workflow, assign agents distinct files or modules. Coordinate shared files, interfaces and dependencies; serialize overlapping edits and synchronize before pushing. Never force-push over another agent's work.
7. Do not run full CI for every small change or repeat identical successful checks unnecessarily. If using a PR, keep it in draft during development where the repository's checks support that workflow. Use explicit workflow dispatch for necessary targeted source checks; skipped draft checks are not verification.
8. During development run only tests relevant to changed behavior and affected shared contracts, subject to the user's testing/build instructions. Batch related changes when safe; diagnose failures and rerun failed jobs rather than successful jobs.
9. When all approved work is complete, run the required consolidated verification only when authorized. Do not claim unrun tests, builds, packaged EXE checks or real-GPU acceptance.
10. Do not merge, rebase, cherry-pick, or delete branches unless the user explicitly asks. For an explicitly requested PR workflow, merge only after required verification/review and never bypass branch protection.
11. When an EXE build is required or explicitly approved, perform one final consolidated Windows EXE build using the existing artifact-only, packaging, smoke, checksum and selected regression rules in the repository guide. Do not rebuild for each intermediate change.
12. Rebuild the GPU image only when renderer-level changes or required worker runtime/dependency changes make it necessary, with separate approval and compatibility verification. Reuse the pinned verified GPU image for compatible editing-only changes.

**Application:** This policy governs future development cycles. Main is the default integration target. Branch-based development is an explicit user-selected exception, not an agent decision. No automatic build, release, deployment, branch deletion or bypass of mandatory checks is authorized by this policy.

## Permanent product rule — video first

The deliverable is a playable video, not a diagnostic log. Prefer supported native editing choices and verified renderer-compatible alternatives. When the user permits best-effort optional styling, retain successful edits and skip only validated ineligible or already-matching optional presets, reporting the omissions briefly. Preserve source media, narration timing, authored edits, project locks, explicit approval boundaries and atomic save/rollback. Never silently substitute a materially different edit or claim a successful render from source checks, a manifest receipt or an incomplete output. A genuine blocking failure must preserve the last safe project and surface a concise actionable reason; keep detailed diagnostics available separately. Actual export and output verification remain mandatory for video delivery.

## Permanent product rule — native feature parity

Desktop and MCP editing features must have equivalent GPU rendering behavior, including the applied settings, timing, and compositing. Fix missing renderer implementations rather than suppressing validation, silently dropping applied features, or substituting a different appearance. A validated no-op is not an unsupported feature. A compatibility gap must remain explicit until implemented and verified using the exact renderer version. A passing manifest check is not a rendered-video acceptance test.

## Change and review

1. Keep documentation, application behavior and CI changes reviewable as separate concerns. Preserve unrelated apps and existing upstream notices.
2. Run the affected component's existing tests. Record exact commands, results and any untested platform behavior in the pull request.
3. Windows EXE build requests are artifact-only by default, including main. Never publish a release/tag or trigger a GPU candidate solely for a desktop build. Follow the permanent policy in the repository guide: mandatory compilation, packaging, smoke and SHA checks; select detailed regressions from all changes since the previous successful build. Upload the development artifact immediately after mandatory checks; selected detailed Windows regressions run in independent jobs. Use Re-run failed jobs to avoid recompiling a successful EXE. Use manual full_verification for full regression; never skip relevant source tests or use a selective development artifact as proof of stable release acceptance. For a separately approved release, record the full source SHA, artifact SHA256, dependency/model versions and previous verified version. Do not use a branch name as immutable release evidence.
4. Request review through a pull request. Repository rules and required checks determine merge eligibility; this guide does not claim that particular account settings are enabled.

## Validation entry point

Use the exact targeted commands in .github/workflows/concat-linux.yml and concat-windows.yml. Rust checks run from upstream/src with the checked-in Cargo.lock. CPU/offline tests do not certify CUDA rendering.

## Data and licensing

Use synthetic fixtures or media you are authorized to share. Do not commit credentials, OAuth files, private media, customer data, model weights or runtime databases. Report sensitive issues through GitHub private vulnerability reporting if enabled, or an established private channel with the repository owner; do not put exploit details or secrets in a public issue. Retain component licences and third-party attribution. Do not assign a new blanket licence to vendored or mixed-ownership code.

## Deployment

A successful source or packaging check is evidence for that check only. Production release, model-image replacement and data migration require their existing app-specific validation and rollback procedures. A documentation or housekeeping change does not authorize them.
