# C Builder timeline input JSON — Version 2

## Purpose

Version 2 is a declarative, reusable input contract for describing a narration-led timeline. It separates:

- `narration`: timestamped transcript segments and optional word timings.
- `media`: stable media IDs mapped to files in the story's `Supporting clips/<story>/` folder.
- `scenes`: ordered narrative sections and their clip membership.
- `timeline`: timebase, base duration, frame settings and track declarations.
- `clips`: stable clip IDs, scene/track/media references, placement anchors and local source ranges.
- `constraints`: clip-count, duration, reuse and overlap rules.
- `validation`: strict input and media-verification switches.

The machine-readable example is `upstream/src/crates/concat/samples/c-builder-input-v2.json`. Keep the existing `narration-template.json` as the minimal transcript/Version 1 example.

## Placement rules

A clip's `placement.type` can be:

- `at_time`: `timeSeconds` is the exact narration-time anchor.
- `after_segment`: anchor at the end of `segmentId` (or zero-based `segmentIndex`).
- `before_segment`: anchor at the start of the referenced segment.
- `after_word`: anchor at the end of the zero-based word in `narration.words`.
- `before_word`: anchor at the start of that word.

An optional `anchorSeconds` is checked against the resolved anchor; it is not silently preferred over a conflicting segment/word reference. Multiple clips at the same anchor are ordered by scene order and then clip order.

## Source-time rule

`clips[].source.inSeconds/outSeconds` always refer to the local file named by `media[].file`. For already-extracted clips, this is normally `0` through the extracted file's duration. Original source-video timestamps belong only in `clips[].provenance`. They must never be used as trim points against a short extracted file. This prevents errors such as `Source end exceeds media duration` when a 6-second extracted clip is incorrectly given a 90-second original-video out-point.

## Validation

The resolver checks stable/unique IDs, scene membership, track and media references, safe relative file paths, media inventory matches, source bounds, narration/scene boundaries, clip durations, placement anchors, per-file reuse limits and deterministic ordering. It rejects overlaps and invalid or out-of-range values before timeline assembly.

## Current execution boundary

This commit expands the input contract and its parser/resolver only. The existing native shot planner, supporting assembler, project writer and UI are unchanged.

The current adapter executes one video supporting track, speed 1.0, native/full-frame transform, no animation, cut-only transitions and source audio at unity gain. The JSON shape includes explicit fields for speed, transform/crop, animation, transitions and audio so intent is unambiguous; non-default values are rejected with a precise error rather than silently ignored. Implementing those non-default render operations requires a separate, explicitly scoped timeline-engine change.

Version 1 `segments` + `supportingClips` input remains accepted by the existing path. Version 2 is selected by the exact schema identifier and version number.
