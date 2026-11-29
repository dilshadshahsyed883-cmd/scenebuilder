# Universal editing increment (#222 items 7–8)

This adds a control layer, not a new renderer. Legacy project format, native controls, presets and tools remain intact. No worker image changes.

## Workflow

1. Call `editing_capabilities`, `project_summary`, `editing_quality`, and `preset_catalogue` as needed. Quality reports structural observations and exact repeated records, not actual visual quality.
2. Choose or edit a version-1 recipe from `mcp_editing_recipes.json`; each is a starting point, not a semantic editing decision. Confirm actual preset indices from the live catalogue. Narrow scope to editable tracks. Use explicit native operations; random mode is refused in recipes because it is not deterministic. The seed and samplePercent choose stable clip IDs.
3. Call `recipe_plan` with the project path and recipe. It returns `batch` with explicit clip IDs, expectedRevision, requireAll and dryRun=true. Empty, oversized, generated, duplicate, locked and invalid scopes fail closed.
4. Submit the batch to `batch_edit` unchanged to stage and roll back, not commit. Inspect the native reports and candidateRevision. If a native operation fails or no net change exists, the transaction is refused. Candidate-bound batches reject unseeded random/favourite modes; explicit particle presets use repeatable seeds so a successful preflight can be replayed. For GPU preflight only, explicitly add includeCandidate=true; the response includes the staged candidateManifest, bounded to 8 MiB. It contains project data; keep it local or in the approved worker workflow.
5. On the actual selected GPU image, verify its image digest independently and run `gpu_manifest_preflight.py` with candidateManifest JSON on stdin using that image's installed Python package and motion-expander. It calls the existing native worker planner. A positive receipt means manifest planning only; no media access/encoding, GPU rendering or digest verification is claimed. Reject unsupported projects. Do not regard a local checkout's parser as deployed-image proof.
6. Only after approval and required preflight, set dryRun=false, remove includeCandidate, and supply expectedCandidateRevision from the successful dry run. Keep expectedRevision and the exact same operations. A changed candidate or project causes refusal and rollback. Recheck the live project summary after commit and use edit_undo to undo the whole batch.
7. For end-to-end compatibility run representative desktop and actual GPU image renders. Do not label an unverified edit GPU-compatible.

## Limits and pending work

The current increment supports existing native visual batch operations; arbitrary custom keyframe and timeline moves remain available in the legacy atomic edit_apply contract, not yet composable in a universal native batch. No arbitrary code execution. The five recipe examples are motion starting points, not media analysis. Context/face/audio analysis, preview quality assessment, integrated pinned image attestation and automatic GPU enforcement remain pending. Rust unit tests and packaged smoke assertions have been added; run focused tests and one final EXE build before release. No automatic merge or worker deployment.
