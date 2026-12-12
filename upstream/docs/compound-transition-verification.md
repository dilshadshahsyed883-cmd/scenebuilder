# Compound parent-transition verification

This document separates source-level coding coverage from runtime verification.
A declared GPU-compatible path is not evidence that a GPU render succeeded.

## Automated regression coverage

The concat-export test module compound_render_tests exercises the shared
compound-frame preparation path used by both PreviewSources::try_composite
and export rendering.

- nested_parent_boundary_transition_composites_rasterized_titles_and_matches_export
  checks a nested group-to-group boundary transition, two independently
  rasterized title-like alpha layers, the midpoint composition, and pixel
  parity between preview and export preparation.
- parent_colour_effect_and_feathered_mask_survive_preview_and_export
  checks a parent-level colour effect and feathered shape mask on the
  already-composed child surface, with preview/export pixel parity.

Existing tests in concat-export continue to cover endpoint hold timing,
nested parent origins, parent-window boundaries, clip/group transition pairs,
and transition partitioning. Existing concat-render tests cover the ordinary
GPU transition and layer/mask reference paths.

## Commands for the approved verification stage

Run from upstream/ after the repository verification gate is approved:

    cargo fmt --all -- --check
    cargo test -p concat-export nested_parent_boundary_transition_composites_rasterized_titles_and_matches_export -- --nocapture
    cargo test -p concat-export parent_colour_effect_and_feathered_mask_survive_preview_and_export -- --nocapture
    cargo test -p concat-export
    cargo test -p concat-render
    cargo test -p concat-host
    cargo build -p concat-host

Record the exact toolchain, OS, adapter name, adapter type, backend, commands,
exit codes and logs. Do not mark a test as passed until it has actually run.
If no usable adapter exists, the GPU regression test skips unless
CONCAT_REQUIRE_GPU is set; record that as not verified, not as GPU success.

## Desktop Live procedure

1. Open a project with an outer compound group containing two nested child
   groups that meet at a cut. Put a video/image layer and a rasterized text or
   shape title in each child group.
2. Add a parent transition between the child groups. Give the outer group a
   colour effect and a feathered mask.
3. Scrub to the first frame, midpoint and final frame of the transition.
   Confirm the two complete child surfaces crossfade, titles stay inside the
   correct child, and the outer effect/mask is applied once to the combined
   surface.
4. Change the parent transition and parent style through one successful Live
   batch. Confirm the active timeline and monitor update without reopening the
   project. Undo once and confirm the whole batch is restored; redo once.
5. Repeat with clip-to-group, group-to-clip, sibling-group and ordinary clip
   transitions, plus a nested boundary with an animated parent clock.

## Headless and export procedure

1. Query concat_version, editing_capabilities and preset_catalogue from the
   connected Headless runtime. Compare each declared operation and mode
   with the actual exposed schema and native dispatch.
2. Apply the same supported parent transition and style edits to a disposable
   project revision. Capture the revision before and after the operation.
3. Request preview frames at identical timestamps and output dimensions, then
   export the same range at the same frame rate and colour space.
4. Compare corresponding decoded frames. Record exact timestamps, dimensions,
   rate, colour space, project revision, frame checksums or pixel-difference
   metrics, and any unsupported-operation refusal.
5. Verify a successful batch is one undo step in Live. Do not infer Live undo
   semantics from Headless success.

## GPU verification record

Record separately:

- Compatibility: whether the connected build advertises the required
  preview/export and GPU execution path.
- Execution: whether an actual render completed on a named adapter.
- Parity: whether the rendered output passed the corresponding preview
  and export comparison.

If the deployed GPU worker or desktop environment is unavailable, leave the
execution and parity checks not verified, with the missing environment
identified.
