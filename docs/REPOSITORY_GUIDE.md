# Concat desktop and GPU worker: repository guide

Source review: 21 November 2026. This is a source map, not a claim about live deployment health.

Rust/Slint desktop editor plus project-bundle and GPU-rendering components. A Windows build, image startup check, and real GPU acceptance are distinct results.

## Source map

| Path | Purpose |
| --- | --- |
| [`upstream/`](../upstream/) | Pinned upstream editor, Rust workspace and licence notices |
| [`scenebuilder_gpu/`](../scenebuilder_gpu/) | Desktop GPU client integration |
| [`cloud_render/scenebuilder/`](../cloud_render/scenebuilder/) | Bundle, rendering and worker implementation |
| [`.github/workflows/concat-linux.yml`](../.github/workflows/concat-linux.yml) | Linux source and compatibility checks |
| [`.github/workflows/concat-windows.yml`](../.github/workflows/concat-windows.yml) | Windows packaging and downloadable Actions artifact only |

## Development and validation

Use the exact targeted commands in .github/workflows/concat-linux.yml and concat-windows.yml. Rust checks run from upstream/src with the checked-in Cargo.lock. CPU/offline tests do not certify CUDA rendering.

## Build and storage policy

### Permanent Windows build-only policy (owner instruction, 2026-11-29)

- Native Windows EXE compilation trial: Cargo jobs = 2, Concat GUI codegen units = 64, incremental = off. Detailed regression jobs stay at 1 Cargo job. Previous 2 jobs/256 units exhausted LLVM memory; the new combination must be validated on the next requested build. If memory failures recur, revert to 1 job/64 units. No automatic build request accompanies this policy change.

- A request to build the EXE means build, test, package and upload a downloadable Actions artifact only, from the reviewed main revision unless another branch is explicitly requested.
- The workflow must not automatically create GitHub Releases, prereleases or Git tags, including on main. Do not restore the removed publish-main-release job or equivalent automatic publishing step without explicit owner approval.
- Download Actions > selected run with successful native-editor-windows job > Artifacts > Concat-Windows-x64-dev, even if independent detailed tests are pending or failed. Check the overall run separately before claiming verification. The ZIP contains concat.exe, runtime DLLs, licensing notices, SHA256SUMS and exact source-SHA metadata. Retention is 3 days; download it before expiry.
- Owner update 2026-11-30: normal final EXE + GPU requests use the Windows workflow with build_gpu enabled (manual default) or .github/release-requests/windows-and-gpu.txt. The GPU candidate starts automatically only after the native EXE packages and passes smoke/SHA checks, in parallel with selected Windows regressions, at the same source SHA. The final matching gate requires both artifacts and regression success. An explicitly desktop-only request uses build_gpu=false or .github/release-requests/windows-build-only.txt and does not start the GPU image. Historical shared markers remain matched requests. GPU-only candidate builds remain independent; no automatic Salad deployment or release/tag.
- Keep native compilation, portable packaging, packaged EXE launch/MCP smoke, exact source-SHA and checksum gates mandatory. Detailed Windows regression groups run only for relevant changes since the latest earlier successful build on the same branch (not just the latest commit). Shared/unknown changes, missing baseline, selector/build workflow changes, or explicit `full_verification` manual dispatch run all groups. Selected effects and GPU contract source preflights must pass before compilation. Upload the development artifact immediately after mandatory package smoke and SHA checks, before selected detailed Windows project/MCP/tunnel/host regressions. These run as independent fail-fast-disabled jobs with separate caches and timeouts; use Re-run failed jobs rather than Re-run all jobs to retry failures without rebuilding the successful EXE. Failed/pending detailed tests do not retract the artifact, but it is not a verified stable release. Only a fully successful workflow advances the baseline; never treat a failed regression run as a successful verification. The selector prints its decision in the Actions summary. Add feature-specific regression tests during source review. Routine PRs use relevant lightweight source/engine tests; the full native Rust/Slint application typecheck and GUI-linked regression harness are not mandatory on every PR. The explicitly requested final Windows EXE compile is the mandatory full native typecheck (no duplicate cargo check); selected Windows regression groups verify applicable native tests. The source-only full native check remains available as an explicit manual opt-in. A source-only merge is not proof that the desktop application compiles; resolve any deferred failures before treating a Windows candidate as verified stable. Explicit desktop-only builds do not require a GPU candidate or create a deployment. Matched EXE/GPU builds require exact-SHA matching verification using tools/verify_matching_release.py on same-run metadata; no bypass is authorized.
- Do not automatically create a replacement release for expiring artifacts. Retain the latest verified stable and previous verified stable release/image for rollback; verify dependencies before any separately approved cleanup. No release/image deletion, live worker deployment or VPS restart follows from a build request.
- Workflow definitions are fixed at a run's triggering revision. This policy applies to future runs; it does not retroactively remove a job from a previously started run.

Heavy packaging uses explicit build requests or manual triggers; source checks may run independently. The workflow's explicit retention-days is authoritative. Before retiring any artifact, identify its full source SHA and active consumers.


### Time-saving source workflow (owner instruction, 2026-11-29)

- For a small, owner-approved fix, use the current main revision and one coherent change; avoid unnecessary branches, duplicate PRs, repeated approval requests and unrelated refactors. Respect existing concurrent work and protected-branch rules; never force-push main.
- Run only the tests covering changed behavior and necessary shared contracts. Do not repeat identical successful checks on the same source; rerun only failed jobs after diagnosing the failure. Do not launch full native typecheck, EXE packaging, GPU builds or deployment unless explicitly requested or required by an approved release gate. Keep existing mandatory safety gates intact.
- Report exact commit, tests actually executed, failures, and deferred runtime checks. Never label a source-only change a verified release.
- Narration editing is transcript-based, without visual AI or local desktop ASR inference. Keep the existing GPU caption queue and renderer unchanged. If a validated Groq transcript matches the exact narration source, trim, stream, speed and duration, use the existing ZIP manifest gpuCaptionRequest.transcript contract to skip redundant GPU ASR. Otherwise retain the existing GPU transcription path. Never put credentials in project JSON, ZIP, logs, MCP output, or GitHub. Preserve caption presets and import/export.

## Release record

For each release record: component/version, full source SHA, package SHA256 or container digest, relevant dependency/model versions, exact verification results, unresolved platform acceptance, and previous verified version/rollback procedure. Use sanitized screenshots from the actual app when available; no fabricated UI or unverified production claims.

## Maintenance checklist

- Keep README setup instructions and app/version mappings aligned with the source.
- Review dependency updates with the affected tests; do not enable blind automatic merges.
- Keep workflow token permissions scoped to the job that needs them.
- Inspect repository rules, environment protection and available security features before proposing account-setting changes.
- Keep historical research labelled and separate from the current source contract.
- Use the [contribution guide](../CONTRIBUTING.md) and issue/PR templates for review.
